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
}

impl Record {
    fn is_idle(&self) -> bool {
        self.owner.is_none() && self.suspended.is_none() && self.queue.is_empty()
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
pub struct Config {
    /// Max cumulative cut-in hold time per key before strict FIFO resumes.
    pub cutin_cap_ms: Millis,
    /// How long idempotency outcomes are kept.
    pub outcome_ttl_ms: Millis,
    /// Max waiters per key.
    pub max_queue: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            cutin_cap_ms: 2_000,
            outcome_ttl_ms: 24 * 3_600_000,
            max_queue: 1_024,
        }
    }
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
        window_ms: Millis,
        #[serde(default)]
        intent: Option<Vec<String>>,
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
    /// Expire lapsed leases and old outcomes.
    Tick,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Owner { token: Token, expires_at: Millis },
    Queued { token: Token, position: usize },
    Ok,
    Error { code: ErrorCode },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidWindow,
    QueueFull,
    UnknownToken,
    NotOwner,
    NotQueued,
    NestedDelegation,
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
}

/// Something subscribers of a key should hear about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// `token` now owns `key` and must renew before `expires_at`.
    Granted {
        key: String,
        token: Token,
        expires_at: Millis,
        cut_in: bool,
    },
    /// The delegator `token` owns `key` again.
    Reverted {
        key: String,
        token: Token,
        expires_at: Millis,
    },
    Ended {
        key: String,
        token: Token,
        reason: EndReason,
    },
    Changed {
        key: String,
        token: Token,
        change: Change,
    },
    QueueChanged {
        key: String,
        depth: usize,
    },
}

impl Event {
    pub fn key(&self) -> &str {
        match self {
            Event::Granted { key, .. }
            | Event::Reverted { key, .. }
            | Event::Ended { key, .. }
            | Event::Changed { key, .. }
            | Event::QueueChanged { key, .. } => key,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Engine {
    pub config: Config,
    next_token: Token,
    records: BTreeMap<String, Record>,
    outcomes: BTreeMap<String, Outcome>,
}

impl Engine {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            next_token: 1,
            ..Default::default()
        }
    }

    pub fn status(&self, key: &str) -> Option<&Record> {
        self.records.get(key)
    }

    pub fn outcome(&self, idempotency_key: &str) -> Option<&Outcome> {
        self.outcomes.get(idempotency_key)
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn apply(&mut self, cmd: Command, now: Millis) -> (Reply, Vec<Event>) {
        let mut ev = Vec::new();
        let reply = match cmd {
            Command::Acquire {
                key,
                actor,
                class,
                window_ms,
                intent,
            } => self.acquire(key, actor, class, window_ms, intent, now, &mut ev),
            Command::Renew { key, token } => self.renew(&key, token, now),
            Command::Release {
                key,
                token,
                change,
                idempotency_key,
            } => self.release(key, token, change, idempotency_key, now, &mut ev),
            Command::Leave { key, token } => self.leave(&key, token, now, &mut ev),
            Command::Delegate { key, token, to } => self.delegate(&key, token, to, now, &mut ev),
            Command::Tick => {
                self.tick(now, &mut ev);
                Reply::Ok
            }
        };
        (reply, ev)
    }

    #[allow(clippy::too_many_arguments)]
    fn acquire(
        &mut self,
        key: String,
        actor: Actor,
        class: WorkClass,
        window_ms: Millis,
        intent: Option<Vec<String>>,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> Reply {
        if window_ms == 0 {
            return Reply::Error {
                code: ErrorCode::InvalidWindow,
            };
        }
        let rec = self.records.entry(key.clone()).or_default();

        // Retried acquire by an actor already holding or waiting: same answer.
        if let Some(o) = rec.owner.as_mut().filter(|o| o.actor.id == actor.id) {
            o.acked = true;
            o.expires_at = now + o.window_ms;
            return Reply::Owner {
                token: o.token,
                expires_at: o.expires_at,
            };
        }
        if let Some(i) = rec.queue.iter().position(|c| c.actor.id == actor.id) {
            return Reply::Queued {
                token: rec.queue[i].token,
                position: i + 1,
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
        };
        if rec.is_idle() {
            self.next_token += 1;
            claim.expires_at = now + window_ms;
            rec.owner = Some(claim);
            return Reply::Owner {
                token,
                expires_at: now + window_ms,
            };
        }
        if rec.queue.len() >= self.config.max_queue {
            return Reply::Error {
                code: ErrorCode::QueueFull,
            };
        }
        self.next_token += 1;
        rec.queue.push_back(claim);
        ev.push(Event::QueueChanged {
            key,
            depth: rec.queue.len(),
        });
        Reply::Queued {
            token,
            position: rec.queue.len(),
        }
    }

    fn renew(&mut self, key: &str, token: Token, now: Millis) -> Reply {
        let Some(rec) = self.records.get_mut(key) else {
            return Reply::Error {
                code: ErrorCode::UnknownToken,
            };
        };
        if let Some(o) = rec.owner.as_mut().filter(|o| o.token == token) {
            o.acked = true;
            o.expires_at = now + o.window_ms;
            return Reply::Owner {
                token,
                expires_at: o.expires_at,
            };
        }
        if rec.suspended.as_ref().is_some_and(|s| s.token == token) {
            return Reply::Ok;
        }
        match rec.position(token) {
            Some(i) => Reply::Queued {
                token,
                position: i + 1,
            },
            None => Reply::Error {
                code: ErrorCode::UnknownToken,
            },
        }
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
        let rec = self.records.entry(key.clone()).or_default();
        if let Some(change) = change {
            rec.version = Some(change.version.clone());
            ev.push(Event::Changed {
                key: key.clone(),
                token,
                change,
            });
        }
        if let Some(ik) = idempotency_key {
            let version = rec.version.clone();
            self.outcomes.insert(
                ik,
                Outcome {
                    key: key.clone(),
                    token,
                    version,
                    at: now,
                },
            );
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

    fn delegate(
        &mut self,
        key: &str,
        token: Token,
        to: Token,
        now: Millis,
        ev: &mut Vec<Event>,
    ) -> Reply {
        let Some(rec) = self.records.get_mut(key) else {
            return Reply::Error {
                code: ErrorCode::NotOwner,
            };
        };
        if !rec.owner.as_ref().is_some_and(|o| o.token == token) {
            return Reply::Error {
                code: ErrorCode::NotOwner,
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
        grant(&mut delegate, now, false);
        ev.push(granted(key, &delegate));
        ev.push(Event::QueueChanged {
            key: key.to_owned(),
            depth: rec.queue.len(),
        });
        rec.owner = Some(delegate);
        Reply::Ok
    }

    fn tick(&mut self, now: Millis, ev: &mut Vec<Event>) {
        let lapsed: Vec<(String, Token, EndReason)> = self
            .records
            .iter()
            .filter_map(|(k, r)| {
                let o = r.owner.as_ref()?;
                (o.expires_at <= now).then(|| {
                    let reason = if o.acked {
                        EndReason::Expired
                    } else {
                        EndReason::NotAcked
                    };
                    (k.clone(), o.token, reason)
                })
            })
            .collect();
        for (key, token, reason) in lapsed {
            self.end(&key, token, reason, now, ev);
        }
        self.records.retain(|_, r| !r.is_idle());
        let ttl = self.config.outcome_ttl_ms;
        self.outcomes.retain(|_, o| now.saturating_sub(o.at) < ttl);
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
        let cap = self.config.cutin_cap_ms;
        let Some(rec) = self.records.get_mut(key) else {
            return false;
        };
        let found = if rec.owner.as_ref().is_some_and(|o| o.token == token) {
            let old = rec.owner.take().expect("checked above");
            ev.push(Event::Ended {
                key: key.to_owned(),
                token,
                reason,
            });
            if old.cut_in {
                rec.cutin_spent_ms += now.saturating_sub(old.since);
            }
            if let Some(mut back) = rec.suspended.take() {
                back.acked = true;
                back.expires_at = now + back.window_ms;
                ev.push(Event::Reverted {
                    key: key.to_owned(),
                    token: back.token,
                    expires_at: back.expires_at,
                });
                rec.owner = Some(back);
            } else {
                promote(key, rec, cap, now, ev);
            }
            true
        } else if rec.suspended.as_ref().is_some_and(|s| s.token == token) {
            // Delegator walked away while its delegate works: no revert.
            rec.suspended = None;
            ev.push(Event::Ended {
                key: key.to_owned(),
                token,
                reason,
            });
            true
        } else if let Some(i) = rec.position(token) {
            rec.queue.remove(i);
            ev.push(Event::Ended {
                key: key.to_owned(),
                token,
                reason,
            });
            ev.push(Event::QueueChanged {
                key: key.to_owned(),
                depth: rec.queue.len(),
            });
            true
        } else {
            false
        };
        if rec.is_idle() {
            self.records.remove(key);
        }
        found
    }
}

fn grant(c: &mut Claim, now: Millis, cut_in: bool) {
    c.since = now;
    c.expires_at = now + c.window_ms;
    c.acked = false;
    c.cut_in = cut_in;
}

fn granted(key: &str, c: &Claim) -> Event {
    Event::Granted {
        key: key.to_owned(),
        token: c.token,
        expires_at: c.expires_at,
        cut_in: c.cut_in,
    }
}

/// Hand the free key to the next waiter: the first `Short` waiter if the
/// cut-in budget allows, otherwise the FIFO head.
fn promote(key: &str, rec: &mut Record, cap: Millis, now: Millis, ev: &mut Vec<Event>) {
    if rec.queue.is_empty() {
        rec.cutin_spent_ms = 0;
        return;
    }
    let cut = if rec.cutin_spent_ms < cap {
        rec.queue
            .iter()
            .position(|c| c.class == WorkClass::Short)
            .filter(|&i| i > 0)
    } else {
        None
    };
    let mut next = match cut {
        Some(i) => rec.queue.remove(i).expect("position is in range"),
        None => {
            rec.cutin_spent_ms = 0;
            rec.queue.pop_front().expect("queue is non-empty")
        }
    };
    grant(&mut next, now, cut.is_some());
    ev.push(granted(key, &next));
    ev.push(Event::QueueChanged {
        key: key.to_owned(),
        depth: rec.queue.len(),
    });
    rec.owner = Some(next);
}

#[cfg(test)]
mod tests;
