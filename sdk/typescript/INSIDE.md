# How the TypeScript SDK works inside

A short tour for someone who wants to read or change the client. Start at `src/index.ts`.

## The parts

- **One socket, one reader.** `Conn` (`src/index.ts`) owns a single TCP (or TLS) socket with `setNoDelay`. Requests carry
  an increasing `id`; a `pending` map matches each reply to its promise. Lines that carry no `id` are pushed events:
  grants and ends land in `grants` and `ended`, and everything goes to `onEvent` for observers.
- **Reconnect.** `Client.connect()` reuses the live `Conn`, or dials the next endpoint in turn. On a fresh connection it
  renews every lease it still holds, because claims are server state, not connection state. A server that answered
  `too_many_connections` makes the client wait 0.1 s, doubling to 5 s with jitter, before it dials again.
- **Hold.** `acquire` sends the request. If the answer is `queued`, `waitTurn` waits for the grant, waking every
  `window/3` to renew the queued claim and every 200 ms to see an `AbortSignal`. After a grant it sends one `renew` (the
  ack) and starts the lease timer.
- **Lease.** A `setInterval` (unref'd, so it never keeps the process alive) renews every `window/3`. A refused renew, an
  `ended` event, or no successful renew for a whole window aborts `lease.lost`. `release` is idempotent and sends the
  idempotency key and the `report`ed version.
- **Observe.** `Observation` takes a viewer claim on its own connection, renews it, drops events it has already seen by
  `seq`, and after a reconnect watches again from the last `seq`. `onGap` fires when the server cannot replay.
- **Guard.** `client.guard(template)` is Express middleware: it fills the key from `req.params`, holds for the request, and
  answers 423 with the owner and `Retry-After` when busy, or 503 when Dibs is down.
- **Testing.** `src/testing.ts` starts a real `dibsd` on a free port with a manual clock, so tests move time by hand.

## What it does not do

It never decides whether a write is correct. Your database's version check does, and the SDK has no way to skip it
(ADR 0003). It never preempts: when a lease is lost it tells you and stops renewing, and your code stops writing.
The wire format is in [docs/protocol.md](../../docs/protocol.md) and the behaviour every SDK shares is in
[docs/sdk-spec.md](../../docs/sdk-spec.md).
