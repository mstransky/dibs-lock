using Dibs.Testing;

namespace Dibs.Tests;

public class TestServerTests
{
    [Fact]
    public async Task It_starts_on_a_free_port_and_serves_a_client()
    {
        using var server = new DibsTestServer();
        var a = await server.ConnectAsync("alice");
        await using (var lease = await a.HoldAsync("ts/1")) Assert.True(lease.Token > 0);
        var b = await server.ConnectAsync("bob");
        Assert.Equal(System.Text.Json.JsonValueKind.Null, (await b.StatusAsync("ts/1")).ValueKind);
    }

    [Fact]
    public async Task Extra_flags_are_passed_and_a_restart_forgets_state()
    {
        using var server = new DibsTestServer("--max-connections", "50");
        var a = await server.ConnectAsync("alice");
        await a.HoldAsync("ts/2");
        server.Stop();
        var opts = new DibsClientOptions { Endpoints = [server.Endpoint], ConnectTimeout = TimeSpan.FromMilliseconds(300) };
        await Assert.ThrowsAsync<DibsUnavailableException>(() => DibsClient.ConnectAsync(opts));
        server.Start();
        var again = await server.ConnectAsync("alice");
        Assert.Equal(System.Text.Json.JsonValueKind.Null, (await again.StatusAsync("ts/2")).ValueKind);
    }

    [Fact]
    public void A_bad_flag_is_reported_not_waited_out()
    {
        var e = Assert.Throws<InvalidOperationException>(() => new DibsTestServer("--no-such-flag"));
        Assert.Contains("exited with code", e.Message);
    }
}
