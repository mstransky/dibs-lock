# Dibs for Python

Part of [Dibs](https://gitlab.com/mstransky/dibs-lock) · [Documentation](https://mstransky.gitlab.io/dibs-lock/) · [Changelog](https://gitlab.com/mstransky/dibs-lock/-/blob/main/CHANGELOG.md) · [Report an issue](https://gitlab.com/mstransky/dibs-lock/-/issues)

Standard library only, Python 3.9+. Two lines get you in:

```python
import dibs_lock as dibs
dibs.connect("127.0.0.1:7878")          # or set DIBS_ENDPOINT and call nothing
```

## Install

`pip install dibs-lock`, then `import dibs_lock`. Durations are seconds, as floats: `window=30`, `wait_timeout=120`. The exception is the `_ms` names (`set_policy(..., age_to_high_ms=...)`), which are milliseconds.

## Guard a function: one line

```python
@dibs.held("order/{order_id}")           # works on def and async def
def save_order(order_id, changes, expected_version):
    ...                                  # your write, with your own version check
```

The key is filled from the call's arguments. The caller waits in line if someone else has the
order, the hold is kept alive while the function runs, and it is released when it returns or raises.
Add a `lease` parameter to receive the lease (`lease.token` is a fencing token, `lease.lost` is a
`threading.Event` that is set if the hold ended, `lease.report(version)` tells Dibs what you committed).

## Guard a block

```python
with dibs.hold(f"order/{order_id}") as lease:
    version = save(order, expected_version)
    lease.report(version)

async with dibs.ahold(f"order/{order_id}"):     # asyncio
    ...
```

Options: `queue=False` (raise `DibsBusy` with the owner instead of waiting), `wait_timeout=5`
(raise `DibsWaitTimeout`), `window=30` (seconds a silent hold lasts), `short=True`, `on_queued=cb`,
`cancel=threading.Event()` (set it to leave the line at once; raises `DibsCancelled`; `ahold` sets it when the task is cancelled).

## Guard routes: one rule each (ASGI and WSGI)

```python
from dibs_lock.web import DibsASGI, DibsWSGI

rules = [("PUT", "/notes/{id}", "note/{id}"), ("DELETE", "/notes/{id}", "note/{id}")]
app = DibsASGI(app, rules)               # FastAPI, Starlette, any ASGI app
app = DibsWSGI(app, rules)               # Flask, Django, any WSGI app
```

A rule is `(method, path pattern, key template)`; `{name}` matches one path segment and is filled into the key.
Other routes and methods pass through. The hold lasts until the response is sent. If another actor holds the record
the caller gets `423` with the owner and `Retry-After` (pass `queue=True` to wait in line; an ASGI caller that
hangs up leaves the line); if Dibs is down, `503` (fail closed). The actor is `X-Dibs-Actor` (or `REMOTE_USER` /
`scope["user"]`), the kind `X-Dibs-Actor-Kind` (`human`, `assisted`, `autonomous`, `code`; anything else is a `400`).
The lease is in `environ["dibs.lease"]` / `scope["dibs.lease"]` if the handler wants `lease.report(version)`.
Pass a `Client` as the third argument, or the default one from `dibs.connect(...)` is used.

## Watch a record (read presence)

<!-- docs:observe-py -->
```python
with dibs.observe(f"note/{note_id}", on_event, fields=["title"], on_gap=reload_from_database):
    ...   # on_event(e): e["event"] is changed, granted, ended, queue_changed, viewer_joined or viewer_left
```

A viewer never queues or blocks anyone. The claim is renewed for you; after a dropped connection it is
re-taken and the missed `changed` events are replayed (each event once, by `seq`). `on_event` runs on its
own thread, so keep it short. `close()` leaves.

## Who is next, and promoting a waiter

<!-- docs:urgency-py -->
```python
lease = dibs.hold("note/1", urgency="high")    # goes ahead of normal waiters (a normal waiter also ages to high)
```

<!-- docs:queue-py -->
```python
dibs.queue("note/1")                   # [{token, actor, urgency, effective, why: "urgent"|"aged"|"cut_in"|"fifo"}, ...] in promotion order
dibs.reprioritize("note/1", token, "high")   # anyone may; only queued claims
```

## Let a waiter go first, and retry a failed version check

<!-- docs:delegate-py -->
```python
lease.delegate(token)            # hand the key to that waiter (token from queue()); it comes back to you when it releases

def save():
    with dibs.hold(key):
        note = load(id)                                # read afresh on every try
        if not save_if_version(note.version):
            raise dibs.DibsConflict("stale")           # your version check failed
dibs.retry_conflicts(save)                             # full-jitter backoff, 5 tries by default
```

## Tune the order for a group of keys

<!-- docs:policy-py -->
```python
dibs.set_policy("title/", age_to_high_ms=60_000, cutin_cap_ms=5_000)   # longest matching prefix wins
dibs.set_policy("title/", remove=True)
```

Per-prefix ordering policy (an operator action; check who may call it in your app). An aging time of 0 switches aging off.

## Poll for changes

A page that checks every second or two does not need a stream. `poll` asks for the records of a set of keys and
returns only those whose owner, queue, viewers or version differ from the last look; keep `state` and pass it back.
Lock the record yourself when the person starts typing (a `hold` with no queue; see the sidecar examples).

<!-- docs:poll-py -->
```python
r = client.poll(["note/1", "note/2"], last)      # last is {} the first time
last = r.state
for key, rec in r.changed.items():
    show(key, rec)                               # rec is None when it went idle
```

A record that went idle comes back as null/None. The first call, with no `last`, returns every record that is not idle. A lease renewal is not a change.

## Hold several keys

```python
with dibs.guard_all(["order/7", "customer/3", "stock/9"]) as leases:   # sorted, never waits, at most 32 keys
    ...                                                                # all held; the ones this call took are released after
```

If one key is busy, the call gives back what it took and raises `DibsBusyAll` (`e.blocked` lists every blocked key with its owner). On a server with `acquire_many` the set is taken in one step; otherwise one key at a time (not atomic). The `queue` option is ignored. A key you already hold, or the same actor holds on another connection, is never released by the call. `dibs.hold_all(keys)` returns the leases for you to close.

**Keep a lease across a restart.** `token = lease.detach()` stops the heartbeat and returns the token; from any process of the same actor, `dibs.renew(key, token)` is the heartbeat (it returns the new end) and `dibs.release(key, token)` ends it. Without a renew the lease ends with its window.

## Keep a key for offline work

```python
res = lease.reserve(8 * 3600)      # seconds; the heartbeat stops, others queue behind it
# store res.key and res.token with the draft; later, from any device of the same actor:
dibs.extend(res.key, res.token, 4 * 3600)
dibs.release(res.key, res.token, version=saved)
```

`dibs.reservation(key)` tells a waiter who is ahead of them (`remaining`). `dibs.break_(key, then=None)` is for administrators (`+break`; it ends a plain lease too, and `then` names who goes next); `reserve` and `extend` need `+reserve` when the server uses an auth file. Your save still checks the version. See [ADR 0012](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/decisions/0012-offline-reservations.md).

**Request for turn.** A waiter who needs the record sooner calls `dibs.request_turn(key, token, reason, need)` (its own token, from `queue`). The owner hears `turn_requested` and accepts with `lease.delegate(token)` or declines with `dibs.decline_turn(key, owner_token, waiter_token, note)`; silence lets it lapse. `dibs.requests(prefix)` lists open ones for administrators (`+break`). See [ADR 0013](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/decisions/0013-request-for-turn.md).


## See who has it

<!-- docs:status-py -->
```python
dibs.status("order/42")   # {"owner": {"actor": {"id": ...}}, "queue": [...]}, or None
```

## Let a page, an agent or a script use all of it over HTTP

Off by default. One option on the same middleware serves the client as a small HTTP API under `/dibs`:

```python
app = DibsASGI(app, rules, expose="read")   # status, queue, poll, live observe (server-sent events)
app = DibsWSGI(app, rules, expose="all")    # adds hold + heartbeat + release, reprioritize, request-turn, decline, policy
```

A lease taken over HTTP is renewed by your server and released when the caller stops sending heartbeats
(`lease_ttl`, 30 s) or the lease is lost. Only the actor that took it may use it. Put your own authentication in
front: Dibs does not check who may call these routes. Routes, bodies and events: `docs/sdk-spec.md`, "Exposed API".

## Who is calling

`dibs.connect(actor=dibs.Actor("nightly-sync", "code"))`. Kinds: `human`, `assisted` (an AI drafting
for a present person), `autonomous` (an AI on its own), `code` (jobs and integrations). Without an
actor the name comes from `$DIBS_ACTOR` (kind `$DIBS_ACTOR_KIND`, default `code`), else `<script>-<pid>`.

## Several nodes (a cluster)

Pass every node: `dibs.connect(["n1:7878", "n2:7878", "n3:7878"])`. This SDK follows a follower's `not_leader{leader}` hint and moves to the leader, so a write sent to a follower still lands. Holds, queues and tokens survive the loss of one node, and the client renews what it holds after the reconnect. If a write gets `DibsUnavailable`, Dibs may or may not have applied it: ask `outcome(idempotency_key)` before you retry. A new leader is normally ready in about 1.5 s.

## A server with a secret or TLS

```python
dibs.connect("db.internal:7878", token="...", tls="/etc/dibs/ca.pem")   # tls=True: system CAs; or an ssl.SSLContext
```

Without arguments the secret comes from `$DIBS_SECRET` and TLS from `$DIBS_TLS_CA` (a CA file). A wrong secret raises
`DibsProtocolError` (`unauthorized`). See [docs/security.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/security.md).

## Failure

If Dibs cannot be reached, `hold` raises `DibsUnavailable`: refuse the write (for HTTP, a 503) and keep
reads working. Dibs orders writers; it does not make a write correct, so keep your version check.

## Test

`cargo build -p dibsd`, then `python -m unittest discover -s tests`.

## Test your own code

```python
from dibs_lock.testing import DibsTestServer

with DibsTestServer() as server:          # a private in-memory dibsd on a free port
    client = server.client("alice")
```

The binary comes from `$DIBSD`, else `target/debug/dibsd` of a Dibs checkout above this file, else the PATH. Extra
flags are arguments (`DibsTestServer("--auth-file", path)`); `stop()` then `start()` is a restart that forgets state.

How this SDK works inside: [INSIDE.md](https://gitlab.com/mstransky/dibs-lock/-/blob/main/sdk/python/INSIDE.md).
