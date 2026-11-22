namespace Dibs;

public static class DibsRetry
{
    /// <summary>
    /// Run <paramref name="fn"/> again when your version check fails (<see cref="DibsConflictException"/>), sleeping a random
    /// time between 0 and min(cap, baseDelay * 2^try) (full jitter, so callers that collided do not collide again).
    /// <paramref name="fn"/> must read afresh each time. Other exceptions, and the last conflict, are thrown. A lost ack
    /// (<see cref="DibsUnavailableException"/>) is deliberately not retried: ask <c>OutcomeAsync(lease.IdempotencyKey)</c>
    /// first, the write may have applied.
    /// </summary>
    public static async Task<T> RetryConflictsAsync<T>(Func<Task<T>> fn, int attempts = 5, TimeSpan? baseDelay = null,
        TimeSpan? cap = null, CancellationToken ct = default)
    {
        var b = (baseDelay ?? TimeSpan.FromMilliseconds(50)).TotalMilliseconds;
        var c = (cap ?? TimeSpan.FromSeconds(2)).TotalMilliseconds;
        for (var i = 0; ; i++)
        {
            try { return await fn(); }
            catch (DibsConflictException) when (i + 1 < attempts)
            {
                await Task.Delay(TimeSpan.FromMilliseconds(Random.Shared.NextDouble() * Math.Min(c, b * Math.Pow(2, Math.Min(i, 20)))), ct);
            }
        }
    }
}
