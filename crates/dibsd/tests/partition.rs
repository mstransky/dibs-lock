//! A cluster of real `dibsd` processes split in two. Built with `--features fault-injection`: the test writes a
//! `cut` file into a node's data directory and the node drops its messages to the nodes listed there.
#![cfg(feature = "fault-injection")]

mod common;

use common::{cluster, leader, Node};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn claim(n: &Node, key: &str, who: &str) -> Option<Value> {
    let actor = json!({"id": who, "kind": "code"});
    n.call(json!({"id":1,"op":"acquire","key":key,"actor":actor,"window_ms":600000}))
}

fn owner(n: &Node, key: &str) -> Option<String> {
    n.call(json!({"id":1,"op":"status","key":key}))?["record"]["owner"]["actor"]["id"]
        .as_str()
        .map(String::from)
}

fn leaders(nodes: &[Node]) -> Vec<usize> {
    (0..nodes.len())
        .filter(|i| {
            nodes[*i]
                .call(json!({"id":1,"op":"ping"}))
                .is_some_and(|r| r["role"] == "leader")
        })
        .collect()
}

#[test]
fn a_leader_cut_off_from_the_others_takes_no_writes_and_the_cluster_heals() {
    let (mut nodes, dir) = cluster("split");
    for n in nodes.iter_mut() {
        n.start();
    }
    let old = leader(&nodes, Duration::from_secs(30));
    let rest: Vec<usize> = (0..3).filter(|i| *i != old).collect();
    assert_eq!(
        claim(&nodes[old], "before", "alice").expect("acquire")["result"],
        "owner"
    );

    // Split: the old leader on one side, the other two on the other, in both directions.
    let ids = |of: &[usize]| of.iter().map(|i| i + 1).collect::<Vec<_>>();
    nodes[old].cut_to(&ids(&rest));
    for i in &rest {
        nodes[*i].cut_to(&[old + 1]);
    }

    // The two others elect a leader and take writes.
    let end = Instant::now() + Duration::from_secs(30);
    let new = loop {
        if let Some(i) = rest.iter().find(|i| {
            nodes[**i]
                .call(json!({"id":1,"op":"ping"}))
                .is_some_and(|r| r["role"] == "leader")
        }) {
            break *i;
        }
        assert!(Instant::now() < end, "the majority side elected no leader");
        std::thread::sleep(Duration::from_millis(200));
    };
    let won = claim(&nodes[new], "won", "bob").expect("acquire on the majority side");
    assert_eq!(won["result"], "owner", "{won}");

    // The old leader cannot commit anything while it is alone.
    for _ in 0..3 {
        let r = claim(&nodes[old], "lost", "alice");
        assert!(
            r.as_ref().is_none_or(|r| r["result"] != "owner"),
            "a leader without a quorum acknowledged a claim: {r:?}"
        );
    }

    // Heal: one leader, and all three hold the same claims; the unacknowledged one is nowhere.
    for n in &nodes {
        n.cut_to(&[]);
    }
    let end = Instant::now() + Duration::from_secs(40);
    loop {
        let same = nodes.iter().all(|n| {
            owner(n, "before").as_deref() == Some("alice")
                && owner(n, "won").as_deref() == Some("bob")
        });
        if same && leaders(&nodes).len() == 1 {
            break;
        }
        assert!(
            Instant::now() < end,
            "no convergence: leaders {:?}, owners {:?}",
            leaders(&nodes),
            nodes
                .iter()
                .map(|n| (owner(n, "before"), owner(n, "won")))
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    for n in &nodes {
        assert_eq!(
            owner(n, "lost"),
            None,
            "node {} kept an unacknowledged claim",
            n.id
        );
    }
    // And the healed cluster takes writes through any node that leads.
    let lead = leader(&nodes, Duration::from_secs(10));
    assert_eq!(
        claim(&nodes[lead], "after", "carol").expect("acquire")["result"],
        "owner"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
