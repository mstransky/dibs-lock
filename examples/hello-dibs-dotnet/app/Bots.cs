using Dibs;
namespace HelloDibs;

/// <summary>Shared services for the demo.</summary>
public sealed class DemoContext(IConfiguration config, NoteStore store, ILogger<DemoContext> log)
{
    public const string Key = "note/1";
    public string Endpoint { get; } = config["Dibs:Endpoint"] ?? "127.0.0.1:7878";
    public NoteStore Store { get; } = store;
    public ILogger Log { get; } = log;
    private int _bots;
    public int NextBot() => Interlocked.Increment(ref _bots);
}

/// <summary>Automatic actors. Each one has its own connection and actor id.</summary>
public sealed class Bots(DemoContext ctx)
{
    /// <summary>Starts a bot in the background and returns its actor id.</summary>
    public string Start(string kind, string? onBehalfOf = null)
    {
        var n = ctx.NextBot();
        switch (kind)
        {
            case "short": return Run($"short-bot-{n}", id => ShortBotAsync(id));
            case "long": return Run($"long-agent-{n}", id => LongAgentAsync(id, onBehalfOf));
            default: throw new ArgumentException($"unknown bot '{kind}'");
        }
    }

    private string Run(string id, Func<string, Task> body)
    {
        _ = Task.Run(async () =>
        {
            try { await body(id); }
            catch (Exception e) { ctx.Log.LogWarning("{Id} failed: {Msg}", id, e.Message); }
        });
        return id;
    }

    /// <summary>Short code job: acquire, wait, ack, bump counter, release.</summary>
    public async Task ShortBotAsync(string id, int workMs = 1500)
    {
        await using var dibs = await DibsConnection.ConnectAsync(ctx.Endpoint);
        var me = new DibsActor(id, "code");
        var c = await dibs.AcquireAsync(DemoContext.Key, me, 5000, "short");
        if (c.Result == "queued") await dibs.GrantedAsync(c.Token);
        await dibs.RenewAsync(DemoContext.Key, c.Token); // ack
        await Task.Delay(workMs);
        var (note, fields) = await WriteAsync(n => new NotePatch(null, null, n.Counter + 1));
        await dibs.ReleaseAsync(DemoContext.Key, c.Token,
            new DibsChange(note.Version.ToString(), fields), Guid.NewGuid().ToString("N"));
    }

    /// <summary>Long autonomous job: hold about 10 s, renewing, then edit the body.</summary>
    public async Task LongAgentAsync(string id, string? principal = null, int holdMs = 10_000)
    {
        await using var dibs = await DibsConnection.ConnectAsync(ctx.Endpoint);
        var me = new DibsActor(id, "autonomous", principal);
        var c = await dibs.AcquireAsync(DemoContext.Key, me, 6000, "long", new[] { "body" });
        if (c.Result == "queued") await dibs.GrantedAsync(c.Token);
        await dibs.RenewAsync(DemoContext.Key, c.Token); // ack
        for (var waited = 0; waited < holdMs; waited += 2000)
        {
            await Task.Delay(2000);
            await dibs.RenewAsync(DemoContext.Key, c.Token);
        }
        var (note, fields) = await WriteAsync(n =>
            new NotePatch(null, n.Body + $"\n[{id}] summary added {DateTime.Now:HH:mm:ss}", null));
        await dibs.ReleaseAsync(DemoContext.Key, c.Token,
            new DibsChange(note.Version.ToString(), fields), Guid.NewGuid().ToString("N"));
    }

    /// <summary>Writes the title with no Dibs at all. Still version-checked, so it cannot lose data.</summary>
    public Note Rogue()
    {
        var (note, _) = WriteAsync(n => new NotePatch($"Rogue edit {DateTime.Now:HH:mm:ss}", null, null)).GetAwaiter().GetResult();
        return note;
    }

    /// <summary>Read-modify-write with the version check; retries when someone else won.</summary>
    private Task<(Note, string[])> WriteAsync(Func<Note, NotePatch> edit)
    {
        for (var attempt = 0; attempt < 5; attempt++)
        {
            var n = ctx.Store.Get();
            var patch = edit(n);
            if (ctx.Store.TryPut(n.Version, patch, out var now)) return Task.FromResult((now, patch.Fields));
        }
        throw new InvalidOperationException("too many version conflicts");
    }
}
