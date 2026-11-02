---
type: decision
title: Explicit urgency with aging, set by prefix policy
description: Waiters may declare or be given high urgency, which orders them ahead of cut-in and FIFO. Waiting normal-urgency claims age into high. Dibs executes this and judges nothing.
timestamp: 2026-11-02
---

# 0006 — Urgency and aging

## Status
Accepted. Amends [0003](0003-report-not-gatekeep.md).

## Context
Work class (`short`/`long`) plus FIFO cannot express "this waiter matters
more", whether the actor says so itself (an incident fix) or an operator says
so for it. The cut-in cap bounds how long `short` work delays the FIFO head,
but nothing lets a `long` waiter jump a queue, and nothing stops a
high-urgency stream from starving the rest.

## Decision
- **Urgency** is a second axis next to work class: `normal | high`, always on.
  Absent means `normal`. It is a small enum, not a free integer, so it cannot
  inflate. Widening to a bounded integer later is a compatible change.
- **Promotion order** on release/expiry: highest *effective* urgency first.
  Within that level, the first `short` waiter cuts in ahead of the level's head
  while the cut-in budget lasts; otherwise the level's head goes. Then FIFO.
  An urgent jump neither spends nor resets the cut-in budget; the budget resets
  when the overall FIFO head is served.
- **Aging:** a `normal` waiter that has waited `age_to_high_ms` counts as
  `high`. The clock starts at enqueue and is never reset by `reprioritize`. A
  waiter that is skipped (`not_acked`, `expired`) and re-acquires is a new
  claim with a new clock. `0` disables aging.
- **`reprioritize{key, token, urgency, actor}`** changes a *queued* claim. Anyone
  may send it. There is no authorisation in Dibs: the version check protects
  data, and a wrong reorder costs only a queue position (ADR 0003).
  Every change is a `reprioritized` event carrying the requesting actor and the
  from/to values. A no-op change emits nothing. Owner, suspended delegator and
  viewers get `not_queued`.
- **`acquire` is a pure retry** for an actor that already waits: the urgency it
  carries is ignored.
- **Delegation is unchanged.** It ignores queue order, the delegator returns on
  revert, and there is no mid-session preemption.
- **Actor kind is still never ranked** by the engine. If an operator wants
  humans first, that is configuration that sets urgency, not engine logic.
- **Policy table.** Key-prefix → `{cutin_cap_ms?, age_to_high_ms?}`, longest
  prefix wins, unset fields fall back to the global `Config` (not to a shorter
  prefix). This is the one place Dibs looks at a key's text, and only to match
  a configured prefix; it still knows nothing about the caller's data model.
  The table is part of the engine state, changed by the replicated `set_policy`
  command and included in snapshots, so every Raft node orders identically.
  `dibsd --policy FILE` proposes the differences at boot.
- **Visibility.** `status` returns the projected order with, per waiter,
  `urgency`, `effective` and `why` (`urgent | aged | cut_in | fifo`). `granted`
  carries `why`. `queue_changed` carries the full ordered queue, and
  `bypassed_by{token, why, over[]}` when someone was moved ahead of others
  (arrival, reprioritize, the moment of aging, a policy change re-sends the
  queue without it).

## Consequences
- ADR 0003's line "Priority comes from work class and FIFO order only" becomes
  "from work class, explicit urgency and FIFO order".
- `Command` gains `reprioritize` and `set_policy`; `Acquire` gains `urgency`.
  New fields default, so old snapshots and clients keep working.
- A `normal` waiter behind a stream of `high` waiters is served after at most
  `age_to_high_ms`, then competes in the `high` level by arrival order.
- A policy change is applied at the next promotion and never reorders history.
  It is audited by the `queue_changed` it sends to affected keys, not by a
  per-policy event (events are per key).
