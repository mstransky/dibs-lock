---
type: decision
title: No advisory level: every hold comes with the caller's version check
description: Dibs will not offer a mode that holds a record without a version check ("a soft lock with a queue"). Shadow mode is the way to try Dibs without risk.
timestamp: 2026-11-29
---

# 0011 — No advisory level

## Status
Accepted. Confirms [0003](0003-report-not-gatekeep.md); rejects the "advisory level" idea from the roadmap (M4.5, item 6).

## Context
[0003](0003-report-not-gatekeep.md) makes the caller's optimistic version check (`WHERE row_version = ?`, ETag and
`If-Match`) the only correctness guarantee, on every write path. That check is the main cost of adopting Dibs, so an
*advisory level* was proposed: a hold with no version check, which behaves like a soft lock with a queue and presence,
labelled "does not protect data".

## Decision
There is no advisory level. The middleware and the SDKs have no setting that turns the version check off, and no
response or doc describes a hold that does not need one.

- Without the check, a lost update needs only a lease that lapses during a pause, a partition, or one client that
  ignores the queue. Dibs would then be the only guard, which 0003 rules out.
- A label does not change what code does. A "soft lock with a queue" is the thing
  [vs-soft-lock.md](../vs-soft-lock.md) argues against, and an advisory mode would become the way most people start
  and stay.
- The reason to want it, trying Dibs with no risk and no database change, is already served by **shadow mode** (the
  middleware runs acquire and release, never blocks, and counts what it would have refused or queued).
- Where a table has no version column yet, adding one comes first. The SDKs make that smaller: the root version is
  bumped when a child row changes (EF Core interceptor, JPA listener).

## Consequences
- The prerequisite stays. `integrate.md` keeps saying so, and shadow mode is the answer to "I can't change the schema yet".
- A change that adds a way to hold without a version check needs a new ADR that supersedes this one and 0003.
