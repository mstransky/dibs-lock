---
type: decision
title: A long queue tells only the waiters inside the cut
description: When a queue is longer than --event-queue-max (default 20), queue_changed goes to the waiters inside the cut and to those who just left it. The rest ask status.
timestamp: 2026-11-28
---

# 0010 — A long queue tells only the waiters inside the cut

## Status
Accepted.

## Context
Every hand-off sent `queue_changed` to every waiter, so one hot key with N waiters cost O(N) sends per hand-off.
Cutting the `queue` list (`--event-queue-max`) shrank each message but not the number of messages: 200 clients on
one key managed 79 cycles/s.

## Decision
- The cut is the first `--event-queue-max` entries of the **effective** order (urgency, aging, cut-in), default 20.
- If `depth` is more than the cut, `queue_changed` is sent to: the holder, `watch`/`observe` connections and viewers,
  the waiters inside the cut, and the waiters that were inside at the previous `queue_changed` and are not now (one
  last event, so they learn they dropped out).
- A waiter outside the cut hears nothing about the queue. It can call `status` at any time and gets its rank; it
  hears again when it moves inside the cut. `granted`, `reverted` and `ended` are unchanged (owner and watchers).
- A waiter that jumps in (urgent, aged, cut-in) is inside the effective order, so it gets the event.
- `0` means no cut: everyone hears everything.

## Consequences
- Hot key, 200 clients: 79 to about 1,395 cycles/s, events per cycle about 410 to 42 (`docs/performance.md`).
- A UI that shows "you are 57th" must poll `status` for waiters outside the cut. Nothing about correctness changes:
  ownership and the version check never depended on these events.
- The server keeps, per cut key, the set of tokens that were inside at the last event.
