use super::*;

const K: &str = "title/42";

fn actor(id: &str, kind: ActorKind) -> Actor {
    Actor {
        id: id.into(),
        kind,
        principal: None,
    }
}

fn acquire(
    e: &mut Engine,
    id: &str,
    kind: ActorKind,
    class: WorkClass,
    window_ms: Millis,
    now: Millis,
) -> Reply {
    e.apply(
        Command::Acquire {
            key: K.into(),
            actor: actor(id, kind),
            class,
            window_ms,
            intent: None,
        },
        now,
    )
    .0
}

fn token(r: &Reply) -> Token {
    match r {
        Reply::Owner { token, .. } | Reply::Queued { token, .. } => *token,
        other => panic!("no token in {other:?}"),
    }
}

fn owner(e: &Engine) -> Option<Token> {
    e.status(K).and_then(|r| r.owner.as_ref()).map(|o| o.token)
}

fn release(e: &mut Engine, t: Token, now: Millis) -> Vec<Event> {
    e.apply(
        Command::Release {
            key: K.into(),
            token: t,
            change: None,
            idempotency_key: None,
        },
        now,
    )
    .1
}

fn renew(e: &mut Engine, t: Token, now: Millis) -> Reply {
    e.apply(
        Command::Renew {
            key: K.into(),
            token: t,
        },
        now,
    )
    .0
}

fn engine() -> Engine {
    Engine::new(Config {
        cutin_cap_ms: 1_000,
        ..Config::default()
    })
}

#[test]
fn free_key_grants_ownership_immediately() {
    let mut e = engine();
    let r = acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        0,
    );
    assert_eq!(
        r,
        Reply::Owner {
            token: 1,
            expires_at: 30_000
        }
    );
}

#[test]
fn later_actors_queue_fifo_and_get_promoted_in_order() {
    let mut e = engine();
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        0,
    ));
    let b = acquire(&mut e, "bob", ActorKind::Human, WorkClass::Long, 30_000, 1);
    let c = acquire(
        &mut e,
        "carol",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        2,
    );
    assert!(matches!(b, Reply::Queued { position: 1, .. }));
    assert!(matches!(c, Reply::Queued { position: 2, .. }));

    let ev = release(&mut e, a, 10);
    assert!(ev
        .iter()
        .any(|x| matches!(x, Event::Granted { token: t, cut_in: false, .. } if *t == token(&b))));
    assert_eq!(owner(&e), Some(token(&b)));
    release(&mut e, token(&b), 20);
    assert_eq!(owner(&e), Some(token(&c)));
}

#[test]
fn retried_acquire_by_same_actor_is_idempotent() {
    let mut e = engine();
    let a1 = acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        0,
    );
    let a2 = acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        5,
    );
    assert_eq!(token(&a1), token(&a2));
    let b1 = acquire(&mut e, "bot", ActorKind::Code, WorkClass::Short, 500, 6);
    let b2 = acquire(&mut e, "bot", ActorKind::Code, WorkClass::Short, 500, 7);
    assert_eq!(b1, b2);
}

#[test]
fn short_work_cuts_in_ahead_of_long_fifo_head() {
    let mut e = engine();
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        0,
    ));
    let bob = token(&acquire(
        &mut e,
        "bob",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        1,
    ));
    let bot = token(&acquire(
        &mut e,
        "bot",
        ActorKind::Autonomous,
        WorkClass::Short,
        500,
        2,
    ));

    let ev = release(&mut e, a, 100);
    assert!(ev.contains(&Event::Granted {
        key: K.into(),
        token: bot,
        expires_at: 600,
        cut_in: true
    }));
    // Bot finishes; Bob, the FIFO head, is next.
    release(&mut e, bot, 150);
    assert_eq!(owner(&e), Some(bob));
}

#[test]
fn cutin_cap_restores_strict_fifo() {
    let mut e = engine(); // cap 1_000 ms
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        0,
    ));
    let bob = token(&acquire(
        &mut e,
        "bob",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        1,
    ));
    let s1 = token(&acquire(
        &mut e,
        "s1",
        ActorKind::Code,
        WorkClass::Short,
        5_000,
        2,
    ));
    let s2 = token(&acquire(
        &mut e,
        "s2",
        ActorKind::Code,
        WorkClass::Short,
        5_000,
        3,
    ));

    release(&mut e, a, 100);
    assert_eq!(owner(&e), Some(s1));
    renew(&mut e, s1, 200);
    // s1 holds for 1_200 ms, exhausting the 1_000 ms budget.
    release(&mut e, s1, 1_300);
    assert_eq!(
        owner(&e),
        Some(bob),
        "budget spent: Bob must not be skipped again"
    );
    release(&mut e, bob, 2_000);
    assert_eq!(owner(&e), Some(s2));
    assert_eq!(
        e.status(K).unwrap().cutin_spent_ms,
        0,
        "budget resets once the head had its turn"
    );
}

#[test]
fn granted_waiter_that_never_acks_is_skipped() {
    let mut e = engine();
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        0,
    ));
    let ghost = token(&acquire(
        &mut e,
        "ghost",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        1,
    ));
    let carol = token(&acquire(
        &mut e,
        "carol",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        2,
    ));

    release(&mut e, a, 10);
    assert_eq!(owner(&e), Some(ghost));
    let (_, ev) = e.apply(Command::Tick, 1_010);
    assert!(ev.contains(&Event::Ended {
        key: K.into(),
        token: ghost,
        reason: EndReason::NotAcked
    }));
    assert_eq!(owner(&e), Some(carol));
}

#[test]
fn owner_that_stops_renewing_expires_and_queue_proceeds() {
    let mut e = engine();
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    let b = token(&acquire(
        &mut e,
        "bob",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        1,
    ));
    renew(&mut e, a, 900); // extends to 1_900
    e.apply(Command::Tick, 1_500);
    assert_eq!(owner(&e), Some(a));
    let (_, ev) = e.apply(Command::Tick, 1_900);
    assert!(ev.contains(&Event::Ended {
        key: K.into(),
        token: a,
        reason: EndReason::Expired
    }));
    assert_eq!(owner(&e), Some(b));
}

#[test]
fn delegation_reverts_to_delegator() {
    let mut e = engine();
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        0,
    ));
    let bob = token(&acquire(
        &mut e,
        "bob",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        1,
    ));
    let sync = token(&acquire(
        &mut e,
        "id-sync",
        ActorKind::Code,
        WorkClass::Short,
        500,
        2,
    ));

    let (r, _) = e.apply(
        Command::Delegate {
            key: K.into(),
            token: a,
            to: sync,
        },
        10,
    );
    assert_eq!(r, Reply::Ok);
    assert_eq!(owner(&e), Some(sync));

    let ev = e
        .apply(
            Command::Release {
                key: K.into(),
                token: sync,
                change: Some(Change {
                    version: "v8".into(),
                    fields: vec!["iswc".into()],
                }),
                idempotency_key: None,
            },
            50,
        )
        .1;
    assert!(ev
        .iter()
        .any(|x| matches!(x, Event::Changed { change, .. } if change.version == "v8")));
    assert!(ev
        .iter()
        .any(|x| matches!(x, Event::Reverted { token, .. } if *token == a)));
    assert_eq!(owner(&e), Some(a), "ownership returns to Alice, not Bob");
    release(&mut e, a, 60);
    assert_eq!(owner(&e), Some(bob));
}

#[test]
fn delegation_requires_owner_and_queued_target() {
    let mut e = engine();
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        0,
    ));
    let b = token(&acquire(
        &mut e,
        "bob",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        1,
    ));
    let delegate = |e: &mut Engine, token, to| {
        e.apply(
            Command::Delegate {
                key: K.into(),
                token,
                to,
            },
            2,
        )
        .0
    };
    assert_eq!(
        delegate(&mut e, b, a),
        Reply::Error {
            code: ErrorCode::NotOwner
        }
    );
    assert_eq!(
        delegate(&mut e, a, 999),
        Reply::Error {
            code: ErrorCode::NotQueued
        }
    );
}

#[test]
fn outcome_is_recorded_even_after_lease_lapsed() {
    let mut e = engine();
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Code,
        WorkClass::Short,
        100,
        0,
    ));
    e.apply(Command::Tick, 200); // lease gone
    let (r, _) = e.apply(
        Command::Release {
            key: K.into(),
            token: a,
            change: Some(Change {
                version: "v2".into(),
                fields: vec![],
            }),
            idempotency_key: Some("write-123".into()),
        },
        210,
    );
    assert_eq!(r, Reply::Ok);
    let o = e.outcome("write-123").expect("outcome kept");
    assert_eq!(o.version.as_deref(), Some("v2"));
    assert!(e.is_empty(), "idle records are dropped");
}

#[test]
fn outcomes_expire_after_ttl() {
    let mut e = Engine::new(Config {
        outcome_ttl_ms: 1_000,
        ..Config::default()
    });
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Code,
        WorkClass::Short,
        100,
        0,
    ));
    e.apply(
        Command::Release {
            key: K.into(),
            token: a,
            change: None,
            idempotency_key: Some("w".into()),
        },
        10,
    );
    e.apply(Command::Tick, 500);
    assert!(e.outcome("w").is_some());
    e.apply(Command::Tick, 1_010);
    assert!(e.outcome("w").is_none());
}

#[test]
fn leave_removes_waiter_and_reports_depth() {
    let mut e = engine();
    acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        0,
    );
    let b = token(&acquire(
        &mut e,
        "bob",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        1,
    ));
    let (r, ev) = e.apply(
        Command::Leave {
            key: K.into(),
            token: b,
        },
        2,
    );
    assert_eq!(r, Reply::Ok);
    assert!(ev.contains(&Event::QueueChanged {
        key: K.into(),
        depth: 0
    }));
    let (r, _) = e.apply(
        Command::Leave {
            key: K.into(),
            token: b,
        },
        3,
    );
    assert_eq!(
        r,
        Reply::Error {
            code: ErrorCode::UnknownToken
        }
    );
}

#[test]
fn queue_is_bounded() {
    let mut e = Engine::new(Config {
        max_queue: 1,
        ..Config::default()
    });
    acquire(&mut e, "a", ActorKind::Human, WorkClass::Long, 1_000, 0);
    acquire(&mut e, "b", ActorKind::Human, WorkClass::Long, 1_000, 0);
    let r = acquire(&mut e, "c", ActorKind::Human, WorkClass::Long, 1_000, 0);
    assert_eq!(
        r,
        Reply::Error {
            code: ErrorCode::QueueFull
        }
    );
}

#[test]
fn zero_window_is_rejected() {
    let mut e = engine();
    let r = acquire(&mut e, "a", ActorKind::Human, WorkClass::Long, 0, 0);
    assert_eq!(
        r,
        Reply::Error {
            code: ErrorCode::InvalidWindow
        }
    );
}

#[test]
fn replaying_the_same_log_gives_the_same_state() {
    let log = [
        (
            Command::Acquire {
                key: K.into(),
                actor: actor("a", ActorKind::Human),
                class: WorkClass::Long,
                window_ms: 1_000,
                intent: None,
            },
            0,
        ),
        (
            Command::Acquire {
                key: K.into(),
                actor: actor("b", ActorKind::Code),
                class: WorkClass::Short,
                window_ms: 200,
                intent: None,
            },
            1,
        ),
        (Command::Tick, 1_000),
        (
            Command::Renew {
                key: K.into(),
                token: 2,
            },
            1_050,
        ),
        (
            Command::Release {
                key: K.into(),
                token: 2,
                change: Some(Change {
                    version: "v1".into(),
                    fields: vec![],
                }),
                idempotency_key: Some("x".into()),
            },
            1_100,
        ),
    ];
    let run = || {
        let mut e = engine();
        let ev: Vec<_> = log
            .iter()
            .flat_map(|(c, t)| e.apply(c.clone(), *t).1)
            .collect();
        (e, ev)
    };
    assert_eq!(run(), run());
}

#[test]
fn engine_round_trips_through_json_snapshot() {
    let mut e = engine();
    acquire(&mut e, "a", ActorKind::Human, WorkClass::Long, 1_000, 0);
    acquire(&mut e, "b", ActorKind::Assisted, WorkClass::Long, 1_000, 1);
    let json = serde_json::to_string(&e).unwrap();
    let back: Engine = serde_json::from_str(&json).unwrap();
    assert_eq!(e, back);
}
