---
type: decision
title: Offline reservations: a capped, extendable check-out that waiters can see
description: Accepted. A separate kind of hold for work done offline. It is replicated and saved like any write, has a server cap, a per-prefix total limit and visible remaining time, and never replaces the caller's version check.
timestamp: 2026-12-05
---

# 0012 — Offline reservations

## Status
Accepted and built in 0.3. Adds a second kind of hold next to the lease; does not change [0003](0003-report-not-gatekeep.md)
or [0011](0011-no-advisory-level.md). Touches [0002](0002-in-memory-state-raft-ha.md) (time after a full outage).

## Context
A lease is a liveness claim (rule 6): the holder renews, and a lapsed lease passes to the next waiter. That is right for
a person at a screen, and wrong for a person who edits on a train, an agent on a long task, or a laptop that closes for
a day. Today the answer is "offline work is not supported" ([integrate.md](../integrate.md)): keep a local draft and the
base version, then take the key through the queue and let the version check decide.

Some teams want a check-out: the record is reserved while the person is away, the others see that, and the owner can
come back, work, go offline again and come back. How long they will take is not known in advance.

## Decision
Add a **reservation**: a hold that is not kept alive by heartbeats. It is in the same record state and the same queue as
a lease, and it is shown differently.

- **Who may reserve.** The app decides which of its users may work offline. Dibs gets a capability per secret
  (`reserve`, `break`); without it the call is refused. Dibs never decides roles.
- **Time.** A reservation has `reserved_until`, set when it is granted and capped by the server. The holder can
  **extend** it when they reconnect (again up to the cap from that moment), and can **release** it. Anyone with the
  `break` capability can end it.
- **Total limit per prefix.** `set_policy(prefix, reserve_max_total_ms=...)` limits the time from the first grant,
  however often it is extended. At the limit the reservation ends and the queue moves on. Without a policy the server
  default applies; there is no unlimited setting, so a reservation can never become a permanent lock.
- **Waiters.** They queue behind it as they do behind a lease (no `423 reserved` shortcut). `observe` and `queue` show
  the reservation: holder, `kind: reserved`, reason "offline editing", and the time left as a **duration**, not a date, so
  a front end needs no clock agreement with the server.
- **Durability.** A reservation is a replicated write, saved to `--data` on each node like every other write. There is no
  separate async store: it would add a window where a reservation is lost, and a second source of truth. `reserve` is
  refused on a server without `--data`, and on a cluster it needs a quorum like any write. A cluster restarted from its
  data directories gets its reservations back.
- **Time across a full outage.** Reservation time only runs while a leader exists (0002: time never goes backwards and
  comes from the leader). After every node was down, the remaining time is what it was at the last saved state, so a
  power cut does not expire a reservation of someone who is working offline. A lease still lapses as before.
- **Correctness stays outside.** The version check on save is mandatory, as ever. A holder who comes back with an old
  base version gets the usual conflict; merging is the application's job.

## Alternatives rejected
- **A long lease.** Needs a renewal that offline work cannot give, and a cap that is long enough for offline work is
  long enough to block everyone after a crash.
- **An advisory marker** (a flag the app reads). It is a soft lock with no queue semantics, close to what 0011 rejects.
- **A reservation with no total limit.** Easy to forget, and a record held for months by an absent person is the failure
  Dibs exists to avoid.
- **A separate async store for long reservations.** See Durability.
- **`423 reserved` and no queue.** Hides the demand from the owner and from admins; the queue shows how many people wait.

## Consequences
- New protocol ops (`reserve`, `extend`, `break`), the `reserved` view in `observe` and `queue`, and a policy field.
  `docs/protocol.md` changes in the same commit as the code.
- The core stays pure (0001): remaining time is stored as a duration and decreases only on leader ticks.
- Every SDK gets the three calls, and `integrate.md` replaces "offline work is not supported" with this.
- Decided when built: the same actor may extend or release from another device (the token plus the actor id on the record
  is the proof; the exposed HTTP API checks both). A reservation cannot be delegated (`reserved`), so a human cannot hand
  one to an agent; the agent reserves with its own secret and `+reserve`.
- `break` is not served over the exposed HTTP API; it is an administrator call (CLI or SDK).
- Needs tests in `src/tests.rs` for the cap, the total limit, a restart and the queue view, and a `dibs-bench` run.
