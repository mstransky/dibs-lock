//! The on-disk log survives a restart, with fsync on and with `--no-flush`.

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use dibs_core::{Actor, ActorKind, Command, Config, Reply, Urgency, WorkClass};
use dibs_raft::{LogStore, NetworkFactory, Node as Member, Raft, Request, Router, StateMachine};

fn acquire(key: &str, who: &str) -> Command {
    Command::Acquire {
        wait: true,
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
            [(1, Member::new("n1", ""))]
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
        .client_write(Request::new(acquire("k", "alice"), 100))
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
        .client_write(Request::new(acquire("k", "bob"), 200))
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

/// With snapshots every 20 entries, the journal stays small and a restart
/// still finds every claim, because the state comes from the snapshot file.
#[tokio::test]
async fn snapshot_and_purge_bound_the_journal() {
    let dir = std::env::temp_dir().join(format!("dibs-raft-snap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let boot = |init: bool| {
        let dir = dir.clone();
        async move {
            let sm = StateMachine::open(Config::default(), &dir).unwrap();
            let cfg = openraft::Config {
                heartbeat_interval: 50,
                election_timeout_min: 150,
                election_timeout_max: 300,
                snapshot_policy: openraft::SnapshotPolicy::LogsSinceLast(20),
                max_in_snapshot_log_to_keep: 5,
                ..Default::default()
            };
            let raft = Raft::new(
                1,
                Arc::new(cfg.validate().unwrap()),
                NetworkFactory::new(1, Router::default()),
                LogStore::open(&dir, true).unwrap(),
                sm.clone(),
            )
            .await
            .unwrap();
            if init {
                raft.initialize(
                    [(1, Member::new("n1", ""))]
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
    };

    let (raft, _sm) = boot(true).await;
    let mut last = 0;
    for i in 0..300u64 {
        let r = raft
            .client_write(Request::new(acquire(&format!("k{i}"), "alice"), 100 + i))
            .await
            .unwrap();
        if let Reply::Owner { token, .. } = r.data.reply {
            last = token;
        }
    }
    // Give the snapshot and purge a moment to land.
    tokio::time::sleep(Duration::from_millis(500)).await;
    raft.shutdown().await.unwrap();
    assert!(dir.join("snapshot.json").exists());
    let lines = std::fs::read_to_string(dir.join("raft.log"))
        .unwrap()
        .lines()
        .count();
    assert!(
        lines < 120,
        "journal not compacted: {lines} lines for 300 writes"
    );

    let (raft, sm) = boot(false).await;
    for i in [0u64, 150, 299] {
        let owner = sm
            .read(|e| {
                e.status(&format!("k{i}"))
                    .and_then(|r| r.owner.as_ref().map(|c| c.actor.id.clone()))
            })
            .await;
        assert_eq!(owner.as_deref(), Some("alice"), "k{i} lost");
    }
    let Reply::Owner { token, .. } = raft
        .client_write(Request::new(acquire("fresh", "bob"), 1_000))
        .await
        .unwrap()
        .data
        .reply
    else {
        panic!("bob should own fresh");
    };
    assert!(token > last, "tokens must keep increasing");
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A torn tail is cut off on open. Writes made after it, and the vote, survive
/// the next restart too (they used to be glued onto the torn line and lost).
#[tokio::test]
async fn writes_after_a_torn_tail_survive_another_restart() {
    let dir = std::env::temp_dir().join(format!("dibs-raft-torn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let tear = |bytes: &[u8]| {
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.join("raft.log"))
            .unwrap()
            .write_all(bytes)
            .unwrap();
    };

    let (raft, _sm) = start(&dir, true, true).await;
    raft.client_write(Request::new(acquire("a", "alice"), 100))
        .await
        .unwrap();
    raft.shutdown().await.unwrap();

    // First tear ends inside a multibyte character, so it is not valid UTF-8.
    tear(b"{\"Entry\":{\"x\":\"\xc5");
    let (raft, _sm) = start(&dir, true, false).await;
    raft.client_write(Request::new(acquire("b", "bob"), 200))
        .await
        .unwrap();
    raft.shutdown().await.unwrap();

    let (raft, sm) = start(&dir, true, false).await;
    for k in ["a", "b"] {
        let owner = sm
            .read(|e| e.status(k).and_then(|r| r.owner.is_some().then_some(())))
            .await;
        assert!(owner.is_some(), "{k} lost after the second restart");
    }
    raft.shutdown().await.unwrap();

    // Damage in the middle of the file is an error, not silent loss.
    let path = dir.join("raft.log");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    lines.insert(2, "garbage");
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    assert!(LogStore::open(&dir, true).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A crash can cut the journal at any byte. Whatever the cut, open succeeds, drops
/// only the incomplete last record, and a second open changes nothing.
#[tokio::test]
async fn a_journal_cut_at_every_byte_opens_cleanly() {
    let dir = std::env::temp_dir().join(format!("dibs-raft-cut-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (raft, _sm) = start(&dir, true, true).await;
    for i in 0..4 {
        raft.client_write(Request::new(acquire(&format!("k{i}"), "alice"), 100 + i))
            .await
            .unwrap();
    }
    raft.shutdown().await.unwrap();
    let full = std::fs::read(dir.join("raft.log")).unwrap();
    assert!(full.len() > 500, "journal too small to be a useful test");

    let work = std::env::temp_dir().join(format!("dibs-raft-cut-work-{}", std::process::id()));
    for cut in 0..=full.len() {
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        let path = work.join("raft.log");
        std::fs::write(&path, &full[..cut]).unwrap();
        LogStore::open(&work, true).unwrap_or_else(|e| panic!("cut at {cut}: {e}"));
        let kept = std::fs::read(&path).unwrap();
        let end = full[..cut]
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |p| p + 1);
        assert_eq!(kept.len(), end, "cut at {cut}: kept the wrong length");
        LogStore::open(&work, true).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            kept,
            "cut at {cut}: second open changed it"
        );
    }
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_dir_all(&dir);
}
