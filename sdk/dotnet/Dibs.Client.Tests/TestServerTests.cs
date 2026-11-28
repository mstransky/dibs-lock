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

    sealed record Note(long Version);

    [Fact]
    public async Task The_readme_queue_delegate_retry_and_policy_snippets_run()
    {
        using var server = new DibsTestServer();
        var holder = await server.ConnectAsync("alice");
        var bobClient = await server.ConnectAsync("bob");
        var dibs = await server.ConnectAsync("carol");
        var key = "note/1";
        var id = 1;
        Task<Note> LoadAsync(int _) => Task.FromResult(new Note(7));
        Task<bool> SaveIfVersionAsync(long _) => Task.FromResult(true);

        await using var lease = await holder.HoldAsync(key);
        var bob = bobClient.HoldAsync(key);
        long token = 0;
        for (var i = 0; i < 100 && token == 0; i++)
        {
            var q = await dibs.QueueAsync(key);
            if (q.GetArrayLength() > 0) token = q[0].GetProperty("token").GetInt64();
            else await Task.Delay(20);
        }
        Assert.True(token > 0);
        // bob hands the key back when he is done, then alice lets go, so the retry below can take it
        _ = Task.Run(async () => { await using (await bob) await Task.Delay(100); await Task.Delay(100); await lease.DisposeAsync(); });

        // docs:queue-cs
        var line = await dibs.QueueAsync(key);                       // waiters in promotion order, each with a token and a why
        await dibs.ReprioritizeAsync(key, token, Urgency.High);      // move a queued waiter up (audited)
        await lease.DelegateAsync(token);                            // hand the key to that waiter; it comes back to you

        await DibsRetry.RetryConflictsAsync(async () =>              // full-jitter backoff, 5 tries by default
        {
            await using var l = await dibs.HoldAsync(key);
            var note = await LoadAsync(id);                          // read afresh on every try
            if (!await SaveIfVersionAsync(note.Version)) throw new DibsConflictException("stale");
            return note;
        });
        // docs:end
        Assert.Equal(1, line.GetArrayLength());

        // docs:policy-cs
        await dibs.SetPolicyAsync("title/", cutinCap: TimeSpan.FromSeconds(5), ageToHigh: TimeSpan.FromMinutes(1));
        await dibs.RemovePolicyAsync("title/");
        // docs:end
    }

    [Fact]
    public async Task The_readme_poll_observe_and_status_snippets_run()
    {
        using var server = new DibsTestServer();
        var dibs = await server.ConnectAsync("alice");
        var other = await server.ConnectAsync("bob");
        await using var held = await other.HoldAsync("note/1");
        var shown = new List<string>();
        void Show(string k, System.Text.Json.JsonElement? _) => shown.Add(k);
        IReadOnlyDictionary<string, string>? last = null;

        // docs:poll-cs
        var r = await dibs.PollAsync(["note/1", "note/2"], last);   // last is null the first time
        last = r.State;
        foreach (var (key, rec) in r.Changed) Show(key, rec);       // rec is null when it went idle
        // docs:end
        Assert.Equal(["note/1"], shown);

        var id = 43;   // not the observed record: a viewer makes it non-idle
        Task ReloadAsync() => Task.CompletedTask;
        // docs:observe-cs
        await using var sub = await dibs.ObserveAsync("order/42", ["title"],
            async e => Console.WriteLine($"{e.Name} {e.Change?.Version}"), onGap: () => ReloadAsync());
        // docs:end

        // docs:status-cs
        var status = await dibs.StatusAsync($"order/{id}");   // JSON null when nobody holds it
        // docs:end
        Assert.Equal(System.Text.Json.JsonValueKind.Null, status.ValueKind);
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
