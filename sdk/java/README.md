# Dibs for Java

Part of [Dibs](https://gitlab.com/mstransky/dibs-lock) · [Documentation](https://mstransky.gitlab.io/dibs-lock/) · [Changelog](https://gitlab.com/mstransky/dibs-lock/-/blob/main/CHANGELOG.md) · [Report an issue](https://gitlab.com/mstransky/dibs-lock/-/issues)

Java 11+, no dependencies (it carries its own small JSON reader), package `dev.dibs`.

```java
Dibs dibs = Dibs.connect("127.0.0.1:7878");     // or Dibs.connect() with $DIBS_ENDPOINT
```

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
<dependency><groupId>io.gitlab.mstransky</groupId><artifactId>dibs-spring-boot-starter</artifactId><version>0.2.1</version></dependency>
<dependency><groupId>io.gitlab.mstransky</groupId><artifactId>dibs-spring-boot-starter-test</artifactId><version>0.2.1</version><scope>test</scope></dependency>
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

## See who has it

<!-- docs:status-java -->
```java
Map<String, Object> rec = dibs.status("order/42");   // owner, queue, viewers, or null when nobody holds it
```

## Who is calling

`Dibs.connect(endpoint, new Actor("nightly-sync", "code"))`. Kinds: `human`, `assisted` (an AI drafting for a
present person), `autonomous` (an AI on its own), `code` (jobs and integrations). Without an actor the name
comes from `$DIBS_ACTOR` (kind `$DIBS_ACTOR_KIND`, default `code`).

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

Not yet: Testcontainers, a Spring Data JPA sample app, a `@Held` method annotation.

How this SDK works inside: [INSIDE.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/sdk/java/INSIDE.md).
