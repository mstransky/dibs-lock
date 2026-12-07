//! Jepsen-style test (M3 #6): a three-node cluster under random partitions,
//! node crashes and restarts, and clock skew, with concurrent clients. A
//! checker then reads the histories and asserts the safety properties:
//!
//! - every node applied the same entries with the same results (prefix
//!   agreement), and a fresh `Engine` replaying that log reproduces them;
//! - an acknowledged operation is in the log exactly as acknowledged, once;
//! - a token names one (key, actor), and new tokens only increase;
//! - at every committed index each key has at most one owner, and the owner
//!   the events imply is the owner the engine reports; an owner appears only through a grant (or the reply that
//!   made it the owner), and leaves only through an end, a delegation or a revert;
//! - a failed command (an error reply) changes nothing and sends no events;
//! - a consistent read (Raft ReadIndex) sees every write acknowledged before it began, and nothing the log never held;
//! - after healing, all nodes hold the same state.
//!
//! Runs with a fixed list of seeds and `DIBS_JEPSEN_SECS` (default 3) seconds
//! each. `DIBS_JEPSEN_SEED=N` runs one seed; a failure prints its seed.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dibs_core::{Actor, ActorKind, Command, Config, Engine, Event, Reply, Urgency, WorkClass};
use dibs_raft::{
    LogStore, NetworkFactory, Node as Member, NodeId, Origin, Raft, Request, Response, Router,
    StateMachine,
};
use openraft::ReadPolicy;
use serde_json::json;

/// What one incarnation of a node applied: (log index, request, response). A node that installed a snapshot has a
/// hole where the snapshot stood in for the entries.
type Applied = (u64, Request, Response);
type History = Arc<Mutex<Vec<Applied>>>;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

struct Ack {
    tag: u64,
    resp: Response,
}

/// A consistent read of one key's owner, and the highest write index acknowledged before the read began.
struct Read {
    key: String,
    owner: Option<u64>,
    lo: u64,
}

struct World {
    router: Router,
    dir: PathBuf,
    rafts: Mutex<BTreeMap<NodeId, Option<Raft>>>,
    sms: Mutex<BTreeMap<NodeId, StateMachine>>,
    /// Every incarnation of every node, oldest first.
    histories: Mutex<Vec<(NodeId, History)>>,
    skew_ms: Mutex<BTreeMap<NodeId, i64>>,
    started: Instant,
    acked: Mutex<Vec<Ack>>,
    /// The highest log index any write was acknowledged at so far.
    max_acked: AtomicU64,
    /// Consistent reads that were answered.
    reads: Mutex<Vec<Read>>,
    stats: Mutex<BTreeMap<&'static str, u64>>,
}

/// Snapshots installed from the leader, over the whole run (a check that the path is exercised).
static INSTALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl World {
    fn count(&self, what: &'static str) {
        *self.stats.lock().unwrap().entry(what).or_default() += 1;
    }

    /// A node's clock: shared base plus its own skew.
    fn now(&self, node: NodeId) -> u64 {
        let skew = self.skew_ms.lock().unwrap()[&node];
        (1_000_000 + self.started.elapsed().as_millis() as i64 + skew) as u64
    }

    async fn start_node(&self, id: NodeId, init: bool) {
        let history: History = Default::default();
        let h = history.clone();
        let sm = StateMachine::open(Config::default(), &self.dir.join(format!("n{id}")))
            .unwrap()
            .with_hook(Arc::new(move |index, req, resp| {
                h.lock().unwrap().push((index, req.clone(), resp.clone()));
            }))
            .with_install_hook(Arc::new(|| {
                INSTALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }));
        let cfg = openraft::Config {
            heartbeat_interval: 50,
            election_timeout_min: 150,
            election_timeout_max: 300,
            // Snapshots on and a short log tail, so a node that was down comes back by installing one.
            snapshot_policy: openraft::SnapshotPolicy::LogsSinceLast(25),
            max_in_snapshot_log_to_keep: 5,
            purge_batch_size: 1,
            ..Default::default()
        };
        let log = LogStore::open(&self.dir.join(format!("n{id}")), false).unwrap();
        let raft = Raft::new(
            id,
            Arc::new(cfg.validate().unwrap()),
            NetworkFactory::new(id, self.router.clone()),
            log,
            sm.clone(),
        )
        .await
        .unwrap();
        self.router.register(id, raft.clone());
        if init {
            let members: BTreeMap<NodeId, Member> = (1..=3)
                .map(|i| (i, Member::new(format!("n{i}"), "")))
                .collect();
            raft.initialize(members).await.unwrap();
        }
        self.histories.lock().unwrap().push((id, history));
        self.sms.lock().unwrap().insert(id, sm);
        self.rafts.lock().unwrap().insert(id, Some(raft));
        self.router.heal(id);
    }

    async fn crash(&self, id: NodeId) {
        self.router.cut(id);
        let raft = self.rafts.lock().unwrap().insert(id, None).flatten();
        if let Some(r) = raft {
            let _ = r.shutdown().await;
        }
        // A real crash can leave half a record at the end of the journal,
        // even cut inside a multibyte character; the node must come back.
        if id % 2 == 1 {
            use std::io::Write;
            let tail: &[u8] = if self.started.elapsed().as_millis().is_multiple_of(2) {
                b"{\"Entry\":{\"log_id\":{\"le"
            } else {
                b"{\"Vote\":{\"x\":\"\xc5"
            };
            let log = self.dir.join(format!("n{id}")).join("raft.log");
            let _ = std::fs::OpenOptions::new()
                .append(true)
                .open(log)
                .and_then(|mut f| f.write_all(tail));
            self.count("torn tails");
        }
        self.count("crashes");
    }

    fn alive(&self) -> Vec<(NodeId, Raft)> {
        self.rafts
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, r)| r.clone().map(|r| (*id, r)))
            .collect()
    }

    fn down(&self) -> Vec<NodeId> {
        self.rafts
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, r)| r.is_none())
            .map(|(id, _)| *id)
            .collect()
    }
}

/// Propose through the node that currently believes it leads, else a random
/// one. `None` means the outcome is unknown (timeout or error).
async fn propose(w: &World, rng: &mut Rng, mut req: Request, tag: u64) -> Option<Response> {
    let alive = w.alive();
    if alive.is_empty() {
        return None;
    }
    let mut pick = alive[rng.below(alive.len() as u64) as usize].clone();
    if let Some(l) = pick.1.current_leader().await {
        if let Some(x) = alive.iter().find(|(id, _)| *id == l) {
            pick = x.clone();
        }
    }
    req.now = w.now(pick.0);
    req.origin = Some(Origin {
        node: 0,
        boot: 0,
        conn: 0,
        id: json!(tag),
    });
    match tokio::time::timeout(Duration::from_millis(1500), pick.1.client_write(req)).await {
        Ok(Ok(r)) => {
            w.max_acked.fetch_max(r.log_id.index, Ordering::SeqCst);
            w.acked.lock().unwrap().push(Ack {
                tag,
                resp: r.data.clone(),
            });
            Some(r.data)
        }
        _ => {
            w.count("unknown");
            None
        }
    }
}

fn actor(id: &str) -> Actor {
    Actor {
        id: id.into(),
        kind: ActorKind::Code,
        principal: None,
    }
}

async fn worker(w: Arc<World>, id: u64, seed: u64, stop: Arc<AtomicBool>) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (id + 1));
    let me = format!("w{id}");
    let mut tokens: HashMap<String, u64> = HashMap::new();
    let mut n = 0u64;
    while !stop.load(Ordering::Relaxed) {
        n += 1;
        let tag = id * 1_000_000 + n;
        let key = format!("k{}", rng.below(3));
        let held = tokens.get(&key).copied();
        let cmd = match (held, rng.below(10)) {
            (Some(token), 0..=3) => Command::Renew {
                key: key.clone(),
                token,
            },
            (Some(token), 4..=6) => Command::Release {
                key: key.clone(),
                token,
                change: None,
                idempotency_key: None,
            },
            _ => Command::Acquire {
                wait: true,
                key: key.clone(),
                actor: actor(&me),
                class: WorkClass::Long,
                urgency: Urgency::Normal,
                window_ms: 3_000,
                intent: None,
            },
        };
        let released = matches!(cmd, Command::Release { .. });
        let Some(resp) = propose(&w, &mut rng, Request::new(cmd, 0), tag).await else {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        };
        match resp.reply {
            Reply::Owner { token, .. } | Reply::Queued { token, .. } => {
                tokens.insert(key, token);
            }
            Reply::Ok if released => {
                tokens.remove(&key);
            }
            Reply::Error { .. } => {
                tokens.remove(&key);
            }
            _ => {}
        }
        w.count("acked");
        tokio::time::sleep(Duration::from_millis(rng.below(15))).await;
    }
}

/// Consistent reads against whichever node answers: ReadIndex, then the owner in that node's engine. A node that is
/// not the leader, or cannot reach a quorum, refuses, and the read is not counted.
async fn reader(w: Arc<World>, seed: u64, stop: Arc<AtomicBool>) {
    let mut rng = Rng(seed ^ 0x7777_1234);
    while !stop.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(5 + rng.below(20))).await;
        let alive = w.alive();
        if alive.is_empty() {
            continue;
        }
        let (id, raft) = alive[rng.below(alive.len() as u64) as usize].clone();
        let lo = w.max_acked.load(Ordering::SeqCst);
        let key = format!("k{}", rng.below(3));
        let barrier = tokio::time::timeout(
            Duration::from_millis(1000),
            raft.ensure_linearizable(ReadPolicy::ReadIndex),
        )
        .await;
        if !matches!(barrier, Ok(Ok(_))) {
            w.count("reads refused");
            continue;
        }
        let Some(sm) = w.sms.lock().unwrap().get(&id).cloned() else {
            continue;
        };
        let owner = sm.with_engine(|e| {
            e.status(&key)
                .and_then(|r| r.owner.as_ref())
                .map(|c| c.token)
        });
        w.reads.lock().unwrap().push(Read { key, owner, lo });
        w.count("reads");
    }
}

async fn ticker(w: Arc<World>, seed: u64, stop: Arc<AtomicBool>) {
    let mut rng = Rng(seed ^ 0xABCD_EF01);
    let mut n = 0;
    while !stop.load(Ordering::Relaxed) {
        n += 1;
        propose(
            &w,
            &mut rng,
            Request::new(Command::Tick, 0),
            900_000_000 + n,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn nemesis(w: Arc<World>, seed: u64, stop: Arc<AtomicBool>) {
    let mut rng = Rng(seed ^ 0x5151_5151);
    while !stop.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(150 + rng.below(350))).await;
        let node = 1 + rng.below(3);
        match rng.below(7) {
            0 => {
                // Isolate one node.
                let rest: Vec<NodeId> = (1..=3).filter(|n| *n != node).collect();
                w.router.partition(&[&[node], &rest]);
                w.count("partitions");
            }
            1 => w.router.heal_partitions(),
            2 | 3 => {
                // Crash a node, but never two at once.
                if w.down().is_empty() {
                    w.crash(node).await;
                }
            }
            4 => {
                if let Some(id) = w.down().first().copied() {
                    w.start_node(id, false).await;
                    w.count("restarts");
                }
            }
            _ => {
                // Clock skew: up to three seconds either way.
                let skew = rng.below(6_000) as i64 - 3_000;
                w.skew_ms.lock().unwrap().insert(node, skew);
                w.count("skews");
            }
        }
    }
}

/// The engine as JSON without its clock: every command moves the clock (time never goes back), a failed one included,
/// so it is not part of what "a failed command changes nothing" is about.
fn state_of(engine: &Engine) -> serde_json::Value {
    let mut v = serde_json::to_value(engine).unwrap();
    v.as_object_mut().expect("an object").remove("clock");
    v
}

fn js<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap()
}

/// Wait until every node has applied the same number of entries.
async fn settle(w: &World) -> Result<(), String> {
    let mut rng = Rng(7);
    let start = Instant::now();
    let mut tag = 990_000_000;
    while start.elapsed() < Duration::from_secs(30) {
        tag += 1;
        // A committed write in the current term pushes every node's commit up.
        let _ = propose(w, &mut rng, Request::new(Command::Tick, 0), tag).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let lens: Vec<u64> = {
            let hs = w.histories.lock().unwrap();
            (1..=3)
                .map(|id| {
                    hs.iter()
                        .rfind(|(n, _)| *n == id)
                        .map_or(0, |(_, h)| h.lock().unwrap().last().map_or(0, |e| e.0))
                })
                .collect()
        };
        if lens[0] > 0 && lens.iter().all(|l| *l == lens[0]) {
            return Ok(());
        }
    }
    Err("nodes did not converge within 30 s of healing".into())
}

/// Where two JSON values first differ, as a path, with both sides.
fn first_difference(path: &str, a: &serde_json::Value, b: &serde_json::Value) -> String {
    use serde_json::Value::{Array, Object};
    match (a, b) {
        (Object(x), Object(y)) => {
            for (k, v) in x {
                match y.get(k) {
                    Some(w) if v != w => return first_difference(&format!("{path}/{k}"), v, w),
                    None => return format!("{path}/{k} (only on the node)"),
                    _ => {}
                }
            }
            for k in y.keys() {
                if !x.contains_key(k) {
                    return format!("{path}/{k} (only in the replay)");
                }
            }
            path.to_string()
        }
        (Array(x), Array(y)) if x.len() == y.len() => {
            for (i, (v, w)) in x.iter().zip(y).enumerate() {
                if v != w {
                    return first_difference(&format!("{path}/{i}"), v, w);
                }
            }
            path.to_string()
        }
        _ => format!("{path}: node {a} vs replay {b}"),
    }
}

fn check(w: &World) -> Result<(), String> {
    let hs: Vec<(NodeId, Vec<Applied>)> = w
        .histories
        .lock()
        .unwrap()
        .iter()
        .map(|(n, h)| (*n, h.lock().unwrap().clone()))
        .collect();
    // 1. Whatever two nodes applied at the same log index is the same entry with the same result, and each node
    // applied indexes in rising order. The canonical history is every index any node applied, in order.
    let mut merged: BTreeMap<u64, (Request, Response)> = BTreeMap::new();
    for (node, h) in &hs {
        let mut prev = 0;
        for (index, req, resp) in h {
            if *index <= prev {
                return Err(format!("node {node} applied index {index} after {prev}"));
            }
            prev = *index;
            match merged.get(index) {
                Some((r, p)) if js(r) != js(req) || js(p) != js(resp) => {
                    return Err(format!(
                        "node {node} diverges from the others at index {index}"
                    ));
                }
                Some(_) => {}
                None => {
                    merged.insert(*index, (req.clone(), resp.clone()));
                }
            }
        }
    }
    let indexes: Vec<u64> = merged.keys().copied().collect();
    let canonical: Vec<(Request, Response)> = merged.into_values().collect();

    // 2. Replay with a fresh engine; check the per-entry invariants.
    let mut engine = Engine::new(Config::default());
    let mut last_now = 0;
    let mut issued: HashMap<u64, (String, String)> = HashMap::new();
    let mut max_token = 0;
    let mut owners: HashMap<String, u64> = HashMap::new();
    let mut keys: std::collections::BTreeSet<String> = Default::default();
    let mut at: HashMap<u64, usize> = HashMap::new();
    // Per key: (log index, owner after it), each time the owner changed. Starts free at index 0.
    let mut timeline: HashMap<String, Vec<(u64, Option<u64>)>> = HashMap::new();
    for (i, (req, resp)) in canonical.iter().enumerate() {
        if let Some(Origin { id, .. }) = &req.origin {
            let tag = id.as_u64().unwrap();
            if at.insert(tag, i).is_some() {
                return Err(format!("operation {tag} was applied twice (entry {i})"));
            }
        }
        let now = req.now.max(last_now);
        if now < last_now {
            return Err(format!("time went backwards at entry {i}"));
        }
        last_now = now;
        let before = state_of(&engine);
        let (reply, events) = engine.apply(req.cmd.clone(), now);
        if matches!(reply, Reply::Error { .. })
            && (!events.is_empty() || state_of(&engine) != before)
        {
            return Err(format!(
                "entry {i}: a command that failed ({}) still changed the state or sent events
  command: {}
  events: {}
  state before: {}
  state after: {}",
                js(&reply),
                js(&req.cmd),
                js(&events),
                before,
                state_of(&engine)
            ));
        }
        if js(&reply) != js(&resp.reply) || js(&events) != js(&resp.events) {
            return Err(format!("entry {i}: replay differs from what nodes applied"));
        }

        if let (
            Command::Acquire { key, actor, .. },
            Reply::Owner { token, .. } | Reply::Queued { token, .. },
        ) = (&req.cmd, &reply)
        {
            let who = (key.clone(), actor.id.clone());
            match issued.get(token) {
                Some(prev) if *prev != who => {
                    return Err(format!(
                        "entry {i}: token {token} issued to {prev:?} and {who:?}"
                    ))
                }
                None if *token <= max_token => {
                    return Err(format!(
                        "entry {i}: new token {token} not above {max_token}"
                    ))
                }
                None => {
                    max_token = *token;
                    issued.insert(*token, who);
                }
                _ => {}
            }
        }

        // An owner only changes hands through an end of the old claim (or a
        // delegation and its revert); never two owners at once.
        if let Command::Acquire { key, .. } = &req.cmd {
            if keys.insert(key.clone()) {
                timeline.insert(key.clone(), vec![(0, None)]);
            }
        }
        for key in &keys {
            let after = engine
                .status(key)
                .and_then(|r| r.owner.as_ref())
                .map(|c| c.token);
            let before = owners.get(key).copied();
            let granted = |new: u64| {
                events.iter().any(|ev| match ev {
                    Event::Granted {
                        key: k, token: t, ..
                    }
                    | Event::Reverted {
                        key: k, token: t, ..
                    } => k == key && *t == new,
                    _ => false,
                })
            };
            let ended = |old: u64| {
                events.iter().any(|ev| {
                    matches!(ev, Event::Ended { key: k, token, .. } if k == key && *token == old)
                })
            };
            match (before, after) {
                (Some(old), Some(new)) if old != new => {
                    // The new owner was granted (or the delegator came back), and the old one ended, unless it
                    // delegated (a delegation's grant has no `why`) or was reverted to the delegator.
                    let delegation = events.iter().any(|ev| {
                        matches!(ev, Event::Granted { key: k, token, why: None, .. } if k == key && *token == new)
                    });
                    let reverted = events.iter().any(|ev| {
                        matches!(ev, Event::Reverted { key: k, token, .. } if k == key && *token == new)
                    });
                    if !(granted(new) && (ended(old) || delegation || reverted)) {
                        return Err(format!(
                            "entry {i}: {key} moved from {old} to {new} with no end or delegation"
                        ));
                    }
                }
                (Some(old), None) if !ended(old) => {
                    return Err(format!("entry {i}: {key} lost its owner {old} with no end"));
                }
                (None, Some(new))
                    if !(granted(new)
                        || matches!(&reply, Reply::Owner { token, .. } if *token == new)) =>
                {
                    return Err(format!(
                        "entry {i}: {key} got owner {new} with no grant or owner reply"
                    ));
                }
                _ => {}
            }
            if before != after {
                if let Some(t) = timeline.get_mut(key) {
                    t.push((indexes[i], after));
                }
            }
            if let Some(new) = after {
                if !issued.contains_key(&new) {
                    return Err(format!("entry {i}: {key} owned by unissued token {new}"));
                }
            }
            match after {
                Some(t) => owners.insert(key.clone(), t),
                None => owners.remove(key),
            };
        }
    }

    // 3a. Every consistent read saw a state the log had at or after the last write acknowledged before the read.
    for r in w.reads.lock().unwrap().iter() {
        let seen = match timeline.get(&r.key) {
            None => r.owner.is_none(),
            Some(t) => {
                let from = t.iter().rposition(|(index, _)| *index <= r.lo).unwrap_or(0);
                t[from..].iter().any(|(_, owner)| *owner == r.owner)
            }
        };
        if !seen {
            return Err(format!(
                "a consistent read of {} saw owner {:?}, which the log did not hold at or after index {}",
                r.key, r.owner, r.lo
            ));
        }
    }

    // 3. Everything acknowledged is in the log, once, as acknowledged.
    let acked = w.acked.lock().unwrap();
    for a in acked.iter() {
        match at.get(&a.tag) {
            None => {
                return Err(format!(
                    "acknowledged operation {} is not in the log",
                    a.tag
                ))
            }
            Some(i) if js(&canonical[*i].1) != js(&a.resp) => {
                return Err(format!(
                    "operation {} was acknowledged differently from its log result",
                    a.tag
                ))
            }
            _ => {}
        }
    }

    // 4. All nodes hold the state the replay produced.
    for (id, sm) in w.sms.lock().unwrap().iter() {
        // The serialized state, not `==`: derived fields (the next expiry bound) are rebuilt after a restart or a
        // snapshot install and are allowed to differ.
        if !sm.with_engine(|e| {
            serde_json::to_value(e).unwrap() == serde_json::to_value(&engine).unwrap()
        }) {
            let (x, y) = (
                sm.with_engine(|e| serde_json::to_value(e).unwrap()),
                serde_json::to_value(&engine).unwrap(),
            );
            return Err(format!(
                "node {id} state differs from the replayed state at {}",
                first_difference("", &x, &y)
            ));
        }
    }
    Ok(())
}

async fn run(seed: u64, secs: u64) -> Result<String, String> {
    let dir = std::env::temp_dir().join(format!("dibs-jepsen-{}-{seed}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let w = Arc::new(World {
        router: Router::default(),
        dir: dir.clone(),
        rafts: Default::default(),
        sms: Default::default(),
        histories: Default::default(),
        skew_ms: Mutex::new((1..=3).map(|n| (n, 0)).collect()),
        started: Instant::now(),
        acked: Default::default(),
        max_acked: AtomicU64::new(0),
        reads: Default::default(),
        stats: Default::default(),
    });
    for id in 1..=3 {
        w.start_node(id, id == 1).await;
    }

    let stop = Arc::new(AtomicBool::new(false));
    let mut tasks = Vec::new();
    for id in 0..6 {
        tasks.push(tokio::spawn(worker(w.clone(), id, seed, stop.clone())));
    }
    for id in 0..2 {
        tasks.push(tokio::spawn(reader(w.clone(), seed + id, stop.clone())));
    }
    tasks.push(tokio::spawn(ticker(w.clone(), seed, stop.clone())));
    tasks.push(tokio::spawn(nemesis(w.clone(), seed, stop.clone())));
    tokio::time::sleep(Duration::from_secs(secs)).await;
    stop.store(true, Ordering::Relaxed);
    for t in tasks {
        let _ = t.await;
    }

    // Heal everything and let the cluster converge.
    w.router.heal_partitions();
    for id in w.down() {
        w.start_node(id, false).await;
    }
    w.skew_ms.lock().unwrap().values_mut().for_each(|s| *s = 0);
    settle(&w).await?;
    let result = check(&w);
    w.stats.lock().unwrap().insert(
        "snapshot installs",
        INSTALLS.swap(0, std::sync::atomic::Ordering::Relaxed),
    );
    let summary = format!("{:?}", w.stats.lock().unwrap());
    for (_, r) in w.alive() {
        let _ = r.shutdown().await;
    }
    let _ = std::fs::remove_dir_all(&dir);
    result.map(|_| summary)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn safety_holds_under_partitions_crashes_and_skew() {
    let secs = std::env::var("DIBS_JEPSEN_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let seeds: Vec<u64> = match std::env::var("DIBS_JEPSEN_SEED") {
        Ok(s) => vec![s.parse().expect("DIBS_JEPSEN_SEED is a number")],
        Err(_) => vec![1, 2, 3],
    };
    for seed in seeds {
        match run(seed, secs).await {
            Ok(summary) => eprintln!("seed {seed}: ok {summary}"),
            Err(e) => panic!("seed {seed}: {e}  (rerun with DIBS_JEPSEN_SEED={seed})"),
        }
    }
}
