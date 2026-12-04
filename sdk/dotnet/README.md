# Dibs .NET client

Part of [Dibs](https://gitlab.com/mstransky/dibs-lock) · [Documentation](https://mstransky.gitlab.io/dibs-lock/) · [Changelog](https://gitlab.com/mstransky/dibs-lock/-/blob/main/CHANGELOG.md) · [Report an issue](https://gitlab.com/mstransky/dibs-lock/-/issues)

`net8.0`, BCL only (`System.Text.Json`). Two calls cover almost everything:
`HoldAsync` (take a record while you edit it) and `StatusAsync` (see who has it).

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
(a CA file). A wrong secret keeps the client from connecting (`DibsUnavailableException`). See
[docs/security.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/security.md).

## Web apps

`Dibs.AspNetCore` (`dibs-lock-aspnetcore`) wraps all of the above as `AddDibs` plus
`.WithDibs("note/{id}")` per endpoint; see [docs/integrate.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/integrate.md)
section A and [examples/notes-api-dotnet](https://gitlab.com/mstransky/dibs-lock/-/tree/main/examples/notes-api-dotnet/).

**Let a page, an agent or a script use all of it over HTTP** (off by default). Set `Expose` and map the routes:

```csharp
builder.Services.AddDibs(o => { o.Expose = DibsExpose.Read; });  // or All: also hold, reprioritize, policy
app.MapDibsApi()?.RequireAuthorization();                        // /dibs/status?key=..., /dibs/observe?key=... (live stream)
```

`Read` serves ping, status, status-many, queue, outcome, poll and the `observe` event stream; `All` adds `hold` (the
lease is kept alive for you and released when the caller stops sending heartbeats), `reprioritize` and `policy`. The
routes, bodies and events are in [docs/sdk-spec.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/sdk-spec.md) ("Exposed API"). Your own authentication
goes in front: Dibs does not check who may call these routes.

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
