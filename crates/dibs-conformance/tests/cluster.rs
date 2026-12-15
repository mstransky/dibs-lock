//! Milestone 3: three `dibsd` processes form a cluster (ADR 0008). Writes go to
//! the leader, followers redirect, and losing the leader loses no claim.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn dibsd() -> PathBuf {
    if let Some(p) = std::env::var_os("DIBSD_BIN") {
        return p.into();
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let st = Command::new(cargo)
        .args(["build", "-p", "dibsd", "--features", "fault-injection"])
        .status()
        .expect("run cargo build -p dibsd");
    assert!(st.success(), "cargo build -p dibsd failed");
    // Next to the binary cargo built for this test crate. (The test executable itself can be under `build/`
    // in a newer cargo, so its parent directories say nothing.)
    let profile_dir = Path::new(env!("CARGO_BIN_EXE_dibs-conformance"))
        .parent()
        .expect("profile dir");
    profile_dir.join(format!("dibsd{}", std::env::consts::EXE_SUFFIX))
}

fn free_addr() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().to_string()
}

struct Member {
    child: Child,
    client: String,
}

impl Member {
    fn call(&self, req: &Value) -> Option<Value> {
        let mut s = TcpStream::connect(&self.client).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        writeln!(s, "{req}").ok()?;
        let mut line = String::new();
        BufReader::new(&s).read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Cluster {
    members: Vec<Option<Member>>,
    clients: Vec<String>,
    peers: String,
    dir: PathBuf,
    no_flush: bool,
    /// Extra `dibsd` arguments for every node.
    extra: Vec<String>,
    /// Extra arguments for one node only.
    node_extra: Vec<Vec<String>>,
    /// Each node's admin (`/metrics`) address, when asked for.
    admins: Vec<String>,
    /// Held until the cluster is dropped (after its nodes, which are fields above): see `TURN`.
    _turn: std::sync::MutexGuard<'static, ()>,
}

/// One cluster at a time. Each test starts three debug-build nodes and some kill them on purpose; run side by side
/// they starve each other's elections and the timing checks fail for no fault of the code.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Cluster {
    fn start(dir: &Path, no_flush: bool) -> Cluster {
        Cluster::start_with(dir, no_flush, &[])
    }

    fn start_with(dir: &Path, no_flush: bool, extra: &[&str]) -> Cluster {
        Cluster::start_full(dir, no_flush, extra, &[&[], &[], &[]], false)
    }

    /// `per_node[i]` goes to node `i` only; `admin` gives every node a `/metrics` address (`Cluster::admins`).
    fn start_full(
        dir: &Path,
        no_flush: bool,
        extra: &[&str],
        per_node: &[&[&str]],
        admin: bool,
    ) -> Cluster {
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let addrs: Vec<(String, String)> = (0..3).map(|_| (free_addr(), free_addr())).collect();
        let peers = addrs
            .iter()
            .enumerate()
            .map(|(i, (p, c))| format!("{}={p}@{c}", i + 1))
            .collect::<Vec<_>>()
            .join(",");
        let mut c = Cluster {
            members: vec![None, None, None],
            clients: addrs.into_iter().map(|(_, c)| c).collect(),
            peers,
            dir: dir.to_owned(),
            no_flush,
            extra: extra.iter().map(|a| a.to_string()).collect(),
            node_extra: per_node
                .iter()
                .map(|a| a.iter().map(|x| x.to_string()).collect())
                .collect(),
            admins: (0..3)
                .map(|_| if admin { free_addr() } else { String::new() })
                .collect(),
            _turn: turn,
        };
        for i in 0..3 {
            c.spawn(i);
        }
        c
    }

    /// (Re)start node `i` on its own ports and data directory.
    fn spawn(&mut self, i: usize) {
        let mut cmd = Command::new(dibsd());
        cmd.args([
            "--node-id",
            &(i + 1).to_string(),
            "--peers",
            &self.peers,
            "--data",
        ])
        .arg(self.dir.join(format!("n{}", i + 1)))
        .args(&self.extra)
        .args(&self.node_extra[i])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        if self.no_flush {
            cmd.arg("--no-flush");
        }
        if !self.admins[i].is_empty() {
            cmd.args(["--admin-listen", &self.admins[i]]);
        }
        self.members[i] = Some(Member {
            child: cmd.spawn().expect("start dibsd"),
            client: self.clients[i].clone(),
        });
    }

    /// Send `req` to the live nodes until one takes it (not a redirect, not
    /// unavailable). Returns the node's index and its reply.
    fn write(&self, req: Value, within: Duration) -> (usize, Value) {
        let start = Instant::now();
        loop {
            for (i, m) in self.members.iter().enumerate() {
                let Some(m) = m else { continue };
                if let Some(r) = m.call(&req) {
                    let code = r["code"].as_str().unwrap_or("");
                    if r["result"] != "error" || (code != "not_leader" && code != "unavailable") {
                        return (i, r);
                    }
                }
            }
            assert!(start.elapsed() < within, "no node took {req}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn run(no_flush: bool) {
    let dir = std::env::temp_dir().join(format!("dibs-cluster-{}-{no_flush}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut c = Cluster::start(&dir, no_flush);
    let actor = |id: &str| json!({"id": id, "kind": "human"});
    let acquire = |id: i64, who: &str| json!({"id": id, "op":"acquire", "key":"k", "actor": actor(who), "window_ms": 600000});

    let (leader, a) = c.write(acquire(1, "alice"), Duration::from_secs(20));
    assert_eq!(a["result"], "owner", "{a}");
    assert_eq!(a["id"], 1);
    let (_, b) = c.write(acquire(2, "bob"), Duration::from_secs(5));
    assert_eq!(b["result"], "queued", "{b}");

    // A follower names the leader's client address.
    let follower = (0..3).find(|i| *i != leader).unwrap();
    let redirect = c.members[follower]
        .as_ref()
        .unwrap()
        .call(&acquire(3, "carol"))
        .unwrap();
    assert_eq!(redirect["code"], "not_leader", "{redirect}");
    assert_eq!(
        redirect["leader"],
        c.members[leader].as_ref().unwrap().client
    );

    // Lose the leader. Writes resume on a new one with the state intact.
    let lost = Instant::now();
    c.members[leader] = None;
    let (new_leader, d) = c.write(acquire(4, "dave"), Duration::from_secs(10));
    let failover = lost.elapsed();
    assert_eq!(d["result"], "queued", "{d}");
    assert_ne!(new_leader, leader);
    eprintln!("failover took {failover:?}");
    assert!(
        failover < Duration::from_millis(2500),
        "failover took {failover:?}"
    );
    assert!(d["token"].as_u64() > b["token"].as_u64(), "tokens increase");

    let s = c.members[new_leader]
        .as_ref()
        .unwrap()
        .call(&json!({"id":5,"op":"status","key":"k"}))
        .unwrap();
    assert_eq!(s["record"]["owner"]["actor"]["id"], "alice");
    assert_eq!(s["record"]["owner"]["token"], a["token"]);
    let queue: Vec<&str> = s["record"]["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["actor"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(queue, ["bob", "dave"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn three_nodes_survive_losing_the_leader() {
    run(false);
}

#[test]
fn three_nodes_survive_losing_the_leader_without_flush() {
    run(true);
}

/// Send `req` to whichever node takes it, following the cluster through a
/// leader change. The flag says whether an earlier attempt left the outcome
/// unknown (a dropped connection or `unavailable`), so a retry may see the
/// effect of the first.
fn send(addrs: &[String], req: &Value, within: Duration) -> (Value, bool) {
    let start = Instant::now();
    let mut uncertain = false;
    loop {
        for a in addrs {
            let Ok(mut s) = TcpStream::connect(a) else {
                continue;
            };
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let mut line = String::new();
            let got = writeln!(s, "{req}").is_ok()
                && BufReader::new(&s).read_line(&mut line).is_ok_and(|n| n > 0);
            let Some(r) = got
                .then(|| serde_json::from_str::<Value>(&line).ok())
                .flatten()
            else {
                uncertain = true;
                continue;
            };
            match r["code"].as_str() {
                Some("not_leader") => {}
                Some("unavailable") => uncertain = true,
                _ => return (r, uncertain),
            }
        }
        assert!(start.elapsed() < within, "no node took {req}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 20 workers acquire and release four hot keys while the leader is killed.
/// No token may be granted twice, and every grant a worker saw acknowledged
/// must still be releasable on the new leader.
#[test]
fn twenty_way_load_across_a_leader_kill() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    let dir = std::env::temp_dir().join(format!("dibs-load-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut c = Cluster::start(&dir, false);
    let addrs: Vec<String> = c
        .members
        .iter()
        .map(|m| m.as_ref().unwrap().client.clone())
        .collect();
    let actor = |id: &str| json!({"id": id, "kind": "code"});
    let long = Duration::from_secs(20);

    // Find the leader: a follower names it.
    let (leader, _) = c.write(
        json!({"id":0,"op":"acquire","key":"probe","actor":actor("probe"),"window_ms":600000}),
        long,
    );

    let stop = Arc::new(AtomicBool::new(false));
    let killed = Arc::new(AtomicBool::new(false));
    // (key, token, granted after the kill)
    let grants = Arc::new(Mutex::new(Vec::<(String, u64, bool)>::new()));
    let lost = Arc::new(Mutex::new(Vec::<String>::new()));
    // Who holds each key right now (1-based worker, 0 = nobody). A worker clears it before it releases, so a grant
    // that finds it set means two workers own a key at once.
    let holder: Arc<Vec<std::sync::atomic::AtomicUsize>> = Arc::new(
        (0..4)
            .map(|_| std::sync::atomic::AtomicUsize::new(0))
            .collect(),
    );
    let doubled = Arc::new(Mutex::new(Vec::<String>::new()));
    let workers: Vec<_> = (0..20)
        .map(|w| {
            let (addrs, stop, killed, grants, lost, holder, doubled) = (
                addrs.clone(),
                stop.clone(),
                killed.clone(),
                grants.clone(),
                lost.clone(),
                holder.clone(),
                doubled.clone(),
            );
            std::thread::spawn(move || {
                let me = format!("w{w}");
                let mut n = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    n += 1;
                    let slot = (w + n as usize) % 4;
                    let key = format!("k{slot}");
                    let (r, _) = send(
                        &addrs,
                        &json!({"id":n,"op":"acquire","key":key,"actor":{"id":me,"kind":"code"},
                                "window_ms":600000}),
                        Duration::from_secs(20),
                    );
                    let token = r["token"]
                        .as_u64()
                        .unwrap_or_else(|| panic!("no token in {r}"));
                    match r["result"].as_str() {
                        Some("owner") => {
                            grants.lock().unwrap().push((
                                key.clone(),
                                token,
                                killed.load(Ordering::SeqCst),
                            ));
                            let prev = holder[slot].swap(w + 1, Ordering::SeqCst);
                            if prev != 0 {
                                doubled.lock().unwrap().push(format!(
                                    "{key}: w{w} granted token {token} while w{} holds it",
                                    prev - 1
                                ));
                            }
                            std::thread::sleep(Duration::from_millis(2)); // hold it, so an overlap shows
                            holder[slot].store(0, Ordering::SeqCst);
                            let (rel, uncertain) = send(
                                &addrs,
                                &json!({"id":n,"op":"release","key":key,"token":token}),
                                Duration::from_secs(20),
                            );
                            // After an unknown outcome the first try may have
                            // applied, so a refusal is then expected.
                            if rel["result"] != "ok" && !uncertain {
                                lost.lock().unwrap().push(format!("{key} {token}: {rel}"));
                            }
                        }
                        Some("queued") => {
                            send(
                                &addrs,
                                &json!({"id":n,"op":"leave","key":key,"token":token}),
                                Duration::from_secs(20),
                            );
                        }
                        _ => panic!("unexpected reply {r}"),
                    }
                }
            })
        })
        .collect();

    std::thread::sleep(Duration::from_secs(1));
    let before = grants.lock().unwrap().len();
    killed.store(true, Ordering::SeqCst);
    c.members[leader] = None;
    std::thread::sleep(Duration::from_secs(4));
    stop.store(true, Ordering::Relaxed);
    for w in workers {
        w.join().unwrap();
    }

    let grants = grants.lock().unwrap();
    let after = grants.iter().filter(|g| g.2).count();
    eprintln!("grants before the kill: {before}, after: {after}");
    assert!(before > 0 && after > 0, "load must run on both sides");
    let mut seen = std::collections::HashSet::new();
    for (k, t, _) in grants.iter() {
        assert!(
            seen.insert((k.clone(), *t)),
            "token {t} on {k} granted twice"
        );
    }
    let lost = lost.lock().unwrap();
    assert!(lost.is_empty(), "acknowledged grants lost: {lost:?}");
    let doubled = doubled.lock().unwrap();
    assert!(doubled.is_empty(), "two owners at once: {doubled:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// With no quorum, writes and consistent reads are refused quickly (fail
/// closed, rule 10) while plain reads keep working. When a quorum returns,
/// claims are intact and writes resume without re-acquiring.
#[test]
fn no_quorum_refuses_writes_keeps_reads_then_resumes() {
    let dir = std::env::temp_dir().join(format!("dibs-quorum-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut c = Cluster::start(&dir, false);
    let actor = |id: &str| json!({"id": id, "kind": "human"});
    let acquire = |id: i64, who: &str| json!({"id": id, "op":"acquire", "key":"k", "actor": actor(who), "window_ms": 600000});
    let (leader, a) = c.write(acquire(1, "alice"), Duration::from_secs(20));
    assert_eq!(a["result"], "owner", "{a}");

    // Leave one survivor, with no quorum. A write is acknowledged once a majority has it, so the survivor may still
    // be behind: wait until it has applied the claim, or it never can once the others are gone.
    let survivor = (0..3).find(|i| *i != leader).unwrap();
    let start = Instant::now();
    while c.members[survivor]
        .as_ref()
        .unwrap()
        .call(&json!({"id":9,"op":"status","key":"k"}))
        .is_none_or(|r| r["record"]["owner"]["token"] != a["token"])
    {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the survivor never applied the claim"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    for i in 0..3 {
        if i != survivor {
            c.members[i] = None;
        }
    }
    let s = c.members[survivor].as_ref().unwrap();

    // Reads keep working from the survivor's own state.
    let start = Instant::now();
    let status = loop {
        let r = s.call(&json!({"id":2,"op":"status","key":"k"})).unwrap();
        if r["record"]["owner"]["token"] == a["token"] || start.elapsed() > Duration::from_secs(20)
        {
            break r;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        status["record"]["owner"]["actor"]["id"], "alice",
        "{status}"
    );

    // Writes and consistent reads are refused, and promptly.
    for req in [
        acquire(3, "bob"),
        json!({"id":4,"op":"status","key":"k","consistent":true}),
    ] {
        let t = Instant::now();
        let r = s.call(&req).expect("an answer, not a hang");
        assert_eq!(r["result"], "error", "{r}");
        let code = r["code"].as_str().unwrap();
        assert!(code == "not_leader" || code == "unavailable", "{r}");
        assert!(t.elapsed() < Duration::from_secs(4), "slow refusal: {r}");
    }

    // The quorum returns. Alice still owns k with the same token.
    for i in 0..3 {
        if c.members[i].is_none() {
            c.spawn(i);
        }
    }
    let (_, r) = c.write(
        json!({"id":5,"op":"renew","key":"k","token":a["token"]}),
        Duration::from_secs(20),
    );
    assert_eq!(r["result"], "owner", "{r}");
    assert_eq!(r["token"], a["token"]);
    let (_, b) = c.write(acquire(6, "bob"), Duration::from_secs(5));
    assert_eq!(b["result"], "queued", "{b}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The leader itself loses both followers. It still believes it leads, but it
/// must stop saying so, and a write sent to it gets `unavailable` within the
/// deadline instead of hanging.
#[test]
fn stranded_leader_stops_claiming_leadership_and_refuses_writes() {
    let dir = std::env::temp_dir().join(format!("dibs-stranded-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut c = Cluster::start(&dir, false);
    let actor = |id: &str| json!({"id": id, "kind": "human"});
    let acquire = |id: i64, who: &str| json!({"id": id, "op":"acquire", "key":"k", "actor": actor(who), "window_ms": 600000});
    let (leader, a) = c.write(acquire(1, "alice"), Duration::from_secs(20));
    assert_eq!(a["result"], "owner", "{a}");

    for i in 0..3 {
        if i != leader {
            c.members[i] = None;
        }
    }
    let l = c.members[leader].as_ref().unwrap();

    // A write in flight at the moment the quorum goes away is answered.
    let t = Instant::now();
    let r = l.call(&acquire(2, "bob")).expect("an answer, not a hang");
    assert_eq!(r["result"], "error", "{r}");
    assert!(
        ["unavailable", "not_leader"].contains(&r["code"].as_str().unwrap()),
        "{r}"
    );
    assert!(t.elapsed() < Duration::from_secs(6), "slow refusal: {r}");

    // Once the quorum has been silent a while it no longer reports itself leader.
    let start = Instant::now();
    loop {
        let p = l.call(&json!({"id":3,"op":"ping"})).unwrap();
        if p["role"] == "follower" {
            assert!(p["leader"].is_null(), "{p}");
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "still leader: {p}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--policy FILE` on a cluster goes through the log: a prefix with a short
/// `age_to_high_ms` lets an early normal waiter overtake a later urgent one,
/// and the effect is the same whichever node leads. The age is long enough that a slow machine still reads the queue
/// before bob ages, and the wait below is longer than it.
#[test]
fn policy_file_is_applied_through_the_cluster() {
    let dir = std::env::temp_dir().join(format!("dibs-policy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("policy.json");
    std::fs::write(&file, r#"{"k": {"age_to_high_ms": 3000}}"#).unwrap();
    let c = Cluster::start_with(&dir, false, &["--policy", file.to_str().unwrap()]);
    let actor = |id: &str| json!({"id": id, "kind": "human"});
    let acq = |id: i64, who: &str, urgency: &str| json!({"id": id, "op":"acquire", "key":"k", "actor": actor(who), "window_ms": 600000, "urgency": urgency});
    let (_, a) = c.write(acq(1, "alice", "normal"), Duration::from_secs(20));
    assert_eq!(a["result"], "owner", "{a}");
    c.write(acq(2, "bob", "normal"), Duration::from_secs(5));
    c.write(acq(3, "carol", "high"), Duration::from_secs(5));

    let order = |c: &Cluster| -> Vec<String> {
        let (_, r) = c.write(
            json!({"id":9,"op":"status","key":"k","consistent":true}),
            Duration::from_secs(5),
        );
        r["queue"]
            .as_array()
            .unwrap_or_else(|| panic!("no queue: {r}"))
            .iter()
            .map(|q| {
                let a = &q["actor"];
                a["id"]
                    .as_str()
                    .or(a.as_str())
                    .unwrap_or_else(|| panic!("{q}"))
                    .to_string()
            })
            .collect()
    };
    assert_eq!(order(&c), ["carol", "bob"]);
    // Bob ages to high and, arriving first, goes ahead of carol.
    let start = Instant::now();
    loop {
        if order(&c) == ["bob", "carol"] {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "policy never took effect: {:?}",
            order(&c)
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The leader proposes `acquire_many` only after every member has said it can apply it, which takes a probe round
/// after start-up; until then it answers `bad_request`. Retry until it is taken.
fn many_when_ready(c: &Cluster, req: Value) -> (usize, Value) {
    let start = Instant::now();
    loop {
        let (i, r) = c.write(req.clone(), Duration::from_secs(20));
        if r["code"] != "bad_request" || start.elapsed() > Duration::from_secs(30) {
            return (i, r);
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// A member that cannot answer the capability question (down here; an older build in a real upgrade) keeps the leader
/// from proposing `acquire_many`, so no entry reaches a node that cannot read it. When it is back, the op works again.
#[test]
fn the_leader_holds_acquire_many_back_while_a_member_cannot_confirm_it() {
    let dir = std::env::temp_dir().join(format!("dibs-many-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut c = Cluster::start(&dir, false);
    let actor = json!({"id": "alice", "kind": "human"});
    let many = |id: i64, key: &str| json!({"id": id, "op":"acquire_many", "keys": [key], "actor": actor, "window_ms": 600000});
    let (leader, r) = many_when_ready(&c, many(1, "k/1"));
    assert_eq!(r["result"], "owners", "{r}");
    let down = (leader + 1) % 3;
    c.members[down] = None;
    // The last good answer is trusted for 10 s; then the leader refuses, whatever else works.
    let start = Instant::now();
    let mut n = 1;
    let (refused, refused_key) = loop {
        n += 1;
        let key = format!("k/x{n}");
        let (_, r) = c.write(many(n, &key), Duration::from_secs(20));
        if r["code"] == "bad_request" {
            break (r, key);
        }
        assert!(
            start.elapsed() < Duration::from_secs(40),
            "never refused: {r}"
        );
        std::thread::sleep(Duration::from_millis(500));
    };
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("not available yet"),
        "{refused}"
    );
    // Nothing of the refused set exists.
    let (_, st) = c.write(
        json!({"id": 99, "op":"status", "key": refused_key, "consistent": true}),
        Duration::from_secs(20),
    );
    assert!(st["record"].is_null(), "{st}");
    c.spawn(down);
    let (_, r) = many_when_ready(&c, many(100, &refused_key));
    assert_eq!(r["result"], "owners", "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `acquire_many` goes through the Raft log: every node applies the one entry, so the set survives losing a node.
#[test]
fn acquire_many_is_one_log_entry_every_node_applies() {
    let dir = std::env::temp_dir().join(format!("dibs-many-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut c = Cluster::start(&dir, false);
    let actor = |id: &str| json!({"id": id, "kind": "human"});
    let many = |id: i64, who: &str, keys: Value| json!({"id": id, "op":"acquire_many", "keys": keys, "actor": actor(who), "window_ms": 600000});
    let (leader, r) = many_when_ready(&c, many(1, "alice", json!(["k/b", "k/a"])));
    assert_eq!(r["result"], "owners", "{r}");
    assert_eq!(r["owners"][0]["key"], "k/a");
    let (_, r) = c.write(
        many(2, "bob", json!(["k/c", "k/b"])),
        Duration::from_secs(5),
    );
    assert_eq!(r["result"], "busy_many", "{r}");
    assert_eq!(r["blockers"][0]["key"], "k/b");
    // Lose the node that took the write: the other two hold the same state.
    c.members[leader] = None;
    let (_, st) = c.write(
        json!({"id":3,"op":"status_many","keys":["k/a","k/b","k/c"],"consistent":true}),
        Duration::from_secs(20),
    );
    let recs = &st["records"];
    assert_eq!(recs["k/a"]["owner"]["actor"]["id"], "alice", "{st}");
    assert_eq!(recs["k/b"]["owner"]["actor"]["id"], "alice", "{st}");
    assert!(recs["k/c"].is_null(), "a blocked set left a trace: {st}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every node writes the audit line for what it applies, with its node id and
/// the leader-stamped time, so the three logs agree on who was granted what.
#[test]
fn audit_log_is_written_by_every_node() {
    let dir = std::env::temp_dir().join(format!("dibs-audit-c-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("audit.log");
    let c = Cluster::start_with(&dir, false, &["--audit-log", file.to_str().unwrap()]);
    let actor = |id: &str| json!({"id": id, "kind": "human"});
    let acq = |id: i64, who: &str| json!({"id": id, "op":"acquire", "key":"k", "actor": actor(who), "window_ms": 600000});
    let (_, a) = c.write(acq(1, "alice"), Duration::from_secs(20));
    c.write(acq(2, "bob"), Duration::from_secs(5));
    c.write(
        json!({"id":3,"op":"release","key":"k","token":a["token"]}),
        Duration::from_secs(5),
    );

    // Wait until all three nodes logged bob's grant.
    let start = Instant::now();
    let rows = loop {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let rows: Vec<Value> = text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        let nodes: std::collections::BTreeSet<u64> = rows
            .iter()
            .filter(|r| r["event"] == "granted" && r["actor"] == "bob")
            .filter_map(|r| r["node"].as_u64())
            .collect();
        if nodes.len() == 3 {
            break rows;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "audit lines:
{text}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let alice: Vec<_> = rows
        .iter()
        .filter(|r| r["event"] == "granted" && r["actor"] == "alice")
        .collect();
    assert_eq!(alice.len(), 3, "one line per node");
    let ts: std::collections::BTreeSet<_> = alice.iter().map(|r| r["ts"].as_u64()).collect();
    assert_eq!(ts.len(), 1, "all nodes log the leader's time");
    let _ = std::fs::remove_dir_all(&dir);
}

/// With a snapshot every 20 entries the journals stay small, and restarting
/// the whole cluster brings every claim back from snapshot plus journal.
#[test]
fn compacted_cluster_restarts_with_its_claims() {
    let dir = std::env::temp_dir().join(format!("dibs-compact-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut c = Cluster::start_with(&dir, false, &["--snapshot-every", "20"]);
    let mut tokens = Vec::new();
    for i in 0..120 {
        let req = json!({"id": i, "op":"acquire", "key": format!("k{i}"),
            "actor": {"id":"alice","kind":"human"}, "window_ms": 600000});
        let (_, r) = c.write(req, Duration::from_secs(20));
        assert_eq!(r["result"], "owner", "{r}");
        tokens.push(r["token"].clone());
    }
    // Let the followers apply and snapshot too; on a busy machine that takes longer than a fixed pause.
    let start = Instant::now();
    for i in 0..3 {
        let node = dir.join(format!("n{}", i + 1));
        loop {
            let lines = std::fs::read_to_string(node.join("raft.log"))
                .map_or(usize::MAX, |t| t.lines().count());
            if lines < 100 && node.join("snapshot.json").exists() {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "node {} journal has {lines} lines, snapshot exists: {}",
                i + 1,
                node.join("snapshot.json").exists()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    for i in 0..3 {
        c.members[i] = None;
    }
    for i in 0..3 {
        c.spawn(i);
    }
    for i in [0usize, 60, 119] {
        let (_, r) = c.write(
            json!({"id": 900, "op":"renew", "key": format!("k{i}"), "token": tokens[i]}),
            Duration::from_secs(20),
        );
        assert_eq!(r["result"], "owner", "k{i}: {r}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// One sample of `GET /metrics` on `addr`, or `None` if the node does not answer.
fn metric(addr: &str, name: &str) -> Option<u64> {
    use std::io::Read;
    let mut s = TcpStream::connect(addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    s.write_all(b"GET /metrics HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut text = String::new();
    s.read_to_string(&mut text).ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))?
        .parse()
        .ok()
}

fn wait_metric(addr: &str, name: &str, want: impl Fn(u64) -> bool) -> u64 {
    let start = Instant::now();
    loop {
        let v = metric(addr, name);
        if let Some(v) = v.filter(|v| want(*v)) {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{name} on {addr} stayed at {v:?}"
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Nodes tell each other a fingerprint of their engine settings and their clock (ADR 0015, items 2 and 3). A node
/// started with other settings shows up as a mismatch on every node, and nothing is refused because of it; with equal
/// settings the gauge stays 0 and the clocks agree to well under the one second that would be logged.
#[test]
fn nodes_report_other_engine_settings_and_clock_skew_without_refusing_anything() {
    let dir = std::env::temp_dir().join(format!("dibs-peer-info-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut c = Cluster::start_full(
        &dir,
        false,
        &[],
        &[&[], &[], &["--max-records", "123456"]],
        true,
    );
    // Node 1 compares itself with node 2 (same) and node 3 (other); node 3 sees two others.
    wait_metric(&c.admins[0], "dibs_peer_config_mismatches", |v| v == 1);
    wait_metric(&c.admins[2], "dibs_peer_config_mismatches", |v| v == 2);
    let skew = wait_metric(&c.admins[0], "dibs_peer_clock_skew_ms", |_| true);
    assert!(skew < 1_000, "skew {skew} ms on one machine");
    // Writes still work: a difference is reported, not refused.
    let (_, r) = c.write(
        json!({"id": 1, "op": "acquire", "key": "k/1", "actor": {"id": "a", "kind": "human"}, "window_ms": 60000}),
        Duration::from_secs(20),
    );
    assert_eq!(r["result"], "owner", "{r}");
    // Restart node 3 with the same settings as the rest: the mismatch goes away.
    c.members[2] = None;
    c.node_extra[2] = Vec::new();
    c.spawn(2);
    wait_metric(&c.admins[0], "dibs_peer_config_mismatches", |v| v == 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A break that names its owner is a replicated field an older node would ignore, so the leader proposes it only
/// while every member reports `break_guard` (ADR 0015). With all members current it works, and a retry ends nothing.
#[test]
fn a_guarded_break_goes_through_the_cluster_and_a_retry_ends_nothing() {
    let dir = std::env::temp_dir().join(format!("dibs-break-guard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let c = Cluster::start(&dir, false);
    let take = |id: i64, who: &str| json!({"id": id, "op": "acquire", "key": "g/1", "actor": {"id": who, "kind": "human"}, "window_ms": 600000, "wait": true});
    let (_, a) = c.write(take(1, "alice"), Duration::from_secs(20));
    let (_, b) = c.write(take(2, "bob"), Duration::from_secs(20));
    assert_eq!(a["result"], "owner", "{a}");
    assert_eq!(b["result"], "queued", "{b}");
    let brk = json!({"id": 3, "op": "break_owner", "key": "g/1", "token": a["token"]});
    // The first probe round must pass before the leader takes the guarded form.
    let (_, r) = many_when_ready(&c, brk.clone());
    assert_eq!(r["result"], "ok", "{r}");
    let (_, r) = c.write(brk, Duration::from_secs(20));
    assert_eq!(r["code"], "unknown_token", "{r}");
    let (_, st) = c.write(
        json!({"id": 4, "op": "status", "key": "g/1"}),
        Duration::from_secs(20),
    );
    assert_eq!(st["record"]["owner"]["actor"]["id"], "bob", "{st}");
    let _ = std::fs::remove_dir_all(&dir);
}
