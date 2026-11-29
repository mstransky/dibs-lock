//! Milestone 1 durability: state written to `--data` survives a `dibsd`
//! restart. Not a fixture, because fixtures run `--dev` (no data dir).

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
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

struct Node {
    child: Child,
    addr: String,
    _out: BufReader<std::process::ChildStdout>,
}

impl Node {
    fn start(data: &Path) -> Node {
        let mut child = Command::new(dibsd())
            .args(["--listen", "127.0.0.1:0", "--snapshot-ms", "50", "--data"])
            .arg(data)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start dibsd");
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let addr = line
            .trim()
            .strip_prefix("dibsd: listening on ")
            .expect("listening line")
            .to_owned();
        Node {
            child,
            addr,
            _out: out,
        }
    }

    fn call(&self, req: Value) -> Value {
        let mut s = TcpStream::connect(&self.addr).unwrap();
        writeln!(s, "{req}").unwrap();
        let mut line = String::new();
        BufReader::new(&s).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn owner_queue_and_outcome_survive_a_restart() {
    let dir = std::env::temp_dir().join(format!("dibs-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let actor = |id: &str| json!({"id": id, "kind": "human"});

    let first = Node::start(&dir);
    let a = first
        .call(json!({"id":1,"op":"acquire","key":"k","actor":actor("alice"),"window_ms":600000}));
    assert_eq!(a["result"], "owner");
    let b = first
        .call(json!({"id":2,"op":"acquire","key":"k","actor":actor("bob"),"window_ms":600000}));
    assert_eq!(b["result"], "queued");
    let done = first
        .call(json!({"id":3,"op":"acquire","key":"j","actor":actor("carol"),"window_ms":600000}));
    first.call(
        json!({"id":4,"op":"release","key":"j","token":done["token"],
                      "change":{"version":"v1","fields":["a"]},"idempotency_key":"w1"}),
    );

    // Wait for the periodic snapshot to land, then stop the server hard.
    let snap = dir.join("dibs.snapshot.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !snap.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(200));
    drop(first);

    let second = Node::start(&dir);
    let st = second.call(json!({"id":1,"op":"status","key":"k"}));
    assert_eq!(st["record"]["owner"]["token"], a["token"], "{st}");
    assert_eq!(st["record"]["owner"]["actor"]["id"], "alice");
    assert_eq!(st["queue"].as_array().unwrap().len(), 1, "{st}");
    let o = second.call(json!({"id":2,"op":"outcome","idempotency_key":"w1"}));
    assert_eq!(o["outcome"]["version"], "v1", "{o}");
    // Tokens keep increasing: a restart must not reuse a fencing token.
    let c =
        second.call(json!({"id":3,"op":"acquire","key":"m","actor":actor("dan"),"window_ms":1000}));
    assert!(c["token"].as_u64() > b["token"].as_u64(), "{c}");
    // ...and it jumps well past the snapshot, so tokens granted in the lost tail are never reissued.
    assert!(
        c["token"].as_u64().unwrap() > a["token"].as_u64().unwrap() + 100_000,
        "{c}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot that is empty, cut short or garbage stops dibsd (exit 2) instead of starting empty, which would restart
/// the fencing tokens at 1. Deleting the file is the operator's explicit way out, and then it starts.
#[test]
fn a_damaged_snapshot_stops_the_server_until_removed() {
    let dir = std::env::temp_dir().join(format!("dibs-badsnap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let actor = json!({"id": "alice", "kind": "human"});

    let first = Node::start(&dir);
    first.call(json!({"id":1,"op":"acquire","key":"k","actor":actor,"window_ms":600000}));
    let snap = dir.join("dibs.snapshot.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !snap.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(200));
    drop(first);
    let good = std::fs::read(&snap).unwrap();

    let damaged: [(&str, Vec<u8>); 4] = [
        ("empty", Vec::new()),
        ("garbage", b"not json at all \xff\xfe".to_vec()),
        ("cut in half", good[..good.len() / 2].to_vec()),
        ("wrong shape", b"{\"keys\": 7}".to_vec()),
    ];
    for (what, bytes) in damaged {
        std::fs::write(&snap, bytes).unwrap();
        let out = Command::new(dibsd())
            .args(["--listen", "127.0.0.1:0", "--data"])
            .arg(&dir)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{what}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("unreadable snapshot"), "{what}: {err}");
    }
    std::fs::remove_file(&snap).unwrap();
    let node = Node::start(&dir);
    let a = node.call(json!({"id":1,"op":"acquire","key":"k","actor":actor,"window_ms":1000}));
    assert_eq!(a["result"], "owner", "{a}");
    let _ = std::fs::remove_dir_all(&dir);
}
