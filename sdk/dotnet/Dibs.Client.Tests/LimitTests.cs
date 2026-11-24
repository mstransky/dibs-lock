using Dibs.Testing;
using System.Diagnostics;

namespace Dibs.Tests;

public class LimitTests
{
    [Fact]
    public async Task A_rate_limited_request_waits_and_is_sent_again()
    {
        using var server = new DibsTestServer("--max-requests-per-sec", "20", "--request-burst", "5");
        await using var conn = await DibsConnection.ConnectAsync(server.Endpoint);
        var t = Stopwatch.StartNew();
        for (var i = 0; i < 40; i++) await conn.StatusAsync("r/1");
        Assert.True(t.ElapsedMilliseconds > 1000, "40 requests at 20 a second cannot take less");
    }

    [Fact]
    public async Task A_full_server_is_reported_as_such_and_the_client_gets_in_when_a_place_frees()
    {
        using var server = new DibsTestServer("--max-connections", "2");
        var opt = new DibsClientOptions
        {
            Endpoints = [server.Endpoint], Actor = new DibsActor("a", "code"), ConnectTimeout = TimeSpan.FromSeconds(1),
        };
        var first = await DibsClient.ConnectAsync(opt);
        await first.StatusAsync("c/1");
        await using var filler = await DibsConnection.ConnectAsync(server.Endpoint);
        await filler.StatusAsync("c/1");

        // A second connection is turned away, and the connection says why.
        await using (var c = await DibsConnection.ConnectAsync(server.Endpoint))
        {
            await c.Closed.WaitAsync(TimeSpan.FromSeconds(5));
            Assert.True(c.Refused);
            var e = await Assert.ThrowsAsync<IOException>(() => c.StatusAsync("c/1"));
            Assert.Contains("connection limit", e.Message);
        }
        // With a secret the connection is also turned away. The reset can overtake the server's line, so the reason may be lost.
        await Assert.ThrowsAnyAsync<Exception>(() => DibsConnection.ConnectAsync(server.Endpoint, "x", null));

        // A client is in once a place frees.
        await filler.DisposeAsync();
        await using var later = await DibsClient.ConnectAsync(opt with { ConnectTimeout = TimeSpan.FromSeconds(10) });
        await later.StatusAsync("c/1");
    }
}
