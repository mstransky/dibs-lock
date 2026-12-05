---
type: decision
title: Request for turn: a waiter asks the owner to go ahead
description: Proposed. A waiter can ask the owner to hand over the key, with a reason. The owner sees the request and answers with the existing delegate or a decline. Nothing is taken from the owner and no one is promoted by asking.
timestamp: 2026-12-05
---

# 0013 — Request for turn

## Status
Proposed. Nothing is built. Builds on [0006](0006-urgency-and-aging.md) (urgency), the `delegate` rule (design rule 7) and
[0012](0012-offline-reservations.md) (reservations). Does not change [0003](0003-report-not-gatekeep.md).

## Context
Today a waiter has two ways to move up, and one thing it cannot do:

- `reprioritize` sets urgency. It is a declaration, not a request: anyone may use it, it is audited, and it only takes
  effect when the key is released. It tells the owner nothing.
- `delegate` is the owner's own choice to hand the key to a waiter. The owner has to think of it.
- A waiter cannot *ask*. Ben, behind a slow owner, has no way to say "I need this for ten minutes, may I go first?" that
  the owner sees in the tool they are already using. Teams do this in chat, outside Dibs, where it is not attached to the
  record, not visible to the other waiters and not recorded.

With reservations (0012) the same need is sharper: the owner may be away for hours, so the answer cannot come from them.

## Options

**A. Nothing new.** Keep `reprioritize` and chat. Smallest, but the request stays invisible to Dibs and to everyone else.

**B. A request to the owner (recommended).** A waiter calls `request_turn(key, token, reason?, need_ms?)`. Dibs records it
on the waiter's claim and sends a `turn_requested` event to the owner and to viewers. The owner answers:
- *accept* = the existing `delegate` to that waiter (the owner keeps the right to the key back, as today);
- *decline* = `decline_turn(key, token, to)`: a `turn_declined` event with an optional short note;
- or says nothing, and the request lapses (see Decision).
Asking changes no ownership and no order. It is a message with a lifetime.

**C. A request to an approver.** The request goes to an administrator or lead, who may raise the waiter's urgency or
break a reservation. It needs roles, and Dibs does not decide roles; the application already has the `+break` capability
for that, so this stays outside Dibs.

**D. A request that is granted if the owner stays silent.** Rejected: it turns a request into preemption, and design rule
4 says there is no mid-session preemption. A silent owner is the case for the lease, not for a timer on a request.

## Decision (proposed)
Take **B**, and leave **C** to the application.

- **Who may ask.** Only a queued claim (error `not_queued` otherwise), one open request per claim, and none from a viewer.
  A new request replaces the old one. A waiter that already declared `urgency: high` may still ask.
- **What is in it.** `reason` (a short text, length-capped like other free text) and an optional `need_ms` (how long the
  waiter says it needs). Both are information for people, never enforced.
- **Who sees it.** The owner, the other waiters and viewers, through `status`, `queue` and `observe`, as an extra field
  on the waiter's entry plus the event `turn_requested`. Dibs shows it; it does not rank by it.
- **Lifetime.** A request ends when the claim leaves the queue, is granted, or after `request_ttl_ms` (default 10
  minutes, server option). It is replicated and saved with the claim like any other state; time stops while nobody serves
  (0012).
- **Answering.** Accept is the existing `delegate`; it needs no new op and keeps rule 7 (the owner gets the key back).
  `decline_turn` is new and optional: it only clears the request and tells the waiter, so a waiter does not wait for a
  silence. Both are the current owner's, by token.
- **A reservation as owner.** A reservation cannot be delegated (0012), so the owner cannot accept. The request is still
  recorded and shown, so an administrator with `+break` can see who needs the key and why, and the waiter can see that
  the owner is offline. Dibs does not break anything on its own.
- **Limits.** A cap on open requests per key (the queue's `max_queue` already bounds it) and a minimum gap per claim
  between requests, so a waiter cannot flood the owner. Exceeding it is `limit_exceeded`.
- **Correctness stays outside.** A hand-over changes who works first, never whether an edit is right. The version check on
  save is as before (0003).
- **Privacy.** The reason text is visible to everyone who can see the queue. The docs say so. Dibs stores no identity
  beyond the actor already on the claim.

## Alternatives rejected
- **Use `reprioritize` as the request.** It is self-declared urgency with no owner involvement; making it ask would change
  a rule people rely on (0006).
- **A request that moves the waiter up on its own.** See D.
- **A chat or comment channel on a record.** Dibs would become a messaging system. One short reason is enough.
- **Approvals and roles inside Dibs.** See C and the standing rule that Dibs never decides roles.

## Consequences
- New protocol: ops `request_turn` and `decline_turn`, events `turn_requested` and `turn_declined`, a `request` field on a
  queue entry, a server option, and error codes only from existing ones (`not_queued`, `not_owner`, `limit_exceeded`).
  `docs/protocol.md` changes in the same commit.
- The core stays pure (0001): the request is a field on the claim; its expiry is a tick, like any other.
- Every SDK gets `requestTurn` and `declineTurn`, and the guard stays one line: asking is opt-in, a caller that never
  asks pays one `Option::is_none` check on the queue path.
- Needs tests in `src/tests.rs` (ask, replace, expire, decline, accept through delegate, a reservation owner, a restart)
  and a `dibs-bench` run.
- The animation "A day with Dibs" gets a tab for it.

## Open questions for the author
1. Is B the intended meaning of "request for promotion", or do you want C (an approver decides)?
2. Should accept be a separate `accept_turn` op instead of reusing `delegate`? Reusing keeps one hand-over rule; a
   separate op would let the event say "accepted the request of Ben".
3. Default `request_ttl_ms` of 10 minutes, and one request per claim: right defaults?
4. May a human ask on behalf of an agent in the queue, or only the claim's own actor?
