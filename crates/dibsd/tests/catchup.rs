//! A follower that was down while the leader purged its log catches up with a snapshot, not with the log.

mod common;

use common::{cluster, leader};
use serde_json::json;
use std::time::{Duration, Instant};

#[test]
fn a_follower_that_fell_behind_the_purged_log_installs_a_snapshot() {
    let (mut nodes, dir) = cluster("far");
    for n in nodes.iter_mut() {
        n.start();
    }
    let lead = leader(&nodes, Duration::from_secs(30));
    let behind = (lead + 1) % 3;
    nodes[behind].stop();

    // Far more entries than --snapshot-every keeps, so the leader purges what the follower is missing.
    let actor = json!({"id": "alice", "kind": "code"});
    for i in 0..300 {
        let key = format!("k{}", i % 10);
        let a = nodes[lead]
            .call(json!({"id":1,"op":"acquire","key":key,"actor":actor,"window_ms":60000}))
            .expect("acquire");
        assert_eq!(a["result"], "owner", "{a}");
        let r = nodes[lead].call(json!({"id":2,"op":"release","key":key,"token":a["token"]}));
        assert_eq!(r.unwrap()["result"], "ok");
    }
    // A last claim that must show up on the node that comes back.
    let held = nodes[lead]
        .call(json!({"id":3,"op":"acquire","key":"final","actor":actor,"window_ms":600000}))
        .unwrap();
    assert_eq!(held["result"], "owner", "{held}");

    assert_eq!(
        nodes[behind].metric("dibs_raft_snapshots_installed_total"),
        None,
        "down node"
    );
    nodes[behind].start();
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let n = &nodes[behind];
        let installed = n.metric("dibs_raft_snapshots_installed_total").unwrap_or(0);
        let owner = n
            .call(json!({"id":1,"op":"status","key":"final"}))
            .and_then(|r| r["record"]["owner"]["token"].as_u64());
        if installed >= 1 && owner == held["token"].as_u64() {
            break;
        }
        assert!(
            Instant::now() < end,
            "node {} after 30 s: installed {installed}, owner of `final` {owner:?}",
            n.id
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    // The nodes that never fell behind installed nothing.
    for (i, n) in nodes.iter().enumerate() {
        if i != behind {
            assert_eq!(
                n.metric("dibs_raft_snapshots_installed_total"),
                Some(0),
                "node {}",
                n.id
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
