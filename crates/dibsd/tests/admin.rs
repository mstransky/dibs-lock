//! The admin listener: `/metrics` follows the queue, `/healthz` and
//! `/readyz` answer, `/debug/keys` lists owners and waiters, and nothing can
//! be written through it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};

struct Server {
    child: Child,
    client: String,
    admin: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start() -> Server {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dibsd"))
        .args(["--dev", "--admin-listen", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("start dibsd");
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut addr = |prefix: &str| {
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        line.trim()
            .strip_prefix(prefix)
            .unwrap_or_else(|| panic!("unexpected line {line:?}"))
            .to_string()
    };
    let client = addr("dibsd: listening on ");
    let admin = addr("dibsd: admin listening on ");
    // Keep the pipe open so the server never gets a broken stdout.
    std::mem::forget(out);
    Server {
        child,
        client,
        admin,
    }
}

fn http(addr: &str, method: &str, path: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    write!(s, "{method} {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).unwrap();
    let status = text.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = text.split_once("\r\n\r\n").map_or("", |x| x.1).to_string();
    (status, body)
}

fn sample(metrics: &str, name: &str) -> u64 {
    metrics
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
        .unwrap_or_else(|| panic!("no {name} in\n{metrics}"))
        .parse()
        .unwrap()
}

struct Client {
    r: BufReader<TcpStream>,
    w: TcpStream,
}

impl Client {
    fn new(addr: &str) -> Client {
        let w = TcpStream::connect(addr).unwrap();
        Client {
            r: BufReader::new(w.try_clone().unwrap()),
            w,
        }
    }

    fn call(&mut self, req: &str) -> serde_json::Value {
        writeln!(self.w, "{req}").unwrap();
        loop {
            let mut line = String::new();
            self.r.read_line(&mut line).unwrap();
            let v: serde_json::Value = serde_json::from_str(&line).unwrap();
            if v.get("event").is_none() {
                return v;
            }
        }
    }
}

fn acquire(id: u32, who: &str) -> String {
    format!(
        r#"{{"id":{id},"op":"acquire","key":"k","actor":{{"id":"{who}","kind":"human"}},"window_ms":600000}}"#
    )
}

#[test]
fn metrics_follow_the_queue() {
    let s = start();
    assert_eq!(http(&s.admin, "GET", "/healthz"), (200, "ok\n".into()));
    assert_eq!(http(&s.admin, "GET", "/readyz").0, 200);
    assert_eq!(http(&s.admin, "GET", "/nope").0, 404);
    assert_eq!(http(&s.admin, "POST", "/metrics").0, 405);

    let (_, m) = http(&s.admin, "GET", "/metrics");
    assert_eq!(sample(&m, "dibs_queue_depth"), 0);
    assert_eq!(sample(&m, "dibs_active_keys"), 0);

    let mut a = Client::new(&s.client);
    let mut b = Client::new(&s.client);
    let mut c = Client::new(&s.client);
    let ra = a.call(&acquire(1, "alice"));
    assert_eq!(ra["result"], "owner");
    assert_eq!(b.call(&acquire(1, "bob"))["result"], "queued");
    assert_eq!(c.call(&acquire(1, "carol"))["result"], "queued");

    let (_, m) = http(&s.admin, "GET", "/metrics");
    assert_eq!(sample(&m, "dibs_queue_depth"), 2);
    assert_eq!(sample(&m, "dibs_queue_depth_max"), 2);
    assert_eq!(sample(&m, "dibs_owned_keys"), 1);
    assert_eq!(sample(&m, "dibs_cutin_spent_ms_max"), 0);
    assert_eq!(sample(&m, "dibs_cutin_budget_spent_keys"), 0);
    assert_eq!(sample(&m, "dibs_connections"), 3);

    let (code, keys) = http(&s.admin, "GET", "/debug/keys");
    assert_eq!(code, 200);
    let keys: serde_json::Value = serde_json::from_str(&keys).unwrap();
    assert_eq!(keys["keys"][0]["key"], "k");
    assert_eq!(keys["keys"][0]["owner"]["actor"], "alice");
    assert_eq!(keys["keys"][0]["waiting"].as_array().unwrap().len(), 2);

    // A request for a turn and an administrator break show up as counters (ADR 0013).
    let bt = b_token(&mut b);
    let r = b.call(&format!(
        r#"{{"id":9,"op":"request_turn","key":"k","token":{bt},"actor":{{"id":"bob","kind":"human"}}}}"#
    ));
    assert_eq!(r["result"], "ok");
    let (_, m) = http(&s.admin, "GET", "/metrics");
    assert_eq!(sample(&m, "dibs_turn_requests_total"), 1);
    assert_eq!(sample(&m, "dibs_turn_declines_total"), 0);

    // Releasing promotes the waiters one by one: the depth falls.
    let t = ra["token"].as_u64().unwrap();
    let r = a.call(&format!(
        r#"{{"id":2,"op":"release","key":"k","token":{t}}}"#
    ));
    assert_eq!(r["result"], "ok");
    let (_, m) = http(&s.admin, "GET", "/metrics");
    assert_eq!(sample(&m, "dibs_queue_depth"), 1);
    assert_eq!(sample(&m, "dibs_grants_total"), 1);
    assert!(
        m.contains("dibs_claims_ended_total{reason=\"released\"} 1"),
        "{m}"
    );
}

fn b_token(b: &mut Client) -> u64 {
    // Bob queued with id 1 above; ask the server for his queue entry through status.
    let r = b.call(r#"{"id":8,"op":"status","key":"k"}"#);
    r["queue"][0]["token"].as_u64().unwrap()
}

fn free_addr() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().to_string()
}

/// One node of a three-node cluster, alone: it can never elect a leader, so
/// `/readyz` says 503 and the Raft gauges say so too, while `/healthz` stays up.
#[test]
fn readyz_fails_without_a_leader() {
    let dir = std::env::temp_dir().join(format!("dibs-admin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let peers = (1..=3)
        .map(|i| format!("{i}={}@{}", free_addr(), free_addr()))
        .collect::<Vec<_>>()
        .join(",");
    let mut child = Command::new(env!("CARGO_BIN_EXE_dibsd"))
        .args(["--node-id", "1", "--peers", &peers, "--data"])
        .arg(&dir)
        .args(["--admin-listen", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("start dibsd");
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    line.clear();
    out.read_line(&mut line).unwrap();
    let admin = line
        .trim()
        .strip_prefix("dibsd: admin listening on ")
        .unwrap()
        .to_string();
    let s = Server {
        child,
        client: String::new(),
        admin,
    };
    assert_eq!(http(&s.admin, "GET", "/healthz").0, 200);
    assert_eq!(http(&s.admin, "GET", "/readyz").0, 503);
    let (_, m) = http(&s.admin, "GET", "/metrics");
    assert_eq!(sample(&m, "dibs_raft_has_leader"), 0);
    assert_eq!(sample(&m, "dibs_raft_is_leader"), 0);
    // the snapshot gauges exist from the start: no snapshot yet, nothing applied
    assert_eq!(sample(&m, "dibs_raft_snapshot_index"), 0);
    assert_eq!(sample(&m, "dibs_raft_entries_since_snapshot"), 0);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--audit-log` records grants, the waiter's promotion with who it was, and an
/// expiry, one JSON object per line.
#[test]
fn audit_log_records_grants_and_expiries() {
    let path = std::env::temp_dir().join(format!("dibs-audit-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut child = Command::new(env!("CARGO_BIN_EXE_dibsd"))
        .args(["--dev", "--manual-clock", "--audit-log"])
        .arg(&path)
        .stdout(Stdio::piped())
        .spawn()
        .expect("start dibsd");
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let client = line
        .trim()
        .strip_prefix("dibsd: listening on ")
        .unwrap()
        .to_string();
    let _s = Server {
        child,
        client: client.clone(),
        admin: String::new(),
    };
    let mut a = Client::new(&client);
    let mut b = Client::new(&client);
    let acq = |id: u32, who: &str, window: u64| {
        format!(
            r#"{{"id":{id},"op":"acquire","key":"k","actor":{{"id":"{who}","kind":"human"}},"window_ms":{window}}}"#
        )
    };
    assert_eq!(a.call(&acq(1, "alice", 1000))["result"], "owner");
    assert_eq!(b.call(&acq(1, "bob", 1000))["result"], "queued");
    // Alice never renews: she expires, bob is promoted, and later skipped.
    a.call(r#"{"id":2,"op":"advance","to":1500}"#);
    b.call(r#"{"id":2,"op":"advance","to":5000}"#);

    let text = std::fs::read_to_string(&path).unwrap();
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|_| panic!("not json: {l}")))
        .collect();
    let find = |event: &str, actor: &str| {
        rows.iter()
            .find(|r| r["event"] == event && r["actor"] == actor)
            .unwrap_or_else(|| panic!("no {event} for {actor} in\n{text}"))
    };
    assert_eq!(find("granted", "alice")["why"], "immediate");
    assert_eq!(find("ended", "alice")["reason"], "expired");
    assert_eq!(find("granted", "bob")["why"], "fifo");
    assert_eq!(find("granted", "bob")["delegated"], false);
    assert!(rows.iter().all(|r| r["ts"].is_u64() && r["key"] == "k"));
    let _ = std::fs::remove_file(&path);
}

/// A node with a data directory reports when it last snapshotted, how long that
/// took, and how late its ticker runs.
#[test]
fn metrics_report_snapshots_and_tick_lag() {
    let dir = std::env::temp_dir().join(format!("dibs-admin-snap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut child = Command::new(env!("CARGO_BIN_EXE_dibsd"))
        .args(["--listen", "127.0.0.1:0", "--snapshot-ms", "50", "--data"])
        .arg(&dir)
        .args(["--admin-listen", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("start dibsd");
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let client = line
        .trim()
        .strip_prefix("dibsd: listening on ")
        .unwrap()
        .to_string();
    line.clear();
    out.read_line(&mut line).unwrap();
    let admin = line
        .trim()
        .strip_prefix("dibsd: admin listening on ")
        .unwrap()
        .to_string();
    let s = Server {
        child,
        client: client.clone(),
        admin,
    };
    let (_, m) = http(&s.admin, "GET", "/metrics");
    assert!(!m.contains("dibs_snapshot_age_seconds"), "no snapshot yet");
    assert_eq!(sample(&m, "dibs_snapshot_failures_total"), 0);

    // A change marks the state dirty; the next snapshot tick writes it.
    let mut a = Client::new(&client);
    assert_eq!(a.call(&acquire(1, "alice"))["result"], "owner");
    let start = std::time::Instant::now();
    let m = loop {
        let (_, m) = http(&s.admin, "GET", "/metrics");
        if m.contains("dibs_snapshot_age_seconds") {
            break m;
        }
        assert!(start.elapsed().as_secs() < 10, "no snapshot:\n{m}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert!(sample(&m, "dibs_snapshot_age_seconds") < 5);
    sample(&m, "dibs_snapshot_duration_ms");
    sample(&m, "dibs_tick_lag_ms");
    assert!(sample(&m, "dibs_tick_lag_max_ms") >= sample(&m, "dibs_tick_lag_ms"));
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot write that fails (here: the temporary file cannot be created) is counted, leaves the last good
/// snapshot as it was, and does not stop the server; the next write that can succeed does.
#[test]
fn a_failed_snapshot_write_is_counted_and_keeps_the_old_snapshot() {
    let dir = std::env::temp_dir().join(format!("dibs-admin-snapfail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut child = Command::new(env!("CARGO_BIN_EXE_dibsd"))
        .args(["--listen", "127.0.0.1:0", "--snapshot-ms", "50", "--data"])
        .arg(&dir)
        .args(["--admin-listen", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("start dibsd");
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let client = line
        .trim()
        .strip_prefix("dibsd: listening on ")
        .unwrap()
        .to_string();
    line.clear();
    out.read_line(&mut line).unwrap();
    let admin = line
        .trim()
        .strip_prefix("dibsd: admin listening on ")
        .unwrap()
        .to_string();
    let s = Server {
        child,
        client: client.clone(),
        admin,
    };
    let wait = |what: &str, ok: &dyn Fn(&str) -> bool| {
        let start = std::time::Instant::now();
        loop {
            let (_, m) = http(&s.admin, "GET", "/metrics");
            if ok(&m) {
                return m;
            }
            assert!(start.elapsed().as_secs() < 10, "{what}:\n{m}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };

    let mut a = Client::new(&client);
    assert_eq!(a.call(&acquire(1, "alice"))["result"], "owner");
    wait("no first snapshot", &|m| {
        m.contains("dibs_snapshot_age_seconds")
    });
    let good = std::fs::read(dir.join("dibs.snapshot.json")).unwrap();

    // A directory where the temporary file goes: creating it fails, as a full or read-only disk would.
    std::fs::create_dir(dir.join("dibs.snapshot.json.tmp")).unwrap();
    assert_eq!(a.call(&acquire(2, "bob"))["result"], "queued");
    wait("no failure counted", &|m| {
        sample(m, "dibs_snapshot_failures_total") >= 1
    });
    assert_eq!(std::fs::read(dir.join("dibs.snapshot.json")).unwrap(), good);
    assert_eq!(http(&s.admin, "GET", "/healthz").0, 200);
    assert_eq!(
        a.call(&acquire(3, "carol"))["result"],
        "queued",
        "still serving"
    );

    // The disk is fine again: the pending change is written.
    std::fs::remove_dir(dir.join("dibs.snapshot.json.tmp")).unwrap();
    let start = std::time::Instant::now();
    while std::fs::read(dir.join("dibs.snapshot.json")).unwrap() == good {
        assert!(
            start.elapsed().as_secs() < 10,
            "no snapshot after the disk healed"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}
