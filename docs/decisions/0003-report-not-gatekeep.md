---
type: decision
title: Dibs reports and orders; the caller's version check guarantees correctness
description: Dibs never blocks a write. Integrity stays in the caller's optimistic version check, and Dibs handles ordering, presence and notification.
timestamp: 2026-10-24
---

# 0003 — Report, don't gatekeep

## Status
Accepted.

## Context
If the lock service were the correctness guarantee, every bug, pause or
partition in it (GC stall, lapsed lease, split brain) would become a lost
update. Fencing tokens help, but only if every storage path checks them.

## Decision
- The correctness guarantee is the **caller's optimistic version check**
  (`WHERE row_version = ?`, ETag/`If-Match`). This check is mandatory on every
  write path, whether or not it goes through Dibs.
- Dibs reports ownership, queue position and changes. It decides who goes
  next. It never rejects a storage write and never sits in the data path.
- Cut-in happens only on release, never as mid-session preemption.
- Actor kind (`human`/`assisted`/`autonomous`/`code`) is reported, never ranked.
  Priority comes from work class, explicit urgency ([0006](0006-urgency-and-aging.md))
  and FIFO order only.

## Consequences
- An actor that bypasses Dibs only hurts itself, with a retry. It can't corrupt data.
- Dibs can be adopted one path at a time, starting with interactive editing.
- SDKs must make the version check easy. Example: an EF Core interceptor that
  bumps the aggregate root version when a child row changes. Otherwise the
  guarantee leaks.
