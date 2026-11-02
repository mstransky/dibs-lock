using Dibs;
using System.Collections.Concurrent;
using System.Net.WebSockets;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Threading.Channels;

namespace HelloDibs;

/// <summary>
/// One browser tab = one human actor with its own Dibs connection. The page
/// sends commands; the session forwards every Dibs event for the key plus a
/// fresh, page-friendly "state" snapshot after each one.
/// </summary>
public sealed class HumanSession(WebSocket ws, string name, DemoContext ctx)
{
    private const int WindowMs = 20_000;          // comm-time: how long we wait for the human
    private const int ActiveForMs = 6_000;        // renew only if the page was active this recently
    private const string Key = DemoContext.Key;

    private readonly DibsActor _me = new(name, "human");
    private readonly Channel<string> _out = Channel.CreateUnbounded<string>();
    private readonly Channel<JsonElement> _events = Channel.CreateUnbounded<JsonElement>();
    private readonly ConcurrentDictionary<long, string> _names = new();
    private readonly SemaphoreSlim _stateLock = new(1, 1);
    private DibsConnection _dibs = null!;
    private long _viewerToken;
    private long _lastActive = Environment.TickCount64;
    private long _lastOwnerToken;
    private volatile bool _isOwner;
    private List<(long Token, string Why)> _projected = new();

    private void Send(JsonObject o) => _out.Writer.TryWrite(o.ToJsonString());

    public async Task RunAsync(CancellationToken ct)
    {
        using var cts = CancellationTokenSource.CreateLinkedTokenSource(ct);
        var writer = Task.Run(() => WriteLoop(cts.Token));
        try
        {
            _dibs = await DibsConnection.ConnectAsync(ctx.Endpoint, cts.Token);
        }
        catch (Exception e)
        {
            Send(new JsonObject { ["type"] = "error", ["message"] = $"Cannot reach dibsd at {ctx.Endpoint}: {e.Message}" });
            _out.Writer.Complete();
            await writer;
            return;
        }

        List<Task> loops = new();
        try
        {
            _dibs.Event += e => _events.Writer.TryWrite(e);
            Send(new JsonObject { ["type"] = "hello", ["actor"] = name, ["windowMs"] = WindowMs });
            SendNote();
            var v = await _dibs.ObserveAsync(Key, _me, WindowMs, ct: cts.Token);
            _viewerToken = v.Token;
            await PushStateAsync();

            loops.Add(Task.Run(() => EventLoop(cts.Token)));
            loops.Add(Task.Run(() => TimerLoop(cts.Token)));
            loops.Add(Task.Run(async () => { await _dibs.Closed; cts.Cancel(); }));
            await ReadLoop(cts.Token);
        }
        catch (OperationCanceledException) { }
        catch (Exception e) { ctx.Log.LogWarning("session {Name}: {Msg}", name, e.Message); }
        finally
        {
            cts.Cancel();
            await CleanupAsync();
            _out.Writer.TryComplete();
            try { await writer; } catch { }
            await _dibs.DisposeAsync();
        }
    }

    private async Task WriteLoop(CancellationToken ct)
    {
        try
        {
            await foreach (var m in _out.Reader.ReadAllAsync(ct))
            {
                if (ws.State != WebSocketState.Open) break;
                await ws.SendAsync(Encoding.UTF8.GetBytes(m), WebSocketMessageType.Text, true, ct);
            }
        }
        catch { /* socket gone */ }
    }

    private async Task ReadLoop(CancellationToken ct)
    {
        var buf = new byte[8192];
        while (ws.State == WebSocketState.Open && !ct.IsCancellationRequested)
        {
            using var ms = new MemoryStream();
            WebSocketReceiveResult r;
            do
            {
                r = await ws.ReceiveAsync(buf, ct);
                if (r.MessageType == WebSocketMessageType.Close) return;
                ms.Write(buf, 0, r.Count);
            } while (!r.EndOfMessage);

            JsonNode? msg;
            try { msg = JsonNode.Parse(ms.ToArray()); } catch { continue; }
            if (msg is null) continue;
            try { await HandleAsync(msg, ct); }
            catch (DibsProtocolException e)
            {
                Send(new JsonObject { ["type"] = "error", ["message"] = $"Dibs said: {e.Code}" });
                await PushStateAsync();
            }
            catch (Exception e) when (e is not OperationCanceledException)
            {
                Send(new JsonObject { ["type"] = "error", ["message"] = e.Message });
            }
        }
    }

    private async Task HandleAsync(JsonNode msg, CancellationToken ct)
    {
        switch (msg["cmd"]?.GetValue<string>())
        {
            case "active":
                Interlocked.Exchange(ref _lastActive, Environment.TickCount64);
                break;
            case "acquire":
            {
                Interlocked.Exchange(ref _lastActive, Environment.TickCount64);
                var c = await _dibs.AcquireAsync(Key, _me, WindowMs, "long", ct: ct);
                Send(new JsonObject { ["type"] = "reply", ["op"] = "acquire", ["result"] = c.Result, ["position"] = c.Position });
                await PushStateAsync();
                break;
            }
            case "release":
            {
                var token = _lastOwnerToken;
                if (token == 0) throw new InvalidOperationException("you do not own the record");
                var fields = msg["fields"]?.AsArray().Select(x => x!.GetValue<string>()).ToArray() ?? Array.Empty<string>();
                var version = msg["version"]!.GetValue<int>().ToString();
                await _dibs.ReleaseAsync(Key, token, new DibsChange(version, fields), Guid.NewGuid().ToString("N"), ct);
                _lastOwnerToken = 0;
                Send(new JsonObject { ["type"] = "reply", ["op"] = "release", ["result"] = "ok" });
                await PushStateAsync();
                break;
            }
            case "cancel":
            {
                var st = await FetchStateAsync();
                var token = st["me"]?["token"]?.GetValue<long>() ?? 0;
                if (token != 0) await _dibs.LeaveAsync(Key, token, ct);
                _lastOwnerToken = 0;
                Send(new JsonObject { ["type"] = "reply", ["op"] = "cancel", ["result"] = "ok" });
                await PushStateAsync();
                break;
            }
            case "delegate":
            {
                var to = msg["to"]!.GetValue<long>();
                if (_lastOwnerToken == 0) throw new InvalidOperationException("you do not own the record");
                await _dibs.DelegateAsync(Key, _lastOwnerToken, to, ct);
                Send(new JsonObject { ["type"] = "reply", ["op"] = "delegate", ["result"] = "ok" });
                await PushStateAsync();
                break;
            }
        }
    }

    private void SendNote() =>
        Send(new JsonObject { ["type"] = "note", ["note"] = JsonSerializer.SerializeToNode(ctx.Store.Get(), JsonSerializerOptions.Web) });

    private async Task EventLoop(CancellationToken ct)
    {
        try
        {
            await foreach (var e in _events.Reader.ReadAllAsync(ct))
            {
                var type = e.GetProperty("event").GetString();
                if (type == "queue_changed" && e.TryGetProperty("queue", out var q))
                {
                    _projected = q.EnumerateArray()
                        .Select(x => (x.GetProperty("token").GetInt64(), x.GetProperty("why").GetString() ?? "fifo")).ToList();
                    foreach (var x in q.EnumerateArray())
                        _names[x.GetProperty("token").GetInt64()] = x.GetProperty("actor").GetString()!;
                }
                if (type == "viewer_joined")
                    _names[e.GetProperty("token").GetInt64()] = e.GetProperty("actor").GetProperty("id").GetString()!;

                var st = await FetchStateAsync();   // also refreshes the token -> actor map
                var ev = JsonNode.Parse(e.GetRawText())!.AsObject();
                if (e.TryGetProperty("token", out var t) && _names.TryGetValue(t.GetInt64(), out var who))
                    ev["actor"] = who;
                Send(new JsonObject { ["type"] = "event", ["event"] = ev });
                Send(st);
                if (type == "changed") SendNote();
                await MaybeAckAsync(st, ct);
            }
        }
        catch (OperationCanceledException) { }
    }

    /// <summary>After a grant the new owner must renew within its window; do it if the user is around.</summary>
    private async Task MaybeAckAsync(JsonObject st, CancellationToken ct)
    {
        if (st["me"]?["role"]?.GetValue<string>() == "owner" && st["owner"]?["acked"]?.GetValue<bool>() == false
            && Environment.TickCount64 - Interlocked.Read(ref _lastActive) < ActiveForMs)
        {
            try { await _dibs.RenewAsync(Key, _lastOwnerToken, ct); await PushStateAsync(); } catch (DibsProtocolException) { }
        }
    }

    private async Task TimerLoop(CancellationToken ct)
    {
        try
        {
            while (true)
            {
                await Task.Delay(3000, ct);
                // Viewer presence: the open tab, not the user.
                try { await _dibs.RenewAsync(Key, _viewerToken, ct); }
                catch (DibsProtocolException) { _viewerToken = (await _dibs.ObserveAsync(Key, _me, WindowMs, ct: ct)).Token; }
                // Owner lease: only while the user is active, so an idle human expires.
                if (_isOwner && _lastOwnerToken != 0
                    && Environment.TickCount64 - Interlocked.Read(ref _lastActive) < ActiveForMs)
                {
                    try { await _dibs.RenewAsync(Key, _lastOwnerToken, ct); } catch (DibsProtocolException) { }
                }
                await PushStateAsync();
            }
        }
        catch (OperationCanceledException) { }
    }

    private async Task PushStateAsync() => Send(await FetchStateAsync());

    /// <summary>Turns the server's status record into what the page draws.</summary>
    private async Task<JsonObject> FetchStateAsync()
    {
        await _stateLock.WaitAsync();
        try
        {
            var rec = await _dibs.StatusAsync(Key);
            JsonObject? owner = null, suspended = null;
            var queue = new List<JsonObject>();
            var viewers = new JsonArray();
            var me = new JsonObject { ["role"] = "none" };

            JsonObject View(JsonElement c)
            {
                var id = c.GetProperty("actor").GetProperty("id").GetString()!;
                var token = c.GetProperty("token").GetInt64();
                _names[token] = id;
                return new JsonObject
                {
                    ["token"] = token, ["actor"] = id,
                    ["kind"] = c.GetProperty("actor").GetProperty("kind").GetString(),
                    ["class"] = c.GetProperty("class").GetString(),
                    ["expiresAt"] = c.GetProperty("expires_at").GetInt64(),
                    ["acked"] = c.GetProperty("acked").GetBoolean(),
                    ["cutIn"] = c.GetProperty("cut_in").GetBoolean(),
                };
            }

            if (rec.ValueKind == JsonValueKind.Object)
            {
                if (rec.GetProperty("owner").ValueKind == JsonValueKind.Object) owner = View(rec.GetProperty("owner"));
                if (rec.GetProperty("suspended").ValueKind == JsonValueKind.Object) suspended = View(rec.GetProperty("suspended"));
                queue = rec.GetProperty("queue").EnumerateArray().Select(View).ToList();
                foreach (var v in rec.GetProperty("viewers").EnumerateArray())
                {
                    var id = v.GetProperty("actor").GetProperty("id").GetString()!;
                    _names[v.GetProperty("token").GetInt64()] = id;
                    viewers.Add(new JsonObject
                    {
                        ["token"] = v.GetProperty("token").GetInt64(), ["actor"] = id,
                        ["kind"] = v.GetProperty("actor").GetProperty("kind").GetString(),
                        ["expiresAt"] = v.GetProperty("expires_at").GetInt64(),
                    });
                }
            }

            // Show the queue in projected promotion order (cut-in aware) when it matches.
            var why = new Dictionary<long, string>();
            if (_projected.Count == queue.Count
                && _projected.Select(p => p.Token).Order().SequenceEqual(queue.Select(q => q["token"]!.GetValue<long>()).Order()))
            {
                var byToken = queue.ToDictionary(q => q["token"]!.GetValue<long>());
                queue = _projected.Select(p => byToken[p.Token]).ToList();
                why = _projected.ToDictionary(p => p.Token, p => p.Why);
            }
            for (var i = 0; i < queue.Count; i++)
            {
                var t = queue[i]["token"]!.GetValue<long>();
                queue[i]["position"] = i + 1;
                queue[i]["why"] = why.GetValueOrDefault(t, "fifo");
            }

            if (owner?["actor"]?.GetValue<string>() == name)
            {
                me = new JsonObject { ["role"] = "owner", ["token"] = owner["token"]!.GetValue<long>() };
                _lastOwnerToken = owner["token"]!.GetValue<long>();
                _isOwner = true;
            }
            else
            {
                _isOwner = false;
                if (suspended?["actor"]?.GetValue<string>() == name)
                {
                    me = new JsonObject { ["role"] = "delegated", ["token"] = suspended["token"]!.GetValue<long>() };
                    _lastOwnerToken = suspended["token"]!.GetValue<long>();
                }
                else if (queue.FirstOrDefault(q => q["actor"]!.GetValue<string>() == name) is { } mine)
                    me = new JsonObject { ["role"] = "queued", ["token"] = mine["token"]!.GetValue<long>(), ["position"] = mine["position"]!.GetValue<int>() };
            }

            return new JsonObject
            {
                ["type"] = "state",
                ["now"] = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(),
                ["owner"] = owner, ["suspended"] = suspended,
                ["queue"] = new JsonArray(queue.Select(q => (JsonNode)q).ToArray()),
                ["viewers"] = viewers, ["me"] = me,
            };
        }
        finally { _stateLock.Release(); }
    }

    private async Task CleanupAsync()
    {
        try
        {
            using var cts = new CancellationTokenSource(2000);
            var st = await FetchStateAsync();
            var token = st["me"]?["token"]?.GetValue<long>() ?? 0;
            if (token != 0) await _dibs.LeaveAsync(Key, token, cts.Token);
            if (_viewerToken != 0) await _dibs.LeaveAsync(Key, _viewerToken, cts.Token);
        }
        catch { /* best effort; leases expire anyway */ }
    }
}
