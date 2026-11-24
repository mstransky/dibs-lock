using System.Net;
using System.Net.Sockets;

namespace Dibs.Tests;

/// <summary>Forwarding proxy whose connections can be cut, to simulate network loss.</summary>
public sealed class CutProxy : IDisposable
{
    private readonly TcpListener _listener;
    private readonly string _target;
    private readonly List<TcpClient> _live = [];
    private volatile bool _blocked;
    private readonly CancellationTokenSource _cts = new();

    public string Endpoint { get; }

    public CutProxy(string target)
    {
        _target = target;
        _listener = new TcpListener(IPAddress.Loopback, 0);
        _listener.Start();
        Endpoint = $"127.0.0.1:{((IPEndPoint)_listener.LocalEndpoint).Port}";
        _ = Task.Run(AcceptLoop);
    }

    /// <summary>Drop every connection and refuse new ones until <see cref="Unblock"/>.</summary>
    public void Block()
    {
        _blocked = true;
        lock (_live) { foreach (var c in _live) c.Dispose(); _live.Clear(); }
    }

    public void Unblock() => _blocked = false;

    private async Task AcceptLoop()
    {
        while (!_cts.IsCancellationRequested)
        {
            TcpClient a;
            try { a = await _listener.AcceptTcpClientAsync(_cts.Token); } catch { return; }
            if (_blocked) { a.Dispose(); continue; }
            _ = Task.Run(async () =>
            {
                try
                {
                    var i = _target.LastIndexOf(':');
                    var b = new TcpClient { NoDelay = true };
                    a.NoDelay = true;
                    await b.ConnectAsync(_target[..i], int.Parse(_target[(i + 1)..]));
                    lock (_live) { _live.Add(a); _live.Add(b); }
                    var t1 = a.GetStream().CopyToAsync(b.GetStream());
                    var t2 = b.GetStream().CopyToAsync(a.GetStream());
                    await Task.WhenAny(t1, t2);
                }
                catch { }
                finally { a.Dispose(); }
            });
        }
    }

    public void Dispose()
    {
        _cts.Cancel();
        _listener.Stop();
        Block();
    }
}
