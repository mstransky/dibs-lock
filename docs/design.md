# Design

## Goals

1. **Never silently lose a human's in-progress work.**
2. **Don't block an actor that doesn't need to wait.**
3. **Report, don't gatekeep** — each actor decides how to react to a key's state.
4. **Keep integrity in the caller's write path** — optimistic version check stays mandatory.
5. **Stay auditable** — every grant, expiry, skip and delegation is an event.
6. **Fast and light** — in-memory, one round trip per operation, sub-millisecond on a LAN.
7. **Highly available** — no single node failure loses ownership state (milestone 3).

## Two tiers

| Tier | Where | Guarantee |
|---|---|---|
| Version check (`WHERE id=? AND row_version=?`, ETag/`If-Match`) | every write path, in the caller | **correctness** — a stale write fails, never overwrites |
| Dibs ownership + queue | interactive paths first, everything else best-effort | **ordering / UX** — who goes next, who is told |

An actor that skips Dibs only risks its own retry; it can't corrupt data,
because the version check still rejects it.

## Model

- **Key** — opaque string naming the unit of concurrency, normally a business
  aggregate root (`"title/42"`). Dibs never looks inside it.
- **Actor** — `{id, kind, principal?}`. `kind ∈ human | assisted | autonomous | code`.
  `principal` = the accountable party an agent acts for. Kind is reported, never
  used to rank.
- **Claim** — an owner or waiter, identified by a **token** (globally
  monotonic, also usable as a fencing token).
- **Window** — per-claim lease/ack window. Non-human actors: a static value per
  operation type. Humans: *comm-time* — how long to wait for them to answer
  before treating them as away. Configure per data type, not globally.
- **Work class** — `short | long`. Declared by the actor.
- **Urgency** — `normal | high`. Declared at `acquire` or changed by anyone with
  `reprioritize` (audited). A `normal` waiter ages into `high` after
  `age_to_high_ms`. Orders waiters ahead of work class. Per-prefix policy can
  override the cut-in cap and the aging time ([ADR 0006](decisions/0006-urgency-and-aging.md)).

## Rules

1. **Acquire** a free key → owner, lease `now + window`. Otherwise → queued (FIFO).
   Re-acquire by the same actor id returns the same token (safe to retry).
2. **Renew** extends the lease. It is also the **ack** after a grant.
3. **Release** ends ownership. It may carry a `change` (new version + fields)
   and an `idempotency_key`. Both are recorded *even if the lease already
   lapsed* — the write happened. Release is idempotent.
4. **Promotion** on release/expiry: the highest *effective* urgency goes first.
   Within that level the first `short` waiter cuts in, unless cut-in owners
   have already held the key for `cutin_cap_ms` since the FIFO head last had
   its turn; then strict FIFO. The budget resets when the head is served; an
   urgent jump neither spends nor resets it. Cut-in and urgent jumps only happen
   on release — **no mid-session preemption**, so a fast actor can't keep
   stealing the key.
5. **Grant needs an ack** within the granted actor's window, or it is skipped
   (`not_acked`) and the next waiter is granted. Covers dead waiters.
6. **Lapsed lease** (no renew) → `expired`, next waiter granted. Covers away
   humans and crashed actors identically. The away human's client keeps the
   draft locally; on return it re-acquires through the same FIFO queue and
   reconciles against the `changed` events it missed (rule 8). Work that really must outlast a lease uses the opt-in
   **offline reservation** ([ADR 0012](decisions/0012-offline-reservations.md)): no renew, a server cap and a total limit,
   visible to waiters; it ends by release, extension running out, or `break`. An administrator's `break` (any lease or
   reservation, optionally naming who goes next) is the one exception to "no mid-session preemption"; Dibs never breaks
   on its own ([ADR 0013](decisions/0013-request-for-turn.md)).
7. **Delegate** — the owner hands the key to a specific waiter; the delegator
   is suspended (does not expire) and gets the key back (`reverted`) when the
   delegate releases or expires. Also serves as "let this agent go first", and as the owner's *accept* of a waiter's
   request for a turn (`request_turn`, ADR 0013); `decline_turn` is the answer no.
8. **Subscriptions** — acquiring (owner or waiter) subscribes the connection to
   the key. Observers use `watch` or `observe` (rule 12). Events: `granted`,
   `reverted`, `ended`, `reserved`, `changed`, `queue_changed`, `reprioritized`, `turn_requested`, `turn_declined`,
   `viewer_joined`, `viewer_left`. Every event has a per-key monotonic `seq`. The
   engine keeps a bounded, TTL-limited log of recent `changed` events per key
   (surviving the key going idle), so `watch` with `since` replays what a
   reconnecting subscriber missed, or answers `gap` when the log no longer
   reaches back that far and the client must re-read its data.
9. **Idempotency outcome** — `outcome(idempotency_key)` answers "did my write
   already win?" after a lost ack. Pull is authoritative; push is a courtesy.
10. **Fail closed** — if Dibs is unreachable, SDKs refuse new *governed writes*
    and keep reads working. HA is what makes this acceptable. An integration
    may opt chosen actors out of the refusal, counted and visible
    ([ADR 0009](decisions/0009-fail-open-per-actor.md)); the default stays refuse.
11. **Lazy state** — a key exists in Dibs only while someone holds or waits on
    it (or is observed, rule 12). Nothing to pre-seed or migrate.
12. **Observers** — `observe` records read presence as a *viewer* claim: a token
    and a lease, renewed with `renew`, ended with `leave`, expired like an owner.
    Viewers never queue, block or get promoted and do not count toward
    `max_queue`; ownership behaves exactly as if they were absent, and a key
    with only viewers can be acquired immediately. A record holding only viewers
    is kept so `status` can list them, but it is not "held". Joins and leaves
    are events (`viewer_joined`, `viewer_left`). A viewer may declare `fields`
    of interest; the core only reports them and the server filters `changed`
    delivery (empty = everything).

## Write path recipe

```
id      = mint id                        # creates: mint before persist
claim   = dibs.acquire(key, actor, window, class)   # wait for grant if queued
loop    bounded attempts, full-jitter backoff:
          ok = db.update(... WHERE id=? AND row_version=?)   # caller's check
          if ok: break
dibs.release(key, token, change={version, fields}, idempotency_key)
```

ORMs don't bump the root version when only a child row changes (Hibernate
needs `OPTIMISTIC_FORCE_INCREMENT`; EF Core needs it done explicitly). SDK
helpers must do it for the caller.

## Durability and HA

- Milestone 1: memory + periodic atomic snapshot. A crash loses at most one
  snapshot interval; actors re-acquire (rule 6 covers it).
- Milestone 3: Raft (openraft). Every `Command` is a log entry; the leader
  stamps `now` into the entry, so all replicas apply identical time; `Tick` is
  proposed by the leader. Log + snapshots on local disk. Reads (`status`)
  served by the leader (linearizable) or any follower (stale-ok flag).
  3 nodes tolerate 1 failure; 5 tolerate 2.

## Non-goals

Deciding whether a write is valid · storing record data · field-level merge ·
cross-key transactions · deduplicating creates of the same real-world entity.
