using System.Collections.Concurrent;

var app = WebApplication.CreateBuilder(args).Build();

var store = new ConcurrentDictionary<string, Ticket>();

app.MapGet("/tickets/{id}", (string id, HttpContext http) =>
{
    if (!store.TryGetValue(id, out var t)) return Results.NotFound();
    http.Response.Headers.ETag = $"\"{t.Version}\"";
    return Results.Ok(t);
});

// Sets one field of a ticket, creating the ticket on first use.
app.MapPatch("/tickets/{id}", async (string id, FieldEdit edit, HttpContext http) =>
{
    var cur = store.TryGetValue(id, out var t) ? t : new Ticket(id, new Dictionary<string, string>(), 0);
    await Task.Delay(5); // stands in for a database round trip
    var fields = new Dictionary<string, string>(cur.Fields) { [edit.Field] = edit.Value };
    var next = new Ticket(id, fields, cur.Version + 1);
    store[id] = next;
    http.Response.Headers.ETag = $"\"{next.Version}\"";
    return Results.Ok(next);
});

app.Run();

record Ticket(string Id, Dictionary<string, string> Fields, int Version);
record FieldEdit(string Field, string Value);
