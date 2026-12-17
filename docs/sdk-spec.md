# SDK specification (.NET and Java first)

Every SDK has the same shape. App code learns two calls, `hold` and
`observe`. Everything else is for SDK internals or advanced cases. The
contract is the conformance suite ([testing.md](testing.md)). If prose and
fixtures disagree, the fixtures win, and the prose gets fixed.

## Client

- One TCP connection per client, multiplexed: requests carry `id`, and
  replies and events are read by one reader loop. `TCP_NODELAY` on.
- `endpoints`: list of `host:port`. On `not_leader`, follow the hint (the target;
  today only the Python SDK and the CLI do, the others rotate endpoints on a failed connection). On connection loss, reconnect with jittered backoff.
- **Claims survive reconnects.** They are server state, not connection
  state. After reconnecting, the client renews its live leases and
  re-`watch`es every subscription with `since = last seen seq`.
- **Secret and TLS** (see [security.md](security.md)). Every SDK takes a secret and a TLS setting, and falls back to
  `$DIBS_SECRET` and `$DIBS_TLS_CA` (a CA file; setting it turns TLS on). With a secret, `{"op":"auth","token":SECRET}`
  is the first request on *every* connection, including reconnects and observers' own connections, and a refusal
  is raised as the server's error (`unauthorized`), not retried as if the server were down. With TLS the host name
  is checked against the certificate. `$DIBS_TOKEN` is not used for this: `dibs acquire --hold` sets it to the
  fencing token for its child.
- **Limits** (see [protocol.md](protocol.md) "Limits"). A `rate_limited` reply means the request was not run: wait
  `retry_after_ms` (clamped to 10 ms–2 s, plus up to 25 % jitter) and send it again, as long as that fits the request's
  deadline; otherwise raise the protocol error. A connection closed after an id-less `too_many_connections` line is a
  full server, not a dead one: report it as such, and do not dial again for 0.1 s, doubling to 5 s, each wait jittered
  (0.5–1x); a request that works resets the count. A TLS client sees only the close, and a client that sent its secret may
  lose the line to a connection reset, so both fall back to ordinary reconnect backoff.
- While disconnected beyond the lease window, the client fails closed:
  new `hold`s throw `DibsUnavailable`, and reads keep working (design rule 10).

## `hold(key, options, body)`

1. `acquire`. If queued, wait for `granted` (honour cancellation and a
   `waitTimeout`). On cancel send `leave` at once and raise a distinct error, so a caller that hung up never holds the key. Report queue position through an optional callback.
2. On grant, `renew` immediately (the ack, rule 5), then auto-renew every
   `window / 3`.
3. Run `body(lease)`. `lease` exposes `token` (usable as a fencing token),
   `key` and a cancellation signal that fires if the lease is lost (expired
   or ended). Dibs never preempts, so the body decides what to do; normally
   it stops before writing.
4. In `finally`: `release` with the `change {version, fields}` the body
   reported, and an idempotency key (generated if not supplied).

Options: `window`, `class` (`short`/`long`), `intent` (field names),
`waitTimeout`, `actor` (defaults from the client).

With the queue off (`queue: false`, the default of the one-line guards), step 1 never waits: a `busy` answer raises `Busy`,
and so does a `queued` answer, which means the same actor already waits in line for the key (rule 1 returns that claim).
The SDK does not leave that claim, since it is not the call's own.

## `holdAll(keys, options)` and `guardAll(keys, body)`

Several keys for one task, all or nothing. A server with `acquire_many` (ADR 0014) takes the set in one step; for any other
server the client takes the keys one by one. Both paths give the same result to the caller:

1. Refuse an empty list and more than 32 keys. Ignore the `queue` option: a set is never queued (waiting for several keys
   can deadlock), so every `acquire` below sends `wait: false`.
2. Sort (by UTF-16 code unit, the same order in every SDK) and de-duplicate the keys. Keys the client already holds (granted,
   not lost) are reused. A claim that still waits in line is not a hold.
3. Read the other keys once with `status_many` and note those the same actor already owns (another client or process of the
   same actor id; rule 1 gives back the existing token, so the call "takes" a hold it did not create). Call these *borrowed*.
4. Ask the server for the rest with one `acquire_many` (`keys`, `actor`, `window_ms`, `class`, `urgency`, `intent`). Reply
   `owners`: make one lease per entry and ack each with `renew`, as in `hold`; go to step 6. Reply `busy_many`: take
   nothing, raise `BusyAll` with the blockers in key order (step 5 needs no undo and no `status_many`). Reply `error` with
   `bad_request` (an older server, `--disable-acquire-many`, or a cluster still being upgraded): remember it for 30 s, so
   the next calls skip the op, and take the keys one by one as below. Any other error is raised. If an ack fails, undo as
   in step 5.
4b. Fallback: `acquire` each other key in sorted order with `wait: false` (the full `hold` steps, so each one is acked). A `queued`
   answer to a `wait: false` acquire means the same actor already waits in line: raise `Busy`, and do not leave that claim.
5. On the first busy key: release what this call *took*, newest first (ignore errors, an unreleased key lapses with its
   window), `detach` the borrowed ones (stop this client's heartbeat, release nothing), read the keys after it with
   `status_many`, and raise one `BusyAll` error that lists every blocked key with its owner, rest of lease and queue depth
   (as `Busy` entries, in key order). On any other error undo the same way and re-raise.
6. Return the leases in sorted key order. `guardAll` (or a `body` form) undoes the same way in `finally`: it releases what
   this call took and never what the caller already held.

One key or several, by SDK (`guardAll` and the body forms release what the call took, like `guard`):

| | one key | several keys |
|---|---|---|
| TypeScript | `client.hold(key, opts)` | `client.holdAll(keys, opts)` |
| Python | `client.hold(key, **kw)`, `client.guard(key)` | `client.hold_all(keys, **kw)`, `client.guard_all(keys)` |
| Java | `dibs.hold(key)`, `dibs.guard(key, body)` | `dibs.holdAll(keys)`, `dibs.guardAll(keys, body)` |
| .NET | `HoldAsync(key, options)` | `HoldAllAsync(keys, options)` |
| Waits in line | yes (`queue` option, default on for `hold`) | never; `queue` and `waitTimeout` are ignored |
| Result | one lease | leases in sorted key order, one per key (a key the client already held comes back as the same lease) |
| Busy | `Busy{key, owner, expires_in_ms, queue_depth}` | `BusyAll{blocked: Busy[]}`, every blocker in key order |

Options for a set are the ones of `hold` that apply to every key: `window`, `class`, `urgency`, `intent`, `actor`.
Each lease keeps its own heartbeat, token (a fencing token per key) and release.

Known limit: which keys are "borrowed" is read just before the call. If the same actor changes a key's hold through
another client in that gap, the SDK can misjudge it, and an undo may then release a hold it did not create or keep one it
did. The reply does not say which tokens are new; a flag for that would be a protocol change (see the roadmap).

The call only gives back what it created. Leases it returns are the caller's: closing one releases that key, also a borrowed
one, so close only what you meant to give up.

The fallback is not atomic: others may see part of the set for a moment, and a client that dies half way leaves keys held
until their window ends. With `acquire_many` the set is one step on the server (the acks that follow are not). Each key is
its own lease either way, so one lost key does not end the others.

## `observe(key, fields?, handler)`

Viewer claim (`observe` op), auto-renewed. The handler gets `changed`,
`granted`, `ended`, `queue_changed`, `viewer_joined` and `viewer_left`.
Tracks `seq` and resumes after reconnect. On `gap` it calls
`handler.onGap()`, and the app re-reads from its DB. Disposing the
subscription sends `leave`.

Implementation notes (.NET):

- Queue positions are 1-based, as on the wire (`1` = next in line). `onQueued`
  is called again when `queue_changed` moves the claim.
- `lease.Lost` also fires when the connection has been down for a full lease
  window (the server has expired the lease by then). A shorter outage is
  invisible: leases are renewed first thing after the reconnect.
- Queued claims are renewed by the same timer, and re-renewed after a
  reconnect, so a `granted` event missed during an outage is recovered from
  the `owner` reply.
- `observe` takes a baseline `seq` with `watch since=<huge>` (the server
  answers `gap{seq: head}`; the SDK swallows that first gap). Dedupe is by
  `seq <= last`, and `changed` is also field-filtered client-side because
  `watch` turns off the server-side filter.
- The body's `Report` is sent on release even if the body threw.

## Other calls

`status(key)`, `statusMany(keys)`, `outcome(idempotencyKey)`, `delegate`,
and `watch` (anonymous, without presence).

`poll(keys, last)` is `statusMany` plus a fingerprint per record, so a page that polls gets only what changed. The
fingerprint is the same text in every SDK: `o<owner token>|s<delegator token>|q<queue tokens>|v<version>|w<viewer tokens>`
(`-` for none), without the lease clocks, so a renewal is not a change. It returns `changed` (key to record, or null
when the key went idle) and `state` (key to fingerprint, idle keys left out) to pass back as `last`. No server support.

**Offline reservations** (ADR 0012). `lease.reserve(duration)` turns a held lease into a reservation and stops that lease's
heartbeat and release (closing it keeps the reservation); it returns `{key, token, expiresAt}`. The caller stores `key` and
`token`, and later calls `extend(key, token, duration)` and `release(key, token)` from any device of the same actor. `break` is
an administrator call. `reservation(key)` returns the reservation with `firstAt` and the time left (`remaining`, from the
server clock), or nothing when the key is free or held by a plain lease. A duration of zero or less is refused before it is
sent. `setPolicy` takes `reserveMaxTotal`. Over HTTP they are part of the exposed API (below), so they exist only when it is switched on. `break` and `requests` are deliberately not served over HTTP: they are administrator actions, so use the CLI or the SDK call.

**Detach and renew.** `lease.detach()` stops that lease's heartbeat and returns its `token`; closing the lease afterwards does
nothing. The hold stays on Dibs until its window ends, so the caller keeps it alive with `renew(key, token)` (about every third
of the window, from any process of the same actor) and ends it with `release(key, token)`. It is the stateless form of a plain
lease: store `key` and `token` (for example in your own database) and any instance can serve the heartbeat after a restart.
`renew` takes no window, the server keeps the one asked for at acquire, and returns the new end (server epoch ms). Anything that
is not a hold (a queued claim, a viewer, a dead token) is an error: `unknown_token` or `not_owner`. Unlike `reserve` it needs
no `--data` and no capability, and the window is not extended past what a lease gets.

**Request for turn** (ADR 0013). A waiter calls `requestTurn(key, token, reason?, need?)` with its own token from `queue(key)`; `by` names who asks (a human may ask for an agent). The owner accepts with `lease.delegate` or calls `declineTurn(key, token, to, note?)`. `requests(prefix?)` lists the open ones for an administrator (`+break`) as `{key, token, waiter, request{actor, reason, need, at, expiresAt}, owner?, reservedLeft?}`. `break(key, then)` now ends a plain lease as well as a reservation and serves `then` next. Durations follow each SDK's usual unit (TypeScript ms, Python seconds, Java `Duration`, .NET `TimeSpan`). Over HTTP the exposed API serves only the two waiter and owner calls, `POST /request-turn` and `POST /leases/{id}/decline`.

`retryConflicts(fn, attempts, baseMs, capMs)` handles the caller's
version-check failures. It uses full-jitter backoff and checks `outcome()`
before retrying a write whose ack was lost.

Built so far (TypeScript `retryConflicts`, Python `retry_conflicts`, Java `Dibs.retryConflicts`): it retries only
errors the caller raises as `DibsConflict` (their own version check failed), with full-jitter backoff, and never
retries `DibsUnavailable` on its own. After a lost ack the caller asks `outcome(lease.idempotencyKey)` first,
because the write may have applied. An automatic `outcome()` check inside the helper is not built yet.

## Coverage: every protocol op in every SDK

Each op in [protocol.md](protocol.md) has one call per SDK, so nothing needs a raw socket. `renew`, `leave`, `watch`,
`unwatch` and `auth` are not calls of their own: the SDK sends them for you (lease renewal, ending a viewer claim,
resuming an observation, the secret on every connection).

| Protocol op | TypeScript | Python | Java | .NET |
|---|---|---|---|---|
| `acquire` + `renew` + `release` | `hold` / `Lease` | `hold` / `Lease` | `hold` / `Lease` | `HoldAsync` / `Lease` |
| `observe` + `watch` + `leave` | `observe` | `observe` | `observe` | `ObserveAsync` |
| `status` | `status` | `status` | `status` | `StatusAsync` |
| `status` (queue in promotion order) | `queue` | `queue` | `queue` | `QueueAsync` |
| `status_many` | `statusMany` | `status_many` | `statusMany` | `StatusManyAsync` |
| `status_many` + fingerprint | `poll` | `poll` | `poll` | `PollAsync` |
| `reprioritize` | `reprioritize` | `reprioritize` | `reprioritize` | `ReprioritizeAsync` |
| `set_policy` | `setPolicy` | `set_policy` | `setPolicy` | `SetPolicyAsync` |
| `delegate` | `lease.delegate` | `lease.delegate` | `lease.delegate` | `lease.DelegateAsync` |
| `reserve` | `lease.reserve` | `lease.reserve` | `lease.reserve` | `lease.ReserveAsync` |
| `detach` | `lease.detach` | `lease.detach` | `lease.detach` | `lease.DetachAsync` |
| `renew` from a stored token | `renew(key, token)` | `renew(key, token)` | `renew(key, token)` | `RenewAsync(key, token)` |
| `extend` | `extend` | `extend` | `extend` | `ExtendAsync` |
| `release` from a stored token | `release(key, token)` | `release(key, token)` | `release(key, token)` | `ReleaseAsync(key, token)` |
| `break` (`then` names who goes next) | `break(key, then?)` | `break_(key, then=None)` | `breakHold(key, then)` (`breakReservation(key)` kept) | `BreakAsync(key, then)` |
| `request_turn` | `requestTurn(key, token, {reason, needMs, by})` | `request_turn(key, token, reason, need, by)` | `requestTurn(key, token, reason, need[, by])` | `RequestTurnAsync(key, token, reason, need, by)` |
| `decline_turn` | `declineTurn(key, token, to, note?)` | `decline_turn(key, token, to, note)` | `declineTurn(key, token, to, note)` | `DeclineTurnAsync(key, token, to, note)` |
| `requests` | `requests(prefix?)` | `requests(prefix)` | `requests(prefix)` | `RequestsAsync(prefix)` |
| `status` (the reservation and time left) | `reservation` | `reservation` | `reservation` | `ReservationAsync` |
| `outcome` | `outcome` | `outcome` | `outcome` | `OutcomeAsync` |
| `ping` | `ping` | `ping` | `ping` | `PingAsync` |
| `advance` (test server only) | `advanceClock` | `advance_clock` | `advanceClock` | `AdvanceClockAsync` |

The exposed API below is the same set over HTTP, in all four SDKs, except `break`, `requests` and `advance`.

## Exposed API (optional, off by default)

A web adapter can serve the whole client over HTTP, so a page, an agent or a script talks to your backend and never to
Dibs. Setting `dibs.expose` (or the SDK's equivalent) to `off` (default), `read` or `all`, and `dibs.path` (default
`/dibs`). Your own authentication sits in front; the actor is the authenticated user or `X-Dibs-Actor`, and
`X-Dibs-Actor-Kind` (default `human`) says what it is. Anything not listed below passes through to your app.

| Mode | Route | Does |
|---|---|---|
| read | `GET /ping` | `ping()` |
| read | `GET /status?key=` | `{record}` |
| read | `GET /status-many?key=&key=` | `{records}` |
| read | `GET /queue?key=` | `{queue}` |
| read | `GET /outcome?idempotency_key=` | `{outcome}` |
| read | `POST /poll` `{keys, last}` | `{changed, state}` |
| read | `GET /observe?key=&fields=` | the subscription, as server-sent events (below) |
| all | `POST /hold` `{key, queue?, window_ms?, wait_timeout_ms?, urgency?, short_work?, intent?}` | `{lease, token, idempotency_key}` |
| all | `POST /leases/{id}/heartbeat` | `{ok, lost, reason}` (a heartbeat is one protocol `renew`) |
| all | `POST /leases/{id}/report` `{version, fields}` | sent with the release |
| all | `POST /leases/{id}/delegate` `{to}` | |
| all | `POST /leases/{id}/decline` `{to, note?}` | the owner's lease declines the request of the waiter with token `to` |
| all | `POST /leases/{id}/reserve` `{duration_ms}` | `{key, token, expires_at}`; the lease is gone from the adapter, the reservation stays on Dibs |
| read | `GET /reservation?key=` | `{reservation: {key, token, expires_at, first_at, remaining_ms} \| null}` |
| all | `POST /reservations/extend` `{key, token, duration_ms}` | `{key, token, expires_at}` |
| all | `POST /reservations/release` `{key, token, version?, fields?}` | `{released}` |
| all | `DELETE /leases/{id}` | release |
| all | `POST /reprioritize` `{key, token, urgency}` | |
| all | `POST /request-turn` `{key, token, reason?, need_ms?}` | a waiter (token from `GET /queue`) asks the owner for a turn; the caller's actor is who asks |
| all | `PUT /policy` `{prefix, cutin_cap_ms?, age_to_high_ms?, reserve_max_total_ms?}`, `DELETE /policy?prefix=` | |

A lease taken over HTTP lives in the adapter; the adapter renews it with Dibs, and releases it when the caller stops
sending heartbeats for `leaseTtl` (default 30 s) or the lease is lost. Only the actor that took it may use it. The
caller's version check stays mandatory: a lease is a place in line, never a proof.

Errors: `423 locked` (with `owner`, `expires_in_ms`, `queue_depth`, `Retry-After`) · `423 wait_timeout` ·
`503 dibs_unavailable` (fail closed) · `400 bad_request` or `bad_actor_kind` · `403 not_exposed` (a write in `read`
mode) or `not_your_lease` · `404 unknown_lease` · `409 <server code>`.

`observe` events (same names as the TypeScript `serveLive`): `hello` (`{record, queue}`, once), `queue`, `presence`,
`owner` (`{owner: id | null}`, only when it changes; read from `status` after each event and every 2 s, because taking
a free key sends observers no event), `changed`, `reload` (changes were missed: re-read).

## Errors

`DibsUnavailableException` (fail closed) · `DibsWaitTimeoutException` ·
`DibsLeaseLostException` (raised by `release` only if the caller asks for
strict mode) · `DibsProtocolException(code)` for server error codes.

## .NET

- `net8.0`. Only `System.Text.Json` and `System.IO.Pipelines` from the BCL;
  no other dependencies.
- `await using var lease = await dibs.HoldAsync(key, opts, ct);`, or the
  callback form `await dibs.HoldAsync(key, opts, async lease => {...}, ct)`.
  `lease.Lost` is a `CancellationToken`.
- `services.AddDibs(o => o.Endpoints = ...)`, `IDibsClient`, `IDibsKeyResolver`.
- Package `Dibs.EntityFrameworkCore`: a `SaveChangesInterceptor` that bumps
  the root's concurrency token when any `[DibsRoot]` child changes, plus
  `[DibsScope]`/`[DibsRoot]`/`[DibsExempt]` and the key resolver.
- Package `Dibs.Testing`: `DibsTestServer` (see testing.md).

## Java

- Java 11 baseline (the client compiles with `--release 11`; CI builds it on 17), and it works well on 21 virtual
  threads. No dependencies: it carries its own small JSON reader.
- `try (Lease lease = dibs.hold(key, opts)) { ... }` (`AutoCloseable`),
  plus `holdAsync` returning `CompletableFuture<Lease>`.
  `lease.lost()` returns a `CompletableFuture<Void>`.
- Module `dibs-jpa`: `@DibsScope`/`@DibsRoot`/`@DibsExempt`, key resolver,
  and a Hibernate event listener that applies
  `LockModeType.OPTIMISTIC_FORCE_INCREMENT` to the root when a child changes.
- Module `dibs-spring-boot-starter`: auto-config plus a `@Held`
  method annotation.
- `DibsTestServer` (class `dev.dibs.DibsTestServer`; the `dibs-junit` module is the JUnit 5 extension).

## Done when (per SDK)

- The conformance suite passes against `dibsd --dev --manual-clock`.
- A sample CRUD app (EF Core, Spring Data JPA) uses `hold` + `observe`, and
  its integration test runs on Linux and Windows CI.
