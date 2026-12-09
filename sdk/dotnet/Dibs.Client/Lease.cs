using System.Diagnostics;

namespace Dibs;

/// <summary>
/// A held (or, internally, queued) claim. Auto-renews every window/3. Dibs
/// never preempts: <see cref="Lost"/> tells the body the lease ended, and the
/// body decides what to do (normally stop before writing).
/// </summary>
public sealed class Lease : IAsyncDisposable
{
    private readonly DibsClient _client;
    private readonly TimeSpan _window;
    private readonly CancellationTokenSource _lost = new();
    private readonly CancellationTokenSource _stop = new();
    private readonly Stopwatch _sinceOk = Stopwatch.StartNew();
    private readonly Action<int>? _onQueued;
    private Task _loop = Task.CompletedTask;
    private DibsChange? _change;
    private int _disposed;
    private int _lastPos = -1;
    private volatile bool _held;
    private volatile bool _paused;

    internal Lease(DibsClient client, string key, long token, TimeSpan window, string idempotencyKey, Action<int>? onQueued)
    {
        _client = client; Key = key; Token = token; _window = window; IdempotencyKey = idempotencyKey; _onQueued = onQueued;
    }

    public string Key { get; }
    /// <summary>Usable as a fencing token.</summary>
    public long Token { get; }
    public string IdempotencyKey { get; }
    /// <summary>Fires when the lease ended or expired, or the connection stayed down for a whole window.</summary>
    public CancellationToken Lost => _lost.Token;
    public bool IsLost => _lost.IsCancellationRequested;
    public Exception? LostReason { get; private set; }

    /// <summary>Record the version (and fields) you committed; sent with the release.</summary>
    public void Report(string version, params string[] fields) => _change = new DibsChange(version, fields);
    public void Report(string version, IEnumerable<string> fields) => _change = new DibsChange(version, fields.ToArray());

    /// <summary>Test hook: stop renewing so the server expires the lease.</summary>
    internal void PauseRenewal() => _paused = true;

    internal void Start() => _loop = Task.Run(LoopAsync);
    internal void MarkHeld() => _held = true;
    /// <summary>True once the key was granted (a claim still waiting in line is not held).</summary>
    internal bool IsHeld => _held;

    private async Task LoopAsync()
    {
        using var timer = new PeriodicTimer(_window / 3);
        try
        {
            while (await timer.WaitForNextTickAsync(_stop.Token)) await TickAsync();
        }
        catch (OperationCanceledException) { }
    }

    private async Task TickAsync()
    {
        if (_paused || IsLost) return;
        try { ApplyRenew(await _client.RenewClaimAsync(Key, Token)); }
        catch (DibsProtocolException e) { Fail(e); }
        catch (DibsUnavailableException e)
        {
            if (_sinceOk.Elapsed > _window) Fail(new DibsUnavailableException("connection lost for a whole lease window", e));
        }
        catch (ObjectDisposedException) { }
    }

    internal void ApplyRenew(DibsClaim c)
    {
        _sinceOk.Restart();
        if (c.Result == "owner") _client.GrantSlot(Token).Tcs.TrySetResult(c.ExpiresAt);
        else if (c.Result == "queued") NotePosition(c.Position);
    }

    internal void NotePosition(int pos)
    {
        if (_held || pos == _lastPos) return;
        _lastPos = pos;
        try { _onQueued?.Invoke(pos); } catch { }
    }

    internal void Fail(Exception reason)
    {
        if (IsLost) return;
        LostReason = reason;
        _client.GrantSlot(Token).Tcs.TrySetException(reason);
        try { _lost.Cancel(); } catch { }
        try { _stop.Cancel(); } catch { }
    }

    /// <summary>Gives up a claim that never became a hold: leave the queue.</summary>
    internal async Task AbandonAsync()
    {
        if (Interlocked.Exchange(ref _disposed, 1) == 1) return;
        _stop.Cancel();
        _client.ForgetLease(Token);
        try { await _client.CallAsync(c => c.LeaveAsync(Key, Token), TimeSpan.Zero, CancellationToken.None); }
        catch (DibsException) { }
    }

    /// <summary>Hand the key to a specific waiter (<c>token</c> from <c>QueueAsync</c>) until it releases; then it returns
    /// to you. Keep this lease open: it renews as usual while the delegate works. A delegate cannot delegate again.</summary>
    public Task DelegateAsync(long toToken, CancellationToken ct = default) => _client.DelegateAsync(Key, Token, toToken, ct);

    /// <summary>Keep this key for <paramref name="duration"/> of offline work and stop the heartbeat. Dibs holds it with no renewals
    /// (capped by the server's reserve_max_ms and the total limit); others queue behind it. Store the returned key and token; come
    /// back with <c>ExtendAsync</c> and finish with <c>ReleaseAsync(key, token)</c>. After this the lease no longer renews or
    /// releases: disposing it keeps the reservation. The save still needs your own version check. Needs the +reserve capability
    /// when the server uses an auth file.</summary>
    public async Task<DibsReservation> ReserveAsync(TimeSpan duration, CancellationToken ct = default)
    {
        var res = await _client.ReserveAsync(Key, Token, duration, ct);
        Interlocked.Exchange(ref _disposed, 1); // the reservation outlives this object
        _stop.Cancel();
        try { await _loop; } catch { }
        _client.ForgetLease(Token);
        return res;
    }

    /// <summary>Stop the heartbeat and hand the lease to you: Dibs keeps the key until the window ends, and from now on
    /// <c>RenewAsync(key, token)</c> (from any process) keeps it alive and <c>ReleaseAsync(key, token)</c> ends it. Disposing
    /// this object afterwards does nothing. Unlike <c>ReserveAsync</c> it needs no --data and no capability, and the window
    /// stays the one you asked for. Returns the token: store it.</summary>
    public async Task<long> DetachAsync()
    {
        Interlocked.Exchange(ref _disposed, 1); // the caller owns the hold now
        _stop.Cancel();
        try { await _loop; } catch { }
        _client.ForgetLease(Token);
        return Token;
    }

    public async ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref _disposed, 1) == 1) return;
        _stop.Cancel();
        try { await _loop; } catch { }
        _client.ForgetLease(Token);
        await _client.ReleaseAsync(this, _change);
    }
}
