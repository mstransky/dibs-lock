---
type: decision
title: acquire_many: take a set of keys in one log entry, all or nothing
description: Accepted. A server-side all-or-nothing try-acquire of up to 32 keys in one replicated command, so a set costs one Raft round trip instead of N. It never queues. A leader proposes it only when every other member has said it can apply it, because an older node cannot read the new log entry.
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
  Same fields as `acquire` minus `key` and `wait`. `keys` holds 1 to 32 distinct keys (the server answers `bad_request` otherwise,
  before anything is proposed; the cap is the one `holdAll` already has). The engine refuses the same sets with
  `limit_exceeded`, in case another caller reaches it. The engine sorts them, so the order the client sends never matters.
- **All or nothing.** The engine first checks every key without changing anything. The set is taken only when each key
  is idle, or already owned by this actor (rule 1: the same token comes back). A key with another owner, a queue or a
  suspended claim blocks the whole set. An intent refusal only applies to a busy key, and a busy key is already a blocker,
  so it never shows up as a separate answer.
- **Nothing is claimed on failure.** No token is issued, no event is sent, no record is created. `next_token` moves only
  when the set is taken, one token per newly taken key, in sorted key order.
- **Limits.** The same checks as `acquire` run first on every key (key bytes, `window_ms`, intent list) and on the new
  records together: if the new records would pass `max_records` the answer is `limit_exceeded` and nothing changed.
- **Reply.** Success: `{"result":"owners","owners":[{"key","token","expires_at"}...]}` in sorted key order. Blocked:
  `{"result":"busy_many","blockers":[{"key","owner","expires_in_ms","queue_depth"}...]}`, every blocker, as `BusyAll`
  reports them. A limit or a bad window is the usual `error` reply with its code, and nothing is taken.
- **Auth.** Unchanged in shape: `check_auth` already reads `keys`, so the client must be allowed to use every key; one
  forbidden key refuses the whole call before the engine sees it. `actor` is checked as for `acquire`.
- **`reserve_ms` is not in this version.** A reservation per key after the set is taken stays a `reserve` call per key.
  Adding an optional field later does not break the entry.
- **Rolling upgrade: the cluster decides, not a flag.** The log is JSON, and an older node cannot parse the new entry.
  On a running follower that is not a torn tail: it fails the leader's append with an error, the leader keeps retrying
  the same batch, and that member stops following (a three-node cluster then tolerates no further failure; with an old
  majority, writes stop). So the leader asks first. Every node answers the peer request `Caps` with the optional
  commands it can apply; an older build does not know the question and answers with an error, which counts as "cannot".
  The leader proposes `acquire_many` only while every other member has answered with it in the last 10 s. Otherwise it
  answers `bad_request` ("not available yet") and proposes nothing. A node that is not the leader redirects with
  `not_leader` as usual, and a single node needs no check. `--disable-acquire-many` turns the op off on a node.
- **Going back to an older build.** Stop using the op first. Its entries stay in the log until a snapshot has covered
  them and the log before it is purged (up to 1,000 entries are kept after a snapshot). The log loader no longer cuts
  off a complete line it cannot parse: it refuses to start, with an error that says so, because that line may be an
  acknowledged entry from a newer version. Only an unfinished last line (no newline), or a whole last line that is not JSON with nothing valid after it, is a crash tear. An older build
  cuts such a line off, so it must not be started on a log that still holds an `acquire_many` entry; see
  `docs/deploy.md`.
- **Speed.** The check pass is N hash lookups and the take pass is N inserts, in one apply. `Acquire` is unchanged.

## Consequences
- The grant of a set is one replicated write and the half-taken window is gone for clients that use it. Measured on three
  fsync nodes (performance.md) the SDK call is about 1.8 times faster for 8 keys, not as fast as one hold: each key's ack
  and release is still its own write. A batched ack and release would need a further op and the same capability check.
- A new `Command` variant, two reply shapes, one peer request (`Caps`) and one kill switch. SDKs try the op in `holdAll`
  and fall back to one `acquire` per key on `bad_request`, remembered for 30 s. The SDKs build the request themselves, so a
  malformed one is not expected; a capabilities request was not needed.
- The hazard on a running cluster is closed by software. A downgrade after the op was used stays an operator step. A
  gate that is itself a replicated log entry would also cover members added later; membership is static today, so that
  is left for when it is not.
- The engine settings (`--max-records` and the like) still come from each node's flags, as for every command. A set
  that one node refuses and another takes would diverge them, so keep the flags identical on every node.
