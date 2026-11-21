---
name: dibs-integrate
description: Add Dibs (record ownership and a FIFO queue for records edited by humans, agents and jobs) to this codebase. Use when asked to add record locking, "who is editing this", queued writes, or Dibs.
---

# Integrate Dibs here

Self-contained: you do not need any other Dibs document.

## Non-negotiable
- Keep every optimistic version check (`row_version`, ETag / `If-Match`). Dibs
  orders writers; the check decides whether a write is correct.
- If Dibs is unreachable, governed writes fail closed (503). Reads keep working.
- A write path with no version check: add one first, then add Dibs.

## Steps
1. Run `dibs scan` (from the repo root). It lists write paths, a proposed key,
   and whether a version check was found. Save it as `dibs-keys.md` with
   `dibs scan --out dibs-keys.md`, then fix the guessed keys by hand.
   The key is the root the version check protects, as `type/id`
   (`order/{id}`; add a tenant prefix if tenants share ids). One write = one key.
2. Start a server (image built from the Dibs repo with `docker build -t dibs .`):
   `docker run -d -p 7878:7878 -v dibs-data:/data dibs`, or `dibsd --dev` for
   tests (first line prints the port). Check: `dibs ping`.
3. Wrap each governed write path.

### ASP.NET Core minimal APIs (`dibs-lock-aspnetcore`)
```csharp
builder.Services.AddDibs(o => o.Endpoints = [builder.Configuration["Dibs:Endpoint"] ?? "127.0.0.1:7878"]);

app.MapGet("/notes/{id}", ...).WithDibsRead("note/{id}");   // adds a "dibs" block
app.MapPut("/notes/{id}", (string id, NoteBody b, HttpContext http) =>
    {
        // your own version check stays here (If-Match -> 428 / 409)
        http.ReportDibsChange(newVersion.ToString(), "text");
        return Results.Ok(note);
    })
    .WithDibs("note/{id}");                                  // 423 when someone holds it
// wait in line instead of 423:  .WithDibs("note/{id}", o => o.Queue = true)
```
423 means held (body has owner, `expires_in_ms`, `retry_after_ms`); 503 means
Dibs is down. Try first with `o.Mode = DibsMode.Shadow` to only count what
would be blocked. Allow named actors through when Dibs is down with
`o.AllowWhenUnavailable(a => a.Kind == "code")`; the default is refuse.

### Any .NET code (`dibs-lock`)
```csharp
await using var dibs = await DibsClient.ConnectAsync("127.0.0.1:7878");
await using (var lease = await dibs.HoldAsync($"order/{id}"))
{
    var version = await SaveAsync(order, expectedVersion);   // with your version check
    lease.Report(version.ToString());
}
```
`HoldOptions { Queue = false }` throws `DibsBusyException` instead of waiting.
`DibsUnavailableException` means refuse the write.

### EF Core (`dibs-lock-efcore`)
Child-only edits do not bump the root's version. Make the root implement
`IDibsRoot`, children `IDibsChild`, call `b.UseDibsVersions()` in
`OnModelCreating` and `.AddDibsVersioning()` on the options.

### Any other language
`dibs acquire KEY --hold --version V -- CMD` runs CMD while owning KEY (env
`DIBS_KEY`, `DIBS_TOKEN`). Exit codes: 3 Dibs unreachable, 4 busy (with
`--no-wait`), 70 lease lost, 75 wait timed out. Wire protocol: NDJSON over TCP.

4. Bulk jobs: do not hold; skip keys that `dibs status-many KEY...` shows as held.
   Creates: mint the id, then hold. Append-only data: nothing.
5. Tests: two writers on one key queue; a Dibs-bypassing stale write is rejected
   by the version check; Dibs down gives 503.

## Done when
Every write in `dibs-keys.md` is wrapped or deliberately excluded, each
governed one still has its version check, and the tests above pass.
`dibs status KEY` and `dibs watch KEY` show what is happening.
