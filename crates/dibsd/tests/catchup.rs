//! A follower that was down while the leader purged its log catches up with a snapshot, not with the log.

mod common;

use common::{call_leader, cluster, leader};
use serde_json::json;
use std::time::{Duration, Instant};

#[test]
fn a_follower_that_fell_behind_the_purged_log_installs_a_snapshot() {
    let (mut nodes, dir) = cluster("far");
    for n in nodes.iter_mut() {
        n.start();
    }
    let mut lead = leader(&nodes, Duration::from_secs(30));
    let behind = (lead + 1) % 3;
    nodes[behind].stop();

    // Far more entries than --snapshot-every keeps, so the leader purges what the follower is missing.
    let actor = json!({"id": "alice", "kind": "code"});
    for i in 0..300 {
        let key = format!("k{}", i % 10);
        let a = call_leader(
            &nodes,
            &mut lead,
            json!({"id":1,"op":"acquire","key":key,"actor":actor,"window_ms":60000}),
        )
        .expect("acquire");
        assert_eq!(a["result"], "owner", "{a}");
        let r = call_leader(
            &nodes,
            &mut lead,
            json!({"id":2,"op":"release","key":key,"token":a["token"]}),
        );
        assert_eq!(r.unwrap()["result"], "ok");
    }
    // A last claim that must show up on the node that comes back.
    let held = call_leader(
        &nodes,
        &mut lead,
        json!({"id":3,"op":"acquire","key":"final","actor":actor,"window_ms":600000}),
    )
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
    // The leader built snapshots on the way (the log was purged) and says how old the last one is and what it cost.
    assert!(
        nodes[lead]
            .metric("dibs_snapshot_age_seconds")
            .unwrap_or(999)
            < 60,
        "the leader reports its last snapshot"
    );
    assert!(nodes[lead].metric("dibs_snapshot_duration_ms").is_some());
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

/// A snapshot of a few megabytes does not fit one peer message, so it has to arrive in pieces.
#[test]
fn a_snapshot_many_times_the_size_of_a_message_arrives_in_chunks() {
    let (mut nodes, dir) = cluster("big");
    for n in nodes.iter_mut() {
        n.start();
    }
    let mut lead = leader(&nodes, Duration::from_secs(30));
    let behind = (lead + 1) % 3;
    nodes[behind].stop();

    // 300 claims whose actor name is long (1,000 bytes, under the --max-key-bytes cap): the snapshot is well over one 256 KiB chunk.
    let pad = "x".repeat(1_000);
    let mut last = json!(null);
    for i in 0..300 {
        let actor = json!({"id": format!("{i}-{pad}"), "kind": "code"});
        last = call_leader(
            &nodes,
            &mut lead,
            json!({"id":1,"op":"acquire","key":format!("k{i}"),"actor":actor,"window_ms":600000}),
        )
        .expect("acquire");
        assert_eq!(last["result"], "owner", "{last}");
    }
    // The snapshot interval follows the state (twice 300 records), so churn past it for the log to be purged.
    let small = json!({"id": "bob", "kind": "code"});
    for _ in 0..500 {
        let a = call_leader(
            &nodes,
            &mut lead,
            json!({"id":1,"op":"acquire","key":"churn","actor":small,"window_ms":60000}),
        )
        .expect("acquire");
        let r = call_leader(
            &nodes,
            &mut lead,
            json!({"id":2,"op":"release","key":"churn","token":a["token"]}),
        );
        assert_eq!(r.unwrap()["result"], "ok");
    }

    nodes[behind].start();
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        let n = &nodes[behind];
        let installed = n.metric("dibs_raft_snapshots_installed_total").unwrap_or(0);
        let owner = n
            .call(json!({"id":1,"op":"status","key":"k299"}))
            .and_then(|r| r["record"]["owner"]["token"].as_u64());
        if installed >= 1 && owner == last["token"].as_u64() {
            break;
        }
        assert!(
            Instant::now() < end,
            "node {} after 60 s: installed {installed}, owner of `k299` {owner:?}",
            n.id
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_node_with_no_leader_counts_the_time_it_fails_closed() {
    let (mut nodes, dir) = cluster("noleader");
    for n in nodes.iter_mut() {
        n.start();
    }
    let lead = leader(&nodes, Duration::from_secs(30));
    let alone = (lead + 1) % 3;
    let other = (lead + 2) % 3;
    assert_eq!(nodes[alone].metric("dibs_no_leader_seconds_total"), Some(0));
    // Leave one node: no quorum, so no leader can be elected and its writes fail closed.
    nodes[lead].stop();
    nodes[other].stop();
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let t = nodes[alone]
            .metric("dibs_no_leader_seconds_total")
            .unwrap_or(0);
        if t >= 2 {
            break;
        }
        assert!(Instant::now() < end, "after 30 s the counter is {t}");
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_larger_state_is_snapshotted_less_often_than_the_count_alone_says() {
    // The harness runs with --snapshot-every 20, so a small state snapshots every 20 entries.
    let (mut nodes, dir) = cluster("bysize");
    for n in nodes.iter_mut() {
        n.start();
    }
    let mut lead = leader(&nodes, Duration::from_secs(30));
    let actor = json!({"id": "alice", "kind": "code"});
    for i in 0..100 {
        let a = call_leader(&nodes, &mut lead, json!({"id":1,"op":"acquire","key":format!("held{i}"),"actor":actor,"window_ms":600000}))
            .expect("acquire");
        assert_eq!(a["result"], "owner", "{a}");
    }
    // 100 records: the next snapshot waits for 200 entries, not 20.
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(nodes[lead].metric("dibs_raft_snapshot_index"), Some(0));
    for _ in 0..150 {
        let a = call_leader(
            &nodes,
            &mut lead,
            json!({"id":1,"op":"acquire","key":"hot","actor":actor,"window_ms":60000}),
        )
        .expect("acquire");
        let r = call_leader(
            &nodes,
            &mut lead,
            json!({"id":2,"op":"release","key":"hot","token":a["token"]}),
        );
        assert_eq!(r.unwrap()["result"], "ok");
    }
    let end = Instant::now() + Duration::from_secs(15);
    while nodes[lead].metric("dibs_raft_snapshot_index").unwrap_or(0) == 0 {
        assert!(Instant::now() < end, "no snapshot after 400 entries");
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
