# Integrating Dibs into an app

One page, for a developer or an agent wiring Dibs into an existing codebase.
Do the steps in order. Each ends with a check you can run.

Dibs orders work and reports state. It never decides whether a write is
correct: your version check (`WHERE id=? AND row_version=?`, ETag/`If-Match`)
stays mandatory ([ADR 0003](decisions/0003-report-not-gatekeep.md)). If a
write path has no version check, add one first.

Unsure whether you need Dibs at all? Read [Dibs or a lock column?](vs-soft-lock.md)
first (five minutes).

## Start a server first

```sh
docker build -t dibs . && docker run -d --name dibs -p 7878:7878 -v dibs-data:/data dibs
docker exec dibs dibs ping          # prints: ok now=...
```

That is a single node listening on port 7878 with state saved to a volume.
No flags, no cluster, no config file. Point your app at `localhost:7878`.
Without Docker: `cargo run --release -p dibsd -- --data ./data` (`127.0.0.1:7878`, state saved in `./data`; leave out
`--data` for a memory-only server).

## 0. What exists today

| Piece | State |
|---|---|
| `dibsd` server, `--dev` test mode | ready |
| `dibs` CLI (`status`, `watch`, `acquire --hold`, ...) | ready |
| .NET client `dibs-lock` (`HoldAsync`, `ObserveAsync`, `StatusAsync`, `StatusManyAsync`, `OutcomeAsync`) | ready, see [sdk/dotnet/README.md](../sdk/dotnet/README.md) |
| ASP.NET web middleware `dibs-lock-aspnetcore` (`AddDibs`, `.WithDibs`, `.WithDibsRead`, shadow mode), sample in [examples/notes-api-dotnet](../examples/notes-api-dotnet/) | ready, see section A |
| Node/TypeScript, Python and Java clients (`hold`, `observe`, one-line guards), sample with React and a sidecar in [examples/notes-sidecar-react-ts](../examples/notes-sidecar-react-ts/) | ready, see `sdk/*/README.md` |
| EF Core version helper `dibs-lock-efcore` (child-row edits bump the root version), see section 3c | ready |
| `DibsTestServer` (all four SDKs, see [testing.md](testing.md)) | ready |
| JPA module `dibs-jpa` (`@DibsScope`, `@DibsRoot`, `@DibsExempt`; child-row edits bump the root `@Version`), Spring filter `dibs-spring`, JUnit 5 `dibs-junit` | ready, see [sdk/java/README.md](../sdk/java/README.md) |
| UTCP manual for agents (`utcp/dibs-manual.json`, tools over the `dibs` CLI, [ADR 0007](decisions/0007-utcp-manual-over-cli.md)) | ready, checked with the Python `utcp` client. Allow the `cli` protocol and set `<manual name>_DIBS_ADDR` |

## A. Fastest path: ASP.NET middleware

For an ASP.NET minimal API this is the whole integration: one line at startup
and one line per governed write endpoint. The working example is
[examples/notes-api-dotnet](../examples/notes-api-dotnet/app/Program.cs).

```csharp
builder.Services.AddDibs(o => o.Endpoints = ["dibsd-host:7878"]);   // startup

app.MapPut("/notes/{id}", Save).WithDibs("note/{id}");              // per write endpoint
app.MapGet("/notes/{id}", Load).WithDibsRead("note/{id}");          // per read endpoint
```

What you get, without touching the handlers:

- A write whose record is being edited by someone else answers `423 Locked`
  with `{error, code, hint, doc, key, owner, retry_after_ms}` and a `Retry-After` header.
- A read returns its JSON object plus a `dibs` block: who holds the record and
  who is looking.
- With dibsd unreachable, writes answer `503` (fail closed); reads still work
  with `dibs.available = false`.
- Your version check stays in the handler. Dibs never replaces it.

Check: start `dibsd --dev`, then `PUT` a note from two clients while one holds
`dibs acquire note/1 --actor bob --hold`; the second gets `423` naming bob.

### A2. Tune it (all optional)

- **Who is calling.** The signed-in user, else the `X-Dibs-Actor` header (kind
  from `X-Dibs-Actor-Kind`). Override with `o.Actor = http => ...`.
  Callers that send neither are all the actor `anonymous`, and Dibs never makes
  one actor wait for itself, so anonymous writers are not serialised. Give every
  client an identity.
- **Wait instead of refusing.** `.WithDibs("note/{id}", o => o.Queue = true)`
  makes a request wait in line (up to `o.QueueTimeout`) instead of getting
  `423`. The `dibs` read block then also lists who is waiting.
- **Report what you saved.** `http.ReportDibsChange(version, "field")` sends the
  committed version with the release.
- **Try it without risk.** `o.Mode = DibsMode.Shadow` never blocks. It logs
  "would have been refused" and counts it in `DibsStats.WouldBlock` (meter
  `Dibs.AspNetCore`, counter `dibs.would_block`). On a route with `Queue = true`
  it logs "would have queued behind N" and also counts `WouldQueue`
  (`dibs.would_queue`); it never waits. Switch to enforce when the numbers look
  right.
- **Keep chosen actors editing when dibsd is down.** Writes are refused with
  `503` by default. Override it per actor:
  `o.AllowWhenUnavailable(a => a.Kind == "human")`. Their version check still
  applies, the write is counted (`dibs.unavailable_allowed`) and marked
  `X-Dibs: unavailable` ([ADR 0009](decisions/0009-fail-open-per-actor.md)).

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

Let the CLI draft it. In your repo, run `dibs init` once (it adds the rules to
`AGENTS.md`, to `CLAUDE.md` if you have one, and a self-contained skill under
`.claude/skills/`, so later agent sessions know them) and then
`dibs scan --out dibs-keys.md`. `scan` is a heuristic over C#, Java/Kotlin,
TypeScript/JavaScript, Python and Go: it lists HTTP write handlers, saves and
job entry points, proposes `type/id` keys from the routes, and marks paths with
no version check. Treat every row as a guess and fix it by hand. Later, `dibs lint` (3g) fails a build when a write
route has no hold or no version check.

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
hold(key)                           # wait for the record, keep the hold alive
    your write, WITH the version check
    report the new version
# leaving the block releases the record
```

.NET:

```csharp
await using var dibs = await DibsClient.ConnectAsync(endpoint);

await using var lease = await dibs.HoldAsync($"order/{id}");
var version = await SaveOrderAsync(order, expectedVersion);   // your check
lease.Report(version);
```

Two rules:

- **Keep the version check.** A stale write must still fail with 409/412.
- **Fail closed.** If Dibs is unreachable, `HoldAsync` throws; refuse the write
  (HTTP 503) and keep reads working. Don't fall back to writing without Dibs on
  interactive paths, unless you deliberately allow chosen actors to
  ([ADR 0009](decisions/0009-fail-open-per-actor.md)).

Check: two copies of the write run at once against `--dev`; the second waits
and runs after the first, and neither write is lost.

### 3b. Going further (advanced)

Only when you need it: fencing, lease windows, work classes and the CLI form.

```csharp
await using var lease = await dibs.HoldAsync($"order/{id}", new HoldOptions
{
    Window = TimeSpan.FromSeconds(30),   // how long a silent hold lasts
    Class = LeaseClass.Short,            // quick agent work may go ahead of long waiters
    Queue = false,                       // throw DibsBusyException instead of waiting
}, ct);
var version = await SaveOrderAsync(order, expectedVersion, lease.Lost); // stop if the hold ended
lease.Report(version, "total", "status");
```

- **Stop when `lease.Lost` fires.** Dibs never preempts you; you decide, and
  normally you stop before writing.
- **Pass the fencing token** (`lease.Token`) to anything downstream that can
  reject an older holder.
- **Retries:** reusing the same actor id on `acquire` returns the same token.
  After a lost reply, ask `outcome(idempotency_key)` before writing again.
- **Window:** how long a claim may stay silent. Use seconds for code and
  agents. For humans use the time you'd wait before assuming they walked away.
- **Don't hold across user think-time unless it is an editor session.** For
  an edit screen, acquire on open, renew while the page is alive, release on
  save or close.
- **Per-request guard or edit session?** `.WithDibs`, `@dibs.held` and the other one-line guards hold the key only while
  one request runs. An editor that stays open for minutes needs a hold that lives as long as the page: take it when the
  screen opens, keep it alive with a heartbeat (the same as a protocol `renew`) through your backend (the exposed API: `POST /dibs/leases/{id}/heartbeat`),
  and release on save or close. Your save endpoint still checks the version.
- **Background tabs.** Browsers throttle timers in hidden tabs (often to one tick a minute), so a 30 s lease can lapse while
  the tab is hidden. Raise `dibs.lease-ttl` (Java; `ExposeLeaseTtl` in .NET, `leaseTtl` in TypeScript, `lease_ttl` in Python) for edit sessions, send a heartbeat when the tab becomes visible again, and treat
  `ok: false` as "someone may have edited meanwhile: re-read before saving".
- **Offline work is a reservation, and it is opt-in.** A lease is a liveness claim: with no renewals it lapses, and the
  next waiter goes ahead. For hours offline, `lease.reserve(duration)` turns the lease into a reservation that needs no
  heartbeat, has a server cap and a per-prefix total limit, and shows waiters the time left. Store the key and token with
  the draft; extend or release from any device of the same actor. The secret needs `+reserve` when the server uses an
  auth file. Your save still checks the version ([ADR 0012](decisions/0012-offline-reservations.md)). Without it, keep
  the draft and base version locally and take the key through the queue on return.
- **Let a waiter ask for a turn (opt-in).** A person who needs the record sooner calls `requestTurn(key, token, {reason})`
  (Python `request_turn`, Java `requestTurn`, .NET `RequestTurnAsync`; the token is the waiter's own, from `queue`). Over HTTP it
  is `POST /dibs/request-turn`. The owner's screen hears `turn_requested` (watch or observe) and answers with a button:
  accept is the lease's `delegate(waiterToken)`, no is `declineTurn(key, ownerToken, waiterToken, note)` (HTTP
  `POST /dibs/leases/{id}/decline`). A silent owner lets it lapse after 10 minutes. Administrators list open requests
  with `requests(prefix)` and may `break(key, then)`; those two are not exposed over HTTP and need `+break`
  ([ADR 0013](decisions/0013-request-for-turn.md)). A complete run: [request-turn-python](../examples/request-turn-python/).

### 3c. EF Core: make child edits fail a stale write too

Your version check only protects what it covers. If an order's total lives on
the `Order` row but a user edits only a `Line`, the order's version does not
change and a stale write goes through. `dibs-lock-efcore` closes that:

```csharp
class Order : IDibsRoot { public long DibsVersion { get; set; } /* ... */ }
class Line  : IDibsChild { public Order? Order { get; set; }
                           IDibsRoot? IDibsChild.DibsRoot => Order; /* ... */ }

// in your DbContext
protected override void OnModelCreating(ModelBuilder b) => b.UseDibsVersions();
// when building options
options.AddDibsVersioning();

// in the handler: the version the client sent (If-Match), then save
db.ExpectDibsVersion(order, sentVersion);
await db.SaveChangesAsync();          // throws DbUpdateConcurrencyException if stale -> 409
```

Any save that edits the root, or adds, changes or removes one of its children,
raises the root's `DibsVersion` by one, once per save. Load the root with its
children (`Include`); a child whose root is not loaded throws a clear error.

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

### 3d. No version column: use the fencing token as the check

If every write goes through your backend and you do not want ETags or a
`row_version` visible to clients, the fencing token can be your check. Every
grant carries a token that only goes up. Store the token of the last writer on
the row and refuse a write that carries an older one:

```sql
ALTER TABLE orders ADD COLUMN last_token BIGINT NOT NULL DEFAULT 0;

UPDATE orders SET title = :title, last_token = :token
 WHERE id = :id AND last_token <= :token;      -- 0 rows changed: refuse (409)
```

```csharp
await using var lease = await dibs.HoldAsync($"order/{id}");
var order = await LoadOrderAsync(id);                      // read AFTER the hold
var changed = await db.Orders.Where(o => o.Id == id && o.LastToken <= lease.Token)
    .ExecuteUpdateAsync(s => s.SetProperty(o => o.Title, title)
                              .SetProperty(o => o.LastToken, lease.Token));
if (changed == 0) throw new ConflictException();           // a newer holder already wrote
```

This closes the case a lease alone cannot: a writer that stalls past its lease
and wakes up after the next holder has written is refused, because its token is
older. Rules:

- **Read after you hold.** A copy read before the hold can be older than the
  last write, and a fresh token does not make it fresh.
- **Every write path passes its token,** including jobs and agents. A path that
  skips it is not covered.
- **Use `<=`, not `<`,** so several saves under one hold all pass.
- **Tokens must survive restarts.** In a cluster they do (they live in the
  replicated log). A single node needs `--data`; after a crash it restores the last
  snapshot and skips a million tokens ahead, so none handed out in the lost
  interval (`--snapshot-ms`) is issued twice. Without `--data` a restart
  starts again from 1, so do not use the token as the check there.
- **It does not replace a version for stale screens.** A user who opened a form
  an hour ago and saves without holding it needs a client-visible version
  (ETag / `If-Match`) to be told the record moved on.

Without either check, Dibs is a best-effort lock: it orders writers but cannot
stop an overlap after a lease expires mid-write.

<a id="analyzer"></a>

### 3e. Let the compiler check it (.NET analyzer)

`dibs-lock-aspnetcore` ships a Roslyn analyzer (`Dibs.Analyzers`), so an agent
editing the code gets a build message instead of a silent gap:

| Rule | Fires when | Default |
|---|---|---|
| `DIBS001` | a `MapPut` / `MapPost` / `MapPatch` / `MapDelete` endpoint has no `.WithDibs(...)` | warning |
| `DIBS002` | an endpoint with `.WithDibs` never reads a version (`If-Match`, `ETag`, `ExpectDibsVersion`, a row version or `last_token`, or a comparison on a version-named value). Writing `Version = v + 1` alone does not count | warning |
| `DIBS003` | the variable from `HoldAsync` never has `.Lost` observed or is never passed on | suggestion |

All three are heuristics over syntax and symbols, and they only look at minimal
API endpoints and `HoldAsync` calls, not controllers. To make the build fail:

```xml
<WarningsAsErrors>$(WarningsAsErrors);DIBS001;DIBS002</WarningsAsErrors>
```

An endpoint that really does not change a governed record is exempted with
`#pragma warning disable DIBS001` and a comment saying why. The sample API does
this for its append route and fails to build if you remove `.WithDibs` or the
`If-Match` check from `PUT /notes/{id}`.

<a id="eslint"></a>

### 3f. Let the linter check it (ESLint)

`eslint-plugin-dibs-lock` (in `sdk/typescript/eslint-plugin`) has the same three checks for Express-style routes. They
only look at files that import `dibs-lock`.

| Rule | Fires when | Default |
|---|---|---|
| `dibs-lock/write-needs-hold` | an `app.put` / `post` / `patch` / `delete("/path", ...)` route has no `dibs.guard(...)` and its handler never calls `hold`, `release`, `reprioritize` or `delegate` | warn |
| `dibs-lock/version-check` | a route that takes a hold (`guard` or `hold`) never reads a version (`If-Match`, `ETag`, a row version, `lastToken`, or a comparison on a version-named value). Writing `version: v + 1` alone does not count | warn |
| `dibs-lock/check-lost` | the lease from `dibs.hold(...)` never has `.lost` or `.isLost` looked at, and is never passed on | warn |

A handler passed by name (`app.put("/x", handler)`) cannot be seen, so those routes are left alone.

```js
// eslint.config.js
import dibs from "eslint-plugin-dibs-lock";
export default [dibs.configs["flat/recommended"]];
// .eslintrc: { "extends": ["plugin:dibs-lock/recommended"] }
```

Make them fail the build with `"error"` instead of `"warn"`. A route that really does not change a governed record is
exempted with `// eslint-disable-next-line dibs-lock/write-needs-hold -- why`. The sample server does this for its
`claim` route, which takes the edit session while the `PUT` does the write. A test lints the sample servers and fails if
they stop being clean, or stay clean after the version check or the hold is removed.

<a id="lint"></a>

### 3g. Check it from the command line (`dibs lint`)

`dibs lint [DIR]` reads the same write routes as `dibs scan` (C#, Java/Kotlin, TypeScript/JavaScript, Python, Go) and
prints one line per route that is not safe yet, in the shape every editor and CI log can show:

```text
src/Orders.cs:2: warning: `PUT /orders/{id}` is a write route with no Dibs hold and no version check: add the version check first, then wrap it in a hold (key `order/{id}` ...) [dibs-lint/no-hold]
```

| Rule | Fires when |
|---|---|
| `dibs-lint/no-hold` | a write route (`MapPut`, `[HttpPut]`, `@PutMapping`, `app.put(...)`, `@router.post(...)`) has no hold near it (`WithDibs`, `HoldAsync`, `dibs.hold`, `dibs.guard`, `@Dibs...`) |
| `dibs-lint/version-check` | a route has a hold but no version check near it (`If-Match`, `ETag`, a row version, `expectedVersion`, an entity `@Version`) |

It exits 1 when there is a finding, so it fails a CI step; `--warn-only` prints but exits 0, and `--json` prints
`[{file, line, rule, message}]`. Routes that only release, reprioritize or delegate a hold are not writes. Jobs and bare
saves are left to `dibs scan`, because a guess there is too often wrong to fail a build on.

It is a text heuristic over one file, so it cannot see a hold taken somewhere else (a service class, a filter set up in
configuration). Exempt such a route with `dibs-lint-ignore: why` in a comment on its line or the one above, and say where
the hold is:

```java
// dibs-lint-ignore: the hold is @Held on Notes.edit (the service); the version check is the If-Match below
@PutMapping("/notes/{id}")
```

The tests lint every app under `examples/` and fail if one gets an unguarded route. Where a typed check exists, prefer
it: the analyzer (3e) and the ESLint rules (3f) see the code, not just the text.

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

Run three `dibsd` nodes ([deploy.md](deploy.md), HA), or one node with `--data` so a
restart reloads its snapshot. Put a firewall in front
of the port, or start `dibsd` with `--auth-file` ([security.md](security.md)).

## Errors an agent can act on

Every `error` reply from the server carries `code`, `hint` and `doc`; the
CLI prints them and the .NET `DibsProtocolException` exposes `Code` and `Hint`.
The middleware's 400 (`code: "bad_actor_kind"`: `X-Dibs-Actor-Kind` is not one of
`human`, `assisted`, `autonomous`, `code`), 423 (`code: "locked"`) and 503
(`code: "dibs_unavailable"`) bodies carry `hint` too. The protocol codes (same source as
[protocol.md](protocol.md#errors)):

<!-- errors:begin -->
| Code | What to do |
|---|---|
| `invalid_window` | window_ms must be between 1 and --max-window-ms (default 86400000); send a lease length such as 30000. |
| `queue_full` | the line for this key is at --max-queue; you got no token. Retry later or use wait:false to see the owner. |
| `unknown_token` | no live claim has this token: it expired, was released or never existed. Acquire again; your version check protects the data. |
| `not_owner` | only the current owner can do this; check status for who owns the key now. |
| `not_queued` | this token is not waiting in the line (it may already own the key), or it has no open request to decline; check status. |
| `nested_delegation` | a delegate cannot delegate again; release or wait until the key returns to the delegator. |
| `limit_exceeded` | a size, count or rate cap was hit (--max-key-bytes, --max-list-entries, --max-viewers, --max-records, --max-reason-bytes, or a second request for a turn inside --request-gap-ms); nothing was changed. Shorten the key, actor id, reason or list, wait a little, or free some keys. |
| `intent_refused` | someone ahead of you declared an intent this server will not queue behind (for example delete), so the record is about to change or vanish; nothing was queued. Reload the record and ask again later. |
| `unauthorized` | this server needs credentials: send an auth request with your token as the first request on the connection. |
| `forbidden` | your credentials do not allow this actor id, this key or this token (it was issued to another client); see the message for what they allow. |
| `not_reserved` | the key is not held as an offline reservation: reserve it first, or there is nothing to extend. |
| `reserved` | the key is held as an offline reservation, which cannot be delegated: the holder releases it, or an administrator breaks it. |
| `bad_request` | the request is malformed or the op is unknown; see the message and the op table in docs/protocol.md. |
| `too_many_keys` | status_many takes at most --max-status-keys keys per request; split the list and ask again. |
| `too_many_subscriptions` | this connection already follows --max-subscriptions keys; leave or unwatch some, or use another connection. |
| `line_too_long` | a request line was longer than --max-line-bytes; the server closed the connection. Send smaller requests. |
| `too_many_connections` | the server is at --max-connections (or --max-connections-per-ip for your address) and closed this connection; retry later with backoff, and share one connection per process. |
| `rate_limited` | this connection sent more than --max-requests-per-sec; the request was not run. Wait `retry_after_ms` and send it again. |
| `not_leader` | this node is a follower; reconnect to the address in `leader` (or try the next node) and resend. |
| `unavailable` | the cluster did not confirm the command, so it may or may not have applied; ask `outcome` with your idempotency key, and fail closed meanwhile. |
<!-- errors:end -->

## Quick reference

| I want to... | Call |
|---|---|
| edit a record | `hold` |
| show who is looking | `observe` |
| see state | `status` / `status_many` |
| know if my write won after a lost reply | `outcome(idempotency_key)` |
| hand the key to a waiting actor | `delegate` |
| debug from a terminal | `dibs status\|watch\|acquire ...` |
