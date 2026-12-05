using System.Net;
using System.Text.Json;
using System.Text.Json.Nodes;
using Dibs.AspNetCore;
using Dibs.Testing;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Hosting;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Dibs.AspNetCore.Tests;

/// <summary>The exposed HTTP API, over real HTTP (Kestrel) against a real dibsd.</summary>
public sealed class ExposedApiTests : IAsyncLifetime
{
    private DibsTestServer _server = null!;
    private WebApplication _read = null!, _all = null!, _quick = null!;
    private HttpClient _r = null!, _a = null!, _q = null!;

    private async Task<(WebApplication, HttpClient)> StartAsync(DibsExpose mode, TimeSpan? ttl = null)
    {
        var b = WebApplication.CreateBuilder();
        b.Logging.ClearProviders();
        b.WebHost.UseUrls("http://127.0.0.1:0");
        b.Services.AddDibs(o =>
        {
            o.Endpoints = [_server.Endpoint];
            o.Expose = mode;
            if (ttl is { } t) o.ExposeLeaseTtl = t;
        });
        var app = b.Build();
        app.MapDibsApi();
        app.MapGet("/other", () => "mine");
        await app.StartAsync();
        return (app, new HttpClient { BaseAddress = new Uri(app.Urls.First()), Timeout = TimeSpan.FromSeconds(30) });
    }

    public async Task InitializeAsync()
    {
        _server = new DibsTestServer();
        (_read, _r) = await StartAsync(DibsExpose.Read);
        (_all, _a) = await StartAsync(DibsExpose.All);
        (_quick, _q) = await StartAsync(DibsExpose.All, TimeSpan.FromMilliseconds(400));
    }

    public async Task DisposeAsync()
    {
        foreach (var c in new[] { _r, _a, _q }) c.Dispose();
        foreach (var a in new[] { _read, _all, _quick }) await a.StopAsync();
        _server.Dispose();
    }

    private static HttpRequestMessage Req(HttpMethod m, string url, string actor, string? body = null)
    {
        var r = new HttpRequestMessage(m, url);
        r.Headers.Add("X-Dibs-Actor", actor);
        if (body is not null) r.Content = new StringContent(body, System.Text.Encoding.UTF8, "application/json");
        return r;
    }

    private static async Task<(HttpStatusCode, JsonObject)> Call(HttpClient c, HttpMethod m, string url, string actor = "alice", string? body = null)
    {
        var res = await c.SendAsync(Req(m, url, actor, body));
        var text = await res.Content.ReadAsStringAsync();
        return (res.StatusCode, text.Length == 0 ? new JsonObject() : (JsonNode.Parse(text) as JsonObject ?? new JsonObject()));
    }

    [Fact]
    public async Task Ping_and_status_are_served_in_read_mode()
    {
        var (s, p) = await Call(_r, HttpMethod.Get, "/dibs/ping");
        Assert.Equal(HttpStatusCode.OK, s);
        Assert.True(p["now"] is not null, s + " " + p.ToJsonString());
        await using var bob = await _server.ConnectAsync("bob");
        await using (await bob.HoldAsync("api/1"))
        {
            var (_, st) = await Call(_r, HttpMethod.Get, "/dibs/status?key=api%2F1");
            Assert.Contains("bob", st.ToJsonString());
        }
        var (_, idle) = await Call(_r, HttpMethod.Get, "/dibs/status?key=api%2F1");
        Assert.Null(idle["record"]);
    }

    [Fact]
    public async Task Read_mode_refuses_writes_and_other_routes_are_untouched()
    {
        var (s, _) = await Call(_r, HttpMethod.Post, "/dibs/hold", body: "{\"key\":\"api/2\"}");
        Assert.Equal(HttpStatusCode.Forbidden, s);
        Assert.Equal("mine", await _r.GetStringAsync("/other"));
        var (bad, _) = await Call(_r, HttpMethod.Get, "/dibs/status");
        Assert.Equal(HttpStatusCode.BadRequest, bad);
    }

    [Fact]
    public async Task Hold_heartbeat_and_release_over_http()
    {
        var (s, h) = await Call(_a, HttpMethod.Post, "/dibs/hold", body: "{\"key\":\"api/3\"}");
        Assert.Equal(HttpStatusCode.OK, s);
        var id = h["lease"]!.GetValue<string>();
        await using var watcher = await _server.ConnectAsync("watcher");
        Assert.Contains("alice", (await watcher.StatusAsync("api/3")).GetRawText());

        var (mal, _) = await Call(_a, HttpMethod.Post, $"/dibs/leases/{id}/heartbeat", "mallory", "{}");
        Assert.Equal(HttpStatusCode.Forbidden, mal);
        var (_, beat) = await Call(_a, HttpMethod.Post, $"/dibs/leases/{id}/heartbeat", body: "{}");
        Assert.True(beat["ok"]!.GetValue<bool>());

        var (rel, _) = await Call(_a, HttpMethod.Delete, $"/dibs/leases/{id}");
        Assert.Equal(HttpStatusCode.OK, rel);
        Assert.Equal(JsonValueKind.Null, (await watcher.StatusAsync("api/3")).ValueKind);
        var (gone, _) = await Call(_a, HttpMethod.Post, $"/dibs/leases/{id}/heartbeat", body: "{}");
        Assert.Equal(HttpStatusCode.NotFound, gone);
    }

    [Fact]
    public async Task A_reservation_over_http()
    {
        var (_, h) = await Call(_a, HttpMethod.Post, "/dibs/hold", body: "{\"key\":\"api/res\"}");
        var id = h["lease"]!.GetValue<string>();
        Assert.Equal(HttpStatusCode.BadRequest, (await Call(_a, HttpMethod.Post, $"/dibs/leases/{id}/reserve", body: "{\"duration_ms\":0}")).Item1);
        var (s, r) = await Call(_a, HttpMethod.Post, $"/dibs/leases/{id}/reserve", body: "{\"duration_ms\":3600000}");
        Assert.Equal(HttpStatusCode.OK, s);
        var token = r["token"]!.GetValue<long>();
        Assert.Equal(HttpStatusCode.NotFound, (await Call(_a, HttpMethod.Post, $"/dibs/leases/{id}/heartbeat", body: "{}")).Item1); // the lease is gone, the reservation is not
        var (_, seen) = await Call(_a, HttpMethod.Get, "/dibs/reservation?key=api%2Fres", "bob");
        Assert.Equal(token, seen["reservation"]!["token"]!.GetValue<long>());
        Assert.True(seen["reservation"]!["remaining_ms"]!.GetValue<long>() > 0);
        var ext = $"{{\"key\":\"api/res\",\"token\":{token},\"duration_ms\":7200000}}";
        Assert.Equal(HttpStatusCode.Forbidden, (await Call(_a, HttpMethod.Post, "/dibs/reservations/extend", "mallory", ext)).Item1);
        Assert.Equal(HttpStatusCode.OK, (await Call(_a, HttpMethod.Post, "/dibs/reservations/extend", body: ext)).Item1);
        var rel = $"{{\"key\":\"api/res\",\"token\":{token},\"version\":\"9\"}}";
        Assert.Equal(HttpStatusCode.OK, (await Call(_a, HttpMethod.Post, "/dibs/reservations/release", body: rel)).Item1);
        var (_, gone) = await Call(_a, HttpMethod.Get, "/dibs/reservation?key=api%2Fres", "bob");
        Assert.Null(gone["reservation"]);
        Assert.Equal(HttpStatusCode.NotFound, (await Call(_a, HttpMethod.Post, "/dibs/reservations/release", body: rel)).Item1);
    }

    [Fact]
    public async Task A_waiter_asks_for_a_turn_and_the_owners_lease_declines()
    {
        var admin = await _server.ConnectAsync("admin");
        var bob = await _server.ConnectAsync("bob");
        var (_, h) = await Call(_a, HttpMethod.Post, "/dibs/hold", body: "{\"key\":\"api/rt\"}");
        var id = h["lease"]!.GetValue<string>();
        var waiting = bob.HoldAsync("api/rt", new HoldOptions { Queue = true });
        var token = 0L;
        for (var i = 0; i < 200 && token == 0; i++)
        {
            var q = (await admin.QueueAsync("api/rt")).EnumerateArray().ToList();
            if (q.Count > 0) token = q[0].GetProperty("token").GetInt64(); else await Task.Delay(25);
        }
        Assert.NotEqual(0, token);
        var ask = $"{{\"key\":\"api/rt\",\"token\":{token},\"reason\":\"release deadline\",\"need_ms\":600000}}";
        Assert.Equal(HttpStatusCode.Forbidden, (await Call(_r, HttpMethod.Post, "/dibs/request-turn", "bob", ask)).Item1);
        Assert.Equal(HttpStatusCode.MethodNotAllowed, (await Call(_a, HttpMethod.Get, "/dibs/request-turn", "bob")).Item1);
        Assert.Equal(HttpStatusCode.BadRequest, (await Call(_a, HttpMethod.Post, "/dibs/request-turn", "bob", "{\"key\":\"api/rt\"}")).Item1);
        Assert.Equal(HttpStatusCode.OK, (await Call(_a, HttpMethod.Post, "/dibs/request-turn", "bob", ask)).Item1);
        var open = Assert.Single(await admin.RequestsAsync("api/"));
        Assert.Equal("release deadline", open.Request.Reason);
        Assert.Equal(HttpStatusCode.Forbidden, (await Call(_a, HttpMethod.Post, $"/dibs/leases/{id}/decline", "mallory", $"{{\"to\":{token}}}")).Item1);
        Assert.Equal(HttpStatusCode.Conflict, (await Call(_a, HttpMethod.Post, $"/dibs/leases/{id}/decline", "alice", "{\"to\":999999}")).Item1);
        Assert.Equal(HttpStatusCode.OK, (await Call(_a, HttpMethod.Post, $"/dibs/leases/{id}/decline", "alice", $"{{\"to\":{token},\"note\":\"after lunch\"}}")).Item1);
        Assert.Empty(await admin.RequestsAsync("api/"));
        Assert.Equal(HttpStatusCode.OK, (await Call(_a, HttpMethod.Delete, $"/dibs/leases/{id}")).Item1);
        await (await waiting).DisposeAsync();
    }

    [Fact]
    public async Task A_busy_record_answers_423_with_the_owner()
    {
        await using var bob = await _server.ConnectAsync("bob");
        await using var l = await bob.HoldAsync("api/4");
        var res = await _a.SendAsync(Req(HttpMethod.Post, "/dibs/hold", "alice", "{\"key\":\"api/4\"}"));
        Assert.Equal((HttpStatusCode)423, res.StatusCode);
        Assert.Contains("\"id\":\"bob\"", await res.Content.ReadAsStringAsync());
        Assert.True(res.Headers.Contains("Retry-After"));
    }

    [Fact]
    public async Task A_lease_nobody_heartbeats_is_released()
    {
        var (s, _) = await Call(_q, HttpMethod.Post, "/dibs/hold", body: "{\"key\":\"api/5\"}");
        Assert.Equal(HttpStatusCode.OK, s);
        await using var w = await _server.ConnectAsync("watcher");
        var until = DateTime.UtcNow.AddSeconds(5);
        while ((await w.StatusAsync("api/5")).ValueKind != JsonValueKind.Null && DateTime.UtcNow < until) await Task.Delay(50);
        Assert.Equal(JsonValueKind.Null, (await w.StatusAsync("api/5")).ValueKind);
    }

    [Fact]
    public async Task Bad_actor_kind_is_a_400()
    {
        var r = Req(HttpMethod.Get, "/dibs/ping", "alice");
        r.Headers.Add("X-Dibs-Actor-Kind", "wizard");
        var rr = await _r.SendAsync(r);
        Assert.True(rr.StatusCode == HttpStatusCode.BadRequest, rr.StatusCode + await rr.Content.ReadAsStringAsync());
    }

    [Fact]
    public async Task Poll_returns_what_changed()
    {
        const string body = "{\"keys\":[\"api/6\"],\"last\":{}}";
        await using var bob = await _server.ConnectAsync("bob");
        await using (await bob.HoldAsync("api/6"))
        {
            var (_, second) = await Call(_r, HttpMethod.Post, "/dibs/poll", body: body);
            Assert.Contains("api/6", second["changed"]!.ToJsonString());
        }
    }

    private static async Task<bool> WaitFor(Func<string> text, string needle)
    {
        var until = DateTime.UtcNow.AddSeconds(8);
        while (DateTime.UtcNow < until)
        {
            if (text().Contains(needle)) return true;
            await Task.Delay(50);
        }
        return false;
    }

    [Fact]
    public async Task Observe_streams_hello_owner_queue_presence_and_changed()
    {
        using var cts = new CancellationTokenSource();
        var res = await _r.SendAsync(Req(HttpMethod.Get, "/dibs/observe?key=api%2F8", "alice"), HttpCompletionOption.ResponseHeadersRead, cts.Token);
        Assert.Equal("text/event-stream", res.Content.Headers.ContentType!.MediaType);
        var text = new System.Text.StringBuilder();
        var pump = Task.Run(async () =>
        {
            try
            {
                using var rd = new StreamReader(await res.Content.ReadAsStreamAsync(cts.Token));
                var buf = new char[512];
                int n;
                while ((n = await rd.ReadAsync(buf.AsMemory(), cts.Token)) > 0) lock (text) text.Append(buf, 0, n);
            }
            catch (OperationCanceledException) { }
        });
        string Snap() { lock (text) return text.ToString(); }

        Assert.True(await WaitFor(Snap, "event: hello"), Snap());
        Assert.StartsWith("event: hello", Snap());

        await using var bob = await _server.ConnectAsync("bob");
        await using var carol = await _server.ConnectAsync("carol");
        await using var dave = await _server.ConnectAsync("dave");
        var l = await bob.HoldAsync("api/8");
        Assert.True(await WaitFor(Snap, "event: owner"), Snap());
        Assert.Contains("\"owner\":\"bob\"", Snap());

        var waiting = carol.HoldAsync("api/8");
        Assert.True(await WaitFor(Snap, "event: queue"), Snap());
        Assert.Contains("carol", Snap());

        await using var v = await dave.ObserveAsync("api/8", null, _ => Task.CompletedTask);
        Assert.True(await WaitFor(Snap, "event: presence"), Snap());

        l.Report("v2", "title");
        await l.DisposeAsync();
        Assert.True(await WaitFor(Snap, "event: changed"), Snap());
        await (await waiting).DisposeAsync();

        cts.Cancel();
        await pump;
    }
}
