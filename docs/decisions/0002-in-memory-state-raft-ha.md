---
type: decision
title: In-memory state, HA via embedded Raft (openraft)
description: State lives in memory on every node; durability and HA come from an embedded openraft log plus snapshots on local disk, not from an external database.
timestamp: 2026-10-24
---

# 0002 — In-memory state, HA via embedded Raft

## Status
Accepted. Milestone 1 (single node + snapshot) is built. Milestone 3 (Raft) is open.

## Context
There are few live items: a key exists only while it is held or waited on.
Every read and write must be fast. An external DB would put a network hop and a
second failure domain on the hot path. Fail-closed (writes blocked while Dibs
is down) is only acceptable if Dibs is rarely down.

## Decision
- Every node holds the full `Engine` in memory.
- HA comes from **openraft** embedded in `dibsd`:
  - each mutating `Command` is one log entry;
  - the log and snapshots go on local disk (`--data`);
  - snapshots are the serialized `Engine`.
- **Time is decided by the leader.** The leader stamps `now` into each entry.
  Replicas apply the stamped value. To survive failover to a node whose clock
  is behind, the applied time is `max(entry.now, last_applied_now)`, so time
  never goes backwards.
- The leader's clock is the wall clock read once at start and advanced by the monotonic clock, so a step of the system
  clock (NTP, a manual change, a VM resume) neither stretches nor cuts short a lease on that node (2026-11-28; a single
  node and a cluster leader used the raw wall clock before).
- The leader proposes `Tick` every `tick_ms`. Followers never tick on their own.
- Writes and linearizable reads go to the leader. A `status` call may ask for
  stale-OK reads from a follower.
- Cluster sizes: 3 nodes (tolerates 1 failure) or 5 nodes (tolerates 2).
  Start with static membership from `--peers`.

## Alternatives rejected
- **Redis / Postgres as the store.** Adds a hop and a dependency, and makes Dibs
  only as available as that store.
- **CRDT / gossip.** Ownership needs a single owner, which is consensus by definition.
- **External etcd/ZooKeeper.** Works, but it is a heavyweight dependency for a
  component meant to be dropped in.

## Consequences
- A committed grant survives the loss of a minority of nodes.
- Leases expire on leader time. Actors renew well within the window (SDKs
  renew at window/3), which absorbs failover pauses of up to about 2 s.
- During a failover gap, writes are briefly unavailable. SDKs surface this
  as `DibsUnavailable` and retry.
