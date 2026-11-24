#![forbid(unsafe_code)]
//! Soak: mixed load against a single `dibsd --data` that is killed and restarted on a schedule.
//!
//! `dibs-soak <dibsd-path> [--secs 60] [--workers 16] [--keys 50] [--kill-every 5] [--samples 6]`
//!
//! Workers acquire, hold for a few milliseconds and release random keys (a quarter of them queue on one hot key and
//! wait for `granted`). Every `--kill-every` seconds the server is killed hard (no shutdown) and started again on the
//! same data directory and port. Checked while it runs: no two workers own a key at once, a key's tokens only rise within
//! one life, and the first grant after a restart is above every token issued before the kill (a restart may bring back
//! an older owner from the last snapshot; that is the documented single-node trade-off). Sampled each interval: the server's resident memory, the data directory, the snapshot file and
//! the owner/queue gauges. After the load stops (and the leases run out) nothing may be owned or queued, and resident
//! memory in the last third of the run must stay within 1.5x + 20 MB of the middle third. Exit 1 on any failure.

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
        let s = TcpStream::connect(addr)?;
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

    fn req(&mut self, mut v: Value) -> std::io::Result<Value> {
        let id = self.next;
        self.next += 1;
        v["id"] = json!(id);
        writeln!(self.w, "{v}")?;
        loop {
            let m = self.read()?;
            if m.get("id") == Some(&json!(id)) {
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

struct Shared {
    /// Token of the worker in the critical section of each key, 0 when none.
    holder: Vec<AtomicU64>,
    /// Highest token ever granted on each key.
    max_token: Vec<AtomicU64>,
    violations: AtomicU64,
    top: AtomicU64,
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

fn worker(addr: &str, sh: &Shared, i: usize, keys: usize) {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64 ^ ((i as u64 + 1) * 0x1000_0000_01B3);
    let hot = i & 3 == 0;
    let actor = json!({"id": format!("soak-{i}"), "kind": "code"});
    let mut conn: Option<Conn> = None;
    while !sh.stop.load(Relaxed) {
        let Some(c) = conn.as_mut() else {
            match Conn::open(addr) {
                Ok(c) => conn = Some(c),
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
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
        let mut held: Option<u64> = None;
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
            held = Some(token);
            if sh.holder[slot].swap(token, Relaxed) != 0 {
                eprintln!("VIOLATION: two owners of {key} (token {token})");
                sh.violations.fetch_add(1, Relaxed);
            }
            sh.top.fetch_max(token, Relaxed);
            let prev = sh.max_token[slot].fetch_max(token, Relaxed);
            if prev >= token {
                eprintln!("VIOLATION: token {token} on {key} after {prev}");
                sh.violations.fetch_add(1, Relaxed);
            }
            std::thread::sleep(Duration::from_millis(rng(&mut seed) % 4));
            let _ = sh.holder[slot].compare_exchange(token, 0, Relaxed, Relaxed);
            held = None;
            c.req(json!({"op":"release","key":key,"token":token}))?;
            sh.cycles.fetch_add(1, Relaxed);
            Ok(())
        };
        if cycle().is_err() {
            if let Some(t) = held {
                let _ = sh.holder[slot].compare_exchange(t, 0, Relaxed, Relaxed);
            }
            conn = None;
            sh.reconnects.fetch_add(1, Relaxed);
        }
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn start(exe: &str, addr: &str, admin: &str, data: &Path) -> Child {
    for _ in 0..100 {
        let mut child = Command::new(exe)
            .args([
                "--listen",
                addr,
                "--admin-listen",
                admin,
                "--snapshot-ms",
                "200",
                "--data",
            ])
            .arg(data)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| {
                eprintln!("cannot start {exe}: {e}");
                std::process::exit(2)
            });
        for _ in 0..40 {
            if let Ok(mut c) = Conn::open(addr) {
                if c.req(json!({"op":"ping"})).is_ok() {
                    return child;
                }
            }
            if child.try_wait().ok().flatten().is_some() {
                break; // exited (port still in use?): try again
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("dibsd did not start on {addr}");
    std::process::exit(2)
}

fn metrics(admin: &str) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    let Ok(mut s) = TcpStream::connect(admin) else {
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

fn main() {
    let mut args = std::env::args().skip(1);
    let exe = args.next().unwrap_or_else(|| {
        eprintln!("usage: dibs-soak <dibsd-path> [--secs N] [--workers N] [--keys N] [--kill-every N] [--samples N]");
        std::process::exit(2)
    });
    let (mut secs, mut workers, mut keys, mut kill_every, mut samples) =
        (60u64, 16usize, 50usize, 5u64, 6u64);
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
            _ => {
                eprintln!("unknown option {a}");
                std::process::exit(2)
            }
        }
    }
    let data: PathBuf = std::env::temp_dir().join(format!("dibs-soak-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    let addr = format!("127.0.0.1:{}", free_port());
    let admin = format!("127.0.0.1:{}", free_port());

    let sh = Arc::new(Shared {
        holder: (0..=keys).map(|_| AtomicU64::new(0)).collect(),
        max_token: (0..=keys).map(|_| AtomicU64::new(0)).collect(),
        violations: AtomicU64::new(0),
        top: AtomicU64::new(0),
        cycles: AtomicU64::new(0),
        reconnects: AtomicU64::new(0),
        stop: AtomicBool::new(false),
    });
    let mut server = start(&exe, &addr, &admin, &data);
    let threads: Vec<_> = (0..workers)
        .map(|i| {
            let (sh, addr) = (sh.clone(), addr.clone());
            std::thread::spawn(move || worker(&addr, &sh, i, keys))
        })
        .collect();

    println!(
        "soak: {secs}s, {workers} workers, {keys} keys, kill every {kill_every}s, data {}",
        data.display()
    );
    println!(
        "{:>5} {:>9} {:>8} {:>9} {:>9} {:>7} {:>6} {:>5}",
        "t(s)", "cycles", "rss MB", "data KB", "snap KB", "owned", "queue", "kills"
    );
    let (begin, interval) = (Instant::now(), Duration::from_millis(secs * 1000 / samples));
    let (mut next_kill, mut kills) = (Instant::now() + Duration::from_secs(kill_every), 0u32);
    let mut rss: Vec<u64> = Vec::new();
    let mut next_sample = Instant::now() + interval;
    while begin.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_millis(50));
        if kill_every > 0 && Instant::now() >= next_kill {
            let before = sh.top.load(Relaxed);
            let _ = server.kill();
            let _ = server.wait();
            for h in &sh.holder {
                h.store(0, Relaxed); // whoever held a key at the kill is not an owner of the next life
            }
            for m in &sh.max_token {
                m.store(0, Relaxed); // the snapshot may bring back an older owner (and its older token): the documented loss of the tail
            }
            std::thread::sleep(Duration::from_millis(100));
            server = start(&exe, &addr, &admin, &data);
            kills += 1;
            // A fresh grant must be above everything handed out before the kill, lost tail included.
            let probe = Conn::open(&addr)
                .and_then(|mut c| {
                    c.req(json!({"op":"acquire","key":"soak/probe","actor":{"id":"probe","kind":"code"},"window_ms":100}))
                })
                .ok()
                .and_then(|r| r["token"].as_u64());
            if probe.is_none_or(|t| t <= before) {
                eprintln!(
                    "VIOLATION: first token after kill {kills} is {probe:?}, not above {before}"
                );
                sh.violations.fetch_add(1, Relaxed);
            }
            next_kill = Instant::now() + Duration::from_secs(kill_every);
        }
        if Instant::now() >= next_sample {
            next_sample += interval;
            let m = metrics(&admin);
            let r = rss_kb(server.id());
            rss.push(r);
            let snap = std::fs::metadata(data.join("dibs.snapshot.json"))
                .map(|m| m.len())
                .unwrap_or(0);
            println!(
                "{:>5} {:>9} {:>8.1} {:>9} {:>9} {:>7} {:>6} {:>5}",
                begin.elapsed().as_secs(),
                sh.cycles.load(Relaxed),
                r as f64 / 1024.0,
                dir_bytes(&data) / 1024,
                snap / 1024,
                m.get("dibs_owned_keys").copied().unwrap_or(0),
                m.get("dibs_queue_depth").copied().unwrap_or(0),
                kills
            );
        }
    }
    sh.stop.store(true, Relaxed);
    for t in threads {
        let _ = t.join();
    }
    std::thread::sleep(Duration::from_millis(2500)); // leases are 2 s
    let m = metrics(&admin);
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_dir_all(&data);

    let mut failed = Vec::new();
    let v = sh.violations.load(Relaxed);
    if v > 0 {
        failed.push(format!("{v} invariant violations"));
    }
    let (owned, queued) = (
        m.get("dibs_owned_keys").copied(),
        m.get("dibs_queue_depth").copied(),
    );
    if owned != Some(0) || queued != Some(0) {
        failed.push(format!(
            "not idle after the load: owned {owned:?}, queued {queued:?}"
        ));
    }
    let n = rss.len();
    if n >= 3 && rss.iter().all(|r| *r > 0) {
        let avg = |s: &[u64]| s.iter().sum::<u64>() / s.len() as u64;
        let (mid, last) = (avg(&rss[n / 3..2 * n / 3]), avg(&rss[2 * n / 3..]));
        println!("rss: middle third {mid} KB, last third {last} KB");
        if last > mid + mid / 2 + 20 * 1024 {
            failed.push(format!("memory grew: {mid} KB -> {last} KB"));
        }
    }
    println!(
        "done: {} cycles, {} kills, {} reconnects, {} violations",
        sh.cycles.load(Relaxed),
        kills,
        sh.reconnects.load(Relaxed),
        v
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
