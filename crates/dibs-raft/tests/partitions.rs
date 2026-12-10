//! Partitions over real TCP sockets: a cut link drops what crosses it and the caller waits out its timeout, as on a
//! real network. Three nodes on localhost; the other tests in this crate partition an in-process router.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dibs_core::{Actor, ActorKind, Command, Config, Reply, Urgency, WorkClass};
use dibs_raft::{
    serve_peers, LinkFaults, LogStore, Node as Member, NodeId, PeerSecurity, Raft, Request,
    StateMachine, TcpNetwork,
};
use openraft::async_runtime::watch::WatchReceiver;
use tokio::net::TcpListener;

const ALL: [NodeId; 3] = [1, 2, 3];

struct Node {
    raft: Raft,
    sm: StateMachine,
}

struct Cluster {
    nodes: BTreeMap<NodeId, Node>,
    faults: LinkFaults,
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
        window_ms: 600_000,
        intent: None,
    }
}

async fn start() -> Cluster {
    let faults = LinkFaults::default();
    let mut listeners = BTreeMap::new();
    let mut members = BTreeMap::new();
    for id in ALL {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        members.insert(id, Member::new(l.local_addr().unwrap().to_string(), ""));
        listeners.insert(id, l);
    }
    let cfg = Arc::new(
        openraft::Config {
            heartbeat_interval: 50,
            election_timeout_min: 300,
            election_timeout_max: 600,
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
            TcpNetwork::default().with_faults(id, faults.clone()),
            LogStore::default(),
            sm.clone(),
        )
        .await
        .unwrap();
        tokio::spawn(serve_peers(raft.clone(), l, PeerSecurity::default()));
        nodes.insert(id, Node { raft, sm });
    }
    nodes[&1].raft.initialize(members).await.unwrap();
    Cluster { nodes, faults }
}

impl Cluster {
    /// The node that is leader and was heard by a majority, among `among`.
    async fn leader(&self, among: &[NodeId], within: Duration) -> NodeId {
        let end = Instant::now() + within;
        loop {
            for id in among {
                let r = &self.nodes[id].raft;
                if r.current_leader().await == Some(*id) {
                    return *id;
                }
            }
            assert!(Instant::now() < end, "no leader among {among:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn write(&self, id: NodeId, key: &str, who: &str, within: Duration) -> bool {
        let w = self.nodes[&id]
            .raft
            .client_write(Request::new(acquire(key, who), 1_000));
        matches!(
            tokio::time::timeout(within, w).await,
            Ok(Ok(r)) if matches!(r.data.reply, Reply::Owner { .. })
        )
    }

    /// A write that lands on whoever leads `among` now. A node that has just won an election can lose the role again
    /// (a second candidate in the same round), and then it refuses the write with nothing applied; look for the leader
    /// again and send it once more, the way a client does. Acquiring a free key again as the same actor is idempotent.
    async fn write_to_leader(
        &self,
        among: &[NodeId],
        key: &str,
        who: &str,
        within: Duration,
    ) -> bool {
        let end = Instant::now() + within;
        while Instant::now() < end {
            let lead = self.leader(among, within).await;
            if self.write(lead, key, who, Duration::from_secs(5)).await {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    async fn owner(&self, id: NodeId, key: &str) -> Option<(String, u64)> {
        let key = key.to_string();
        self.nodes[&id]
            .sm
            .read(move |e| {
                e.status(&key)
                    .and_then(|r| r.owner.as_ref().map(|c| (c.actor.id.clone(), c.token)))
            })
            .await
    }

    fn term(&self, id: NodeId) -> u64 {
        self.nodes[&id].raft.metrics().borrow_watched().current_term
    }

    /// Heal and wait until all three have applied the same log.
    async fn converge(&self) {
        self.faults.heal();
        let end = Instant::now() + Duration::from_secs(40);
        loop {
            let applied: BTreeSet<_> = ALL
                .iter()
                .map(|id| self.nodes[id].raft.metrics().borrow_watched().last_applied)
                .collect();
            let leaders: BTreeSet<_> = {
                let mut s = BTreeSet::new();
                for id in ALL {
                    s.insert(self.nodes[&id].raft.current_leader().await);
                }
                s
            };
            if applied.len() == 1 && applied.iter().all(Option::is_some) && leaders.len() == 1 {
                return;
            }
            assert!(
                Instant::now() < end,
                "no convergence: applied {applied:?}, leaders {leaders:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn others(of: NodeId) -> Vec<NodeId> {
    ALL.into_iter().filter(|n| *n != of).collect()
}

#[tokio::test]
async fn a_leader_cut_off_in_a_minority_cannot_commit_and_the_majority_carries_on() {
    let c = start().await;
    let old = c.leader(&ALL, Duration::from_secs(15)).await;
    assert!(
        c.write(old, "before", "alice", Duration::from_secs(5))
            .await
    );

    c.faults.split(&ALL, &[&[old], &others(old)]);
    // On its own side the old leader cannot reach a quorum: nothing it is asked to write is acknowledged.
    assert!(
        !c.write(old, "lost", "alice", Duration::from_secs(4)).await,
        "a leader without a quorum acknowledged a write"
    );
    // The two others elect a leader and go on.
    let rest = others(old);
    let new = c.leader(&rest, Duration::from_secs(15)).await;
    assert_ne!(new, old);
    assert!(
        c.write_to_leader(&rest, "won", "bob", Duration::from_secs(15))
            .await
    );

    c.converge().await;
    for id in ALL {
        assert_eq!(
            c.owner(id, "before").await.map(|o| o.0).as_deref(),
            Some("alice")
        );
        assert_eq!(
            c.owner(id, "won").await.map(|o| o.0).as_deref(),
            Some("bob")
        );
        assert_eq!(
            c.owner(id, "lost").await,
            None,
            "node {id} kept the write that was never acknowledged"
        );
    }
}

#[tokio::test]
async fn a_node_that_can_send_but_not_hear_does_not_unseat_the_leader() {
    let c = start().await;
    let lead = c.leader(&ALL, Duration::from_secs(15)).await;
    let deaf = others(lead)[0];
    let healthy = others(deaf);
    let term = c.term(lead);
    for from in &healthy {
        c.faults.cut(*from, deaf);
    }
    // For several election timeouts the deaf node hears no leader and asks for votes.
    let end = Instant::now() + Duration::from_secs(5);
    let mut slowest = Duration::ZERO;
    let mut i = 0;
    while Instant::now() < end {
        let t = Instant::now();
        assert!(
            c.write(lead, &format!("k{i}"), "alice", Duration::from_secs(3))
                .await
        );
        slowest = slowest.max(t.elapsed());
        i += 1;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        c.leader(&healthy, Duration::from_secs(1)).await,
        lead,
        "the leader changed"
    );
    assert_eq!(c.term(lead), term, "the deaf node pushed the term up");
    assert!(slowest < Duration::from_secs(1), "a write took {slowest:?}");
    c.converge().await;
    for id in ALL {
        assert_eq!(
            c.owner(id, "k0").await.map(|o| o.0).as_deref(),
            Some("alice")
        );
    }
}

#[tokio::test]
async fn a_node_that_hears_but_cannot_answer_does_not_stop_the_others() {
    let c = start().await;
    let lead = c.leader(&ALL, Duration::from_secs(15)).await;
    let mute = others(lead)[0];
    for to in others(mute) {
        c.faults.cut(mute, to);
    }
    let end = Instant::now() + Duration::from_secs(3);
    let mut i = 0;
    while Instant::now() < end {
        assert!(
            c.write(lead, &format!("k{i}"), "alice", Duration::from_secs(3))
                .await
        );
        i += 1;
    }
    c.converge().await;
    assert_eq!(
        c.owner(mute, "k0").await.map(|o| o.0).as_deref(),
        Some("alice")
    );
}

#[tokio::test]
async fn a_leader_that_can_hear_but_not_speak_gives_way() {
    let c = start().await;
    let old = c.leader(&ALL, Duration::from_secs(15)).await;
    for to in others(old) {
        c.faults.cut(old, to);
    }
    // Nobody hears it: the others elect a leader; the old one cannot commit in the meantime.
    assert!(
        c.write_to_leader(&others(old), "after", "bob", Duration::from_secs(15))
            .await
    );
    assert!(!c.write(old, "lost", "alice", Duration::from_secs(3)).await);
    c.converge().await;
    assert_eq!(
        c.owner(old, "after").await.map(|o| o.0).as_deref(),
        Some("bob")
    );
    assert_eq!(c.owner(old, "lost").await, None);
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Writers keep going while the network is split and healed at random. Afterwards every acknowledged write is on
/// every node, and the three nodes agree on who owns what.
async fn flapping(seed: u64, secs: u64) {
    let c = Arc::new(start().await);
    c.leader(&ALL, Duration::from_secs(15)).await;
    let stop = Arc::new(AtomicBool::new(false));
    let acked = Arc::new(Mutex::new(Vec::<String>::new()));
    let tried = Arc::new(Mutex::new(Vec::<String>::new()));

    let mut writers = Vec::new();
    for w in 0..4u64 {
        let (c, stop, acked, tried) = (c.clone(), stop.clone(), acked.clone(), tried.clone());
        writers.push(tokio::spawn(async move {
            let mut rng = Rng(seed * 7919 + w + 1);
            let mut i = 0;
            while !stop.load(Ordering::Relaxed) {
                let key = format!("w{w}-{i}");
                i += 1;
                let via = ALL[rng.below(3) as usize];
                tried.lock().unwrap().push(key.clone());
                if c.write(via, &key, &format!("actor{w}"), Duration::from_secs(3))
                    .await
                {
                    acked.lock().unwrap().push(key);
                }
            }
        }));
    }

    let mut rng = Rng(seed + 12345);
    let end = Instant::now() + Duration::from_secs(secs);
    let mut cuts = 0;
    while Instant::now() < end {
        let n = ALL[rng.below(3) as usize];
        match rng.below(4) {
            0 => {
                c.faults.split(&ALL, &[&[n], &others(n)]);
                cuts += 1;
            }
            1 => {
                c.faults.cut(n, others(n)[rng.below(2) as usize]);
                cuts += 1;
            }
            2 => {
                for from in others(n) {
                    c.faults.cut(from, n);
                }
                cuts += 1;
            }
            _ => c.faults.heal(),
        }
        tokio::time::sleep(Duration::from_millis(300 + rng.below(900))).await;
    }
    stop.store(true, Ordering::Relaxed);
    for w in writers {
        w.await.unwrap();
    }
    c.converge().await;

    let acked = acked.lock().unwrap().clone();
    let tried = tried.lock().unwrap().clone();
    assert!(
        !acked.is_empty(),
        "seed {seed}: nothing was acknowledged ({cuts} cuts)"
    );
    for key in &tried {
        let seen: Vec<_> = {
            let mut v = Vec::new();
            for id in ALL {
                v.push(c.owner(id, key).await);
            }
            v
        };
        assert!(
            seen.iter().all(|s| *s == seen[0]),
            "seed {seed}: nodes disagree about {key}: {seen:?}"
        );
        if acked.contains(key) {
            assert!(
                seen[0].is_some(),
                "seed {seed}: acknowledged write {key} is missing"
            );
        }
    }
    println!(
        "seed {seed}: {} acknowledged of {} tried, {cuts} cuts",
        acked.len(),
        tried.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acknowledged_writes_survive_random_partitions_over_tcp() {
    let secs = std::env::var("DIBS_PARTITION_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8);
    match std::env::var("DIBS_PARTITION_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        Some(seed) => flapping(seed, secs).await,
        None => {
            for seed in [1, 2, 3] {
                flapping(seed, secs).await;
            }
        }
    }
}
