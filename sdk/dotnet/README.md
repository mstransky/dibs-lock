# Dibs .NET client

Part of [Dibs](https://gitlab.com/mstransky/dibs-lock) · [Documentation](https://mstransky.gitlab.io/dibs-lock/) · [Changelog](https://gitlab.com/mstransky/dibs-lock/-/blob/main/CHANGELOG.md) · [Report an issue](https://gitlab.com/mstransky/dibs-lock/-/issues)

`net8.0`, BCL only (`System.Text.Json`). Two calls cover almost everything:
`HoldAsync` (take a record while you edit it) and `StatusAsync` (see who has it).

## Install

`dotnet add package dibs-lock` (web apps: `dibs-lock-aspnetcore`, EF Core: `dibs-lock-efcore`, tests: `dibs-lock-testing`).

## Lock a record

```csharp
using Dibs;

await using var dibs = await DibsClient.ConnectAsync("127.0.0.1:7878");

await using (var lease = await dibs.HoldAsync($"order/{id}"))
{
    var version = await SaveAsync(order, expectedVersion);   // your write, with your own version check
    lease.Report(version.ToString());
}   // leaving the block releases the record
```

`HoldAsync` waits until the record is free, keeps your hold alive while you work, and
releases it when the block ends. Your version check stays: Dibs orders people, your
database decides whether a write is correct.

## Poll for changes

A page that checks every second or two does not need a stream. `poll` asks for the records of a set of keys and
returns only those whose owner, queue, viewers or version differ from the last look; keep `state` and pass it back.
Lock the record yourself when the person starts typing (a `hold` with no queue; see the sidecar examples).

<!-- docs:poll-cs -->
```csharp
var r = await dibs.PollAsync(["note/1", "note/2"], last);   // last is null the first time
last = r.State;
foreach (var (key, rec) in r.Changed) Show(key, rec);       // rec is null when it went idle
```

A record that went idle comes back as null/None. The first call, with no `last`, returns every record that is not idle. A lease renewal is not a change.

## See who has it

<!-- docs:status-cs -->
```csharp
var status = await dibs.StatusAsync($"order/{id}");   // JSON null when nobody holds it
```

If Dibs cannot be reached, `HoldAsync` throws `DibsUnavailableException`: refuse the write
(HTTP 503) and keep reads working.

## Who is next, let a waiter go first, retry a failed version check

<!-- docs:queue-cs -->
```csharp
var line = await dibs.QueueAsync(key);                       // waiters in promotion order, each with a token and a why
await dibs.ReprioritizeAsync(key, token, Urgency.High);      // move a queued waiter up (audited)
await lease.DelegateAsync(token);                            // hand the key to that waiter; it comes back to you

await DibsRetry.RetryConflictsAsync(async () =>              // full-jitter backoff, 5 tries by default
{
    await using var l = await dibs.HoldAsync(key);
    var note = await LoadAsync(id);                          // read afresh on every try
    if (!await SaveIfVersionAsync(note.Version)) throw new DibsConflictException("stale");
    return note;
});
```

## Tune the order for a group of keys

<!-- docs:policy-cs -->
```csharp
await dibs.SetPolicyAsync("title/", cutinCap: TimeSpan.FromSeconds(5), ageToHigh: TimeSpan.FromMinutes(1));
await dibs.RemovePolicyAsync("title/");
```

Per-prefix ordering policy (an operator action; check who may call it in your app). An aging time of 0 switches aging off.

## A server with a secret or TLS

```csharp
var dibs = await DibsClient.ConnectAsync(new DibsClientOptions
{
    Endpoints = ["db.internal:7878"], Token = "...", Tls = new DibsTls { CaFile = "ca.pem" },
});
```

`new DibsTls()` trusts the system CAs; `ClientCertificate` sends one. The defaults read `$DIBS_SECRET` and `$DIBS_TLS_CA`
(a CA file). A wrong secret throws `DibsProtocolException` (`unauthorized`), not `DibsUnavailableException`, so it is never mistaken for an outage. See
[docs/security.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/security.md).

## Web apps

`Dibs.AspNetCore` (`dibs-lock-aspnetcore`) wraps all of the above as `AddDibs` plus
`.WithDibs("note/{id}")` per endpoint; see [docs/integrate.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/integrate.md)
section A and [examples/notes-api-dotnet](https://gitlab.com/mstransky/dibs-lock/-/tree/main/examples/notes-api-dotnet/).

**Let a page, an agent or a script use all of it over HTTP** (off by default). Set `Expose` and map the routes:

```csharp
builder.Services.AddDibs(o => { o.Expose = DibsExpose.Read; });  // or All: also hold, reprioritize, request-turn, decline, policy
app.MapDibsApi()?.RequireAuthorization();                        // /dibs/status?key=..., /dibs/observe?key=... (live stream)
```

`Read` serves ping, status, status-many, queue, outcome, poll and the `observe` event stream; `All` adds `hold` (the
lease is kept alive for you and released when the caller stops sending heartbeats), `reprioritize`, `request-turn` (a waiter asks the owner for a turn), `leases/{id}/decline` and `policy`. The lease lives for `ExposeLeaseTtl` (default 30 s) without a heartbeat and the routes live under `ExposePath` (default `/dibs`). The
routes, bodies and events are in [docs/sdk-spec.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/sdk-spec.md) ("Exposed API"). Your own authentication
goes in front: Dibs does not check who may call these routes.

## Several nodes (a cluster)

Pass every node: `new DibsClientOptions { Endpoints = ["n1:7878", "n2:7878", "n3:7878"] }`. Holds, queues and tokens live on the cluster and survive the loss of one node; after a
reconnect the client renews what it holds, and a dropped connection shorter than the lease window is invisible to your code. A leader change is not always invisible here: see "Not yet" below.
**Not yet:** this client tries the endpoints in turn when a connection fails, but it does not follow a follower's `not_leader` hint (the Python SDK and the `dibs` CLI do; client routing for the other SDKs is planned in [docs/roadmap.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/roadmap.md)). A request that reaches a follower fails with the server's `not_leader` error. Until it follows the hint, treat a cluster as: list all nodes, expect `not_leader` after a leader change, and retry or reconnect in your own code.

If a write gets `unavailable`, Dibs may or may not have applied it: ask `outcome(idempotency_key)` before you retry.
A new leader is normally ready in about 1.5 s. See [docs/deploy.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/deploy.md) (HA).

## Hold several keys

```csharp
await dibs.HoldAllAsync(["order/7", "customer/3", "stock/9"], new HoldOptions(), async leases =>   // sorted, never waits, at most 32 keys
{
    // all held; the ones this call took are released after
});
```

If one key is busy, the call gives back what it took and throws `DibsBusyAllException` (`Blocked` lists every blocked key with its owner). On a server with `acquire_many` the set is taken in one step; otherwise one key at a time (not atomic). `Queue` is ignored. A key you already hold, or the same actor holds on another connection, is never released by the call. `HoldAllAsync(keys)` without a body returns the leases for you to dispose.

**Keep a lease across a restart.** `var token = await lease.DetachAsync()` stops the heartbeat and returns the token; from any process of the same actor, `dibs.RenewAsync(key, token)` is the heartbeat (it returns the new end) and `dibs.ReleaseAsync(key, token)` ends it. Without a renew the lease ends with its window.

## Keep a key for offline work

```csharp
var res = await lease.ReserveAsync(TimeSpan.FromHours(8));   // the heartbeat stops, others queue behind it
// store res.Key and res.Token with the draft; later, from any device of the same actor:
await dibs.ExtendAsync(res.Key, res.Token, TimeSpan.FromHours(4));
await dibs.ReleaseAsync(res.Key, res.Token, new DibsChange(saved, []));
```

`ReservationAsync(key)` tells a waiter who is ahead of them (`Remaining`). `BreakAsync(key, then)` is for administrators (`+break`; it ends a plain lease too, and `then` names who goes next); `ReserveAsync` and `ExtendAsync` need `+reserve` when the server uses an auth file. Your save still checks the version. See [ADR 0012](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/decisions/0012-offline-reservations.md).

**Request for turn.** A waiter who needs the record sooner calls `RequestTurnAsync(key, token, reason, need)` (its own token, from `QueueAsync`). The owner hears `turn_requested` and accepts with `lease.DelegateAsync(token)` or declines with `DeclineTurnAsync(key, ownerToken, waiterToken, note)`; silence lets it lapse. `RequestsAsync(prefix)` lists open ones for administrators (`+break`). See [ADR 0013](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/decisions/0013-request-for-turn.md).


## Who is calling

`new DibsClientOptions { Actor = new DibsActor("nightly-sync", "code") }`. Kinds: `human`, `assisted` (an AI drafting for a present person), `autonomous` (an AI on its own), `code` (jobs and integrations). Without an actor the client uses a random `dibs-client-...` id of kind `code`, so two instances never count as the same actor.

## Test your own code

```csharp
using Dibs.Testing;                                          // package dibs-lock-testing
using var server = new DibsTestServer();                     // a private in-memory dibsd on a free port
var dibs = await server.ConnectAsync("alice");
```

The binary comes from `$DIBSD`, else `target/debug/dibsd` of a Dibs checkout above the test, else the PATH; it is
copied first so a rebuild never hits a locked exe. Extra flags are arguments (`new DibsTestServer("--auth-file", path)`);
`Stop()` then `Start()` forgets state.

## Going further

Everything below is optional.

**Don't wait.** `new HoldOptions { Queue = false }` throws `DibsBusyException` (owner,
`ExpiresInMs`, `QueueDepth`) instead of waiting in line.

**Options.** `HoldOptions` has `Window` (how long a silent hold lasts, default 30 s),
`WaitTimeout`, `OnQueued` (called with your place in line), `Class` (`Short` work may go
ahead of long waiters), `Urgency`, `Intent` and `Actor`.

**Know if you lost it.** `lease.Lost` is a `CancellationToken` that fires if the hold ended
(for example the connection stayed down). Dibs never takes a hold away mid-write, so
normally you stop before writing. `lease.Token` is a fencing token for downstream systems
that can reject an older holder.

**Watch a record.** Read presence and change events; resumes after a reconnect.

<!-- docs:observe-cs -->
```csharp
await using var sub = await dibs.ObserveAsync("order/42", ["title"],
    async e => Console.WriteLine($"{e.Name} {e.Change?.Version}"), onGap: () => ReloadAsync());
```

**Callback form.** `HoldAsync(key, opts, async lease => {...}, ct)`.

**More calls.** `StatusManyAsync`, `OutcomeAsync` (did my write win after a lost reply?).
Errors: `DibsUnavailableException` (fail closed), `DibsWaitTimeoutException`,
`DibsBusyException`, `DibsProtocolException.Code`. `DibsConnection` is the thin wire
client underneath.

**EF Core.** `Dibs.EntityFrameworkCore` (`dibs-lock-efcore`) raises the root's version when only a
child row changed, so a stale write still fails; see [docs/integrate.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/integrate.md) 3c.

Tests: `cargo build -p dibsd`, then `dotnet test Dibs.Client.Tests` (starts a private copy of `target/debug/dibsd`).

How this SDK works inside: [INSIDE.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/sdk/dotnet/INSIDE.md).
