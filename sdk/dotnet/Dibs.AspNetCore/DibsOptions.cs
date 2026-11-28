namespace Dibs.AspNetCore;

/// <summary>What a governed endpoint does when the key is taken.</summary>
public enum DibsMode
{
    /// <summary>Refuse with 423 (or queue, with <see cref="DibsRouteOptions.Queue"/>). The default.</summary>
    Enforce,
    /// <summary>Never block: run the handler anyway and log and count what would have been refused.</summary>
    Shadow,
}

/// <summary>What a write does when dibsd cannot be reached.</summary>
public enum DibsUnavailable
{
    /// <summary>Answer 503 (fail closed). The default.</summary>
    Refuse,
    /// <summary>Run the handler without a lock. The handler's version check still applies.</summary>
    Allow,
}

public sealed class DibsOptions
{
    /// <summary>host:port list of dibsd (several for a cluster).</summary>
    public string[] Endpoints { get; set; } = ["127.0.0.1:7878"];

    public DibsMode Mode { get; set; } = DibsMode.Enforce;

    /// <summary>Serve the Dibs client as an HTTP API for pages, agents and scripts (<see cref="DibsApiExtensions.MapDibsApi"/>). Off by default.</summary>
    public DibsExpose Expose { get; set; } = DibsExpose.Off;

    /// <summary>Where the exposed API lives.</summary>
    public string ExposePath { get; set; } = "/dibs";

    /// <summary>A lease taken over HTTP is released when its caller sends no heartbeat for this long.</summary>
    public TimeSpan ExposeLeaseTtl { get; set; } = TimeSpan.FromSeconds(30);

    /// <summary>Lease window of a hold. Renewed automatically while the handler runs.</summary>
    public TimeSpan Window { get; set; } = TimeSpan.FromSeconds(30);

    /// <summary>How long the first connect (and each later read) waits for dibsd before failing closed with 503.</summary>
    public TimeSpan ConnectTimeout { get; set; } = TimeSpan.FromSeconds(2);

    /// <summary>
    /// Who is calling. The default is the authenticated user name, else the
    /// <c>X-Dibs-Actor</c> header, else "anonymous"; kind comes from
    /// <c>X-Dibs-Actor-Kind</c> (default "human").
    /// </summary>
    public Func<HttpContext, DibsActor> Actor { get; set; } = DefaultActor;

    /// <summary>
    /// What to do with a governed write when dibsd is unreachable, decided per
    /// actor. The default is <see cref="DibsUnavailable.Refuse"/> for everyone
    /// (503). See ADR 0009.
    /// </summary>
    public Func<DibsActor, DibsUnavailable> OnUnavailable { get; set; } = _ => DibsUnavailable.Refuse;

    /// <summary>
    /// Let the actors matching <paramref name="who"/> write without a lock while dibsd is
    /// down; everyone else is still refused. Their writes keep the version check, are
    /// counted (<c>dibs.unavailable_allowed</c>) and carry <c>X-Dibs: unavailable</c>.
    /// </summary>
    public void AllowWhenUnavailable(Func<DibsActor, bool> who) =>
        OnUnavailable = a => who(a) ? DibsUnavailable.Allow : DibsUnavailable.Refuse;

    internal static DibsActor DefaultActor(HttpContext http)
    {
        var id = http.User.Identity?.Name;
        if (string.IsNullOrEmpty(id)) id = http.Request.Headers["X-Dibs-Actor"].ToString();
        if (string.IsNullOrEmpty(id)) id = "anonymous";
        var kind = http.Request.Headers["X-Dibs-Actor-Kind"].ToString();
        return new DibsActor(id, string.IsNullOrEmpty(kind) ? "human" : kind);
    }
}

/// <summary>Per-endpoint settings of <c>WithDibs</c>. The defaults are the right ones for a UI save.</summary>
public sealed class DibsRouteOptions
{
    /// <summary>false (default): a taken key is refused at once with 423. true: wait in the queue.</summary>
    public bool Queue { get; set; }

    /// <summary>With <see cref="Queue"/>: how long to wait before giving up with 423.</summary>
    public TimeSpan QueueTimeout { get; set; } = TimeSpan.FromSeconds(10);

    /// <summary>"short" work may cut in ahead of long waiters when the key is released.</summary>
    public LeaseClass Class { get; set; } = LeaseClass.Long;

    /// <summary>Overrides <see cref="DibsOptions.Window"/>.</summary>
    public TimeSpan? Window { get; set; }
}
