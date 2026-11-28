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
    public async Task The_guide_guard_a_write_snippet_runs()
    {
        using var server = new DibsTestServer();
        var dibs = await server.ConnectAsync("alice");
        var id = 42;
        var order = new { Total = 10 };
        var expectedVersion = 1;
        Task<int> SaveAsync(object o, int v) => Task.FromResult(v + 1);

        // docs:guard-cs
        await using (var lease = await dibs.HoldAsync($"order/{id}"))
        {
            var version = await SaveAsync(order, expectedVersion);
            lease.Report(version.ToString());
        }
        // docs:end

        Assert.Equal(System.Text.Json.JsonValueKind.Null, (await dibs.StatusAsync("order/42")).ValueKind);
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
    public async Task AdvanceClock_ends_a_lease_without_waiting()
    {
        using var server = new DibsTestServer("--manual-clock");
        var a = await server.ConnectAsync("alice");
        await using var lease = await a.HoldAsync("clock/1");
        var b = await server.ConnectAsync("bob");
        Assert.NotEqual(System.Text.Json.JsonValueKind.Null, (await b.StatusAsync("clock/1")).ValueKind);
        Assert.Equal(600_000, await server.AdvanceClockAsync(TimeSpan.FromMinutes(10)));
        Assert.Equal(System.Text.Json.JsonValueKind.Null, (await b.StatusAsync("clock/1")).ValueKind);
    }

    [Fact]
    public async Task Ping_reports_the_server_clock()
    {
        using var server = new DibsTestServer("--manual-clock");
        var a = await server.ConnectAsync("alice");
        Assert.Equal(0, (await a.PingAsync()).GetProperty("now").GetInt64());
        await server.AdvanceClockAsync(TimeSpan.FromSeconds(5));
        Assert.Equal(5000, (await a.PingAsync()).GetProperty("now").GetInt64());
    }

    [Fact]
    public async Task AdvanceClock_needs_the_flag()
    {
        using var server = new DibsTestServer();
        await Assert.ThrowsAsync<InvalidOperationException>(() => server.AdvanceClockAsync(TimeSpan.FromSeconds(1)));
    }

    [Fact]
    public void A_bad_flag_is_reported_not_waited_out()
    {
        var e = Assert.Throws<InvalidOperationException>(() => new DibsTestServer("--no-such-flag"));
        Assert.Contains("exited with code", e.Message);
    }
}
