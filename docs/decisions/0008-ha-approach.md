---
type: decision
title: HA approach — embedded Raft, flush on by default, no-flush option
description: Dibs gets HA from Raft inside dibsd; the log flush is on by default and can be turned off for lower write latency at a stated risk.
timestamp: 2026-11-21
---

# 0008 — HA approach

## Status
Accepted. Confirms [ADR 0002](0002-in-memory-state-raft-ha.md) after weighing
the alternatives. Roadmap M3.

## Context
Dibs's one hard promise is a single owner per key, so the HA design must not
allow two leaders to grant the same key. Writes come from humans, agents and
jobs, with lease windows of seconds. A few milliseconds per write does not
matter; a double grant does.

## Options
Latencies are estimates from round-trip counts, not measurements; M5
benchmarks replace them. `c` = client round trip, `r` = round trip between
nodes (about 0.3 ms in one datacenter, 1-2 ms across availability zones, 20 ms
or more across regions), `f` = disk flush (0.1-1 ms NVMe, 1-5 ms cloud disk).

| Option | Write latency | Failover | Split brain |
|---|---|---|---|
| Raft inside `dibsd` | `c` + `r` + `f` | 0.2-2 s | Safe |
| Raft, no flush | `c` + `r` | 0.2-2 s | Safe unless 2 of 3 nodes lose power together |
| Primary + standby, synchronous, with witness | `c` + `r` | seconds | Safe with the witness |
| Primary + standby, asynchronous | `c` | seconds to minutes | Recent grants lost on failover |
| External lease (etcd, Consul, Kubernetes `Lease`) | `c` | 5-15 s | Safe, but state needs separate replication |
| Shared database | `c` + database round trip, 2-10 ms | database dependent | Safe |
| Other consensus (Multi-Paxos, VR) | as Raft | as Raft | Safe, fewer Rust libraries |

## Decision
- **Raft inside `dibsd`** (openraft), as in ADR 0002. The core is already a
  deterministic state machine that takes a leader-supplied `now` (ADR 0001,
  0002), so replication is a command log.
- **Flush on by default.** The leader and followers flush the log before
  acknowledging. This survives losing a majority at once.
- **`--no-flush` option.** The log is acknowledged once a majority holds it in
  memory. Write latency drops by `f`. The risk: if two of three nodes lose
  power at the same moment, committed grants can be lost, and the cluster
  restarts from the surviving snapshot, so a token that was handed out can be handed out again to another claim.
  That is why the caller's version check stays mandatory (ADR 0003). Document it next to the flag. Dibs state
  is short-lived (leases of seconds) and the caller's version check stays
  mandatory (ADR 0003), so the loss is bounded to recent grants.
- **Placement guidance.** Three nodes in one region across availability zones
  (about 2-5 ms per write). Do not spread across regions.
- **Tolerates:** the loss of a minority of nodes (1 of 3, 2 of 5), network
  partitions (the minority side refuses writes, fail closed), and with flush on,
  simultaneous power loss.
- **Not in scope:** operator-driven primary + standby. It is a possible later
  stopgap, but not a replacement.

## Consequences
- Write latency is `c` + `r` + `f` (or without `f`). Expect a few ms in one
  region.
- Failover target: new leader within 2 s (roadmap M3 #1).
- M3 needs a benchmark that compares flush and no-flush on real disks before the
  default is finalised.
- After failover the new leader continues the clock from
  `max(entry.now, last_applied_now)` (ADR 0002).
