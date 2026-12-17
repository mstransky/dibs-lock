using System.Collections.Concurrent;
using System.Net.Sockets;
using System.Text.Json;

namespace Dibs;

public interface IDibsClient : IAsyncDisposable
{
    /// <summary>Waits for the key, then returns a held lease. Dispose it to release.</summary>
    Task<Lease> HoldAsync(string key, HoldOptions? options = null, CancellationToken ct = default);

    /// <summary>Callback form: runs <paramref name="body"/> while holding, releases in finally.</summary>
    Task HoldAsync(string key, HoldOptions options, Func<Lease, Task> body, CancellationToken ct = default);

    /// <summary>
    /// Hold every key, or none. Tries the keys in sorted order without waiting; on the first busy key it gives back the
    /// ones it took and throws <see cref="DibsBusyAllException"/>, which names every blocked key and its owner. The call
    /// only ever gives back what it took itself: a key this client already holds, and a key the same actor already holds
    /// through another client or process, are returned as they are and never released by the undo or by the callback form.
    /// Not atomic: others may see part of the set for a moment, and if this process dies half way the taken keys lapse
    /// with their window. A set is never queued (waiting for several keys can deadlock), so <c>Queue</c> is ignored.
    /// Duplicates count once; at most <see cref="DibsClient.HoldAllMaxKeys"/> keys. The leases come back in sorted key order.
    /// </summary>
    Task<IReadOnlyList<Lease>> HoldAllAsync(IEnumerable<string> keys, HoldOptions? options = null, CancellationToken ct = default);

    /// <summary>Callback form of <see cref="HoldAllAsync"/>: runs <paramref name="body"/> while holding every key, releases the ones this call took in finally.</summary>
    Task HoldAllAsync(IEnumerable<string> keys, HoldOptions options, Func<IReadOnlyList<Lease>, Task> body, CancellationToken ct = default);

    /// <summary>Read presence on a key. Dispose the result to leave.</summary>
    Task<IAsyncDisposable> ObserveAsync(string key, string[]? fields, IDibsObserver handler,
        TimeSpan? window = null, CancellationToken ct = default);

    /// <summary>The key's record, or a JSON null element if the key is idle.</summary>
    Task<JsonElement> StatusAsync(string key, CancellationToken ct = default);
    Task<IReadOnlyDictionary<string, JsonElement>> StatusManyAsync(IEnumerable<string> keys, CancellationToken ct = default);
    /// <summary>The waiters in promotion order (who gets the key next): <c>{token, actor, class, urgency, effective, why}</c>,
    /// <c>why</c> being urgent, aged, cut_in or fifo. <c>StatusAsync(key)</c>'s queue is the same people in arrival order.</summary>
    Task<JsonElement> QueueAsync(string key, CancellationToken ct = default);
    /// <summary>Override the cut-in cap and the aging time for every key under <paramref name="prefix"/> (the longest matching
    /// prefix wins; null fields use the server value; an aging time of 0 switches aging off). An operator action: in your
    /// app, check who may call it.</summary>
    Task SetPolicyAsync(string prefix, TimeSpan? cutinCap = null, TimeSpan? ageToHigh = null, CancellationToken ct = default, TimeSpan? reserveMaxTotal = null);
    /// <summary>Remove the override for <paramref name="prefix"/>.</summary>
    Task RemovePolicyAsync(string prefix, CancellationToken ct = default);
    /// <summary>Make the lease <paramref name="token"/> on <paramref name="key"/> an offline reservation of <paramref name="duration"/>
    /// (see <see cref="Lease.ReserveAsync"/>).</summary>
    Task<DibsReservation> ReserveAsync(string key, long token, TimeSpan duration, CancellationToken ct = default);
    /// <summary>Move the end of a reservation to <paramref name="duration"/> from now. It never moves earlier and is cut at the total
    /// limit (<see cref="DibsProtocolException"/> code limit_exceeded when that is used up). Call it when you come back. Only the
    /// actor the token was issued to may use it, from any device.</summary>
    Task<DibsReservation> ExtendAsync(string key, long token, TimeSpan duration, CancellationToken ct = default);
    /// <summary>One heartbeat from a stored key and token (a lease from <see cref="Lease.DetachAsync"/>, or any claim you hold): moves the
    /// end to now plus the window you asked for at acquire and returns the new end (server epoch ms). It takes no window, the server
    /// keeps it. <see cref="DibsProtocolException"/> code unknown_token or not_owner means the hold is gone; a claim that is only
    /// queued or viewing is not a hold and gets not_owner too. Call it about every third of the window.</summary>
    Task<long> RenewAsync(string key, long token, CancellationToken ct = default);
    /// <summary>Give the key back from a stored key and token (a reservation you come back to). Pass the version you saved so watchers see it.</summary>
    Task ReleaseAsync(string key, long token, DibsChange? change = null, CancellationToken ct = default);
    /// <summary>End the hold on <paramref name="key"/>, a lease or a reservation, whoever holds it. An administrator action: needs the
    /// +break capability; code unknown_token when nobody holds the key. The audit log names who broke it.</summary>
    Task BreakAsync(string key, CancellationToken ct = default);
    /// <summary>Like <see cref="BreakAsync(string, CancellationToken)"/>, and <paramref name="then"/> (a queued token) goes next, not the first in line
    /// (null: the usual order). Code not_queued when it is not waiting.</summary>
    Task BreakAsync(string key, long? then, CancellationToken ct = default);
    /// <summary>A waiter asks the owner for a turn (ADR 0013). <paramref name="token"/> is the waiter's own (from <see cref="QueueAsync"/>).
    /// Nothing is taken from anyone: the owner accepts with the lease's delegate call or declines with <see cref="DeclineTurnAsync"/>, and a
    /// silent owner lets it lapse. One open request per claim; a new one replaces it after the server's gap (code limit_exceeded if too soon or
    /// the reason is too long). <paramref name="by"/> is who asks: a human may ask for an agent.</summary>
    Task RequestTurnAsync(string key, long token, string? reason = null, TimeSpan? need = null, DibsActor? by = null, CancellationToken ct = default);
    /// <summary>The owner (<paramref name="token"/>) declines the request of the waiter <paramref name="to"/>, with an optional note the waiter sees.</summary>
    Task DeclineTurnAsync(string key, long token, long to, string? note = null, CancellationToken ct = default);
    /// <summary>Open requests for turns on keys under <paramref name="prefix"/> (null: all keys), oldest first. An administrator call: needs +break.</summary>
    Task<IReadOnlyList<DibsOpenRequest>> RequestsAsync(string? prefix = null, CancellationToken ct = default);
    /// <summary>The offline reservation on <paramref name="key"/> with the time left, or null when it is free or held by a plain lease.</summary>
    Task<DibsReservation?> ReservationAsync(string key, CancellationToken ct = default);
    /// <summary>Change a waiter's urgency (any caller may; <paramref name="token"/> comes from <see cref="QueueAsync"/>).
    /// Only queued claims can be changed: anything else is a <see cref="DibsProtocolException"/> with code not_queued.</summary>
    Task ReprioritizeAsync(string key, long token, Urgency urgency, DibsActor? by = null, CancellationToken ct = default);
    /// <summary>The recorded outcome of a release, or null if unknown or expired.</summary>
    Task<JsonElement?> OutcomeAsync(string idempotencyKey, CancellationToken ct = default);
}

public static class DibsClientExtensions
{
    private sealed class Lambda(Func<DibsEvent, Task> h, Func<Task>? gap) : IDibsObserver
    {
        public Task OnEventAsync(DibsEvent e) => h(e);
        public Task OnGapAsync() => gap?.Invoke() ?? Task.CompletedTask;
    }

    public static Task<IAsyncDisposable> ObserveAsync(this IDibsClient c, string key, string[]? fields,
        Func<DibsEvent, Task> handler, Func<Task>? onGap = null, TimeSpan? window = null, CancellationToken ct = default) =>
        c.ObserveAsync(key, fields, new Lambda(handler, onGap), window, ct);
}

/// <summary>
/// High-level client: one multiplexed connection with automatic reconnect
/// (jittered backoff). Claims are server state, so after reconnecting it
/// renews live leases and re-watches observed keys from the last seen seq.
/// </summary>
public sealed class DibsClient : IDibsClient
{
    private readonly DibsClientOptions _opt;
    private readonly CancellationTokenSource _stop = new();
    private readonly object _gate = new();
    private TaskCompletionSource<DibsConnection> _ready = NewReady();
    private volatile DibsProtocolException? _authError; // the server refused our secret; cleared when a connection works
    private DibsConnection? _conn;
    private readonly Task _supervisor;
    private readonly ConcurrentDictionary<long, Lease> _leases = new();
    private readonly ConcurrentDictionary<long, (TaskCompletionSource<long> Tcs, long At)> _grants = new();
    private readonly Dictionary<string, List<Observation>> _observers = new();
    private bool _disposed;

    private static TaskCompletionSource<DibsConnection> NewReady() =>
        new(TaskCreationOptions.RunContinuationsAsynchronously);

    private DibsClient(DibsClientOptions o)
    {
        _opt = o;
        _supervisor = Task.Run(SuperviseAsync);
    }

    public DibsActor Actor => _opt.Actor;

    public static Task<DibsClient> ConnectAsync(string endpoint, CancellationToken ct = default) =>
        ConnectAsync(new DibsClientOptions { Endpoints = [endpoint] }, ct);

    /// <summary>Starts the client and waits for the first connection (DibsUnavailableException on timeout).</summary>
    public static async Task<DibsClient> ConnectAsync(DibsClientOptions options, CancellationToken ct = default)
    {
        var c = new DibsClient(options);
        try { await c.GetConnAsync(options.ConnectTimeout, ct); }
        catch { await c.DisposeAsync(); throw; }
        return c;
    }

    // ---- connection management -------------------------------------------------

    private async Task<DibsConnection> GetConnAsync(TimeSpan wait, CancellationToken ct)
    {
        if (_disposed) throw new ObjectDisposedException(nameof(DibsClient));
        Task<DibsConnection> t;
        lock (_gate) t = _ready.Task;
        if (t.IsCompletedSuccessfully) return t.Result;
        try { return await t.WaitAsync(wait, ct); }
        catch (TimeoutException) { throw (Exception?)_authError ?? new DibsUnavailableException("no connection to dibs"); }
    }

    internal async Task<T> CallAsync<T>(Func<DibsConnection, Task<T>> f, TimeSpan wait, CancellationToken ct)
    {
        var c = await GetConnAsync(wait, ct);
        try { return await f(c); }
        catch (Exception e) when (IsConnectionError(e))
        {
            throw new DibsUnavailableException("dibs connection lost", e);
        }
    }

    internal Task CallAsync(Func<DibsConnection, Task> f, TimeSpan wait, CancellationToken ct) =>
        CallAsync<bool>(async c => { await f(c); return true; }, wait, ct);

    private static bool IsConnectionError(Exception e) =>
        e is IOException or ObjectDisposedException or SocketException or InvalidOperationException;

    private async Task SuperviseAsync()
    {
        var attempt = 0;
        var refused = 0; // turns away since a connection last worked
        var ep = 0;
        while (!_stop.IsCancellationRequested)
        {
            DibsConnection? c = null;
            try
            {
                using var cts = CancellationTokenSource.CreateLinkedTokenSource(_stop.Token);
                cts.CancelAfter(_opt.ConnectTimeout);
                c = await DibsConnection.ConnectAsync(_opt.Endpoints[ep++ % _opt.Endpoints.Length], _opt.Token, _opt.Tls, cts.Token);
                c.Event += Dispatch;
                await ResumeAsync(c);
                _authError = null;
                lock (_gate) { _conn = c; _ready.TrySetResult(c); }
                attempt = 0;
                refused = 0;
                await c.Closed;
            }
            catch (DibsRefusedException) { refused++; }
            catch (DibsProtocolException e) when (e.Code == "unauthorized")
            {
                // A wrong secret is not an outage: report it as the server's error. Keep trying at the slow pace, so a rotated secret recovers.
                _authError = e;
                lock (_gate) _ready.TrySetException(e);
            }
            catch (Exception) { /* retry below */ }
            finally
            {
                lock (_gate)
                {
                    if (_conn == c) _conn = null;
                    if (_ready.Task.IsCompleted) _ready = NewReady();
                }
                if (c is not null) { try { await c.DisposeAsync(); } catch { } }
            }
            if (_stop.IsCancellationRequested) break;
            if (c is { Refused: true } && refused == 0) refused = 1;
            attempt++;
            var cap = Math.Min(_opt.MaxBackoff.TotalMilliseconds, _opt.MinBackoff.TotalMilliseconds * Math.Pow(2, attempt - 1));
            var delay = Random.Shared.NextDouble() * cap + 5;
            // A full server is not a dead one: leave it alone for 0.1 s, doubling to 5 s.
            if (refused > 0)
                delay = Math.Max(delay, Math.Min(100.0 * Math.Pow(2, Math.Min(refused - 1, 10)), 5000.0) * (0.5 + Random.Shared.NextDouble() / 2));
            try { await Task.Delay(TimeSpan.FromMilliseconds(delay), _stop.Token); }
            catch (OperationCanceledException) { break; }
        }
    }

    /// <summary>Runs on a fresh connection before it is published.</summary>
    private async Task ResumeAsync(DibsConnection c)
    {
        foreach (var lease in _leases.Values)
        {
            if (lease.IsLost) continue;
            try
            {
                var claim = await c.RenewAsync(lease.Key, lease.Token);
                lease.ApplyRenew(claim);
                await c.WatchAsync(lease.Key);
            }
            catch (DibsProtocolException e) { lease.Fail(e); }
        }
        Observation[] obs;
        lock (_gate) obs = _observers.Values.SelectMany(x => x).ToArray();
        foreach (var o in obs) await o.ResumeAsync(c);
    }

    // ---- events ----------------------------------------------------------------

    private void Dispatch(JsonElement m)
    {
        var name = m.GetProperty("event").GetString() ?? "";
        var key = m.TryGetProperty("key", out var k) ? k.GetString() ?? "" : "";
        var seq = m.TryGetProperty("seq", out var s) && s.TryGetInt64(out var sv) ? sv : 0;
        long? token = m.TryGetProperty("token", out var t) && t.TryGetInt64(out var tv) ? tv : null;

        if (token is { } tk)
        {
            if (name == "granted")
            {
                var exp = m.TryGetProperty("expires_at", out var e) ? e.GetInt64() : 0;
                GrantSlot(tk).Tcs.TrySetResult(exp);
            }
            else if (name == "ended" && _leases.TryGetValue(tk, out var lease))
            {
                var reason = m.TryGetProperty("reason", out var r) ? r.GetString() : "ended";
                lease.Fail(new DibsProtocolException("lease_ended", $"lease ended: {reason}"));
            }
        }
        if (name == "queue_changed" && m.TryGetProperty("queue", out var q) && q.ValueKind == JsonValueKind.Array)
        {
            var i = 0;
            foreach (var entry in q.EnumerateArray())
            {
                if (entry.TryGetProperty("token", out var et) && et.TryGetInt64(out var etv)
                    && _leases.TryGetValue(etv, out var l)) l.NotePosition(i + 1);
                i++;
            }
        }
        Observation[]? obs = null;
        lock (_gate) if (_observers.TryGetValue(key, out var list)) obs = list.ToArray();
        if (obs is not null)
        {
            var ev = new DibsEvent(name, key, seq, m);
            foreach (var o in obs) o.Enqueue(ev);
        }
    }

    internal (TaskCompletionSource<long> Tcs, long At) GrantSlot(long token)
    {
        if (_grants.Count > 256)
        {
            var cutoff = Environment.TickCount64 - 60_000;
            foreach (var kv in _grants) if (kv.Value.At < cutoff) _grants.TryRemove(kv.Key, out _);
        }
        return _grants.GetOrAdd(token, _ => (new(TaskCreationOptions.RunContinuationsAsynchronously), Environment.TickCount64));
    }

    // ---- hold ------------------------------------------------------------------

    public async Task<Lease> HoldAsync(string key, HoldOptions? options = null, CancellationToken ct = default)
    {
        var o = options ?? new HoldOptions();
        var windowMs = (int)o.Window.TotalMilliseconds;
        var actor = o.Actor ?? _opt.Actor;
        var cls = o.Class == LeaseClass.Short ? "short" : "long";
        var urg = o.Urgency == Urgency.High ? "high" : "normal";

        using var wait = CancellationTokenSource.CreateLinkedTokenSource(ct);
        if (o.WaitTimeout is { } wt) wait.CancelAfter(wt);

        DibsClaim claim;
        try
        {
            // Re-acquire by the same actor is a pure retry, so one retry after a drop is safe.
            try { claim = await CallAsync(c => c.AcquireAsync(key, actor, windowMs, cls, o.Intent, urg, wait.Token, o.Queue), o.Window, wait.Token); }
            catch (DibsUnavailableException) { claim = await CallAsync(c => c.AcquireAsync(key, actor, windowMs, cls, o.Intent, urg, wait.Token, o.Queue), o.Window, wait.Token); }
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested) { throw new DibsWaitTimeoutException(key); }

        if (claim.Result == "busy") throw new DibsBusyException(key, claim.Owner, claim.ExpiresInMs, claim.QueueDepth);
        // the same actor already waits in line (rule 1): that claim is not ours to wait on or leave
        if (claim.Result == "queued" && !o.Queue) throw new DibsBusyException(key, null, 0, claim.Position);

        var lease = new Lease(this, key, claim.Token, o.Window, o.IdempotencyKey ?? Guid.NewGuid().ToString("N"), o.OnQueued);
        _leases[claim.Token] = lease;
        lease.Start();
        try
        {
            if (claim.Result == "queued")
            {
                lease.NotePosition(claim.Position);
                await GrantSlot(claim.Token).Tcs.Task.WaitAsync(wait.Token);
            }
            _grants.TryRemove(claim.Token, out _);
            // Ack right away (design rule 5); the reply says whether we still own it.
            var ack = await CallAsync(c => c.RenewAsync(key, claim.Token, wait.Token), o.Window, wait.Token);
            if (ack.Result != "owner") throw new DibsProtocolException("not_granted", $"expected owner, got {ack.Result}");
            lease.ApplyRenew(ack);
            lease.MarkHeld();
            return lease;
        }
        catch (Exception e)
        {
            _grants.TryRemove(claim.Token, out _);
            await lease.AbandonAsync();
            if (e is OperationCanceledException)
            {
                if (ct.IsCancellationRequested) throw;
                throw new DibsWaitTimeoutException(key);
            }
            throw;
        }
    }

    public async Task HoldAsync(string key, HoldOptions options, Func<Lease, Task> body, CancellationToken ct = default)
    {
        await using var lease = await HoldAsync(key, options, ct);
        await body(lease);
    }

    /// <summary>The most keys one <see cref="HoldAllAsync(IEnumerable{string}, HoldOptions?, CancellationToken)"/> call takes.</summary>
    public const int HoldAllMaxKeys = 32;

    public async Task<IReadOnlyList<Lease>> HoldAllAsync(IEnumerable<string> keys, HoldOptions? options = null, CancellationToken ct = default) =>
        (await HoldAllPartsAsync(keys, options, ct)).Leases;

    private sealed record HeldSet(IReadOnlyList<Lease> Leases, List<Lease> Taken, List<Lease> Borrowed)
    {
        /// <summary>Release what the call took; let go (without releasing) of what the same actor already held.</summary>
        public async Task UndoAsync()
        {
            await GiveBackAsync(Taken);
            foreach (var l in Borrowed)
            {
                try { await l.DetachAsync(); }
                catch (Exception) { /* nothing to give back */ }
            }
        }
    }

    /// <summary>For tests in this assembly: runs before each ack of a set taken with acquire_many.</summary>
    internal Func<string, Task>? BeforeSetAck;

    internal int ManyTries; // for tests: how often HoldAllAsync asked the server for acquire_many
    private long _manyOffUntil; // Environment.TickCount64 before which HoldAllAsync does not try the server's acquire_many

    /// <summary>Tries the server's <c>acquire_many</c>: the leases, or null when the server cannot do it (an older version,
    /// <c>--disable-acquire-many</c>, a cluster not ready yet), so the caller takes the keys one by one. Busy keys throw <see cref="DibsBusyAllException"/>.</summary>
    private async Task<List<Lease>?> TakeManyAsync(List<string> keys, HoldOptions o, HashSet<string> already, CancellationToken ct)
    {
        var windowMs = (int)o.Window.TotalMilliseconds;
        var actor = o.Actor ?? _opt.Actor;
        var cls = o.Class == LeaseClass.Short ? "short" : "long";
        var urg = o.Urgency == Urgency.High ? "high" : "normal";
        JsonElement r;
        Interlocked.Increment(ref ManyTries);
        try { r = await CallAsync(c => c.AcquireManyAsync(keys, actor, windowMs, cls, o.Intent, urg, ct), o.Window, ct); }
        catch (DibsProtocolException e) when (e.Code == "bad_request")
        {
            Interlocked.Exchange(ref _manyOffUntil, Environment.TickCount64 + 30_000); // "not available yet" passes once every node is upgraded
            return null;
        }
        if (r.GetProperty("result").GetString() == "busy_many")
        {
            var blocked = new List<DibsBusyException>();
            foreach (var b in r.GetProperty("blockers").EnumerateArray())
            {
                var ow = b.GetProperty("owner");
                blocked.Add(new DibsBusyException(b.GetProperty("key").GetString() ?? "",
                    new DibsActor(ow.GetProperty("id").GetString() ?? "", ow.GetProperty("kind").GetString() ?? "",
                        ow.TryGetProperty("principal", out var pr) ? pr.GetString() : null),
                    b.GetProperty("expires_in_ms").GetInt64(), b.GetProperty("queue_depth").GetInt32()));
            }
            blocked.Sort((x, y) => string.CompareOrdinal(x.Key, y.Key));
            throw new DibsBusyAllException(blocked);
        }
        var made = new List<Lease>();
        try
        {
            foreach (var ow in r.GetProperty("owners").EnumerateArray())
            {
                var key = ow.GetProperty("key").GetString() ?? "";
                var token = ow.GetProperty("token").GetInt64();
                var lease = new Lease(this, key, token, o.Window, o.IdempotencyKey is null ? Guid.NewGuid().ToString("N") : $"{o.IdempotencyKey}/{key}", o.OnQueued);
                _leases[token] = lease;
                made.Add(lease); // every grant is known to the undo before the first ack
            }
            foreach (var lease in made)
            {
                var key = lease.Key;
                var token = lease.Token;
                if (BeforeSetAck is { } before) await before(key);
                lease.Start();
                // the ack right after a grant (design rule 5)
                var ack = await CallAsync(c => c.RenewAsync(key, token, ct), o.Window, ct);
                if (ack.Result != "owner") throw new DibsProtocolException("not_granted", $"expected owner, got {ack.Result}");
                lease.ApplyRenew(ack);
                lease.MarkHeld();
            }
        }
        catch
        {
            var mine = made.Where(l => !already.Contains(l.Key)).ToList();
            var others = made.Where(l => already.Contains(l.Key)).ToList();
            await new HeldSet([], mine, others).UndoAsync();
            throw;
        }
        return made;
    }

    private async Task<HeldSet> HoldAllPartsAsync(IEnumerable<string> keys, HoldOptions? options, CancellationToken ct)
    {
        var o = (options ?? new HoldOptions()) with { Queue = false };
        var wanted = keys.Distinct(StringComparer.Ordinal).OrderBy(k => k, StringComparer.Ordinal).ToList();
        if (wanted.Count == 0) throw new ArgumentException("HoldAllAsync needs at least one key", nameof(keys));
        if (wanted.Count > HoldAllMaxKeys) throw new ArgumentException($"HoldAllAsync takes at most {HoldAllMaxKeys} keys", nameof(keys));

        var have = new Dictionary<string, Lease>(StringComparer.Ordinal);
        foreach (var l in _leases.Values) if (l.IsHeld && !l.IsLost) have[l.Key] = l;
        var todo = wanted.Where(k => !have.ContainsKey(k)).ToList();
        var who = (o.Actor ?? _opt.Actor).Id;
        var already = new HashSet<string>(StringComparer.Ordinal);
        if (todo.Count > 0)
        {
            var recs = await StatusManyAsync(todo, ct);
            foreach (var k in todo)
            {
                if (recs.TryGetValue(k, out var rec) && rec.ValueKind == JsonValueKind.Object
                    && rec.TryGetProperty("owner", out var owner) && owner.ValueKind == JsonValueKind.Object
                    && owner.TryGetProperty("actor", out var a) && a.ValueKind == JsonValueKind.Object
                    && a.TryGetProperty("id", out var id) && id.GetString() == who) already.Add(k);
            }
        }
        var got = new Dictionary<string, Lease>(StringComparer.Ordinal);
        var taken = new List<Lease>();
        var borrowed = new List<Lease>();
        var blocked = new List<DibsBusyException>();
        if (todo.Count > 0 && Environment.TickCount64 >= Interlocked.Read(ref _manyOffUntil))
        {
            var fast = await TakeManyAsync(todo, o, already, ct);
            if (fast is not null) // the server took the whole set in one step
            {
                foreach (var l in fast) { (already.Contains(l.Key) ? borrowed : taken).Add(l); got[l.Key] = l; }
                foreach (var (k, l) in have) got[k] = l;
                return new HeldSet(wanted.Select(k => got[k]).ToList(), taken, borrowed);
            }
        }
        try
        {
            foreach (var key in wanted)
            {
                if (have.TryGetValue(key, out var mine)) { got[key] = mine; continue; }
                try
                {
                    var lease = await HoldAsync(key, o, ct);
                    (already.Contains(key) ? borrowed : taken).Add(lease);
                    got[key] = lease;
                }
                catch (DibsBusyException busy) { blocked.Add(busy); break; }
            }
        }
        catch { await new HeldSet([], taken, borrowed).UndoAsync(); throw; }

        if (blocked.Count > 0)
        {
            await new HeldSet([], taken, borrowed).UndoAsync();
            var rest = wanted.Where(k => string.CompareOrdinal(k, blocked[0].Key) > 0 && !have.ContainsKey(k)).ToList();
            if (rest.Count > 0)
            {
                try
                {
                    var now = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
                    var recs = await StatusManyAsync(rest, ct);
                    foreach (var k in rest)
                    {
                        if (!recs.TryGetValue(k, out var rec) || rec.ValueKind != JsonValueKind.Object
                            || !rec.TryGetProperty("owner", out var owner) || owner.ValueKind != JsonValueKind.Object) continue;
                        DibsActor? who2 = null;
                        if (owner.TryGetProperty("actor", out var a) && a.ValueKind == JsonValueKind.Object)
                            who2 = new DibsActor(a.GetProperty("id").GetString() ?? "", a.GetProperty("kind").GetString() ?? "",
                                a.TryGetProperty("principal", out var pr) ? pr.GetString() : null);
                        var left = owner.TryGetProperty("expires_at", out var ea) ? Math.Max(ea.GetInt64() - now, 0) : 0;
                        var depth = rec.TryGetProperty("queue", out var q) && q.ValueKind == JsonValueKind.Array ? q.GetArrayLength() : 0;
                        blocked.Add(new DibsBusyException(k, who2, left, depth));
                    }
                }
                catch (DibsException) { /* the first blocker is enough */ }
            }
            throw new DibsBusyAllException(blocked);
        }
        return new HeldSet(wanted.Select(k => got[k]).ToList(), taken, borrowed);
    }

    public async Task HoldAllAsync(IEnumerable<string> keys, HoldOptions options, Func<IReadOnlyList<Lease>, Task> body, CancellationToken ct = default)
    {
        var set = await HoldAllPartsAsync(keys, options, ct);
        try { await body(set.Leases); }
        finally { await set.UndoAsync(); }
    }

    private static async Task GiveBackAsync(IReadOnlyList<Lease> leases)
    {
        for (var i = leases.Count - 1; i >= 0; i--)
        {
            try { await leases[i].DisposeAsync(); }
            catch (Exception) { /* it lapses with its window */ }
        }
    }

    internal Task<DibsClaim> RenewClaimAsync(string key, long token) =>
        CallAsync(c => c.RenewAsync(key, token), TimeSpan.Zero, CancellationToken.None);

    public async Task<long> RenewAsync(string key, long token, CancellationToken ct = default)
    {
        var claim = await CallAsync(c => c.RenewAsync(key, token, ct), _opt.ConnectTimeout, ct);
        if (claim.Result != "owner") throw new DibsProtocolException("not_owner", $"renew answered {claim.Result}");
        return claim.ExpiresAt;
    }

    internal void ForgetLease(long token) => _leases.TryRemove(token, out _);

    internal async Task ReleaseAsync(Lease l, DibsChange? change)
    {
        for (var attempt = 0; attempt < 2; attempt++)
        {
            try
            {
                await CallAsync(c => c.ReleaseAsync(l.Key, l.Token, change, l.IdempotencyKey), TimeSpan.FromSeconds(2), CancellationToken.None);
                return;
            }
            catch (DibsUnavailableException) { /* retry once after the reconnect */ }
            catch (DibsProtocolException) { return; } // already gone (expired or ended); the caller's version check protects the data
        }
    }

    // ---- observe ---------------------------------------------------------------

    public async Task<IAsyncDisposable> ObserveAsync(string key, string[]? fields, IDibsObserver handler,
        TimeSpan? window = null, CancellationToken ct = default)
    {
        var obs = new Observation(this, key, fields, handler, window ?? TimeSpan.FromSeconds(15), _opt.Actor);
        lock (_gate)
        {
            if (!_observers.TryGetValue(key, out var list)) _observers[key] = list = [];
            list.Add(obs);
        }
        try
        {
            await CallAsync(c => obs.StartAsync(c, ct), _opt.ConnectTimeout, ct);
        }
        catch
        {
            await obs.DisposeAsync();
            throw;
        }
        return obs;
    }

    internal void Unregister(Observation o)
    {
        lock (_gate)
            if (_observers.TryGetValue(o.Key, out var list))
            {
                list.Remove(o);
                if (list.Count == 0) _observers.Remove(o.Key);
            }
    }

    // ---- reads -----------------------------------------------------------------

    /// <summary>The server's answer to a ping: <c>now</c> (its clock, ms); on a cluster node also <c>role</c> and <c>leader</c>.</summary>
    public Task<JsonElement> PingAsync(CancellationToken ct = default) =>
        CallAsync(c => c.PingAsync(ct), _opt.ConnectTimeout, ct);

    public Task<JsonElement> StatusAsync(string key, CancellationToken ct = default) =>
        CallAsync(c => c.StatusAsync(key, ct), _opt.ConnectTimeout, ct);

    public async Task<IReadOnlyDictionary<string, JsonElement>> StatusManyAsync(IEnumerable<string> keys, CancellationToken ct = default) =>
        await CallAsync(c => c.StatusManyAsync(keys, ct), _opt.ConnectTimeout, ct);

    public Task<JsonElement> QueueAsync(string key, CancellationToken ct = default) =>
        CallAsync(c => c.QueueAsync(key, ct), _opt.ConnectTimeout, ct);

    public Task ReprioritizeAsync(string key, long token, Urgency urgency, DibsActor? by = null, CancellationToken ct = default) =>
        CallAsync(c => c.ReprioritizeAsync(key, token, urgency == Urgency.High ? "high" : "normal", by ?? Actor, ct), _opt.ConnectTimeout, ct);

    public Task SetPolicyAsync(string prefix, TimeSpan? cutinCap = null, TimeSpan? ageToHigh = null, CancellationToken ct = default, TimeSpan? reserveMaxTotal = null) =>
        CallAsync(c => c.SetPolicyAsync(prefix, (long?)cutinCap?.TotalMilliseconds, (long?)ageToHigh?.TotalMilliseconds, false, ct, (long?)reserveMaxTotal?.TotalMilliseconds), _opt.ConnectTimeout, ct);

    public Task RemovePolicyAsync(string prefix, CancellationToken ct = default) =>
        CallAsync(c => c.SetPolicyAsync(prefix, null, null, true, ct), _opt.ConnectTimeout, ct);

    public async Task<DibsReservation> ReserveAsync(string key, long token, TimeSpan duration, CancellationToken ct = default) =>
        new(key, token, await CallAsync(c => c.ReserveAsync("reserve", key, token, duration, ct), _opt.ConnectTimeout, ct));

    public async Task<DibsReservation> ExtendAsync(string key, long token, TimeSpan duration, CancellationToken ct = default) =>
        new(key, token, await CallAsync(c => c.ReserveAsync("extend", key, token, duration, ct), _opt.ConnectTimeout, ct));

    public Task ReleaseAsync(string key, long token, DibsChange? change = null, CancellationToken ct = default) =>
        CallAsync(c => c.ReleaseAsync(key, token, change, null, ct), _opt.ConnectTimeout, ct);

    public Task BreakAsync(string key, CancellationToken ct = default) =>
        CallAsync(c => c.BreakAsync(key, null, ct), _opt.ConnectTimeout, ct);

    public Task BreakAsync(string key, long? then, CancellationToken ct = default) =>
        CallAsync(c => c.BreakAsync(key, then, ct), _opt.ConnectTimeout, ct);

    public Task RequestTurnAsync(string key, long token, string? reason = null, TimeSpan? need = null, DibsActor? by = null, CancellationToken ct = default) =>
        CallAsync(c => c.RequestTurnAsync(key, token, by ?? Actor, reason, need, ct), _opt.ConnectTimeout, ct);

    public Task DeclineTurnAsync(string key, long token, long to, string? note = null, CancellationToken ct = default) =>
        CallAsync(c => c.DeclineTurnAsync(key, token, to, note, ct), _opt.ConnectTimeout, ct);

    public Task<IReadOnlyList<DibsOpenRequest>> RequestsAsync(string? prefix = null, CancellationToken ct = default) =>
        CallAsync(c => c.RequestsAsync(prefix, ct), _opt.ConnectTimeout, ct);

    public async Task<DibsReservation?> ReservationAsync(string key, CancellationToken ct = default)
    {
        var rec = await StatusAsync(key, ct);
        if (rec.ValueKind != JsonValueKind.Object || !rec.TryGetProperty("owner", out var o) || o.ValueKind != JsonValueKind.Object
            || !o.TryGetProperty("reservation", out var r) || r.ValueKind != JsonValueKind.Object) return null;
        var end = o.GetProperty("expires_at").GetInt64();
        var now = (await PingAsync(ct)).TryGetProperty("now", out var n) ? n.GetInt64() : (long?)null;
        return new DibsReservation(key, o.GetProperty("token").GetInt64(), end,
            r.TryGetProperty("first_at", out var f) ? f.GetInt64() : null,
            now is { } t ? TimeSpan.FromMilliseconds(Math.Max(end - t, 0)) : null);
    }

    internal Task DelegateAsync(string key, long token, long to, CancellationToken ct) =>
        CallAsync(c => c.DelegateAsync(key, token, to, ct), _opt.ConnectTimeout, ct);

    public Task<JsonElement?> OutcomeAsync(string idempotencyKey, CancellationToken ct = default) =>
        CallAsync(c => c.OutcomeAsync(idempotencyKey, ct), _opt.ConnectTimeout, ct);

    public async ValueTask DisposeAsync()
    {
        if (_disposed) return;
        _disposed = true;
        _stop.Cancel();
        DibsConnection? c;
        lock (_gate) c = _conn;
        if (c is not null) { try { await c.DisposeAsync(); } catch { } }
        try { await _supervisor; } catch { }
        foreach (var l in _leases.Values) l.Fail(new DibsUnavailableException("client disposed"));
    }
}
