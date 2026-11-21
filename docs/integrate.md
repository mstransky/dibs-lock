# Integrating Dibs into an app

One page, for a developer or an agent wiring Dibs into an existing codebase.
Do the steps in order. Each ends with a check you can run.

Dibs orders work and reports state. It never decides whether a write is
correct: your version check (`WHERE id=? AND row_version=?`, ETag/`If-Match`)
stays mandatory ([ADR 0003](decisions/0003-report-not-gatekeep.md)). If a
write path has no version check, add one first.

## 0. What exists today

| Piece | State |
|---|---|
| `dibsd` server, `--dev` test mode | ready |
| `dibs` CLI (`status`, `watch`, `acquire --hold`, ...) | ready |
| .NET client `dibs-lock` (`HoldAsync`, `ObserveAsync`, `StatusAsync`, `StatusManyAsync`, `OutcomeAsync`) | ready, see [sdk/dotnet/README.md](../sdk/dotnet/README.md) |
| ASP.NET web middleware `dibs-lock-aspnetcore` (`AddDibs`, `.WithDibs`, `.WithDibsRead`, shadow mode), sample in [examples/notes-api](../examples/notes-api/) | ready, see section A |
| EF Core interceptor, `DibsTestServer` | planned ([roadmap](roadmap.md) M4) |
| UTCP manual for agents (`utcp/dibs-manual.json`, tools over the `dibs` CLI, [ADR 0007](decisions/0007-utcp-manual-over-cli.md)) | ready, checked with the Python `utcp` client. Allow the `cli` protocol and set `<manual name>_DIBS_ADDR` |
| Java, TypeScript, Python clients | planned. Until then, speak the [wire protocol](protocol.md) or shell out to `dibs --hold` |

## A. Fastest path: ASP.NET middleware

For an ASP.NET minimal API this is the whole integration: one line at startup
and one line per governed write endpoint. The working example is
[examples/notes-api](../examples/notes-api/app/Program.cs).

```csharp
builder.Services.AddDibs(o => o.Endpoints = ["dibsd-host:7878"]);   // startup

app.MapPut("/notes/{id}", Save).WithDibs("note/{id}");              // per write endpoint
app.MapGet("/notes/{id}", Load).WithDibsRead("note/{id}");          // per read endpoint
```

What you get, without touching the handlers:

- A write whose key is held by someone else answers `423 Locked` with
  `{error, key, owner, expires_in_ms, queue_depth, retry_after_ms}` and a
  `Retry-After` header. The request never queues (use
  `.WithDibs("note/{id}", o => o.Queue = true)` to wait instead).
- A read returns its JSON object plus `dibs: {available, held, owner, queue, viewers}`.
- With dibsd unreachable, writes answer `503` (fail closed); reads still work
  with `dibs.available = false`.
- The caller is the signed-in user, else the `X-Dibs-Actor` header (kind from
  `X-Dibs-Actor-Kind`); override with `o.Actor = http => ...`.
- Your version check stays in the handler. Report what you committed with
  `http.ReportDibsChange(version, "field")` to send it with the release.

When dibsd is down, writes are refused with `503` by default. To keep chosen
actors editing anyway (their version check still applies, the write is counted
and marked `X-Dibs: unavailable`), override it per actor:
`o.AllowWhenUnavailable(a => a.Kind == "human")`
([ADR 0009](decisions/0009-fail-open-per-actor.md)).

Try it without risk first: `o.Mode = DibsMode.Shadow` never blocks. It logs
"would have been refused" and counts it in `DibsStats.WouldBlock` (meter `Dibs.AspNetCore`, counter
`dibs.would_block`). On a route with `Queue = true` it logs "would have queued
behind N" and also counts `WouldQueue` (`dibs.would_queue`); it never waits. Switch to enforce when the
numbers look right.

Check: start `dibsd --dev`, `PUT` a note from two clients while one holds
`dibs acquire note/1 --actor bob --hold`; the second gets `423` naming bob.
The rest of this page covers the key choice and the lower-level `hold` API for
code that is not a web endpoint.

## 1. Pick the key

The key is whatever your version check checks: the aggregate root's identity,
as `type/id` (with a tenant prefix if tenants share IDs). Walk the procedure in
[scoping.md](scoping.md) and write the result down as a key map in your repo:

| Write path | Root (key) | Version it checks | Dibs use |
|---|---|---|---|
| `PUT /orders/{id}` (UI save) | `order/{id}` | `order.row_version` | `hold` while editing, `observe` on view |
| agent tool `update_order` | `order/{id}` | same | `hold`, `class: short` |
| nightly bulk reprice | many | each row's | no hold; `status_many`, skip held keys |

Check: every write path in the codebase is a row in this table, and none
needs two keys at once.

## 2. Run a server for development and tests

```sh
dibsd --dev          # first stdout line: dibsd: listening on 127.0.0.1:PORT
dibs dev             # same, started through the CLI
```

`--dev` picks a free port and keeps nothing on disk, so a test suite can start
one per run and read the port from the first line. Add `--manual-clock` to
control time from a test (`advance`), see [protocol.md](protocol.md) and
[testing.md](testing.md).

Check: `dibs --addr 127.0.0.1:PORT ping` prints `ok now=...`.

## 3. Wrap each governed write in `hold`

The shape is the same in every language:

```
hold(key, actor, window, class)     # acquire; wait if queued; ack; auto-renew
    your write, WITH the version check
    report change {new version, fields}
# leaving the block releases with the change and an idempotency key
```

.NET:

```csharp
await using var dibs = await DibsClient.ConnectAsync(endpoint);

await using var lease = await dibs.HoldAsync($"order/{id}",
    new HoldOptions { Window = TimeSpan.FromSeconds(30) }, ct);
var version = await SaveOrderAsync(order, expectedVersion, lease.Lost); // your check
lease.Report(version, "total", "status");
```

Rules that bite:

- **Keep the version check.** A stale write must still fail with 409/412.
- **Stop when `lease.Lost` fires.** Dibs never preempts you; you decide, and
  normally you stop before writing.
- **Pass the fencing token** (`lease.Token`) to anything downstream that can
  reject an older holder.
- **Retries:** reusing the same actor id on `acquire` returns the same token.
  After a lost reply, ask `outcome(idempotency_key)` before writing again.
- **Fail closed.** If Dibs is unreachable, refuse new governed writes (HTTP
  503) and keep reads working. Don't fall back to writing without Dibs on
  interactive paths.
- **Window:** how long a claim may stay silent. Use seconds for code and
  agents. For humans use the time you'd wait before assuming they walked away.
- **Don't hold across user think-time unless it is an editor session.** For
  an edit screen, acquire on open, renew while the page is alive, release on
  save or close.

Without an SDK, from a script or a language with no client yet:

```sh
dibs acquire order/42 --actor nightly-job --kind code --window 30000 \
     --hold --version "$NEW_VERSION" --fields total -- ./reprice.sh 42
```

The command runs while the key is held (lease renewed for you). It gets
`DIBS_KEY` and `DIBS_TOKEN`. See `dibs --help`.

Things to know about the CLI form:

- The command is a separate process, so the governed write must run inside it
  (a small helper script, or a call to your own endpoint). It can't be your
  whole request handler.
- `--version` is sent on release, so it must be known before the command runs
  (for example `expected + 1`). If your database assigns the version, report
  it with the SDK's `lease.Report` or the wire `release` instead.
- The default class is `long`. Pass `--class short` for quick agent writes.
- Exit codes: the command's own code passes through when it fails; `70` lease
  lost, `75` `--wait-timeout` expired, `3` Dibs unreachable (map to HTTP 503), `4` busy (`acquire --no-wait` found
  the key taken; map to HTTP 423),
  `2` usage, `1` server error. Branch on the code, not the message text, which
  is in the OS locale.
- `--wait` isn't needed with `--hold`: it queues and waits anyway.

Check: two copies of the write run at once against `--dev`; the second one
waits and runs after the first, and neither write is lost.

## 4. Show presence on edit screens

On view, `observe` the key with the fields the screen shows. Render from the
events: `viewer_joined` / `viewer_left` (who is looking), `queue_changed`
(who is waiting), `changed` (someone saved: refresh), `granted` (your turn).
If the handler gets a gap (the server can no longer replay), re-read the record
from your database and continue.

```csharp
await using var sub = await dibs.ObserveAsync($"order/{id}", ["total", "status"],
    async e => await PushToBrowserAsync(e), onGap: () => ReloadAsync());
```

Browsers never talk to `dibsd`. Relay events through your backend (WebSocket
or SSE) and keep one Dibs connection per backend, not per tab.

Check: `dibs watch order/42` in a terminal prints the same events your screen
reacts to.

## 5. Bulk, read-only and create paths

- **Bulk or predicate writes** (`UPDATE ... WHERE status = ...`): don't hold.
  Call `status_many` with the candidate keys, skip held ones, retry them next
  run. The version check protects the rest.
- **Read-only reports:** no hold. Optionally `status_many` to skip in-flight roots.
- **Creates:** mint the ID before persisting, then hold the new key. That stops
  a double submit from creating two records.
- **Append-only tables** (audit, outbox): nothing to do.

## 6. Test it

Write at least these against `dibsd --dev`:

1. Two writers on one key: the second waits, and both writes land.
2. A writer that sleeps past its window loses the lease; its late write is
   rejected by the version check, not by Dibs.
3. A write that bypasses Dibs entirely still can't overwrite (409/412).
4. Dibs stopped: governed writes return 503, reads still work.
5. A viewer sees `changed` after the other side saves.

To simulate a stalled holder (test 2) use plain `acquire` without `--hold`
and don't renew: `--hold` renews for you, so it never expires. To assert test
5 from a script, run `dibs --json watch KEY` (or `observe KEY --fields ...`)
and read the `changed` line.

Use `--manual-clock` and `advance` to make expiry tests instant. Shared
wire-level scenarios live in `conformance/`; see [testing.md](testing.md).

## 7. Before production

Run three `dibsd` nodes once HA ships; until then one node with `--data` so a
restart reloads its snapshot ([deploy.md](deploy.md)). Put a firewall in front
of the port: there is no auth yet ([protocol.md](protocol.md), "Planned").

## Quick reference

| I want to... | Call |
|---|---|
| edit a record | `hold` |
| show who is looking | `observe` |
| see state | `status` / `status_many` |
| know if my write won after a lost reply | `outcome(idempotency_key)` |
| hand the key to a waiting actor | `delegate` |
| debug from a terminal | `dibs status\|watch\|acquire ...` |
