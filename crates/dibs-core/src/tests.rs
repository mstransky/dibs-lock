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
            wait: true,
            key: K.into(),
            actor: actor(id, kind),
            class,
            urgency: Urgency::Normal,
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

/// `ev` contains `want`, ignoring the engine-assigned `seq`.
fn has(ev: &[Event], want: Event) -> bool {
    ev.iter().any(|e| {
        let mut e = e.clone();
        *e.seq_mut() = 0;
        e == want
    })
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
    assert!(has(
        &ev,
        Event::Granted {
            seq: 0,
            key: K.into(),
            token: bot,
            expires_at: 600,
            cut_in: true,
            why: Some(Why::CutIn),
            request: None
        }
    ));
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
    assert!(has(
        &ev,
        Event::Ended {
            seq: 0,
            key: K.into(),
            token: ghost,
            reason: EndReason::NotAcked
        }
    ));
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
    assert!(has(
        &ev,
        Event::Ended {
            seq: 0,
            key: K.into(),
            token: a,
            reason: EndReason::Expired
        }
    ));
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
                    fields: vec!["title".into()],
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

fn release_with(
    e: &mut Engine,
    key: &str,
    t: Token,
    version: &str,
    ik: &str,
    now: Millis,
) -> Reply {
    e.apply(
        Command::Release {
            key: key.into(),
            token: t,
            change: Some(Change {
                version: version.into(),
                fields: vec![],
            }),
            idempotency_key: Some(ik.into()),
        },
        now,
    )
    .0
}

#[test]
fn an_outcome_is_not_replaced_by_another_release_with_the_same_idempotency_key() {
    let mut e = engine();
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Code,
        WorkClass::Short,
        1000,
        0,
    ));
    assert_eq!(release_with(&mut e, K, a, "v1", "W", 10), Reply::Ok);
    let first = e.outcome("W").expect("outcome recorded").clone();
    assert_eq!((first.key.as_str(), first.token), (K, a));
    // Another client reuses the idempotency key on a key and token of its own: the first answer stays.
    assert_eq!(
        release_with(&mut e, "other/1", 999, "v9", "W", 20),
        Reply::Ok
    );
    assert_eq!(e.outcome("W"), Some(&first));
    // Retrying the same release is still fine and still answers the same.
    assert_eq!(release_with(&mut e, K, a, "v1", "W", 30), Reply::Ok);
    assert_eq!(e.outcome("W"), Some(&first));
    // Once the outcome has expired the key is free again.
    let ttl = Config::default().outcome_ttl_ms;
    e.apply(Command::Tick, 10 + ttl + 1);
    assert!(e.outcome("W").is_none());
    assert_eq!(
        release_with(&mut e, "other/1", 999, "v9", "W", 10 + ttl + 2),
        Reply::Ok
    );
    assert_eq!(e.outcome("W").map(|o| o.key.as_str()), Some("other/1"));
}

fn acquire_on(e: &mut Engine, key: &str, id: &str, intent: Option<Vec<String>>) -> Reply {
    e.apply(
        Command::Acquire {
            wait: true,
            key: key.into(),
            actor: actor(id, ActorKind::Code),
            class: WorkClass::Short,
            urgency: Urgency::Normal,
            window_ms: 1_000,
            intent,
        },
        0,
    )
    .0
}

fn observe_on(e: &mut Engine, key: &str, id: &str, fields: Vec<String>) -> Reply {
    e.apply(
        Command::Observe {
            key: key.into(),
            actor: actor(id, ActorKind::Code),
            window_ms: 1_000,
            fields,
        },
        0,
    )
    .0
}

const LIMIT: Reply = Reply::Error {
    code: ErrorCode::LimitExceeded,
};

#[test]
fn oversize_texts_and_lists_are_refused_and_leave_nothing_behind() {
    let mut e = Engine::new(Config {
        max_key_bytes: 16,
        max_list_entries: 2,
        ..Config::default()
    });
    let long = "k".repeat(17);
    assert_eq!(acquire_on(&mut e, &long, "a", None), LIMIT);
    assert_eq!(acquire_on(&mut e, "ok", &long, None), LIMIT);
    let three: Vec<String> = vec!["a".into(), "b".into(), "c".into()];
    assert_eq!(acquire_on(&mut e, "ok", "a", Some(three.clone())), LIMIT);
    assert_eq!(
        acquire_on(&mut e, "ok", "a", Some(vec![long.clone()])),
        LIMIT
    );
    assert_eq!(observe_on(&mut e, "ok", "a", three), LIMIT);
    assert_eq!(observe_on(&mut e, &long, "a", vec![]), LIMIT);
    let (r, _) = e.apply(
        Command::Release {
            key: "ok".into(),
            token: 1,
            change: None,
            idempotency_key: Some(long),
        },
        0,
    );
    assert_eq!(r, LIMIT);
    assert!(e.is_empty(), "a refused request creates no record");
    // At the limit is fine.
    assert!(matches!(
        acquire_on(
            &mut e,
            &"k".repeat(16),
            "a",
            Some(vec!["x".into(), "y".into()])
        ),
        Reply::Owner { .. }
    ));
}

#[test]
fn the_record_and_viewer_caps_refuse_new_ones_only() {
    let mut e = Engine::new(Config {
        max_records: 2,
        max_viewers: 1,
        ..Config::default()
    });
    assert!(matches!(
        acquire_on(&mut e, "a", "x", None),
        Reply::Owner { .. }
    ));
    assert!(matches!(
        observe_on(&mut e, "b", "x", vec![]),
        Reply::Viewer { .. }
    ));
    // A third key is refused, a key that exists is not.
    assert_eq!(acquire_on(&mut e, "c", "x", None), LIMIT);
    assert_eq!(observe_on(&mut e, "c", "x", vec![]), LIMIT);
    assert!(matches!(
        acquire_on(&mut e, "a", "y", None),
        Reply::Queued { .. }
    ));
    // One viewer per key: a second actor is refused, the first can renew its own.
    assert_eq!(observe_on(&mut e, "b", "z", vec![]), LIMIT);
    assert!(matches!(
        observe_on(&mut e, "b", "x", vec![]),
        Reply::Viewer { .. }
    ));
    // Releasing what is held still works at the cap.
    let (r, _) = e.apply(
        Command::Release {
            key: "a".into(),
            token: 1,
            change: None,
            idempotency_key: None,
        },
        1,
    );
    assert_eq!(r, Reply::Ok);
}

#[test]
fn a_full_outcome_table_drops_the_new_answer_not_the_release() {
    let mut e = Engine::new(Config {
        max_outcomes: 1,
        ..Config::default()
    });
    let a = token(&acquire_on(&mut e, "a", "x", None));
    let b = token(&acquire_on(&mut e, "b", "x", None));
    assert_eq!(release_with(&mut e, "a", a, "v1", "W1", 1), Reply::Ok);
    assert_eq!(release_with(&mut e, "b", b, "v1", "W2", 2), Reply::Ok);
    assert!(e.outcome("W1").is_some());
    assert!(e.outcome("W2").is_none());
    // The held claim was still released.
    assert!(matches!(
        acquire_on(&mut e, "b", "y", None),
        Reply::Owner { .. }
    ));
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
    assert!(has(
        &ev,
        Event::QueueChanged {
            seq: 0,
            key: K.into(),
            depth: 0,
            queue: vec![],
            bypassed_by: None
        }
    ));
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
                wait: true,
                key: K.into(),
                actor: actor("a", ActorKind::Human),
                class: WorkClass::Long,
                urgency: Urgency::Normal,
                window_ms: 1_000,
                intent: None,
            },
            0,
        ),
        (
            Command::Acquire {
                wait: true,
                key: K.into(),
                actor: actor("b", ActorKind::Code),
                class: WorkClass::Short,
                urgency: Urgency::Normal,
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

fn commit(e: &mut Engine, version: &str, now: Millis) -> Vec<Event> {
    let t = token(&acquire(
        e,
        "writer",
        ActorKind::Code,
        WorkClass::Short,
        1_000,
        now,
    ));
    e.apply(
        Command::Release {
            key: K.into(),
            token: t,
            change: Some(Change {
                version: version.into(),
                fields: vec![],
            }),
            idempotency_key: None,
        },
        now,
    )
    .1
}

fn versions(ev: &[Event]) -> Vec<&str> {
    ev.iter()
        .map(|e| match e {
            Event::Changed { change, .. } => change.version.as_str(),
            other => panic!("not a change: {other:?}"),
        })
        .collect()
}

#[test]
fn resume_replays_exactly_the_missed_changes_in_order() {
    let mut e = engine();
    let first = commit(&mut e, "v1", 0);
    let seen = first
        .iter()
        .find(|x| matches!(x, Event::Changed { .. }))
        .unwrap()
        .seq();
    commit(&mut e, "v2", 10);
    commit(&mut e, "v3", 20);
    commit(&mut e, "v4", 30);
    let missed = e.changes_since(K, seen).unwrap();
    assert_eq!(versions(&missed), ["v2", "v3", "v4"]);
    assert!(missed.windows(2).all(|w| w[0].seq() < w[1].seq()));
    // Fully caught up: nothing to replay.
    let head = missed.last().unwrap().seq();
    assert_eq!(e.changes_since(K, head), Ok(vec![]));
}

#[test]
fn resume_from_before_the_log_is_a_gap() {
    let mut e = Engine::new(Config {
        change_log_len: 2,
        ..Config::default()
    });
    for (i, v) in ["v1", "v2", "v3", "v4"].iter().enumerate() {
        commit(&mut e, v, i as Millis);
    }
    let head = e.streams[K].seq;
    assert_eq!(e.changes_since(K, 0), Err(Gap { seq: head }));
    // The two newest are still replayable from just before them.
    let oldest = e.streams[K].log[0].1.seq();
    assert_eq!(
        versions(&e.changes_since(K, oldest - 1).unwrap()),
        ["v3", "v4"]
    );
    // A seq from the future (stream was reset) is a gap too.
    assert_eq!(e.changes_since(K, head + 1), Err(Gap { seq: head }));
}

#[test]
fn change_log_is_purged_by_tick_after_ttl() {
    let mut e = Engine::new(Config {
        change_log_ttl_ms: 1_000,
        ..Config::default()
    });
    commit(&mut e, "v1", 0);
    commit(&mut e, "v2", 600);
    e.apply(Command::Tick, 999);
    assert_eq!(versions(&e.changes_since(K, 2).unwrap()), ["v2"]);
    // v1 expired: resuming from before it can no longer be proven complete.
    e.apply(Command::Tick, 1_100);
    assert!(e.changes_since(K, 0).is_err());
    assert_eq!(versions(&e.changes_since(K, 2).unwrap()), ["v2"]);
    e.apply(Command::Tick, 1_700);
    assert!(e.streams.is_empty());
}

#[test]
fn seq_is_monotonic_per_key_across_idle_periods() {
    let mut e = engine();
    let a = commit(&mut e, "v1", 0);
    assert!(e.status(K).is_none());
    let b = commit(&mut e, "v2", 1_000);
    let mut all: Vec<u64> = a.iter().chain(&b).map(Event::seq).collect();
    let sorted = {
        let mut s = all.clone();
        s.sort();
        s.dedup();
        s
    };
    assert_eq!(all, sorted);
    // Even after the stream is purged, a new one for the key starts above.
    let last = all.pop().unwrap();
    e.apply(Command::Tick, 100_000_000);
    assert!(e.streams.is_empty());
    let c = commit(&mut e, "v3", 100_000_001);
    assert!(c.iter().all(|x| x.seq() > last));
}

fn observe(
    e: &mut Engine,
    key: &str,
    id: &str,
    fields: &[&str],
    now: Millis,
) -> (Reply, Vec<Event>) {
    e.apply(
        Command::Observe {
            key: key.into(),
            actor: actor(id, ActorKind::Human),
            window_ms: 1_000,
            fields: fields.iter().map(|s| s.to_string()).collect(),
        },
        now,
    )
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn viewer_filter_matches_overlap_and_empty() {
    assert!(wants(&strs(&["a", "b"]), &strs(&["b", "c"])));
    assert!(!wants(&strs(&["a"]), &strs(&["b"])));
    // Empty on either side means "everything".
    assert!(wants(&[], &strs(&["b"])));
    assert!(wants(&strs(&["a"]), &[]));
}

#[test]
fn viewer_fields_are_reported_in_status() {
    let mut e = engine();
    let (r, _) = observe(&mut e, K, "v", &["a"], 0);
    let t = token(&match r {
        Reply::Viewer { token, .. } => Reply::Owner {
            token,
            expires_at: 0,
        },
        other => panic!("{other:?}"),
    });
    let v = &e.status(K).unwrap().viewers;
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].token, t);
    assert_eq!(v[0].fields, strs(&["a"]));
}

#[test]
fn owner_side_sees_viewer_joined_and_left() {
    let mut e = engine();
    let o = token(&acquire(
        &mut e,
        "o",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    let (r, ev) = observe(&mut e, K, "v", &[], 10);
    let Reply::Viewer { token: vt, .. } = r else {
        panic!("{r:?}")
    };
    assert!(has(
        &ev,
        Event::ViewerJoined {
            seq: 0,
            key: K.into(),
            token: vt,
            actor: actor("v", ActorKind::Human)
        }
    ));
    let (reply, ev) = e.apply(
        Command::Leave {
            key: K.into(),
            token: vt,
        },
        20,
    );
    assert_eq!(reply, Reply::Ok);
    assert!(has(
        &ev,
        Event::ViewerLeft {
            seq: 0,
            key: K.into(),
            token: vt,
            reason: EndReason::Left
        }
    ));
    assert_eq!(owner(&e), Some(o));
    // Viewer events are seq-stamped but never replayable.
    assert!(ev.iter().all(|x| x.seq() > 0));
    assert!(e.changes_since(K, 0).unwrap().is_empty());
}

#[test]
fn unrenewed_viewer_expires_and_renew_keeps_it() {
    let mut e = engine();
    let Reply::Viewer { token: kept, .. } = observe(&mut e, K, "kept", &[], 0).0 else {
        panic!()
    };
    let Reply::Viewer { token: gone, .. } = observe(&mut e, K, "gone", &[], 0).0 else {
        panic!()
    };
    assert!(matches!(
        renew(&mut e, kept, 800),
        Reply::Viewer {
            expires_at: 1_800,
            ..
        }
    ));
    let (_, ev) = e.apply(Command::Tick, 1_000);
    assert!(has(
        &ev,
        Event::ViewerLeft {
            seq: 0,
            key: K.into(),
            token: gone,
            reason: EndReason::Expired
        }
    ));
    assert_eq!(e.status(K).unwrap().viewers.len(), 1);
    e.apply(Command::Tick, 2_000);
    assert!(e.status(K).is_none());
}

#[test]
fn viewers_do_not_affect_ownership() {
    let mut e = Engine::new(Config {
        max_queue: 1,
        ..Config::default()
    });
    observe(&mut e, K, "v1", &[], 0);
    observe(&mut e, K, "v2", &[], 0);
    // A key with only viewers is free to acquire.
    let a = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        1,
    ));
    assert_eq!(owner(&e), Some(a));
    // Viewers do not count toward max_queue.
    let b = token(&acquire(
        &mut e,
        "b",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        2,
    ));
    assert!(matches!(
        acquire(&mut e, "c", ActorKind::Human, WorkClass::Long, 1_000, 3),
        Reply::Error {
            code: ErrorCode::QueueFull
        }
    ));
    // Promotion skips viewers; releasing leaves them in place.
    release(&mut e, a, 4);
    assert_eq!(owner(&e), Some(b));
    release(&mut e, b, 5);
    assert_eq!(owner(&e), None);
    assert_eq!(e.status(K).unwrap().viewers.len(), 2);
}

#[test]
fn re_observe_by_same_actor_is_idempotent() {
    let mut e = engine();
    let (r1, ev1) = observe(&mut e, K, "v", &["a"], 0);
    let (r2, ev2) = observe(&mut e, K, "v", &["a"], 500);
    let (
        Reply::Viewer { token: t1, .. },
        Reply::Viewer {
            token: t2,
            expires_at,
        },
    ) = (r1, r2)
    else {
        panic!()
    };
    assert_eq!(t1, t2);
    assert_eq!(expires_at, 1_500);
    assert_eq!(ev1.len(), 1);
    assert!(ev2.is_empty());
    assert_eq!(e.status(K).unwrap().viewers.len(), 1);
}

#[test]
fn zero_window_observe_is_rejected() {
    let mut e = engine();
    let r = e
        .apply(
            Command::Observe {
                key: K.into(),
                actor: actor("v", ActorKind::Human),
                window_ms: 0,
                fields: vec![],
            },
            0,
        )
        .0;
    assert_eq!(
        r,
        Reply::Error {
            code: ErrorCode::InvalidWindow
        }
    );
    assert!(e.status(K).is_none());
}

#[test]
fn status_many_omits_idle_keys() {
    let mut e = engine();
    let held = "held/1";
    let queued = "queued/1";
    let seen = "seen/1";
    for k in [held, queued] {
        for who in ["o", "w"] {
            e.apply(
                Command::Acquire {
                    wait: true,
                    key: k.into(),
                    actor: actor(who, ActorKind::Human),
                    class: WorkClass::Long,
                    urgency: Urgency::Normal,
                    window_ms: 1_000,
                    intent: None,
                },
                0,
            );
        }
    }
    observe(&mut e, seen, "v", &[], 0);
    let got = e.status_many(["held/1", "queued/1", "seen/1", "idle/1"]);
    assert_eq!(got.len(), 3);
    assert!(got["held/1"].owner.is_some());
    assert_eq!(got["queued/1"].queue.len(), 1);
    assert_eq!(got["seen/1"].viewers.len(), 1);
    assert!(!got.contains_key("idle/1"));
}

#[test]
fn old_snapshot_without_viewers_still_loads() {
    let rec: Record = serde_json::from_str(
        r#"{"owner":null,"suspended":null,"queue":[],"cutin_spent_ms":0,"version":null}"#,
    )
    .unwrap();
    assert!(rec.viewers.is_empty());
}

// ---- priority + aging (ADR 0006) ----

fn acquire_u(
    e: &mut Engine,
    key: &str,
    id: &str,
    class: WorkClass,
    urgency: Urgency,
    now: Millis,
) -> Reply {
    e.apply(
        Command::Acquire {
            wait: true,
            key: key.into(),
            actor: actor(id, ActorKind::Human),
            class,
            urgency,
            window_ms: 60_000,
            intent: None,
        },
        now,
    )
    .0
}

fn reprioritize(e: &mut Engine, t: Token, urgency: Urgency, now: Millis) -> (Reply, Vec<Event>) {
    e.apply(
        Command::Reprioritize {
            key: K.into(),
            token: t,
            urgency,
            actor: actor("ops", ActorKind::Human),
        },
        now,
    )
}

fn order(e: &Engine, now: Millis) -> Vec<Token> {
    e.queue_view(K, now).iter().map(|q| q.token).collect()
}

fn normal(e: &mut Engine, id: &str, class: WorkClass, now: Millis) -> Token {
    token(&acquire_u(e, K, id, class, Urgency::Normal, now))
}

/// Alice owns; waiting in arrival order: Bob (long), Job (long), Agent
/// (short), Carol (long, with the given urgency).
fn scenario(carol: Urgency) -> (Engine, [Token; 5]) {
    let mut e = engine();
    let mut t = [0; 5];
    for (n, (id, class, u)) in [
        ("alice", WorkClass::Long, Urgency::Normal),
        ("bob", WorkClass::Long, Urgency::Normal),
        ("job", WorkClass::Long, Urgency::Normal),
        ("agent", WorkClass::Short, Urgency::Normal),
        ("carol", WorkClass::Long, carol),
    ]
    .into_iter()
    .enumerate()
    {
        t[n] = token(&acquire_u(&mut e, K, id, class, u, n as Millis));
    }
    (e, t)
}

#[test]
fn urgent_waiter_goes_before_cut_in_and_fifo() {
    let (mut e, [a, bob, job, agent, carol]) = scenario(Urgency::High);
    assert_eq!(order(&e, 10), vec![carol, agent, bob, job]);
    let ev = release(&mut e, a, 10);
    assert_eq!(owner(&e), Some(carol));
    assert!(ev.iter().any(|x| matches!(
        x,
        Event::Granted { token, why: Some(Why::Urgent), cut_in: false, .. } if *token == carol
    )));
    // Carol's jump neither spent nor reset the budget; cut-in then FIFO resume.
    release(&mut e, carol, 20);
    assert_eq!(owner(&e), Some(agent));
    release(&mut e, agent, 30);
    assert_eq!(owner(&e), Some(bob));
}

#[test]
fn normal_urgency_keeps_todays_order() {
    let (mut e, [a, bob, _job, agent, _carol]) = scenario(Urgency::Normal);
    assert_eq!(order(&e, 10)[0], agent);
    release(&mut e, a, 10);
    assert_eq!(owner(&e), Some(agent));
    release(&mut e, agent, 20);
    assert_eq!(owner(&e), Some(bob));
}

#[test]
fn arrival_event_names_who_was_overtaken_and_why() {
    let mut e = engine();
    acquire_u(&mut e, K, "alice", WorkClass::Long, Urgency::Normal, 0);
    let bob = normal(&mut e, "bob", WorkClass::Long, 1);
    let (r, ev) = e.apply(
        Command::Acquire {
            wait: true,
            key: K.into(),
            actor: actor("carol", ActorKind::Human),
            class: WorkClass::Long,
            urgency: Urgency::High,
            window_ms: 60_000,
            intent: None,
        },
        2,
    );
    let carol = token(&r);
    assert!(matches!(r, Reply::Queued { position: 1, .. }));
    let view = e.queue_view(K, 3);
    assert_eq!((view[0].token, view[0].why), (carol, Why::Urgent));
    assert_eq!((view[1].token, view[1].why), (bob, Why::Fifo));
    assert!(ev.iter().any(|x| matches!(
        x,
        Event::QueueChanged { bypassed_by: Some(b), depth: 2, .. }
            if b.token == carol && b.why == Why::Urgent && b.over == vec![bob]
    )));
}

#[test]
fn reprioritize_reorders_audits_and_is_idempotent() {
    let (mut e, [_a, bob, job, agent, carol]) = scenario(Urgency::Normal);
    let (r, ev) = reprioritize(&mut e, carol, Urgency::High, 10);
    assert_eq!(r, Reply::Ok);
    assert!(ev.iter().any(|x| matches!(
        x,
        Event::Reprioritized { token, from: Urgency::Normal, to: Urgency::High, actor, .. }
            if *token == carol && actor.id == "ops"
    )));
    assert!(ev.iter().any(|x| matches!(
        x,
        Event::QueueChanged { bypassed_by: Some(b), .. }
            if b.token == carol && b.over == vec![agent, bob, job]
    )));
    let (r, ev) = reprioritize(&mut e, carol, Urgency::High, 11);
    assert_eq!((r, ev.len()), (Reply::Ok, 0), "no-op emits nothing");
    reprioritize(&mut e, carol, Urgency::Normal, 12);
    assert_eq!(order(&e, 12), vec![agent, bob, job, carol]);
}

#[test]
fn reprioritize_only_applies_to_queued_claims() {
    let (mut e, [a, ..]) = scenario(Urgency::Normal);
    let not_queued = Reply::Error {
        code: ErrorCode::NotQueued,
    };
    assert_eq!(reprioritize(&mut e, a, Urgency::High, 10).0, not_queued);
    assert_eq!(reprioritize(&mut e, 999, Urgency::High, 10).0, not_queued);
}

#[test]
fn retried_acquire_cannot_change_urgency() {
    let mut e = engine();
    normal(&mut e, "alice", WorkClass::Long, 0);
    let b = normal(&mut e, "bob", WorkClass::Long, 1);
    acquire_u(&mut e, K, "bob", WorkClass::Long, Urgency::High, 2);
    let q = &e.status(K).unwrap().queue;
    assert_eq!((q[0].token, q[0].urgency), (b, Urgency::Normal));
}

fn aging_engine(age: Millis) -> Engine {
    Engine::new(Config {
        cutin_cap_ms: 1_000,
        age_to_high_ms: age,
        ..Config::default()
    })
}

#[test]
fn queue_changed_carries_at_most_event_queue_max_entries_but_the_full_depth() {
    let mut e = Engine::new(Config {
        event_queue_max: 2,
        ..Config::default()
    });
    normal(&mut e, "owner", WorkClass::Long, 0);
    let mut last = Vec::new();
    for n in 0..4 {
        let (_, ev) = e.apply(
            Command::Acquire {
                wait: true,
                key: K.into(),
                actor: actor(&format!("w{n}"), ActorKind::Human),
                class: WorkClass::Long,
                urgency: Urgency::Normal,
                window_ms: 60_000,
                intent: None,
            },
            1 + n,
        );
        last = ev;
    }
    assert!(last.iter().any(|x| matches!(
        x,
        Event::QueueChanged { depth: 4, queue, .. } if queue.len() == 2
    )));
    assert_eq!(order(&e, 10).len(), 4);
}

#[test]
fn aged_long_waiter_outranks_fresh_short_waiter() {
    let mut e = aging_engine(1_000);
    let a = normal(&mut e, "alice", WorkClass::Long, 0);
    let old = normal(&mut e, "old", WorkClass::Long, 1);
    let fresh = normal(&mut e, "fresh", WorkClass::Short, 500);
    // Nobody has aged yet: the short one cuts in.
    assert_eq!(order(&e, 600), vec![fresh, old]);
    // `old` has now waited past the threshold; `fresh` has not.
    assert_eq!(order(&e, 1_200), vec![old, fresh]);
    let ev = release(&mut e, a, 1_200);
    assert_eq!(owner(&e), Some(old));
    assert!(ev.iter().any(|x| matches!(
        x,
        Event::Granted { token, why: Some(Why::Aged), .. } if *token == old
    )));
}

#[test]
fn tick_reports_the_moment_a_waiter_ages() {
    let mut e = aging_engine(1_000);
    let a = normal(&mut e, "alice", WorkClass::Long, 0);
    let old = normal(&mut e, "old", WorkClass::Long, 1);
    let fresh = normal(&mut e, "fresh", WorkClass::Short, 900);
    let keep = |e: &mut Engine, now| {
        e.apply(
            Command::Renew {
                key: K.into(),
                token: a,
            },
            now,
        );
    };
    keep(&mut e, 400);
    let (_, ev) = e.apply(Command::Tick, 500);
    assert!(!ev.iter().any(|x| matches!(x, Event::QueueChanged { .. })));
    keep(&mut e, 1_000);
    let (_, ev) = e.apply(Command::Tick, 1_100);
    assert!(ev.iter().any(|x| matches!(
        x,
        Event::QueueChanged { bypassed_by: Some(b), .. }
            if b.token == old && b.why == Why::Aged && b.over == vec![fresh]
    )));
    let (_, ev) = e.apply(Command::Tick, 1_200);
    assert!(!ev.iter().any(|x| matches!(x, Event::QueueChanged { .. })));
}

#[test]
fn zero_age_disables_aging() {
    let mut e = aging_engine(0);
    normal(&mut e, "alice", WorkClass::Long, 0);
    let old = normal(&mut e, "old", WorkClass::Long, 1);
    let fresh = normal(&mut e, "fresh", WorkClass::Short, 2);
    assert_eq!(order(&e, 10_000_000), vec![fresh, old]);
}

#[test]
fn skipped_waiter_loses_its_age() {
    let mut e = aging_engine(1_000);
    let a = normal(&mut e, "alice", WorkClass::Long, 0);
    let ghost = normal(&mut e, "ghost", WorkClass::Long, 1);
    // Alice releases late; ghost is granted but never acks and is skipped.
    release(&mut e, a, 5_000);
    assert_eq!(owner(&e), Some(ghost));
    e.apply(Command::Tick, 70_000);
    assert_eq!(owner(&e), None);
    // Back again: a fresh claim, so it starts with no age.
    normal(&mut e, "other", WorkClass::Long, 70_001);
    let back = normal(&mut e, "ghost", WorkClass::Long, 70_002);
    let q = &e.status(K).unwrap().queue;
    assert_eq!((q[0].token, q[0].aged, q[0].since), (back, false, 70_002));
}

fn set_policy(e: &mut Engine, prefix: &str, p: Option<Policy>, now: Millis) -> Vec<Event> {
    e.apply(
        Command::SetPolicy {
            prefix: prefix.into(),
            policy: p,
        },
        now,
    )
    .1
}

fn age_only(age: Millis) -> Option<Policy> {
    Some(Policy {
        cutin_cap_ms: None,
        age_to_high_ms: Some(age),
        refuse_behind: None,
        reserve_max_total_ms: None,
    })
}

#[test]
fn prefix_policy_overrides_global_with_longest_match() {
    let mut e = aging_engine(1_000);
    set_policy(&mut e, "title/", age_only(0), 0);
    set_policy(&mut e, "title/4", age_only(50), 0);
    assert_eq!(e.limits("other/1").age, 1_000);
    assert_eq!(e.limits("title/9").age, 0);
    assert_eq!(e.limits("title/42").age, 50);
    assert_eq!(e.limits("title/42").cap, 1_000, "unset field uses global");
    set_policy(&mut e, "title/4", None, 0);
    assert_eq!(e.limits("title/42").age, 0);
}

#[test]
fn set_policy_tells_queued_waiters_their_new_order() {
    let mut e = aging_engine(0);
    normal(&mut e, "alice", WorkClass::Long, 0);
    let old = normal(&mut e, "old", WorkClass::Long, 1);
    let fresh = normal(&mut e, "fresh", WorkClass::Short, 1_900);
    assert_eq!(order(&e, 2_000), vec![fresh, old]);
    let ev = set_policy(&mut e, "title/", age_only(500), 2_000);
    assert!(ev.iter().any(|x| matches!(
        x,
        Event::QueueChanged { queue, .. } if queue.first().map(|q| q.token) == Some(old)
    )));
    assert_eq!(order(&e, 2_000), vec![old, fresh]);
}

#[test]
fn policy_and_urgency_survive_a_snapshot() {
    let mut e = aging_engine(1_000);
    set_policy(&mut e, "title/", age_only(7), 0);
    normal(&mut e, "a", WorkClass::Long, 0);
    acquire_u(&mut e, K, "b", WorkClass::Long, Urgency::High, 1);
    let back: Engine = serde_json::from_str(&serde_json::to_string(&e).unwrap()).unwrap();
    assert_eq!(e, back);
}

#[test]
fn old_snapshot_without_urgency_still_loads() {
    let mut e = engine();
    acquire(&mut e, "a", ActorKind::Human, WorkClass::Long, 1_000, 0);
    acquire(&mut e, "b", ActorKind::Human, WorkClass::Long, 1_000, 1);
    let mut v = serde_json::to_value(&e).unwrap();
    v.as_object_mut().unwrap().remove("policies");
    let claim = v["records"][K]["queue"][0].as_object_mut().unwrap();
    claim.remove("urgency");
    claim.remove("aged");
    let back: Engine = serde_json::from_value(v).unwrap();
    assert_eq!(back.status(K).unwrap().queue[0].urgency, Urgency::Normal);
}

#[test]
fn delegation_ignores_urgency_and_reverts() {
    let (mut e, [a, bob, _job, _agent, carol]) = scenario(Urgency::High);
    e.apply(
        Command::Delegate {
            key: K.into(),
            token: a,
            to: bob,
        },
        10,
    );
    assert_eq!(owner(&e), Some(bob), "explicit hand-off beats urgency");
    let ev = release(&mut e, bob, 20);
    assert!(ev
        .iter()
        .any(|x| matches!(x, Event::Reverted { token, .. } if *token == a)));
    assert_eq!(owner(&e), Some(a));
    assert!(e.status(K).unwrap().queue.iter().any(|c| c.token == carol));
}

#[test]
fn records_lists_active_keys_only() {
    let mut e = Engine::new(Config::default());
    acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        60_000,
        0,
    );
    let keys: Vec<_> = e.records().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, [K]);
    let t = match e.status(K).and_then(|r| r.owner.as_ref()) {
        Some(c) => c.token,
        None => panic!("alice should own"),
    };
    e.apply(
        Command::Release {
            key: K.into(),
            token: t,
            change: None,
            idempotency_key: None,
        },
        1,
    );
    assert_eq!(e.records().count(), 0);
}

fn try_acquire(e: &mut Engine, id: &str, now: Millis) -> (Reply, Vec<Event>) {
    e.apply(
        Command::Acquire {
            wait: false,
            key: K.into(),
            actor: actor(id, ActorKind::Human),
            class: WorkClass::Long,
            urgency: Urgency::Normal,
            window_ms: 1_000,
            intent: None,
        },
        now,
    )
}

#[test]
fn try_mode_takes_a_free_key_and_reports_a_busy_one_without_queueing() {
    let mut e = Engine::new(Config::default());
    let (r, _) = try_acquire(&mut e, "alice", 0);
    let t1 = token(&r);
    assert!(matches!(r, Reply::Owner { .. }), "free key: {r:?}");

    let (r, ev) = try_acquire(&mut e, "bob", 400);
    assert_eq!(
        r,
        Reply::Busy {
            owner: actor("alice", ActorKind::Human),
            expires_in_ms: 600,
            queue_depth: 0,
        }
    );
    assert!(ev.is_empty(), "busy emits nothing: {ev:?}");
    assert!(e.status(K).unwrap().queue.is_empty(), "no waiter was added");

    // Bob's later queued claim is first in line and takes the next token: the
    // busy reply used none and moved nobody.
    let r = acquire(&mut e, "bob", ActorKind::Human, WorkClass::Long, 1_000, 500);
    assert_eq!(token(&r), t1 + 1);
    assert!(matches!(r, Reply::Queued { position: 1, .. }));
    let (r, _) = try_acquire(&mut e, "carol", 600);
    assert!(matches!(r, Reply::Busy { queue_depth: 1, .. }), "{r:?}");
}

#[test]
fn try_mode_still_answers_a_retry_from_a_holder_or_waiter() {
    let mut e = Engine::new(Config::default());
    let t1 = token(&try_acquire(&mut e, "alice", 0).0);
    let t2 = token(&acquire(
        &mut e,
        "bob",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        10,
    ));
    let (r, _) = try_acquire(&mut e, "alice", 100);
    assert_eq!(token(&r), t1);
    let (r, _) = try_acquire(&mut e, "bob", 100);
    assert!(matches!(r, Reply::Queued { token, position: 1 } if token == t2));
}

#[test]
fn skip_tokens_moves_the_next_token_forward() {
    let mut e = Engine::new(Config::default());
    let first = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1000,
        0,
    ));
    e.skip_tokens(1000);
    let r = e.apply(
        Command::Acquire {
            wait: true,
            key: "other/1".into(),
            actor: actor("b", ActorKind::Human),
            class: WorkClass::Long,
            urgency: Urgency::Normal,
            window_ms: 1000,
            intent: None,
        },
        0,
    );
    assert!(token(&r.0) >= first + 1000);
}

fn ticked(e: &mut Engine, now: Millis) -> Vec<Event> {
    e.apply(Command::Tick, now).1
}

fn ended(ev: &[Event], t: Token) -> bool {
    ev.iter()
        .any(|x| matches!(x, Event::Ended { token, .. } if *token == t))
}

#[test]
fn expiry_is_found_after_a_renewal_a_promotion_and_a_reload() {
    let mut e = engine();
    let a = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    let b = token(&acquire(
        &mut e,
        "b",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        1,
    ));
    assert!(ticked(&mut e, 10).is_empty());
    // A renewal moves the expiry later: the tick at the old time finds nothing, the one at the new time ends it.
    renew(&mut e, a, 500);
    assert!(ticked(&mut e, 1_000).is_empty());
    assert!(ended(&ticked(&mut e, 1_500), a));
    // The promoted waiter's lease is new: it must expire too, though no command touched it since.
    assert_eq!(owner(&e), Some(b));
    renew(&mut e, b, 1_501);
    let json = serde_json::to_string(&e).unwrap();
    let mut back: Engine = serde_json::from_str(&json).unwrap();
    assert!(ticked(&mut back, 2_000).is_empty());
    assert!(ended(&ticked(&mut back, 2_501), b));
    assert!(ended(&ticked(&mut e, 2_501), b));
    assert_eq!(owner(&e), None);
}

#[test]
fn a_viewer_expires_on_a_tick_without_any_other_command() {
    let mut e = engine();
    let v = e
        .apply(
            Command::Observe {
                key: K.into(),
                actor: actor("v", ActorKind::Human),
                window_ms: 500,
                fields: vec![],
            },
            0,
        )
        .0;
    let Reply::Viewer { token: vt, .. } = v else {
        panic!("viewer")
    };
    assert!(ticked(&mut e, 499).is_empty());
    assert!(ticked(&mut e, 500)
        .iter()
        .any(|x| matches!(x, Event::ViewerLeft { token, .. } if *token == vt)));
}

#[test]
fn a_window_over_max_window_ms_is_refused_and_a_huge_one_cannot_overflow() {
    let mut e = Engine::new(Config {
        max_window_ms: 10_000,
        ..Config::default()
    });
    for window_ms in [10_001, u64::MAX] {
        let r = acquire(
            &mut e,
            "a",
            ActorKind::Human,
            WorkClass::Long,
            window_ms,
            u64::MAX - 5,
        );
        assert_eq!(
            r,
            Reply::Error {
                code: ErrorCode::InvalidWindow
            }
        );
        let v = e.apply(
            Command::Observe {
                key: K.into(),
                actor: actor("v", ActorKind::Human),
                window_ms,
                fields: vec![],
            },
            0,
        );
        assert_eq!(
            v.0,
            Reply::Error {
                code: ErrorCode::InvalidWindow
            }
        );
    }
    assert!(e.is_empty(), "a refused request leaves no record behind");
    // The cap itself is allowed, and a clock near the end of the range saturates instead of panicking.
    let r = acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        10_000,
        u64::MAX - 5,
    );
    assert!(matches!(r, Reply::Owner { expires_at, .. } if expires_at == u64::MAX));
}

#[test]
fn actor_of_names_who_a_token_was_issued_to_on_that_key() {
    let mut e = engine();
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Autonomous,
        WorkClass::Long,
        10_000,
        0,
    ));
    let b = token(&acquire(
        &mut e,
        "bob",
        ActorKind::Autonomous,
        WorkClass::Long,
        10_000,
        1,
    ));
    let v = match e
        .apply(
            Command::Observe {
                key: K.into(),
                actor: actor("carol", ActorKind::Human),
                window_ms: 10_000,
                fields: vec![],
            },
            2,
        )
        .0
    {
        Reply::Viewer { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let r = e.status(K).unwrap();
    assert_eq!(r.actor_of(a).as_deref(), Some("alice"), "the owner");
    assert_eq!(r.actor_of(b).as_deref(), Some("bob"), "a waiter");
    assert_eq!(r.actor_of(v).as_deref(), Some("carol"), "a viewer");
    assert_eq!(r.actor_of(999), None, "a token that is not on the key");
    release(&mut e, a, 3);
    assert_eq!(e.status(K).unwrap().actor_of(a), None, "an ended token");
}

#[test]
fn a_clone_taken_for_a_snapshot_does_not_see_later_writes() {
    let mut e = engine();
    let a = token(&acquire(
        &mut e,
        "alice",
        ActorKind::Human,
        WorkClass::Long,
        30_000,
        0,
    ));
    acquire(&mut e, "bob", ActorKind::Code, WorkClass::Long, 30_000, 1);
    let frozen = e.clone();
    let before = serde_json::to_value(&frozen).unwrap();

    // Every kind of write to the record the clone shares.
    release(&mut e, a, 10);
    acquire(
        &mut e,
        "carol",
        ActorKind::Code,
        WorkClass::Long,
        30_000,
        11,
    );
    assert_ne!(serde_json::to_value(&e).unwrap(), before);
    assert_eq!(serde_json::to_value(&frozen).unwrap(), before);
    assert_eq!(owner(&frozen), Some(a));
}

fn claim(e: &mut Engine, key: &str, id: &str, window_ms: Millis, now: Millis) -> Reply {
    e.apply(
        Command::Acquire {
            wait: true,
            key: key.into(),
            actor: actor(id, ActorKind::Code),
            class: WorkClass::Long,
            urgency: Urgency::Normal,
            window_ms,
            intent: None,
        },
        now,
    )
    .0
}

#[test]
fn a_clone_does_not_see_writes_made_after_it() {
    // A snapshot is a clone; the records are shared and a write copies the shard and the record it changes.
    let mut e = engine();
    for i in 0..500 {
        claim(&mut e, &format!("k{i}"), "a", 60_000, 1_000);
    }
    let snap = e.clone();
    let snap_json = serde_json::to_string(&snap).unwrap();
    for i in 0..500 {
        let key = format!("k{i}");
        let t = e.status(&key).unwrap().owner.as_ref().unwrap().token;
        e.apply(
            Command::Release {
                key,
                token: t,
                change: None,
                idempotency_key: None,
            },
            2_000,
        );
    }
    claim(&mut e, "new", "b", 60_000, 2_000);
    assert_eq!(snap.len(), 500);
    assert_eq!(serde_json::to_string(&snap).unwrap(), snap_json);
    assert!(snap.status("new").is_none());
    assert!(e.status("k7").is_none());
}

#[test]
fn a_snapshot_written_as_one_ordered_map_still_loads() {
    // The format is a map of key to record, as it was before the records were sharded; its order is not part of it.
    let mut e = engine();
    for k in ["b", "a", "c"] {
        claim(&mut e, k, "x", 60_000, 1_000);
    }
    let mut v = serde_json::to_value(&e).unwrap();
    let map: BTreeMap<String, serde_json::Value> =
        serde_json::from_value(v["records"].clone()).unwrap();
    assert_eq!(map.keys().collect::<Vec<_>>(), ["a", "b", "c"]);
    v["records"] = serde_json::to_value(map).unwrap();
    let back: Engine = serde_json::from_value(v).unwrap();
    assert_eq!(back.len(), 3);
    assert_eq!(
        serde_json::to_string(&back).unwrap(),
        serde_json::to_string(&e).unwrap()
    );
}

#[test]
fn leases_that_lapse_together_end_in_key_order() {
    // Records are kept in shards, not in key order; the events of one tick still come out in key order.
    let mut e = engine();
    let keys: Vec<String> = (0..60).map(|i| format!("key/{i:02}")).collect();
    for k in keys.iter().rev() {
        claim(&mut e, k, "x", 1_000, 1_000);
    }
    let (_, ev) = e.apply(Command::Tick, 10_000);
    let ended: Vec<&str> = ev
        .iter()
        .filter_map(|x| match x {
            Event::Ended { key, .. } => Some(key.as_str()),
            _ => None,
        })
        .collect();
    let mut sorted = ended.clone();
    sorted.sort();
    assert_eq!(ended.len(), 60);
    assert_eq!(ended, sorted);
}

fn del() -> Option<Vec<String>> {
    Some(vec!["delete".to_string()])
}

fn refusing(list: &[&str]) -> Engine {
    Engine::new(Config {
        refuse_behind: list.iter().map(|w| w.to_string()).collect(),
        ..Config::default()
    })
}

fn refused(r: &Reply) -> bool {
    matches!(
        r,
        Reply::Error {
            code: ErrorCode::IntentRefused
        }
    )
}

#[test]
fn nobody_is_refused_when_the_list_is_empty() {
    let mut e = Engine::new(Config::default());
    assert!(matches!(
        acquire_on(&mut e, "k", "ben", del()),
        Reply::Owner { .. }
    ));
    assert!(matches!(
        acquire_on(&mut e, "k", "you", None),
        Reply::Queued { .. }
    ));
}

#[test]
fn a_new_acquire_is_refused_behind_an_owner_who_declared_delete() {
    let mut e = refusing(&["delete"]);
    assert!(matches!(
        acquire_on(&mut e, "k", "ben", del()),
        Reply::Owner { .. }
    ));
    assert!(refused(&acquire_on(&mut e, "k", "you", None)));
    // Nothing was queued, and the intent is on the record for a screen to show.
    let rec = e.status("k").unwrap();
    assert!(rec.queue.is_empty());
    assert_eq!(rec.owner.as_ref().unwrap().intent, del());
    // Ben's own retry still gets his answer.
    assert!(matches!(
        acquire_on(&mut e, "k", "ben", del()),
        Reply::Owner { .. }
    ));
}

#[test]
fn try_mode_is_refused_too() {
    let mut e = refusing(&["delete"]);
    acquire_on(&mut e, "k", "ben", del());
    let r = e
        .apply(
            Command::Acquire {
                wait: false,
                key: "k".into(),
                actor: actor("you", ActorKind::Code),
                class: WorkClass::Short,
                urgency: Urgency::Normal,
                window_ms: 1_000,
                intent: None,
            },
            0,
        )
        .0;
    assert!(refused(&r));
}

#[test]
fn a_queued_deleter_also_blocks_newcomers_until_it_is_gone() {
    let mut e = refusing(&["delete"]);
    let Reply::Owner { token: anna, .. } = acquire_on(&mut e, "k", "anna", None) else {
        panic!()
    };
    assert!(matches!(
        acquire_on(&mut e, "k", "ben", del()),
        Reply::Queued { .. }
    ));
    assert!(refused(&acquire_on(&mut e, "k", "you", None)));
    // Anna leaves, Ben becomes the owner and the refusal holds.
    e.apply(
        Command::Release {
            key: "k".into(),
            token: anna,
            change: None,
            idempotency_key: None,
        },
        1,
    );
    assert!(refused(&acquire_on(&mut e, "k", "you", None)));
    let ben = e.status("k").unwrap().owner.as_ref().unwrap().token;
    e.apply(
        Command::Release {
            key: "k".into(),
            token: ben,
            change: None,
            idempotency_key: None,
        },
        2,
    );
    assert!(matches!(
        acquire_on(&mut e, "k", "you", None),
        Reply::Owner { .. }
    ));
}

#[test]
fn other_intents_are_not_refused() {
    let mut e = refusing(&["delete"]);
    acquire_on(&mut e, "k", "ben", Some(vec!["title".to_string()]));
    assert!(matches!(
        acquire_on(&mut e, "k", "you", None),
        Reply::Queued { .. }
    ));
}

#[test]
fn a_prefix_policy_sets_or_clears_the_refusal() {
    let mut e = Engine::new(Config::default());
    set_policy(
        &mut e,
        "doc/",
        Some(Policy {
            refuse_behind: Some(vec!["delete".to_string()]),
            ..Policy::default()
        }),
        0,
    );
    acquire_on(&mut e, "doc/1", "ben", del());
    acquire_on(&mut e, "other/1", "ben", del());
    assert!(refused(&acquire_on(&mut e, "doc/1", "you", None)));
    assert!(matches!(
        acquire_on(&mut e, "other/1", "you", None),
        Reply::Queued { .. }
    ));

    // An empty list on a prefix turns the global one off there.
    let mut g = refusing(&["delete"]);
    set_policy(
        &mut g,
        "free/",
        Some(Policy {
            refuse_behind: Some(vec![]),
            ..Policy::default()
        }),
        0,
    );
    acquire_on(&mut g, "free/1", "ben", del());
    acquire_on(&mut g, "tight/1", "ben", del());
    assert!(matches!(
        acquire_on(&mut g, "free/1", "you", None),
        Reply::Queued { .. }
    ));
    assert!(refused(&acquire_on(&mut g, "tight/1", "you", None)));
}

#[test]
fn queue_changed_names_each_waiters_intent() {
    let mut e = Engine::new(Config::default());
    acquire_on(&mut e, "k", "anna", None);
    let (_, ev) = e.apply(
        Command::Acquire {
            wait: true,
            key: "k".into(),
            actor: actor("ben", ActorKind::Code),
            class: WorkClass::Short,
            urgency: Urgency::Normal,
            window_ms: 1_000,
            intent: del(),
        },
        0,
    );
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::QueueChanged { queue, .. } if queue.len() == 1 && queue[0].intent == del()
    )));
}

// ---- offline reservations (ADR 0012) ---------------------------------------------

fn reserve_cmd(e: &mut Engine, t: Token, ms: Millis, now: Millis) -> (Reply, Vec<Event>) {
    e.apply(
        Command::Reserve {
            key: K.into(),
            token: t,
            duration_ms: ms,
        },
        now,
    )
}

fn extend_cmd(e: &mut Engine, t: Token, ms: Millis, now: Millis) -> Reply {
    e.apply(
        Command::Extend {
            key: K.into(),
            token: t,
            duration_ms: ms,
        },
        now,
    )
    .0
}

fn reserving_engine() -> Engine {
    Engine::new(Config {
        reserve_max_ms: 10_000,
        reserve_max_total_ms: 25_000,
        ..Config::default()
    })
}

fn expires(r: &Reply) -> Millis {
    match r {
        Reply::Owner { expires_at, .. } => *expires_at,
        other => panic!("no expiry in {other:?}"),
    }
}

#[test]
fn a_reservation_outlives_the_lease_window_and_needs_no_heartbeat() {
    let mut e = reserving_engine();
    let t = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    let (r, ev) = reserve_cmd(&mut e, t, 8_000, 100);
    assert_eq!(expires(&r), 8_100);
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::Reserved {
            first_at: 100,
            expires_at: 8_100,
            ..
        }
    )));
    // The lease window (1 s) has long passed; the reservation holds.
    e.apply(Command::Tick, 5_000);
    assert_eq!(owner(&e), Some(t));
    // A heartbeat never shortens it, and a retried acquire by the same actor does not either.
    assert_eq!(expires(&renew(&mut e, t, 6_000)), 8_100);
    let again = acquire(&mut e, "a", ActorKind::Human, WorkClass::Long, 1_000, 6_500);
    assert_eq!(expires(&again), 8_100);
    // After its end it lapses like a lease and the next waiter goes ahead.
    let w = token(&acquire(
        &mut e,
        "b",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        7_000,
    ));
    e.apply(Command::Tick, 8_100);
    assert_eq!(owner(&e), Some(w));
}

#[test]
fn a_reservation_is_clamped_to_the_server_cap() {
    let mut e = reserving_engine();
    let t = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    let (r, _) = reserve_cmd(&mut e, t, 1_000_000, 0);
    assert_eq!(expires(&r), 10_000);
}

#[test]
fn extend_moves_the_end_later_and_never_earlier() {
    let mut e = reserving_engine();
    let t = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    reserve_cmd(&mut e, t, 10_000, 0);
    // Reconnect at 4 s, ask for 10 s more: ends at 14 s.
    assert_eq!(expires(&extend_cmd(&mut e, t, 10_000, 4_000)), 14_000);
    // A shorter ask than what is left changes nothing.
    assert_eq!(expires(&extend_cmd(&mut e, t, 1_000, 5_000)), 14_000);
}

#[test]
fn the_total_limit_counts_from_the_first_grant() {
    let mut e = reserving_engine();
    let t = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    reserve_cmd(&mut e, t, 10_000, 0);
    assert_eq!(expires(&extend_cmd(&mut e, t, 10_000, 9_000)), 19_000);
    // The total is 25 s from the first grant: the next extension stops there.
    assert_eq!(expires(&extend_cmd(&mut e, t, 10_000, 18_000)), 25_000);
    // At the limit there is nothing left to give.
    assert_eq!(
        extend_cmd(&mut e, t, 10_000, 25_000),
        Reply::Error {
            code: ErrorCode::LimitExceeded
        }
    );
}

#[test]
fn a_prefix_policy_replaces_the_total_limit() {
    let mut e = reserving_engine();
    e.apply(
        Command::SetPolicy {
            prefix: "title/".into(),
            policy: Some(Policy {
                reserve_max_total_ms: Some(3_000),
                ..Policy::default()
            }),
        },
        0,
    );
    let t = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    let (r, _) = reserve_cmd(&mut e, t, 10_000, 0);
    assert_eq!(expires(&r), 3_000);
}

#[test]
fn only_the_owner_can_reserve_and_a_zero_duration_is_refused() {
    let mut e = reserving_engine();
    let a = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    let b = token(&acquire(
        &mut e,
        "b",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        1,
    ));
    assert_eq!(
        reserve_cmd(&mut e, b, 1_000, 2).0,
        Reply::Error {
            code: ErrorCode::NotOwner
        }
    );
    assert_eq!(
        reserve_cmd(&mut e, 9_999, 1_000, 2).0,
        Reply::Error {
            code: ErrorCode::UnknownToken
        }
    );
    assert_eq!(
        reserve_cmd(&mut e, a, 0, 2).0,
        Reply::Error {
            code: ErrorCode::InvalidWindow
        }
    );
    assert_eq!(
        extend_cmd(&mut e, a, 1_000, 2),
        Reply::Error {
            code: ErrorCode::NotReserved
        }
    );
}

#[test]
fn break_ends_a_reservation_and_promotes_the_next_waiter() {
    let mut e = reserving_engine();
    let a = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    let b = token(&acquire(
        &mut e,
        "b",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        1,
    ));
    reserve_cmd(&mut e, a, 10_000, 2);
    // The waiter sees the reservation in the record.
    assert!(e
        .status(K)
        .unwrap()
        .owner
        .as_ref()
        .unwrap()
        .reservation
        .is_some());
    let (r, ev) = e.apply(
        Command::Break {
            key: K.into(),
            then: None,
            by: None,
        },
        3,
    );
    assert_eq!(r, Reply::Ok);
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::Ended {
            reason: EndReason::Broken,
            ..
        }
    )));
    assert_eq!(owner(&e), Some(b));
    // A plain lease can be broken too (ADR 0013); nobody is left, so the key is free.
    assert_eq!(
        e.apply(
            Command::Break {
                key: K.into(),
                then: None,
                by: None
            },
            4
        )
        .0,
        Reply::Ok
    );
    assert_eq!(owner(&e), None);
    assert_eq!(
        e.apply(
            Command::Break {
                key: K.into(),
                then: None,
                by: None
            },
            5
        )
        .0,
        Reply::Error {
            code: ErrorCode::UnknownToken
        }
    );
}

#[test]
fn a_reservation_survives_a_snapshot_and_old_snapshots_still_load() {
    let mut e = reserving_engine();
    let a = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    reserve_cmd(&mut e, a, 10_000, 0);
    let json = serde_json::to_string(&e).unwrap();
    let back: Engine = serde_json::from_str(&json).unwrap();
    assert_eq!(e, back);
    // A snapshot written before reservations has no `reservation` field and no new config fields.
    let mut v: serde_json::Value = serde_json::from_str(&json).unwrap();
    fn strip(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                m.remove("reservation");
                m.remove("reserve_max_ms");
                m.remove("reserve_max_total_ms");
                m.values_mut().for_each(strip);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut v);
    let old: Engine = serde_json::from_value(v).unwrap();
    assert!(old
        .status(K)
        .unwrap()
        .owner
        .as_ref()
        .unwrap()
        .reservation
        .is_none());
}

#[test]
fn reservation_time_stops_while_nobody_serves() {
    let mut e = reserving_engine();
    let t = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    reserve_cmd(&mut e, t, 8_000, 0);
    e.apply(Command::Tick, 1_000);
    // Everything was down for 99 s (more than resume_gap_ms): the 7 s left are still 7 s left.
    e.apply(Command::Tick, 100_000);
    assert_eq!(owner(&e), Some(t));
    let end = e.status(K).unwrap().owner.as_ref().unwrap().expires_at;
    assert_eq!(end, 8_000 + 99_000);
    e.apply(Command::Tick, end - 1);
    assert_eq!(owner(&e), Some(t));
    e.apply(Command::Tick, end);
    assert_eq!(owner(&e), None);
}

#[test]
fn a_short_gap_counts_and_a_plain_lease_is_not_moved() {
    let mut e = reserving_engine();
    let a = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    reserve_cmd(&mut e, a, 8_000, 0);
    e.apply(Command::Tick, 20_000); // 20 s: below resume_gap_ms, so the reservation has already lapsed
    assert_eq!(owner(&e), None);
    // A lease is never moved by a gap.
    let b = token(&acquire(
        &mut e,
        "b",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        20_000,
    ));
    e.apply(Command::Tick, 100_000);
    assert_eq!(owner(&e), None);
    let _ = b;
}

#[test]
fn the_gap_rule_survives_a_snapshot_and_can_be_turned_off() {
    let mut e = reserving_engine();
    let a = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    reserve_cmd(&mut e, a, 8_000, 0);
    e.apply(Command::Tick, 1_000);
    // Save, "restart" two hours later, and load: the reservation still has what it had.
    let mut back: Engine = serde_json::from_str(&serde_json::to_string(&e).unwrap()).unwrap();
    back.apply(Command::Tick, 7_200_000);
    assert_eq!(owner(&back), Some(a));
    // Off (the manual test clock): time just passes.
    let mut off = Engine::new(Config {
        resume_gap_ms: 0,
        ..reserving_engine().config
    });
    let t = token(&acquire(
        &mut off,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    reserve_cmd(&mut off, t, 8_000, 0);
    off.apply(Command::Tick, 100_000);
    assert_eq!(owner(&off), None);
}

#[test]
fn a_reservation_cannot_be_delegated() {
    let mut e = reserving_engine();
    let a = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    let b = token(&acquire(
        &mut e,
        "b",
        ActorKind::Autonomous,
        WorkClass::Long,
        1_000,
        0,
    ));
    reserve_cmd(&mut e, a, 8_000, 0);
    let (r, _) = e.apply(
        Command::Delegate {
            key: K.into(),
            token: a,
            to: b,
        },
        10,
    );
    assert!(matches!(
        r,
        Reply::Error {
            code: ErrorCode::Reserved
        }
    ));
    assert_eq!(owner(&e), Some(a));
}

// ---- request for turn (ADR 0013) ----

fn asking_engine() -> Engine {
    Engine::new(Config {
        request_ttl_ms: 1_000,
        request_gap_ms: 100,
        max_reason_bytes: 16,
        resume_gap_ms: 0,
        ..Config::default()
    })
}

fn ask(e: &mut Engine, t: Token, reason: Option<&str>, now: Millis) -> (Reply, Vec<Event>) {
    e.apply(
        Command::RequestTurn {
            key: K.into(),
            token: t,
            actor: actor("ben", ActorKind::Human),
            reason: reason.map(Into::into),
            need_ms: Some(600_000),
        },
        now,
    )
}

fn decline(e: &mut Engine, owner: Token, to: Token, now: Millis) -> (Reply, Vec<Event>) {
    e.apply(
        Command::DeclineTurn {
            key: K.into(),
            token: owner,
            to,
            note: Some("not yet".into()),
        },
        now,
    )
}

fn open_request(e: &Engine, t: Token) -> Option<TurnRequest> {
    e.queue_view(K, 0)
        .into_iter()
        .find(|q| q.token == t)
        .and_then(|q| q.request)
}

fn two(e: &mut Engine) -> (Token, Token) {
    let a = token(&acquire(
        e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        100_000,
        0,
    ));
    let b = token(&acquire(
        e,
        "b",
        ActorKind::Human,
        WorkClass::Long,
        100_000,
        1,
    ));
    (a, b)
}

#[test]
fn a_queued_claim_can_ask_and_everyone_sees_it() {
    let mut e = asking_engine();
    let (a, b) = two(&mut e);
    let (r, ev) = ask(&mut e, b, Some("need 10 min"), 10);
    assert_eq!(r, Reply::Ok);
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::TurnRequested { token, request, .. }
            if *token == b && request.actor == "ben" && request.expires_at == 1_010
    )));
    let q = open_request(&e, b).unwrap();
    assert_eq!(
        (q.reason.as_deref(), q.need_ms),
        (Some("need 10 min"), Some(600_000))
    );
    // Asking changes no order and no ownership.
    assert_eq!(owner(&e), Some(a));
    // The queue event carries it too.
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::QueueChanged { queue, .. } if queue[0].request.is_some()
    )));
}

#[test]
fn only_a_queued_claim_may_ask() {
    let mut e = asking_engine();
    let (a, _b) = two(&mut e);
    let err = |code| Reply::Error { code };
    assert_eq!(ask(&mut e, a, None, 5).0, err(ErrorCode::NotQueued));
    assert_eq!(ask(&mut e, 999, None, 5).0, err(ErrorCode::NotQueued));
    let v = e.apply(
        Command::Observe {
            key: K.into(),
            actor: actor("v", ActorKind::Human),
            window_ms: 10_000,
            fields: vec![],
        },
        5,
    );
    let Reply::Viewer { token: vt, .. } = v.0 else {
        panic!("viewer")
    };
    assert_eq!(ask(&mut e, vt, None, 6).0, err(ErrorCode::NotQueued));
}

#[test]
fn a_new_request_replaces_the_old_one_after_the_gap() {
    let mut e = asking_engine();
    let (_a, b) = two(&mut e);
    ask(&mut e, b, Some("one"), 10);
    // Too soon.
    assert_eq!(
        ask(&mut e, b, Some("two"), 50).0,
        Reply::Error {
            code: ErrorCode::LimitExceeded
        }
    );
    assert_eq!(ask(&mut e, b, Some("two"), 200).0, Reply::Ok);
    assert_eq!(open_request(&e, b).unwrap().reason.as_deref(), Some("two"));
    // A reason over the cap is refused and changes nothing.
    assert_eq!(
        ask(&mut e, b, Some("this reason is far too long"), 500).0,
        Reply::Error {
            code: ErrorCode::LimitExceeded
        }
    );
    assert_eq!(open_request(&e, b).unwrap().reason.as_deref(), Some("two"));
}

#[test]
fn an_unanswered_request_lapses_and_the_gap_still_holds() {
    let mut e = asking_engine();
    let (_a, b) = two(&mut e);
    ask(&mut e, b, None, 10);
    e.apply(Command::Tick, 500);
    assert!(open_request(&e, b).is_some());
    let (_, ev) = e.apply(Command::Tick, 1_010);
    assert!(open_request(&e, b).is_none());
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::QueueChanged { queue, .. } if queue[0].request.is_none()
    )));
    // It may ask again once the gap has passed.
    assert_eq!(ask(&mut e, b, None, 1_100).0, Reply::Ok);
}

#[test]
fn a_request_lapses_on_time_even_when_the_last_tick_looked_far_ahead() {
    let mut e = asking_engine();
    let (_a, b) = two(&mut e);
    e.apply(Command::Tick, 5); // a full scan: the next one is due at the owner's end, far away
    ask(&mut e, b, None, 10);
    assert!(open_request(&e, b).is_some());
    let (_, ev) = e.apply(Command::Tick, 1_010);
    assert!(open_request(&e, b).is_none());
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::QueueChanged { queue, .. } if queue[0].request.is_none()
    )));
}

#[test]
fn a_caller_that_passes_an_older_time_does_not_move_a_lease_back() {
    let mut e = Engine::new(Config::default());
    let t = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        10_000,
        1_000,
    ));
    // The clock has seen 1_000; a renew stamped 400 is treated as 1_000, not as an earlier time.
    match renew(&mut e, t, 400) {
        Reply::Owner { expires_at, .. } => assert_eq!(expires_at, 11_000),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_owner_can_decline_and_only_the_owner() {
    let mut e = asking_engine();
    let (a, b) = two(&mut e);
    ask(&mut e, b, None, 10);
    assert_eq!(
        decline(&mut e, b, b, 20).0,
        Reply::Error {
            code: ErrorCode::NotOwner
        }
    );
    let (r, ev) = decline(&mut e, a, b, 20);
    assert_eq!(r, Reply::Ok);
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::TurnDeclined { token, note, actor, .. }
            if *token == b && note.as_deref() == Some("not yet") && actor.id == "a"
    )));
    assert!(open_request(&e, b).is_none());
    // Nothing left to decline.
    assert_eq!(
        decline(&mut e, a, b, 30).0,
        Reply::Error {
            code: ErrorCode::NotQueued
        }
    );
}

#[test]
fn accepting_is_delegate_and_the_grant_carries_the_request() {
    let mut e = asking_engine();
    let (a, b) = two(&mut e);
    ask(&mut e, b, Some("urgent fix"), 10);
    let (r, ev) = e.apply(
        Command::Delegate {
            key: K.into(),
            token: a,
            to: b,
        },
        20,
    );
    assert_eq!(r, Reply::Ok);
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::Granted { token, request: Some(q), .. }
            if *token == b && q.reason.as_deref() == Some("urgent fix")
    )));
    assert!(e
        .status(K)
        .unwrap()
        .owner
        .as_ref()
        .unwrap()
        .request
        .is_none());
}

#[test]
fn a_request_ends_when_the_claim_leaves() {
    let mut e = asking_engine();
    let (_a, b) = two(&mut e);
    ask(&mut e, b, None, 10);
    e.apply(
        Command::Leave {
            key: K.into(),
            token: b,
        },
        20,
    );
    assert!(e.requests("", 30).is_empty());
}

#[test]
fn requests_lists_open_ones_oldest_first_with_the_owner() {
    let mut e = asking_engine();
    let (_a, b) = two(&mut e);
    let c = token(&acquire(
        &mut e,
        "c",
        ActorKind::Autonomous,
        WorkClass::Short,
        100_000,
        2,
    ));
    ask(&mut e, c, Some("later"), 30);
    ask(&mut e, b, Some("earlier"), 10);
    let list = e.requests("title/", 40);
    assert_eq!(list.len(), 2);
    assert_eq!((list[0].token, list[0].owner.as_deref()), (b, Some("a")));
    assert_eq!(list[1].token, c);
    assert!(list[0].reserved_ms_left.is_none());
    assert!(e.requests("other/", 40).is_empty());
}

#[test]
fn a_request_to_a_reservation_is_recorded_with_time_left() {
    let mut e = Engine::new(Config {
        request_ttl_ms: 1_000_000,
        reserve_max_ms: 10_000,
        reserve_max_total_ms: 25_000,
        resume_gap_ms: 0,
        ..Config::default()
    });
    let (a, b) = two(&mut e);
    reserve_cmd(&mut e, a, 10_000, 2);
    ask(&mut e, b, Some("please"), 10);
    // The owner cannot delegate, so cannot accept.
    assert_eq!(
        e.apply(
            Command::Delegate {
                key: K.into(),
                token: a,
                to: b
            },
            11
        )
        .0,
        Reply::Error {
            code: ErrorCode::Reserved
        }
    );
    let list = e.requests("", 3_000);
    // The lease window (100 s) outlasts the 10 s reservation, so it sets the end.
    assert_eq!(list[0].reserved_ms_left, Some(97_000));
}

#[test]
fn break_with_then_serves_the_named_waiter_with_why_admin() {
    let mut e = asking_engine();
    let (a, b) = two(&mut e);
    let c = token(&acquire(
        &mut e,
        "c",
        ActorKind::Human,
        WorkClass::Long,
        100_000,
        2,
    ));
    ask(&mut e, c, Some("on call"), 10);
    // A waiter that is not queued is refused and nothing changes.
    assert_eq!(
        e.apply(
            Command::Break {
                key: K.into(),
                then: Some(999),
                by: None
            },
            20
        )
        .0,
        Reply::Error {
            code: ErrorCode::NotQueued
        }
    );
    assert_eq!(owner(&e), Some(a));
    let (r, ev) = e.apply(
        Command::Break {
            key: K.into(),
            then: Some(c),
            by: None,
        },
        20,
    );
    assert_eq!(r, Reply::Ok);
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::Ended { token, reason: EndReason::Broken, .. } if *token == a
    )));
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::Granted { token, why: Some(Why::Admin), request: Some(_), .. } if *token == c
    )));
    assert_eq!(owner(&e), Some(c));
    // The old owner's token no longer works; b is still waiting.
    assert_eq!(
        renew(&mut e, a, 21),
        Reply::Error {
            code: ErrorCode::UnknownToken
        }
    );
    assert_eq!(e.queue_view(K, 21)[0].token, b);
}

#[test]
fn break_on_a_plain_lease_without_then_uses_the_usual_order() {
    let mut e = asking_engine();
    let (a, b) = two(&mut e);
    let (r, ev) = e.apply(
        Command::Break {
            key: K.into(),
            then: None,
            by: None,
        },
        5,
    );
    assert_eq!(r, Reply::Ok);
    assert!(ev.iter().any(|v| matches!(
        v,
        Event::Granted { token, why: Some(Why::Fifo), .. } if *token == b
    )));
    assert_eq!(owner(&e), Some(b));
    assert_ne!(owner(&e), Some(a));
}

#[test]
fn requests_survive_a_snapshot_round_trip() {
    let mut e = asking_engine();
    let (_a, b) = two(&mut e);
    ask(&mut e, b, Some("keep"), 10);
    let json = serde_json::to_string(&e).unwrap();
    let back: Engine = serde_json::from_str(&json).unwrap();
    assert_eq!(open_request(&back, b), open_request(&e, b));
}

#[test]
fn the_wire_forms_of_the_new_commands_parse() {
    let c: Command = serde_json::from_str(r#"{"op":"break","key":"k"}"#).unwrap();
    assert_eq!(
        c,
        Command::Break {
            key: "k".into(),
            then: None,
            by: None
        }
    );
    let c: Command = serde_json::from_str(
        r#"{"op":"request_turn","key":"k","token":2,"actor":{"id":"ben","kind":"human"},"reason":"x"}"#,
    )
    .unwrap();
    assert!(matches!(c, Command::RequestTurn { need_ms: None, .. }));
    let c: Command =
        serde_json::from_str(r#"{"op":"decline_turn","key":"k","token":1,"to":2}"#).unwrap();
    assert!(matches!(c, Command::DeclineTurn { note: None, .. }));
}

#[test]
fn an_outage_moves_a_request_but_not_the_end_of_a_plain_lease() {
    let mut e = Engine::new(Config {
        request_ttl_ms: 1_000_000,
        request_gap_ms: 100,
        resume_gap_ms: 5_000,
        ..Config::default()
    });
    let a = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        0,
    ));
    let b = token(&acquire(
        &mut e,
        "b",
        ActorKind::Human,
        WorkClass::Long,
        1_000,
        1,
    ));
    ask(&mut e, b, None, 10);
    // Everything was down for 99 s: a plain lease has no offline right, so it lapses and b goes next.
    e.apply(Command::Tick, 100_000);
    assert_ne!(owner(&e), Some(a));
    assert_eq!(owner(&e), Some(b));
}

fn many(e: &mut Engine, id: &str, keys: &[&str], now: Millis) -> (Reply, Vec<Event>) {
    e.apply(
        Command::AcquireMany {
            keys: keys.iter().map(|k| k.to_string()).collect(),
            actor: actor(id, ActorKind::Autonomous),
            class: WorkClass::default(),
            urgency: Urgency::Normal,
            window_ms: 60_000,
            intent: None,
        },
        now,
    )
}

fn many_keys(r: &Reply) -> Vec<(&str, Token)> {
    match r {
        Reply::Owners { owners } => owners.iter().map(|h| (h.key.as_str(), h.token)).collect(),
        other => panic!("not taken: {other:?}"),
    }
}

#[test]
fn acquire_many_takes_a_free_set_in_sorted_order() {
    let mut e = Engine::new(Config::default());
    let (r, _) = many(&mut e, "a", &["k/c", "k/a", "k/b"], 1_000);
    let got = many_keys(&r);
    assert_eq!(
        got.iter().map(|g| g.0).collect::<Vec<_>>(),
        ["k/a", "k/b", "k/c"]
    );
    // One fresh token per key, in key order.
    assert!(got.windows(2).all(|w| w[0].1 < w[1].1));
    for (k, t) in got {
        assert_eq!(
            e.status(k).and_then(|r| r.owner.as_ref()).map(|o| o.token),
            Some(t)
        );
    }
}

#[test]
fn acquire_many_blocked_by_one_key_changes_nothing_and_names_every_blocker() {
    let mut e = Engine::new(Config::default());
    many(&mut e, "b", &["k/b"], 1_000);
    many(&mut e, "c", &["k/c"], 1_000);
    let before = e.len();
    let (r, ev) = many(&mut e, "a", &["k/a", "k/b", "k/c", "k/d"], 2_000);
    let Reply::BusyMany { blockers } = r else {
        panic!("expected busy_many")
    };
    assert_eq!(
        blockers.iter().map(|b| b.key.as_str()).collect::<Vec<_>>(),
        ["k/b", "k/c"]
    );
    assert_eq!(blockers[0].owner.id, "b");
    assert!(ev.is_empty());
    assert_eq!(e.len(), before);
    assert!(e.status("k/a").is_none() && e.status("k/d").is_none());
}

#[test]
fn acquire_many_never_queues_behind_a_waiter_either() {
    let mut e = Engine::new(Config::default());
    many(&mut e, "b", &["k/b"], 1_000);
    e.apply(
        Command::Acquire {
            wait: true,
            key: "k/b".into(),
            actor: actor("w", ActorKind::Autonomous),
            class: WorkClass::default(),
            urgency: Urgency::Normal,
            window_ms: 60_000,
            intent: None,
        },
        1_100,
    );
    let (r, _) = many(&mut e, "a", &["k/a", "k/b"], 1_200);
    assert!(matches!(r, Reply::BusyMany { .. }));
    assert_eq!(e.status("k/b").map(|r| r.queue.len()), Some(1));
}

#[test]
fn acquire_many_retry_by_the_owner_returns_the_same_tokens() {
    let mut e = Engine::new(Config::default());
    let first = many(&mut e, "a", &["k/a", "k/b"], 1_000).0;
    let again = many(&mut e, "a", &["k/b", "k/a"], 2_000).0;
    assert_eq!(many_keys(&first), many_keys(&again));
}

#[test]
fn acquire_many_a_failed_call_does_not_use_up_tokens() {
    let mut e = Engine::new(Config::default());
    many(&mut e, "b", &["k/b"], 1_000);
    many(&mut e, "a", &["k/a", "k/b"], 2_000);
    let (r, _) = many(&mut e, "c", &["k/c"], 3_000);
    // k/b took token 1, so the next free one is 2: the blocked call issued none.
    assert_eq!(many_keys(&r), [("k/c", 2)]);
}

#[test]
fn acquire_many_refuses_bad_sets_and_limits_without_changing_anything() {
    let mut e = Engine::new(Config {
        max_records: 2,
        ..Config::default()
    });
    assert_eq!(many(&mut e, "a", &[], 1_000).0, LIMIT);
    assert_eq!(many(&mut e, "a", &["k/a", "k/a"], 1_000).0, LIMIT);
    let too_many: Vec<String> = (0..=MAX_MANY_KEYS).map(|i| format!("k/{i:02}")).collect();
    let refs: Vec<&str> = too_many.iter().map(String::as_str).collect();
    assert_eq!(many(&mut e, "a", &refs, 1_000).0, LIMIT);
    // Three new records would pass max_records = 2: nothing is taken.
    assert_eq!(many(&mut e, "a", &["k/a", "k/b", "k/c"], 1_000).0, LIMIT);
    assert!(e.is_empty());
    let long = "x".repeat(Config::default().max_key_bytes + 1);
    assert_eq!(many(&mut e, "a", &["k/a", &long], 1_000).0, LIMIT);
    assert!(e.is_empty());
    // A set that fits is taken.
    assert!(matches!(
        many(&mut e, "a", &["k/a", "k/b"], 1_000).0,
        Reply::Owners { .. }
    ));
}

#[test]
fn acquire_many_checks_the_window_like_acquire() {
    let mut e = Engine::new(Config::default());
    let (r, _) = e.apply(
        Command::AcquireMany {
            keys: vec!["k/a".into()],
            actor: actor("a", ActorKind::Autonomous),
            class: WorkClass::default(),
            urgency: Urgency::Normal,
            window_ms: 0,
            intent: None,
        },
        1_000,
    );
    assert_eq!(
        r,
        Reply::Error {
            code: ErrorCode::InvalidWindow
        }
    );
}

#[test]
fn acquire_many_with_a_refusing_intent_config_retries_without_panicking() {
    let mut e = Engine::new(Config {
        refuse_behind: vec!["delete".into()],
        ..Config::default()
    });
    let take = |e: &mut Engine, keys: &[&str]| {
        e.apply(
            Command::AcquireMany {
                keys: keys.iter().map(|k| k.to_string()).collect(),
                actor: actor("a", ActorKind::Autonomous),
                class: WorkClass::default(),
                urgency: Urgency::Normal,
                window_ms: 60_000,
                intent: Some(vec!["delete".into()]),
            },
            1_000,
        )
    };
    let (first, _) = take(&mut e, &["k/a", "k/b"]);
    // The keys now carry a refusing intent, and the same actor asks again, with one more idle key.
    let (again, _) = take(&mut e, &["k/c", "k/b", "k/a"]);
    let a = many_keys(&first);
    let b = many_keys(&again);
    assert_eq!(a[0], b[0]);
    assert_eq!(a[1], b[1]);
    assert_eq!(b.len(), 3);
}

/// A `break` names no owner, so a retry of one whose reply was lost ends whoever holds the key by then. This stays so
/// for callers that use plain `break`; `break_owner` is the guarded form (ADR 0015, item 1), tested below.
#[test]
fn a_retried_break_ends_the_next_owners_hold() {
    let mut e = reserving_engine();
    let a = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        60_000,
        0,
    ));
    let b = token(&acquire(
        &mut e,
        "b",
        ActorKind::Human,
        WorkClass::Long,
        60_000,
        1,
    ));
    let brk = |e: &mut Engine, now| {
        e.apply(
            Command::Break {
                key: K.into(),
                then: None,
                by: Some("admin".into()),
            },
            now,
        )
        .0
    };
    assert_eq!(brk(&mut e, 2), Reply::Ok);
    let o = e.status(K).unwrap().owner.as_ref().unwrap().token;
    assert_eq!(o, b, "the break moved the key to b (a was {a})");
    // The admin's client never saw the first reply and sends the same break again.
    assert_eq!(brk(&mut e, 3), Reply::Ok);
    assert!(
        e.status(K).and_then(|r| r.owner.as_ref()).is_none(),
        "the retry ended b's hold, which nobody asked for"
    );
}

/// With the owner's token named, the retry of a break whose reply was lost ends nothing: the key has moved on.
#[test]
fn a_break_owner_ends_only_the_hold_it_names() {
    let mut e = reserving_engine();
    let a = token(&acquire(
        &mut e,
        "a",
        ActorKind::Human,
        WorkClass::Long,
        60_000,
        0,
    ));
    let b = token(&acquire(
        &mut e,
        "b",
        ActorKind::Human,
        WorkClass::Long,
        60_000,
        1,
    ));
    let brk = |e: &mut Engine, t: Token, now| {
        e.apply(
            Command::BreakOwner {
                key: K.into(),
                token: t,
                then: None,
                by: Some("admin".into()),
            },
            now,
        )
        .0
    };
    let unknown = Reply::Error {
        code: ErrorCode::UnknownToken,
    };
    // A wrong token changes nothing, even though the key is held.
    assert_eq!(brk(&mut e, b, 2), unknown);
    assert_eq!(owner(&e), Some(a));
    assert_eq!(brk(&mut e, a, 3), Reply::Ok);
    assert_eq!(owner(&e), Some(b));
    // The retry names a, who is gone: b keeps the key.
    assert_eq!(brk(&mut e, a, 4), unknown);
    assert_eq!(owner(&e), Some(b));
    // Naming the current owner still works.
    assert_eq!(brk(&mut e, b, 5), Reply::Ok);
    assert_eq!(owner(&e), None);
    // A key nobody holds answers the same.
    assert_eq!(brk(&mut e, b, 6), unknown);
}

/// The guard must not be a field a node can silently ignore: `break_owner` needs its token to be read at all.
#[test]
fn break_owner_is_its_own_op_and_needs_a_token() {
    let c: Command = serde_json::from_str(r#"{"op":"break_owner","key":"k","token":7}"#).unwrap();
    assert!(matches!(c, Command::BreakOwner { token: 7, .. }));
    assert!(serde_json::from_str::<Command>(r#"{"op":"break_owner","key":"k"}"#).is_err());
}

/// Review finding: the leases `acquire_many` grants were not registered as due, so after a tick had found nothing to
/// do the engine never looked at them again, and a node restored from a snapshot (which scans from zero) ended them
/// while the running nodes kept them.
#[test]
fn an_acquire_many_lease_lapses_after_an_idle_tick_and_after_a_reload() {
    let mut e = engine();
    assert!(ticked(&mut e, 10).is_empty());
    let (r, _) = e.apply(
        Command::AcquireMany {
            keys: vec!["k/a".into(), "k/b".into()],
            actor: actor("a", ActorKind::Autonomous),
            class: WorkClass::default(),
            urgency: Urgency::Normal,
            window_ms: 60_000,
            intent: None,
        },
        1_000,
    );
    let tokens: Vec<Token> = many_keys(&r).iter().map(|h| h.1).collect();
    assert_eq!(tokens.len(), 2);
    let json = serde_json::to_string(&e).unwrap();
    let mut back: Engine = serde_json::from_str(&json).unwrap();
    // Ticks 10 s apart, under the outage gap, so `resume` (which resets the schedule) does not hide the problem.
    for now in (11_000..61_000).step_by(10_000) {
        assert!(ticked(&mut e, now).is_empty());
        assert!(ticked(&mut back, now).is_empty());
    }
    let a = ticked(&mut e, 61_000);
    let b = ticked(&mut back, 61_000);
    for t in &tokens {
        assert!(ended(&a, *t), "the running engine kept {t}");
    }
    assert_eq!(
        a, b,
        "a restored engine must end the same leases at the same time"
    );
}

/// Repro for a review finding: engine limits come from each node's own flags, not from the log, so two nodes that apply
/// the same entries with different `--max-records` answer differently and their states diverge. Pins today's behaviour;
/// `docs/deploy.md` says to keep the flags identical, and nothing enforces it.
#[test]
fn nodes_with_different_limits_diverge_on_the_same_entries() {
    let cfg = |max_records| Config {
        max_records,
        ..Config::default()
    };
    let (mut a, mut b) = (Engine::new(cfg(1)), Engine::new(cfg(2)));
    for e in [&mut a, &mut b] {
        acquire_key(e, "k/1", "x", 0);
    }
    let (ra, _) = acquire_key(&mut a, "k/2", "x", 1);
    let (rb, _) = acquire_key(&mut b, "k/2", "x", 1);
    assert!(matches!(ra, Reply::Error { .. }), "{ra:?}");
    assert!(matches!(rb, Reply::Owner { .. }), "{rb:?}");
    assert_ne!(a.len(), b.len());
}

fn acquire_key(e: &mut Engine, key: &str, who: &str, now: Millis) -> (Reply, Vec<Event>) {
    e.apply(
        Command::Acquire {
            wait: false,
            key: key.into(),
            actor: actor(who, ActorKind::Autonomous),
            class: WorkClass::default(),
            urgency: Urgency::Normal,
            window_ms: 60_000,
            intent: None,
        },
        now,
    )
}

/// Which streams a `Tick` drops depends on `last_sweep`. Above `SWEEP_ALWAYS_BELOW` records cleanup runs at most once a
/// second, so a restored node must carry the schedule in its snapshot, or it cleans up at other moments than a node that
/// kept running, a dropped stream restarts at `seq_floor`, and the same entries number a key's events differently
/// (ADR 0015, item 4).
#[test]
fn a_restored_node_follows_the_same_cleanup_schedule_and_numbers_events_alike() {
    let cfg = Config {
        change_log_ttl_ms: 1_000,
        ..Config::default()
    };
    let mut n = [Engine::new(cfg.clone()), Engine::new(cfg)];
    fn both(n: &mut [Engine; 2], f: &mut dyn FnMut(&mut Engine)) {
        n.iter_mut().for_each(f);
    }
    // More records than SWEEP_ALWAYS_BELOW, so cleanup is limited to once a second.
    both(&mut n, &mut |e| {
        for i in 0..2_100 {
            let who = format!("w{i}");
            many_filler(e, &format!("fill/{i}"), &who, 0);
        }
    });
    // A busy key (high seq) and a quiet one, both idle again by t = 100.
    both(&mut n, &mut |e| {
        for _ in 0..5 {
            let (r, _) = acquire_key(e, "hot", "x", 100);
            let Reply::Owner { token, .. } = r else {
                panic!("{r:?}")
            };
            release_key(e, "hot", token, 100);
        }
        let (r, _) = acquire_key(e, "s", "x", 100);
        let Reply::Owner { token, .. } = r else {
            panic!("{r:?}")
        };
        release_key(e, "s", token, 100);
    });
    // Both clean up at t = 1000 (their first tick since the start); the streams are not yet old enough to drop.
    both(&mut n, &mut |e| {
        e.apply(Command::Tick, 1_000);
    });
    // `a` is restored from a snapshot, which loses `last_sweep`.
    n[0] = serde_json::from_slice(&serde_json::to_vec(&n[0]).unwrap()).unwrap();
    both(&mut n, &mut |e| {
        e.apply(Command::Tick, 1_200);
    });
    // The next event on "s" is numbered from the stream's head; it is the same on both.
    let head = |e: &Engine| e.changes_since("s", u64::MAX).unwrap_err().seq;
    let (ha, hb) = (head(&n[0]), head(&n[1]));
    assert_eq!(ha, hb, "restored node at {ha}, running node at {hb}");
    // And a snapshot written before the field existed still loads (the schedule then starts over, as it did).
    let mut v: serde_json::Value = serde_json::to_value(&n[1]).unwrap();
    v.as_object_mut().unwrap().remove("last_sweep");
    let old: Engine = serde_json::from_value(v).unwrap();
    assert_eq!(old.len(), n[1].len());
}

fn many_filler(e: &mut Engine, key: &str, who: &str, now: Millis) {
    e.apply(
        Command::Acquire {
            wait: false,
            key: key.into(),
            actor: actor(who, ActorKind::Autonomous),
            class: WorkClass::default(),
            urgency: Urgency::Normal,
            window_ms: 600_000,
            intent: None,
        },
        now,
    );
}

fn release_key(e: &mut Engine, key: &str, token: Token, now: Millis) {
    e.apply(
        Command::Release {
            key: key.into(),
            token,
            change: None,
            idempotency_key: None,
        },
        now,
    );
}
