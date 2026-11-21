using Microsoft.Extensions.Options;

namespace Dibs.AspNetCore;

/// <summary>
/// Owns the one <see cref="DibsClient"/> of the process. It connects on first
/// use, so the app starts even when dibsd is down; every request then fails
/// closed (503) until dibsd is reachable.
/// </summary>
public sealed class DibsGateway(IOptions<DibsOptions> options) : IAsyncDisposable
{
    private readonly SemaphoreSlim _gate = new(1, 1);
    private DibsClient? _client;

    public DibsOptions Options { get; } = options.Value;

    /// <summary>The shared client. Throws <see cref="DibsUnavailableException"/> if dibsd cannot be reached.</summary>
    public async Task<IDibsClient> ClientAsync(CancellationToken ct)
    {
        if (_client is { } c) return c;
        await _gate.WaitAsync(ct);
        try
        {
            return _client ??= await DibsClient.ConnectAsync(new DibsClientOptions
            {
                Endpoints = Options.Endpoints,
                ConnectTimeout = Options.ConnectTimeout,
            });
        }
        finally { _gate.Release(); }
    }

    public async ValueTask DisposeAsync()
    {
        if (_client is { } c) await c.DisposeAsync();
    }
}
