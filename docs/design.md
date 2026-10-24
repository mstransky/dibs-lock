# Design

## Goals

1. **Never silently lose a human's in-progress work.**
2. **Don't block an actor that doesn't need to wait.**
3. **Report, don't gatekeep** — each actor decides how to react to a key's state.
4. **Keep integrity in the caller's write path** — optimistic version check stays mandatory.
5. **Stay auditable** — every grant, expiry, skip and delegation is an event.
6. **Fast and light** — in-memory, one round trip per operation, sub-millisecond on a LAN.
7. **Highly available** — no single node failure loses ownership state (milestone 2).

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

## Rules

1. **Acquire** a free key → owner, lease `now + window`. Otherwise → queued (FIFO).
   Re-acquire by the same actor id returns the same token (safe to retry).
2. **Renew** extends the lease. It is also the **ack** after a grant.
3. **Release** ends ownership. It may carry a `change` (new version + fields)
   and an `idempotency_key`. Both are recorded *even if the lease already
   lapsed* — the write happened. Release is idempotent.
4. **Promotion** on release/expiry: the first `short` waiter cuts in, unless
   cut-in owners have already held the key for `cutin_cap_ms` since the FIFO
   head last had its turn; then strict FIFO. The budget resets when the head
   is served. Cut-in only happens on release — **no mid-session preemption**,
   so a fast actor can't keep stealing the key.
5. **Grant needs an ack** within the granted actor's window, or it is skipped
   (`not_acked`) and the next waiter is granted. Covers dead waiters.
6. **Lapsed lease** (no renew) → `expired`, next waiter granted. Covers away
   humans and crashed actors identically. The away human's client keeps the
   draft locally; on return it re-acquires through the same FIFO queue and
   reconciles against the `changed` events it missed.
7. **Delegate** — the owner hands the key to a specific waiter; the delegator
   is suspended (does not expire) and gets the key back (`reverted`) when the
   delegate releases or expires. Also serves as "let this agent go first".
8. **Subscriptions** — acquiring (owner or waiter) subscribes the connection to
   the key. Observers use `watch`. Events: `granted`, `reverted`, `ended`,
   `changed`, `queue_changed`.
9. **Idempotency outcome** — `outcome(idempotency_key)` answers "did my write
   already win?" after a lost ack. Pull is authoritative; push is a courtesy.
10. **Fail closed** — if Dibs is unreachable, SDKs refuse new *governed writes*
    and keep reads working. HA is what makes this acceptable.
11. **Lazy state** — a key exists in Dibs only while someone holds or waits on
    it. Nothing to pre-seed or migrate.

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
- Milestone 2: Raft (openraft). Every `Command` is a log entry; the leader
  stamps `now` into the entry, so all replicas apply identical time; `Tick` is
  proposed by the leader. Log + snapshots on local disk. Reads (`status`)
  served by the leader (linearizable) or any follower (stale-ok flag).
  3 nodes tolerate 1 failure; 5 tolerate 2.

## Non-goals

Deciding whether a write is valid · storing record data · field-level merge ·
cross-key transactions · deduplicating creates of the same real-world entity.
