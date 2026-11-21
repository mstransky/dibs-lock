using System.Diagnostics;
using System.Net;
using System.Net.Sockets;

namespace NotesApi.Tests;

/// <summary>
/// Starts a real dibsd from target/debug (run `cargo build -p dibsd` first) on a
/// free port with a temp data dir.
/// </summary>
public sealed class DibsdFixture : IDisposable
{
    private readonly Process _proc;
    private readonly string _data;
    public string Endpoint { get; }

    public DibsdFixture()
    {
        var dir = new DirectoryInfo(AppContext.BaseDirectory);
        while (dir is not null && !File.Exists(Path.Combine(dir.FullName, "Cargo.toml"))) dir = dir.Parent;
        if (dir is null) throw new InvalidOperationException("repo root (Cargo.toml) not found above " + AppContext.BaseDirectory);
        var exe = Path.Combine(dir.FullName, "target", "debug", OperatingSystem.IsWindows() ? "dibsd.exe" : "dibsd");
        if (!File.Exists(exe)) throw new FileNotFoundException("Build the server first: cargo build -p dibsd", exe);

        var l = new TcpListener(IPAddress.Loopback, 0);
        l.Start();
        var port = ((IPEndPoint)l.LocalEndpoint).Port;
        l.Stop();
        Endpoint = $"127.0.0.1:{port}";
        _data = Path.Combine(Path.GetTempPath(), "dibs-notes-test-" + Guid.NewGuid().ToString("N"));

        _proc = Process.Start(new ProcessStartInfo(exe, $"--listen {Endpoint} --data \"{_data}\" --tick-ms 50")
        {
            UseShellExecute = false, CreateNoWindow = true, RedirectStandardError = true,
        })!;
        _proc.ErrorDataReceived += (_, _) => { };
        _proc.BeginErrorReadLine();

        for (var i = 0; i < 100; i++)
        {
            try { using var c = new TcpClient(); c.Connect(IPAddress.Loopback, port); return; }
            catch (SocketException) { Thread.Sleep(50); }
        }
        throw new TimeoutException("dibsd did not start");
    }

    public void Dispose()
    {
        try { _proc.Kill(true); _proc.WaitForExit(3000); } catch { }
        try { Directory.Delete(_data, true); } catch { }
    }
}
