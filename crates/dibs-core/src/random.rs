//! Randomised command sequences checked against the rules, not against examples.
//!
//! Seeded and dependency-free, so a failure prints the seed and step and replays exactly. Two kinds of check run
//! after every command:
//! - invariants of the state: one owner and unique tokens per key, no token comes back after it ended, no waiter
//!   without an owner, `seq` only goes up, nothing is left past its lease after a tick;
//! - a differential check: a second engine is reloaded from its JSON snapshot before every tick (so `next_due` is 0
//!   and the tick scans everything) and must give the same replies, the same events and the same final state as the
//!   engine that keeps its expiry bound.
use super::*;
use std::collections::{HashMap, HashSet};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

const KEYS: [&str; 3] = ["k/1", "k/2", "j/1"];
const ACTORS: [(&str, ActorKind); 5] = [
    ("a", ActorKind::Human),
    ("b", ActorKind::Assisted),
    ("c", ActorKind::Autonomous),
    ("d", ActorKind::Code),
    ("e", ActorKind::Human),
];

/// `fifo`: only plain long, normal-urgency acquires, no aging, delegation or reprioritizing, so grants must follow
/// arrival order exactly. `urgent` (with `fifo`) lets some acquires be high urgency, which go ahead of every normal
/// waiter and behind earlier high ones.
struct Run {
    rng: Rng,
    fifo: bool,
    urgent: bool,
    /// With `fifo`: some acquires are short work, which may cut in under the budget.
    cut_in: bool,
    /// With `fifo`: waiters age to high urgency and prefix policies come and go.
    aging: bool,
    /// With `fifo`: owners delegate to waiters, and actors observe keys (viewers).
    social: bool,
    now: Millis,
    seen: Vec<Token>,
}

impl Run {
    fn actor(&mut self) -> Actor {
        let (id, kind) = ACTORS[self.rng.below(ACTORS.len() as u64) as usize];
        Actor {
            id: id.into(),
            kind,
            principal: None,
        }
    }

    fn key(&mut self) -> String {
        KEYS[self.rng.below(KEYS.len() as u64) as usize].into()
    }

    fn token(&mut self) -> Token {
        if self.seen.is_empty() || self.rng.chance(8) {
            return self.rng.below(self.seen.len() as u64 + 8) + 1;
        }
        self.seen[self.rng.below(self.seen.len() as u64) as usize]
    }

    fn urgency(&mut self) -> Urgency {
        if self.rng.chance(50) {
            Urgency::High
        } else {
            Urgency::Normal
        }
    }

    fn command(&mut self) -> Command {
        let key = self.key();
        let window_ms = 50 + self.rng.below(1_500);
        if self.fifo {
            if self.aging && self.rng.chance(4) {
                return Command::SetPolicy {
                    prefix: "k/".into(),
                    policy: self.rng.chance(70).then(|| Policy {
                        cutin_cap_ms: self.rng.chance(60).then(|| self.rng.below(3_000)),
                        age_to_high_ms: self.rng.chance(80).then(|| self.rng.below(3_000)),
                        refuse_behind: None,
                        reserve_max_total_ms: None,
                    }),
                };
            }
            if self.social {
                match self.rng.below(100) {
                    0..=11 => {
                        return Command::Delegate {
                            key,
                            token: self.token(),
                            to: self.token(),
                        }
                    }
                    12..=25 => {
                        return Command::Observe {
                            key,
                            actor: self.actor(),
                            window_ms,
                            fields: vec![],
                        }
                    }
                    _ => {}
                }
            }
            return match self.rng.below(10) {
                0..=4 => Command::Acquire {
                    key,
                    actor: self.actor(),
                    class: if self.cut_in && self.rng.chance(40) {
                        WorkClass::Short
                    } else {
                        WorkClass::Long
                    },
                    urgency: if self.urgent && self.rng.chance(35) {
                        Urgency::High
                    } else {
                        Urgency::Normal
                    },
                    window_ms,
                    intent: None,
                    wait: true,
                },
                5..=6 => Command::Renew {
                    key,
                    token: self.token(),
                },
                7 => Command::Release {
                    key,
                    token: self.token(),
                    change: None,
                    idempotency_key: None,
                },
                8 => Command::Leave {
                    key,
                    token: self.token(),
                },
                _ => Command::Tick,
            };
        }
        match self.rng.below(100) {
            0..=29 => Command::Acquire {
                key,
                actor: self.actor(),
                class: if self.rng.chance(40) {
                    WorkClass::Short
                } else {
                    WorkClass::Long
                },
                urgency: if self.rng.chance(20) {
                    Urgency::High
                } else {
                    Urgency::Normal
                },
                window_ms,
                intent: None,
                wait: self.rng.chance(80),
            },
            30..=49 => Command::Renew {
                key,
                token: self.token(),
            },
            50..=61 => Command::Release {
                key,
                token: self.token(),
                change: self.rng.chance(50).then(|| Change {
                    version: format!("v{}", self.rng.below(1_000)),
                    fields: vec![],
                }),
                idempotency_key: self
                    .rng
                    .chance(30)
                    .then(|| format!("i{}", self.rng.below(20))),
            },
            62..=69 => Command::Leave {
                key,
                token: self.token(),
            },
            70..=75 => Command::Delegate {
                key,
                token: self.token(),
                to: self.token(),
            },
            76..=80 => Command::Reprioritize {
                key,
                token: self.token(),
                urgency: self.urgency(),
                actor: self.actor(),
            },
            81..=86 => Command::Observe {
                key,
                actor: self.actor(),
                window_ms,
                fields: vec![],
            },
            87..=88 => Command::SetPolicy {
                prefix: "k/".into(),
                policy: self.rng.chance(70).then(|| Policy {
                    cutin_cap_ms: Some(self.rng.below(3_000)),
                    age_to_high_ms: Some(self.rng.below(3_000)),
                    refuse_behind: None,
                    reserve_max_total_ms: None,
                }),
            },
            89..=91 => Command::Reserve {
                key,
                token: self.token(),
                duration_ms: 1 + self.rng.below(4_000),
            },
            92..=93 => Command::Extend {
                key,
                token: self.token(),
                duration_ms: 1 + self.rng.below(4_000),
            },
            94 => {
                let then = self.rng.chance(40).then(|| self.token());
                if self.rng.chance(50) {
                    Command::BreakOwner {
                        key,
                        token: self.token(),
                        then,
                        by: None,
                    }
                } else {
                    Command::Break {
                        key,
                        then,
                        by: None,
                    }
                }
            }
            95..=96 => Command::RequestTurn {
                key,
                token: self.token(),
                actor: self.actor(),
                reason: self.rng.chance(50).then(|| "why".to_string()),
                need_ms: self.rng.chance(50).then(|| self.rng.below(5_000)),
            },
            97 => Command::DeclineTurn {
                key,
                token: self.token(),
                to: self.token(),
                note: None,
            },
            98 => {
                let mut keys = vec![key];
                for _ in 0..self.rng.below(3) {
                    let k = self.key();
                    if !keys.contains(&k) {
                        keys.push(k);
                    }
                }
                Command::AcquireMany {
                    keys,
                    actor: self.actor(),
                    class: WorkClass::Long,
                    urgency: Urgency::Normal,
                    window_ms,
                    intent: None,
                }
            }
            _ => Command::Tick,
        }
    }
}

/// A second, much simpler implementation of the plain-FIFO rules, written from the protocol and not from the engine:
/// one owner and one line per key, expiry only at a tick. In `fifo` runs it must predict every reply and the owner and
/// line of every key after every command.
/// A deliberate mistake in the model, to show the random runs would notice it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Flaw {
    /// The delegator is dropped when the delegate ends, instead of getting the key back.
    NoRevert,
    /// Viewers count toward the length of the line.
    ViewersFillTheLine,
}

#[derive(Default)]
struct Model {
    flaw: Option<Flaw>,
    /// The one policy the generator installs, on the prefix `k/`: (cut-in cap, age limit).
    policy: Option<(Option<Millis>, Option<Millis>)>,
    next_token: Token,
    keys: HashMap<String, ModelKey>,
}

#[derive(Default)]
struct ModelKey {
    owner: Option<ModelClaim>,
    line: Vec<ModelClaim>,
    /// The owner that handed the key to a waiter; it gets the key back and does not expire meanwhile.
    suspended: Option<ModelClaim>,
    viewers: Vec<ModelViewer>,
    /// Time the owners that cut in have held this key since the first waiter was last served.
    spent: Millis,
}

struct ModelViewer {
    token: Token,
    actor: String,
    window: Millis,
    expires: Millis,
}

#[derive(Clone)]
struct ModelClaim {
    token: Token,
    high: bool,
    /// Flagged as aged to high urgency at a tick or a policy change (the flag stays if the age limit is raised).
    aged: bool,
    short: bool,
    /// Granted by cutting in; and when the current grant began.
    cut_in: bool,
    since: Millis,
    actor: String,
    window: Millis,
    expires: Millis,
}

/// The limits that apply to one key at one moment.
#[derive(Clone, Copy)]
struct Lim {
    cap: Millis,
    age: Millis,
    now: Millis,
}

impl ModelKey {
    fn high(w: &ModelClaim, l: Lim) -> bool {
        w.high || w.aged || (l.age > 0 && l.now - w.since >= l.age)
    }

    /// Where a waiter stands: high (or aged) first; within a level the short waiters first while the cut-in budget
    /// lasts; then arrival order (the line itself is in arrival order).
    fn position(&self, token: Token, l: Lim) -> Option<usize> {
        let budget = self.spent < l.cap;
        let mut order: Vec<&ModelClaim> = self.line.iter().collect();
        order.sort_by_key(|w| (!Self::high(w, l), !(budget && w.short)));
        order.iter().position(|w| w.token == token)
    }

    fn mark_aged(&mut self, l: Lim) {
        if l.age > 0 {
            for w in &mut self.line {
                w.aged |= l.now - w.since >= l.age;
            }
        }
    }
}

impl Model {
    fn lim(&self, key: &str, now: Millis, config: &Config) -> Lim {
        let p = self.policy.filter(|_| key.starts_with("k/"));
        Lim {
            cap: p.and_then(|p| p.0).unwrap_or(config.cutin_cap_ms),
            age: p.and_then(|p| p.1).unwrap_or(config.age_to_high_ms),
            now,
        }
    }

    fn end(&mut self, key: &str, token: Token, l: Lim) -> bool {
        let now = l.now;
        let flaw = self.flaw;
        let Some(k) = self.keys.get_mut(key) else {
            return false;
        };
        if k.owner.as_ref().is_some_and(|o| o.token == token) {
            let old = k.owner.take().unwrap();
            if old.cut_in {
                k.spent += now - old.since;
            }
            if let Some(mut back) = k.suspended.take() {
                if flaw != Some(Flaw::NoRevert) {
                    back.expires = now + back.window;
                    k.owner = Some(back);
                    return true;
                }
            }
            if k.line.is_empty() {
                k.spent = 0;
                return true;
            }
            // The next owner: within the top urgency level the first short waiter while the budget lasts, else the
            // first of the level.
            let top = k.line.iter().any(|w| ModelKey::high(w, l));
            let level: Vec<usize> = (0..k.line.len())
                .filter(|&i| ModelKey::high(&k.line[i], l) == top)
                .collect();
            let head = level[0];
            let cut = if k.spent < l.cap {
                level.iter().copied().find(|&i| k.line[i].short)
            } else {
                None
            };
            let (i, by_cut_in) = match cut {
                Some(i) if i != head => (i, true),
                _ => (head, false),
            };
            if !by_cut_in && i == 0 {
                k.spent = 0;
            }
            let mut next = k.line.remove(i);
            next.expires = now + next.window;
            next.since = now;
            next.cut_in = by_cut_in;
            k.owner = Some(next);
            return true;
        }
        if k.suspended.as_ref().is_some_and(|s| s.token == token) {
            k.suspended = None;
            return true;
        }
        if let Some(i) = k.line.iter().position(|c| c.token == token) {
            k.line.remove(i);
            return true;
        }
        if let Some(i) = k.viewers.iter().position(|v| v.token == token) {
            k.viewers.remove(i);
            return true;
        }
        false
    }

    fn apply(&mut self, cmd: &Command, now: Millis, config: &Config) -> Reply {
        let max_queue = config.max_queue;
        match cmd {
            Command::Acquire {
                key,
                actor,
                window_ms,
                urgency,
                class,
                ..
            } => {
                let lim = self.lim(key, now, config);
                let flaw = self.flaw;
                let k = self.keys.entry(key.clone()).or_default();
                if let Some(o) = k.owner.as_mut().filter(|o| o.actor == actor.id) {
                    o.expires = now + o.window;
                    return Reply::Owner {
                        token: o.token,
                        expires_at: o.expires,
                    };
                }
                if let Some(w) = k.line.iter().find(|c| c.actor == actor.id) {
                    return Reply::Queued {
                        token: w.token,
                        position: k.position(w.token, lim).unwrap() + 1,
                    };
                }
                let claim = |token| ModelClaim {
                    token,
                    high: *urgency == Urgency::High,
                    aged: false,
                    short: *class == WorkClass::Short,
                    cut_in: false,
                    since: now,
                    actor: actor.id.clone(),
                    window: *window_ms,
                    expires: now + window_ms,
                };
                if k.owner.is_none() {
                    self.next_token += 1;
                    let c = claim(self.next_token);
                    let reply = Reply::Owner {
                        token: c.token,
                        expires_at: c.expires,
                    };
                    k.owner = Some(c);
                    return reply;
                }
                let viewers = if flaw == Some(Flaw::ViewersFillTheLine) {
                    k.viewers.len()
                } else {
                    0
                };
                if k.line.len() + viewers >= max_queue {
                    return Reply::Error {
                        code: ErrorCode::QueueFull,
                    };
                }
                self.next_token += 1;
                k.line.push(claim(self.next_token));
                Reply::Queued {
                    token: self.next_token,
                    position: k.position(self.next_token, lim).unwrap() + 1,
                }
            }
            Command::Renew { key, token } => {
                let unknown = Reply::Error {
                    code: ErrorCode::UnknownToken,
                };
                let lim = self.lim(key, now, config);
                let Some(k) = self.keys.get_mut(key) else {
                    return unknown;
                };
                if let Some(o) = k.owner.as_mut().filter(|o| o.token == *token) {
                    o.expires = now + o.window;
                    return Reply::Owner {
                        token: *token,
                        expires_at: o.expires,
                    };
                }
                if k.suspended.as_ref().is_some_and(|s| s.token == *token) {
                    return Reply::Ok;
                }
                if let Some(v) = k.viewers.iter_mut().find(|v| v.token == *token) {
                    v.expires = now + v.window;
                    return Reply::Viewer {
                        token: *token,
                        expires_at: v.expires,
                    };
                }
                match k.position(*token, lim) {
                    Some(i) => Reply::Queued {
                        token: *token,
                        position: i + 1,
                    },
                    None => unknown,
                }
            }
            Command::Release { key, token, .. } => {
                self.end(key, *token, self.lim(key, now, config));
                Reply::Ok
            }
            Command::Leave { key, token } => {
                if self.end(key, *token, self.lim(key, now, config)) {
                    Reply::Ok
                } else {
                    Reply::Error {
                        code: ErrorCode::UnknownToken,
                    }
                }
            }
            Command::Delegate { key, token, to } => {
                let err = |code| Reply::Error { code };
                let Some(k) = self.keys.get_mut(key) else {
                    return err(ErrorCode::NotOwner);
                };
                if k.owner.as_ref().is_none_or(|o| o.token != *token) {
                    return err(ErrorCode::NotOwner);
                }
                if k.suspended.is_some() {
                    return err(ErrorCode::NestedDelegation);
                }
                let Some(i) = k.line.iter().position(|c| c.token == *to) else {
                    return err(ErrorCode::NotQueued);
                };
                let mut delegate = k.line.remove(i);
                delegate.expires = now + delegate.window;
                delegate.since = now;
                delegate.cut_in = false;
                k.suspended = k.owner.replace(delegate);
                Reply::Ok
            }
            Command::Observe {
                key,
                actor,
                window_ms,
                ..
            } => {
                let k = self.keys.entry(key.clone()).or_default();
                if let Some(v) = k.viewers.iter_mut().find(|v| v.actor == actor.id) {
                    v.window = *window_ms;
                    v.expires = now + window_ms;
                    return Reply::Viewer {
                        token: v.token,
                        expires_at: v.expires,
                    };
                }
                self.next_token += 1;
                k.viewers.push(ModelViewer {
                    token: self.next_token,
                    actor: actor.id.clone(),
                    window: *window_ms,
                    expires: now + window_ms,
                });
                Reply::Viewer {
                    token: self.next_token,
                    expires_at: now + window_ms,
                }
            }
            Command::Tick => {
                for k in self.keys.values_mut() {
                    k.viewers.retain(|v| v.expires > now);
                }
                let lapsed: Vec<(String, Token)> = self
                    .keys
                    .iter()
                    .filter_map(|(k, v)| {
                        v.owner
                            .as_ref()
                            .filter(|o| o.expires <= now)
                            .map(|o| (k.clone(), o.token))
                    })
                    .collect();
                for (k, t) in lapsed {
                    let l = self.lim(&k, now, config);
                    self.end(&k, t, l);
                }
                // Then the waiters that have been waiting long enough are flagged.
                let names: Vec<String> = self.keys.keys().cloned().collect();
                for k in names {
                    let l = self.lim(&k, now, config);
                    self.keys.get_mut(&k).unwrap().mark_aged(l);
                }
                Reply::Ok
            }
            Command::SetPolicy { prefix, policy } => {
                assert_eq!(prefix, "k/");
                self.policy = policy.as_ref().map(|p| (p.cutin_cap_ms, p.age_to_high_ms));
                let names: Vec<String> = self.keys.keys().cloned().collect();
                for k in names.into_iter().filter(|k| k.starts_with("k/")) {
                    let l = self.lim(&k, now, config);
                    self.keys.get_mut(&k).unwrap().mark_aged(l);
                }
                Reply::Ok
            }
            other => panic!("the model does not know {other:?}"),
        }
    }
}

fn live_tokens(r: &Record) -> Vec<Token> {
    r.owner
        .iter()
        .chain(r.suspended.iter())
        .chain(r.queue.iter())
        .map(|c| c.token)
        .chain(r.viewers.iter().map(|v| v.token))
        .collect()
}

fn config(fifo: bool, aging: bool) -> Config {
    Config {
        max_queue: 4,
        cutin_cap_ms: 1_000,
        age_to_high_ms: if fifo && !aging { 0 } else { 2_000 },
        outcome_ttl_ms: 5_000,
        change_log_ttl_ms: 5_000,
        ..Config::default()
    }
}

/// Which rules a run uses; see `Run`.
#[derive(Clone, Copy)]
struct Mode {
    fifo: bool,
    urgent: bool,
    cut_in: bool,
    aging: bool,
    social: bool,
}

fn check_seed(seed: u64, fifo: bool, urgent: bool, cut_in: bool, aging: bool, steps: usize) {
    let mode = Mode {
        fifo,
        urgent,
        cut_in,
        aging,
        social: false,
    };
    check_mode(seed, mode, steps, None);
}

fn check_mode(seed: u64, mode: Mode, steps: usize, flaw: Option<Flaw>) {
    let Mode {
        fifo,
        urgent,
        cut_in,
        aging,
        social,
    } = mode;
    let mut run = Run {
        rng: Rng(seed),
        fifo,
        urgent,
        cut_in,
        aging,
        social,
        now: 0,
        seen: Vec::new(),
    };
    let mut e = Engine::new(config(fifo, aging));
    let mut twin = e.clone();
    let mut model = Model {
        flaw,
        ..Model::default()
    };
    let mut ended: HashSet<Token> = HashSet::new();
    let mut last_seq: HashMap<String, u64> = HashMap::new();
    let mut last_grant: HashMap<String, Token> = HashMap::new();
    for step in 0..steps {
        let at = |what: &str| {
            format!("seed {seed} fifo={fifo} urgent={urgent} cut_in={cut_in} aging={aging} social={social} step {step}: {what}")
        };
        run.now += if run.rng.chance(30) {
            0
        } else {
            run.rng.below(400)
        };
        let cmd = run.command();
        let is_tick = matches!(cmd, Command::Tick);
        if is_tick {
            // The twin forgets its derived state, as a restart would, so its tick scans every record.
            let json = serde_json::to_string(&twin).unwrap();
            twin = serde_json::from_str(&json).unwrap();
        }
        let predicted = fifo.then(|| model.apply(&cmd, run.now, &e.config));
        let (reply, events) = e.apply(cmd.clone(), run.now);
        if let Some(p) = predicted {
            assert_eq!(
                reply,
                p,
                "{}",
                at(&format!(
                    "the model predicted a different reply for {cmd:?}"
                ))
            );
            for (key, k) in &model.keys {
                let r = e.status(key);
                let owner = r.and_then(|r| r.owner.as_ref()).map(|o| o.token);
                let line: Vec<Token> =
                    r.map_or(vec![], |r| r.queue.iter().map(|c| c.token).collect());
                assert_eq!(
                    owner,
                    k.owner.as_ref().map(|o| o.token),
                    "{}",
                    at(&format!(
                        "{key}: owner differs from the model after {cmd:?}"
                    ))
                );
                assert_eq!(
                    line,
                    k.line.iter().map(|c| c.token).collect::<Vec<_>>(),
                    "{}",
                    at(&format!("{key}: line differs from the model after {cmd:?}"))
                );
                assert_eq!(
                    r.and_then(|r| r.suspended.as_ref()).map(|c| c.token),
                    k.suspended.as_ref().map(|c| c.token),
                    "{}",
                    at(&format!(
                        "{key}: suspended owner differs from the model after {cmd:?}"
                    ))
                );
                let viewers: Vec<Token> =
                    r.map_or(vec![], |r| r.viewers.iter().map(|v| v.token).collect());
                assert_eq!(
                    viewers,
                    k.viewers.iter().map(|v| v.token).collect::<Vec<_>>(),
                    "{}",
                    at(&format!(
                        "{key}: viewers differ from the model after {cmd:?}"
                    ))
                );
            }
        }
        let (reply2, events2) = twin.apply(cmd.clone(), run.now);
        assert_eq!(
            reply,
            reply2,
            "{}",
            at(&format!("reply differs for {cmd:?}"))
        );
        assert_eq!(
            events,
            events2,
            "{}",
            at(&format!("events differ for {cmd:?}"))
        );

        if let Reply::Owner { token, .. }
        | Reply::Queued { token, .. }
        | Reply::Viewer { token, .. } = &reply
        {
            if !run.seen.contains(token) {
                assert!(!ended.contains(token), "{}", at("a token was issued twice"));
                run.seen.push(*token);
            }
        }
        for ev in &events {
            let seq = ev.seq();
            let prev = last_seq.insert(ev.key().to_owned(), seq).unwrap_or(0);
            assert!(
                seq > prev,
                "{}",
                at(&format!("seq went {prev} -> {seq} for {ev:?}"))
            );
            match ev {
                Event::Ended { token, .. } | Event::ViewerLeft { token, .. } => {
                    ended.insert(*token);
                }
                Event::Granted { key, token, .. }
                    if fifo && !urgent && !cut_in && !aging && !social =>
                {
                    let prev = last_grant.insert(key.clone(), *token).unwrap_or(0);
                    assert!(
                        *token > prev,
                        "{}",
                        at(&format!("{key}: granted {token} after {prev}, not FIFO"))
                    );
                }
                _ => {}
            }
        }

        let mut all = HashSet::new();
        for (key, r) in e.records() {
            for t in live_tokens(r) {
                assert!(all.insert(t), "{}", at(&format!("token {t} is live twice")));
                assert!(
                    !ended.contains(&t),
                    "{}",
                    at(&format!("token {t} is live after it ended"))
                );
            }
            if r.owner.is_none() {
                assert!(
                    r.queue.is_empty() && r.suspended.is_none(),
                    "{}",
                    at(&format!("{key}: waiters without an owner after {cmd:?}"))
                );
            }
            assert!(
                r.queue.len() <= e.config.max_queue,
                "{}",
                at("queue over max_queue")
            );
            if is_tick {
                if let Some(o) = &r.owner {
                    assert!(
                        o.expires_at > run.now,
                        "{}",
                        at(&format!("{key}: lapsed owner survived a tick"))
                    );
                }
                for v in &r.viewers {
                    assert!(
                        v.expires_at > run.now,
                        "{}",
                        at(&format!("{key}: lapsed viewer survived a tick"))
                    );
                }
            }
        }
    }
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        serde_json::to_value(&twin).unwrap(),
        "seed {seed} fifo={fifo} urgent={urgent} cut_in={cut_in} aging={aging}: the engines ended in different states"
    );
}

#[test]
fn random_sequences_keep_the_rules() {
    for seed in 0..100 {
        check_seed(seed, false, false, false, false, 600);
    }
}

#[test]
fn random_sequences_without_cut_in_grant_in_arrival_order() {
    for seed in 0..100 {
        check_seed(seed, true, false, false, false, 600);
    }
}

#[test]
fn random_sequences_with_urgent_waiters_follow_the_model() {
    for seed in 0..100 {
        check_seed(seed, true, true, false, false, 600);
    }
}

#[test]
fn random_sequences_with_cut_in_follow_the_model() {
    for seed in 0..100 {
        check_seed(seed, true, false, true, false, 600);
        check_seed(seed, true, true, true, false, 600);
    }
}

#[test]
fn random_sequences_with_aging_and_policies_follow_the_model() {
    for seed in 0..100 {
        check_seed(seed, true, false, false, true, 600);
        check_seed(seed, true, true, true, true, 600);
    }
}

#[test]
fn random_sequences_with_delegation_and_viewers_follow_the_model() {
    for seed in 0..100 {
        let plain = Mode {
            fifo: true,
            urgent: false,
            cut_in: false,
            aging: false,
            social: true,
        };
        check_mode(seed, plain, 600, None);
        let all = Mode {
            urgent: true,
            cut_in: true,
            aging: true,
            ..plain
        };
        check_mode(seed, all, 600, None);
    }
}

#[test]
fn the_model_notices_a_delegation_or_viewer_mistake() {
    let mode = Mode {
        fifo: true,
        urgent: true,
        cut_in: true,
        aging: true,
        social: true,
    };
    for flaw in [Flaw::NoRevert, Flaw::ViewersFillTheLine] {
        let caught = (0..100).any(|seed| {
            std::panic::catch_unwind(|| check_mode(seed, mode, 600, Some(flaw))).is_err()
        });
        assert!(caught, "no seed caught the flaw {flaw:?}");
    }
}
