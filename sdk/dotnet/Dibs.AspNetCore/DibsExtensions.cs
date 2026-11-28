using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.RegularExpressions;
using Microsoft.Extensions.DependencyInjection.Extensions;
using Microsoft.Extensions.Logging;

namespace Dibs.AspNetCore;

public static partial class DibsExtensions
{
    private const string ChangeItem = "Dibs.Change";

    /// <summary>Register Dibs. Call once at startup.</summary>
    public static IServiceCollection AddDibs(this IServiceCollection services, Action<DibsOptions>? configure = null)
    {
        services.AddOptions<DibsOptions>();
        if (configure is not null) services.Configure(configure);
        services.TryAddSingleton<DibsGateway>();
        services.TryAddSingleton<DibsStats>();
        services.TryAddSingleton<DibsApiLeases>();
        return services;
    }

    /// <summary>
    /// Govern a write endpoint: hold <paramref name="key"/> (a template such as
    /// <c>note/{id}</c>, filled from route values) around the handler.
    /// A taken key answers 423 with the owner; an unreachable dibsd answers 503.
    /// The handler's own version check stays mandatory.
    /// </summary>
    public static TBuilder WithDibs<TBuilder>(this TBuilder builder, string key, Action<DibsRouteOptions>? configure = null)
        where TBuilder : IEndpointConventionBuilder
    {
        var route = new DibsRouteOptions();
        configure?.Invoke(route);
        return builder.AddEndpointFilter(async (ctx, next) => await HoldAround(ctx, next, key, route));
    }

    /// <summary>
    /// Add a <c>dibs</c> block (owner, queue, viewers) to the JSON object a read
    /// endpoint returns. Reads never fail because dibsd is down; the block then
    /// says <c>"available": false</c>.
    /// </summary>
    public static TBuilder WithDibsRead<TBuilder>(this TBuilder builder, string key)
        where TBuilder : IEndpointConventionBuilder =>
        builder.AddEndpointFilter(async (ctx, next) => await ReadBlock(ctx, next, key));

    /// <summary>Report the version (and fields) the handler committed; sent with the release.</summary>
    public static void ReportDibsChange(this HttpContext http, string version, params string[] fields) =>
        http.Items[ChangeItem] = new DibsChange(version, fields);

    // ---- write path ------------------------------------------------------------

    private static async ValueTask<object?> HoldAround(EndpointFilterInvocationContext ctx, EndpointFilterDelegate next,
        string template, DibsRouteOptions route)
    {
        var http = ctx.HttpContext;
        var gw = http.RequestServices.GetRequiredService<DibsGateway>();
        var stats = http.RequestServices.GetRequiredService<DibsStats>();
        var log = http.RequestServices.GetRequiredService<ILoggerFactory>().CreateLogger("Dibs");
        var shadow = gw.Options.Mode == DibsMode.Shadow;
        var key = ResolveKey(template, http);
        var actor = gw.Options.Actor(http);
        if (!ActorKinds.Contains(actor.Kind))
            return Results.Json(new
            {
                error = "bad_actor_kind",
                code = "bad_actor_kind",
                hint = $"'{actor.Kind}' is not an actor kind; send X-Dibs-Actor-Kind as one of: human, assisted (an AI drafting for a present person), autonomous (an AI on its own), code (a job or integration).",
                doc = ErrorsDoc,
                actor = actor.Id,
            }, statusCode: StatusCodes.Status400BadRequest);

        Lease? lease = null;
        try
        {
            var client = await gw.ClientAsync(http.RequestAborted);
            lease = await client.HoldAsync(key, new HoldOptions
            {
                Window = route.Window ?? gw.Options.Window,
                Class = route.Class,
                Actor = actor,
                // Shadow mode only asks "would it block?", so it never queues.
                Queue = route.Queue && !shadow,
                WaitTimeout = route.Queue && !shadow ? route.QueueTimeout : null,
            }, http.RequestAborted);
            stats.Hold();
        }
        catch (DibsBusyException b)
        {
            if (Blocked(http, stats, log, shadow, route.Queue, key, actor, b.Owner, b.ExpiresInMs, b.QueueDepth) is { } refused) return refused;
        }
        catch (DibsWaitTimeoutException)
        {
            if (Blocked(http, stats, log, shadow, route.Queue, key, actor, null, 0, 0) is { } refused) return refused;
        }
        catch (DibsException e) when (e is DibsUnavailableException or DibsProtocolException)
        {
            stats.Down();
            if (!shadow && gw.Options.OnUnavailable(actor) == DibsUnavailable.Allow)
            {
                stats.Allowed();
                log.LogWarning(e, "dibs unavailable, letting {Actor} write {Key} without a lock (version check still applies)", actor.Id, key);
                http.Response.Headers["X-Dibs"] = "unavailable";
            }
            else if (!shadow)
            {
                log.LogWarning(e, "dibs unavailable, refusing {Key}", key);
                http.Response.Headers.RetryAfter = "1";
                return Results.Json(new
                {
                    error = "dibs_unavailable",
                    code = "dibs_unavailable",
                    hint = "the Dibs server cannot be reached, so this write is refused (fail closed); retry shortly, or allow this actor with AllowWhenUnavailable.",
                    doc = ErrorsDoc,
                    key,
                }, statusCode: StatusCodes.Status503ServiceUnavailable);
            }
            log.LogWarning(e, "shadow: dibs unavailable, running {Key} without a lock", key);
        }

        if (lease is null) return await next(ctx);
        await using (lease)
        {
            var result = await next(ctx);
            if (http.Items.TryGetValue(ChangeItem, out var c) && c is DibsChange ch) lease.Report(ch.Version, ch.Fields);
            if (lease.IsLost) log.LogWarning("lease on {Key} ended while the request ran; the version check decides", key);
            return result;
        }
    }

    /// <summary>The 423 answer, or null in shadow mode (counted and logged, request goes on).</summary>
    private static IResult? Blocked(HttpContext http, DibsStats stats, ILogger log, bool shadow, bool queueing, string key, DibsActor actor,
        DibsActor? owner, long expiresInMs, int depth)
    {
        if (shadow)
        {
            stats.WouldBlockOne();
            if (queueing)
            {
                stats.WouldQueueOne();
                log.LogWarning("shadow: {Actor} would have queued behind {Ahead} on {Key} (owner {Owner})", actor.Id, depth + 1, key, owner?.Id);
            }
            else
                log.LogWarning("shadow: {Actor} would have been refused on {Key} (owner {Owner})", actor.Id, key, owner?.Id);
            return null;
        }
        stats.Refuse();
        var retryMs = Math.Max(expiresInMs, 1000);
        http.Response.Headers.RetryAfter = ((retryMs + 999) / 1000).ToString();
        return Results.Json(new
        {
            error = "locked",
            code = "locked",
            hint = "another actor owns this record; retry after retry_after_ms, or use a route with Queue = true to wait in line.",
            doc = ErrorsDoc,
            key,
            owner = owner is null ? null : new { id = owner.Id, kind = owner.Kind },
            expires_in_ms = expiresInMs,
            queue_depth = depth,
            retry_after_ms = retryMs,
        }, statusCode: StatusCodes.Status423Locked);
    }

    private static readonly string[] ActorKinds = ["human", "assisted", "autonomous", "code"];

    private const string ErrorsDoc = "docs/integrate.md#errors-an-agent-can-act-on";

    [GeneratedRegex(@"\{(\w+)\}")]
    private static partial Regex Placeholder();

    internal static string ResolveKey(string template, HttpContext http) =>
        Placeholder().Replace(template, m =>
        {
            var name = m.Groups[1].Value;
            var v = http.Request.RouteValues[name]?.ToString();
            if (string.IsNullOrEmpty(v))
                throw new InvalidOperationException($"WithDibs key '{template}' needs route value '{name}', which this endpoint does not have");
            return v;
        });

    // ---- read path -------------------------------------------------------------

    private static async ValueTask<object?> ReadBlock(EndpointFilterInvocationContext ctx, EndpointFilterDelegate next, string template)
    {
        var result = await next(ctx);
        object? value = result is IValueHttpResult v ? v.Value : result is IResult ? null : result;
        if (value is null) return result;
        var http = ctx.HttpContext;
        JsonNode? node;
        try { node = JsonSerializer.SerializeToNode(value, new JsonSerializerOptions(JsonSerializerDefaults.Web)); }
        catch (NotSupportedException) { return result; }
        if (node is not JsonObject body) return result;

        body["dibs"] = await StatusBlock(http, ResolveKey(template, http));
        return Results.Json(body, statusCode: (result as IStatusCodeHttpResult)?.StatusCode);
    }

    private static async Task<JsonObject> StatusBlock(HttpContext http, string key)
    {
        var gw = http.RequestServices.GetRequiredService<DibsGateway>();
        try
        {
            var client = await gw.ClientAsync(http.RequestAborted);
            var rec = await client.StatusAsync(key);   // the key's record; null when idle
            var block = new JsonObject { ["available"] = true, ["held"] = false, ["viewers"] = 0, ["queue"] = new JsonArray() };
            if (rec.ValueKind == JsonValueKind.Object)
            {
                if (rec.TryGetProperty("owner", out var o) && o.ValueKind == JsonValueKind.Object)
                {
                    block["held"] = true;
                    block["owner"] = new JsonObject { ["id"] = ActorId(o), ["expires_at"] = o.TryGetProperty("expires_at", out var ea) && ea.TryGetInt64(out var ms) ? ms : null };
                }
                if (rec.TryGetProperty("viewers", out var vw) && vw.ValueKind == JsonValueKind.Array) block["viewers"] = vw.GetArrayLength();
                var queue = new JsonArray();
                if (rec.TryGetProperty("queue", out var q) && q.ValueKind == JsonValueKind.Array)
                {
                    var pos = 1;
                    foreach (var e in q.EnumerateArray()) queue.Add(new JsonObject { ["id"] = ActorId(e), ["position"] = pos++ });
                }
                block["queue"] = queue;
            }
            return block;
        }
        catch (DibsException)
        {
            return new JsonObject { ["available"] = false };
        }
    }

    private static string ActorId(JsonElement claim)
    {
        if (!claim.TryGetProperty("actor", out var a)) return "?";
        return a.ValueKind == JsonValueKind.Object ? a.GetProperty("id").GetString() ?? "?" : a.GetString() ?? "?";
    }
}
