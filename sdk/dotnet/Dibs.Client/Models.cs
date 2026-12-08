using System.Text.Json;

namespace Dibs;

public sealed record DibsActor(string Id, string Kind, string? Principal = null);

/// <summary>The change a writer reports on release (docs/protocol.md).</summary>
public sealed record DibsChange(string Version, string[] Fields);

/// <summary>Reply to acquire / renew / observe. Position (1-based: 1 = next in line) is only set for "queued".</summary>
public sealed record DibsClaim(string Result, long Token, long ExpiresAt, int Position,
    DibsActor? Owner = null, long ExpiresInMs = 0, int QueueDepth = 0);

/// <summary>A key held for offline work: no heartbeat, ends at <see cref="ExpiresAt"/> (server epoch ms) unless extended. Keep
/// <see cref="Key"/> and <see cref="Token"/> (for example next to the draft): they are all you need to come back.
/// <see cref="FirstAt"/> and <see cref="Remaining"/> are set by <c>ReservationAsync</c> only.</summary>
public sealed record DibsReservation(string Key, long Token, long ExpiresAt, long? FirstAt = null, TimeSpan? Remaining = null);

/// <summary>A waiter's request for a turn (ADR 0013). <see cref="At"/> and <see cref="ExpiresAt"/> are server epoch ms.</summary>
public sealed record DibsTurnRequest(string Actor, string? Reason, TimeSpan? Need, long At, long ExpiresAt);

/// <summary>An open request as an administrator sees it (<c>RequestsAsync</c>). <see cref="ReservedLeft"/> is set when the owner holds
/// an offline reservation, which cannot be delegated.</summary>
public sealed record DibsOpenRequest(string Key, long Token, string Waiter, DibsTurnRequest Request, string? Owner = null, TimeSpan? ReservedLeft = null);

public enum LeaseClass { Long, Short }

public enum Urgency { Normal, High }

public sealed record HoldOptions
{
    /// <summary>Lease window. Renewed every window/3.</summary>
    public TimeSpan Window { get; init; } = TimeSpan.FromSeconds(30);
    public LeaseClass Class { get; init; } = LeaseClass.Long;
    public Urgency Urgency { get; init; } = Urgency.Normal;
    /// <summary>Field names the holder intends to write.</summary>
    public string[]? Intent { get; init; }
    /// <summary>Give up waiting in the queue after this long (DibsWaitTimeoutException).</summary>
    public TimeSpan? WaitTimeout { get; init; }
    /// <summary>Defaults to the client's actor.</summary>
    public DibsActor? Actor { get; init; }
    /// <summary>Called with the 1-based queue position (1 = next in line) when queued and whenever it changes.</summary>
    public Action<int>? OnQueued { get; init; }
    /// <summary>Idempotency key for the release; generated when null.</summary>
    public string? IdempotencyKey { get; init; }
    /// <summary>
    /// true (default): join the queue when the key is taken. false: "try" mode,
    /// throw <see cref="DibsBusyException"/> instead and leave no claim behind.
    /// </summary>
    public bool Queue { get; init; } = true;
}

/// <summary>TLS for the connection. With no members set, the system's trusted CAs decide.</summary>
public sealed record DibsTls
{
    /// <summary>A PEM file with the CA certificate(s) to trust instead of the system's (a private CA, or the server's own certificate).</summary>
    public string? CaFile { get; init; }
    /// <summary>A client certificate, for a server run with --tls-client-ca.</summary>
    public System.Security.Cryptography.X509Certificates.X509Certificate2? ClientCertificate { get; init; }
}

public sealed record DibsClientOptions
{
    /// <summary>The secret from the server's --auth-file, sent as the first request on every connection. Default: $DIBS_SECRET.</summary>
    public string? Token { get; init; } = Environment.GetEnvironmentVariable("DIBS_SECRET") is { Length: > 0 } t ? t : null;
    /// <summary>TLS; null is plain TCP. Default: trust the CA file in $DIBS_TLS_CA when that is set, else null.</summary>
    public DibsTls? Tls { get; init; } = Environment.GetEnvironmentVariable("DIBS_TLS_CA") is { Length: > 0 } ca ? new DibsTls { CaFile = ca } : null;
    /// <summary>host:port list, tried in order on (re)connect.</summary>
    public string[] Endpoints { get; init; } = ["127.0.0.1:7878"];
    public DibsActor Actor { get; init; } = new("dibs-client-" + Guid.NewGuid().ToString("N")[..8], "code");
    public TimeSpan MinBackoff { get; init; } = TimeSpan.FromMilliseconds(50);
    public TimeSpan MaxBackoff { get; init; } = TimeSpan.FromSeconds(2);
    /// <summary>How long the initial connect, and read calls while disconnected, wait.</summary>
    public TimeSpan ConnectTimeout { get; init; } = TimeSpan.FromSeconds(2);
}

/// <summary>One event line for a key. <see cref="Raw"/> holds the full JSON.</summary>
public sealed record DibsEvent(string Name, string Key, long Seq, JsonElement Raw)
{
    public long? Token => Raw.TryGetProperty("token", out var t) && t.TryGetInt64(out var v) ? v : null;

    /// <summary>The reported change of a "changed" event.</summary>
    public DibsChange? Change
    {
        get
        {
            if (!Raw.TryGetProperty("change", out var c) || c.ValueKind != JsonValueKind.Object) return null;
            return new DibsChange(c.GetProperty("version").ToString(),
                c.TryGetProperty("fields", out var f) ? f.EnumerateArray().Select(x => x.GetString()!).ToArray() : []);
        }
    }
}

public interface IDibsObserver
{
    Task OnEventAsync(DibsEvent e);
    /// <summary>The server could not replay everything missed: re-read from your database.</summary>
    Task OnGapAsync() => Task.CompletedTask;
}

public class DibsException(string message, Exception? inner = null) : Exception(message, inner);

public sealed class DibsProtocolException(string code, string? message = null, string? hint = null, long retryAfterMs = 0)
    : DibsException(Compose(code, message, hint))
{
    public string Code { get; } = code;

    /// <summary>For <c>rate_limited</c>: when to send the request again. The client already waits and resends for you.</summary>
    public long RetryAfterMs { get; } = retryAfterMs;

    /// <summary>One line on what to do next, from the server (<c>docs/protocol.md#errors</c>).</summary>
    public string? Hint { get; } = hint;

    private static string Compose(string code, string? message, string? hint)
    {
        var text = message ?? $"dibs error: {code}";
        return hint is null ? text : $"{text} ({hint})";
    }
}

/// <summary>The server is at its connection limit and closed this connection (<c>too_many_connections</c>).</summary>
public sealed class DibsRefusedException() : DibsException("dibs is at its connection limit (too_many_connections)");

/// <summary>No connection to a Dibs server (fail closed, design rule 10).</summary>
public sealed class DibsUnavailableException(string message, Exception? inner = null) : DibsException(message, inner);

/// <summary>The key is taken and the caller asked not to queue (<see cref="HoldOptions.Queue"/> = false).</summary>
public sealed class DibsBusyException(string key, DibsActor? owner, long expiresInMs, int queueDepth)
    : DibsException($"'{key}' is held by {owner?.Id ?? "someone"}")
{
    public string Key { get; } = key;
    public DibsActor? Owner { get; } = owner;
    /// <summary>Rest of the owner's current lease.</summary>
    public long ExpiresInMs { get; } = expiresInMs;
    public int QueueDepth { get; } = queueDepth;
}

/// <summary><see cref="IDibsClient.HoldAllAsync"/> found keys held by others. Nothing is held: the keys it took were given back.</summary>
public sealed class DibsBusyAllException(IReadOnlyList<DibsBusyException> blocked)
    : DibsException($"{blocked.Count} key(s) are held by others: "
        + string.Join(", ", blocked.Select(b => $"{b.Key} by {b.Owner?.Id ?? "someone"}")))
{
    /// <summary>Every blocked key in key order (<see cref="DibsBusyException.ExpiresInMs"/> is an estimate).</summary>
    public IReadOnlyList<DibsBusyException> Blocked { get; } = blocked;
}

/// <summary>Throw this from your write when your own version check fails; <see cref="DibsRetry.RetryConflictsAsync{T}"/> retries on it.</summary>
public sealed class DibsConflictException(string message) : DibsException(message);

public sealed class DibsWaitTimeoutException(string key) : DibsException($"timed out waiting for '{key}'");
