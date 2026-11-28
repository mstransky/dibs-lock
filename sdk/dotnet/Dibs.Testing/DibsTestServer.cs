using System.Diagnostics;
using System.Net;
using System.Net.Sockets;

namespace Dibs.Testing;

/// <summary>
/// A private <c>dibsd</c> for your own tests: a free port, in memory (<c>--dev</c>), stopped on dispose.
/// <code>
/// using var server = new DibsTestServer();
/// await using var dibs = await server.ConnectAsync("alice");
/// </code>
/// The binary is found in this order: <c>$DIBSD</c>, the binary shipped in the package (<c>runtimes/&lt;rid&gt;/native/</c>), <c>target/debug/dibsd</c> of the
/// Dibs repository above the test's directory, <c>dibsd</c> on the PATH. It is copied to a temp directory first, so rebuilding it never collides
/// with a running (locked) exe on Windows. Extra flags go to the constructor; <see cref="Stop"/> then
/// <see cref="Start"/> simulates a restart on the same port (state is lost, as without <c>--data</c>).
/// Start it with <c>"--manual-clock"</c> and time stands still until you move it: <c>await server.AdvanceClockAsync(TimeSpan.FromSeconds(31))</c>
/// ends a 30 s lease at once, with no sleeping. Without that flag it throws.
/// </summary>
public sealed class DibsTestServer : IDisposable
{
    private readonly string _exe;
    private readonly string[] _extra;
    private readonly List<DibsClient> _clients = [];
    private Process? _proc;
    private long _now;

    public int Port { get; }
    public string Endpoint => $"127.0.0.1:{Port}";

    public DibsTestServer(params string[] extraArgs)
    {
        _extra = extraArgs;
        _exe = CopyBinary(FindDibsd());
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

    /// <summary>A client of this server; <see cref="Stop"/> disposes it.</summary>
    public async Task<DibsClient> ConnectAsync(string actorId, string kind = "human", CancellationToken ct = default)
    {
        var c = await DibsClient.ConnectAsync(new DibsClientOptions { Endpoints = [Endpoint], Actor = new DibsActor(actorId, kind) }, ct);
        lock (_clients) _clients.Add(c);
        return c;
    }

    /// <summary>Move the server's manual clock forward (leases expire, waiters are granted); returns the new server time in ms.</summary>
    public async Task<long> AdvanceClockAsync(TimeSpan by)
    {
        if (!_extra.Contains("--manual-clock")) throw new InvalidOperationException("AdvanceClockAsync needs new DibsTestServer(\"--manual-clock\")");
        if (by < TimeSpan.Zero) throw new ArgumentOutOfRangeException(nameof(by), "time never goes backwards");
        var to = _now + (long)by.TotalMilliseconds;
        using var tcp = new TcpClient();
        await tcp.ConnectAsync(IPAddress.Loopback, Port);
        using var stream = tcp.GetStream();
        await stream.WriteAsync(System.Text.Encoding.UTF8.GetBytes("{\"id\":1,\"op\":\"advance\",\"to\":" + to + "}\n"));
        using var reader = new StreamReader(stream);
        var reply = await reader.ReadLineAsync().WaitAsync(TimeSpan.FromSeconds(5));
        if (reply is null || !reply.Contains("\"result\":\"ok\"")) throw new InvalidOperationException("advance failed: " + reply);
        _now = to;
        return to;
    }

    private static string FindDibsd()
    {
        var env = Environment.GetEnvironmentVariable("DIBSD");
        if (!string.IsNullOrEmpty(env)) return env;
        var name = OperatingSystem.IsWindows() ? "dibsd.exe" : "dibsd";
        var rid = (OperatingSystem.IsWindows() ? "win" : OperatingSystem.IsMacOS() ? "osx" : "linux") + "-" +
                  System.Runtime.InteropServices.RuntimeInformation.OSArchitecture.ToString().ToLowerInvariant();
        var shipped = Path.Combine(AppContext.BaseDirectory, "runtimes", rid, "native", name);   // NuGet puts it here
        if (File.Exists(shipped)) return shipped;
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            var c = Path.Combine(dir.FullName, "target", "debug", name);
            if (File.Exists(Path.Combine(dir.FullName, "Cargo.toml")) && File.Exists(c)) return c;
        }
        return name;   // the PATH; Start() reports it if it is not there
    }

    private static string CopyBinary(string src)
    {
        if (!File.Exists(src)) return src;   // a name on the PATH: run it in place
        var tmp = Path.Combine(Path.GetTempPath(), "dibsd-copy-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(tmp);
        var dst = Path.Combine(tmp, Path.GetFileName(src));
        File.Copy(src, dst);
        if (!OperatingSystem.IsWindows())
            File.SetUnixFileMode(dst, UnixFileMode.UserRead | UnixFileMode.UserWrite | UnixFileMode.UserExecute);   // a NuGet package drops the bit
        return dst;
    }

    /// <summary>Start the process again after <see cref="Stop"/> (a no-op while it runs).</summary>
    public void Start()
    {
        if (_proc is { HasExited: false }) return;
        _now = 0;   // a manual clock starts at 0 with every process
        var psi = new ProcessStartInfo(_exe) { UseShellExecute = false, CreateNoWindow = true, RedirectStandardError = true };
        foreach (var a in new[] { "--dev", "--listen", Endpoint, "--tick-ms", "50" }.Concat(_extra)) psi.ArgumentList.Add(a);
        try { _proc = Process.Start(psi)!; }
        catch (System.ComponentModel.Win32Exception e)
        {
            throw new InvalidOperationException($"cannot run {_exe}: {e.Message} (set $DIBSD or run `cargo build -p dibsd`)", e);
        }
        _proc.ErrorDataReceived += (_, _) => { };
        _proc.BeginErrorReadLine();
        for (var i = 0; i < 300; i++)
        {
            if (_proc.HasExited) throw new InvalidOperationException($"dibsd exited with code {_proc.ExitCode}; check the flags {string.Join(' ', _extra)}");
            try { using var c = new TcpClient(); c.Connect(IPAddress.Loopback, Port); return; }
            catch (SocketException) { Thread.Sleep(30); }
        }
        Stop();
        throw new TimeoutException("dibsd did not start");
    }

    public void Stop()
    {
        lock (_clients) { foreach (var c in _clients) try { c.DisposeAsync().AsTask().GetAwaiter().GetResult(); } catch { } _clients.Clear(); }
        try { _proc?.Kill(true); _proc?.WaitForExit(3000); } catch { }
        _proc = null;
    }

    public void Dispose() => Stop();
}
