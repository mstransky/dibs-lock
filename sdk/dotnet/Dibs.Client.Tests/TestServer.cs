using System.Diagnostics;
using System.Net;
using System.Net.Sockets;

namespace Dibs.Tests;

/// <summary>
/// A real dibsd. The binary is copied to a temp dir first, so a rebuild of
/// target/debug never collides with a running (locked) exe on Windows.
/// </summary>
public sealed class TestServer : IDisposable
{
    private static readonly Lazy<string> Exe = new(CopyBinary);
    private static readonly Lazy<bool> Dev = new(() => SupportsDev(Exe.Value));
    private readonly string _data = Path.Combine(Path.GetTempPath(), "dibs-sdk-test-" + Guid.NewGuid().ToString("N"));
    private readonly string[] _extra;
    private Process? _proc;

    public int Port { get; }
    public string Endpoint => $"127.0.0.1:{Port}";

    public TestServer(params string[] extraArgs)
    {
        _extra = extraArgs;
        Port = FreePort();
        Start();
    }

    public static int FreePort()
    {
        var l = new TcpListener(IPAddress.Loopback, 0);
        l.Start();
        var port = ((IPEndPoint)l.LocalEndpoint).Port;
        l.Stop();
        return port;
    }

    private static string CopyBinary()
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir is not null && !File.Exists(Path.Combine(dir.FullName, "Cargo.toml"))) dir = dir.Parent;
        if (dir is null) throw new InvalidOperationException("repo root (Cargo.toml) not found above " + AppContext.BaseDirectory);
        var name = OperatingSystem.IsWindows() ? "dibsd.exe" : "dibsd";
        var src = Path.Combine(dir.FullName, "target", "debug", name);
        if (!File.Exists(src)) throw new FileNotFoundException("Build the server first: cargo build -p dibsd", src);
        var tmp = Path.Combine(Path.GetTempPath(), "dibsd-copy-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(tmp);
        var dst = Path.Combine(tmp, name);
        File.Copy(src, dst);
        return dst;
    }

    private static bool SupportsDev(string exe)
    {
        using var p = Process.Start(new ProcessStartInfo(exe, "--help") { RedirectStandardOutput = true, UseShellExecute = false, CreateNoWindow = true })!;
        var text = p.StandardOutput.ReadToEnd();
        p.WaitForExit(3000);
        return text.Contains("--dev");
    }

    public void Start()
    {
        var args = $"--listen {Endpoint} --tick-ms 50 " + string.Join(' ', _extra);
        args += Dev.Value ? " --dev" : $" --data \"{_data}\"";
        _proc = Process.Start(new ProcessStartInfo(Exe.Value, args)
        {
            UseShellExecute = false, CreateNoWindow = true, RedirectStandardError = true,
        })!;
        _proc.ErrorDataReceived += (_, _) => { };
        _proc.BeginErrorReadLine();
        for (var i = 0; i < 100; i++)
        {
            try { using var c = new TcpClient(); c.Connect(IPAddress.Loopback, Port); return; }
            catch (SocketException) { Thread.Sleep(30); }
        }
        throw new TimeoutException("dibsd did not start");
    }

    public void Stop()
    {
        try { _proc?.Kill(true); _proc?.WaitForExit(3000); } catch { }
        _proc = null;
    }

    public void Dispose()
    {
        Stop();
        try { Directory.Delete(_data, true); } catch { }
    }
}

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
