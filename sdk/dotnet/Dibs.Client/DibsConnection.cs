using System.Collections.Concurrent;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Dibs;

/// <summary>
/// Small Dibs client: one TCP connection, NDJSON, requests multiplexed by id,
/// one reader loop. Events go to <see cref="Event"/> on the reader thread, so
/// handlers must not block (queue the work elsewhere). The server writes a reply
/// before the events it caused; the reader keeps that order.
/// </summary>
public sealed class DibsConnection : IAsyncDisposable
{
    private readonly TcpClient _tcp;
    private readonly Stream _stream;
    private readonly SemaphoreSlim _writeLock = new(1, 1);
    private readonly ConcurrentDictionary<long, TaskCompletionSource<JsonElement>> _pending = new();
    // Grants are keyed by token and created on demand, so a grant that arrives
    // before the caller starts waiting is not lost.
    private readonly ConcurrentDictionary<long, TaskCompletionSource<JsonElement>> _grants = new();
    private readonly Task _reader;
    private long _nextId;
    private volatile bool _dead;
    private volatile bool _refused;

    /// <summary>The server said it is at its connection limit before it closed this connection.</summary>
    public bool Refused => _refused;

    /// <summary>Every event line (granted, ended, changed, queue_changed, ...).</summary>
    public event Action<JsonElement>? Event;

    /// <summary>Completes when the connection is lost or disposed.</summary>
    public Task Closed => _reader;

    private DibsConnection(TcpClient tcp, Stream stream)
    {
        _tcp = tcp;
        _stream = stream;
        _reader = Task.Run(ReadLoop);
    }

    public static Task<DibsConnection> ConnectAsync(string endpoint, CancellationToken ct = default) =>
        ConnectAsync(endpoint, null, null, ct);

    /// <summary>Connects, speaks TLS when asked and sends the secret as the first request.</summary>
    public static async Task<DibsConnection> ConnectAsync(string endpoint, string? token, DibsTls? tls, CancellationToken ct = default)
    {
        var i = endpoint.LastIndexOf(':');
        var host = endpoint[..i];
        var port = int.Parse(endpoint[(i + 1)..]);
        var tcp = new TcpClient { NoDelay = true };
        DibsConnection? conn = null;
        try
        {
            await tcp.ConnectAsync(host, port, ct);
            Stream stream = tcp.GetStream();
            if (tls is not null)
            {
                var ssl = new SslStream(stream, false, tls.CaFile is null ? null : TrustOnly(tls.CaFile));
                var o = new SslClientAuthenticationOptions { TargetHost = host };
                if (tls.ClientCertificate is not null) o.ClientCertificates = new X509CertificateCollection { tls.ClientCertificate };
                await ssl.AuthenticateAsClientAsync(o, ct);
                stream = ssl;
            }
            conn = new DibsConnection(tcp, stream);
            if (token is not null)
                await conn.RequestAsync(new JsonObject { ["op"] = "auth", ["token"] = token }, ct);
            return conn;
        }
        catch (Exception e)
        {
            var refused = conn is { _refused: true };
            if (conn is not null) await conn.DisposeAsync(); else tcp.Dispose();
            if (refused && e is IOException) throw new DibsRefusedException();
            throw;
        }
    }

    /// <summary>Accepts a server certificate that chains to the given CA file and whose name matches the host.</summary>
    private static RemoteCertificateValidationCallback TrustOnly(string caFile)
    {
        var roots = new X509Certificate2Collection();
        roots.ImportFromPemFile(caFile);
        return (_, cert, _, errors) =>
        {
            if (cert is null || (errors & (SslPolicyErrors.RemoteCertificateNameMismatch | SslPolicyErrors.RemoteCertificateNotAvailable)) != 0)
                return false;
            using var chain = new X509Chain();
            chain.ChainPolicy.TrustMode = X509ChainTrustMode.CustomRootTrust;
            chain.ChainPolicy.CustomTrustStore.AddRange(roots);
            chain.ChainPolicy.RevocationMode = X509RevocationMode.NoCheck;
            return chain.Build(new X509Certificate2(cert));
        };
    }

    private async Task ReadLoop()
    {
        try
        {
            using var sr = new StreamReader(_stream, new UTF8Encoding(false));
            while (await sr.ReadLineAsync() is { } line)
            {
                if (line.Length == 0) continue;
                JsonElement m;
                try { m = JsonSerializer.Deserialize<JsonElement>(line); }
                catch (JsonException) { continue; }

                if (m.TryGetProperty("event", out var ev))
                {
                    if (ev.GetString() == "granted" && m.TryGetProperty("token", out var t))
                        Grant(t.GetInt64()).TrySetResult(m);
                    try { Event?.Invoke(m); } catch { /* a bad handler must not kill the reader */ }
                }
                else if (!m.TryGetProperty("id", out _) && m.TryGetProperty("code", out var rc) && rc.GetString() == "too_many_connections")
                {
                    _refused = true;
                }
                else if (m.TryGetProperty("id", out var idEl) && idEl.TryGetInt64(out var id)
                         && _pending.TryRemove(id, out var tcs))
                {
                    tcs.TrySetResult(m);
                }
            }
        }
        catch { /* connection lost */ }
        finally
        {
            _dead = true;
            var err = new IOException(_refused ? "dibs is at its connection limit (too_many_connections)" : "dibs connection closed");
            foreach (var p in _pending.Values) p.TrySetException(err);
            foreach (var g in _grants.Values) g.TrySetException(err);
        }
    }

    private TaskCompletionSource<JsonElement> Grant(long token) =>
        _grants.GetOrAdd(token, _ => new(TaskCreationOptions.RunContinuationsAsynchronously));

    /// <summary>
    /// Sends the request and waits for its reply. A <c>rate_limited</c> reply means the server did not run it, so wait as
    /// long as it says (10 ms to 2 s, a little jittered) and send it again, within 10 seconds.
    /// </summary>
    private async Task<JsonElement> RequestAsync(JsonObject req, CancellationToken ct = default)
    {
        var end = DateTime.UtcNow.AddSeconds(10);
        while (true)
        {
            try { return await RequestOnceAsync(req, ct); }
            catch (DibsProtocolException e) when (e.Code == "rate_limited")
            {
                var wait = Math.Clamp(e.RetryAfterMs, 10, 2000) * (1 + Random.Shared.NextDouble() / 4);
                if (DateTime.UtcNow.AddMilliseconds(wait) >= end) throw;
                await Task.Delay(TimeSpan.FromMilliseconds(wait), ct);
            }
        }
    }

    private async Task<JsonElement> RequestOnceAsync(JsonObject req, CancellationToken ct)
    {
        var id = Interlocked.Increment(ref _nextId);
        req["id"] = id;
        var tcs = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);
        _pending[id] = tcs;
        if (_dead) { _pending.TryRemove(id, out _); throw new IOException(_refused ? "dibs is at its connection limit (too_many_connections)" : "dibs connection closed"); }
        var bytes = Encoding.UTF8.GetBytes(req.ToJsonString() + "\n");
        await _writeLock.WaitAsync(ct);
        try { await _stream.WriteAsync(bytes, ct); }
        catch { _pending.TryRemove(id, out _); throw; }
        finally { _writeLock.Release(); }
        var reply = await tcs.Task.WaitAsync(ct);
        if (reply.TryGetProperty("result", out var r) && r.GetString() == "error")
            throw new DibsProtocolException(
                reply.GetProperty("code").GetString() ?? "unknown",
                reply.TryGetProperty("message", out var m) ? m.GetString() : null,
                reply.TryGetProperty("hint", out var h) ? h.GetString() : null,
                reply.TryGetProperty("retry_after_ms", out var ra) && ra.TryGetInt64(out var ram) ? ram : 0);
        return reply;
    }

    private static JsonObject ActorJson(DibsActor a)
    {
        var o = new JsonObject { ["id"] = a.Id, ["kind"] = a.Kind };
        if (a.Principal is not null) o["principal"] = a.Principal;
        return o;
    }

    private static JsonArray Strings(IEnumerable<string> s) => new(s.Select(x => (JsonNode)x).ToArray());

    private static DibsClaim Claim(JsonElement r) => new(
        r.GetProperty("result").GetString()!,
        r.TryGetProperty("token", out var t) ? t.GetInt64() : 0,
        r.TryGetProperty("expires_at", out var e) ? e.GetInt64() : 0,
        r.TryGetProperty("position", out var p) ? p.GetInt32() : 0,
        r.TryGetProperty("owner", out var o) && o.ValueKind == JsonValueKind.Object
            ? new DibsActor(o.GetProperty("id").GetString() ?? "", o.GetProperty("kind").GetString() ?? "",
                o.TryGetProperty("principal", out var pr) ? pr.GetString() : null)
            : null,
        r.TryGetProperty("expires_in_ms", out var ei) ? ei.GetInt64() : 0,
        r.TryGetProperty("queue_depth", out var qd) ? qd.GetInt32() : 0);

    /// <summary>Owner, or queued (then await <see cref="GrantedAsync"/>), or with <c>wait: false</c> busy.</summary>
    public async Task<DibsClaim> AcquireAsync(string key, DibsActor actor, int windowMs,
        string cls = "long", string[]? intent = null, string urgency = "normal", CancellationToken ct = default,
        bool wait = true)
    {
        var req = new JsonObject
        {
            ["op"] = "acquire", ["key"] = key, ["actor"] = ActorJson(actor),
            ["window_ms"] = windowMs, ["class"] = cls,
        };
        if (urgency != "normal") req["urgency"] = urgency;
        if (!wait) req["wait"] = false;
        if (intent is not null) req["intent"] = Strings(intent);
        return Claim(await RequestAsync(req, ct));
    }

    /// <summary>All or nothing, never queues (ADR 0014): the reply is <c>owners</c> or <c>busy_many</c>.</summary>
    public async Task<JsonElement> AcquireManyAsync(IEnumerable<string> keys, DibsActor actor, int windowMs,
        string cls = "long", string[]? intent = null, string urgency = "normal", CancellationToken ct = default)
    {
        var req = new JsonObject
        {
            ["op"] = "acquire_many", ["keys"] = Strings(keys), ["actor"] = ActorJson(actor),
            ["window_ms"] = windowMs, ["class"] = cls,
        };
        if (urgency != "normal") req["urgency"] = urgency;
        if (intent is not null) req["intent"] = Strings(intent);
        return await RequestAsync(req, ct);
    }

    /// <summary>Lease renewal; also the ack after a grant.</summary>
    public async Task<DibsClaim> RenewAsync(string key, long token, CancellationToken ct = default) =>
        Claim(await RequestAsync(new JsonObject { ["op"] = "renew", ["key"] = key, ["token"] = token }, ct));

    public async Task ReleaseAsync(string key, long token, DibsChange? change = null,
        string? idempotencyKey = null, CancellationToken ct = default)
    {
        var req = new JsonObject { ["op"] = "release", ["key"] = key, ["token"] = token };
        if (change is not null)
            req["change"] = new JsonObject { ["version"] = change.Version, ["fields"] = Strings(change.Fields) };
        if (idempotencyKey is not null) req["idempotency_key"] = idempotencyKey;
        await RequestAsync(req, ct);
    }

    public Task LeaveAsync(string key, long token, CancellationToken ct = default) =>
        RequestAsync(new JsonObject { ["op"] = "leave", ["key"] = key, ["token"] = token }, ct);

    public async Task<long> ReserveAsync(string op, string key, long token, TimeSpan duration, CancellationToken ct = default)
    {
        if (duration <= TimeSpan.Zero) throw new ArgumentOutOfRangeException(nameof(duration), "duration must be positive");
        var r = await RequestAsync(new JsonObject { ["op"] = op, ["key"] = key, ["token"] = token,
            ["duration_ms"] = Math.Max(1L, (long)duration.TotalMilliseconds) }, ct);
        return r.GetProperty("expires_at").GetInt64();
    }

    public Task BreakAsync(string key, CancellationToken ct = default) => BreakAsync(key, null, ct);

    public Task BreakAsync(string key, long? then, CancellationToken ct = default)
    {
        var req = new JsonObject { ["op"] = "break", ["key"] = key };
        if (then is { } t) req["then"] = t;
        return RequestAsync(req, ct);
    }

    public Task RequestTurnAsync(string key, long token, DibsActor by, string? reason, TimeSpan? need, CancellationToken ct = default)
    {
        var req = new JsonObject { ["op"] = "request_turn", ["key"] = key, ["token"] = token, ["actor"] = ActorJson(by) };
        if (reason is not null) req["reason"] = reason;
        if (need is { } n) req["need_ms"] = Math.Max(1L, (long)n.TotalMilliseconds);
        return RequestAsync(req, ct);
    }

    public Task DeclineTurnAsync(string key, long token, long to, string? note, CancellationToken ct = default)
    {
        var req = new JsonObject { ["op"] = "decline_turn", ["key"] = key, ["token"] = token, ["to"] = to };
        if (note is not null) req["note"] = note;
        return RequestAsync(req, ct);
    }

    public async Task<IReadOnlyList<DibsOpenRequest>> RequestsAsync(string? prefix, CancellationToken ct = default)
    {
        var req = new JsonObject { ["op"] = "requests" };
        if (prefix is not null) req["prefix"] = prefix;
        var r = await RequestAsync(req, ct);
        var list = new List<DibsOpenRequest>();
        if (!r.TryGetProperty("requests", out var arr)) return list;
        foreach (var q in arr.EnumerateArray())
        {
            var t = q.GetProperty("request");
            TimeSpan? Ms(JsonElement e, string name) =>
                e.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.Number ? TimeSpan.FromMilliseconds(v.GetInt64()) : null;
            string? Str(JsonElement e, string name) =>
                e.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.String ? v.GetString() : null;
            list.Add(new DibsOpenRequest(q.GetProperty("key").GetString()!, q.GetProperty("token").GetInt64(), q.GetProperty("waiter").GetString()!,
                new DibsTurnRequest(t.GetProperty("actor").GetString()!, Str(t, "reason"), Ms(t, "need_ms"),
                    t.GetProperty("at").GetInt64(), t.GetProperty("expires_at").GetInt64()),
                Str(q, "owner"), Ms(q, "reserved_ms_left")));
        }
        return list;
    }

    public Task DelegateAsync(string key, long ownerToken, long toToken, CancellationToken ct = default) =>
        RequestAsync(new JsonObject { ["op"] = "delegate", ["key"] = key, ["token"] = ownerToken, ["to"] = toToken }, ct);

    /// <summary>Read presence. Also subscribes this connection to the key's events.</summary>
    public async Task<DibsClaim> ObserveAsync(string key, DibsActor actor, int windowMs,
        string[]? fields = null, CancellationToken ct = default)
    {
        var req = new JsonObject
        {
            ["op"] = "observe", ["key"] = key, ["actor"] = ActorJson(actor), ["window_ms"] = windowMs,
        };
        if (fields is not null) req["fields"] = Strings(fields);
        return Claim(await RequestAsync(req, ct));
    }

    /// <summary>The key's record, or a JSON null element if the key is idle.</summary>
    /// <summary>The server's answer to a ping: <c>now</c> (its clock, ms); on a cluster node also <c>role</c> and <c>leader</c>.</summary>
    public async Task<JsonElement> PingAsync(CancellationToken ct = default) =>
        await RequestAsync(new JsonObject { ["op"] = "ping" }, ct);

    public async Task<JsonElement> StatusAsync(string key, CancellationToken ct = default) =>
        (await RequestAsync(new JsonObject { ["op"] = "status", ["key"] = key }, ct)).GetProperty("record");

    /// <summary>The waiters in promotion order: <c>{token, actor, class, urgency, effective, why}</c>.</summary>
    public async Task<JsonElement> QueueAsync(string key, CancellationToken ct = default)
    {
        var r = await RequestAsync(new JsonObject { ["op"] = "status", ["key"] = key }, ct);
        return r.TryGetProperty("queue", out var q) ? q.Clone() : JsonDocument.Parse("[]").RootElement.Clone();
    }

    public async Task<Dictionary<string, JsonElement>> StatusManyAsync(IEnumerable<string> keys, CancellationToken ct = default)
    {
        var r = await RequestAsync(new JsonObject { ["op"] = "status_many", ["keys"] = Strings(keys) }, ct);
        var d = new Dictionary<string, JsonElement>();
        foreach (var p in r.GetProperty("records").EnumerateObject()) d[p.Name] = p.Value;
        return d;
    }

    /// <summary>The recorded outcome of a release, or null if unknown/expired.</summary>
    public async Task<JsonElement?> OutcomeAsync(string idempotencyKey, CancellationToken ct = default)
    {
        var r = await RequestAsync(new JsonObject { ["op"] = "outcome", ["idempotency_key"] = idempotencyKey }, ct);
        var o = r.GetProperty("outcome");
        return o.ValueKind == JsonValueKind.Null ? null : o;
    }

    public Task ReprioritizeAsync(string key, long token, string urgency, DibsActor by, CancellationToken ct = default) =>
        RequestAsync(new JsonObject { ["op"] = "reprioritize", ["key"] = key, ["token"] = token, ["urgency"] = urgency, ["actor"] = ActorJson(by) }, ct);

    public Task SetPolicyAsync(string prefix, long? cutinCapMs, long? ageToHighMs, bool remove, CancellationToken ct = default, long? reserveMaxTotalMs = null)
    {
        var req = new JsonObject { ["op"] = "set_policy", ["prefix"] = prefix };
        if (!remove)
        {
            var p = new JsonObject();
            if (cutinCapMs is { } c) p["cutin_cap_ms"] = c;
            if (ageToHighMs is { } a) p["age_to_high_ms"] = a;
            if (reserveMaxTotalMs is { } t) p["reserve_max_total_ms"] = t;
            req["policy"] = p;
        }
        return RequestAsync(req, ct);
    }

    public Task UnwatchAsync(string key, CancellationToken ct = default) =>
        RequestAsync(new JsonObject { ["op"] = "unwatch", ["key"] = key }, ct);

    /// <summary>Anonymous subscription. Returns the reply ("ok" or "gap"; gap carries "seq").</summary>
    public Task<JsonElement> WatchAsync(string key, long? since = null, CancellationToken ct = default)
    {
        var req = new JsonObject { ["op"] = "watch", ["key"] = key };
        if (since is not null) req["since"] = since;
        return RequestAsync(req, ct);
    }

    /// <summary>Completes with the granted event for <paramref name="token"/> (safe to call late).</summary>
    public async Task<JsonElement> GrantedAsync(long token, CancellationToken ct = default)
    {
        var g = await Grant(token).Task.WaitAsync(ct);
        _grants.TryRemove(token, out _);
        return g;
    }

    public async ValueTask DisposeAsync()
    {
        _tcp.Dispose();
        try { await _reader; } catch { }
        _writeLock.Dispose();
    }
}
