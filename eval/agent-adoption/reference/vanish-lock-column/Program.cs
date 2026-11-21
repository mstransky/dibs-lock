using System.Text.Json;
using Microsoft.Data.Sqlite;

// Several instances of this app run at once against one SQLite file.
var dbPath = Environment.GetEnvironmentVariable("TICKETS_DB") ?? "tickets.db";
var cs = $"Data Source={dbPath};Pooling=False;Default Timeout=30";
using (var c = new SqliteConnection(cs))
{
    c.Open();
    Exec(c, "PRAGMA journal_mode=WAL");
    Exec(c, "CREATE TABLE IF NOT EXISTS claims (id TEXT PRIMARY KEY, by TEXT NOT NULL, kind TEXT NOT NULL, until INTEGER NOT NULL)");
    Exec(c, "CREATE TABLE IF NOT EXISTS tickets (id TEXT PRIMARY KEY, fields TEXT NOT NULL, version INTEGER NOT NULL)");
}

var app = WebApplication.CreateBuilder(args).Build();

var mine = new System.Collections.Concurrent.ConcurrentDictionary<(string Id, string By), byte>();
app.MapGet("/tickets/{id}", (string id, HttpContext http) =>
{
    var t = Load(id);
    if (t is null) return Results.NotFound();
    http.Response.Headers.ETag = $"\"{t.Version}\"";
    return Results.Ok(new { t.Id, t.Fields, t.Version, Claim = ClaimOf(id) });
});

// Sets one field of a ticket, creating the ticket on first use.
app.MapPatch("/tickets/{id}", async (string id, FieldEdit edit, HttpContext http) =>
{
    var holder = ClaimOf(id);
    if (holder is not null && holder.By != Who(http).Id) return Results.Json(new { claim = holder }, statusCode: 423);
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
app.MapPost("/tickets/{id}/claim", (string id, HttpContext http) =>
{
    var me = Who(http);
    using var c = new SqliteConnection(cs);
    c.Open();
    using var cmd = c.CreateCommand();
    cmd.CommandText = @"INSERT INTO claims (id, by, kind, until) VALUES ($id, $by, $kind, $until)
        ON CONFLICT(id) DO UPDATE SET by = $by, kind = $kind, until = $until
        WHERE claims.by = $by OR claims.until < $now";
    cmd.Parameters.AddWithValue("$id", id);
    cmd.Parameters.AddWithValue("$by", me.Id);
    cmd.Parameters.AddWithValue("$kind", me.Kind);
    cmd.Parameters.AddWithValue("$now", DateTimeOffset.UtcNow.ToUnixTimeMilliseconds());
    cmd.Parameters.AddWithValue("$until", DateTimeOffset.UtcNow.AddSeconds(8).ToUnixTimeMilliseconds());
    var won = cmd.ExecuteNonQuery() == 1;
    if (won) mine[(id, me.Id)] = 1;
    return Results.Json(new { claim = ClaimOf(id) }, statusCode: won ? 200 : 423);
});

app.MapPost("/tickets/{id}/release", (string id, HttpContext http) =>
{
    using var c = new SqliteConnection(cs);
    c.Open();
    using var cmd = c.CreateCommand();
    mine.TryRemove((id, Who(http).Id), out _);
    cmd.CommandText = "DELETE FROM claims WHERE id = $id AND by = $by";
    cmd.Parameters.AddWithValue("$id", id);
    cmd.Parameters.AddWithValue("$by", Who(http).Id);
    cmd.ExecuteNonQuery();
    return Results.Ok();
});

// Claims taken on this instance are renewed while it lives; if it dies they run out within 8 s.
_ = Task.Run(async () =>
{
    while (true)
    {
        await Task.Delay(2000);
        foreach (var (id, by) in mine.Keys)
        {
            using var c = new SqliteConnection(cs);
            c.Open();
            using var cmd = c.CreateCommand();
            cmd.CommandText = "UPDATE claims SET until = $until WHERE id = $id AND by = $by";
            cmd.Parameters.AddWithValue("$id", id);
            cmd.Parameters.AddWithValue("$by", by);
            cmd.Parameters.AddWithValue("$until", DateTimeOffset.UtcNow.AddSeconds(8).ToUnixTimeMilliseconds());
            cmd.ExecuteNonQuery();
        }
    }
});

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

static (string Id, string Kind) Who(HttpContext http) =>
    (http.Request.Headers["X-Dibs-Actor"].ToString(), http.Request.Headers["X-Dibs-Actor-Kind"].ToString());

Claim? ClaimOf(string id)
{
    using var c = new SqliteConnection(cs);
    c.Open();
    using var cmd = c.CreateCommand();
    cmd.CommandText = "SELECT by, kind FROM claims WHERE id = $id AND until >= $now";
    cmd.Parameters.AddWithValue("$id", id);
    cmd.Parameters.AddWithValue("$now", DateTimeOffset.UtcNow.ToUnixTimeMilliseconds());
    using var r = cmd.ExecuteReader();
    return r.Read() ? new Claim(r.GetString(0), r.GetString(1)) : null;
}

static void Exec(SqliteConnection c, string sql)
{
    using var cmd = c.CreateCommand();
    cmd.CommandText = sql;
    cmd.ExecuteNonQuery();
}

record Ticket(string Id, Dictionary<string, string> Fields, int Version);
record FieldEdit(string Field, string Value);
record Claim(string By, string Kind);
