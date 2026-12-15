//! The on-disk log survives a restart, with fsync on and with `--no-flush`.

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use dibs_core::{Actor, ActorKind, Command, Config, Reply, Urgency, WorkClass};
use dibs_raft::{
    Fault, LogStore, NetworkFactory, Node as Member, Raft, Request, Router, StateMachine,
};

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

/// Boot one node on `dir` and keep a handle on its log store, to fail the disk under it.
async fn boot_with_store(dir: &std::path::Path, init: bool) -> (Raft, StateMachine, LogStore) {
    let sm = StateMachine::new(Config::default());
    let cfg = openraft::Config {
        heartbeat_interval: 50,
        election_timeout_min: 150,
        election_timeout_max: 300,
        ..Default::default()
    };
    let store = LogStore::open(dir, true).unwrap();
    let raft = Raft::new(
        1,
        Arc::new(cfg.validate().unwrap()),
        NetworkFactory::new(1, Router::default()),
        store.clone(),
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
    (raft, sm, store)
}

async fn owner_of(sm: &StateMachine, key: &str) -> Option<String> {
    let key = key.to_string();
    sm.read(move |e| {
        e.status(&key)
            .and_then(|r| r.owner.as_ref().map(|c| c.actor.id.clone()))
    })
    .await
}

/// A disk that fails must never turn into an acknowledgement: the write that hit it is not acknowledged, the node
/// stops taking writes (nothing is glued after a torn record), and the journal opens again with everything that
/// was acknowledged and nothing the failed write left half done.
async fn failing_disk_is_never_acknowledged(fault: Fault, after_bytes: usize) {
    let tag = format!("{fault:?}").replace([' ', '{', '}', ':'], "");
    let dir = std::env::temp_dir().join(format!(
        "dibs-raft-fault-{tag}-{after_bytes}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);

    let (raft, _sm, store) = boot_with_store(&dir, true).await;
    for (k, who) in [("a", "alice"), ("b", "bob")] {
        let r = raft
            .client_write(Request::new(acquire(k, who), 100))
            .await
            .unwrap();
        assert!(matches!(r.data.reply, Reply::Owner { .. }));
    }
    store.inject(Some(fault)).await;
    let failed = tokio::time::timeout(
        Duration::from_secs(5),
        raft.client_write(Request::new(acquire("c", "carol"), 200)),
    )
    .await;
    assert!(
        !matches!(failed, Ok(Ok(_))),
        "a write that hit a failing disk was acknowledged: {failed:?}"
    );
    // The node does not carry on writing after the failure, even if the disk came back.
    store.inject(None).await;
    let later = tokio::time::timeout(
        Duration::from_secs(5),
        raft.client_write(Request::new(acquire("d", "dave"), 300)),
    )
    .await;
    assert!(
        !matches!(later, Ok(Ok(_))),
        "the node kept taking writes after a storage error: {later:?}"
    );
    drop(raft);
    drop(store);
    tokio::time::sleep(Duration::from_millis(300)).await;

    // After a restart: the acknowledged claims are there, the unacknowledged one is not, and writing works again.
    let (raft, sm, _store) = boot_with_store(&dir, false).await;
    assert_eq!(owner_of(&sm, "a").await.as_deref(), Some("alice"));
    assert_eq!(owner_of(&sm, "b").await.as_deref(), Some("bob"));
    assert_eq!(owner_of(&sm, "d").await, None);
    let r = raft
        .client_write(Request::new(acquire("e", "eve"), 400))
        .await
        .unwrap();
    assert!(matches!(r.data.reply, Reply::Owner { .. }));
    raft.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_full_disk_before_any_byte_is_not_acknowledged() {
    failing_disk_is_never_acknowledged(Fault::DiskFull { after_bytes: 0 }, 0).await;
}

#[tokio::test]
async fn a_full_disk_in_the_middle_of_a_record_is_not_acknowledged() {
    failing_disk_is_never_acknowledged(Fault::DiskFull { after_bytes: 40 }, 40).await;
}

#[tokio::test]
async fn a_failed_fsync_is_not_acknowledged() {
    failing_disk_is_never_acknowledged(Fault::SyncFails, 0).await;
}

/// An entry of this build's own shape, with the command swapped for one it does not know: what a newer version could
/// have acknowledged. Parseable JSON, not parseable as a record.
fn a_record_from_a_newer_version(path: &std::path::Path) -> Vec<u8> {
    let text = std::fs::read_to_string(path).unwrap();
    let line = text
        .lines()
        .rev()
        .find(|l| l.contains("\"op\":\"acquire\""))
        .expect("an entry with a command");
    let mut v = line.replace("\"op\":\"acquire\"", "\"op\":\"a_command_from_the_future\"");
    v.push('\n');
    v.into_bytes()
}

async fn a_log_with_one_entry(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("dibs-raft-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (raft, _sm) = start(&dir, true, true).await;
    raft.client_write(Request::new(acquire("a", "alice"), 100))
        .await
        .unwrap();
    raft.shutdown().await.unwrap();
    dir
}

/// A whole line (newline and all) that this build cannot read, but that is JSON, is not a crash tear: it may be an
/// entry a newer version acknowledged. Open refuses and leaves the file as it was, instead of cutting the entry off.
#[tokio::test]
async fn a_complete_line_that_does_not_parse_is_refused_not_dropped() {
    let dir = a_log_with_one_entry("future").await;
    let path = dir.join("raft.log");
    let future = a_record_from_a_newer_version(&path);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&future)
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let err = LogStore::open(&dir, true).err().expect("must refuse");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("newer dibsd"), "{err}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the file was changed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// After a power cut a file system can leave zeroed or stale blocks at the end, and a whole last line of them is
/// not JSON. That is a tear that happens to end in a newline: the node starts, and cuts it off.
#[tokio::test]
async fn a_last_line_of_garbage_is_cut_off_like_a_tear() {
    let dir = a_log_with_one_entry("garbage-tail").await;
    let path = dir.join("raft.log");
    let before = std::fs::read(&path).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    f.write_all(
        b"\0\0\0\0\0\0\0\0 rest of a record\"}}
",
    )
    .unwrap();
    drop(f);
    LogStore::open(&dir, true).expect("a garbage tail must not stop the node");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Garbage with records after it is damage in the middle of the journal, not a tear: refuse, change nothing.
#[tokio::test]
async fn garbage_followed_by_a_record_is_refused() {
    let dir = a_log_with_one_entry("garbage-middle").await;
    let path = dir.join("raft.log");
    let good = std::fs::read(&path).unwrap();
    let last = good
        .split_inclusive(|b| *b == b'\n')
        .next_back()
        .unwrap()
        .to_vec();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    f.write_all(
        b"\0\0\0\0 damaged
",
    )
    .unwrap();
    f.write_all(&last).unwrap();
    drop(f);
    let before = std::fs::read(&path).unwrap();
    let err = LogStore::open(&dir, true).err().expect("must refuse");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}
