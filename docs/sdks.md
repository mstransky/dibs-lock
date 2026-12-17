# Using Dibs from your language

Start here if you write TypeScript, Python, Java or C# and want to know what to type. Every SDK does the same
things with the same names, so learn it once. Where they differ (today: following a cluster leader), each README says so. The full reference for each is its README
([TypeScript](../sdk/typescript/README.md), [Python](../sdk/python/README.md), [Java](../sdk/java/README.md),
[.NET](../sdk/dotnet/README.md)); the exact contract is [sdk-spec.md](sdk-spec.md).

## The idea in one minute

Dibs is a small server (`dibsd`) that answers one question: **who is editing this record right now, and who is next?**
Your app asks it before a risky write and tells it afterwards. Three things to remember:

1. **A record is a text key** such as `note/42`. You choose the names; Dibs never looks inside your data.
2. **Taking a record is called `hold`.** You hold it while you work and let go when you are done. If someone else
   has it, you either wait in line (the default) or are told at once who has it (`queue` off).
3. **Dibs never decides whether a write is correct.** Your own version check (`WHERE id=? AND version=?`, `If-Match`)
   stays. Dibs only makes conflicts rare and visible, and fails closed: if it cannot be reached, a write is refused
   and reads keep working.

The SDK does the housekeeping: it keeps your hold alive while you work, reconnects, takes your place back after a
dropped connection, and releases on success or error. Against a cluster, only the Python SDK and the CLI follow the
leader hint so far; the other READMEs have a "Several nodes" section.

## 1. Connect

| | |
|---|---|
| TypeScript | `const dibs = await connect("127.0.0.1:7878");` |
| Python | `dibs.connect("127.0.0.1:7878")` after `import dibs_lock as dibs` |
| Java | `Dibs dibs = Dibs.connect("127.0.0.1:7878");` |
| C# | `await using var dibs = await DibsClient.ConnectAsync("127.0.0.1:7878");` |

Each also reads `DIBS_ENDPOINT`, so the code needs no address. Tell Dibs who is calling (a person, an AI helper, a
job) with the actor: `human`, `assisted` (an AI drafting for a present person), `autonomous` (an AI on its own) or
`code`. See "Who is calling" in each README.

## 2. Guard a write

Hold the record while you save it, then let go. Your version check stays inside.

<!-- docs:guard-ts -->
```ts
// TypeScript
await dibs.hold(`order/${id}`, async (lease) => {
  const version = await save(order, expectedVersion);
  lease.report(version);
});
```

<!-- docs:guard-py -->
```python
# Python
with dibs.hold(f"order/{order_id}") as lease:
    version = save(order, expected_version)
    lease.report(version)
```

<!-- docs:guard-java -->
```java
// Java
try (Lease lease = dibs.hold("order/" + id)) {
    long version = repo.save(order, expectedVersion);
    lease.report(version);
}
```

<!-- docs:guard-cs -->
```csharp
// C#
await using (var lease = await dibs.HoldAsync($"order/{id}"))
{
    var version = await SaveAsync(order, expectedVersion);
    lease.Report(version.ToString());
}
```

`report` tells Dibs which version you committed, so people watching the record know to reload. `lease.token` is a
number that only grows; pass it to your database if you want it to refuse writes from an older hold.

## 3. Guard it with one line

Where a whole function or route is the unit of work, one line is enough:

| Where | One line |
|---|---|
| TypeScript, Express | `app.put("/notes/:id", dibs.guard("note/:id"), handler)` |
| Python function | `@dibs.held("order/{order_id}")` |
| Python ASGI / WSGI | `DibsASGI(app, [("PUT", "/notes/{id}", "note/{id}")])` |
| Java method | `@Held("note/{id}")` (Spring), or `dibs.guard("order/" + id, () -> ...)` |
| Java servlet / WebFlux | `dibs.rules[0]=PUT /notes/{id} note/{id}` in `application.properties` |
| C# minimal API | `.WithDibs("note/{id}")` on the endpoint |

A route answers `423` with the owner and `Retry-After` when the record is busy, and `503` when Dibs is down.

## 4. Say who has it

```
TypeScript  await dibs.status("note/1")         Python  dibs.status("note/1")
Java        dibs.status("note/1")                C#      await dibs.StatusAsync("note/1")
```

You get the owner, the line of waiters and who is looking, or nothing when the record is free. A page that checks
every second or two can call `poll` instead and get only what changed.

## 5. Watch a record live

`observe` shows who is looking and when the record changes, without ever blocking anyone. Browsers do not talk to
Dibs: your backend relays one stream per open page (TypeScript `serveLive`/`watchLive`, or the
[exposed HTTP API](#7-let-a-page-or-an-agent-use-it-over-http)). If the stream missed something, the handler gets a
"gap" call: re-read the record from your database.

### Ask the owner for a turn

A waiter who needs the record sooner asks; nothing is taken from anyone. Use the waiter's **own** token from the queue.

```
TypeScript  await dibs.requestTurn("note/1", myToken, { reason: "release at five", needMs: 600_000 })
Python      dibs.request_turn("note/1", my_token, reason="release at five", need=600)
Java        dibs.requestTurn("note/1", myToken, "release at five", Duration.ofMinutes(10))
C#          await dibs.RequestTurnAsync("note/1", myToken, "release at five", TimeSpan.FromMinutes(10))
```

The owner hears `turn_requested` through `observe` and answers: accept with `lease.delegate(waiterToken)`, or decline
with `declineTurn(key, ownerToken, waiterToken, note)` (`decline_turn`, `DeclineTurnAsync`). A silent owner lets it lapse
after 10 minutes. Administrators (`+break`) list open requests with `requests(prefix)` and end any hold with
`break(key, then)`. A complete run is in [Python](../examples/request-turn-python/), [TypeScript](../examples/request-turn-typescript/) and [.NET](../examples/request-turn-dotnet/); the rules are in
[ADR 0013](decisions/0013-request-for-turn.md).

### Several keys at once

`holdAll` (`hold_all`, `HoldAllAsync`) and `guardAll` (`guard_all`) take up to 32 keys in sorted order without queueing. If
one is busy they give back what they took and report every blocker (`DibsBusyAll`, `DibsException.BusyAll`,
`DibsBusyAllException`). They use the server's `acquire_many` when it has one (one step, all or nothing) and otherwise take the keys one by one (not
atomic). They never release a key you already held. To keep a lease across
a restart, `lease.detach()` returns its token and `renew(key, token)` is the heartbeat from any process of the same actor.
The rules are in [sdk-spec.md](sdk-spec.md).

## 6. Handle "busy" and "down"

| Situation | TypeScript | Python | Java | C# |
|---|---|---|---|---|
| Someone else has it (queue off) | `DibsBusy` | `DibsBusy` | `DibsException.Busy` | `DibsBusyException` |
| Waited too long | `DibsWaitTimeout` | `DibsWaitTimeout` | `DibsException.WaitTimeout` | `DibsWaitTimeoutException` |
| Dibs cannot be reached | `DibsUnavailable` | `DibsUnavailable` | `DibsException.Unavailable` | `DibsUnavailableException` |
| Your version check failed | `DibsConflict` | `DibsConflict` | `DibsException.Conflict` | `DibsConflictException` |

The busy error carries the owner, so you can show "Alice is editing this". A failed version check is yours to
raise; each SDK has a helper that reloads and tries again with a random backoff (`retryConflicts`, `retry_conflicts`, `Dibs.retryConflicts`, `DibsRetry.RetryConflictsAsync`). Dibs unreachable
means refuse the write (HTTP 503) and keep serving reads.

## 7. Let a page or an agent use it over HTTP

Off by default. Switch it on in your web layer (`expose = read` or `all`) and your backend serves the whole client at
`/dibs/...`: status, queue, a live event stream, and with `all` also hold, heartbeat, release and reprioritize. Your own
authentication sits in front. The routes and errors are the same in all four SDKs
([sdk-spec.md](sdk-spec.md), "Exposed API").

## 8. Test your code

Each SDK ships a test server that starts a private `dibsd` on a free port, so a test talks to the real thing:

```
TypeScript  const server = await DibsTestServer.start();   Python  with DibsTestServer() as server:
Java        DibsTestServer server = DibsTestServer.start(); C#      using var server = new DibsTestServer();
```

It finds `dibsd` in `$DIBSD`, inside the package, in a Dibs checkout's `target/debug`, or on the `PATH`
([testing.md](testing.md)). The packages carry the Linux binaries (x64 and arm64); on Windows or macOS set `$DIBSD` to a `dibsd` you built or downloaded. The clock can be moved forward by hand, so a lease expiry takes no waiting.

## 9. Spring Boot in two lines

```xml
<dependency><groupId>io.gitlab.mstransky</groupId><artifactId>dibs-spring-boot-starter</artifactId><version>0.6.0</version></dependency>
```

0.6.0 of the Java packages is in the GitLab Package Registry (Maven Central has 0.2.0 only). Add the repository, no login needed:

```xml
<repository>
  <id>dibs-gitlab</id>
  <url>https://gitlab.com/api/v4/projects/mstransky%2Fdibs-lock/packages/maven</url>
</repository>
```

Set `dibs.endpoint=127.0.0.1:7878`, add `@Held("note/{id}")` to a service method, and mark child entities with
`@DibsRoot` so a comment raises the note's `@Version`. The working example is
[examples/notes-api-spring](../examples/notes-api-spring/).

## Where to go next

| You want | Read |
|---|---|
| Wire Dibs into an existing app, step by step | [integrate.md](integrate.md) |
| A full app with a React page | [example-react-sidecar.md](example-react-sidecar.md) |
| To know whether you need Dibs at all | [vs-soft-lock.md](vs-soft-lock.md) |
| What every call sends on the wire | [protocol.md](protocol.md) |
| Why the rules are what they are | [design.md](design.md) |
