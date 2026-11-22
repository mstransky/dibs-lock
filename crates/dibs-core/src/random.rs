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
/// arrival order exactly.
struct Run {
    rng: Rng,
    fifo: bool,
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
            return match self.rng.below(10) {
                0..=4 => Command::Acquire {
                    key,
                    actor: self.actor(),
                    class: WorkClass::Long,
                    urgency: Urgency::Normal,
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
                }),
            },
            _ => Command::Tick,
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

fn config(fifo: bool) -> Config {
    Config {
        max_queue: 4,
        cutin_cap_ms: 1_000,
        age_to_high_ms: if fifo { 0 } else { 2_000 },
        outcome_ttl_ms: 5_000,
        change_log_ttl_ms: 5_000,
        ..Config::default()
    }
}

fn check_seed(seed: u64, fifo: bool, steps: usize) {
    let mut run = Run {
        rng: Rng(seed),
        fifo,
        now: 0,
        seen: Vec::new(),
    };
    let mut e = Engine::new(config(fifo));
    let mut twin = e.clone();
    let mut ended: HashSet<Token> = HashSet::new();
    let mut last_seq: HashMap<String, u64> = HashMap::new();
    let mut last_grant: HashMap<String, Token> = HashMap::new();
    for step in 0..steps {
        let at = |what: &str| format!("seed {seed} fifo={fifo} step {step}: {what}");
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
        let (reply, events) = e.apply(cmd.clone(), run.now);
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
                Event::Granted { key, token, .. } if fifo => {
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
        "seed {seed} fifo={fifo}: the engines ended in different states"
    );
}

#[test]
fn random_sequences_keep_the_rules() {
    for seed in 0..100 {
        check_seed(seed, false, 600);
    }
}

#[test]
fn random_sequences_without_cut_in_grant_in_arrival_order() {
    for seed in 0..100 {
        check_seed(seed, true, 600);
    }
}
