using System.Text.Json;
using Microsoft.Data.Sqlite;

// Several instances of this app run at once against one SQLite file.
var dbPath = Environment.GetEnvironmentVariable("TICKETS_DB") ?? "tickets.db";
var cs = $"Data Source={dbPath};Pooling=False;Default Timeout=30";
using (var c = new SqliteConnection(cs))
{
    c.Open();
    Exec(c, "PRAGMA journal_mode=WAL");
    Exec(c, "CREATE TABLE IF NOT EXISTS tickets (id TEXT PRIMARY KEY, fields TEXT NOT NULL, version INTEGER NOT NULL)");
}

var app = WebApplication.CreateBuilder(args).Build();

app.MapGet("/tickets/{id}", (string id, HttpContext http) =>
{
    var t = Load(id);
    if (t is null) return Results.NotFound();
    http.Response.Headers.ETag = $"\"{t.Version}\"";
    return Results.Ok(new { t.Id, t.Fields, t.Version, Claim = (object?)null });
});

// Sets one field of a ticket, creating the ticket on first use.
app.MapPatch("/tickets/{id}", async (string id, FieldEdit edit, HttpContext http) =>
{
    if (!int.TryParse(http.Request.Headers.IfMatch.ToString().Trim('"'), out var sent)) return Results.StatusCode(428);
    var cur = Load(id) ?? new Ticket(id, new Dictionary<string, string>(), 0);
    if (cur.Version != sent) return Results.Conflict(new { error = "version_conflict", have = cur.Version });
    await Task.Delay(5); // stands in for slow work between reading and saving
    var next = new Ticket(id, new Dictionary<string, string>(cur.Fields) { [edit.Field] = edit.Value }, cur.Version + 1);
    using var c = new SqliteConnection(cs);
    c.Open();
    using var cmd = c.CreateCommand();
    cmd.CommandText = sent == 0
        ? "INSERT OR IGNORE INTO tickets (id, fields, version) VALUES ($id, $f, $v)"
        : "UPDATE tickets SET fields = $f, version = $v WHERE id = $id AND version = $old";
    cmd.Parameters.AddWithValue("$id", id);
    cmd.Parameters.AddWithValue("$f", JsonSerializer.Serialize(next.Fields));
    cmd.Parameters.AddWithValue("$v", next.Version);
    cmd.Parameters.AddWithValue("$old", sent);
    if (cmd.ExecuteNonQuery() == 0) return Results.Conflict(new { error = "version_conflict" });
    http.Response.Headers.ETag = $"\"{next.Version}\"";
    return Results.Ok(next);
});

// Claims: who is working on a ticket right now. Not built yet.
app.MapPost("/tickets/{id}/claim", (string id) => Results.StatusCode(501));
app.MapPost("/tickets/{id}/release", (string id) => Results.StatusCode(501));

app.Run();

Ticket? Load(string id)
{
    using var c = new SqliteConnection(cs);
    c.Open();
    using var cmd = c.CreateCommand();
    cmd.CommandText = "SELECT fields, version FROM tickets WHERE id = $id";
    cmd.Parameters.AddWithValue("$id", id);
    using var r = cmd.ExecuteReader();
    return r.Read()
        ? new Ticket(id, JsonSerializer.Deserialize<Dictionary<string, string>>(r.GetString(0))!, r.GetInt32(1))
        : null;
}

static void Exec(SqliteConnection c, string sql)
{
    using var cmd = c.CreateCommand();
    cmd.CommandText = sql;
    cmd.ExecuteNonQuery();
}

record Ticket(string Id, Dictionary<string, string> Fields, int Version);
record FieldEdit(string Field, string Value);
