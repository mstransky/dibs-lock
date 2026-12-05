using System.Collections.Concurrent;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Dibs.AspNetCore;

/// <summary>How much of the client the exposed HTTP API serves. See <c>docs/sdk-spec.md</c> ("Exposed API").</summary>
public enum DibsExpose
{
    /// <summary>Nothing (default).</summary>
    Off,
    /// <summary>ping, status, status-many, queue, outcome, poll and the live observe stream.</summary>
    Read,
    /// <summary>Read, plus hold (with heartbeat, report, delegate, release), reprioritize, request-turn, decline and policy.</summary>
    All,
}

/// <summary>
/// Leases taken over HTTP. This object renews them with Dibs and releases one when its caller stops sending heartbeats
/// for <see cref="DibsOptions.ExposeLeaseTtl"/>, or when it is lost.
/// </summary>
public sealed class DibsApiLeases : IAsyncDisposable
{
    internal sealed class Held(Lease lease, string owner)
    {
        public Lease Lease { get; } = lease;
        public string Owner { get; } = owner;
        public long Touched = Environment.TickCount64;
    }

    private readonly ConcurrentDictionary<string, Held> _held = new();
    private readonly Timer _reaper;
    private readonly long _ttlMs;

    public DibsApiLeases(Microsoft.Extensions.Options.IOptions<DibsOptions> options)
    {
        _ttlMs = (long)options.Value.ExposeLeaseTtl.TotalMilliseconds;
        var every = TimeSpan.FromMilliseconds(Math.Max(100, _ttlMs / 4));
        _reaper = new Timer(_ => _ = ReapAsync(), null, every, every);
    }

    internal string Add(Lease lease, string owner)
    {
        var id = Convert.ToHexString(RandomNumberGenerator.GetBytes(16)).ToLowerInvariant();
        _held[id] = new Held(lease, owner);
        return id;
    }

    internal Held? Get(string id) => _held.TryGetValue(id, out var h) ? h : null;

    internal async Task<bool> RemoveAsync(string id)
    {
        if (!_held.TryRemove(id, out var h)) return false;
        await h.Lease.DisposeAsync();
        return true;
    }

    private async Task ReapAsync()
    {
        var now = Environment.TickCount64;
        foreach (var (id, h) in _held)
            if (now - Interlocked.Read(ref h.Touched) > _ttlMs || h.Lease.IsLost)
                try { await RemoveAsync(id); } catch (Exception) { /* it expires by itself */ }
    }

    public async ValueTask DisposeAsync()
    {
        await _reaper.DisposeAsync();
        foreach (var id in _held.Keys)
            try { await RemoveAsync(id); } catch (Exception) { /* it expires by itself */ }
    }
}

public static class DibsApiExtensions
{
    private static readonly string[] ActorKinds = ["human", "assisted", "autonomous", "code"];

    /// <summary>
    /// Serve the Dibs client as an HTTP API under <see cref="DibsOptions.ExposePath"/> when <see cref="DibsOptions.Expose"/>
    /// is <c>Read</c> or <c>All</c>; does nothing when it is <c>Off</c>. Put your own authentication in front (chain
    /// <c>RequireAuthorization()</c> on the result); the actor is <see cref="DibsOptions.Actor"/>.
    /// </summary>
    public static RouteGroupBuilder? MapDibsApi(this IEndpointRouteBuilder app)
    {
        var opt = app.ServiceProvider.GetRequiredService<DibsGateway>().Options;
        if (opt.Expose == DibsExpose.Off) return null;
        // handlers say Task<IResult> on purpose: "async h => await X" would also fit RequestDelegate, and the reply would be dropped
        var g = app.MapGroup(opt.ExposePath);
        var all = opt.Expose == DibsExpose.All;

        g.MapGet("/ping", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
        {
            var o = new JsonObject();
            Merge(o, await ((DibsClient)c).PingAsync(h.RequestAborted));
            return Ok(o);
        }));
        g.MapGet("/status", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
            Ok(new JsonObject { ["record"] = Node(await c.StatusAsync(Need(h, "key"), h.RequestAborted)) })));
        g.MapGet("/status-many", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
        {
            var recs = await c.StatusManyAsync(h.Request.Query["key"].Select(x => x!).ToList(), h.RequestAborted);
            var o = new JsonObject();
            foreach (var (k, v) in recs) o[k] = Node(v);
            return Ok(new JsonObject { ["records"] = o });
        }));
        g.MapGet("/queue", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
            Ok(new JsonObject { ["queue"] = Node(await c.QueueAsync(Need(h, "key"), h.RequestAborted)) })));
        g.MapGet("/outcome", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
            Ok(new JsonObject { ["outcome"] = Node(await c.OutcomeAsync(Need(h, "idempotency_key"), h.RequestAborted)) })));
        g.MapGet("/reservation", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
        {
            var x = await c.ReservationAsync(Need(h, "key"), h.RequestAborted);
            return Ok(new JsonObject { ["reservation"] = x is null ? null : new JsonObject
            {
                ["key"] = x.Key, ["token"] = x.Token, ["expires_at"] = x.ExpiresAt, ["first_at"] = x.FirstAt,
                ["remaining_ms"] = x.Remaining is { } r ? (long)r.TotalMilliseconds : null,
            } });
        }));
        g.MapPost("/poll", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
        {
            var b = await Body(h);
            var keys = Strings(b["keys"]);
            var last = new Dictionary<string, string>();
            if (b["last"] is JsonObject lo) foreach (var (k, v) in lo) last[k] = v?.ToString() ?? "";
            var r = await c.PollAsync(keys, last, h.RequestAborted);
            var changed = new JsonObject();
            foreach (var (k, v) in r.Changed) changed[k] = v is null ? null : Node(v.Value);
            var state = new JsonObject();
            foreach (var (k, v) in r.State) state[k] = v;
            return Ok(new JsonObject { ["changed"] = changed, ["state"] = state });
        }));
        g.MapGet("/observe", async Task<IResult> (HttpContext h) => await ObserveAsync(h));

        if (all)
        {
            g.MapPost("/hold", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
            {
                var b = await Body(h);
                var key = Str(b, "key");
                var o = new HoldOptions
                {
                    Actor = a,
                    Queue = b["queue"]?.GetValue<bool>() ?? false,
                    Window = b["window_ms"] is { } w ? TimeSpan.FromMilliseconds(w.GetValue<long>()) : opt.Window,
                    WaitTimeout = b["wait_timeout_ms"] is { } t ? TimeSpan.FromMilliseconds(t.GetValue<long>()) : null,
                    Urgency = b["urgency"]?.GetValue<string>() == "high" ? Urgency.High : Urgency.Normal,
                    Class = b["short_work"]?.GetValue<bool>() == true ? LeaseClass.Short : LeaseClass.Long,
                    Intent = b["intent"] is null ? null : Strings(b["intent"]).ToArray(),
                };
                var lease = await c.HoldAsync(key, o, h.RequestAborted);
                var id = h.RequestServices.GetRequiredService<DibsApiLeases>().Add(lease, a.Id);
                return Ok(new JsonObject { ["lease"] = id, ["key"] = key, ["token"] = lease.Token, ["idempotency_key"] = lease.IdempotencyKey });
            }));
            g.MapPost("/leases/{id}/{action}", async Task<IResult> (HttpContext h, string id, string action) => await OnLease(h, id, action));
            g.MapDelete("/leases/{id}", async Task<IResult> (HttpContext h, string id) => await OnLease(h, id, null));
            g.MapPost("/reservations/{action}", async Task<IResult> (HttpContext h, string action) => await OnReservation(h, action));
            g.MapPost("/reprioritize", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
            {
                var b = await Body(h);
                await c.ReprioritizeAsync(Str(b, "key"), Long(b, "token"), Str(b, "urgency") == "high" ? Urgency.High : Urgency.Normal, a, h.RequestAborted);
                return Ok(new JsonObject { ["ok"] = true });
            }));
            g.MapPost("/request-turn", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
            {
                var b = await Body(h);
                await c.RequestTurnAsync(Str(b, "key"), Long(b, "token"), b["reason"]?.GetValue<string>(),
                    b["need_ms"] is { } n ? TimeSpan.FromMilliseconds(n.GetValue<long>()) : null, a, h.RequestAborted);
                return Ok(new JsonObject { ["ok"] = true });
            }));
            g.MapPut("/policy", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
            {
                var b = await Body(h);
                await c.SetPolicyAsync(Str(b, "prefix"),
                    b["cutin_cap_ms"] is { } cap ? TimeSpan.FromMilliseconds(cap.GetValue<long>()) : null,
                    b["age_to_high_ms"] is { } age ? TimeSpan.FromMilliseconds(age.GetValue<long>()) : null, h.RequestAborted,
                    b["reserve_max_total_ms"] is { } tot ? TimeSpan.FromMilliseconds(tot.GetValue<long>()) : null);
                return Ok(new JsonObject { ["ok"] = true });
            }));
            g.MapDelete("/policy", async Task<IResult> (HttpContext h) => await Guarded(h, async (c, a) =>
            {
                await c.RemovePolicyAsync(Need(h, "prefix"), h.RequestAborted);
                return Ok(new JsonObject { ["ok"] = true });
            }));
        }
        else
        {
            g.MapMethods("/{*rest}", ["POST", "PUT", "DELETE"], () => Error(403, "not_exposed", "this route changes records; set Expose to All to serve it."));
        }
        return g;
    }

    // ---- leases ----------------------------------------------------------------

    private static Task<IResult> OnLease(HttpContext h, string id, string? action) => Guarded(h, async (c, a) =>
    {
        var leases = h.RequestServices.GetRequiredService<DibsApiLeases>();
        var held = leases.Get(id);
        if (held is null) return Error(404, "unknown_lease", "that lease was released, lost or timed out; hold again.");
        if (held.Owner != a.Id) return Error(403, "not_your_lease", "only the actor that took this lease may use it.");
        Interlocked.Exchange(ref held.Touched, Environment.TickCount64);
        switch (action)
        {
            case null:
                await leases.RemoveAsync(id);
                return Ok(new JsonObject { ["released"] = true });
            case "heartbeat":
                return Ok(new JsonObject { ["ok"] = !held.Lease.IsLost, ["lost"] = held.Lease.IsLost, ["reason"] = held.Lease.LostReason?.Message });
            case "report":
            {
                var b = await Body(h);
                held.Lease.Report(b["version"]?.ToString() ?? throw new ArgumentException("'version' is required"), Strings(b["fields"]));
                return Ok(new JsonObject { ["ok"] = true });
            }
            case "reserve":
            {
                var res = await held.Lease.ReserveAsync(Duration(await Body(h)), h.RequestAborted);
                await leases.RemoveAsync(id); // the reservation outlives this adapter lease (disposing the lease is now a no-op)
                return Ok(new JsonObject { ["key"] = res.Key, ["token"] = res.Token, ["expires_at"] = res.ExpiresAt });
            }
            case "delegate":
                await held.Lease.DelegateAsync(Long(await Body(h), "to"), h.RequestAborted);
                return Ok(new JsonObject { ["ok"] = true });
            case "decline":
            {
                var b = await Body(h);
                await c.DeclineTurnAsync(held.Lease.Key, held.Lease.Token, Long(b, "to"), b["note"]?.GetValue<string>(), h.RequestAborted);
                return Ok(new JsonObject { ["ok"] = true });
            }
            default:
                return Error(404, "not_found", "no such lease route");
        }
    });

    /// <summary>A stored reservation has no lease here: the token plus the actor it was issued to is the proof, from any device.</summary>
    private static Task<IResult> OnReservation(HttpContext h, string action) => Guarded(h, async (c, a) =>
    {
        if (action is not ("extend" or "release")) return Error(404, "not_found", "no such reservation route");
        var b = await Body(h);
        var key = Str(b, "key");
        var token = Long(b, "token");
        var rec = await c.StatusAsync(key, h.RequestAborted);
        if (rec.ValueKind != JsonValueKind.Object || !rec.TryGetProperty("owner", out var o) || o.ValueKind != JsonValueKind.Object
            || o.GetProperty("token").GetInt64() != token)
            return Error(404, "unknown_token", "that token does not hold this key any more; it ended or was released.");
        if (o.GetProperty("actor").GetProperty("id").GetString() != a.Id)
            return Error(403, "not_your_lease", "only the actor the reservation was issued to may use it.");
        if (action == "extend")
        {
            var res = await c.ExtendAsync(key, token, Duration(b), h.RequestAborted);
            return Ok(new JsonObject { ["key"] = key, ["token"] = token, ["expires_at"] = res.ExpiresAt });
        }
        var change = b["version"] is { } v ? new DibsChange(v.ToString(), Strings(b["fields"]).ToArray()) : null;
        await c.ReleaseAsync(key, token, change, h.RequestAborted);
        return Ok(new JsonObject { ["released"] = true });
    });

    private static TimeSpan Duration(JsonObject b) =>
        TimeSpan.FromMilliseconds(Long(b, "duration_ms") is > 0 and var ms ? ms : throw new ArgumentException("'duration_ms' must be a positive number of milliseconds"));

    // ---- observe (server-sent events) ----------------------------------------------

    private static async Task<IResult> ObserveAsync(HttpContext h)
    {
        var actor = Actor(h, out var bad);
        if (bad is not null) return bad;
        string key;
        try { key = Need(h, "key"); } catch (ArgumentException e) { return Error(400, "bad_request", e.Message); }
        var fields = h.Request.Query["fields"].SelectMany(f => (f ?? "").Split(',', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries)).ToArray();

        IDibsClient client;
        try { client = await h.RequestServices.GetRequiredService<DibsGateway>().ClientAsync(h.RequestAborted); }
        catch (DibsUnavailableException) { return Unavailable(h); }

        var res = h.Response;
        res.StatusCode = 200;
        res.ContentType = "text/event-stream";
        res.Headers.CacheControl = "no-cache";
        res.Headers["X-Accel-Buffering"] = "no";
        var write = new SemaphoreSlim(1, 1);
        var ready = new TaskCompletionSource();
        string? last = null;
        var first = true;
        var ct = h.RequestAborted;

        async Task Emit(string name, JsonNode? data)
        {
            await write.WaitAsync(ct);
            try
            {
                await res.WriteAsync($"event: {name}\ndata: {(data?.ToJsonString() ?? "null")}\n\n", Encoding.UTF8, ct);
                await res.Body.FlushAsync(ct);
            }
            finally { write.Release(); }
        }
        async Task Owner()
        {
            try
            {
                var id = OwnerOf(await client.StatusAsync(key, ct));
                bool changed;
                lock (write) { changed = first || id != last; first = false; last = id; }
                if (changed) await Emit("owner", new JsonObject { ["owner"] = id });
            }
            catch (DibsException) { /* the next tick tries again */ }
        }

        await using var ob = await client.ObserveAsync(key, fields.Length == 0 ? null : fields, async e =>
        {
            await ready.Task.WaitAsync(TimeSpan.FromSeconds(5), ct).ConfigureAwait(false);
            switch (e.Name)
            {
                case "queue_changed":
                    await Emit("queue", new JsonObject
                    {
                        ["depth"] = Node(e.Raw, "depth"), ["queue"] = Node(e.Raw, "queue"), ["bypassed_by"] = Node(e.Raw, "bypassed_by"),
                    });
                    break;
                case "changed":
                {
                    var m = new JsonObject { ["by"] = e.Token };
                    if (e.Change is { } c) { m["version"] = c.Version; m["fields"] = new JsonArray(c.Fields.Select(f => (JsonNode?)f).ToArray()); }
                    await Emit("changed", m);
                    break;
                }
                case "viewer_joined" or "viewer_left":
                    await Emit("presence", JsonNode.Parse(e.Raw.GetRawText()));
                    return;
            }
            await Owner();
        }, onGap: async () =>
        {
            try { await Emit("reload", Node(await client.StatusAsync(key, ct))); } catch (DibsException) { await Emit("reload", null); }
            await Owner();
        }, window: TimeSpan.FromSeconds(15), ct: ct);

        try
        {
            var rec = await client.StatusAsync(key, ct);
            lock (write) { first = false; last = OwnerOf(rec); }
            await Emit("hello", new JsonObject { ["record"] = Node(rec), ["queue"] = Node(await client.QueueAsync(key, ct)) });
            ready.TrySetResult();
            for (var tick = 1; !ct.IsCancellationRequested; tick++)
            {
                await Task.Delay(1000, ct);
                if (tick % 2 == 0) await Owner();
                else { await write.WaitAsync(ct); try { await res.WriteAsync(": keep-alive\n\n", ct); await res.Body.FlushAsync(ct); } finally { write.Release(); } }
            }
        }
        catch (OperationCanceledException) { /* the browser left */ }
        catch (IOException) { /* the browser left */ }
        finally { ready.TrySetResult(); }
        return Results.Empty;
    }

    // ---- plumbing --------------------------------------------------------------------

    private static async Task<IResult> Guarded(HttpContext h, Func<IDibsClient, DibsActor, Task<IResult>> body)
    {
        var actor = Actor(h, out var bad);
        if (bad is not null) return bad;
        try
        {
            var client = await h.RequestServices.GetRequiredService<DibsGateway>().ClientAsync(h.RequestAborted);
            return await body(client, actor);
        }
        catch (DibsBusyException b)
        {
            h.Response.Headers.RetryAfter = Math.Max(1, (b.ExpiresInMs + 999) / 1000).ToString();
            return Results.Json(new JsonObject
            {
                ["error"] = "locked", ["code"] = "locked",
                ["hint"] = "another actor owns this record; retry after expires_in_ms, or send queue:true to wait in line.",
                ["key"] = b.Key,
                ["owner"] = b.Owner is null ? null : new JsonObject { ["id"] = b.Owner.Id, ["kind"] = b.Owner.Kind },
                ["expires_in_ms"] = b.ExpiresInMs, ["queue_depth"] = b.QueueDepth,
            }, statusCode: 423);
        }
        catch (DibsWaitTimeoutException)
        {
            h.Response.Headers.RetryAfter = "1";
            return Error(423, "wait_timeout", "the record stayed busy for the whole wait; retry shortly.");
        }
        catch (DibsUnavailableException) { return Unavailable(h); }
        catch (DibsProtocolException e) { return Error(409, e.Code, e.Hint ?? e.Message); }
        catch (Exception e) when (e is ArgumentException or JsonException or InvalidOperationException or FormatException)
        {
            return Error(400, "bad_request", e.Message);
        }
    }

    private static IResult Unavailable(HttpContext h)
    {
        h.Response.Headers.RetryAfter = "1";
        return Error(503, "dibs_unavailable", "the Dibs server cannot be reached (fail closed); retry shortly.");
    }

    private static DibsActor Actor(HttpContext h, out IResult? bad)
    {
        var a = h.RequestServices.GetRequiredService<DibsGateway>().Options.Actor(h);
        bad = ActorKinds.Contains(a.Kind) ? null
            : Error(400, "bad_actor_kind", $"'{a.Kind}' is not an actor kind; send X-Dibs-Actor-Kind as one of: {string.Join(", ", ActorKinds)}.");
        return a;
    }

    private static IResult Ok(JsonObject body) => Results.Json(body);

    private static IResult Error(int status, string code, string hint) =>
        Results.Json(new JsonObject { ["error"] = code, ["code"] = code, ["hint"] = hint }, statusCode: status);

    private static string Need(HttpContext h, string name) =>
        h.Request.Query[name].FirstOrDefault() is { Length: > 0 } v ? v : throw new ArgumentException($"query parameter '{name}' is required");

    private static async Task<JsonObject> Body(HttpContext h)
    {
        using var r = new StreamReader(h.Request.Body, Encoding.UTF8);
        var text = await r.ReadToEndAsync();
        if (string.IsNullOrWhiteSpace(text)) return new JsonObject();
        return JsonNode.Parse(text) as JsonObject ?? throw new ArgumentException("the body must be a JSON object");
    }

    private static string Str(JsonObject b, string name) =>
        b[name]?.GetValue<string>() is { Length: > 0 } v ? v : throw new ArgumentException($"'{name}' is required");

    private static long Long(JsonObject b, string name) =>
        b[name] is { } v ? v.GetValue<long>() : throw new ArgumentException($"'{name}' is required");

    private static List<string> Strings(JsonNode? n) =>
        n is null ? [] : n is JsonArray a ? a.Select(x => x?.ToString() ?? "").ToList() : throw new ArgumentException("expected a list of strings");

    private static JsonNode? Node(JsonElement? e) => e is { ValueKind: not (JsonValueKind.Null or JsonValueKind.Undefined) } v ? JsonNode.Parse(v.GetRawText()) : null;

    private static JsonNode? Node(JsonElement raw, string name) => raw.TryGetProperty(name, out var v) ? Node(v) : null;

    private static string? OwnerOf(JsonElement rec) =>
        rec.ValueKind == JsonValueKind.Object && rec.TryGetProperty("owner", out var o) && o.ValueKind == JsonValueKind.Object
        && o.TryGetProperty("actor", out var a) && a.TryGetProperty("id", out var id) ? id.GetString() : null;

    private static void Merge(JsonObject into, JsonElement from)
    {
        if (from.ValueKind != JsonValueKind.Object) return;
        foreach (var p in from.EnumerateObject())
            if (p.Name is not ("id" or "result")) into[p.Name] = JsonNode.Parse(p.Value.GetRawText());
    }
}
