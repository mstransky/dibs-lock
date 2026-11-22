//! Latency and throughput baselines for `dibsd` over real TCP.
//!
//! `dibs-bench <dibsd-path> [--clients 1,20,200] [--secs 2] [--json FILE]` starts a `dibsd --dev` on a free
//! loopback port, runs each scenario for each client count and prints a table. `--addr HOST:PORT` benchmarks a
//! server that is already running instead (then `<dibsd-path>` is not needed).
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
use std::process::{Child, Command, Stdio};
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

fn main() {
    let mut exe = None;
    let (mut clients, mut secs, mut json_out, mut addr) =
        (vec![1usize, 20, 200], 2.0f64, None, None);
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
            _ => exe = Some(a),
        }
    }
    let mut child = None;
    let addr = match (addr, exe) {
        (Some(a), _) => a,
        (None, Some(e)) => {
            let (c, a) = start_server(&e, &[]);
            child = Some(c);
            a
        }
        _ => {
            eprintln!("usage: dibs-bench <dibsd-path> [--clients 1,20,200] [--secs 2] [--json FILE]\n       dibs-bench --addr HOST:PORT [...]");
            std::process::exit(2)
        }
    };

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
    if let Some(mut c) = child {
        let _ = c.kill();
        let _ = c.wait();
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
    if errors > 0 {
        eprintln!("{errors} request(s) were refused; the numbers above are not a clean run");
        std::process::exit(1);
    }
}
