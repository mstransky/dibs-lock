//! The on-disk log survives a restart, with fsync on and with `--no-flush`.

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use dibs_core::{Actor, ActorKind, Command, Config, Reply, Urgency, WorkClass};
use dibs_raft::{LogStore, NetworkFactory, Raft, Request, Router, StateMachine};
use openraft::BasicNode;

fn acquire(key: &str, who: &str) -> Command {
    Command::Acquire {
        key: key.into(),
        actor: Actor {
            id: who.into(),
            kind: ActorKind::Code,
            principal: None,
        },
        class: WorkClass::Long,
        urgency: Urgency::Normal,
        window_ms: 60_000,
        intent: None,
    }
}

async fn start(dir: &std::path::Path, flush: bool, init: bool) -> (Raft, StateMachine) {
    let sm = StateMachine::new(Config::default());
    let cfg = openraft::Config {
        heartbeat_interval: 50,
        election_timeout_min: 150,
        election_timeout_max: 300,
        ..Default::default()
    };
    let raft = Raft::new(
        1,
        Arc::new(cfg.validate().unwrap()),
        NetworkFactory::new(1, Router::default()),
        LogStore::open(dir, flush).unwrap(),
        sm.clone(),
    )
    .await
    .unwrap();
    if init {
        raft.initialize(
            [(1, BasicNode::new("n1"))]
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>(),
        )
        .await
        .unwrap();
    }
    for _ in 0..100 {
        if raft.current_leader().await == Some(1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (raft, sm)
}

async fn restart_keeps_claims(flush: bool) {
    let dir = std::env::temp_dir().join(format!("dibs-raft-{}-{flush}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let (raft, _sm) = start(&dir, flush, true).await;
    let Reply::Owner { token: t1, .. } = raft
        .client_write(Request {
            cmd: acquire("k", "alice"),
            now: 100,
        })
        .await
        .unwrap()
        .data
        .reply
    else {
        panic!("alice should own k");
    };
    raft.shutdown().await.unwrap();

    // A crash mid-write leaves a torn last line; it is ignored.
    std::fs::OpenOptions::new()
        .append(true)
        .open(dir.join("raft.log"))
        .unwrap()
        .write_all(b"{\"Entry\":{\"log_")
        .unwrap();

    let (raft, sm) = start(&dir, flush, false).await;
    let owner = sm
        .read(|e| {
            e.status("k")
                .and_then(|r| r.owner.as_ref().map(|c| (c.actor.id.clone(), c.token)))
        })
        .await;
    assert_eq!(owner, Some(("alice".to_string(), t1)));
    let Reply::Queued { token: t2, .. } = raft
        .client_write(Request {
            cmd: acquire("k", "bob"),
            now: 200,
        })
        .await
        .unwrap()
        .data
        .reply
    else {
        panic!("bob should queue");
    };
    assert!(t2 > t1);
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn restart_with_flush() {
    restart_keeps_claims(true).await;
}

#[tokio::test]
async fn restart_without_flush() {
    restart_keeps_claims(false).await;
}
