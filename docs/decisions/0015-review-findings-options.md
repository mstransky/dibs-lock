---
type: decision
title: Four review findings on replica agreement and retries: options
description: Proposed. Each finding is reproduced by a test that passes today. This note gives the options for the fix and a recommendation, so nothing is built before the choice is made.
timestamp: 2026-12-13
---

# 0015 — Four review findings: options

## Status
Proposed. Items 4 (A), 3 (A, D), 2 (A) and 1 (A) are built (2026-12-14); the larger fixes for items 2 and 3 are not. Each finding has a test that passes today and pins the current behaviour (commits
`878d943` and `2c904a4`); a fix changes that test. Related: [0002](0002-in-memory-state-raft-ha.md) (time and the log),
[0003](0003-report-not-gatekeep.md), [0013](0013-request-for-turn.md) and [0014](0014-acquire-many.md) (the `Caps` request
that gates a new log entry).

## Context
Reviews of 0.6 found five issues that are not caused by `acquire_many`. Four are reproduced in tests. The fifth, a token
repeating after a crash with `--no-flush`, needs a power cut to show, and is a stated trade-off (ADR 0008); it only needs
one sentence in `docs/deploy.md` and ADR 0008 saying that tokens can repeat.

| # | Finding | Test | Who is hurt |
|---|---|---|---|
| 1 | A retried `break` with no `then` ends the next owner's hold | `a_retried_break_ends_the_next_owners_hold` | The next owner, who loses a lease nobody meant to end |
| 2 | Engine limits come from each node's flags, not the log | `nodes_with_different_limits_diverge_on_the_same_entries` | Replicas: one refuses what another takes |
| 3 | A new leader with a fast clock ends leases early | `a_new_leader_with_a_fast_clock_cuts_a_lease_short` | Owners at a failover |
| 4 | A node restored from a snapshot numbers a key's events from another base | `a_restored_node_cleans_up_at_other_moments_and_numbers_events_differently` | Watchers that resume from a `seq` |

Two things hold for every fix below. A change to a replicated command or to what replicas compute must not reach a node
that cannot read it (the `Caps` gate of ADR 0014 covers that). And the tests above are updated in the same change as the
fix.

## 1. Retried `break`

`break` names the key, not the owner it means to end. The reply can be lost after the break was applied; the retry then
ends whoever holds the key now. Naming `then` is already safe (the retry gets `not_queued`). The plain form is not.

- **A. A guard on `break`: end the hold only if it is still this one.** Built as a separate op, `break_owner` (`key`, `token`); `break` is unchanged. With
  it, a different or missing owner answers `unknown_token` and nothing is ended. The tool for an administrator reads the
  owner, then breaks that token.
- **B. Make `token` required.** Closes the hole for every client. Breaks every existing caller and script.
- **C. Leave it, document it.** Tell administrators to name `then`, or to read `status` first. Costs nothing, and keeps the
  hazard for anyone who does not read the note.

Cost of A: a new replicated command. As a field on `break` an older node would silently ignore the guard (nothing
rejects unknown fields) and end the hold anyway, so it is its own op: an older node fails loudly on it. It also needs the
`Caps` gate: the leader accepts `break_owner` only while every member reports `break_guard`, as for `acquire_many`.

**Recommend A (built)**, with the audit line stating the token. B can follow in a later major version.

## 2. Limits differ between nodes

Every node applies the same entries with its own `Config` (`--max-records`, key and window limits and others). An entry
one node refuses and another takes leaves them with different states, and nothing notices. `docs/deploy.md` says to keep
the flags identical.

- **A. Say it louder, and make it checkable.** Each node exports a short fingerprint of its engine settings as a metric
  and in `Caps`; the leader logs and counts a mismatch. No behaviour change, no new log entry.
- **B. Refuse on mismatch.** As A, but the leader answers writes with an error while any member's fingerprint differs.
  A wrong flag on one node then stops the whole cluster, which is a heavy price for a typo.
- **C. Put the limits in the replicated state** (as `SetPolicy` already does for policies): a `SetConfig` command, with
  the flags only as the starting value. Replicas agree by construction. Largest change: a new command, a snapshot field,
  and a decision on which settings are replicated.
- **D. Do nothing more.**

**Recommend A now (built), C as the real fix.** A shows the problem the first time it happens and costs little. B is not
recommended: it turns a configuration slip into an outage. C is the only option that removes the class of problem; it is
worth its own ADR once A shows how often nodes disagree.

## 3. Clock skew at a failover

The leader stamps `now` on each entry; replicas use `max(entry.now, last_now)`. That stops time going backwards, not
forwards. A new leader whose clock reads two minutes ahead moves time forward by two minutes at once: plain leases lapse
early by that amount. A jump larger than `resume_gap_ms` (30 s) is also taken as an outage, so `resume` then *lengthens*
every reservation by the jump. Both are wrong. Each node's clock is the wall clock read once at start, so nodes disagree
by whatever they disagreed by at start.

- **A. Measure and report.** Nodes exchange their clocks in `Caps`; each logs and exports the largest difference to a
  peer. No effect on leases, but the operator sees skew before a failover makes it matter.
- **B. Limit the jump.** The applied time moves forward at most `--max-time-jump-ms` per entry. A real outage then looks
  shorter than it was, and `resume` (which relies on seeing the gap) has to change with it.
- **C. Take time from the log, not from the leader's wall clock.** After an election the new leader continues from the
  last applied time and adds only its own monotonic elapsed time. Skew cannot matter. Time no longer follows the wall
  clock, `expires_at` values drift from real time, and an outage is never seen, so `resume` would need a new trigger.
  ADR 0002 would be rewritten.
- **D. Leave it.** Run NTP or chrony on every node and say so in `docs/deploy.md`.

**Recommend A (built), with D's sentence in the deploy notes (written).** B and C change what a lease means and interact with `resume`;
they should not be chosen without first knowing how big the skew is in real deployments. If A shows seconds, the
sentence is enough. If it shows minutes, C is the principled fix and B the cheap one.

## 4. Event numbers after a restore

`purge_streams` runs from `Tick`, at most once a second above 2,000 records, gated by `last_sweep`. `last_sweep` is not
saved in a snapshot. A restored node therefore sweeps at a different time than one that kept running. A stream that one
node has dropped restarts at `seq_floor`, and the other still continues from its own number. The same entry then gives a
key a different head `seq` on each node. Watchers resume with `changes_since(seq)`: the likely outcome is a spurious
`Gap` (safe, the client re-reads); I have not shown a lost change.

- **A. Save `last_sweep`** in the snapshot (`#[serde(default)]`). Every node then sweeps on the same entries. A restored
  node, and one that joins by installing a snapshot, continue the leader's schedule. An old snapshot without the field
  loads as today.
- **B. Sweep on every tick.** Removes the schedule. Walks every record each tick: with 100,000 keys that is the cost the
  rate limit exists to avoid (`docs/performance.md`).
- **C. Number events without regard to cleanup:** keep `seq_floor` per key forever, or derive the start from the log
  index. Bigger change to `Stream` and to what clients may rely on.

**Recommend A (built).** One field, deterministic, no cost on the hot path. A restored node whose snapshot comes from an older
build behaves as it does today until its next snapshot. It still needs the `Caps` gate only if replicas of different
versions may sweep differently, which they already do; no new gate.

## Order
1. Item 4 (A): smallest, no protocol change.
2. Item 3 (A and D) and item 2 (A): reporting only; they tell us whether the larger fixes are needed.
3. Item 1 (A): a protocol change, with the gate.
4. Items 2 (C) and 3 (B or C): only if the reporting shows a real problem; each gets its own ADR.

## What this does not decide
Anything about SDK use of `acquire_many`, or `release_many`. Those stay out until the `Caps` result can reach clients.
