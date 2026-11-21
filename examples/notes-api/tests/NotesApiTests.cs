using System.Net;
using System.Net.Http.Json;
using System.Text.Json;
using Dibs;
using Dibs.AspNetCore;
using Microsoft.AspNetCore.Mvc.Testing;
using Microsoft.Extensions.DependencyInjection;

namespace NotesApi.Tests;

public class NotesApiTests(DibsdFixture dibsd) : IClassFixture<DibsdFixture>
{
    private WebApplicationFactory<Program> App(string? endpoint = null, DibsMode mode = DibsMode.Enforce) =>
        new WebApplicationFactory<Program>().WithWebHostBuilder(b => b.ConfigureServices(s =>
            s.PostConfigure<DibsOptions>(o =>
            {
                o.Endpoints = [endpoint ?? dibsd.Endpoint];
                o.Mode = mode;
                o.ConnectTimeout = TimeSpan.FromMilliseconds(300);
            })));

    private static HttpRequestMessage Put(string id, string text, int ifMatch, string who)
    {
        var r = new HttpRequestMessage(HttpMethod.Put, $"/notes/{id}") { Content = JsonContent.Create(new { text }) };
        r.Headers.TryAddWithoutValidation("If-Match", ifMatch.ToString());
        r.Headers.TryAddWithoutValidation("X-Dibs-Actor", who);
        return r;
    }

    private async Task<DibsClient> Holder(string key, string who)
    {
        var c = await DibsClient.ConnectAsync(new DibsClientOptions { Endpoints = [dibsd.Endpoint], Actor = new DibsActor(who, "human") });
        await c.HoldAsync(key, new HoldOptions { Window = TimeSpan.FromSeconds(20) });
        return c;
    }

    [Fact]
    public async Task A_free_note_saves_and_the_version_check_still_applies()
    {
        await using var app = App();
        var http = app.CreateClient();
        Assert.Equal(HttpStatusCode.OK, (await http.SendAsync(Put("free", "one", 0, "alice"))).StatusCode);
        Assert.Equal(HttpStatusCode.Conflict, (await http.SendAsync(Put("free", "two", 0, "alice"))).StatusCode);
        Assert.Equal(2, app.Services.GetRequiredService<DibsStats>().Holds);
    }

    [Fact]
    public async Task An_unknown_actor_kind_answers_400_naming_the_valid_kinds()
    {
        await using var app = App();
        var req = Put("kind", "x", 0, "alice");
        req.Headers.TryAddWithoutValidation("X-Dibs-Actor-Kind", "agent");
        var res = await app.CreateClient().SendAsync(req);
        Assert.Equal(HttpStatusCode.BadRequest, res.StatusCode);
        var body = await res.Content.ReadFromJsonAsync<JsonElement>();
        Assert.Equal("bad_actor_kind", body.GetProperty("code").GetString());
        Assert.Contains("autonomous", body.GetProperty("hint").GetString());
    }

    [Fact]
    public async Task A_taken_note_answers_423_with_the_owner()
    {
        await using var app = App();
        await using var holder = await Holder("note/busy", "bob");
        var res = await app.CreateClient().SendAsync(Put("busy", "x", 0, "alice"));
        Assert.Equal(HttpStatusCode.Locked, res.StatusCode);
        Assert.NotNull(res.Headers.RetryAfter);
        var body = await res.Content.ReadFromJsonAsync<JsonElement>();
        Assert.Equal("bob", body.GetProperty("owner").GetProperty("id").GetString());
        Assert.Equal("locked", body.GetProperty("code").GetString());
        Assert.Contains("retry_after_ms", body.GetProperty("hint").GetString());
        Assert.StartsWith("docs/integrate.md#", body.GetProperty("doc").GetString());
        Assert.Equal(1, app.Services.GetRequiredService<DibsStats>().Refused);
    }

    [Fact]
    public async Task Reads_carry_a_dibs_block()
    {
        await using var app = App();
        var http = app.CreateClient();
        await http.SendAsync(Put("read", "hi", 0, "alice"));
        await using var holder = await Holder("note/read", "bob");
        var body = await http.GetFromJsonAsync<JsonElement>("/notes/read");
        Assert.Equal("hi", body.GetProperty("text").GetString());
        var dibs = body.GetProperty("dibs");
        Assert.True(dibs.GetProperty("held").GetBoolean());
        Assert.Equal("bob", dibs.GetProperty("owner").GetProperty("id").GetString());
    }

    [Fact]
    public async Task Without_dibsd_writes_fail_closed_with_503_and_reads_still_work()
    {
        await using var app = App("127.0.0.1:1");
        var http = app.CreateClient();
        var res = await http.SendAsync(Put("down", "x", 0, "alice"));
        Assert.Equal(HttpStatusCode.ServiceUnavailable, res.StatusCode);
        Assert.Equal(1, app.Services.GetRequiredService<DibsStats>().Unavailable);
        var read = await http.GetAsync("/notes/down");
        Assert.Equal(HttpStatusCode.NotFound, read.StatusCode);
    }

    [Fact]
    public async Task When_dibsd_is_down_only_allowed_actors_write_and_the_version_check_still_applies()
    {
        await using var app = new WebApplicationFactory<Program>().WithWebHostBuilder(b => b.ConfigureServices(s =>
            s.PostConfigure<DibsOptions>(o =>
            {
                o.Endpoints = ["127.0.0.1:1"];
                o.ConnectTimeout = TimeSpan.FromMilliseconds(300);
                o.AllowWhenUnavailable(a => a.Id == "alice");
            })));
        var http = app.CreateClient();
        var ok = await http.SendAsync(Put("down2", "one", 0, "alice"));
        Assert.Equal(HttpStatusCode.OK, ok.StatusCode);
        Assert.Equal("unavailable", ok.Headers.GetValues("X-Dibs").Single());
        Assert.Equal(HttpStatusCode.Conflict, (await http.SendAsync(Put("down2", "stale", 0, "alice"))).StatusCode);
        Assert.Equal(HttpStatusCode.ServiceUnavailable, (await http.SendAsync(Put("down2", "x", 1, "agent-7"))).StatusCode);
        Assert.Equal(2, app.Services.GetRequiredService<DibsStats>().UnavailableAllowed);
    }

    [Fact]
    public async Task Shadow_mode_lets_the_edit_through_and_counts_the_conflict()
    {
        await using var app = App(mode: DibsMode.Shadow);
        await using var holder = await Holder("note/shadow", "bob");
        var res = await app.CreateClient().SendAsync(Put("shadow", "x", 0, "alice"));
        Assert.Equal(HttpStatusCode.OK, res.StatusCode);
        Assert.Equal(1, app.Services.GetRequiredService<DibsStats>().WouldBlock);
        Assert.Equal(0, app.Services.GetRequiredService<DibsStats>().WouldQueue);
    }

    [Fact]
    public async Task Shadow_mode_reports_a_queueing_route_as_would_queue_and_does_not_wait()
    {
        await using var app = App(mode: DibsMode.Shadow);
        await using var holder = await Holder("note/q", "bob");
        var res = await app.CreateClient().PostAsJsonAsync("/notes/q/append", new { text = "x" });
        Assert.Equal(HttpStatusCode.OK, res.StatusCode);
        var stats = app.Services.GetRequiredService<DibsStats>();
        Assert.Equal(1, stats.WouldQueue);
        Assert.Equal(1, stats.WouldBlock);
    }

    [Fact]
    public async Task Enforcing_mode_makes_the_queueing_route_wait_for_its_turn()
    {
        await using var app = App();
        await using var bob = await DibsClient.ConnectAsync(new DibsClientOptions { Endpoints = [dibsd.Endpoint], Actor = new DibsActor("bob", "human") });
        var holder = await bob.HoldAsync("note/w", new HoldOptions { Window = TimeSpan.FromSeconds(20) });
        var pending = app.CreateClient().PostAsJsonAsync("/notes/w/append", new { text = "x" });
        await Task.Delay(300);
        Assert.False(pending.IsCompleted);
        await holder.DisposeAsync();
        Assert.Equal(HttpStatusCode.OK, (await pending.WaitAsync(TimeSpan.FromSeconds(5))).StatusCode);
    }
}
