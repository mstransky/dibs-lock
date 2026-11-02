using Dibs;
using System.Net;
using System.Net.Http.Json;
using System.Net.WebSockets;
using System.Text;
using System.Text.Json;
using Microsoft.AspNetCore.Mvc.Testing;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.Logging.Abstractions;

namespace HelloDibs.Tests;

public class DibsClientTests(DibsdFixture dibsd) : IClassFixture<DibsdFixture>
{
    private static readonly TimeSpan Wait = TimeSpan.FromSeconds(5);

    [Fact]
    public async Task Second_acquire_queues_and_is_granted_after_release()
    {
        await using var a = await DibsConnection.ConnectAsync(dibsd.Endpoint);
        await using var b = await DibsConnection.ConnectAsync(dibsd.Endpoint);
        var ca = await a.AcquireAsync("t/queue", new DibsActor("a", "human"), 5000);
        var cb = await b.AcquireAsync("t/queue", new DibsActor("b", "human"), 5000);
        Assert.Equal("owner", ca.Result);
        Assert.Equal("queued", cb.Result);

        var granted = b.GrantedAsync(cb.Token);
        await Task.Delay(100);
        Assert.False(granted.IsCompleted);

        await a.ReleaseAsync("t/queue", ca.Token);
        var ev = await granted.WaitAsync(Wait);
        Assert.Equal(cb.Token, ev.GetProperty("token").GetInt64());
    }

    [Fact]
    public async Task Short_bot_cuts_in_ahead_of_a_queued_long_waiter()
    {
        var cfg = new ConfigurationBuilder().AddInMemoryCollection(new Dictionary<string, string?> { ["Dibs:Endpoint"] = dibsd.Endpoint }).Build();
        var ctx = new DemoContext(cfg, new NoteStore(), NullLogger<DemoContext>.Instance);
        var bots = new Bots(ctx);

        await using var holder = await DibsConnection.ConnectAsync(dibsd.Endpoint);
        await using var longWaiter = await DibsConnection.ConnectAsync(dibsd.Endpoint);
        var h = await holder.AcquireAsync(DemoContext.Key, new DibsActor("holder", "human"), 20000);
        var w = await longWaiter.AcquireAsync(DemoContext.Key, new DibsActor("long-waiter", "autonomous"), 20000, "long");
        Assert.Equal("queued", w.Result);

        var bot = bots.ShortBotAsync("short-bot-test", workMs: 300);
        await WaitUntil(async () => (await holder.StatusAsync(DemoContext.Key)).GetProperty("queue").GetArrayLength() == 2);

        await holder.ReleaseAsync(DemoContext.Key, h.Token);
        var rec = await holder.StatusAsync(DemoContext.Key);
        var owner = rec.GetProperty("owner");
        Assert.Equal("short-bot-test", owner.GetProperty("actor").GetProperty("id").GetString());
        Assert.True(owner.GetProperty("cut_in").GetBoolean());

        await bot.WaitAsync(Wait);
        var ev = await longWaiter.GrantedAsync(w.Token).WaitAsync(Wait); // the long waiter still gets its turn
        Assert.Equal(w.Token, ev.GetProperty("token").GetInt64());
        Assert.Equal(1, ctx.Store.Get().Counter);
    }

    [Fact]
    public async Task Observer_gets_changed()
    {
        await using var viewer = await DibsConnection.ConnectAsync(dibsd.Endpoint);
        await using var writer = await DibsConnection.ConnectAsync(dibsd.Endpoint);
        var changed = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);
        viewer.Event += e => { if (e.GetProperty("event").GetString() == "changed") changed.TrySetResult(e); };
        await viewer.ObserveAsync("t/observe", new DibsActor("viewer", "human"), 5000);

        var w = await writer.AcquireAsync("t/observe", new DibsActor("writer", "code"), 5000, "short");
        await writer.ReleaseAsync("t/observe", w.Token, new DibsChange("7", new[] { "title" }));

        var e = await changed.Task.WaitAsync(Wait);
        Assert.Equal("7", e.GetProperty("change").GetProperty("version").GetString());
    }

    private static async Task WaitUntil(Func<Task<bool>> cond)
    {
        for (var i = 0; i < 100; i++) { if (await cond()) return; await Task.Delay(50); }
        throw new TimeoutException();
    }
}

public class AppTests(DibsdFixture dibsd) : IClassFixture<DibsdFixture>
{
    private WebApplicationFactory<Program> App() => new WebApplicationFactory<Program>()
        .WithWebHostBuilder(b => b.UseSetting("Dibs:Endpoint", dibsd.Endpoint));

    [Fact]
    public async Task Rogue_write_makes_a_stale_versioned_put_fail_with_409()
    {
        await using var app = App();
        var http = app.CreateClient();
        var note = (await http.GetFromJsonAsync<JsonElement>("/api/note")).GetProperty("version").GetInt32();

        var rogue = await http.PostAsync("/api/bots/rogue", null);
        rogue.EnsureSuccessStatusCode();

        var stale = new HttpRequestMessage(HttpMethod.Put, "/api/note") { Content = JsonContent.Create(new { title = "mine" }) };
        stale.Headers.TryAddWithoutValidation("If-Match", note.ToString());
        var res = await http.SendAsync(stale);
        Assert.Equal(HttpStatusCode.Conflict, res.StatusCode);
        var body = await res.Content.ReadFromJsonAsync<JsonElement>();
        Assert.StartsWith("Rogue edit", body.GetProperty("note").GetProperty("title").GetString());

        var fresh = new HttpRequestMessage(HttpMethod.Put, "/api/note") { Content = JsonContent.Create(new { title = "mine" }) };
        fresh.Headers.TryAddWithoutValidation("If-Match", body.GetProperty("note").GetProperty("version").GetInt32().ToString());
        Assert.Equal(HttpStatusCode.OK, (await http.SendAsync(fresh)).StatusCode);
    }

    [Fact]
    public async Task Two_tabs_and_a_short_bot_through_the_websocket()
    {
        await using var app = App();
        var http = app.CreateClient();
        await using var alice = await Tab.Open(app, "Alice");
        await using var bob = await Tab.Open(app, "Bob");

        await alice.Send(new { cmd = "acquire" });
        await alice.WaitState(s => s.Role == "owner");
        await bob.Send(new { cmd = "acquire" });
        await bob.WaitState(s => s.Role == "queued");

        var started = await (await http.PostAsync("/api/bots/short?actor=Bob", null)).Content.ReadFromJsonAsync<JsonElement>();
        var botId = started.GetProperty("actor").GetString()!;
        await bob.WaitState(s => s.QueueLength == 2);

        // Alice saves (version-checked) and releases: the short bot cuts in ahead of Bob.
        var v = (await http.GetFromJsonAsync<JsonElement>("/api/note")).GetProperty("version").GetInt32();
        var put = new HttpRequestMessage(HttpMethod.Put, "/api/note") { Content = JsonContent.Create(new { title = "From Alice" }) };
        put.Headers.TryAddWithoutValidation("If-Match", v.ToString());
        Assert.Equal(HttpStatusCode.OK, (await http.SendAsync(put)).StatusCode);
        await alice.Send(new { cmd = "release", version = v + 1, fields = new[] { "title" } });

        await bob.WaitState(s => s.OwnerActor == botId);
        await bob.WaitState(s => s.Role == "owner");              // then Bob, acked automatically
        await bob.WaitMessage(m => m.GetProperty("type").GetString() == "event"
            && m.GetProperty("event").GetProperty("event").GetString() == "changed");
        var note = await http.GetFromJsonAsync<JsonElement>("/api/note");
        Assert.Equal(1, note.GetProperty("counter").GetInt32());
        Assert.Equal("From Alice", note.GetProperty("title").GetString());
        await bob.Send(new { cmd = "cancel" });
    }
}

/// <summary>A fake browser tab: a WebSocket that records every message.</summary>
public sealed class Tab : IAsyncDisposable
{
    public sealed record St(string Role, int QueueLength, string? OwnerActor);

    private readonly WebSocket _ws;
    private readonly List<JsonElement> _msgs = new();
    private readonly Task _pump;

    private Tab(WebSocket ws) { _ws = ws; _pump = Task.Run(Pump); }

    public static async Task<Tab> Open(WebApplicationFactory<Program> app, string actor)
    {
        var ws = await app.Server.CreateWebSocketClient().ConnectAsync(new Uri($"ws://localhost/ws?actor={actor}"), CancellationToken.None);
        return new Tab(ws);
    }

    private async Task Pump()
    {
        var buf = new byte[16384];
        try
        {
            while (_ws.State == WebSocketState.Open)
            {
                var r = await _ws.ReceiveAsync(buf, CancellationToken.None);
                if (r.MessageType == WebSocketMessageType.Close) break;
                var m = JsonSerializer.Deserialize<JsonElement>(Encoding.UTF8.GetString(buf, 0, r.Count));
                lock (_msgs) _msgs.Add(m);
            }
        }
        catch { }
    }

    public Task Send(object o) =>
        _ws.SendAsync(JsonSerializer.SerializeToUtf8Bytes(o), WebSocketMessageType.Text, true, CancellationToken.None);

    public async Task WaitMessage(Func<JsonElement, bool> pred, int seconds = 10)
    {
        var until = DateTime.UtcNow.AddSeconds(seconds);
        while (DateTime.UtcNow < until)
        {
            lock (_msgs) if (_msgs.Any(pred)) return;
            await Task.Delay(30);
        }
        throw new TimeoutException("expected websocket message never arrived");
    }

    /// <summary>Waits for a state message matching <paramref name="pred"/> (any state seen from now on or before).</summary>
    public Task WaitState(Func<St, bool> pred) => WaitMessage(m =>
    {
        if (m.GetProperty("type").GetString() != "state") return false;
        var owner = m.GetProperty("owner");
        return pred(new St(
            m.GetProperty("me").GetProperty("role").GetString()!,
            m.GetProperty("queue").GetArrayLength(),
            owner.ValueKind == JsonValueKind.Object ? owner.GetProperty("actor").GetString() : null));
    });

    public async ValueTask DisposeAsync()
    {
        try { await _ws.CloseOutputAsync(WebSocketCloseStatus.NormalClosure, "", CancellationToken.None); } catch { }
        try { await _pump.WaitAsync(TimeSpan.FromSeconds(3)); } catch { }
        _ws.Dispose();
    }
}
