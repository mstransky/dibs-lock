using System.Threading.Channels;

namespace Dibs;

/// <summary>A viewer claim: auto-renewed, tracks the last seq, resumes after reconnect.</summary>
internal sealed class Observation : IAsyncDisposable
{
    private const long Unset = -1;
    private readonly DibsClient _client;
    private readonly string[]? _fields;
    private readonly IDibsObserver _handler;
    private readonly TimeSpan _window;
    private readonly DibsActor _actor;
    private readonly Channel<object> _queue = Channel.CreateUnbounded<object>(new() { SingleReader = true });
    private readonly CancellationTokenSource _stop = new();
    private Task _pump = Task.CompletedTask;
    private Task _renewLoop = Task.CompletedTask;
    private long _lastSeq = Unset;
    private long _token;
    private int _disposed;

    private sealed class Gap;

    public Observation(DibsClient client, string key, string[]? fields, IDibsObserver handler, TimeSpan window, DibsActor actor)
    {
        _client = client; Key = key; _fields = fields is { Length: > 0 } ? fields : null; _handler = handler; _window = window; _actor = actor;
    }

    public string Key { get; }

    /// <summary>Called on the reader thread: dedupe by seq, filter, hand to the pump.</summary>
    public void Enqueue(DibsEvent e)
    {
        if (e.Seq != 0)
        {
            if (e.Seq <= Volatile.Read(ref _lastSeq)) return;
            Volatile.Write(ref _lastSeq, e.Seq);
        }
        if (e.Name == "changed" && _fields is not null && e.Change is { Fields.Length: > 0 } c
            && !c.Fields.Any(f => _fields.Contains(f))) return;
        _queue.Writer.TryWrite(e);
    }

    public async Task<bool> StartAsync(DibsConnection c, CancellationToken ct)
    {
        _pump = Task.Run(PumpAsync);
        // Baseline: a since far past the head makes the server answer gap{seq: head}.
        var reply = await c.WatchAsync(Key, long.MaxValue, ct);
        if (reply.TryGetProperty("seq", out var s)) AdvanceTo(s.GetInt64());
        await ObserveOnAsync(c, ct);
        _renewLoop = Task.Run(RenewLoopAsync);
        return true;
    }

    private void AdvanceTo(long seq)
    {
        long cur;
        while ((cur = Volatile.Read(ref _lastSeq)) < seq && Interlocked.CompareExchange(ref _lastSeq, seq, cur) != cur) { }
    }

    private async Task<bool> ObserveOnAsync(DibsConnection c, CancellationToken ct = default)
    {
        var claim = await c.ObserveAsync(Key, _actor, (int)_window.TotalMilliseconds, _fields, ct);
        Volatile.Write(ref _token, claim.Token);
        return true;
    }

    /// <summary>On a fresh connection: replay missed changes, then re-claim.</summary>
    public async Task ResumeAsync(DibsConnection c)
    {
        var since = Volatile.Read(ref _lastSeq);
        var reply = await c.WatchAsync(Key, since < 0 ? null : since);
        if (reply.GetProperty("result").GetString() == "gap")
        {
            AdvanceTo(reply.GetProperty("seq").GetInt64());
            _queue.Writer.TryWrite(new Gap());
        }
        await ObserveOnAsync(c);
    }

    private async Task PumpAsync()
    {
        await foreach (var item in _queue.Reader.ReadAllAsync())
        {
            try
            {
                if (item is DibsEvent e) await _handler.OnEventAsync(e);
                else await _handler.OnGapAsync();
            }
            catch { /* a bad handler must not stop the stream */ }
        }
    }

    private async Task RenewLoopAsync()
    {
        using var timer = new PeriodicTimer(_window / 3);
        try
        {
            while (await timer.WaitForNextTickAsync(_stop.Token))
            {
                try
                {
                    await _client.CallAsync(c => c.RenewAsync(Key, Volatile.Read(ref _token)), TimeSpan.Zero, CancellationToken.None);
                }
                catch (DibsProtocolException)
                {
                    // Claim expired while we were away: take a new one.
                    try { await _client.CallAsync(c => ObserveOnAsync(c), TimeSpan.Zero, CancellationToken.None); }
                    catch (DibsException) { }
                }
                catch (DibsUnavailableException) { }
            }
        }
        catch (OperationCanceledException) { }
    }

    public async ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref _disposed, 1) == 1) return;
        _stop.Cancel();
        _client.Unregister(this);
        try { await _renewLoop; } catch { }
        var token = Volatile.Read(ref _token);
        if (token != 0)
        {
            try { await _client.CallAsync(c => c.LeaveAsync(Key, token), TimeSpan.Zero, CancellationToken.None); }
            catch (DibsException) { }
        }
        _queue.Writer.TryComplete();
        try { await _pump; } catch { }
        _stop.Dispose();
    }
}
