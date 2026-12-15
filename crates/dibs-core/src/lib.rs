#![forbid(unsafe_code)]
//! `dibs-core` — the deterministic state machine behind `dibsd`.
//!
//! Every mutation is a [`Command`] applied with an externally supplied clock
//! (`now`, milliseconds). Nothing in here reads the wall clock, spawns, or does
//! I/O, so the same command log replays to the same state on every node. That
//! is what makes it a drop-in Raft state machine.
//!
//! Model, in one paragraph: an actor *acquires* a key. If nobody holds it, the
//! actor becomes **owner** with a lease of `window_ms` that it keeps alive by
//! *renewing*. Otherwise it **queues** (FIFO). When the owner releases, or its
//! lease lapses, the next waiter is **granted** ownership and must acknowledge
//! (renew) within its own window, or it is skipped. A waiter that declared
//! `WorkClass::Short` may **cut in** ahead of the FIFO head, bounded by a
//! cumulative per-key cap. An owner may **delegate** to a specific waiter;
//! ownership reverts to the delegator when the delegate finishes.
//!
//! The registry never decides whether a write is *correct* — that stays with
//! the caller's optimistic version check (`rowVersion`/ETag). Dibs orders work
//! and reports state.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use records::Records;

pub type Token = u64;
pub type Millis = u64;

/// Who is acting. Only used for reporting and policy hooks; the queue itself
/// never ranks by kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    /// A person working interactively.
    Human,
    /// An AI drafting on behalf of a present human, who confirms.
    Assisted,
    /// An AI writing on its own authority.
    Autonomous,
    /// Ordinary code: sync jobs, batch, integrations.
    Code,
}

/// Expected duration of the work the actor will do while owning the key.
/// `Short` work may cut in on release; `Long` work waits its FIFO turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkClass {
    Short,
    #[default]
    Long,
}

/// How pressing the actor's request is, as declared by the actor or set later
/// by anyone through `reprioritize`. Orders waiters ahead of work class and
/// FIFO. Unlike [`ActorKind`] it is explicit, never inferred. A `Normal`
/// waiter that has waited `age_to_high_ms` counts as `High` (aging).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Urgency {
    #[default]
    Normal,
    High,
}

/// Why a waiter sits where it does in the queue, and why a grant went to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// Declared `high` urgency.
    Urgent,
    /// `Normal` that waited long enough to count as `high`.
    Aged,
    /// `Short` work ahead of an earlier waiter of the same urgency.
    CutIn,
    /// Arrival order.
    Fifo,
    /// An administrator named this waiter when ending the owner's hold (`break` with `then`).
    Admin,
}

/// Per key-prefix overrides of the global [`Config`]. A field left `None`
/// falls back to the global value (not to a shorter matching prefix).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutin_cap_ms: Option<Millis>,
    /// Waiting time after which `Normal` counts as `High`; 0 disables aging.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_to_high_ms: Option<Millis>,
    /// Intents that make a new `acquire` on the key `intent_refused` while a claim declaring one owns or waits.
    /// `Some(vec![])` turns the global list off for this prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refuse_behind: Option<Vec<String>>,
    /// Longest total time an offline reservation on keys under this prefix may last, counted from the first grant
    /// however often it is extended (ADR 0012).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_max_total_ms: Option<Millis>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub id: String,
    pub kind: ActorKind,
    /// Accountable principal when the actor is acting on someone's behalf
    /// (e.g. an agent's delegating human).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
}

/// An owner or a waiter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub token: Token,
    pub actor: Actor,
    pub class: WorkClass,
    /// Lease / acknowledgement window. For humans this is the comm-time:
    /// how long to wait for them to answer before treating them as away.
    pub window_ms: Millis,
    /// When this claim became owner (owners) or joined the queue (waiters).
    pub since: Millis,
    /// Lease deadline. Meaningless (0) while queued.
    pub expires_at: Millis,
    /// False between a grant and the actor's first renew.
    pub acked: bool,
    /// Granted ahead of the FIFO head.
    pub cut_in: bool,
    /// Optional declared write scope (field names), reported, not enforced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<Vec<String>>,
    /// Declared (or reprioritized) urgency while queued.
    #[serde(default)]
    pub urgency: Urgency,
    /// Set once the waiter has aged to `High`; lets `Tick` report the moment
    /// it happened. Ordering also checks the clock, so it never lags.
    #[serde(default)]
    pub aged: bool,
    /// Set while the owner holds the key as an offline reservation (ADR 0012): no heartbeat is needed, the
    /// lease deadline is the reservation's end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservation: Option<Reservation>,
    /// The waiter's open request for a turn (ADR 0013); ends when the claim leaves the queue or is granted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<TurnRequest>,
    /// When this claim last asked, kept after the request ends so the minimum gap holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_at: Option<Millis>,
}

/// A waiter's request that the owner go ahead (ADR 0013). A message with a lifetime: it changes no order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRequest {
    /// Who asked (may be a human asking for an agent in the queue).
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// How long the waiter says it needs; information for people, never enforced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub need_ms: Option<Millis>,
    pub at: Millis,
    /// The request lapses at this time if nobody answers.
    pub expires_at: Millis,
}

/// One open request as an administrator sees it (`requests`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenRequest {
    pub key: String,
    /// The waiter's token and actor id.
    pub token: Token,
    pub waiter: String,
    pub request: TurnRequest,
    /// The current owner, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Time left of the owner's reservation, when it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_ms_left: Option<Millis>,
}

/// What makes an owner a reservation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    /// When the first reservation was granted; the per-prefix total limit counts from here.
    pub first_at: Millis,
}

/// One waiter as reported to people: where it is in the projected promotion
/// order and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntry {
    pub token: Token,
    pub actor: String,
    pub class: WorkClass,
    pub urgency: Urgency,
    /// Urgency after aging.
    pub effective: Urgency,
    pub why: Why,
    /// What the waiter declared it will do (`acquire.intent`), so a screen can say "Ben is deleting".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<Vec<String>>,
    /// The waiter's open request for a turn, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<TurnRequest>,
}

/// `token` moved ahead of the waiters in `over`, because of `why`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bypass {
    pub token: Token,
    pub why: Why,
    pub over: Vec<Token>,
}

/// A read-presence claim: someone is looking at the record. It has a token and
/// a lease like an owner, but never queues, blocks or gets promoted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewer {
    pub token: Token,
    pub actor: Actor,
    pub window_ms: Millis,
    pub since: Millis,
    pub expires_at: Millis,
    /// Fields the viewer cares about. Empty = every change. Filtering is a
    /// delivery concern (see [`wants`]); the core only reports it.
    #[serde(default)]
    pub fields: Vec<String>,
}

/// Should a viewer watching `viewer_fields` hear about a change touching
/// `change_fields`? Empty on either side means yes.
pub fn wants(viewer_fields: &[String], change_fields: &[String]) -> bool {
    viewer_fields.is_empty()
        || change_fields.is_empty()
        || change_fields.iter().any(|f| viewer_fields.contains(f))
}

/// What a releasing writer reports about the write it just committed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// The record's new version (rowVersion / ETag) after the commit.
    pub version: String,
    #[serde(default)]
    pub fields: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub owner: Option<Claim>,
    /// The delegating owner while a delegate holds the key.
    pub suspended: Option<Claim>,
    pub queue: VecDeque<Claim>,
    /// Cumulative time cut-in owners have held the key since the FIFO head
    /// last got its turn.
    pub cutin_spent_ms: Millis,
    /// Last version reported through a release.
    pub version: Option<String>,
    /// Read-presence claims. Invisible to ownership: they never affect
    /// acquire, promotion or `max_queue`.
    #[serde(default)]
    pub viewers: Vec<Viewer>,
}

impl Record {
    /// The id of the actor `token` was issued to on this key (owner, delegator, waiter or viewer), if it is still here.
    pub fn actor_of(&self, token: Token) -> Option<String> {
        self.owner
            .iter()
            .chain(self.suspended.iter())
            .chain(self.queue.iter())
            .find(|c| c.token == token)
            .map(|c| c.actor.id.clone())
            .or_else(|| {
                self.viewers
                    .iter()
                    .find(|v| v.token == token)
                    .map(|v| v.actor.id.clone())
            })
    }

    /// No owner and nobody waiting; viewers do not count.
    fn is_idle(&self) -> bool {
        self.owner.is_none() && self.suspended.is_none() && self.queue.is_empty()
    }

    /// Nothing at all to report, so the record can be dropped.
    fn is_empty(&self) -> bool {
        self.is_idle() && self.viewers.is_empty()
    }

    fn position(&self, token: Token) -> Option<usize> {
        self.queue.iter().position(|c| c.token == token)
    }
}

/// Recorded result of a committed write, keyed by the client's idempotency
/// key, so a client that lost the ack can ask "did I already win?".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub key: String,
    pub token: Token,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub at: Millis,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Max cumulative cut-in hold time per key before strict FIFO resumes.
    pub cutin_cap_ms: Millis,
    /// How long idempotency outcomes are kept.
    pub outcome_ttl_ms: Millis,
    /// Max waiters per key.
    pub max_queue: usize,
    /// Max `changed` events kept per key for resumable subscriptions.
    pub change_log_len: usize,
    /// How long a `changed` event stays replayable, idle key or not.
    pub change_log_ttl_ms: Millis,
    /// Waiting time after which a `Normal` waiter counts as `High`; 0 disables.
    pub age_to_high_ms: Millis,
    /// Max entries in `queue_changed.queue` (`depth` stays the full count); 0 = no cap.
    pub event_queue_max: usize,
    /// Longest lease or presence window a client may ask for; a longer one is `invalid_window`.
    pub max_window_ms: Millis,
    /// Longest key, actor id, principal and idempotency key, and longest intent entry or observed field, in bytes.
    pub max_key_bytes: usize,
    /// Most entries in an `intent` or an `observe` field list.
    pub max_list_entries: usize,
    /// Most viewers (`observe`) on one key.
    pub max_viewers: usize,
    /// Most records (keys with a claim, a line, a viewer or a retained change log); 0 = no cap.
    pub max_records: usize,
    /// Most retained idempotency outcomes; 0 = no cap.
    pub max_outcomes: usize,
    /// Intents that make a new `acquire` fail with `intent_refused` while a claim that declared one owns the key or
    /// waits for it. Empty = off. A prefix policy can replace it.
    pub refuse_behind: Vec<String>,
    /// Longest single reservation or extension a client may ask for; a longer request is clamped to it.
    pub reserve_max_ms: Millis,
    /// Longest total time of one reservation, from its first grant, extensions included. A prefix policy can replace it.
    pub reserve_max_total_ms: Millis,
    /// A command arriving this long after the previous one counts as the end of an outage: reservations are moved
    /// later by the gap, so they do not run down while nobody serves. 0 turns it off (the manual test clock).
    pub resume_gap_ms: Millis,
    /// How long an unanswered request for a turn stays open (ADR 0013).
    pub request_ttl_ms: Millis,
    /// Minimum time between two requests from one claim.
    pub request_gap_ms: Millis,
    /// Longest `reason` or decline note, in bytes.
    pub max_reason_bytes: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            cutin_cap_ms: 2_000,
            outcome_ttl_ms: 24 * 3_600_000,
            max_queue: 1_024,
            change_log_len: 64,
            change_log_ttl_ms: 10 * 60_000,
            age_to_high_ms: 5 * 60_000,
            event_queue_max: 20,
            max_window_ms: 24 * 3_600_000,
            max_key_bytes: 1_024,
            max_list_entries: 64,
            max_viewers: 1_024,
            max_records: 10_000_000,
            max_outcomes: 10_000_000,
            refuse_behind: Vec::new(),
            reserve_max_ms: 12 * 3_600_000,
            reserve_max_total_ms: 7 * 24 * 3_600_000,
            resume_gap_ms: 30_000,
            request_ttl_ms: 10 * 60_000,
            request_gap_ms: 30_000,
            max_reason_bytes: 280,
        }
    }
}

fn yes() -> bool {
    true
}

/// A state-changing operation. This is the replicated log entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Command {
    Acquire {
        key: String,
        actor: Actor,
        #[serde(default)]
        class: WorkClass,
        #[serde(default)]
        urgency: Urgency,
        window_ms: Millis,
        #[serde(default)]
        intent: Option<Vec<String>>,
        /// `false` is "try": if the key is not free, reply `busy` and enqueue
        /// nothing. A claim the actor already holds or waits with is still
        /// returned (a retry).
        #[serde(default = "yes")]
        wait: bool,
    },
    /// Try to take every key in `keys` in one step, all or nothing (ADR 0014). Never queues: if any key is not free
    /// (or already this actor's), nothing changes and the reply names every blocker.
    AcquireMany {
        keys: Vec<String>,
        actor: Actor,
        #[serde(default)]
        class: WorkClass,
        #[serde(default)]
        urgency: Urgency,
        window_ms: Millis,
        #[serde(default)]
        intent: Option<Vec<String>>,
    },
    /// Change the urgency of a queued claim. Anyone may ask; `actor` is who
    /// asked and is recorded in the event. Dibs executes, it does not judge.
    Reprioritize {
        key: String,
        token: Token,
        urgency: Urgency,
        actor: Actor,
    },
    /// Set (or, with `None`, remove) the policy for keys starting with `prefix`.
    SetPolicy {
        prefix: String,
        #[serde(default)]
        policy: Option<Policy>,
    },
    /// Heartbeat for an owner; acknowledgement right after a grant.
    Renew { key: String, token: Token },
    /// Give the key up. `change` and `idempotency_key` are recorded even if the
    /// lease has already lapsed — the write did happen.
    Release {
        key: String,
        token: Token,
        #[serde(default)]
        change: Option<Change>,
        #[serde(default)]
        idempotency_key: Option<String>,
    },
    /// Leave the queue (or give up ownership without reporting a change).
    Leave { key: String, token: Token },
    /// Owner hands the key to a specific waiter; it reverts on the delegate's
    /// release.
    Delegate {
        key: String,
        token: Token,
        to: Token,
    },
    /// Announce read presence. Same actor again returns the same token and
    /// refreshes the lease. Renewed with `Renew`, ended with `Leave`.
    Observe {
        key: String,
        actor: Actor,
        window_ms: Millis,
        #[serde(default)]
        fields: Vec<String>,
    },
    /// Turn the owner's lease into an offline reservation for `duration_ms` (clamped to the server cap and to the
    /// total limit). No heartbeat is needed while it lasts. Asking again on a reservation extends it.
    Reserve {
        key: String,
        token: Token,
        duration_ms: Millis,
    },
    /// Move the end of an existing reservation later (never earlier), up to the total limit.
    Extend {
        key: String,
        token: Token,
        duration_ms: Millis,
    },
    /// End the owner's hold on `key`, reservation or plain lease, whoever holds it; `then` (a waiter) goes next,
    /// else the usual order. Who may do this is decided by the caller, not here. With `token`, only that owner's hold
    /// is ended; another owner (or none) answers `unknown_token`, so a retried break cannot end the next owner's hold
    /// (ADR 0015). Replicas that do not know the field would ignore it, so a cluster proposes it only when every
    /// member reports the `break_guard` feature.
    Break {
        key: String,
        #[serde(default)]
        then: Option<Token>,
        /// Who ended it (the server fills this from the authenticated client); for the audit only.
        #[serde(default)]
        by: Option<String>,
    },
    /// `Break`, but only if `token` is the owner's: another owner (or none) answers `unknown_token` and nothing
    /// changes, so a retried break cannot end the next owner's hold (ADR 0015). A separate command, not a field on
    /// `Break`, so a node that does not know it fails loudly (an unknown op) instead of ignoring the guard and
    /// ending the hold anyway. A cluster proposes it only when every member reports the `break_guard` feature.
    BreakOwner {
        key: String,
        token: Token,
        #[serde(default)]
        then: Option<Token>,
        #[serde(default)]
        by: Option<String>,
    },
    /// A queued claim asks the owner to go ahead. Replaces its earlier request.
    RequestTurn {
        key: String,
        token: Token,
        actor: Actor,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        need_ms: Option<Millis>,
    },
    /// The owner turns down the request of waiter `to`.
    DeclineTurn {
        key: String,
        token: Token,
        to: Token,
        #[serde(default)]
        note: Option<String>,
    },
    /// Expire lapsed leases and old outcomes.
    Tick,
}

/// One key taken by `acquire_many`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub key: String,
    pub token: Token,
    pub expires_at: Millis,
}

/// One key that kept `acquire_many` from taking the set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    pub key: String,
    pub owner: Actor,
    pub expires_in_ms: Millis,
    pub queue_depth: usize,
}

/// The most keys one `acquire_many` may name (the same cap as the SDK `holdAll`).
pub const MAX_MANY_KEYS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Owner {
        token: Token,
        expires_at: Millis,
    },
    Queued {
        token: Token,
        position: usize,
    },
    /// `acquire` with `wait: false` on a key that is not free. No claim exists.
    Busy {
        owner: Actor,
        expires_in_ms: Millis,
        queue_depth: usize,
    },
    Viewer {
        token: Token,
        expires_at: Millis,
    },
    /// `acquire_many` took every key. In sorted key order.
    Owners {
        owners: Vec<Held>,
    },
    /// `acquire_many` took nothing: these keys are in the way. No claim exists.
    BusyMany {
        blockers: Vec<Blocker>,
    },
    Ok,
    Error {
        code: ErrorCode,
    },
}

pub mod errors;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidWindow,
    QueueFull,
    UnknownToken,
    NotOwner,
    NotQueued,
    NestedDelegation,
    /// A size or count cap of [`Config`] would be exceeded; nothing was changed.
    LimitExceeded,
    /// An owner or waiter ahead declared an intent the server refuses to queue behind (for example `delete`).
    IntentRefused,
    /// The owner is not a reservation (nothing to extend).
    NotReserved,
    /// The owner is an offline reservation, which cannot be delegated (hand-over is by release).
    Reserved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    Released,
    Left,
    /// Owner stopped renewing.
    Expired,
    /// Granted but never acknowledged; skipped.
    NotAcked,
    /// An administrator ended a lease or a reservation.
    Broken,
}

/// Something subscribers of a key should hear about. Every event carries a
/// per-key `seq`, strictly increasing in the order the events happened; the
/// engine stamps it, so constructors elsewhere in this file leave it 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// `token` now owns `key` and must renew before `expires_at`.
    Granted {
        seq: u64,
        key: String,
        token: Token,
        expires_at: Millis,
        cut_in: bool,
        /// Why this waiter was picked; `None` for a delegation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<Why>,
        /// The request for a turn this grant answered, if the grantee had one open.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<TurnRequest>,
    },
    /// The delegator `token` owns `key` again.
    Reverted {
        seq: u64,
        key: String,
        token: Token,
        expires_at: Millis,
    },
    Ended {
        seq: u64,
        key: String,
        token: Token,
        reason: EndReason,
    },
    Changed {
        seq: u64,
        key: String,
        token: Token,
        change: Change,
    },
    /// The waiters changed. `queue` is the projected promotion order; when
    /// someone was moved ahead of others, `bypassed_by` says who and why.
    QueueChanged {
        seq: u64,
        key: String,
        depth: usize,
        #[serde(default)]
        queue: Vec<QueueEntry>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bypassed_by: Option<Bypass>,
    },
    /// A waiter's urgency was changed by `actor` (audit trail).
    Reprioritized {
        seq: u64,
        key: String,
        token: Token,
        from: Urgency,
        to: Urgency,
        actor: Actor,
    },
    /// Waiter `token` asked the owner of `key` to go ahead.
    TurnRequested {
        seq: u64,
        key: String,
        token: Token,
        request: TurnRequest,
    },
    /// The owner (`actor`) declined the request of waiter `token`.
    TurnDeclined {
        seq: u64,
        key: String,
        token: Token,
        actor: Actor,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// `token` holds `key` as an offline reservation until `expires_at`; `first_at` is when it began.
    Reserved {
        seq: u64,
        key: String,
        token: Token,
        expires_at: Millis,
        first_at: Millis,
    },
    ViewerJoined {
        seq: u64,
        key: String,
        token: Token,
        actor: Actor,
    },
    ViewerLeft {
        seq: u64,
        key: String,
        token: Token,
        reason: EndReason,
    },
}

impl Event {
    pub fn key(&self) -> &str {
        match self {
            Event::Granted { key, .. }
            | Event::Reverted { key, .. }
            | Event::Ended { key, .. }
            | Event::Changed { key, .. }
            | Event::QueueChanged { key, .. }
            | Event::Reprioritized { key, .. }
            | Event::Reserved { key, .. }
            | Event::TurnRequested { key, .. }
            | Event::TurnDeclined { key, .. }
            | Event::ViewerJoined { key, .. }
            | Event::ViewerLeft { key, .. } => key,
        }
    }

    pub fn seq(&self) -> u64 {
        match self {
            Event::Granted { seq, .. }
            | Event::Reverted { seq, .. }
            | Event::Ended { seq, .. }
            | Event::Changed { seq, .. }
            | Event::QueueChanged { seq, .. }
            | Event::Reprioritized { seq, .. }
            | Event::Reserved { seq, .. }
            | Event::TurnRequested { seq, .. }
            | Event::TurnDeclined { seq, .. }
            | Event::ViewerJoined { seq, .. }
            | Event::ViewerLeft { seq, .. } => *seq,
        }
    }

    fn seq_mut(&mut self) -> &mut u64 {
        match self {
            Event::Granted { seq, .. }
            | Event::Reverted { seq, .. }
            | Event::Ended { seq, .. }
            | Event::Changed { seq, .. }
            | Event::QueueChanged { seq, .. }
            | Event::Reprioritized { seq, .. }
            | Event::Reserved { seq, .. }
            | Event::TurnRequested { seq, .. }
            | Event::TurnDeclined { seq, .. }
            | Event::ViewerJoined { seq, .. }
            | Event::ViewerLeft { seq, .. } => seq,
        }
    }
}

/// `since` is outside what the log can replay: older than the oldest retained
/// `changed` event, or from a stream that no longer exists. The client should
/// re-read its source of truth and resume from `seq` (the key's current head).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub seq: u64,
}

/// Per-key event sequence plus a bounded log of recent `changed` events. Kept
/// apart from [`Record`] so it outlives the key going idle, until the log
/// empties (length/TTL) and a `Tick` drops it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Stream {
    /// Last seq handed out for this key.
    seq: u64,
    /// Seq of the newest `changed` event dropped from `log`; a resume point
    /// older than this would silently miss changes.
    evicted: u64,
    /// When the last event was stamped; an idle stream lives `change_log_ttl_ms`
    /// past this so seqs survive short idle periods.
    touched: Millis,
    /// `(at, event)`, oldest first; only `Event::Changed`.
    log: VecDeque<(Millis, Event)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Engine {
    pub config: Config,
    next_token: Token,
    /// Shared with a snapshot while it is being written: a write copies only the shard and the record it changes, so
    /// taking the snapshot costs a copy of a few hundred pointers, not of the state (see `records.rs`).
    records: Records,
    outcomes: BTreeMap<String, Outcome>,
    #[serde(default)]
    streams: BTreeMap<String, Stream>,
    /// Highest seq of any dropped stream. A stream (re)created later starts
    /// here, so a key's seq never goes backwards even after its log is purged.
    #[serde(default)]
    seq_floor: u64,
    /// Key-prefix overrides of `config`, longest match wins. Replicated state
    /// (changed only by `SetPolicy`) so every node orders identically.
    #[serde(default)]
    policies: BTreeMap<String, Policy>,
    /// A lower bound on the next lease or viewer expiry (`Millis::MAX` = none). A tick before it has nothing to end,
    /// so it skips the scan of every record. Derived, never saved: 0 after a load, which makes the first tick scan.
    #[serde(skip)]
    next_due: Millis,
    /// When the cleanup passes of `tick` last ran; see `sweep_due`. Saved: which streams a tick drops decides the
    /// numbers later events get, so every replica, a restored one included, must follow the same schedule (ADR 0015).
    #[serde(default)]
    last_sweep: Millis,
    /// The latest time any command carried. A command that arrives more than `config.resume_gap_ms` later means nobody
    /// was serving in between (a full outage, a restart); see `resume`. Saved, so a restart can see the gap.
    #[serde(default)]
    clock: Millis,
}

/// The cleanup passes of a tick (aging notices, idle records, old outcomes, old streams) walk every record. Below
/// this many records they run on every tick; above it, at most once per `SWEEP_MS`. Expiry is not part of them.
const SWEEP_ALWAYS_BELOW: usize = 2_000;
const SWEEP_MS: Millis = 1_000;

impl Engine {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            next_token: 1,
            ..Default::default()
        }
    }

    pub fn status(&self, key: &str) -> Option<&Record> {
        self.records.get(key).map(|r| &**r)
    }

    /// The waiters of `key` in projected promotion order, each with its
    /// effective urgency and the reason for its place.
    pub fn queue_view(&self, key: &str, now: Millis) -> Vec<QueueEntry> {
        let l = self.limits(key);
        self.records
            .get(key)
            .map_or_else(Vec::new, |r| entries(r, l, now, true))
    }

    pub fn policies(&self) -> &BTreeMap<String, Policy> {
        &self.policies
    }

    /// Cap and aging that apply to `key`: its longest matching policy prefix,
    /// else the global config.
    fn limits(&self, key: &str) -> Limits {
        let p = self
            .policies
            .iter()
            .filter(|(prefix, _)| key.starts_with(prefix.as_str()))
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|(_, p)| p);
        Limits {
            cap: p
                .and_then(|p| p.cutin_cap_ms)
                .unwrap_or(self.config.cutin_cap_ms),
            age: p
                .and_then(|p| p.age_to_high_ms)
                .unwrap_or(self.config.age_to_high_ms),
        }
    }

    /// Intents refused on `key`: its longest matching policy prefix when that sets a list, else the global one.
    fn refuse_behind(&self, key: &str) -> Vec<String> {
        // Off (the default): no allocation on the acquire path.
        if self.config.refuse_behind.is_empty()
            && self.policies.values().all(|p| p.refuse_behind.is_none())
        {
            return Vec::new();
        }
        self.policies
            .iter()
            .filter(|(prefix, _)| key.starts_with(prefix.as_str()))
            .max_by_key(|(prefix, _)| prefix.len())
            .and_then(|(_, p)| p.refuse_behind.clone())
            .unwrap_or_else(|| self.config.refuse_behind.clone())
    }

    /// Records for the keys that are not idle; idle keys are omitted.
    pub fn status_many<'a, I>(&self, keys: I) -> BTreeMap<String, &Record>
    where
        I: IntoIterator<Item = &'a str>,
    {
        keys.into_iter()
            .filter_map(|k| self.records.get(k).map(|r| (k.to_owned(), &**r)))
            .collect()
    }

    pub fn outcome(&self, idempotency_key: &str) -> Option<&Outcome> {
        self.outcomes.get(idempotency_key)
    }

    /// `changed` events for `key` with `seq > since`, oldest first, for a
    /// subscriber resuming after a disconnect. [`Gap`] if the log cannot
    /// prove it holds every one of them.
    pub fn changes_since(&self, key: &str, since: u64) -> Result<Vec<Event>, Gap> {
        let (head, evicted) = self
            .streams
            .get(key)
            .map_or((self.seq_floor, self.seq_floor), |s| (s.seq, s.evicted));
        if since < evicted || since > head {
            return Err(Gap { seq: head });
        }
        Ok(self
            .streams
            .get(key)
            .into_iter()
            .flat_map(|s| s.log.iter())
            .filter(|(_, e)| e.seq() > since)
            .map(|(_, e)| e.clone())
            .collect())
    }

    /// Every key that is not idle, with its record, in no particular order (read-only, for monitoring).
    pub fn records(&self) -> impl Iterator<Item = (&String, &Record)> {
        self.records.iter().map(|(k, r)| (k, &**r))
    }

    /// Skip `by` tokens. A server that restores a snapshot calls this, because
    /// the snapshot can be up to one interval old and tokens handed out since
    /// then must never be issued again (fencing tokens only ever grow).
    pub fn skip_tokens(&mut self, by: Token) {
        self.next_token = self.next_token.saturating_add(by);
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn apply(&mut self, cmd: Command, now: Millis) -> (Reply, Vec<Event>) {
        let mut ev = Vec::new();
        let gap = now.saturating_sub(self.clock);
        if self.clock > 0 && self.config.resume_gap_ms > 0 && gap > self.config.resume_gap_ms {
            self.resume(gap);
        }
        self.clock = self.clock.max(now);
        let now = self.clock; // time never goes backwards, whatever the caller passes (ADR 0002)
        let cmd_is_tick = matches!(cmd, Command::Tick);
        let sweep = cmd_is_tick && self.sweep_due(now);
        let reply = match cmd {
            Command::Acquire {
                key,
                actor,
                class,
                urgency,
                window_ms,
                intent,
                wait,
            } => self.acquire(
                key, actor, class, urgency, window_ms, intent, wait, now, &mut ev,
            ),
            Command::AcquireMany {
                keys,
                actor,
                class,
                urgency,
                window_ms,
                intent,
            } => self.acquire_many(keys, actor, class, urgency, window_ms, intent, now, &mut ev),
            Command::Reprioritize {
                key,
                token,
                urgency,
                actor,
            } => self.reprioritize(key, token, urgency, actor, now, &mut ev),
            Command::SetPolicy { prefix, policy } => {
                self.set_policy(prefix, policy, now, &mut ev);
                Reply::Ok
            }
            Command::Observe {
                key,
                actor,
                window_ms,
                fields,
            } => self.observe(key, actor, window_ms, fields, now, &mut ev),
            Command::Renew { key, token } => self.renew(&key, token, now),
            Command::Release {
                key,
                token,
                change,
                idempotency_key,
            } => self.release(key, token, change, idempotency_key, now, &mut ev),
            Command::Leave { key, token } => self.leave(&key, token, now, &mut ev),
            Command::Delegate { key, token, to } => self.delegate(&key, token, to, now, &mut ev),
            Command::Reserve {
                key,
                token,
                duration_ms,
            } => self.reserve(&key, token, duration_ms, false, now, &mut ev),
            Command::Extend {
                key,
                token,
                duration_ms,
            } => self.reserve(&key, token, duration_ms, true, now, &mut ev),
            Command::Break { key, then, .. } => self.break_hold(&key, None, then, now, &mut ev),
            Command::BreakOwner {
                key, token, then, ..
            } => self.break_hold(&key, Some(token), then, now, &mut ev),
            Command::RequestTurn {
                key,
                token,
                actor,
                reason,
                need_ms,
            } => self.request_turn(key, token, actor, reason, need_ms, now, &mut ev),
            Command::DeclineTurn {
                key,
                token,
                to,
                note,
            } => self.decline_turn(key, token, to, note, &mut ev),
            Command::Tick => {
                self.tick(now, sweep, &mut ev);
                Reply::Ok
            }
        };
        if !cmd_is_tick {
            self.note_due(&reply, &ev);
        }
        let max = self.config.event_queue_max;
        if max > 0 {
            for e in &mut ev {
                if let Event::QueueChanged { queue, .. } = e {
                    queue.truncate(max);
                }
            }
        }
        self.stamp(&mut ev, now);
        if sweep {
            self.purge_streams(now);
        }
        (reply, ev)
    }

    /// Nobody served for `gap` ms. A reservation is for work done away from the service, so its time stops while the
    /// service is down: move every reservation's end (and its start, for the total limit) later by the gap. Leases are
    /// not moved; they lapse as always.
    fn resume(&mut self, gap: Millis) {
        let keys: Vec<String> = self
            .records
            .iter()
            .filter(|(_, r)| {
                r.owner.as_ref().is_some_and(|o| o.reservation.is_some())
                    || r.queue.iter().any(|c| c.request.is_some())
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in keys {
            let rec = self
                .records
                .get_mut(&k)
                .map(Arc::make_mut)
                .expect("listed above");
            if let Some(o) = rec.owner.as_mut() {
                // Only a reservation is held across the outage; a plain lease keeps its end.
                if let Some(r) = o.reservation.as_mut() {
                    o.expires_at = o.expires_at.saturating_add(gap);
                    r.first_at = r.first_at.saturating_add(gap);
                }
            }
            for q in rec.queue.iter_mut().filter_map(|c| c.request.as_mut()) {
                q.expires_at = q.expires_at.saturating_add(gap);
            }
        }
        self.next_due = 0;
    }

    fn sweep_due(&mut self, now: Millis) -> bool {
        let due = self.records.len() <= SWEEP_ALWAYS_BELOW
            || now.saturating_sub(self.last_sweep) >= SWEEP_MS;
        if due {
            self.last_sweep = now;
        }
        due
    }

    /// Every new lease or viewer expiry arrives in the reply or in a `granted` / `reverted` event; a renewal only
    /// moves one later, so keeping the earliest of the new ones is a valid lower bound.
    fn note_due(&mut self, reply: &Reply, ev: &[Event]) {
        if let Reply::Owner { expires_at, .. } | Reply::Viewer { expires_at, .. } = reply {
            self.next_due = self.next_due.min(*expires_at);
        }
        if let Reply::Owners { owners } = reply {
            for h in owners {
                self.next_due = self.next_due.min(h.expires_at);
            }
        }
        for e in ev {
            if let Event::Granted { expires_at, .. } | Event::Reverted { expires_at, .. } = e {
                self.next_due = self.next_due.min(*expires_at);
            }
        }
    }

    /// Assign per-key seqs in emission order and log `changed` events.
    fn stamp(&mut self, ev: &mut [Event], now: Millis) {
        let floor = self.seq_floor;
        let cap = self.config.change_log_len;
        for e in ev {
            let st = self
                .streams
                .entry(e.key().to_owned())
                .or_insert_with(|| Stream {
                    seq: floor,
                    evicted: floor,
                    touched: now,
                    log: VecDeque::new(),
                });
            st.seq += 1;
            st.touched = now;
            *e.seq_mut() = st.seq;
            if matches!(e, Event::Changed { .. }) {
                st.log.push_back((now, e.clone()));
                while st.log.len() > cap {
                    st.evicted = st.log.pop_front().map_or(st.evicted, |(_, o)| o.seq());
                }
            }
        }
    }

    /// Drop replayable changes past their TTL, then streams that hold nothing
    /// and whose key is idle and quiet for the TTL.
    fn purge_streams(&mut self, now: Millis) {
        let ttl = self.config.change_log_ttl_ms;
        let mut floor = self.seq_floor;
        for st in self.streams.values_mut() {
            while let Some((at, e)) = st.log.front() {
                if now.saturating_sub(*at) < ttl {
                    break;
                }
                st.evicted = e.seq();
                st.log.pop_front();
            }
        }
        let records = &self.records;
        self.streams.retain(|k, st| {
            let keep = !st.log.is_empty()
                || records.contains_key(k)
                || now.saturating_sub(st.touched) < ttl;
            if !keep {
                floor = floor.max(st.seq);
            }
            keep
        });
        self.seq_floor = floor;
    }

    #[allow(clippy::too_many_arguments)]
    fn acquire(
        &mut self,
        key: String,
        actor: Actor,
        class: WorkClass,
        urgency: Urgency,
        window_ms: Millis,
        intent: Option<Vec<String>>,
        wait: bool,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> Reply {
        if window_ms == 0 || window_ms > self.config.max_window_ms {
            return Reply::Error {
                code: ErrorCode::InvalidWindow,
            };
        }
        if self.over_limit(
            [
                key.as_str(),
                actor.id.as_str(),
                actor.principal.as_deref().unwrap_or(""),
            ],
            &[intent.as_deref().unwrap_or(&[])],
            Some(&key),
        ) {
            return Reply::Error {
                code: ErrorCode::LimitExceeded,
            };
        }
        let l = self.limits(&key);
        let refuse = self.refuse_behind(&key);
        let rec = Arc::make_mut(self.records.or_default(&key));

        // Retried acquire by an actor already holding or waiting: same answer.
        if let Some(o) = rec.owner.as_mut().filter(|o| o.actor.id == actor.id) {
            o.acked = true;
            if o.reservation.is_none() {
                o.expires_at = now.saturating_add(o.window_ms);
            }
            return Reply::Owner {
                token: o.token,
                expires_at: o.expires_at,
            };
        }
        // A retry never changes urgency; only `reprioritize` does.
        if let Some(c) = rec.queue.iter().find(|c| c.actor.id == actor.id) {
            let token = c.token;
            return Reply::Queued {
                token,
                position: position_of(rec, l, now, token),
            };
        }

        let token = self.next_token;
        let mut claim = Claim {
            token,
            actor,
            class,
            window_ms,
            since: now,
            expires_at: 0,
            acked: true,
            cut_in: false,
            intent,
            urgency,
            aged: false,
            reservation: None,
            request: None,
            asked_at: None,
        };
        let doomed = |c: &Claim| {
            c.intent
                .as_deref()
                .is_some_and(|i| i.iter().any(|w| refuse.contains(w)))
        };
        if !refuse.is_empty()
            && (rec.owner.iter().chain(rec.suspended.iter()).any(doomed)
                || rec.queue.iter().any(doomed))
        {
            return Reply::Error {
                code: ErrorCode::IntentRefused,
            };
        }
        if rec.is_idle() {
            self.next_token += 1;
            claim.expires_at = now.saturating_add(window_ms);
            rec.owner = Some(claim);
            return Reply::Owner {
                token,
                expires_at: now.saturating_add(window_ms),
            };
        }
        if !wait {
            // Try mode: say who is in the way and leave no trace.
            let held = rec.owner.as_ref().or(rec.suspended.as_ref());
            return Reply::Busy {
                owner: held.map(|o| o.actor.clone()).unwrap_or(claim.actor),
                expires_in_ms: held.map_or(0, |o| o.expires_at.saturating_sub(now)),
                queue_depth: rec.queue.len(),
            };
        }
        if rec.queue.len() >= self.config.max_queue {
            return Reply::Error {
                code: ErrorCode::QueueFull,
            };
        }
        self.next_token += 1;
        let before = entries(rec, l, now, true);
        rec.queue.push_back(claim);
        let after = entries(rec, l, now, true);
        let position = after
            .iter()
            .position(|e| e.token == token)
            .map_or(after.len(), |i| i + 1);
        let by = bypass(&before, &after, token);
        ev.push(queue_event(&key, after, by));
        Reply::Queued { token, position }
    }

    /// All or nothing (ADR 0014): check every key first, change state only when the whole set can be taken.
    #[allow(clippy::too_many_arguments)]
    fn acquire_many(
        &mut self,
        mut keys: Vec<String>,
        actor: Actor,
        class: WorkClass,
        urgency: Urgency,
        window_ms: Millis,
        intent: Option<Vec<String>>,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> Reply {
        keys.sort();
        let distinct = keys.windows(2).all(|w| w[0] != w[1]);
        if keys.is_empty() || keys.len() > MAX_MANY_KEYS || !distinct {
            return Reply::Error {
                code: ErrorCode::LimitExceeded,
            };
        }
        if window_ms == 0 || window_ms > self.config.max_window_ms {
            return Reply::Error {
                code: ErrorCode::InvalidWindow,
            };
        }
        let mut fresh = 0;
        for k in &keys {
            if self.over_limit(
                [
                    k.as_str(),
                    actor.id.as_str(),
                    actor.principal.as_deref().unwrap_or(""),
                ],
                &[intent.as_deref().unwrap_or(&[])],
                None,
            ) {
                return Reply::Error {
                    code: ErrorCode::LimitExceeded,
                };
            }
            fresh += usize::from(!self.records.contains_key(k));
        }
        let cap = self.config.max_records;
        if cap != 0 && self.records.len() + fresh > cap {
            return Reply::Error {
                code: ErrorCode::LimitExceeded,
            };
        }
        // Every key must be free or already this actor's (a retry gets the same token back, rule 1).
        let blockers: Vec<Blocker> = keys
            .iter()
            .filter_map(|k| {
                let rec = self.records.get(k)?;
                if rec.is_idle() || rec.owner.as_ref().is_some_and(|o| o.actor.id == actor.id) {
                    return None;
                }
                let held = rec.owner.as_ref().or(rec.suspended.as_ref());
                Some(Blocker {
                    key: k.clone(),
                    owner: held.map_or_else(|| actor.clone(), |o| o.actor.clone()),
                    expires_in_ms: held.map_or(0, |o| o.expires_at.saturating_sub(now)),
                    queue_depth: rec.queue.len(),
                })
            })
            .collect();
        if !blockers.is_empty() {
            return Reply::BusyMany { blockers };
        }
        let mut owners = Vec::with_capacity(keys.len());
        for key in keys {
            let r = self.acquire(
                key.clone(),
                actor.clone(),
                class,
                urgency,
                window_ms,
                intent.clone(),
                false,
                now,
                ev,
            );
            match r {
                Reply::Owner { token, expires_at } => owners.push(Held {
                    key,
                    token,
                    expires_at,
                }),
                // Cannot happen: the pass above proved every key free or this actor's, with the same limits as
                // `acquire`. If a later change to `acquire` adds a refusal, a panic here would kill every replica on
                // the same entry and again on each replay, so answer it instead; every node answers it the same way.
                other => {
                    debug_assert!(false, "a checked key is free: {other:?}");
                    return other;
                }
            }
        }
        Reply::Owners { owners }
    }

    fn reprioritize(
        &mut self,
        key: String,
        token: Token,
        urgency: Urgency,
        actor: Actor,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> Reply {
        let l = self.limits(&key);
        let Some(rec) = self.records.get_mut(&key).map(Arc::make_mut) else {
            return Reply::Error {
                code: ErrorCode::NotQueued,
            };
        };
        let Some(i) = rec.position(token) else {
            return Reply::Error {
                code: ErrorCode::NotQueued,
            };
        };
        let from = rec.queue[i].urgency;
        if from == urgency {
            return Reply::Ok;
        }
        let before = entries(rec, l, now, true);
        rec.queue[i].urgency = urgency;
        ev.push(Event::Reprioritized {
            seq: 0,
            key: key.clone(),
            token,
            from,
            to: urgency,
            actor,
        });
        let after = entries(rec, l, now, true);
        let by = bypass(&before, &after, token);
        ev.push(queue_event(&key, after, by));
        Reply::Ok
    }

    /// Install or remove a prefix policy. Waiters under the prefix are
    /// re-evaluated and told their new order.
    fn set_policy(
        &mut self,
        prefix: String,
        policy: Option<Policy>,
        now: Millis,
        ev: &mut Vec<Event>,
    ) {
        match policy {
            Some(p) => {
                self.policies.insert(prefix.clone(), p);
            }
            None => {
                self.policies.remove(&prefix);
            }
        }
        let mut keys: Vec<String> = self
            .records
            .iter()
            .filter(|(k, r)| k.starts_with(&prefix) && !r.queue.is_empty())
            .map(|(k, _)| k.clone())
            .collect();
        keys.sort();
        for key in keys {
            let l = self.limits(&key);
            let rec = self
                .records
                .get_mut(&key)
                .map(Arc::make_mut)
                .expect("collected above");
            mark_aged(rec, l, now);
            ev.push(queue_event(&key, entries(rec, l, now, true), None));
        }
    }

    fn observe(
        &mut self,
        key: String,
        actor: Actor,
        window_ms: Millis,
        fields: Vec<String>,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> Reply {
        if window_ms == 0 || window_ms > self.config.max_window_ms {
            return Reply::Error {
                code: ErrorCode::InvalidWindow,
            };
        }
        if self.over_limit(
            [
                key.as_str(),
                actor.id.as_str(),
                actor.principal.as_deref().unwrap_or(""),
            ],
            &[&fields],
            Some(&key),
        ) {
            return Reply::Error {
                code: ErrorCode::LimitExceeded,
            };
        }
        let max_viewers = self.config.max_viewers;
        let rec = Arc::make_mut(self.records.or_default(&key));
        if let Some(v) = rec.viewers.iter_mut().find(|v| v.actor.id == actor.id) {
            v.window_ms = window_ms;
            v.expires_at = now.saturating_add(window_ms);
            v.fields = fields;
            return Reply::Viewer {
                token: v.token,
                expires_at: v.expires_at,
            };
        }
        if rec.viewers.len() >= max_viewers {
            return Reply::Error {
                code: ErrorCode::LimitExceeded,
            };
        }
        let token = self.next_token;
        self.next_token += 1;
        rec.viewers.push(Viewer {
            token,
            actor: actor.clone(),
            window_ms,
            since: now,
            expires_at: now.saturating_add(window_ms),
            fields,
        });
        ev.push(Event::ViewerJoined {
            seq: 0,
            key,
            token,
            actor,
        });
        Reply::Viewer {
            token,
            expires_at: now.saturating_add(window_ms),
        }
    }

    fn renew(&mut self, key: &str, token: Token, now: Millis) -> Reply {
        let l = self.limits(key);
        let Some(rec) = self.records.get_mut(key).map(Arc::make_mut) else {
            return Reply::Error {
                code: ErrorCode::UnknownToken,
            };
        };
        if let Some(o) = rec.owner.as_mut().filter(|o| o.token == token) {
            o.acked = true;
            // A reservation ends when it was set to end; a heartbeat never shortens it.
            if o.reservation.is_none() {
                o.expires_at = now.saturating_add(o.window_ms);
            }
            return Reply::Owner {
                token,
                expires_at: o.expires_at,
            };
        }
        if rec.suspended.as_ref().is_some_and(|s| s.token == token) {
            return Reply::Ok;
        }
        if let Some(v) = rec.viewers.iter_mut().find(|v| v.token == token) {
            v.expires_at = now.saturating_add(v.window_ms);
            return Reply::Viewer {
                token,
                expires_at: v.expires_at,
            };
        }
        match rec.position(token) {
            Some(_) => Reply::Queued {
                token,
                position: position_of(rec, l, now, token),
            },
            None => Reply::Error {
                code: ErrorCode::UnknownToken,
            },
        }
    }

    /// Would a request with these texts or a new record break a cap? Checked before anything is created.
    fn over_limit<'a>(
        &self,
        texts: impl IntoIterator<Item = &'a str>,
        lists: &[&[String]],
        new_record_for: Option<&str>,
    ) -> bool {
        let c = &self.config;
        texts.into_iter().any(|t| t.len() > c.max_key_bytes)
            || lists.iter().any(|l| {
                l.len() > c.max_list_entries || l.iter().any(|t| t.len() > c.max_key_bytes)
            })
            || new_record_for.is_some_and(|k| {
                c.max_records != 0
                    && self.records.len() >= c.max_records
                    && !self.records.contains_key(k)
            })
    }

    fn release(
        &mut self,
        key: String,
        token: Token,
        change: Option<Change>,
        idempotency_key: Option<String>,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> Reply {
        // A release is never refused for a full table (the claim it ends would otherwise sit until its lease lapses),
        // only for a key or idempotency key that is too long to have ever been acquired.
        let held = self.records.contains_key(&key);
        if self.over_limit(
            [key.as_str(), idempotency_key.as_deref().unwrap_or("")],
            &[],
            None,
        ) || (!held && self.over_limit([], &[], Some(&key)))
        {
            return Reply::Error {
                code: ErrorCode::LimitExceeded,
            };
        }
        let rec = Arc::make_mut(self.records.or_default(&key));
        if let Some(change) = change {
            rec.version = Some(change.version.clone());
            ev.push(Event::Changed {
                seq: 0,
                key: key.clone(),
                token,
                change,
            });
        }
        if let Some(ik) = idempotency_key {
            let version = rec.version.clone();
            // The first answer for an idempotency key stands until it expires: the map is shared by every client, so
            // a later release must not rewrite what another client will read back. A retry of the same release
            // finds its own entry and leaves it as it is.
            // A full table drops the new answer, never the release.
            let room =
                self.config.max_outcomes == 0 || self.outcomes.len() < self.config.max_outcomes;
            if room || self.outcomes.contains_key(&ik) {
                self.outcomes.entry(ik).or_insert(Outcome {
                    key: key.clone(),
                    token,
                    version,
                    at: now,
                });
            }
        }
        // Release is idempotent: releasing something you no longer hold is Ok.
        self.end(&key, token, EndReason::Released, now, ev);
        Reply::Ok
    }

    fn leave(&mut self, key: &str, token: Token, now: Millis, ev: &mut Vec<Event>) -> Reply {
        if self.end(key, token, EndReason::Left, now, ev) {
            Reply::Ok
        } else {
            Reply::Error {
                code: ErrorCode::UnknownToken,
            }
        }
    }

    /// The longest total reservation on `key`: its longest matching prefix policy when that sets one, else the global value.
    fn reserve_total(&self, key: &str) -> Millis {
        self.policies
            .iter()
            .filter(|(prefix, p)| {
                key.starts_with(prefix.as_str()) && p.reserve_max_total_ms.is_some()
            })
            .max_by_key(|(prefix, _)| prefix.len())
            .and_then(|(_, p)| p.reserve_max_total_ms)
            .unwrap_or(self.config.reserve_max_total_ms)
    }

    /// `Reserve` (make the owner's lease an offline reservation) and `Extend` (move an existing one later).
    fn reserve(
        &mut self,
        key: &str,
        token: Token,
        duration_ms: Millis,
        extend: bool,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> Reply {
        if duration_ms == 0 {
            return Reply::Error {
                code: ErrorCode::InvalidWindow,
            };
        }
        let total = self.reserve_total(key);
        let cap = self.config.reserve_max_ms;
        let Some(rec) = self.records.get_mut(key).map(Arc::make_mut) else {
            return Reply::Error {
                code: ErrorCode::UnknownToken,
            };
        };
        let Some(o) = rec.owner.as_mut().filter(|o| o.token == token) else {
            let known = rec.actor_of(token).is_some();
            return Reply::Error {
                code: if known {
                    ErrorCode::NotOwner
                } else {
                    ErrorCode::UnknownToken
                },
            };
        };
        if extend && o.reservation.is_none() {
            return Reply::Error {
                code: ErrorCode::NotReserved,
            };
        }
        let first_at = o.reservation.as_ref().map_or(now, |r| r.first_at);
        let end = now
            .saturating_add(duration_ms.min(cap))
            .min(first_at.saturating_add(total))
            .max(o.expires_at);
        if end <= now {
            return Reply::Error {
                code: ErrorCode::LimitExceeded,
            };
        }
        o.acked = true;
        o.expires_at = end;
        o.reservation = Some(Reservation { first_at });
        ev.push(Event::Reserved {
            seq: 0,
            key: key.to_owned(),
            token,
            expires_at: end,
            first_at,
        });
        Reply::Owner {
            token,
            expires_at: end,
        }
    }

    fn break_hold(
        &mut self,
        key: &str,
        expect: Option<Token>,
        then: Option<Token>,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> Reply {
        let Some(rec) = self.records.get(key) else {
            return Reply::Error {
                code: ErrorCode::UnknownToken,
            };
        };
        let Some(o) = rec
            .owner
            .as_ref()
            .filter(|o| expect.is_none_or(|t| t == o.token))
        else {
            return Reply::Error {
                code: ErrorCode::UnknownToken,
            };
        };
        if then.is_some_and(|t| rec.position(t).is_none()) {
            return Reply::Error {
                code: ErrorCode::NotQueued,
            };
        }
        let token = o.token;
        self.end_then(key, token, EndReason::Broken, then, now, ev);
        Reply::Ok
    }

    /// A queued claim asks the owner to go ahead (ADR 0013). Changes no order and no ownership.
    #[allow(clippy::too_many_arguments)]
    fn request_turn(
        &mut self,
        key: String,
        token: Token,
        actor: Actor,
        reason: Option<String>,
        need_ms: Option<Millis>,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> Reply {
        let l = self.limits(&key);
        let (ttl, gap, max) = (
            self.config.request_ttl_ms,
            self.config.request_gap_ms,
            self.config.max_reason_bytes,
        );
        let Some(rec) = self.records.get_mut(&key).map(Arc::make_mut) else {
            return Reply::Error {
                code: ErrorCode::NotQueued,
            };
        };
        let Some(i) = rec.position(token) else {
            return Reply::Error {
                code: ErrorCode::NotQueued,
            };
        };
        if reason.as_ref().is_some_and(|r| r.len() > max)
            || actor.id.len() > self.config.max_key_bytes
            || rec.queue[i]
                .asked_at
                .is_some_and(|a| now < a.saturating_add(gap))
        {
            return Reply::Error {
                code: ErrorCode::LimitExceeded,
            };
        }
        let request = TurnRequest {
            actor: actor.id,
            reason,
            need_ms,
            at: now,
            expires_at: now.saturating_add(ttl),
        };
        rec.queue[i].request = Some(request.clone());
        rec.queue[i].asked_at = Some(now);
        ev.push(Event::TurnRequested {
            seq: 0,
            key: key.clone(),
            token,
            request,
        });
        ev.push(queue_event(&key, entries(rec, l, now, true), None));
        // The request lapses by itself: the next tick has to look at it by then, not at the owner's end.
        self.next_due = self.next_due.min(now.saturating_add(ttl));
        Reply::Ok
    }

    /// The owner turns down waiter `to`'s request; only clears it and tells the waiter.
    fn decline_turn(
        &mut self,
        key: String,
        token: Token,
        to: Token,
        note: Option<String>,
        ev: &mut Vec<Event>,
    ) -> Reply {
        let max = self.config.max_reason_bytes;
        let l = self.limits(&key);
        let clock = self.clock;
        let Some(rec) = self.records.get_mut(&key).map(Arc::make_mut) else {
            return Reply::Error {
                code: ErrorCode::NotOwner,
            };
        };
        let Some(owner) = rec.owner.as_ref().filter(|o| o.token == token) else {
            return Reply::Error {
                code: ErrorCode::NotOwner,
            };
        };
        if note.as_ref().is_some_and(|n| n.len() > max) {
            return Reply::Error {
                code: ErrorCode::LimitExceeded,
            };
        }
        let actor = owner.actor.clone();
        let Some(i) = rec.position(to).filter(|&i| rec.queue[i].request.is_some()) else {
            return Reply::Error {
                code: ErrorCode::NotQueued,
            };
        };
        rec.queue[i].request = None;
        ev.push(Event::TurnDeclined {
            seq: 0,
            key: key.clone(),
            token: to,
            actor,
            note,
        });
        ev.push(queue_event(&key, entries(rec, l, clock, true), None));
        Reply::Ok
    }

    /// Open requests under `prefix`, oldest first (administrator view).
    pub fn requests(&self, prefix: &str, now: Millis) -> Vec<OpenRequest> {
        let mut out: Vec<OpenRequest> = Vec::new();
        for (k, r) in self.records.iter() {
            if !k.starts_with(prefix) {
                continue;
            }
            for c in &r.queue {
                let Some(q) = &c.request else { continue };
                out.push(OpenRequest {
                    key: k.clone(),
                    token: c.token,
                    waiter: c.actor.id.clone(),
                    request: q.clone(),
                    owner: r.owner.as_ref().map(|o| o.actor.id.clone()),
                    reserved_ms_left: r
                        .owner
                        .as_ref()
                        .filter(|o| o.reservation.is_some())
                        .map(|o| o.expires_at.saturating_sub(now)),
                });
            }
        }
        out.sort_by(|a, b| (a.request.at, &a.key, a.token).cmp(&(b.request.at, &b.key, b.token)));
        out
    }

    fn delegate(
        &mut self,
        key: &str,
        token: Token,
        to: Token,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> Reply {
        let l = self.limits(key);
        let Some(rec) = self.records.get_mut(key).map(Arc::make_mut) else {
            return Reply::Error {
                code: ErrorCode::NotOwner,
            };
        };
        if rec.owner.as_ref().is_none_or(|o| o.token != token) {
            return Reply::Error {
                code: ErrorCode::NotOwner,
            };
        }
        if rec.owner.as_ref().is_some_and(|o| o.reservation.is_some()) {
            return Reply::Error {
                code: ErrorCode::Reserved,
            };
        }
        if rec.suspended.is_some() {
            return Reply::Error {
                code: ErrorCode::NestedDelegation,
            };
        }
        let Some(i) = rec.position(to) else {
            return Reply::Error {
                code: ErrorCode::NotQueued,
            };
        };
        let mut delegate = rec.queue.remove(i).expect("position is in range");
        rec.suspended = rec.owner.take();
        let answered = grant(&mut delegate, now, false);
        ev.push(granted(key, &delegate, None, answered));
        ev.push(queue_event(key, entries(rec, l, now, true), None));
        rec.owner = Some(delegate);
        Reply::Ok
    }

    fn tick(&mut self, now: Millis, sweep: bool, ev: &mut Vec<Event>) {
        if now >= self.next_due {
            let mut lapsed: Vec<(String, Token, EndReason)> = Vec::new();
            let mut stale: Vec<(String, Token)> = Vec::new();
            let mut unasked: Vec<String> = Vec::new();
            let mut next = Millis::MAX;
            for (k, r) in self.records.iter() {
                if let Some(o) = &r.owner {
                    if o.expires_at <= now {
                        let reason = if o.acked {
                            EndReason::Expired
                        } else {
                            EndReason::NotAcked
                        };
                        lapsed.push((k.clone(), o.token, reason));
                    } else {
                        next = next.min(o.expires_at);
                    }
                }
                let mut lapsed_req = false;
                for q in r.queue.iter().filter_map(|c| c.request.as_ref()) {
                    if q.expires_at <= now {
                        lapsed_req = true;
                    } else {
                        next = next.min(q.expires_at);
                    }
                }
                if lapsed_req {
                    unasked.push(k.clone());
                }
                for v in &r.viewers {
                    if v.expires_at <= now {
                        stale.push((k.clone(), v.token));
                    } else {
                        next = next.min(v.expires_at);
                    }
                }
            }
            // Records come in shard order; the events go out in key order, as they always have.
            lapsed.sort_by(|a, b| a.0.cmp(&b.0));
            stale.sort_by(|a, b| a.0.cmp(&b.0));
            unasked.sort();
            let from = ev.len();
            for (key, token, reason) in lapsed {
                self.end(&key, token, reason, now, ev);
            }
            for (key, token) in stale {
                self.end(&key, token, EndReason::Expired, now, ev);
            }
            for key in unasked {
                self.lapse_requests(&key, now, ev);
            }
            // Ending an owner may have promoted a waiter or reverted a delegation: those leases are new.
            for e in &ev[from..] {
                if let Event::Granted { expires_at, .. } | Event::Reverted { expires_at, .. } = e {
                    next = next.min(*expires_at);
                }
            }
            self.next_due = next;
        }
        if sweep {
            self.age_queues(now, ev);
            self.records.retain(|r| !r.is_empty());
            let ttl = self.config.outcome_ttl_ms;
            self.outcomes.retain(|_, o| now.saturating_sub(o.at) < ttl);
        }
    }

    /// Drop the requests of `key` whose time is up and tell the queue.
    fn lapse_requests(&mut self, key: &str, now: Millis, ev: &mut Vec<Event>) {
        let l = self.limits(key);
        let Some(rec) = self.records.get_mut(key).map(Arc::make_mut) else {
            return;
        };
        let mut any = false;
        for c in rec.queue.iter_mut() {
            if c.request.as_ref().is_some_and(|q| q.expires_at <= now) {
                c.request = None;
                any = true;
            }
        }
        if any {
            ev.push(queue_event(key, entries(rec, l, now, true), None));
        }
    }

    /// Report the moment a waiter ages to `High`. Ordering itself checks the
    /// clock, so this only tells people; it never changes who goes next.
    fn age_queues(&mut self, now: Millis, ev: &mut Vec<Event>) {
        let mut keys: Vec<String> = self
            .records
            .iter()
            .filter(|(_, r)| !r.queue.is_empty())
            .map(|(k, _)| k.clone())
            .collect();
        keys.sort();
        for key in keys {
            let l = self.limits(&key);
            let rec = self
                .records
                .get_mut(&key)
                .map(Arc::make_mut)
                .expect("collected above");
            let before = entries(rec, l, now, false);
            let newly = mark_aged(rec, l, now);
            let Some(&first) = newly.first() else {
                continue;
            };
            let after = entries(rec, l, now, false);
            let by = bypass(&before, &after, first);
            ev.push(queue_event(&key, after, by));
        }
    }

    /// Remove `token` from `key` in whatever role it has. Returns false if the
    /// token held no role.
    fn end(
        &mut self,
        key: &str,
        token: Token,
        reason: EndReason,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> bool {
        self.end_then(key, token, reason, None, now, ev)
    }

    /// [`Self::end`], where `then` (a queued token) is promoted next if the owner's hold ended.
    fn end_then(
        &mut self,
        key: &str,
        token: Token,
        reason: EndReason,
        then: Option<Token>,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> bool {
        let l = self.limits(key);
        let Some(rec) = self.records.get_mut(key).map(Arc::make_mut) else {
            return false;
        };
        let found = if rec.owner.as_ref().is_some_and(|o| o.token == token) {
            let old = rec.owner.take().expect("checked above");
            ev.push(Event::Ended {
                seq: 0,
                key: key.to_owned(),
                token,
                reason,
            });
            if old.cut_in {
                rec.cutin_spent_ms += now.saturating_sub(old.since);
            }
            if let Some(mut back) = rec.suspended.take() {
                back.acked = true;
                back.expires_at = now.saturating_add(back.window_ms);
                ev.push(Event::Reverted {
                    seq: 0,
                    key: key.to_owned(),
                    token: back.token,
                    expires_at: back.expires_at,
                });
                rec.owner = Some(back);
            } else {
                promote(key, rec, l, now, then, ev);
            }
            true
        } else if rec.suspended.as_ref().is_some_and(|s| s.token == token) {
            // Delegator walked away while its delegate works: no revert.
            rec.suspended = None;
            ev.push(Event::Ended {
                seq: 0,
                key: key.to_owned(),
                token,
                reason,
            });
            true
        } else if let Some(i) = rec.position(token) {
            rec.queue.remove(i);
            ev.push(Event::Ended {
                seq: 0,
                key: key.to_owned(),
                token,
                reason,
            });
            ev.push(queue_event(key, entries(rec, l, now, true), None));
            true
        } else if let Some(i) = rec.viewers.iter().position(|v| v.token == token) {
            rec.viewers.remove(i);
            ev.push(Event::ViewerLeft {
                seq: 0,
                key: key.to_owned(),
                token,
                reason,
            });
            true
        } else {
            false
        };
        if rec.is_empty() {
            self.records.remove(key);
        }
        found
    }
}

/// Start `c`'s lease. Returns the request for a turn it had open, which this grant answers.
fn grant(c: &mut Claim, now: Millis, cut_in: bool) -> Option<TurnRequest> {
    c.since = now;
    c.expires_at = now.saturating_add(c.window_ms);
    c.acked = false;
    c.cut_in = cut_in;
    c.request.take()
}

fn granted(key: &str, c: &Claim, why: Option<Why>, request: Option<TurnRequest>) -> Event {
    Event::Granted {
        seq: 0,
        key: key.to_owned(),
        token: c.token,
        expires_at: c.expires_at,
        cut_in: c.cut_in,
        why,
        request,
    }
}

/// Cap and aging in force for one key (global config or its prefix policy).
#[derive(Clone, Copy)]
struct Limits {
    cap: Millis,
    age: Millis,
}

/// Urgency after aging. With `live`, the clock decides; without it only the
/// recorded `aged` flag does (used by `Tick` to detect the moment of aging).
fn effective(c: &Claim, l: Limits, now: Millis, live: bool) -> Urgency {
    let aged = c.aged || (live && l.age > 0 && now.saturating_sub(c.since) >= l.age);
    if c.urgency == Urgency::High || aged {
        Urgency::High
    } else {
        Urgency::Normal
    }
}

/// Flag waiters that have aged to `High`; returns their tokens.
fn mark_aged(rec: &mut Record, l: Limits, now: Millis) -> Vec<Token> {
    if l.age == 0 {
        return Vec::new();
    }
    rec.queue
        .iter_mut()
        .filter(|c| !c.aged && now.saturating_sub(c.since) >= l.age)
        .map(|c| {
            c.aged = true;
            c.token
        })
        .collect()
}

/// The waiters in the order they would be promoted: highest effective urgency
/// first; within a level, `Short` work ahead while the cut-in budget lasts;
/// then arrival order. The first entry is exactly what `promote` picks.
fn entries(rec: &Record, l: Limits, now: Millis, live: bool) -> Vec<QueueEntry> {
    let eff: Vec<Urgency> = rec
        .queue
        .iter()
        .map(|c| effective(c, l, now, live))
        .collect();
    let budget = rec.cutin_spent_ms < l.cap;
    let mut order: Vec<usize> = (0..rec.queue.len()).collect();
    order.sort_by_key(|&i| {
        let short = budget && rec.queue[i].class == WorkClass::Short;
        (std::cmp::Reverse(eff[i]), !short, i)
    });
    order
        .into_iter()
        .map(|i| {
            let c = &rec.queue[i];
            let jumps = budget && c.class == WorkClass::Short && (0..i).any(|j| eff[j] == eff[i]);
            let why = if jumps {
                Why::CutIn
            } else if c.urgency == Urgency::High {
                Why::Urgent
            } else if eff[i] == Urgency::High {
                Why::Aged
            } else {
                Why::Fifo
            };
            QueueEntry {
                token: c.token,
                actor: c.actor.id.clone(),
                class: c.class,
                urgency: c.urgency,
                effective: eff[i],
                why,
                intent: c.intent.clone(),
                request: c.request.clone(),
            }
        })
        .collect()
}

fn position_of(rec: &Record, l: Limits, now: Millis, token: Token) -> usize {
    entries(rec, l, now, true)
        .iter()
        .position(|e| e.token == token)
        .map_or(rec.queue.len(), |i| i + 1)
}

/// Who `token` now sits ahead of that it did not before, if anyone.
fn bypass(before: &[QueueEntry], after: &[QueueEntry], token: Token) -> Option<Bypass> {
    let now_at = after.iter().position(|e| e.token == token)?;
    let was_at = before
        .iter()
        .position(|e| e.token == token)
        .unwrap_or(before.len());
    let over: Vec<Token> = after[now_at + 1..]
        .iter()
        .map(|e| e.token)
        .filter(|t| {
            before
                .iter()
                .position(|e| e.token == *t)
                .is_some_and(|p| p < was_at)
        })
        .collect();
    (!over.is_empty()).then(|| Bypass {
        token,
        why: after[now_at].why,
        over,
    })
}

fn queue_event(key: &str, queue: Vec<QueueEntry>, bypassed_by: Option<Bypass>) -> Event {
    Event::QueueChanged {
        seq: 0,
        key: key.to_owned(),
        depth: queue.len(),
        queue,
        bypassed_by,
    }
}

/// Hand the free key to the next waiter. Highest effective urgency goes
/// first. Within that level, the first `Short` waiter cuts in ahead of the
/// level's head while the cut-in budget lasts; otherwise the head goes.
fn promote(
    key: &str,
    rec: &mut Record,
    l: Limits,
    now: Millis,
    then: Option<Token>,
    ev: &mut Vec<Event>,
) {
    if rec.queue.is_empty() {
        rec.cutin_spent_ms = 0;
        return;
    }
    let eff: Vec<Urgency> = rec
        .queue
        .iter()
        .map(|c| effective(c, l, now, true))
        .collect();
    let top = eff.iter().copied().max().expect("queue is non-empty");
    let level: Vec<usize> = (0..eff.len()).filter(|&i| eff[i] == top).collect();
    let head = level[0];
    let short = if rec.cutin_spent_ms < l.cap {
        level
            .iter()
            .copied()
            .find(|&i| rec.queue[i].class == WorkClass::Short)
    } else {
        None
    };
    let named = then.and_then(|t| rec.position(t));
    let (i, why) = match short {
        _ if named.is_some() => (named.expect("checked"), Why::Admin),
        Some(i) if i != head => (i, Why::CutIn),
        _ if rec.queue[head].urgency == Urgency::High => (head, Why::Urgent),
        _ if top == Urgency::High => (head, Why::Aged),
        _ => (head, Why::Fifo),
    };
    // The budget resets once the overall FIFO head has had its turn. An urgent
    // jump neither spends nor resets it.
    if why != Why::CutIn && i == 0 {
        rec.cutin_spent_ms = 0;
    }
    let mut next = rec.queue.remove(i).expect("index is in range");
    let answered = grant(&mut next, now, why == Why::CutIn);
    ev.push(granted(key, &next, Some(why), answered));
    ev.push(queue_event(key, entries(rec, l, now, true), None));
    rec.owner = Some(next);
}

#[cfg(test)]
mod random;
mod records;
#[cfg(test)]
mod tests;
