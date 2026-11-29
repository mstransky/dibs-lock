#![forbid(unsafe_code)]
//! Latency and throughput baselines for `dibsd` over real TCP.
//!
//! `dibs-bench <dibsd-path> [--clients 1,20,200] [--secs 2] [--json FILE]` starts a `dibsd --dev` on a free
//! loopback port, runs each scenario for each client count and prints a table. `--addr HOST:PORT` benchmarks a
//! server that is already running instead (then `<dibsd-path>` is not needed). `--cluster 3 [--no-flush]` starts
//! three nodes and benchmarks the leader (a write is then a Raft entry). `--check BASELINE.json [--tolerance 0.2]`
//! compares the run with a file written by `--json` and exits 1 when ops/s fell, or p50 rose, by more than the
//! tolerance. `--core N[,N...]` skips the network and times the engine alone with N held keys: one tick, the
//! `clone` that the snapshot task makes under the hub lock, the serialization and a tick that ends every lease.
//! `--open-rate N` runs open loop instead: N requests a second in total over `--clients` connections, on a fixed
//! schedule, with latency measured from the due time (`ping`, and acquire -> release on each connection's own key).
//! `--server-arg ARG` passes an argument to every `dibsd` started (repeatable).
//!
//! Scenarios:
//! - `ping`: the round trip of the smallest request, the floor for everything else.
//! - `many-keys`: every client cycles acquire -> release on its own key (no contention).
//! - `hot-key`: every client cycles on one key. A queued client waits for its `granted` event, acknowledges it
//!   with `renew` (rule 5) and releases. `grant wait` is acquire sent -> granted received, queueing included.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

struct Conn {
    r: BufReader<TcpStream>,
    w: TcpStream,
    next: u64,
    /// Events that arrived while waiting for something else (the cost of being subscribed to a busy key).
    events: u64,
}

impl Conn {
    fn open(addr: &str) -> std::io::Result<Conn> {
        let s = TcpStream::connect(addr)?;
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(Duration::from_secs(30)))?;
        Ok(Conn {
            r: BufReader::new(s.try_clone()?),
            w: s,
            next: 1,
            events: 0,
        })
    }

    fn send(&mut self, mut v: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        v["id"] = json!(id);
        let mut line = v.to_string();
        line.push('\n');
        self.w.write_all(line.as_bytes()).expect("write");
        id
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        let n = self.r.read_line(&mut line).expect("read");
        assert!(n > 0, "server closed the connection");
        serde_json::from_str(&line).expect("json")
    }

    /// Send and wait for the reply with the same id; events on the way are skipped.
    fn req(&mut self, v: Value) -> Value {
        let id = self.send(v);
        loop {
            let m = self.read();
            if m.get("id") == Some(&json!(id)) {
                return m;
            }
            self.events += 1;
        }
    }

    fn wait_granted(&mut self, token: u64) {
        loop {
            let m = self.read();
            if m["event"] == "granted" && m["token"] == json!(token) {
                return;
            }
            self.events += 1;
        }
    }
}

#[derive(Default)]
struct Samples(BTreeMap<&'static str, Vec<u64>>);

impl Samples {
    fn add(&mut self, op: &'static str, since: Instant) {
        self.0
            .entry(op)
            .or_default()
            .push(since.elapsed().as_micros() as u64);
    }
    fn merge(&mut self, other: Samples) {
        for (k, mut v) in other.0 {
            self.0.entry(k).or_default().append(&mut v);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    Ping,
    ManyKeys,
    HotKey,
}

impl Scenario {
    fn name(self) -> &'static str {
        match self {
            Scenario::Ping => "ping",
            Scenario::ManyKeys => "many-keys",
            Scenario::HotKey => "hot-key",
        }
    }
}

fn actor(i: usize) -> Value {
    json!({"id": format!("bench-{i}"), "kind": "code"})
}

fn worker(
    addr: &str,
    sc: Scenario,
    i: usize,
    run_for: Duration,
    start: &Barrier,
) -> (Samples, u64, u64) {
    let mut c = Conn::open(addr).expect("connect");
    let mut s = Samples::default();
    let mut errors = 0u64;
    let key = match sc {
        Scenario::HotKey => "bench/hot".to_string(),
        _ => format!("bench/{i}"),
    };
    start.wait();
    let end = Instant::now() + run_for;
    while Instant::now() < end {
        match sc {
            Scenario::Ping => {
                let t = Instant::now();
                c.req(json!({"op": "ping"}));
                s.add("ping", t);
            }
            Scenario::ManyKeys | Scenario::HotKey => {
                let t0 = Instant::now();
                let r = c.req(
                    json!({"op": "acquire", "key": key, "actor": actor(i), "window_ms": 10_000}),
                );
                s.add("acquire reply", t0);
                let token = match r["result"].as_str() {
                    Some("owner") => r["token"].as_u64().unwrap(),
                    Some("queued") => {
                        let token = r["token"].as_u64().unwrap();
                        c.wait_granted(token);
                        s.add("grant wait", t0);
                        let t = Instant::now();
                        c.req(json!({"op": "renew", "key": key, "token": token}));
                        s.add("renew (ack)", t);
                        token
                    }
                    _ => {
                        errors += 1;
                        continue;
                    }
                };
                let t = Instant::now();
                let r = c.req(json!({"op": "release", "key": key, "token": token}));
                s.add("release", t);
                if r["result"] != "ok" {
                    errors += 1;
                }
            }
        }
    }
    (s, errors, c.events)
}

fn pct(sorted: &[u64], p: f64) -> u64 {
    let i = ((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1;
    sorted[i]
}

struct Row {
    scenario: &'static str,
    clients: usize,
    op: &'static str,
    count: usize,
    per_sec: f64,
    p50: u64,
    p99: u64,
    p999: u64,
    max: u64,
}

fn run(addr: &str, sc: Scenario, clients: usize, secs: f64) -> (Vec<Row>, u64, f64) {
    let barrier = Arc::new(Barrier::new(clients + 1));
    let run_for = Duration::from_secs_f64(secs);
    let handles: Vec<_> = (0..clients)
        .map(|i| {
            let (addr, b) = (addr.to_string(), barrier.clone());
            std::thread::spawn(move || worker(&addr, sc, i, run_for, &b))
        })
        .collect();
    barrier.wait();
    let t = Instant::now();
    let mut all = Samples::default();
    let (mut errors, mut events) = (0, 0);
    for h in handles {
        let (s, e, ev) = h.join().expect("worker");
        all.merge(s);
        errors += e;
        events += ev;
    }
    let cycles = all.0.get("release").map_or(0, |v| v.len()).max(1);
    let wall = t.elapsed().as_secs_f64();
    let rows = all
        .0
        .into_iter()
        .map(|(op, mut v)| {
            v.sort_unstable();
            Row {
                scenario: sc.name(),
                clients,
                op,
                count: v.len(),
                per_sec: v.len() as f64 / wall,
                p50: pct(&v, 0.50),
                p99: pct(&v, 0.99),
                p999: pct(&v, 0.999),
                max: *v.last().unwrap(),
            }
        })
        .collect();
    (rows, errors, events as f64 / cycles as f64)
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .unwrap()
        .port()
}

fn start_server(exe: &str, extra: &[String]) -> (Child, String) {
    let addr = format!("127.0.0.1:{}", free_port());
    let child = Command::new(exe)
        .args(["--dev", "--listen", &addr])
        .args(extra)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|e| {
            eprintln!("cannot start {exe}: {e}");
            std::process::exit(2)
        });
    for _ in 0..100 {
        if let Ok(mut c) = Conn::open(&addr) {
            c.req(json!({"op": "ping"}));
            return (child, addr);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("{exe} did not start listening on {addr}");
    std::process::exit(2)
}

/// Three nodes on loopback; returns the children, the leader's client address and the data directory.
fn start_cluster(exe: &str, no_flush: bool, extra: &[String]) -> (Vec<Child>, String, PathBuf) {
    let held: Vec<TcpListener> = (0..6)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("bind"))
        .collect();
    let ports: Vec<u16> = held
        .iter()
        .map(|l| l.local_addr().unwrap().port())
        .collect();
    drop(held);
    let nodes: Vec<(String, String)> = (0..3)
        .map(|i| {
            (
                format!("127.0.0.1:{}", ports[2 * i]),
                format!("127.0.0.1:{}", ports[2 * i + 1]),
            )
        })
        .collect();
    let peers = nodes
        .iter()
        .enumerate()
        .map(|(i, (p, c))| format!("{}={p}@{c}", i + 1))
        .collect::<Vec<_>>()
        .join(",");
    let dir = std::env::temp_dir().join(format!("dibs-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let children: Vec<Child> = (0..3)
        .map(|i| {
            let mut cmd = Command::new(exe);
            cmd.args([
                "--node-id",
                &(i + 1).to_string(),
                "--peers",
                &peers,
                "--data",
            ])
            .arg(dir.join(format!("n{}", i + 1)))
            .args(["--listen", &nodes[i].1])
            .args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
            if no_flush {
                cmd.arg("--no-flush");
            }
            cmd.spawn().unwrap_or_else(|e| {
                eprintln!("cannot start {exe}: {e}");
                std::process::exit(2)
            })
        })
        .collect();
    for _ in 0..300 {
        for (_, client) in &nodes {
            if let Ok(mut c) = Conn::open(client) {
                if c.req(json!({"op": "ping"}))["role"] == "leader" {
                    return (children, client.clone(), dir);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("no leader elected within 30 s");
    std::process::exit(2)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// How long the engine blocks the server on its own, as the number of held keys grows. A tick and the clone
/// that starts a snapshot both run under the hub lock, so each is a pause for every client.
fn core_pauses(sizes: &[usize]) {
    use dibs_core::{Actor, ActorKind, Command as C, Config, Engine, Urgency, WorkClass};
    println!(
        "{:>10} {:>12} {:>12} {:>12} {:>12} {:>14} {:>12}   (milliseconds)",
        "keys", "tick p50", "tick max", "clone", "serialize", "snapshot MB", "tick+expire"
    );
    for &n in sizes {
        let mut e = Engine::new(Config::default());
        let who = |i: usize| Actor {
            id: format!("actor-{i}"),
            kind: ActorKind::Human,
            principal: None,
        };
        let acquire = |key: String, i: usize| C::Acquire {
            key,
            actor: who(i),
            class: WorkClass::Long,
            urgency: Urgency::Normal,
            window_ms: 600_000,
            intent: None,
            wait: true,
        };
        for i in 0..n {
            e.apply(acquire(format!("rec/{i}"), i), 0);
            if i % 10 == 0 {
                for w in 0..2 {
                    e.apply(acquire(format!("rec/{i}"), n + i * 2 + w), 0);
                }
            }
        }
        // The first tick after a load scans every record once; then 2 s of ticks, one of which sweeps.
        let s0 = Instant::now();
        e.apply(C::Tick, 1);
        let first = ms(s0.elapsed());
        let mut ticks: Vec<f64> = (1..=40u64)
            .map(|t| {
                let s = Instant::now();
                e.apply(C::Tick, t * 50);
                ms(s.elapsed())
            })
            .collect();
        ticks.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let clone = (0..3)
            .map(|_| {
                let s = Instant::now();
                let c = e.clone();
                let d = s.elapsed();
                drop(c);
                d
            })
            .min()
            .unwrap();
        let s = Instant::now();
        let bytes = serde_json::to_vec(&e).expect("serialize");
        let ser = s.elapsed();
        let s = Instant::now();
        let (_, ev) = e.apply(C::Tick, 700_000);
        let expire = s.elapsed();
        println!(
            "{:>10} {:>12.3} {:>12.3} {:>12.1} {:>12.1} {:>14.1} {:>12.1}   (first tick {:.1}; {} events in the last tick)",
            n,
            ticks[ticks.len() / 2],
            ticks[ticks.len() - 1],
            ms(clone),
            ms(ser),
            bytes.len() as f64 / 1e6,
            ms(expire),
            first,
            ev.len()
        );
    }
}

/// Rows that got worse than the baseline by more than `tol` (a fraction): ops/s lower or p50 higher.
fn regressions(rows: &[Row], baseline: &[Value], tol: f64) -> Vec<String> {
    let mut bad = Vec::new();
    for r in rows {
        let Some(b) = baseline
            .iter()
            .find(|b| b["scenario"] == r.scenario && b["clients"] == r.clients && b["op"] == r.op)
        else {
            continue;
        };
        let (bps, bp50) = (
            b["per_sec"].as_f64().unwrap_or(0.0),
            b["p50_us"].as_f64().unwrap_or(0.0),
        );
        if bps > 0.0 && r.per_sec < bps * (1.0 - tol) {
            bad.push(format!(
                "{} x{} {}: {:.0} ops/s, baseline {bps:.0}",
                r.scenario, r.clients, r.op, r.per_sec
            ));
        }
        if bp50 > 0.0 && r.p50 as f64 > bp50 * (1.0 + tol) {
            bad.push(format!(
                "{} x{} {}: p50 {} us, baseline {bp50:.0} us",
                r.scenario, r.clients, r.op, r.p50
            ));
        }
    }
    bad
}

/// Open loop: requests leave on a fixed schedule whether or not earlier ones were answered, and latency is measured
/// from the moment a request was *due*, so a slow server shows up as latency instead of as fewer requests (the closed
/// loops above slow down with the server and hide that). Each connection has a sender on its own clock and a reader.
/// `Ping` sends pings; `ManyKeys` sends `acquire` on the connection's own key on schedule, and the reader answers each
/// grant with a `release`, whose reply ends one cycle.
fn open_loop(addr: &str, sc: Scenario, conns: usize, rate: f64, secs: f64) -> OpenRow {
    use std::collections::HashMap;
    use std::sync::Mutex;
    let per_conn = rate / conns as f64;
    let gap = Duration::from_secs_f64(1.0 / per_conn);
    let run_for = Duration::from_secs_f64(secs);
    let barrier = Arc::new(Barrier::new(conns + 1));
    let handles: Vec<_> = (0..conns)
        .map(|i| {
            let (addr, barrier) = (addr.to_string(), barrier.clone());
            std::thread::spawn(move || {
                let s = TcpStream::connect(&addr).expect("connect");
                s.set_nodelay(true).expect("nodelay");
                s.set_read_timeout(Some(Duration::from_secs(3))).expect("timeout");
                let mut reader = BufReader::new(s.try_clone().expect("clone"));
                let writer = Arc::new(Mutex::new((s, 1u64)));
                // id -> (due time, is a release)
                let pending: Arc<Mutex<HashMap<u64, (Instant, bool)>>> = Arc::default();
                let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let (w2, p2, d2) = (writer.clone(), pending.clone(), done.clone());
                let key = format!("bench/{i}");
                let reader_key = key.clone();
                let rd = std::thread::spawn(move || {
                    let mut lat = Vec::new();
                    let mut errors = 0u64;
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) => break,
                            Ok(_) => {}
                            Err(_) => {
                                if d2.load(Relaxed) && p2.lock().unwrap().is_empty() {
                                    break;
                                }
                                if d2.load(Relaxed) {
                                    break; // outstanding replies never came
                                }
                                continue;
                            }
                        }
                        let v: Value = serde_json::from_str(&line).expect("json");
                        let Some(id) = v.get("id").and_then(Value::as_u64) else {
                            continue; // an event
                        };
                        let Some((due, release)) = p2.lock().unwrap().remove(&id) else {
                            continue;
                        };
                        match (sc, release) {
                            (Scenario::ManyKeys, false) => {
                                if v["result"] != "owner" {
                                    errors += 1;
                                    continue;
                                }
                                let token = v["token"].as_u64().unwrap_or(0);
                                let mut w = w2.lock().unwrap();
                                let id = w.1;
                                w.1 += 1;
                                p2.lock().unwrap().insert(id, (due, true));
                                let m = json!({"op": "release", "key": reader_key, "token": token, "id": id});
                                let _ = w.0.write_all(format!("{m}
").as_bytes());
                            }
                            _ => {
                                if v["result"] == "ok" || sc == Scenario::Ping {
                                    lat.push(due.elapsed().as_micros() as u64);
                                } else {
                                    errors += 1;
                                }
                            }
                        }
                    }
                    (lat, errors)
                });
                barrier.wait();
                let t0 = Instant::now();
                let (mut sent, mut behind) = (0u64, Duration::ZERO);
                loop {
                    let due = t0 + gap.mul_f64(sent as f64);
                    if due >= t0 + run_for {
                        break;
                    }
                    let now = Instant::now();
                    if due > now {
                        let wait = due - now;
                        if wait > Duration::from_millis(2) {
                            std::thread::sleep(wait - Duration::from_millis(1));
                        }
                        while Instant::now() < due {
                            std::hint::spin_loop();
                        }
                    } else {
                        behind = behind.max(now - due);
                    }
                    let mut w = writer.lock().unwrap();
                    let id = w.1;
                    w.1 += 1;
                    pending.lock().unwrap().insert(id, (due, false));
                    let m = match sc {
                        Scenario::Ping => json!({"op": "ping", "id": id}),
                        _ => json!({"op": "acquire", "key": key, "actor": actor(i), "window_ms": 10_000, "id": id}),
                    };
                    let _ = w.0.write_all(format!("{m}
").as_bytes());
                    sent += 1;
                }
                done.store(true, Relaxed);
                let (lat, errors) = rd.join().expect("reader");
                (lat, errors, sent, behind)
            })
        })
        .collect();
    barrier.wait();
    let (mut lat, mut errors, mut sent, mut behind) = (Vec::new(), 0, 0, Duration::ZERO);
    for h in handles {
        let (l, e, s, b) = h.join().expect("connection");
        lat.extend(l);
        errors += e;
        sent += s;
        behind = behind.max(b);
    }
    lat.sort_unstable();
    let done = lat.len();
    let pick = |p: f64| if lat.is_empty() { 0 } else { pct(&lat, p) };
    OpenRow {
        scenario: sc.name(),
        conns,
        target: rate,
        sent: sent as f64 / secs,
        done,
        errors,
        p50: pick(0.50),
        p99: pick(0.99),
        p999: pick(0.999),
        max: lat.last().copied().unwrap_or(0),
        behind_ms: behind.as_secs_f64() * 1000.0,
    }
}

struct OpenRow {
    scenario: &'static str,
    conns: usize,
    target: f64,
    sent: f64,
    done: usize,
    errors: u64,
    p50: u64,
    p99: u64,
    p999: u64,
    max: u64,
    behind_ms: f64,
}

fn main() {
    let mut exe = None;
    let (mut clients, mut secs, mut json_out, mut addr) =
        (vec![1usize, 20, 200], 2.0f64, None, None);
    let (mut cluster, mut no_flush, mut check, mut tol) = (false, false, None, 0.2f64);
    let mut open_rate: Option<f64> = None;
    let mut server_args: Vec<String> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--clients" => {
                clients = args
                    .next()
                    .unwrap_or_default()
                    .split(',')
                    .filter_map(|n| n.parse().ok())
                    .collect()
            }
            "--secs" => secs = args.next().and_then(|n| n.parse().ok()).unwrap_or(2.0),
            "--json" => json_out = args.next(),
            "--addr" => addr = args.next(),
            "--core" => {
                let sizes: Vec<usize> = args
                    .next()
                    .unwrap_or_default()
                    .split(',')
                    .filter_map(|n| n.parse().ok())
                    .collect();
                core_pauses(&sizes);
                return;
            }
            "--cluster" => cluster = args.next().as_deref() == Some("3"),
            "--no-flush" => no_flush = true,
            "--open-rate" => open_rate = args.next().and_then(|n| n.parse().ok()),
            "--check" => check = args.next(),
            "--tolerance" => tol = args.next().and_then(|n| n.parse().ok()).unwrap_or(0.2),
            "--server-arg" => server_args.extend(args.next()),
            _ => exe = Some(a),
        }
    }
    let mut child = Vec::new();
    let mut data_dir = None;
    let addr = match (addr, exe) {
        (Some(a), _) => a,
        (None, Some(e)) if cluster => {
            let (c, a, d) = start_cluster(&e, no_flush, &server_args);
            child = c;
            data_dir = Some(d);
            a
        }
        (None, Some(e)) => {
            let (c, a) = start_server(&e, &server_args);
            child.push(c);
            a
        }
        _ => {
            eprintln!("usage: dibs-bench <dibsd-path> [--clients 1,20,200] [--secs 2] [--json FILE]\n       dibs-bench --addr HOST:PORT [...]");
            std::process::exit(2)
        }
    };

    if let Some(rate) = open_rate {
        println!(
            "{:<10} {:>6} {:>9} {:>9} {:>9} {:>6} {:>8} {:>8} {:>8} {:>9} {:>9}   (open loop; latency from the due time, in microseconds)",
            "scenario", "conns", "target/s", "sent/s", "done", "errors", "p50", "p99", "p999", "max", "behind ms"
        );
        for sc in [Scenario::Ping, Scenario::ManyKeys] {
            for &n in &clients {
                let x = open_loop(&addr, sc, n, rate, secs);
                println!(
                    "{:<10} {:>6} {:>9.0} {:>9.0} {:>9} {:>6} {:>8} {:>8} {:>8} {:>9} {:>9.1}",
                    x.scenario,
                    x.conns,
                    x.target,
                    x.sent,
                    x.done,
                    x.errors,
                    x.p50,
                    x.p99,
                    x.p999,
                    x.max,
                    x.behind_ms
                );
            }
        }
        for mut c in child {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(d) = data_dir {
            let _ = std::fs::remove_dir_all(d);
        }
        return;
    }
    println!(
        "{:<10} {:>7}  {:<14} {:>9} {:>10} {:>8} {:>8} {:>8} {:>9}   (latencies in microseconds)",
        "scenario", "clients", "op", "count", "ops/s", "p50", "p99", "p999", "max"
    );
    let mut rows = Vec::new();
    let mut errors = 0;
    for sc in [Scenario::Ping, Scenario::ManyKeys, Scenario::HotKey] {
        for &n in &clients {
            let (r, e, ev) = run(&addr, sc, n, secs);
            errors += e;
            if sc != Scenario::Ping {
                println!(
                    "{:<10} {:>7}  events received per cycle, across all clients: {ev:.1}",
                    sc.name(),
                    n
                );
            }
            for x in &r {
                println!(
                    "{:<10} {:>7}  {:<14} {:>9} {:>10.0} {:>8} {:>8} {:>8} {:>9}",
                    x.scenario, x.clients, x.op, x.count, x.per_sec, x.p50, x.p99, x.p999, x.max
                );
            }
            rows.extend(r);
        }
    }
    for mut c in child {
        let _ = c.kill();
        let _ = c.wait();
    }
    if let Some(d) = data_dir {
        let _ = std::fs::remove_dir_all(d);
    }
    if let Some(p) = json_out {
        let v: Vec<Value> = rows
            .iter()
            .map(|x| {
                json!({"scenario": x.scenario, "clients": x.clients, "op": x.op, "count": x.count,
                       "per_sec": x.per_sec.round(), "p50_us": x.p50, "p99_us": x.p99, "p999_us": x.p999, "max_us": x.max})
            })
            .collect();
        std::fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).expect("write json");
    }
    if let Some(p) = check {
        let text = std::fs::read_to_string(&p).unwrap_or_else(|e| {
            eprintln!("cannot read {p}: {e}");
            std::process::exit(2)
        });
        let base: Vec<Value> = serde_json::from_str(&text).unwrap_or_else(|e| {
            eprintln!("{p} is not a --json file: {e}");
            std::process::exit(2)
        });
        let bad = regressions(&rows, &base, tol);
        for b in &bad {
            eprintln!("REGRESSION {b}");
        }
        if !bad.is_empty() {
            std::process::exit(1);
        }
        println!("no regression beyond {:.0}% against {p}", tol * 100.0);
    }
    if errors > 0 {
        eprintln!("{errors} request(s) were refused; the numbers above are not a clean run");
        std::process::exit(1);
    }
}
