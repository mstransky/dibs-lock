using System.Diagnostics.Metrics;

namespace Dibs.AspNetCore;

/// <summary>
/// Counters of what the middleware did, also published as the meter
/// <c>Dibs.AspNetCore</c> (dibs.holds, dibs.refused, dibs.would_block,
/// dibs.unavailable).
/// </summary>
public sealed class DibsStats
{
    private static readonly Meter M = new("Dibs.AspNetCore");
    private static readonly Counter<long> HoldsC = M.CreateCounter<long>("dibs.holds");
    private static readonly Counter<long> RefusedC = M.CreateCounter<long>("dibs.refused");
    private static readonly Counter<long> WouldBlockC = M.CreateCounter<long>("dibs.would_block");
    private static readonly Counter<long> WouldQueueC = M.CreateCounter<long>("dibs.would_queue");
    private static readonly Counter<long> AllowedC = M.CreateCounter<long>("dibs.unavailable_allowed");
    private static readonly Counter<long> UnavailableC = M.CreateCounter<long>("dibs.unavailable");
    private long _holds, _refused, _wouldBlock, _wouldQueue, _unavailable, _allowed;

    /// <summary>Requests that held their key and ran.</summary>
    public long Holds => Interlocked.Read(ref _holds);
    /// <summary>Requests answered 423 because the key was taken.</summary>
    public long Refused => Interlocked.Read(ref _refused);
    /// <summary>Shadow mode: requests that enforcing mode would have refused or queued.</summary>
    public long WouldBlock => Interlocked.Read(ref _wouldBlock);
    /// <summary>Shadow mode: the part of <see cref="WouldBlock"/> on routes that queue (enforcing mode would have waited, not refused).</summary>
    public long WouldQueue => Interlocked.Read(ref _wouldQueue);
    /// <summary>Requests answered 503, or in shadow mode run, because dibsd was unreachable.</summary>
    public long Unavailable => Interlocked.Read(ref _unavailable);

    /// <summary>Writes that ran without a lock because dibsd was down and the actor was allowed to (ADR 0009).</summary>
    public long UnavailableAllowed => Interlocked.Read(ref _allowed);

    internal void Allowed() { Interlocked.Increment(ref _allowed); AllowedC.Add(1); }
    internal void Hold() { Interlocked.Increment(ref _holds); HoldsC.Add(1); }
    internal void Refuse() { Interlocked.Increment(ref _refused); RefusedC.Add(1); }
    internal void WouldBlockOne() { Interlocked.Increment(ref _wouldBlock); WouldBlockC.Add(1); }
    internal void WouldQueueOne() { Interlocked.Increment(ref _wouldQueue); WouldQueueC.Add(1); }
    internal void Down() { Interlocked.Increment(ref _unavailable); UnavailableC.Add(1); }
}
