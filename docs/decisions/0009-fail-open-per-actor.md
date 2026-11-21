---
type: decision
title: Fail closed by default; an app may let chosen actors write without Dibs when it is down
description: Amends design rule 10. The default stays refuse. A web integration can opt in per actor to run governed writes without a lock while Dibs is unreachable, counted and visible.
timestamp: 2026-11-21
---

# 0009 — Fail-open is an explicit, per-actor choice

## Status
Accepted. Amends design rule 10 ([design.md](../design.md)).

## Context
Rule 10 says SDKs refuse governed writes when Dibs is unreachable. That is the
safe default, but it makes an outage of the lock service an outage of editing
for everyone. [ADR 0003](0003-report-not-gatekeep.md) already guarantees
correctness through the caller's version check, so a write that skips Dibs can
lose the "someone else is editing" warning but cannot corrupt data: a stale
write still gets `409`.

The cost of skipping Dibs differs by who writes. A person at an edit screen
loses a courtesy. A long-running agent or job without locks can waste minutes
of work and then collide.

## Decision
- **The default is `refuse`** (rule 10 unchanged): `503` with `Retry-After`.
- **There is an override.** An integration may override the default **per
  actor** and `allow` the write when Dibs is unreachable. In .NET the override
  is the `DibsOptions.OnUnavailable` delegate (actor in, `Refuse` or `Allow`
  out) with the shorthand `o.AllowWhenUnavailable(a => a.Kind == "human")`.
  The app decides who qualifies (by id, kind, role or any rule it can compute
  from the actor). Nothing is allowed unless the app sets the override, and
  actors the override does not match are still refused.
- An allowed write runs the handler **without a lock**. It still passes the
  mandatory version check (ADR 0003); a stale write gets `409`.
- It is never silent: the SDK counts it (`dibs.unavailable_allowed`), logs a
  warning, and marks the response `X-Dibs: unavailable` so a UI can show a
  banner.
- The choice only covers *unreachable*. A refusal because the key is held
  (`423`) is unaffected.
- Reads are unchanged: they never depended on Dibs.

## Consequences
- Operators can keep editing alive during an outage for the actors where that
  is cheap, and keep protecting the expensive ones.
- A forgotten `allow` could hide a long outage. The counter and the warning log
  are the mitigation; alert on `dibs.unavailable_allowed` rising.
- SDKs other than .NET must offer the same shape: default refuse, a per-actor
  override, counted, visible.
