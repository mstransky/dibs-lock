using System.Net.WebSockets;
using HelloDibs;

var builder = WebApplication.CreateBuilder(args);
builder.Services.AddSingleton<NoteStore>();
builder.Services.AddSingleton<DemoContext>();
builder.Services.AddSingleton<Bots>();
var app = builder.Build();

app.UseDefaultFiles();
app.UseStaticFiles();
app.UseWebSockets();

app.MapGet("/api/note", (NoteStore s) => s.Get());

// Mandatory version check (If-Match). Dibs is never consulted here.
// dibs-lint-ignore: the demo shows that the version check alone keeps the note correct; Dibs only adds a place in line
app.MapPut("/api/note", (HttpRequest req, NotePatch patch, NoteStore s) =>
{
    var h = req.Headers.IfMatch.ToString().Trim('"', ' ', 'W', '/');
    if (!int.TryParse(h, out var expected))
        return Results.Json(new { error = "if_match_required", note = s.Get() }, statusCode: 428);
    if (!s.TryPut(expected, patch, out var current))
        return Results.Json(new { error = "version_conflict", note = current }, statusCode: 409);
    return Results.Json(new { note = current, fields = patch.Fields });
});

// dibs-lint-ignore: starts a demo bot, no governed record
app.MapPost("/api/bots/{kind}", (string kind, string? actor, Bots bots) =>
{
    if (kind == "rogue") return Results.Json(new { note = bots.Rogue() });
    if (kind is "short" or "long") return Results.Json(new { actor = bots.Start(kind, actor) });
    return Results.NotFound();
});

app.Map("/ws", async (HttpContext http, DemoContext ctx) =>
{
    if (!http.WebSockets.IsWebSocketRequest) { http.Response.StatusCode = 400; return; }
    var name = http.Request.Query["actor"].ToString().Trim();
    if (name.Length == 0) name = "Anonymous";
    using var ws = await http.WebSockets.AcceptWebSocketAsync();
    await new HumanSession(ws, name, ctx).RunAsync(http.RequestAborted);
});

app.Run();

public partial class Program;
