#![forbid(unsafe_code)]
//! Soak: mixed load against `dibsd` that is killed and restarted on a schedule.
//!
//! `dibs-soak <dibsd-path> [--secs 60] [--workers 16] [--keys 50] [--kill-every 5] [--samples 6]`
//! `             [--cluster 3 [--no-flush] [--snapshot-every 500] [--down-secs 3]]`
//!
//! Without `--cluster` it is one `dibsd --data` that is killed and started again on the same data directory and port.
//! With `--cluster N` it is an N-node Raft cluster; every `--kill-every` seconds the next node in turn (the leader
//! included, in its turn) is killed, stays down for `--down-secs` while the load goes on (so the log is purged past
//! it and it must install a snapshot when it comes back) and is started again. With `--partition-every N` (needs a
//! `dibsd` built with `--features fault-injection`) every N seconds one node in turn is cut off from the others for
//! `--cut-secs`: in both directions, only its sends, or only what it should hear, in rotation. The cut ends before the
//! next kill is due and no kill happens during one. With `--slow-disks` a fourth kind joins the rotation: the node's
//! disk takes 150 ms per write instead (every node gets all four kinds only in a run of 12 cuts or more). After each cut the cluster must serve a write again within 15 s.
//!
//! Workers acquire, hold for a few milliseconds and release random keys (a quarter of them queue on one hot key and
//! wait for `granted`) and follow the leader. Checked while it runs: no two workers own a key at once; a key's
//! tokens only rise (within one life of a single node; for the whole run in a cluster, where nothing acknowledged may
//! be lost); in a single node the first grant after a restart is above every token issued before the kill (a restart
//! may bring back an older owner from the last snapshot: the documented single-node trade-off). Sampled each interval:
//! resident memory, the largest data directory, the owner/queue gauges. After the load stops nothing may be owned or
//! queued on any node, memory in the last third of the run must stay within 1.5x + 20 MB of the middle third, and in a
//! cluster the largest data directory too (1.25x + 0.5 MB: the journal stays inside the snapshot bound). Exit 1 on any
//! failure.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Conn {
    r: BufReader<TcpStream>,
    w: TcpStream,
    next: u64,
}

impl Conn {
    fn open(addr: &str) -> std::io::Result<Conn> {
        let sa = addr.parse().map_err(std::io::Error::other)?;
        let s = TcpStream::connect_timeout(&sa, Duration::from_secs(2))?;
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        Ok(Conn {
            r: BufReader::new(s.try_clone()?),
            w: s,
            next: 1,
        })
    }

    fn read(&mut self) -> std::io::Result<Value> {
        let mut line = String::new();
        if self.r.read_line(&mut line)? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        serde_json::from_str(&line).map_err(std::io::Error::other)
    }

    /// Send and wait for the reply with the same id. A reply that says this node is not (or no longer) serving
    /// is an error: the caller reconnects and looks for the leader.
    fn req(&mut self, mut v: Value) -> std::io::Result<Value> {
        let id = self.next;
        self.next += 1;
        v["id"] = json!(id);
        writeln!(self.w, "{v}")?;
        loop {
            let m = self.read()?;
            if m.get("id") == Some(&json!(id)) {
                if matches!(m["code"].as_str(), Some("not_leader" | "unavailable")) {
                    return Err(std::io::Error::other("not serving"));
                }
                return Ok(m);
            }
        }
    }

    fn wait_granted(&mut self, token: u64) -> std::io::Result<()> {
        loop {
            let m = self.read()?;
            if m["event"] == "granted" && m["token"] == json!(token) {
                return Ok(());
            }
        }
    }
}

/// A connection to whoever is the leader now (or the only node).
fn connect(addrs: &[String]) -> Option<Conn> {
    for a in addrs {
        if let Ok(mut c) = Conn::open(a) {
            if let Ok(r) = c.req(json!({"op":"ping"})) {
                if r["role"].is_null() || r["role"] == "leader" {
                    return Some(c);
                }
            }
        }
    }
    None
}

struct Shared {
    /// Token of the worker in the critical section of each key, 0 when none.
    holder: Vec<AtomicU64>,
    /// When (ms since `t0`) the worker in each key's critical section got in.
    held_since: Vec<AtomicU64>,
    t0: Instant,
    /// A second owner arrived while the first had been inside for longer than its lease: the first one was paused
    /// (this machine stalled), so its lease ran out as designed. Counted, shown, but not a violation.
    stalls: AtomicU64,
    /// Highest token ever granted on each key.
    max_token: Vec<AtomicU64>,
    top: AtomicU64,
    violations: AtomicU64,
    cycles: AtomicU64,
    reconnects: AtomicU64,
    stop: AtomicBool,
}

fn rng(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

fn worker(addrs: &[String], sh: &Shared, i: usize, keys: usize) {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64 ^ ((i as u64 + 1) * 0x1000_0000_01B3);
    let hot = i & 3 == 0;
    let actor = json!({"id": format!("soak-{i}"), "kind": "code"});
    let mut conn: Option<Conn> = None;
    while !sh.stop.load(Relaxed) {
        let Some(c) = conn.as_mut() else {
            conn = connect(addrs);
            if conn.is_none() {
                std::thread::sleep(Duration::from_millis(50));
            }
            continue;
        };
        let slot = if hot {
            keys
        } else {
            (rng(&mut seed) % keys as u64) as usize
        };
        let key = if hot {
            "soak/hot".to_string()
        } else {
            format!("soak/{slot}")
        };
        let mut cycle = || -> std::io::Result<()> {
            let r =
                c.req(json!({"op":"acquire","key":key,"actor":actor,"window_ms":2000,"wait":hot}))?;
            let token = match r["result"].as_str() {
                Some("owner") => r["token"].as_u64().unwrap_or(0),
                Some("queued") => {
                    let t = r["token"].as_u64().unwrap_or(0);
                    c.wait_granted(t)?;
                    c.req(json!({"op":"renew","key":key,"token":t}))?;
                    t
                }
                _ => return Ok(()), // busy, rate limited, ...
            };
            let now_ms = sh.t0.elapsed().as_millis() as u64;
            let before = sh.holder[slot].swap(token, Relaxed);
            let since = sh.held_since[slot].swap(now_ms, Relaxed);
            if before != 0 {
                let age = now_ms.saturating_sub(since);
                if age >= 2000 {
                    eprintln!("STALL: {key} token {before} sat in its critical section for {age} ms (lease 2000 ms); {token} took over");
                    sh.stalls.fetch_add(1, Relaxed);
                } else {
                    eprintln!("VIOLATION: two owners of {key} (token {token}; {before} had been inside for {age} ms of a 2000 ms lease)");
                    sh.violations.fetch_add(1, Relaxed);
                }
            }
            sh.top.fetch_max(token, Relaxed);
            // Equal is the same actor taking the claim it already has (a release whose reply was lost, then a retry).
            let prev = sh.max_token[slot].fetch_max(token, Relaxed);
            if prev > token {
                eprintln!("VIOLATION: token {token} on {key} after {prev}");
                sh.violations.fetch_add(1, Relaxed);
            }
            std::thread::sleep(Duration::from_millis(rng(&mut seed) % 4));
            let _ = sh.holder[slot].compare_exchange(token, 0, Relaxed, Relaxed);
            c.req(json!({"op":"release","key":key,"token":token}))?;
            sh.cycles.fetch_add(1, Relaxed);
            Ok(())
        };
        if cycle().is_err() {
            conn = None;
            sh.reconnects.fetch_add(1, Relaxed);
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn free_ports(n: usize) -> Vec<u16> {
    let held: Vec<TcpListener> = (0..n)
        .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    held.iter()
        .map(|l| l.local_addr().unwrap().port())
        .collect()
}

struct Node {
    client: String,
    admin: String,
    data: PathBuf,
    args: Vec<String>,
    child: Option<Child>,
}

impl Node {
    fn spawn(&mut self, exe: &str) {
        for _ in 0..100 {
            let child = Command::new(exe)
                .args(&self.args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap_or_else(|e| {
                    eprintln!("cannot start {exe}: {e}");
                    std::process::exit(2)
                });
            self.child = Some(child);
            // Wait until it listens (it may still be electing); retry the spawn if it exited (port not free yet).
            for _ in 0..40 {
                if Conn::open(&self.client).is_ok() {
                    return;
                }
                let exited = self.child.as_mut().unwrap().try_wait().ok().flatten();
                if exited.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            self.kill();
            std::thread::sleep(Duration::from_millis(100));
        }
        eprintln!("dibsd did not start on {}", self.client);
        std::process::exit(2)
    }

    fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn rss_kb(&self) -> u64 {
        self.child.as_ref().map_or(0, |c| rss_kb(c.id()))
    }
}

/// Make a node's disk slow (`true`) or healthy again; needs a `fault-injection` build.
fn set_slow(n: &Node, slow: bool) {
    let path = n.data.join("fault");
    if slow {
        let _ = std::fs::write(path, "slow");
    } else {
        let _ = std::fs::remove_file(path);
    }
}

/// Tell a node (a `fault-injection` build) to drop its messages to the nodes with these 1-based ids; `&[]` heals.
fn set_cut(n: &Node, ids: &[usize]) {
    let text: String = ids
        .iter()
        .map(|i| {
            format!(
                "{i}
"
            )
        })
        .collect();
    let _ = std::fs::write(n.data.join("cut"), text);
}

fn metrics(admin: &str) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    let Ok(sa) = admin.parse() else {
        return out;
    };
    let Ok(mut s) = TcpStream::connect_timeout(&sa, Duration::from_secs(2)) else {
        return out;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = write!(s, "GET /metrics HTTP/1.0\r\n\r\n");
    let mut body = String::new();
    let _ = s.read_to_string(&mut body);
    for l in body.lines().filter(|l| l.starts_with("dibs_")) {
        if let Some((k, v)) = l.split_once(' ') {
            if let Ok(v) = v.trim().parse() {
                out.insert(k.to_string(), v);
            }
        }
    }
    out
}

/// Resident memory of a process in KB, 0 when it cannot be read.
fn rss_kb(pid: u32) -> u64 {
    if cfg!(windows) {
        let o = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output();
        let text = o
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        // "dibsd.exe","1234","Console","1","12,345 K"
        let last = text.trim().rsplit("\",\"").next().unwrap_or("");
        last.chars()
            .filter(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap_or(0)
    } else {
        let o = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output();
        o.map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse()
                .unwrap_or(0)
        })
        .unwrap_or(0)
    }
}

fn dir_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.metadata().ok())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

fn nodes_for(n: usize, no_flush: bool, snapshot_every: u64, root: &Path) -> Vec<Node> {
    let ports = free_ports(3 * n);
    let peers = (0..n)
        .map(|i| {
            format!(
                "{}=127.0.0.1:{}@127.0.0.1:{}",
                i + 1,
                ports[3 * i],
                ports[3 * i + 1]
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    (0..n)
        .map(|i| {
            let data = root.join(format!("n{}", i + 1));
            let (client, admin) = (
                format!("127.0.0.1:{}", ports[3 * i + 1]),
                format!("127.0.0.1:{}", ports[3 * i + 2]),
            );
            let mut args: Vec<String> = [
                "--node-id",
                &(i + 1).to_string(),
                "--peers",
                &peers,
                "--listen",
                &client,
                "--admin-listen",
                &admin,
                "--snapshot-every",
                &snapshot_every.to_string(),
                "--data",
                &data.to_string_lossy(),
            ]
            .map(String::from)
            .to_vec();
            if no_flush {
                args.push("--no-flush".into());
            }
            Node {
                client,
                admin,
                data,
                args,
                child: None,
            }
        })
        .collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let exe = args.next().unwrap_or_else(|| {
        eprintln!("usage: dibs-soak <dibsd-path> [--secs N] [--workers N] [--keys N] [--kill-every N] [--samples N] [--cluster N [--no-flush] [--snapshot-every N] [--down-secs N] [--partition-every N] [--cut-secs N] [--slow-disks]]");
        std::process::exit(2)
    });
    let (mut secs, mut workers, mut keys, mut kill_every, mut samples) =
        (60u64, 16usize, 50usize, 5u64, 6u64);
    let (mut cluster, mut no_flush, mut snapshot_every, mut down_secs) =
        (0usize, false, 500u64, 3u64);
    let (mut partition_every, mut cut_secs) = (0u64, 4u64);
    let mut slow_disks = false;
    while let Some(a) = args.next() {
        let mut num = || {
            args.next()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or_else(|| {
                    eprintln!("{a} needs a number");
                    std::process::exit(2)
                })
        };
        match a.as_str() {
            "--secs" => secs = num(),
            "--workers" => workers = num() as usize,
            "--keys" => keys = num() as usize,
            "--kill-every" => kill_every = num(),
            "--samples" => samples = num().max(3),
            "--cluster" => cluster = num() as usize,
            "--snapshot-every" => snapshot_every = num(),
            "--down-secs" => down_secs = num(),
            "--partition-every" => partition_every = num(),
            "--cut-secs" => cut_secs = num(),
            "--no-flush" => no_flush = true,
            "--slow-disks" => slow_disks = true,
            _ => {
                eprintln!("unknown option {a}");
                std::process::exit(2)
            }
        }
    }
    let root: PathBuf = std::env::temp_dir().join(format!("dibs-soak-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut nodes = if cluster >= 3 {
        nodes_for(cluster, no_flush, snapshot_every, &root)
    } else {
        let ports = free_ports(2);
        let (client, admin) = (
            format!("127.0.0.1:{}", ports[0]),
            format!("127.0.0.1:{}", ports[1]),
        );
        let args = [
            "--listen",
            &client,
            "--admin-listen",
            &admin,
            "--snapshot-ms",
            "200",
            "--data",
            &root.to_string_lossy(),
        ]
        .map(String::from)
        .to_vec();
        vec![Node {
            client,
            admin,
            data: root.clone(),
            args,
            child: None,
        }]
    };
    let single = nodes.len() == 1;
    if partition_every > 0 && single {
        eprintln!("--partition-every needs --cluster");
        std::process::exit(2);
    }
    for n in nodes.iter_mut() {
        n.spawn(&exe);
    }
    if partition_every > 0
        && nodes.iter().any(|n| {
            metrics(&n.admin)
                .get("dibs_fault_injection")
                .is_none_or(|v| *v != 1)
        })
    {
        eprintln!("--partition-every needs a dibsd built with --features fault-injection");
        for n in nodes.iter_mut() {
            n.kill();
        }
        std::process::exit(2);
    }
    let addrs: Vec<String> = nodes.iter().map(|n| n.client.clone()).collect();
    if !single {
        let t = Instant::now();
        while connect(&addrs).is_none() {
            if t.elapsed() > Duration::from_secs(30) {
                eprintln!("no leader elected within 30 s");
                std::process::exit(2);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    let sh = Arc::new(Shared {
        holder: (0..=keys).map(|_| AtomicU64::new(0)).collect(),
        held_since: (0..=keys).map(|_| AtomicU64::new(0)).collect(),
        t0: Instant::now(),
        stalls: AtomicU64::new(0),
        max_token: (0..=keys).map(|_| AtomicU64::new(0)).collect(),
        top: AtomicU64::new(0),
        violations: AtomicU64::new(0),
        cycles: AtomicU64::new(0),
        reconnects: AtomicU64::new(0),
        stop: AtomicBool::new(false),
    });
    let threads: Vec<_> = (0..workers)
        .map(|i| {
            let (sh, addrs) = (sh.clone(), addrs.clone());
            std::thread::spawn(move || worker(&addrs, &sh, i, keys))
        })
        .collect();

    println!(
        "soak: {secs}s, {workers} workers, {keys} keys, kill every {kill_every}s, {}",
        if single {
            "single node".to_string()
        } else {
            format!(
                "{} nodes, snapshot every {snapshot_every}, down {down_secs}s",
                nodes.len()
            )
        }
    );
    println!(
        "{:>5} {:>9} {:>8} {:>9} {:>7} {:>6} {:>5} {:>7}",
        "t(s)", "cycles", "rss MB", "data KB", "owned", "queue", "kills", "reconn"
    );
    let (begin, interval) = (Instant::now(), Duration::from_millis(secs * 1000 / samples));
    let (mut next_kill, mut kills) = (Instant::now() + Duration::from_secs(kill_every), 0usize);
    let mut down: Option<(usize, Instant)> = None;
    // A cut in force: until when, and the cycle count at its start. Then the check that writes resume after it.
    let mut cut: Option<Instant> = None;
    let mut resume: Option<(Instant, u64)> = None;
    let (mut next_cut, mut cuts) = (
        Instant::now() + Duration::from_secs(partition_every.max(1) / 2 + 2),
        0usize,
    );
    let (mut rss, mut data): (Vec<u64>, Vec<u64>) = (Vec::new(), Vec::new());
    let mut next_sample = Instant::now() + interval;
    while begin.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_millis(50));
        if let Some((i, until)) = down {
            if Instant::now() >= until {
                nodes[i].spawn(&exe);
                down = None;
                next_kill = Instant::now() + Duration::from_secs(kill_every);
            }
        } else if let Some(until) = cut {
            if Instant::now() >= until {
                for n in &nodes {
                    set_cut(n, &[]);
                    set_slow(n, false);
                }
                cut = None;
                resume = Some((
                    Instant::now() + Duration::from_secs(15),
                    sh.cycles.load(Relaxed),
                ));
                next_kill = next_kill.max(Instant::now() + Duration::from_secs(1));
            }
        } else if partition_every > 0 && Instant::now() >= next_cut {
            let victim = cuts % nodes.len();
            let mode = (cuts / nodes.len()) % if slow_disks { 4 } else { 3 };
            let (vid, others): (usize, Vec<usize>) = (
                victim + 1,
                (1..=nodes.len()).filter(|i| *i != victim + 1).collect(),
            );
            if mode == 3 {
                set_slow(&nodes[victim], true); // its disk takes 150 ms per write
            }
            if mode != 2 && mode != 3 {
                set_cut(&nodes[victim], &others); // it cannot send
            }
            if mode != 1 && mode != 3 {
                for (i, n) in nodes.iter().enumerate() {
                    if i != victim {
                        set_cut(n, &[vid]); // it cannot hear
                    }
                }
            }
            cuts += 1;
            cut = Some(Instant::now() + Duration::from_secs(cut_secs));
            next_cut = Instant::now() + Duration::from_secs(partition_every);
        } else if kill_every > 0 && Instant::now() >= next_kill {
            let victim = kills % nodes.len();
            let before = sh.top.load(Relaxed);
            nodes[victim].kill();
            kills += 1;
            if single {
                for h in &sh.holder {
                    h.store(0, Relaxed); // whoever held a key at the kill is not an owner of the next life
                }
                for m in &sh.max_token {
                    m.store(0, Relaxed); // the snapshot may bring back an older owner with its older token
                }
                std::thread::sleep(Duration::from_millis(100));
                nodes[0].spawn(&exe);
                // A fresh grant must be above everything handed out before the kill, lost tail included.
                let probe = connect(&addrs)
                    .and_then(|mut c| {
                        c.req(json!({"op":"acquire","key":"soak/probe","actor":{"id":"probe","kind":"code"},"window_ms":100})).ok()
                    })
                    .and_then(|r| r["token"].as_u64());
                if probe.is_none_or(|t| t <= before) {
                    eprintln!("VIOLATION: first token after kill {kills} is {probe:?}, not above {before}");
                    sh.violations.fetch_add(1, Relaxed);
                }
                next_kill = Instant::now() + Duration::from_secs(kill_every);
            } else {
                down = Some((victim, Instant::now() + Duration::from_secs(down_secs)));
            }
        }
        if let Some((by, at)) = resume {
            if sh.cycles.load(Relaxed) > at + 20 {
                resume = None;
            } else if Instant::now() >= by {
                eprintln!("VIOLATION: no writes served 15 s after cut {cuts} ended");
                sh.violations.fetch_add(1, Relaxed);
                resume = None;
            }
        }
        if Instant::now() >= next_sample {
            next_sample += interval;
            let (mut owned, mut queue) = (0, 0);
            for n in &nodes {
                let m = metrics(&n.admin);
                owned = owned.max(m.get("dibs_owned_keys").copied().unwrap_or(0));
                queue = queue.max(m.get("dibs_queue_depth").copied().unwrap_or(0));
            }
            let r: u64 = nodes.iter().map(Node::rss_kb).sum();
            let d = nodes.iter().map(|n| dir_bytes(&n.data)).max().unwrap_or(0);
            if down.is_none() {
                // not while a node is down: its memory is gone and its disk is the stale one
                rss.push(r);
                data.push(d);
            }
            println!(
                "{:>5} {:>9} {:>8.1} {:>9} {:>7} {:>6} {:>5} {:>7}",
                begin.elapsed().as_secs(),
                sh.cycles.load(Relaxed),
                r as f64 / 1024.0,
                d / 1024,
                owned,
                queue,
                kills,
                sh.reconnects.load(Relaxed)
            );
        }
    }
    sh.stop.store(true, Relaxed);
    for t in threads {
        let _ = t.join();
    }
    for n in &nodes {
        set_cut(n, &[]);
    }
    for n in nodes.iter_mut() {
        if n.child.is_none() {
            n.spawn(&exe);
        }
    }
    // Leases are 2 s; a node that was down needs a moment to catch up. Every node must end up idle.
    let settle = Instant::now() + Duration::from_secs(15);
    let idle = loop {
        std::thread::sleep(Duration::from_millis(500));
        let state: Vec<(Option<u64>, Option<u64>)> = nodes
            .iter()
            .map(|n| {
                let m = metrics(&n.admin);
                (
                    m.get("dibs_owned_keys").copied(),
                    m.get("dibs_queue_depth").copied(),
                )
            })
            .collect();
        if state.iter().all(|s| *s == (Some(0), Some(0))) {
            break Ok(());
        }
        if Instant::now() > settle {
            break Err(format!("not idle after the load: {state:?}"));
        }
    };
    if !single {
        // The counter restarts with the process, so this counts installs since each node's last start.
        let installs: Vec<u64> = nodes
            .iter()
            .map(|n| {
                let m = metrics(&n.admin);
                m.get("dibs_raft_snapshots_installed_total")
                    .copied()
                    .unwrap_or(0)
            })
            .collect();
        println!("snapshots installed since each node's last start: {installs:?}");
    }
    for n in nodes.iter_mut() {
        n.kill();
    }
    let _ = std::fs::remove_dir_all(&root);

    let mut failed = Vec::new();
    let v = sh.violations.load(Relaxed);
    if v > 0 {
        failed.push(format!("{v} invariant violations"));
    }
    if let Err(e) = idle {
        failed.push(e);
    }
    let growth =
        |name: &str, s: &[u64], (num, den, slack): (u64, u64, u64), failed: &mut Vec<String>| {
            let n = s.len();
            if n >= 3 && s.iter().all(|x| *x > 0) {
                let avg = |s: &[u64]| s.iter().sum::<u64>() / s.len() as u64;
                let (mid, last) = (avg(&s[n / 3..2 * n / 3]), avg(&s[2 * n / 3..]));
                println!("{name}: middle third {mid} KB, last third {last} KB");
                if last > mid * num / den + slack {
                    failed.push(format!("{name} grew: {mid} KB -> {last} KB"));
                }
            }
        };
    growth("rss", &rss, (3, 2, 20 * 1024), &mut failed);
    if !single {
        let kb: Vec<u64> = data.iter().map(|b| b / 1024).collect();
        growth("data", &kb, (5, 4, 512), &mut failed);
    }
    println!(
        "done: {} cycles, {} kills, {} cuts, {} reconnects, {} violations, {} worker stalls",
        sh.cycles.load(Relaxed),
        kills,
        cuts,
        sh.reconnects.load(Relaxed),
        v,
        sh.stalls.load(Relaxed)
    );
    if failed.is_empty() {
        println!("soak passed");
    } else {
        for f in &failed {
            eprintln!("FAILED: {f}");
        }
        std::process::exit(1);
    }
}
