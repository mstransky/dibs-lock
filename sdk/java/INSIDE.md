# How the Java SDK works inside

A short tour for someone who wants to read or change the client. Start at `src/main/java/dev/dibs/Dibs.java`.

## The parts

- **One reader thread, futures.** `Dibs.Conn` owns one socket and a reader thread named `dibs-reader`. `pending` maps each
  request `id` to a `CompletableFuture`; `grants` maps a token to the future of its grant, so a grant that arrives before
  anyone waits is not lost.
- **Reconnect.** A new connection renews every live lease first. A server that is full (`too_many_connections`) makes the
  client wait 0.1 s, doubling to 5 s with jitter, and `rate_limited` waits `retry_after_ms` and tries again.
- **Hold.** `hold` sends `acquire`, waits on the grant future for a queued claim (renewing it every `window/3`, and
  sending `leave` on timeout or interrupt), then renews once and schedules the lease.
- **Lease.** One shared `ScheduledExecutorService` thread, `dibs-heartbeat`, runs every lease's tick with
  `scheduleWithFixedDelay(window/3)`. `Lease.lost()` is a `CompletableFuture<Void>` that completes when the hold ends or
  the connection was down for a whole window. `Lease` is `AutoCloseable`: `close()` releases.
- **Observe.** `Observation` keeps a viewer claim on its own connection, skips seen `seq`s, resumes after a reconnect and
  calls the gap handler when the server cannot replay.
- **Frameworks.** `spring/` and `starter/` add `@Held` and the servlet and WebFlux rules; `jpa/` holds the keys for JPA roots;
  `junit/` and `testcontainers/` start a real `dibsd`. All of them call the same `Dibs` class.
- **Dependencies.** None beyond the JDK: `Json.java` is a small reader and writer for the NDJSON lines.

## What it does not do

It never decides whether a write is correct. Your database's version check does, and the SDK has no way to skip it
(ADR 0003). It never preempts: when a lease is lost it tells you and stops renewing, and your code stops writing.
The wire format is in [docs/protocol.md](../../docs/protocol.md) and the behaviour every SDK shares is in
[docs/sdk-spec.md](../../docs/sdk-spec.md).
