# How the .NET SDK works inside

A short tour for someone who wants to read or change the client. Start at `Dibs.Client/DibsConnection.cs`.

## The parts

- **One reader task, completion sources.** `DibsConnection` (`Dibs.Client/DibsConnection.cs`) owns one socket and a
  `ReadLoop` task. `_pending` maps each request `id` to a `TaskCompletionSource` created with
  `RunContinuationsAsynchronously`, so a continuation never runs on the reader. `_grants` does the same per token.
- **Reconnect.** `DibsClient` makes a connection when it needs one, tries the endpoints in turn, and renews every live
  lease on the new connection. `rate_limited` waits `retry_after_ms` with jitter; `too_many_connections` backs off 0.1 s
  doubling to 5 s.
- **Hold.** `HoldAsync` sends `acquire`; for `queued` it awaits the grant (with `waitTimeout` and the caller's
  `CancellationToken`, sending `leave` if either fires), then renews once and starts the lease.
- **Lease.** A `PeriodicTimer(window/3)` loop renews. `Lease.Lost` is a `CancellationToken` that cancels when a renew is
  refused, the server ends the claim, or the connection was down for a whole window; `LostReason` says why.
  `DisposeAsync` releases with the idempotency key and the reported version.
- **Observe.** `Observation` keeps a viewer claim, drops events whose `seq` it has seen, resumes after a reconnect and
  calls `OnGapAsync` when the server cannot replay.
- **Add-ons.** `Dibs.AspNetCore` adds `WithDibs` (423 busy, 503 down), `Dibs.EntityFrameworkCore` carries the version
  column, `Dibs.Analyzers` flags unguarded writes, and `Dibs.Testing` starts a real `dibsd`.

## What it does not do

It never decides whether a write is correct. Your database's version check does, and the SDK has no way to skip it
(ADR 0003). It never preempts: when a lease is lost it tells you and stops renewing, and your code stops writing.
The wire format is in [docs/protocol.md](../../docs/protocol.md) and the behaviour every SDK shares is in
[docs/sdk-spec.md](../../docs/sdk-spec.md).
