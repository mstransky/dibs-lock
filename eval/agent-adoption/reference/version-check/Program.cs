using System.Collections.Concurrent;

var app = WebApplication.CreateBuilder(args).Build();

var store = new ConcurrentDictionary<string, Ticket>();
var gate = new ConcurrentDictionary<string, object>();

app.MapGet("/tickets/{id}", (string id, HttpContext http) =>
{
    if (!store.TryGetValue(id, out var t)) return Results.NotFound();
    http.Response.Headers.ETag = $"\"{t.Version}\"";
    return Results.Ok(t);
});

app.MapPatch("/tickets/{id}", async (string id, FieldEdit edit, HttpContext http) =>
{
    if (!int.TryParse(http.Request.Headers.IfMatch.ToString().Trim('"'), out var sent)) return Results.StatusCode(428);
    await Task.Delay(5); // stands in for a database round trip
    lock (gate.GetOrAdd(id, _ => new object()))
    {
        var cur = store.TryGetValue(id, out var t) ? t : new Ticket(id, new Dictionary<string, string>(), 0);
        if (cur.Version != sent) return Results.Conflict(new { error = "version_conflict", have = cur.Version });
        var next = new Ticket(id, new Dictionary<string, string>(cur.Fields) { [edit.Field] = edit.Value }, cur.Version + 1);
        store[id] = next;
        http.Response.Headers.ETag = $"\"{next.Version}\"";
        return Results.Ok(next);
    }
});

app.Run();

record Ticket(string Id, Dictionary<string, string> Fields, int Version);
record FieldEdit(string Field, string Value);
