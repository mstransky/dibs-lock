using System.Collections.Concurrent;
using Dibs.AspNetCore;

var builder = WebApplication.CreateBuilder(args);
builder.Services.AddDibs(o => o.Endpoints = [builder.Configuration["Dibs:Endpoint"] ?? "127.0.0.1:7878"]);   // 1 startup line
var app = builder.Build();

var notes = new ConcurrentDictionary<string, Note>();

app.MapGet("/notes/{id}", (string id) => notes.TryGetValue(id, out var n) ? Results.Ok(n) : Results.NotFound())
    .WithDibsRead("note/{id}");                                                      // reads gain a "dibs" block

app.MapPut("/notes/{id}", (string id, NoteBody body, HttpContext http) =>
    {
        // Your own version check stays: Dibs never replaces it.
        var have = notes.TryGetValue(id, out var cur) ? cur.Version : 0;
        if (!int.TryParse(http.Request.Headers.IfMatch.ToString().Trim('"'), out var sent)) return Results.StatusCode(428);
        if (sent != have) return Results.Conflict(new { error = "version_conflict", have });
        var next = new Note(id, body.Text, have + 1);
        notes[id] = next;
        http.ReportDibsChange(next.Version.ToString(), "text");
        return Results.Ok(next);
    })
    .WithDibs("note/{id}");                                                          // 1 line per governed endpoint

// A queueing route: a second append waits its turn (up to 10 s) instead of getting 423.
// An append has no stale copy to check against: the dictionary update is atomic, so DIBS002 is waived here.
#pragma warning disable DIBS002
// dibs-lint-ignore: an append has no stale copy to check; the dictionary update is atomic
app.MapPost("/notes/{id}/append", (string id, NoteBody body) =>
        Results.Ok(notes.AddOrUpdate(id, _ => new Note(id, body.Text, 1), (_, n) => n with { Text = n.Text + body.Text, Version = n.Version + 1 })))
    .WithDibs("note/{id}", o => o.Queue = true);
#pragma warning restore DIBS002

app.Run();

record Note(string Id, string Text, int Version);
record NoteBody(string Text);

public partial class Program;
