//! Three nodes talking over real TCP sockets on localhost.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use dibs_core::{Actor, ActorKind, Command, Config, Reply, Urgency, WorkClass};
use dibs_raft::{serve_peers, LogStore, NodeId, Raft, Request, StateMachine, TcpNetwork};
use openraft::BasicNode;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

struct Node {
    raft: Raft,
    sm: StateMachine,
    server: JoinHandle<()>,
}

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

async fn start() -> BTreeMap<NodeId, Node> {
    let mut listeners = BTreeMap::new();
    let mut members = BTreeMap::new();
    for id in 1..=3u64 {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        members.insert(id, BasicNode::new(l.local_addr().unwrap().to_string()));
        listeners.insert(id, l);
    }
    let cfg = Arc::new(
        openraft::Config {
            heartbeat_interval: 50,
            election_timeout_min: 150,
            election_timeout_max: 300,
            ..Default::default()
        }
        .validate()
        .unwrap(),
    );
    let mut nodes = BTreeMap::new();
    for (id, l) in listeners {
        let sm = StateMachine::new(Config::default());
        let raft = Raft::new(id, cfg.clone(), TcpNetwork, LogStore::default(), sm.clone())
            .await
            .unwrap();
        let server = tokio::spawn(serve_peers(raft.clone(), l));
        nodes.insert(id, Node { raft, sm, server });
    }
    nodes[&1].raft.initialize(members).await.unwrap();
    nodes
}

async fn leader(nodes: &BTreeMap<NodeId, Node>, not: Option<NodeId>) -> NodeId {
    for _ in 0..100 {
        for (id, n) in nodes {
            if Some(*id) != not && n.raft.current_leader().await == Some(*id) {
                return *id;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no leader");
}

#[tokio::test]
async fn replicates_over_tcp_and_survives_losing_the_leader() {
    let nodes = start().await;
    let old = leader(&nodes, None).await;
    let Reply::Owner { token: t1, .. } = nodes[&old]
        .raft
        .client_write(Request {
            cmd: acquire("k", "alice"),
            now: 1_000,
        })
        .await
        .unwrap()
        .data
        .reply
    else {
        panic!("alice should own k");
    };

    // Stop the leader: its raft and its socket server.
    nodes[&old].server.abort();
    nodes[&old].raft.shutdown().await.unwrap();

    let new = leader(&nodes, Some(old)).await;
    assert_ne!(new, old);
    let Reply::Queued { token: t2, .. } = nodes[&new]
        .raft
        .client_write(Request {
            cmd: acquire("k", "bob"),
            now: 1_005,
        })
        .await
        .unwrap()
        .data
        .reply
    else {
        panic!("bob should queue behind alice");
    };
    assert!(t2 > t1);
    let owner = nodes[&new]
        .sm
        .read(|e| {
            e.status("k")
                .and_then(|r| r.owner.as_ref().map(|c| c.actor.id.clone()))
        })
        .await;
    assert_eq!(owner.as_deref(), Some("alice"));
}
