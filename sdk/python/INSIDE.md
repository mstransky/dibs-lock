# How the Python SDK works inside

A short tour for someone who wants to read or change the client. Start at `dibs_lock/__init__.py`.

## The parts

- **Threads, no event loop.** `_Conn` (`dibs_lock/__init__.py`) owns one socket and a daemon reader thread named
  `dibs-reader`. A writer lock serialises sends; a `Condition` wakes the caller whose `id` just got its reply. Lines with
  no `id` are pushed events and go to the `ended` and grant tables and to observers.
- **Reconnect.** `Client._connect()` dials the endpoints in turn and, on a new connection, renews the leases it holds.
  A `rate_limited` reply waits
  `retry_after_ms` (clamped, with jitter) and sends the request again if the deadline allows.
- **Hold.** `hold` sends `acquire`; for `queued` it blocks in `wait_granted`, renewing the queued claim every `window/3`
  and honouring `wait_timeout` and cancellation by sending `leave`. After the grant it renews once and starts the lease.
- **Lease.** A daemon thread `dibs-lease` renews every `window/3`. `lease.lost` is a `threading.Event`; it is set when a
  renew is refused, the server says the claim ended, or the connection stays down for a whole window. `with dibs.hold(...)`
  releases on exit, with the idempotency key and the reported version.
- **Observe.** `Observation` runs a thread that keeps a viewer claim, skips events with a `seq` it has seen, and watches
  again from the last `seq` after a reconnect; `on_gap` runs when the server cannot replay.
- **Web.** `dibs_lock/web.py` has `@held` for functions and the ASGI and WSGI middleware. Busy answers 423 with the owner;
  Dibs down answers 503.
- **Testing.** `dibs_lock/testing.py` starts a real `dibsd` with a manual clock.

## What it does not do

It never decides whether a write is correct. Your database's version check does, and the SDK has no way to skip it
(ADR 0003). It never preempts: when a lease is lost it tells you and stops renewing, and your code stops writing.
The wire format is in [docs/protocol.md](../../docs/protocol.md) and the behaviour every SDK shares is in
[docs/sdk-spec.md](../../docs/sdk-spec.md).
