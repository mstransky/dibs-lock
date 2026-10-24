---
type: decision
title: Rust core with a deterministic state machine
description: The engine is a pure apply(command, now) function in Rust, so it can be replayed, snapshotted, and dropped into Raft unchanged.
timestamp: 2026-10-24
---

# 0001 — Rust core, deterministic state machine

## Status
Accepted.

## Context
The goals are speed, a small footprint, and HA. Per-operation cost is dominated
by network, syscalls and (later) the Raft round trip. State-machine work is
about 100 ns. Benchmarks against C++ showed Rust within noise (0.99–1.08×).
Hand-written assembly would not help, because the time isn't spent there.

## Decision
- The core (`dibs-core`) is written in Rust, with no async, no I/O and no clock reads.
- Its only entry point is `Engine::apply(Command, now) -> (Reply, Vec<Event>)`.
  Reads (`status`, `outcome`) take `&self`.
- Time is an input. Expiry is driven by an explicit `Tick` command.
- State is serde-serializable (`BTreeMap`, so it serializes deterministically).
- Tokens are globally monotonic. `next_token` is part of the state, so tokens
  never repeat across restarts, and any token can serve as a fencing token.

## Consequences
- Replaying the same command log gives identical state, which is the Raft requirement. Tested.
- Servers, test harnesses and simulators wrap the same core.
- Any feature that needs I/O (persistence, auth, metrics) belongs in `dibsd`,
  never in the core.
