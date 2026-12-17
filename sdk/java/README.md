# Dibs for Java

Part of [Dibs](https://gitlab.com/mstransky/dibs-lock) · [Documentation](https://mstransky.gitlab.io/dibs-lock/) · [Changelog](https://gitlab.com/mstransky/dibs-lock/-/blob/main/CHANGELOG.md) · [Report an issue](https://gitlab.com/mstransky/dibs-lock/-/issues)

Java 11+, no dependencies (it carries its own small JSON reader), package `dev.dibs`.

```java
Dibs dibs = Dibs.connect("127.0.0.1:7878");     // or Dibs.connect() with $DIBS_ENDPOINT
```

## Install

Maven: `io.gitlab.mstransky:dibs-client:0.5.0` (the plain client). Gradle: `implementation("io.gitlab.mstransky:dibs-client:0.5.0")`. Spring Boot users take the starter below.

0.5.0 is in the GitLab Package Registry, which anyone can read without a login; add it as a repository:

```xml
<repository>
  <id>dibs-gitlab</id>
  <url>https://gitlab.com/api/v4/projects/mstransky%2Fdibs-lock/packages/maven</url>
</repository>
```

Gradle: `maven { url = uri("https://gitlab.com/api/v4/projects/mstransky%2Fdibs-lock/packages/maven") }`. Maven Central has 0.2.0 only.

## Guard a write: one line

```java
Order saved = dibs.guard("order/" + id, () -> repo.save(order, expectedVersion));
```

The caller waits in line if someone else has the order, the hold is kept alive while the lambda
runs, and it is released when it returns or throws. `guard(key, Runnable)` works too.

## Guard a service method: `@Held`

```java
@Service
class NoteService {
    @Held("note/{id}")                       // {id} is the parameter of that name; {note.id} reads a property
    public void rename(long id, String title) { ... }
}
```

The record is held while the method runs and freed when it returns or throws. Another actor holds it and
`queue = false`: the call throws `DibsException.Busy`; Dibs cannot be reached: `DibsException.Unavailable` (fail
closed). Call it from another bean (it works through a Spring proxy, like `@Transactional`) and compile with
`-parameters`. Inside the method `HeldLease.current()` is the lease, for `report(version, fields)`.

## WebFlux

`DibsWebFilter` is `DibsFilter` for reactive apps: the same rules and answers (`423`, `503`, `400`), and the hold and
release run on the elastic scheduler, so no event-loop thread blocks. With `dibs.endpoint` set, a reactive Boot app gets
it from `dibs.rules` automatically (the servlet filter and the exposed API are servlet only); otherwise
`new DibsWebFilter(dibs, "PUT /notes/{id} note/{id}")` as a bean. The lease is the exchange attribute `dibs.lease`.

## One dependency for Spring Boot

```xml
<dependency><groupId>io.gitlab.mstransky</groupId><artifactId>dibs-spring-boot-starter</artifactId><version>0.2.0</version></dependency>
<dependency><groupId>io.gitlab.mstransky</groupId><artifactId>dibs-spring-boot-starter-test</artifactId><version>0.2.0</version><scope>test</scope></dependency>
```

The first brings the client, the filter, `@Held`, the optional exposed API and the JPA root-version listener; the
second the JUnit 5 extension that starts a private `dibsd`. Set `dibs.endpoint` and everything is on.

## Guard a block

```java
try (Lease lease = dibs.hold("order/" + id)) {
    long version = repo.save(order, expectedVersion);   // your write, with your own version check
    lease.report(version);                              // lease.token() is a fencing token
    if (lease.isLost()) { /* the hold ended: stop before writing */ }
}
```

Options (`HoldOptions.defaults()...`): `queue(false)` (throw `DibsException.Busy` with the owner instead of
waiting), `waitTimeout(Duration)` (throws `DibsException.WaitTimeout`), `window(Duration)` (how long a silent
hold lasts, renewed for you), `shortWork(true)`, `onQueued(position -> ...)`, `actor(...)`,
`cancelIf(() -> callerGone)` (polled while queued; the claim leaves the line and `DibsException.Cancelled` is thrown).

## Watch a record (read presence)

<!-- docs:observe-java -->
```java
try (Observation ob = dibs.observe("note/" + id,
        ObserveOptions.defaults().fields("title").onGap(() -> reloadFromDatabase()),
        e -> System.out.println(e.get("event") + " " + e.get("change")))) {
    // changed, granted, ended, queue_changed, viewer_joined, viewer_left arrive as parsed JSON maps
}
```

A viewer never queues or blocks anyone. The claim is renewed for you; after a dropped connection it is
re-taken and the missed `changed` events are replayed (each event once, by `seq`). The handler runs on the
connection's reader thread, so keep it short. `close()` leaves.

## Who is next, and promoting a waiter

<!-- docs:urgency-java -->
```java
Lease lease = dibs.hold("note/1", HoldOptions.defaults().urgency("high"));   // goes ahead of normal waiters (a normal waiter also ages to high)
```

<!-- docs:queue-java -->
```java
List<Map<String, Object>> line = dibs.queue("note/1");         // token, actor, urgency, effective, why (urgent|aged|cut_in|fifo), in promotion order
dibs.reprioritize("note/1", token, "high");                    // anyone may; only queued claims
dibs.statusMany(List.of("note/1", "note/2"));                  // records of the keys that are held
```

## Let a waiter go first, and retry a failed version check

<!-- docs:delegate-java -->
```java
lease.delegate(token);           // hand the key to that waiter (token from queue()); it comes back to you when it releases

Dibs.retryConflicts(() -> {      // full-jitter backoff, 5 tries by default
    try (Lease l = dibs.hold(key)) {
        Note note = load(id);                          // read afresh on every try
        if (!saveIfVersion(note.version)) throw new DibsException.Conflict("stale");   // your version check failed
        return note;
    }
});
```

## Tune the order for a group of keys

<!-- docs:policy-java -->
```java
dibs.setPolicy("title/", 5_000L, 60_000L);   // cut-in cap, aging time; null leaves a field at the server value
dibs.removePolicy("title/");
```

Per-prefix ordering policy (an operator action; check who may call it in your app). An aging time of 0 switches aging off.

## Poll for changes

A page that checks every second or two does not need a stream. `poll` asks for the records of a set of keys and
returns only those whose owner, queue, viewers or version differ from the last look; keep `state` and pass it back.
Lock the record yourself when the person starts typing (a `hold` with no queue; see the sidecar examples).

<!-- docs:poll-java -->
```java
Dibs.Poll r = dibs.poll(List.of("note/1", "note/2"), last);   // last is null the first time
last = r.state;
r.changed.forEach((key, rec) -> show(key, rec));              // rec is null when it went idle
```

A record that went idle comes back as null/None. The first call, with no `last`, returns every record that is not idle. A lease renewal is not a change.

## Let a page, an agent or a script use it over HTTP (keep a lease alive from the browser)

A browser cannot hold a lease by itself, and it never talks to Dibs. Your Spring app can serve the client as a small
HTTP API under `/dibs`, and the page calls that. It is **off by default** (servlet apps only; not WebFlux):

```properties
dibs.endpoint=127.0.0.1:7878
# off (default) | read | all
dibs.expose=all
# where the routes live
dibs.path=/dibs
# a lease with no heartbeat for this long is released; use a longer value for edit sessions
dibs.lease-ttl=30s
```

`read` serves `GET /dibs/status`, `/status-many`, `/queue`, `/outcome`, `POST /dibs/poll` and the live stream
`GET /dibs/observe`. `all` adds the routes a page needs to edit:

| Route | Does |
|---|---|
| `POST /dibs/hold` `{key, queue?, window_ms?, wait_timeout_ms?, urgency?, short_work?, intent?}` | takes the key; answers `{lease, token, idempotency_key}` |
| `POST /dibs/leases/{lease}/heartbeat` | "I am still here"; answers `{ok, lost, reason}` |
| `POST /dibs/leases/{lease}/report` `{version, fields}` | the version you saved, sent with the release |
| `POST /dibs/leases/{lease}/delegate` `{to}` | hand the key to another actor |
| `POST /dibs/leases/{lease}/reserve` `{duration_ms}` | keep the key for offline work: answers `{key, token, expires_at}` and ends this lease |
| `GET /dibs/reservation?key=` | the reservation and `remaining_ms`, or `null` |
| `POST /dibs/reservations/extend` `{key, token, duration_ms}`, `POST /dibs/reservations/release` `{key, token, version?}` | come back to a reservation (only the actor it was issued to) |
| `DELETE /dibs/leases/{lease}` | release |
| `POST /dibs/request-turn` `{key, token, reason?, need_ms?}` | a waiter asks the owner for a turn |
| `POST /dibs/leases/{lease}/decline` `{to, note?}` | the owner declines a waiter's request |
| `POST /dibs/reprioritize`, `PUT /dibs/policy` | operator actions: put these behind your own role check |

Two defaults to know. `queue` is **false**: if someone else has the key the call answers `423 locked` at once. Send `"queue": true` (with `wait_timeout_ms`) to wait in line; the call then blocks until your turn, and a wait that runs out answers `423` too. And `window_ms` is the lease window inside Dibs (default 30 s), which your app renews for you. It is not the heartbeat limit: that is `dibs.lease-ttl`.

The whole lifecycle from a page:

```js
const r = await fetch("/dibs/hold", { method: "POST", headers: { "Content-Type": "application/json" },
                                      body: JSON.stringify({ key: "note/42" }) });
if (r.status === 423) { const busy = await r.json(); /* busy.owner, busy.expires_in_ms, busy.queue_depth */ return; }
const { lease } = await r.json();

const beat = setInterval(async () => {          // every ttl/3: 10 s for the default 30 s
  const b = await (await fetch(`/dibs/leases/${lease}/heartbeat`, { method: "POST" })).json();
  if (!b.ok) { clearInterval(beat); showLost(b.reason); }   // someone else may edit now: stop, do not save blindly
}, 10_000);

// ... the person edits, then your own save endpoint writes with its version check ...

clearInterval(beat);
await fetch(`/dibs/leases/${lease}`, { method: "DELETE" });
// on pagehide: fetch(url, { method: "DELETE", keepalive: true })
```

**Hidden tabs.** Browsers slow timers in a background tab (often to one tick a minute), so a 10 s heartbeat can go quiet for longer than `dibs.lease-ttl` and the lease is released. For an edit screen raise `dibs.lease-ttl` (for example `5m`), and send one heartbeat as soon as the tab is visible again:

```js
document.addEventListener("visibilitychange", () => { if (!document.hidden) beatNow(); });
```
If that heartbeat answers `ok: false`, someone may have edited meanwhile: re-read the record before saving.

How it works, so you can reason about failures:

- **Who renews with Dibs?** Your Spring app does, on its own timer, for as long as the lease lives. The heartbeat does not
  renew anything in Dibs. It tells the app the caller is still there. Without a heartbeat for `dibs.lease-ttl`, the app
  releases the lease, so a closed tab or a dead laptop frees the record after at most that time.
- **`ok: false` or `404 unknown_lease`:** the lease was released, timed out or lost (for example the connection to Dibs
  was down for a whole lease window). Hold again, and re-read the record before you write.
- **Who may use a lease:** only the actor that took it (`403 not_your_lease` otherwise). The actor is the authenticated
  user (`getRemoteUser()`), else the `X-Dibs-Actor` header, and `X-Dibs-Actor-Kind` (`human` by default; or `assisted`,
  `autonomous`, `code`; anything else is a `400`) says what it is. Dibs does not authenticate anyone. Put Spring Security (or your gateway) in front of
  `/dibs`, and never let a browser choose `X-Dibs-Actor` itself: set it at the gateway.
- **Errors:** `423 locked` (with `owner`, `expires_in_ms`, `queue_depth` and `Retry-After`), `423 wait_timeout`,
  `503 dibs_unavailable` (fail closed), `400 bad_request`, `403 not_exposed` (a write in `read` mode).
- **Not a proof:** a lease is a place in line. Your save endpoint still checks the version, always (see
  [Guard a write](#guard-a-write-one-line)).

To build it yourself without the starter: `new DibsApiFilter(new DibsApi(dibs, DibsApi.Mode.ALL, Duration.ofSeconds(30)))`
as a servlet filter. Routes, bodies and the event stream:
[docs/sdk-spec.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/sdk-spec.md) ("Exposed API").

## Several nodes (a cluster)

Pass every node: `Dibs.connect(new String[] {"n1:7878", "n2:7878", "n3:7878"}, actor, window, timeout)`. Holds, queues and tokens live on the cluster and survive the loss of one node; after a
reconnect the client renews what it holds, and a dropped connection shorter than the lease window is invisible to your code. A leader change is not always invisible here: see "Not yet" below.
**Not yet:** this client tries the endpoints in turn when a connection fails, but it does not follow a follower's `not_leader` hint (the Python SDK and the `dibs` CLI do; client routing for the other SDKs is planned in [docs/roadmap.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/roadmap.md)). A request that reaches a follower fails with the server's `not_leader` error. Until it follows the hint, treat a cluster as: list all nodes, expect `not_leader` after a leader change, and retry or reconnect in your own code.

If a write gets `unavailable`, Dibs may or may not have applied it: ask `outcome(idempotency_key)` before you retry.
A new leader is normally ready in about 1.5 s. See [docs/deploy.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/deploy.md) (HA).

## Hold several keys

```java
dibs.guardAll(List.of("order/7", "customer/3", "stock/9"), () -> {   // sorted, never waits, at most 32 keys
    return doTheWork();                                              // all held; the ones this call took are released after
});
```

If one key is busy, the call gives back what it took and throws `DibsException.BusyAll` (`e.blocked` lists every blocked key with its owner). On a server with `acquire_many` the set is taken in one step; otherwise one key at a time (not atomic), and the `queue` option is ignored. A key you already hold, or the same actor holds on another connection, is never released by the call. `dibs.holdAll(keys)` returns the leases for you to close.

**Keep a lease across a restart.** `long token = lease.detach()` stops the heartbeat and returns the token; from any process of the same actor, `dibs.renew(key, token)` is the heartbeat (it returns the new end) and `dibs.release(key, token)` ends it. Without a renew the lease ends with its window.

## Keep a key for offline work

```java
Reservation res = lease.reserve(Duration.ofHours(8));   // the heartbeat stops, others queue behind it
// store res.key() and res.token() with the draft; later, from any device of the same actor:
dibs.extend(res.key(), res.token(), Duration.ofHours(4));
dibs.release(res.key(), res.token(), saved);
```

`dibs.reservation(key)` tells a waiter who is ahead of them (`remaining()`). `dibs.breakHold(key, then)` (or `breakReservation(key)`) is for administrators (`+break`; it ends a plain lease too, and `then` names who goes next); `reserve` and `extend` need `+reserve` when the server uses an auth file. Your save still checks the version. See [ADR 0012](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/decisions/0012-offline-reservations.md).

**Request for turn.** A waiter who needs the record sooner calls `dibs.requestTurn(key, token, reason, need)` (its own token, from `queue`). The owner hears `turn_requested` and accepts with `lease.delegate(token)` or declines with `dibs.declineTurn(key, ownerToken, waiterToken, note)`; silence lets it lapse. `dibs.requests(prefix)` lists open ones for administrators (`+break`). See [ADR 0013](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/decisions/0013-request-for-turn.md).


## See who has it

<!-- docs:status-java -->
```java
Map<String, Object> rec = dibs.status("order/42");   // owner, queue, viewers, or null when nobody holds it
```

## Who is calling

`Dibs.connect(endpoint, new Actor("nightly-sync", "code"))`. Kinds: `human`, `assisted` (an AI drafting for a
present person), `autonomous` (an AI on its own), `code` (jobs and integrations). Without an actor the name
comes from `$DIBS_ACTOR` (kind `$DIBS_ACTOR_KIND`, default `code`), else `java-<pid>`.

## A server with a secret or TLS

```java
Security s = Security.none().token("...").trust(Path.of("ca.pem"));   // .tls() for the JVM's trust store, .tls(sslContext) for yours
Dibs dibs = Dibs.connect(new String[] {"db.internal:7878"}, actor, Duration.ofSeconds(30), Duration.ofSeconds(2), s);
```

The shorter `connect` calls use `Security.fromEnv()`: the secret from `$DIBS_SECRET`, TLS from `$DIBS_TLS_CA` (a CA
file). A wrong secret throws `DibsException.Protocol` (`unauthorized`). See [docs/security.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/security.md).

## Failure

If Dibs cannot be reached, `hold` throws `DibsException.Unavailable`: refuse the write (for HTTP, a 503) and keep
reads working. Dibs orders writers; it does not make a write correct, so keep your version check (JPA
`@Version`, a conditional UPDATE, `If-Match`).

## Test your own code

```java
try (DibsTestServer server = DibsTestServer.start()) {      // a private in-memory dibsd on a free port
    Dibs dibs = server.connect("alice", "human");
}
```

The binary comes from `$DIBSD`, else `target/debug/dibsd` of a Dibs checkout above the working directory, else the PATH.
Extra flags are arguments (`DibsTestServer.start("--auth-file", path)`); `stop()` then `restart()` forgets state.

## Test with Docker (Testcontainers)

```java
try (DibsContainer dibsd = new DibsContainer()) {        // module dibs-testcontainers; image dibs:latest
    dibsd.start();
    Dibs alice = dibsd.connect("alice", "human");
}
```

Use it when your tests already run containers. `new DibsContainer("registry/dibs:tag")` picks another image,
`withManualClock()` plus `advanceClock(ms)` moves time by hand. Build the image once with `docker build -t dibs .`.
Without Docker the module's own tests are skipped; `DibsTestServer` needs no Docker.

## Build and test

```
cargo build -p dibsd                       # once, from the repo root
javac -d out src/main/java/dev/dibs/*.java src/test/java/dev/dibs/DibsTest.java
java -cp out dev.dibs.DibsTest
```

`pom.xml` builds the jar (`mvn package`; `mvn install` first when you build the modules below). Three more
modules sit beside it, each with its own `pom.xml` and tests against a real `dibsd` (`cargo build -p dibsd` first):

**`spring/` (`dibs-spring`): a Servlet filter.** One rule per governed route.

```java
@Bean DibsFilter dibsFilter(Dibs dibs) {
    return new DibsFilter(dibs, "PUT /notes/{id} note/{id}", "DELETE /notes/{id} note/{id}");
}
```

With Spring Boot, set `dibs.endpoint=127.0.0.1:7878` and `dibs.rules[0]=PUT /notes/{id} note/{id}` and nothing else is
needed (also `dibs.actor`, `dibs.queue`, `dibs.window`). Another owner: `423` with the owner and `Retry-After`; Dibs
down: `503` (fail closed); a bad `X-Dibs-Actor-Kind`: `400`. The lease is the request attribute `dibs.lease`.

**`jpa/` (`dibs-jpa`): child-row edits bump the root version.** Put `@DibsScope("order")` on the root (it needs a JPA
`@Version`) and `@DibsRoot` on the child's field that points at it. Adding, changing or removing a child then raises the
root version once per transaction, so a stale writer that only touched a child fails like any other. `@DibsExempt` marks a
field (or a class) whose change does not count. `DibsKeys.keyOf(entity)` gives `order/42` for the root and for any of its
children. Hibernate 5.6 (`javax.persistence`); having the jar on the classpath is the whole setup.

**`junit/` (`dibs-junit`): a server per test class.** `@ExtendWith(DibsExtension.class)` starts a private in-memory
`dibsd`; test methods take `Dibs` and `DibsTestServer` parameters. For flags, `@RegisterExtension static DibsExtension d =
new DibsExtension("--manual-clock")`, then `d.server().advanceClock(31_000)` ends a 30 s lease with no sleeping.

How this SDK works inside: [INSIDE.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/sdk/java/INSIDE.md).
