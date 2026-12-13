//! Three in-process nodes: election, replication, failover (ADR 0008).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use dibs_core::{Actor, ActorKind, Command, Config, Reply, Urgency, WorkClass};
use dibs_raft::{
    LogStore, NetworkFactory, Node as Member, NodeId, Raft, Request, Router, StateMachine,
};

struct Node {
    raft: Raft,
    sm: StateMachine,
}

fn raft_config() -> Arc<openraft::Config> {
    Arc::new(
        openraft::Config {
            heartbeat_interval: 50,
            election_timeout_min: 150,
            election_timeout_max: 300,
            ..Default::default()
        }
        .validate()
        .unwrap(),
    )
}

async fn cluster() -> (Router, BTreeMap<NodeId, Node>) {
    let router = Router::default();
    let mut nodes = BTreeMap::new();
    for id in 1..=3u64 {
        let sm = StateMachine::new(Config::default());
        let raft = Raft::new(
            id,
            raft_config(),
            NetworkFactory::new(id, router.clone()),
            LogStore::default(),
            sm.clone(),
        )
        .await
        .unwrap();
        router.register(id, raft.clone());
        nodes.insert(id, Node { raft, sm });
    }
    let members: BTreeMap<NodeId, Member> = (1..=3)
        .map(|id| (id, Member::new(format!("n{id}"), "")))
        .collect();
    nodes[&1].raft.initialize(members).await.unwrap();
    (router, nodes)
}

async fn leader_among(nodes: &BTreeMap<NodeId, Node>, skip: Option<NodeId>) -> NodeId {
    for _ in 0..100 {
        for (id, n) in nodes {
            if Some(*id) == skip {
                continue;
            }
            if let Some(l) = n.raft.current_leader().await {
                if Some(l) != skip && l == *id {
                    return l;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no leader elected");
}

fn actor(id: &str) -> Actor {
    Actor {
        id: id.into(),
        kind: ActorKind::Code,
        principal: None,
    }
}

fn acquire(key: &str, who: &str) -> Command {
    Command::Acquire {
        wait: true,
        key: key.into(),
        actor: actor(who),
        class: WorkClass::Long,
        urgency: Urgency::Normal,
        window_ms: 60_000,
        intent: None,
    }
}

async fn propose(node: &Node, cmd: Command, now: u64) -> Reply {
    node.raft
        .client_write(Request::new(cmd, now))
        .await
        .unwrap()
        .data
        .reply
}

async fn settle(nodes: &BTreeMap<NodeId, Node>, skip: Option<NodeId>, key: &str, owner: &str) {
    for _ in 0..100 {
        let mut all = true;
        for (id, n) in nodes {
            if Some(*id) == skip {
                continue;
            }
            let o =
                n.sm.read(|e| {
                    e.status(key)
                        .and_then(|r| r.owner.as_ref().map(|c| c.actor.id.clone()))
                })
                .await;
            all &= o.as_deref() == Some(owner);
        }
        if all {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("replicas did not converge on {owner}");
}

#[tokio::test]
async fn elects_one_leader_and_replicates_to_all() {
    let (_router, nodes) = cluster().await;
    let leader = leader_among(&nodes, None).await;
    let reply = propose(&nodes[&leader], acquire("k", "alice"), 1_000).await;
    assert!(matches!(reply, Reply::Owner { .. }));
    settle(&nodes, None, "k", "alice").await;
}

#[tokio::test]
async fn follower_write_is_refused_with_the_leader_named() {
    let (_router, nodes) = cluster().await;
    let leader = leader_among(&nodes, None).await;
    let follower = nodes.keys().copied().find(|id| *id != leader).unwrap();
    let err = nodes[&follower]
        .raft
        .client_write(Request::new(acquire("k", "alice"), 1))
        .await
        .unwrap_err();
    let fwd = err.forward_to_leader().expect("forward to leader");
    assert!(fwd.leader_id.is_none() || fwd.leader_id == Some(leader));
}

#[tokio::test]
async fn failover_keeps_claims_tokens_and_time() {
    let (router, nodes) = cluster().await;
    let old = leader_among(&nodes, None).await;
    let Reply::Owner { token: t1, .. } = propose(&nodes[&old], acquire("k", "alice"), 5_000).await
    else {
        panic!("alice should own k");
    };
    let Reply::Queued { token: t2, .. } = propose(&nodes[&old], acquire("k", "bob"), 5_010).await
    else {
        panic!("bob should queue");
    };
    settle(&nodes, None, "k", "alice").await;

    router.cut(old);
    let new = leader_among(&nodes, Some(old)).await;
    assert_ne!(new, old);

    // The committed claim survived and the queue is intact.
    settle(&nodes, Some(old), "k", "alice").await;
    let queued = nodes[&new]
        .sm
        .read(|e| e.status("k").unwrap().queue.len())
        .await;
    assert_eq!(queued, 1);

    // A new leader with a slow clock still cannot move time backwards.
    let Reply::Queued { token: t3, .. } = propose(&nodes[&new], acquire("k", "carol"), 1).await
    else {
        panic!("carol should queue");
    };
    assert!(t3 > t2 && t2 > t1, "tokens only increase: {t1} {t2} {t3}");
    assert!(nodes[&new].sm.last_now().await >= 5_010);
}

/// Repro for a review finding: all time comes from the leader's clock, and the state machine only stops it going
/// backwards. A new leader whose clock is ahead of the old one's therefore ends a lease early, by the whole difference.
/// Pins today's behaviour (ADR 0002 promises monotonic time, not agreement between nodes); the fix, if any, is a
/// decision about bounding how far time may jump at a failover.
#[tokio::test]
async fn a_new_leader_with_a_fast_clock_cuts_a_lease_short() {
    let (router, nodes) = cluster().await;
    let old = leader_among(&nodes, None).await;
    // alice's 60 s lease, granted at 5 000 on the old leader's clock, runs to 65 000.
    let Reply::Owner { expires_at, .. } = propose(&nodes[&old], acquire("k", "alice"), 5_000).await
    else {
        panic!("alice should own k");
    };
    assert_eq!(expires_at, 65_000);
    settle(&nodes, None, "k", "alice").await;

    router.cut(old);
    let new = leader_among(&nodes, Some(old)).await;

    // The new leader's clock reads 200 000 (two minutes of skew). Only a moment has passed in real time.
    propose(&nodes[&new], Command::Tick, 200_000).await;
    let owner = nodes[&new]
        .sm
        .read(|e| e.status("k").and_then(|r| r.owner.clone()))
        .await;
    assert!(owner.is_none(), "alice's lease was cut short: {owner:?}");
}
