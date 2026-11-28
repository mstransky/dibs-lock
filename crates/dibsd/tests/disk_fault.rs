//! A node whose disk fails stops instead of staying up and taking no writes; the others carry on and it catches up
//! when it comes back. Built with `--features fault-injection` (the test writes a `fault` file the server watches).
#![cfg(feature = "fault-injection")]

mod common;

use common::{cluster, leader};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn claim(n: &common::Node, key: &str) -> Option<Value> {
    let actor = json!({"id": "alice", "kind": "code"});
    n.call(json!({"id":1,"op":"acquire","key":key,"actor":actor,"window_ms":600000}))
}

/// A claim through whichever node leads now: a write has to reach the sick disk for it to fail.
fn poke(nodes: &[common::Node], key: &str) {
    for n in nodes {
        if let Some(r) = claim(n, key) {
            if r["result"] == "owner" {
                return;
            }
        }
    }
}

fn fails_and_exits(fault: &str, on_leader: bool) {
    let (mut nodes, dir) = cluster(&format!("fault-{fault}-{on_leader}"));
    for n in nodes.iter_mut() {
        n.start();
    }
    let lead = leader(&nodes, Duration::from_secs(30));
    let sick = if on_leader { lead } else { (lead + 1) % 3 };
    let held = claim(&nodes[lead], "before").expect("acquire");
    assert_eq!(held["result"], "owner", "{held}");

    std::fs::write(nodes[sick].data.join("fault"), fault).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    // The next write reaches the sick disk. It is not acknowledged by that node's failure alone: with the leader
    // sick the client sees an error or a retry elsewhere, never a lost claim.
    poke(&nodes, "during");

    let mut tries = 0;
    let end = Instant::now() + Duration::from_secs(40);
    while nodes[sick].exited().is_none() {
        assert!(
            Instant::now() < end,
            "node {} still up with a failing disk; its stderr:
{}",
            nodes[sick].id,
            nodes[sick].stderr()
        );
        tries += 1;
        poke(&nodes, &format!("poke{tries}"));
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(nodes[sick].exited(), Some(2));

    // The other two have a leader and keep what was acknowledged.
    let up: Vec<_> = nodes
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != sick)
        .map(|(i, _)| i)
        .collect();
    let end = Instant::now() + Duration::from_secs(30);
    let new_lead = loop {
        let found = up.iter().copied().find(|i| {
            nodes[*i]
                .call(json!({"id":1,"op":"ping"}))
                .is_some_and(|r| r["role"] == "leader")
        });
        if let Some(i) = found {
            break i;
        }
        assert!(Instant::now() < end, "no leader among the healthy nodes");
        std::thread::sleep(Duration::from_millis(100));
    };
    let st = nodes[new_lead]
        .call(json!({"id":2,"op":"status","key":"before"}))
        .unwrap();
    assert_eq!(st["record"]["owner"]["token"], held["token"], "{st}");
    let after = claim(&nodes[new_lead], "after").expect("acquire after");
    assert_eq!(after["result"], "owner", "{after}");

    // The disk is fixed, the node is restarted and catches up.
    std::fs::remove_file(nodes[sick].data.join("fault")).unwrap();
    nodes[sick].start();
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let seen = nodes[sick]
            .call(json!({"id":3,"op":"status","key":"after"}))
            .and_then(|r| r["record"]["owner"]["token"].as_u64());
        if seen == after["token"].as_u64() {
            break;
        }
        assert!(
            Instant::now() < end,
            "node {} did not catch up: {seen:?}",
            nodes[sick].id
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_leader_with_a_full_disk_exits_and_the_others_carry_on() {
    fails_and_exits("full", true);
}

#[test]
fn a_follower_with_a_failing_fsync_exits_and_catches_up_later() {
    fails_and_exits("sync", false);
}
