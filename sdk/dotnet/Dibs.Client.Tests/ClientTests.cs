using Dibs.Testing;
using System.Collections.Concurrent;
using System.Text.Json;

namespace Dibs.Tests;

public class Collector : IDibsObserver
{
    public ConcurrentQueue<DibsEvent> Events { get; } = new();
    public int Gaps;
    public Task OnEventAsync(DibsEvent e) { Events.Enqueue(e); return Task.CompletedTask; }
    public Task OnGapAsync() { Interlocked.Increment(ref Gaps); return Task.CompletedTask; }
    public string[] Versions => Events.Where(e => e.Name == "changed").Select(e => e.Change!.Version).ToArray();
}

public static class Wait
{
    public static async Task Until(Func<bool> cond, int timeoutMs = 3000)
    {
        var until = Environment.TickCount64 + timeoutMs;
        while (!cond())
        {
            if (Environment.TickCount64 > until) throw new TimeoutException("condition not met");
            await Task.Delay(10);
        }
    }
}

public sealed class ServerFixture : IDisposable
{
    public DibsTestServer Server { get; } = new();
    public void Dispose() => Server.Dispose();
}

public class ClientTests : IClassFixture<ServerFixture>
{
    private readonly ServerFixture _s;
    public ClientTests(ServerFixture s) => _s = s;

    private static string Key() => "t/" + Guid.NewGuid().ToString("N");
    private static HoldOptions Opts(int windowMs = 1000, TimeSpan? waitTimeout = null, Action<int>? onQueued = null) =>
        new() { Window = TimeSpan.FromMilliseconds(windowMs), WaitTimeout = waitTimeout, OnQueued = onQueued };

    private Task<DibsClient> NewClient(string name) =>
        DibsClient.ConnectAsync(new DibsClientOptions { Endpoints = [_s.Server.Endpoint], Actor = new DibsActor(name, "code") });

    private static int QueueLength(JsonElement rec) =>
        rec.ValueKind == JsonValueKind.Null ? 0 : rec.GetProperty("queue").GetArrayLength();

    [Fact]
    public async Task A_server_error_carries_its_code_and_a_hint()
    {
        await using var c = await DibsConnection.ConnectAsync(_s.Server.Endpoint);
        var e = await Assert.ThrowsAsync<DibsProtocolException>(() => c.RenewAsync(Key(), 424242));
        Assert.Equal("unknown_token", e.Code);
        Assert.Contains("Acquire again", e.Hint);
        Assert.Contains(e.Hint!, e.Message);
    }

    [Fact]
    public async Task Hold_waits_and_runs_after_first_releases()
    {
        var key = Key();
        await using var a = await NewClient("a");
        await using var b = await NewClient("b");
        var first = await a.HoldAsync(key, Opts());
        var positions = new ConcurrentQueue<int>();
        var second = b.HoldAsync(key, Opts(onQueued: positions.Enqueue));
        await Wait.Until(() => !positions.IsEmpty);
        Assert.False(second.IsCompleted);
        Assert.Equal(1, positions.First());
        await first.DisposeAsync();
        await using var lease2 = await second.WaitAsync(TimeSpan.FromSeconds(3));
        Assert.NotEqual(first.Token, lease2.Token);
        Assert.False(lease2.IsLost);
    }

    [Fact]
    public async Task The_readme_quick_start_needs_only_a_key()
    {
        var key = Key();
        await using var a = await NewClient("a");
        await using (var lease = await a.HoldAsync(key))
        {
            lease.Report("2");
            Assert.Equal(lease.Token, (await a.StatusAsync(key)).GetProperty("owner").GetProperty("token").GetInt64());
        }
        Assert.Equal(JsonValueKind.Null, (await a.StatusAsync(key)).ValueKind);
    }

    [Fact]
    public async Task Try_mode_throws_busy_with_the_owner_and_leaves_no_queue_entry()
    {
        var key = Key();
        await using var a = await NewClient("a");
        await using var b = await NewClient("b");
        await using var first = await a.HoldAsync(key, Opts());
        var busy = await Assert.ThrowsAsync<DibsBusyException>(() => b.HoldAsync(key, Opts() with { Queue = false }));
        Assert.Equal("a", busy.Owner?.Id);
        Assert.Equal(0, QueueLength(await a.StatusAsync(key)));
    }

    [Fact]
    public async Task Callback_form_releases_in_finally()
    {
        var key = Key();
        await using var a = await NewClient("a");
        await Assert.ThrowsAsync<InvalidOperationException>(() =>
            a.HoldAsync(key, Opts(), _ => throw new InvalidOperationException("boom")));
        var queued = false;
        await using var l = await a.HoldAsync(key, Opts(onQueued: _ => queued = true));
        Assert.False(queued);
    }

    [Fact]
    public async Task Auto_renew_keeps_lease_past_its_window()
    {
        var key = Key();
        await using var a = await NewClient("a");
        await using var lease = await a.HoldAsync(key, Opts(300));
        await Task.Delay(1000);
        Assert.False(lease.IsLost);
        var rec = await a.StatusAsync(key);
        Assert.Equal(lease.Token, rec.GetProperty("owner").GetProperty("token").GetInt64());
    }

    [Fact]
    public async Task Lost_fires_when_server_expires_lease()
    {
        var key = Key();
        await using var a = await NewClient("a");
        await using var lease = await a.HoldAsync(key, Opts(300));
        lease.PauseRenewal();
        await Wait.Until(() => lease.Lost.IsCancellationRequested, 3000);
        Assert.IsType<DibsProtocolException>(lease.LostReason);
    }

    [Fact]
    public async Task Release_carries_change_and_observers_get_changed()
    {
        var key = Key();
        await using var viewer = await NewClient("viewer");
        await using var writer = await NewClient("writer");
        var col = new Collector();
        await using var sub = await viewer.ObserveAsync(key, null, col);
        var lease = await writer.HoldAsync(key, Opts());
        lease.Report("7", "title", "body");
        await lease.DisposeAsync();
        await Wait.Until(() => col.Versions.Length == 1);
        Assert.Equal(["title", "body"], col.Events.Single(e => e.Name == "changed").Change!.Fields);
        Assert.Equal("7", col.Versions[0]);
        Assert.NotNull(await writer.OutcomeAsync(lease.IdempotencyKey));
        Assert.Null(await writer.OutcomeAsync("never-used"));
    }

    [Fact]
    public async Task Observe_with_fields_filters_changes()
    {
        var key = Key();
        await using var viewer = await NewClient("viewer");
        await using var writer = await NewClient("writer");
        var col = new Collector();
        await using var sub = await viewer.ObserveAsync(key, ["body"], col);
        var l1 = await writer.HoldAsync(key, Opts()); l1.Report("1", "title"); await l1.DisposeAsync();
        var l2 = await writer.HoldAsync(key, Opts()); l2.Report("2", "body"); await l2.DisposeAsync();
        await Wait.Until(() => col.Versions.Length >= 1);
        await Task.Delay(100);
        Assert.Equal(["2"], col.Versions);
    }

    [Fact]
    public async Task Observe_dispose_leaves()
    {
        var key = Key();
        await using var a = await NewClient("a");
        var sub = await a.ObserveAsync(key, null, new Collector());
        var rec = await a.StatusAsync(key);
        Assert.Equal(1, rec.GetProperty("viewers").GetArrayLength());
        await sub.DisposeAsync();
        var many = await a.StatusManyAsync([key]);
        Assert.False(many.TryGetValue(key, out var r) && r.TryGetProperty("viewers", out var v) && v.GetArrayLength() > 0);
    }

    [Fact]
    public async Task HoldAll_takes_every_key_sorted_and_releases_them_together()
    {
        var p = Key();
        await using var a = await NewClient("alice");
        await using var b = await NewClient("bob");
        var leases = await a.HoldAllAsync([p + "/3", p + "/1", p + "/2", p + "/1"]);
        Assert.Equal([p + "/1", p + "/2", p + "/3"], leases.Select(l => l.Key).ToArray());
        Assert.Equal("alice", (await b.StatusAsync(p + "/3")).GetProperty("owner").GetProperty("actor").GetProperty("id").GetString());
        foreach (var l in leases) await l.DisposeAsync();
        foreach (var n in new[] { "/1", "/2", "/3" }) Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(p + n)).ValueKind);
    }

    [Fact]
    public async Task HoldAll_takes_the_set_with_one_acquire_many()
    {
        var p = Key();
        await using var a = await NewClient("alice");
        await using var b = await NewClient("bob");
        var leases = await a.HoldAllAsync([p + "/2", p + "/1"]);
        Assert.Equal(1, ((DibsClient)a).ManyTries);
        Assert.Equal([p + "/1", p + "/2"], leases.Select(l => l.Key).ToArray());
        Assert.Equal("alice", (await b.StatusAsync(p + "/2")).GetProperty("owner").GetProperty("actor").GetProperty("id").GetString());
        foreach (var l in leases) await l.DisposeAsync();
        Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(p + "/2")).ValueKind);
    }

    [Fact]
    public async Task HoldAll_returns_a_key_the_same_actor_holds_elsewhere_and_never_releases_it()
    {
        var p = Key();
        await using var a1 = await NewClient("alice");
        await using var a2 = await NewClient("alice");
        await using var held = await a1.HoldAsync(p + "/2");
        await a2.HoldAllAsync([p + "/1", p + "/2", p + "/3"], new HoldOptions(), async ls =>
        {
            Assert.Equal(3, ls.Count);
            await Task.CompletedTask;
        });
        Assert.Equal("alice", (await a1.StatusAsync(p + "/2")).GetProperty("owner").GetProperty("actor").GetProperty("id").GetString());
        Assert.Equal(JsonValueKind.Null, (await a1.StatusAsync(p + "/3")).ValueKind);
    }

    [Fact]
    public async Task HoldAll_falls_back_to_one_acquire_per_key_when_the_server_refuses_acquire_many()
    {
        using var server = new DibsTestServer("--disable-acquire-many");
        await using var a = await DibsClient.ConnectAsync(server.Endpoint);
        await using var b = await DibsClient.ConnectAsync(new DibsClientOptions { Endpoints = [server.Endpoint], Actor = new DibsActor("bob", "human") });
        var leases = await a.HoldAllAsync(["f/2", "f/1"]);
        Assert.Equal(1, ((DibsClient)a).ManyTries);
        Assert.Equal(["f/1", "f/2"], leases.Select(l => l.Key).ToArray());
        foreach (var l in leases) await l.DisposeAsync();
        await a.HoldAllAsync(["f/3"], new HoldOptions(), _ => Task.CompletedTask);
        Assert.Equal(1, ((DibsClient)a).ManyTries); // remembered for a while
        await using var l5 = await b.HoldAsync("f/5");
        await Assert.ThrowsAsync<DibsBusyAllException>(() => a.HoldAllAsync(["f/4", "f/5"]));
        Assert.Equal(JsonValueKind.Null, (await b.StatusAsync("f/4")).ValueKind);
    }

    [Fact]
    public async Task HoldAll_a_failed_ack_releases_every_key_of_the_set()
    {
        var p = Key();
        await using var a = await NewClient("alice");
        await using var b = await NewClient("bob");
        ((DibsClient)a).BeforeSetAck = _ => throw new InvalidOperationException("ack failed");
        await Assert.ThrowsAsync<InvalidOperationException>(() => a.HoldAllAsync([p + "/1", p + "/2", p + "/3"]));
        ((DibsClient)a).BeforeSetAck = null;
        foreach (var k in new[] { "/1", "/2", "/3" })
            Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(p + k)).ValueKind);
    }

    [Fact]
    public async Task HoldAll_with_a_busy_key_holds_nothing_and_names_every_blocker()
    {
        var p = Key();
        await using var a = await NewClient("alice");
        await using var b = await NewClient("bob");
        await using var c = await NewClient("carol");
        await using var l2 = await b.HoldAsync(p + "/2");
        await using var l4 = await c.HoldAsync(p + "/4");
        var e = await Assert.ThrowsAsync<DibsBusyAllException>(() => a.HoldAllAsync([p + "/1", p + "/2", p + "/3", p + "/4"]));
        Assert.Equal([(p + "/2", "bob"), (p + "/4", "carol")], e.Blocked.Select(x => (x.Key, x.Owner?.Id)).ToArray());
        Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(p + "/1")).ValueKind);
        Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(p + "/3")).ValueKind);
    }

    [Fact]
    public async Task HoldAll_keeps_keys_this_client_already_holds_also_when_it_fails()
    {
        var p = Key();
        await using var a = await NewClient("alice");
        await using var b = await NewClient("bob");
        await using var mine = await a.HoldAsync(p + "/1");
        var theirs = await b.HoldAsync(p + "/3");
        var e = await Assert.ThrowsAsync<DibsBusyAllException>(() => a.HoldAllAsync([p + "/1", p + "/2", p + "/3"]));
        Assert.Equal([p + "/3"], e.Blocked.Select(x => x.Key).ToArray());
        Assert.Equal("alice", (await b.StatusAsync(p + "/1")).GetProperty("owner").GetProperty("actor").GetProperty("id").GetString());
        Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(p + "/2")).ValueKind);
        await theirs.DisposeAsync();
        var leases = await a.HoldAllAsync([p + "/1", p + "/2", p + "/3"]);
        Assert.Same(mine, leases[0]);
        await leases[1].DisposeAsync();
        await leases[2].DisposeAsync();
        Assert.Equal("alice", (await b.StatusAsync(p + "/1")).GetProperty("owner").GetProperty("actor").GetProperty("id").GetString());
    }

    [Fact]
    public async Task HoldAll_refuses_an_empty_list_and_too_many_keys_and_the_body_form_releases_after_an_error()
    {
        var p = Key();
        await using var a = await NewClient("alice");
        await using var b = await NewClient("bob");
        await Assert.ThrowsAsync<ArgumentException>(() => a.HoldAllAsync([]));
        await Assert.ThrowsAsync<ArgumentException>(() =>
            a.HoldAllAsync(Enumerable.Range(0, DibsClient.HoldAllMaxKeys + 1).Select(i => p + "/many" + i)));
        await Assert.ThrowsAsync<InvalidOperationException>(() =>
            a.HoldAllAsync([p + "/1", p + "/2"], new HoldOptions { Queue = false }, _ => throw new InvalidOperationException("boom")));
        Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(p + "/1")).ValueKind);
        Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(p + "/2")).ValueKind);
    }

    [Fact]
    public async Task HoldAll_ignores_the_queue_option_and_never_waits()
    {
        var p = Key();
        await using var a = await NewClient("alice");
        await using var b = await NewClient("bob");
        await using var theirs = await b.HoldAsync(p + "/1");
        await Assert.ThrowsAsync<DibsBusyAllException>(() => a.HoldAllAsync([p + "/1"], new HoldOptions { Queue = true }));
        Assert.Equal(0, (await b.StatusAsync(p + "/1")).GetProperty("queue").GetArrayLength());
    }

    [Fact]
    public async Task HoldAll_leaves_a_hold_the_caller_already_had_and_one_the_same_actor_holds_elsewhere()
    {
        var p = Key();
        await using var a = await NewClient("alice");
        await using var a2 = await NewClient("alice");
        await using var b = await NewClient("bob");
        await using (var mine = await a.HoldAsync(p + "/f1"))
        {
            await a.HoldAllAsync([p + "/f1", p + "/f2"], new HoldOptions(), _ => Task.CompletedTask);
            Assert.Equal("alice", (await b.StatusAsync(p + "/f1")).GetProperty("owner").GetProperty("actor").GetProperty("id").GetString());
            Assert.False(mine.IsLost);
            Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(p + "/f2")).ValueKind);
        }
        await using var other = await a2.HoldAsync(p + "/g1");
        var theirs = await b.HoldAsync(p + "/g3");
        var e = await Assert.ThrowsAsync<DibsBusyAllException>(() => a.HoldAllAsync([p + "/g1", p + "/g2", p + "/g3"]));
        Assert.Equal([p + "/g3"], e.Blocked.Select(x => x.Key).ToArray());
        Assert.Equal("alice", (await b.StatusAsync(p + "/g1")).GetProperty("owner").GetProperty("actor").GetProperty("id").GetString());
        Assert.False(other.IsLost);
        Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(p + "/g2")).ValueKind);
        await theirs.DisposeAsync();
        await a.HoldAllAsync([p + "/g1", p + "/g2"], new HoldOptions(), _ => Task.CompletedTask);
        Assert.Equal("alice", (await b.StatusAsync(p + "/g1")).GetProperty("owner").GetProperty("actor").GetProperty("id").GetString());
    }

    [Fact]
    public async Task A_claim_still_waiting_in_line_is_not_a_hold_for_HoldAll()
    {
        var k = Key();
        await using var a = await NewClient("alice");
        await using var b = await NewClient("bob");
        await using var theirs = await b.HoldAsync(k);
        var waiting = Task.Run(async () =>
        {
            try { await using var _ = await a.HoldAsync(k, new HoldOptions { WaitTimeout = TimeSpan.FromSeconds(3) }); }
            catch (DibsException) { }
        });
        for (var i = 0; i < 250 && (await b.StatusAsync(k)).GetProperty("queue").GetArrayLength() == 0; i++) await Task.Delay(20);
        await Assert.ThrowsAsync<DibsBusyAllException>(() => a.HoldAllAsync([k]));
        await theirs.DisposeAsync();
        await waiting;
    }

    [Fact]
    public async Task A_detached_lease_ends_with_its_window_when_nobody_renews()
    {
        var k = Key();
        await using var a = await NewClient("alice");
        await using var b = await NewClient("bob");
        var lease = await a.HoldAsync(k, new HoldOptions { Window = TimeSpan.FromMilliseconds(900) });
        var token = await lease.DetachAsync();
        Assert.True(await a.RenewAsync(k, token) > 0);
        await Task.Delay(1800); // two windows with no heartbeat: the lease's own timer must be stopped
        Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(k)).ValueKind);
    }

    [Fact]
    public async Task Detach_stops_the_heartbeat_and_renew_by_key_and_token_keeps_the_hold()
    {
        var k = Key();
        await using var a = await NewClient("alice");
        await using var b = await NewClient("bob");
        var lease = await a.HoldAsync(k);
        var token = await lease.DetachAsync();
        Assert.Equal(lease.Token, token);
        await lease.DisposeAsync(); // does nothing now
        Assert.Equal("alice", (await b.StatusAsync(k)).GetProperty("owner").GetProperty("actor").GetProperty("id").GetString());
        Assert.True(await a.RenewAsync(k, token) > 0);
        await a.ReleaseAsync(k, token);
        Assert.Equal(JsonValueKind.Null, (await b.StatusAsync(k)).ValueKind);
        var e = await Assert.ThrowsAnyAsync<DibsProtocolException>(() => a.RenewAsync(k, token));
        Assert.Contains(e.Code, new[] { "unknown_token", "not_owner" });
    }

    [Fact]
    public async Task Poll_returns_only_what_changed_since_the_last_look()
    {
        var key = Key();
        string[] keys = [key, key + "-other"];
        await using var a = await NewClient("a");
        await using var b = await NewClient("b");
        var r = await a.PollAsync(keys);
        Assert.Empty(r.Changed);
        Assert.Empty(r.State);
        var lease = await a.HoldAsync(key);
        r = await a.PollAsync(keys, r.State);
        Assert.Equal([key], r.Changed.Keys);
        Assert.Empty((await a.PollAsync(keys, r.State)).Changed);              // nothing moved: a renewal is not a change
        var waiting = b.HoldAsync(key, new HoldOptions { WaitTimeout = TimeSpan.FromSeconds(10) });
        for (var i = 0; i < 250 && (await a.StatusAsync(key)).GetProperty("queue").GetArrayLength() < 1; i++) await Task.Delay(20);
        var r2 = await a.PollAsync(keys, r.State);
        Assert.Equal([key], r2.Changed.Keys);
        Assert.Equal(1, r2.Changed[key]!.Value.GetProperty("queue").GetArrayLength());
        await lease.DisposeAsync();
        var bl = await waiting;
        var r3 = await a.PollAsync(keys, r2.State);
        Assert.Equal("b", r3.Changed[key]!.Value.GetProperty("owner").GetProperty("actor").GetProperty("id").GetString());
        await bl.DisposeAsync();
        var r4 = await a.PollAsync(keys, r3.State);
        Assert.Null(r4.Changed[key]);
        Assert.Empty(r4.State);
    }

    [Fact]
    public async Task Cancelling_while_queued_leaves_the_queue()
    {
        var key = Key();
        await using var a = await NewClient("a");
        await using var b = await NewClient("b");
        await using var first = await a.HoldAsync(key, Opts());
        using var cts = new CancellationTokenSource();
        var pos = new ConcurrentQueue<int>();
        var waiting = b.HoldAsync(key, Opts(onQueued: pos.Enqueue), cts.Token);
        await Wait.Until(() => !pos.IsEmpty);
        cts.Cancel();
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => waiting);
        await Wait.Until(() => QueueLength(a.StatusAsync(key).Result) == 0);
    }

    [Fact]
    public async Task Wait_timeout_throws_and_leaves_the_queue()
    {
        var key = Key();
        await using var a = await NewClient("a");
        await using var b = await NewClient("b");
        await using var first = await a.HoldAsync(key, Opts());
        await Assert.ThrowsAsync<DibsWaitTimeoutException>(() => b.HoldAsync(key, Opts(waitTimeout: TimeSpan.FromMilliseconds(200))));
        await Wait.Until(() => QueueLength(a.StatusAsync(key).Result) == 0);
    }

    [Fact]
    public async Task Queue_shows_promotion_order_and_a_waiter_can_be_reprioritized()
    {
        var key = Key();
        await using var a = await NewClient("a");
        await using var b = await NewClient("b");
        await using var c = await NewClient("c");
        await using var first = await a.HoldAsync(key, Opts());
        var tb = b.HoldAsync(key, Opts());
        await Wait.Until(() => QueueLength(a.StatusAsync(key).Result) == 1);
        var tc = c.HoldAsync(key, Opts());
        await Wait.Until(() => QueueLength(a.StatusAsync(key).Result) == 2);
        var q = await a.QueueAsync(key);
        Assert.Equal(["b", "c"], q.EnumerateArray().Select(e => e.GetProperty("actor").GetString()!).ToArray());
        var cToken = q.EnumerateArray().First(e => e.GetProperty("actor").GetString() == "c").GetProperty("token").GetInt64();
        await a.ReprioritizeAsync(key, cToken, Urgency.High);
        q = await a.QueueAsync(key);
        Assert.Equal(["c", "b"], q.EnumerateArray().Select(e => e.GetProperty("actor").GetString()!).ToArray());
        await first.DisposeAsync();
        await using var got = await tc.WaitAsync(TimeSpan.FromSeconds(3));
        Assert.False(tb.IsCompleted);
        await got.DisposeAsync();
        await using var last = await tb.WaitAsync(TimeSpan.FromSeconds(3));
    }

    [Fact]
    public async Task A_policy_for_a_prefix_changes_how_long_a_waiter_takes_to_age()
    {
        var key = Key();
        var prefix = key[..^1];
        await using var a = await NewClient("a");
        await using var b = await NewClient("b");
        await using var first = await a.HoldAsync(key, Opts());
        var tb = b.HoldAsync(key, Opts());
        await Wait.Until(() => QueueLength(a.StatusAsync(key).Result) == 1);
        Assert.Equal("fifo", (await a.QueueAsync(key))[0].GetProperty("why").GetString());   // the default: 5 minutes
        await a.SetPolicyAsync(prefix, ageToHigh: TimeSpan.FromMilliseconds(100));           // 0 would switch aging off
        await Task.Delay(300);
        var e = (await a.QueueAsync(key))[0];
        Assert.Equal("aged", e.GetProperty("why").GetString());
        Assert.Equal("high", e.GetProperty("effective").GetString());
        await a.RemovePolicyAsync(prefix);                                                   // accepted (a waiter that already aged stays aged)
        await first.DisposeAsync();
        await using var l = await tb.WaitAsync(TimeSpan.FromSeconds(3));
    }

    [Fact]
    public async Task A_delegated_key_goes_to_the_chosen_waiter_and_comes_back_to_the_delegator()
    {
        var key = Key();
        await using var a = await NewClient("a");
        await using var b = await NewClient("b");
        await using var x = await NewClient("x");
        await using var la = await a.HoldAsync(key, Opts());
        var tx = x.HoldAsync(key, Opts());
        await Wait.Until(() => QueueLength(a.StatusAsync(key).Result) == 1);
        var tb = b.HoldAsync(key, Opts());
        await Wait.Until(() => QueueLength(a.StatusAsync(key).Result) == 2);
        var bToken = (await a.QueueAsync(key)).EnumerateArray().First(e => e.GetProperty("actor").GetString() == "b").GetProperty("token").GetInt64();
        await la.DelegateAsync(bToken);                                     // "let b go first"
        await using var lb = await tb.WaitAsync(TimeSpan.FromSeconds(3));
        Assert.False(tx.IsCompleted);                                       // b went ahead of x
        await lb.DisposeAsync();
        Assert.Equal("a", (await a.StatusAsync(key)).GetProperty("owner").GetProperty("actor").GetProperty("id").GetString());
        await la.DisposeAsync();
        await using var lx = await tx.WaitAsync(TimeSpan.FromSeconds(3));
    }

    [Fact]
    public async Task RetryConflicts_retries_a_failed_version_check_with_backoff_and_then_gives_up()
    {
        var tries = 0;
        var v = await DibsRetry.RetryConflictsAsync(() =>
        {
            if (++tries < 3) throw new DibsConflictException("stale");
            return Task.FromResult(tries);
        }, 5, TimeSpan.FromMilliseconds(5), TimeSpan.FromMilliseconds(10));
        Assert.Equal(3, v);

        tries = 0;
        await Assert.ThrowsAsync<DibsConflictException>(() => DibsRetry.RetryConflictsAsync<int>(() => { tries++; throw new DibsConflictException("stale"); },
            4, TimeSpan.FromMilliseconds(1), TimeSpan.FromMilliseconds(2)));
        Assert.Equal(4, tries);

        tries = 0;
        await Assert.ThrowsAsync<InvalidOperationException>(() => DibsRetry.RetryConflictsAsync<int>(() => { tries++; throw new InvalidOperationException("boom"); }));
        Assert.Equal(1, tries);                                             // other errors are not retried
    }

    [Fact]
    public async Task Urgent_waiter_is_promoted_first()
    {
        var key = Key();
        await using var a = await NewClient("a");
        await using var b = await NewClient("b");
        await using var c = await NewClient("c");
        var first = await a.HoldAsync(key, Opts());
        var normal = b.HoldAsync(key, Opts());
        await Wait.Until(() => QueueLength(a.StatusAsync(key).Result) == 1);
        var urgent = c.HoldAsync(key, Opts() with { Urgency = Urgency.High });
        await Wait.Until(() => QueueLength(a.StatusAsync(key).Result) == 2);
        await first.DisposeAsync();
        var got = await urgent.WaitAsync(TimeSpan.FromSeconds(3));
        Assert.False(normal.IsCompleted);
        await got.DisposeAsync();
        await using var l = await normal.WaitAsync(TimeSpan.FromSeconds(3));
    }
}

public class UnavailableTests
{
    [Fact]
    public async Task Connect_to_nothing_is_unavailable()
    {
        var opts = new DibsClientOptions { Endpoints = [$"127.0.0.1:{DibsTestServer.FreePort()}"], ConnectTimeout = TimeSpan.FromMilliseconds(300) };
        await Assert.ThrowsAsync<DibsUnavailableException>(() => DibsClient.ConnectAsync(opts));
    }

    [Fact]
    public async Task Hold_fails_closed_when_server_is_stopped()
    {
        using var server = new DibsTestServer();
        await using var c = await DibsClient.ConnectAsync(server.Endpoint);
        server.Stop();
        await Assert.ThrowsAsync<DibsUnavailableException>(() =>
            c.HoldAsync("t/x", new HoldOptions { Window = TimeSpan.FromMilliseconds(300) }));
    }
}

public class ReconnectTests
{
    private static HoldOptions Opts(int ms) => new() { Window = TimeSpan.FromMilliseconds(ms) };

    private static DibsClientOptions Via(string ep, string name) =>
        new() { Endpoints = [ep], Actor = new DibsActor(name, "code"), MaxBackoff = TimeSpan.FromMilliseconds(200) };

    [Fact]
    public async Task Observer_resumes_and_replays_missed_changes_without_duplicates()
    {
        using var server = new DibsTestServer();
        using var proxy = new CutProxy(server.Endpoint);
        await using var viewer = await DibsClient.ConnectAsync(Via(proxy.Endpoint, "viewer"));
        await using var writer = await DibsClient.ConnectAsync(server.Endpoint);
        var col = new Collector();
        await using var sub = await viewer.ObserveAsync("t/r", null, col);

        async Task Write(string v) { var l = await writer.HoldAsync("t/r", Opts(1000)); l.Report(v, "f"); await l.DisposeAsync(); }
        await Write("1");
        await Wait.Until(() => col.Versions.Length == 1);

        proxy.Block();
        await Write("2");
        await Write("3");
        proxy.Unblock();

        await Wait.Until(() => col.Versions.Length == 3, 5000);
        Assert.Equal(["1", "2", "3"], col.Versions);
        Assert.Equal(0, col.Gaps);

        await Write("4");
        await Wait.Until(() => col.Versions.Length == 4);
        Assert.Equal(["1", "2", "3", "4"], col.Versions);
    }

    [Fact]
    public async Task Observer_gets_gap_when_the_log_cannot_cover_the_outage()
    {
        using var server = new DibsTestServer("--change-log-len", "2");
        using var proxy = new CutProxy(server.Endpoint);
        await using var viewer = await DibsClient.ConnectAsync(Via(proxy.Endpoint, "viewer"));
        await using var writer = await DibsClient.ConnectAsync(server.Endpoint);
        var col = new Collector();
        await using var sub = await viewer.ObserveAsync("t/g", null, col);
        proxy.Block();
        for (var i = 1; i <= 5; i++) { var l = await writer.HoldAsync("t/g", Opts(1000)); l.Report(i.ToString(), "f"); await l.DisposeAsync(); }
        proxy.Unblock();
        await Wait.Until(() => Volatile.Read(ref col.Gaps) == 1, 5000);
        Assert.Empty(col.Versions);
    }

    [Fact]
    public async Task Lease_survives_a_short_outage()
    {
        using var server = new DibsTestServer();
        using var proxy = new CutProxy(server.Endpoint);
        await using var c = await DibsClient.ConnectAsync(Via(proxy.Endpoint, "holder"));
        await using var lease = await c.HoldAsync("t/s", Opts(1500));
        proxy.Block();
        await Task.Delay(300);
        proxy.Unblock();
        await Task.Delay(800);
        Assert.False(lease.IsLost);
        var rec = await c.StatusAsync("t/s");
        Assert.Equal(lease.Token, rec.GetProperty("owner").GetProperty("token").GetInt64());
    }

    [Fact]
    public async Task Lease_is_lost_when_the_outage_outlasts_the_window()
    {
        using var server = new DibsTestServer();
        using var proxy = new CutProxy(server.Endpoint);
        await using var c = await DibsClient.ConnectAsync(Via(proxy.Endpoint, "holder"));
        await using var lease = await c.HoldAsync("t/l", Opts(300));
        proxy.Block();
        await Wait.Until(() => lease.Lost.IsCancellationRequested, 3000);
        await Assert.ThrowsAsync<DibsUnavailableException>(() => c.HoldAsync("t/l2", Opts(300)));
    }
}
