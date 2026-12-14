//! Three nodes talking over real TCP sockets on localhost.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use dibs_core::{Actor, ActorKind, Command, Config, Reply, Urgency, WorkClass};
use dibs_raft::{
    serve_peers, serve_peers_info, LogStore, Node as Member, NodeId, PeerInfo, PeerSecurity, Raft,
    Request, StateMachine, TcpNetwork,
};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

struct Node {
    raft: Raft,
    sm: StateMachine,
    server: JoinHandle<()>,
}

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

async fn start() -> BTreeMap<NodeId, Node> {
    start_with(|_| None).await
}

/// `secret(id)` is the peer secret node `id` sends and requires.
async fn start_with(secret: impl Fn(NodeId) -> Option<String>) -> BTreeMap<NodeId, Node> {
    let mut listeners = BTreeMap::new();
    let mut members = BTreeMap::new();
    for id in 1..=3u64 {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        members.insert(id, Member::new(l.local_addr().unwrap().to_string(), ""));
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
        let raft = Raft::new(
            id,
            cfg.clone(),
            TcpNetwork::new(PeerSecurity::secret(secret(id))),
            LogStore::default(),
            sm.clone(),
        )
        .await
        .unwrap();
        let server = tokio::spawn(serve_peers(
            raft.clone(),
            l,
            PeerSecurity::secret(secret(id)),
        ));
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

/// A node that has just won an election refuses writes (`LeaseExpired`) until its first heartbeats are answered, so a
/// client retries for a moment, as the real ones do. Gives up after five seconds with the last error.
async fn write(node: &Node, cmd: Command, now_ms: u64) -> dibs_raft::Response {
    let mut last = None;
    for _ in 0..100 {
        match node
            .raft
            .client_write(Request::new(cmd.clone(), now_ms))
            .await
        {
            Ok(r) => return r.data,
            Err(e) => last = Some(e),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("write never accepted: {:?}", last.unwrap());
}

#[tokio::test]
async fn replicates_over_tcp_and_survives_losing_the_leader() {
    let nodes = start().await;
    let old = leader(&nodes, None).await;
    let Reply::Owner { token: t1, .. } = write(&nodes[&old], acquire("k", "alice"), 1_000)
        .await
        .reply
    else {
        panic!("alice should own k");
    };

    // Stop the leader: its raft and its socket server.
    nodes[&old].server.abort();
    nodes[&old].raft.shutdown().await.unwrap();

    let new = leader(&nodes, Some(old)).await;
    assert_ne!(new, old);
    let Reply::Queued { token: t2, .. } =
        write(&nodes[&new], acquire("k", "bob"), 1_005).await.reply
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

#[tokio::test]
async fn nodes_that_share_a_peer_secret_elect_and_replicate() {
    let nodes = start_with(|_| Some("a-shared-peer-secret".into())).await;
    let l = leader(&nodes, None).await;
    let r = nodes[&l]
        .raft
        .client_write(Request::new(acquire("k", "alice"), 1_000))
        .await
        .unwrap();
    assert!(matches!(r.data.reply, Reply::Owner { .. }));
}

#[tokio::test]
async fn nodes_with_different_peer_secrets_never_elect() {
    // Node 1 holds the first secret, 2 and 3 another: nobody can reach a quorum with 1, and 2 and 3 cannot see 1's
    // membership, so the cluster that node 1 initialised never gets a leader.
    let nodes = start_with(|id| {
        Some(
            if id == 1 {
                "secret-of-node-one!!"
            } else {
                "secret-of-the-others"
            }
            .into(),
        )
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    for n in nodes.values() {
        assert_eq!(n.raft.current_leader().await, None);
    }
}

#[tokio::test]
async fn a_peer_port_with_a_secret_answers_nobody_without_it() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let cfg = Arc::new(openraft::Config::default().validate().unwrap());
    let raft = Raft::new(
        1,
        cfg,
        TcpNetwork::default(),
        LogStore::default(),
        StateMachine::new(Config::default()),
    )
    .await
    .unwrap();
    tokio::spawn(serve_peers(
        raft,
        l,
        PeerSecurity::secret(Some("a-shared-peer-secret".into())),
    ));
    for first in [
        r#"{"auth":"wrong-secret-wrong"}"#,
        r#"{"Vote":{}}"#,
        "not json",
    ] {
        let s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (r, mut w) = s.into_split();
        w.write_all(format!("{first}\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        let n = BufReader::new(r).read_line(&mut line).await.unwrap_or(0);
        assert_eq!(n, 0, "answered {first}: {line}");
    }
}

/// A peer lists the optional commands it can apply; one that does not know the question (an older build) or is not
/// there at all gives no list, and a leader treats that as "cannot".
#[tokio::test]
async fn a_peer_lists_its_features_and_an_older_or_missing_one_gives_none() {
    let nodes = start().await;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let member = Member::new(l.local_addr().unwrap().to_string(), "");
    let raft = nodes[&1].raft.clone();
    let server = tokio::spawn(serve_peers(raft, l, PeerSecurity::secret(None)));
    let mut net = TcpNetwork::new(PeerSecurity::secret(None));
    let f = net.probe(9, &member).await.expect("a current node answers");
    assert!(f.features.iter().any(|x| x == "acquire_many"), "{f:?}");
    server.abort();

    // An older build answers the unknown request with an error line; so does anything else that is not a node.
    let old = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let old_member = Member::new(old.local_addr().unwrap().to_string(), "");
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        while let Ok((s, _)) = old.accept().await {
            let (r, mut w) = s.into_split();
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(_)) = lines.next_line().await {
                let _ = w
                    .write_all(
                        b"{\"Err\":\"unknown variant `Caps`\"}
",
                    )
                    .await;
            }
        }
    });
    assert_eq!(net.probe(8, &old_member).await, None);
    let gone = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone_member = Member::new(gone.local_addr().unwrap().to_string(), "");
    drop(gone);
    assert_eq!(net.probe(7, &gone_member).await, None);
}

/// A node that was given an info callback reports it with its capabilities; one that was not reports empty values.
#[tokio::test]
async fn a_peer_reports_its_settings_fingerprint_and_clock() {
    let nodes = start().await;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let member = Member::new(l.local_addr().unwrap().to_string(), "");
    let server = tokio::spawn(serve_peers_info(
        nodes[&1].raft.clone(),
        l,
        PeerSecurity::secret(None),
        Arc::new(|| PeerInfo {
            config: "abc".into(),
            now_ms: 42,
        }),
    ));
    let mut net = TcpNetwork::new(PeerSecurity::secret(None));
    let got = net.probe(9, &member).await.unwrap();
    assert_eq!(got.info.config, "abc");
    assert_eq!(got.info.now_ms, 42);
    server.abort();
}
