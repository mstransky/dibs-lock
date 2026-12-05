using Dibs.Testing;
using System.Diagnostics;

namespace Dibs.Tests;

public class SecureTests
{
    private static string TempDir()
    {
        var d = Path.Combine(Path.GetTempPath(), "dibs-net-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(d);
        return d;
    }

    [Fact]
    public async Task A_token_is_sent_first_and_a_wrong_one_is_refused()
    {
        var dir = TempDir();
        var auth = Path.Combine(dir, "auth.txt");
        File.WriteAllText(auth, "s3cret-s3cret-s3cret alice team/" + "\n");
        using var server = new DibsTestServer("--auth-file", auth);
        var ok = new DibsClientOptions
        {
            Endpoints = [server.Endpoint], Actor = new DibsActor("alice", "code"), Token = "s3cret-s3cret-s3cret",
            ConnectTimeout = TimeSpan.FromSeconds(2),
        };

        await using (var a = await DibsClient.ConnectAsync(ok))
        {
            await using var lease = await a.HoldAsync("team/1");
            Assert.True(lease.Token > 0);
            var e = await Assert.ThrowsAsync<DibsProtocolException>(() => a.HoldAsync("other/1"));
            Assert.Equal("forbidden", e.Code);
        }

        // A wrong secret is the server's `unauthorized`, not an outage (sdk-spec: it is never retried as if the server were down).
        var bad = await Assert.ThrowsAsync<DibsProtocolException>(() =>
            DibsClient.ConnectAsync(ok with { Token = "not-the-secret-at-all", ConnectTimeout = TimeSpan.FromMilliseconds(500) }));
        Assert.Equal("unauthorized", bad.Code);
        await using var conn = await DibsConnection.ConnectAsync(server.Endpoint);
        var denied = await Assert.ThrowsAsync<DibsProtocolException>(() => conn.RenewAsync("team/1", 1));
        Assert.Equal("unauthorized", denied.Code);
    }

    [Fact]
    public async Task TLS_works_with_a_trusted_certificate_and_not_without()
    {
        var dir = TempDir();
        var crt = Path.Combine(dir, "s.pem");
        var key = Path.Combine(dir, "s.key");
        if (!OpenSsl(dir, crt, key)) return; // no openssl on this machine
        using var server = new DibsTestServer("--tls-cert", crt, "--tls-key", key);

        var trusted = new DibsClientOptions
        {
            Endpoints = [server.Endpoint], Actor = new DibsActor("a", "code"),
            Tls = new DibsTls { CaFile = crt }, ConnectTimeout = TimeSpan.FromSeconds(3),
        };
        await using (var a = await DibsClient.ConnectAsync(trusted))
        {
            await using var lease = await a.HoldAsync("t/tls");
            Assert.True(lease.Token > 0);
        }

        var quick = TimeSpan.FromMilliseconds(500);
        // The system's CAs do not know this certificate.
        await Assert.ThrowsAsync<DibsUnavailableException>(() =>
            DibsClient.ConnectAsync(trusted with { Tls = new DibsTls(), ConnectTimeout = quick }));
        // A plain client gets nothing from a TLS port.
        await using var plain = await DibsClient.ConnectAsync(trusted with { Tls = null, ConnectTimeout = quick });
        await Assert.ThrowsAnyAsync<Exception>(() => plain.HoldAsync("t/x"));
    }

    private static bool OpenSsl(string dir, string crt, string key)
    {
        try
        {
            var p = Process.Start(new ProcessStartInfo("openssl",
                $"req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=localhost -addext subjectAltName=IP:127.0.0.1,DNS:localhost -keyout \"{key}\" -out \"{crt}\"")
            { UseShellExecute = false, CreateNoWindow = true, RedirectStandardError = true, RedirectStandardOutput = true })!;
            p.StandardOutput.ReadToEnd();
            p.StandardError.ReadToEnd();
            p.WaitForExit();
            return p.ExitCode == 0;
        }
        catch (System.ComponentModel.Win32Exception) { return false; }
    }
}
