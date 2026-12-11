---
type: decision
title: acquire_many: take a set of keys in one log entry, all or nothing
description: Accepted. A server-side all-or-nothing try-acquire of up to 32 keys in one replicated command, so a set costs one Raft round trip instead of N. It never queues. It is off until an operator turns it on, because an old node cannot read the new log entry.
timestamp: 2026-12-11
---

# 0014 — acquire_many

## Status
Accepted. Built in 0.6 (unreleased). Builds on design rule 1 (a retried acquire returns the same token), [0003](0003-report-not-gatekeep.md)
(Dibs reports, the caller's version check stays mandatory) and [0002](0002-in-memory-state-raft-ha.md) (the log is the
state). The SDK `holdAll` stays, as the client-side fallback.

## Context
`holdAll` takes N keys with N `acquire` calls, sorted, never waiting, and gives back what it took when one key is busy.
On three nodes each call is one Raft round trip, so N keys cost about N holds (about 140 ms for a set, see
`docs/performance.md`). It is also not atomic: another client can see the first keys taken while the last are still
being tried, and a client that dies half way leaves keys held until their leases lapse.

## Options
**A. Keep `holdAll` only.** No protocol change, no upgrade risk. The cost and the half-taken window stay.

**B. One command, all or nothing, no queue (recommended).** `acquire_many` applies in a single log entry: either every
key is taken, or nothing changes and every blocker is reported. No claim is ever left in a queue.

**C. One command that may queue.** Rejected: a partial queue position on N keys is the classic deadlock shape. Waiting
for a set stays a client loop over B.

## Decision
Take **B**.

- **Request.** `{"op":"acquire_many","keys":[...],"actor":...,"class":...,"urgency":...,"window_ms":...,"intent":...}`.
  Same fields as `acquire` minus `key` and `wait`. `keys` holds 1 to 32 distinct keys (`bad_request` otherwise; the cap
  is the one `holdAll` already has). The engine sorts them, so the order the client sends never matters.
- **All or nothing.** The engine first checks every key without changing anything. The set is taken only when each key
  is idle, or already owned by this actor (rule 1: the same token comes back). A key with another owner, a queue, a
  suspended claim, or a refused intent blocks the whole set.
- **Nothing is claimed on failure.** No token is issued, no event is sent, no record is created. `next_token` moves only
  when the set is taken, one token per newly taken key, in sorted key order.
- **Limits.** The same checks as `acquire` run first on every key (key bytes, `window_ms`, intent list) and on the new
  records together: if the new records would pass `max_records` the answer is `limit_exceeded` and nothing changed.
- **Reply.** Success: `{"result":"owners","owners":[{"key","token","expires_at"}...]}` in sorted key order. Blocked:
  `{"result":"busy_many","blockers":[{"key","owner","expires_in_ms","queue_depth"}...]}`, every blocker, as `BusyAll`
  reports them. A refused intent or a limit is the usual `error` reply with its code, naming no partial result.
- **Auth.** Unchanged in shape: `check_auth` already reads `keys`, so the client must be allowed to use every key; one
  forbidden key refuses the whole call before the engine sees it. `actor` is checked as for `acquire`.
- **`reserve_ms` is not in this version.** A reservation per key after the set is taken stays a `reserve` call per key.
  Adding an optional field later does not break the entry.
- **Rolling upgrade.** The log is JSON, and a node that cannot parse a record treats it as a torn tail or a corrupt
  record. So the op is **off by default** and turned on with `dibsd --enable-acquire-many` only after every node runs
  the new version. While off, `acquire_many` answers `bad_request` ("not enabled") before anything is proposed, so no
  new entry can reach an old follower. A node started with the flag off still applies the entry if it finds one in the
  log, so turning the flag off again does not strand a log that already holds one. To go back to an older binary, stop
  using the op, wait for a snapshot past the last entry, then downgrade.
- **Speed.** The check pass is N hash lookups and the take pass is N inserts, in one apply. `Acquire` is unchanged.

## Consequences
- A set of N keys costs about one hold on a cluster; the half-taken window is gone for clients that use it.
- A new `Command` variant, two reply shapes and one server flag. SDKs keep `holdAll` as the default until a client
  knows the server has the op on (it asks with `acquire_many` and falls back on `bad_request`).
- The old-follower hazard is handled by an operator step, not by software. A replicated feature switch would remove the
  step, and is left for a later change if the flag proves too easy to forget.
