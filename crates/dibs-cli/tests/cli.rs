//! End-to-end: the `dibs` binary against a real `dibsd --dev`.

use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const DIBS: &str = env!("CARGO_BIN_EXE_dibs");

/// `DIBSD_BIN` if set, else build `dibsd` into the test's own target directory.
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
    let profile_dir = Path::new(DIBS).parent().expect("profile dir");
    profile_dir.join(format!("dibsd{}", std::env::consts::EXE_SUFFIX))
}

struct Server {
    child: Child,
    addr: String,
    _out: BufReader<std::process::ChildStdout>,
}

impl Server {
    fn start() -> Server {
        Self::start_with(&["--dev"])
    }

    fn start_with(args: &[&str]) -> Server {
        let mut child = Command::new(dibsd())
            .args(args)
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
        Server {
            child,
            addr,
            _out: out,
        }
    }

    fn dibs(&self, args: &[&str]) -> (i32, String, String) {
        let o = Command::new(DIBS)
            .args(["--addr", &self.addr])
            .args(args)
            .output()
            .expect("run dibs");
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    }

    /// `dibs --json ...`, parsed.
    fn json(&self, args: &[&str]) -> Value {
        let mut a = vec!["--json"];
        a.extend_from_slice(args);
        let (code, out, err) = self.dibs(&a);
        assert_eq!(code, 0, "dibs {args:?} failed: {out} {err}");
        serde_json::from_str(out.lines().next().expect("one line")).expect("json")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn version_is_0_4_0() {
    let o = Command::new(DIBS).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "dibs 0.4.0");
}

#[test]
fn acquire_status_release_round_trip() {
    let s = Server::start();
    let a = s.json(&[
        "acquire", "title/42", "--actor", "alice", "--window", "60000",
    ]);
    assert_eq!(a["result"], "owner");
    let token = a["token"].as_u64().unwrap().to_string();

    let b = s.json(&["acquire", "title/42", "--actor", "bob", "--kind", "human"]);
    assert_eq!(b["result"], "queued");
    assert_eq!(b["position"], 1);

    let (code, out, _) = s.dibs(&["status", "title/42"]);
    assert_eq!(code, 0);
    assert!(out.contains("held by alice (code)"), "{out}");
    assert!(out.contains("1. bob token 2"), "{out}");

    let r = s.json(&[
        "release",
        "title/42",
        &token,
        "--version",
        "v2",
        "--fields",
        "name,price",
    ]);
    assert_eq!(r["result"], "ok");
    let st = s.json(&["status", "title/42"]);
    assert_eq!(st["record"]["version"], "v2");
    assert_eq!(st["record"]["owner"]["actor"]["id"], "bob");
}

#[test]
fn server_error_exits_1() {
    let s = Server::start();
    let (code, out, _) = s.dibs(&["renew", "k", "999"]);
    assert_eq!(code, 1);
    assert!(out.contains("error unknown_token"), "{out}");
    assert!(out.contains("hint: no live claim has this token"), "{out}");
    let (_, json, _) = s.dibs(&["--json", "renew", "k", "999"]);
    let v: Value = serde_json::from_str(json.trim()).unwrap();
    assert_eq!(v["doc"], "docs/protocol.md#errors");
    assert!(v["hint"].as_str().unwrap().contains("Acquire again"));
}

#[test]
fn unreachable_dibsd_fails_closed() {
    let o = Command::new(DIBS)
        .args(["--addr", "127.0.0.1:1", "ping"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&o.stderr).contains("cannot reach dibsd"));
}

#[test]
fn usage_errors_exit_2() {
    let o = Command::new(DIBS)
        .args(["renew", "k", "notanumber"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    let o = Command::new(DIBS)
        .args(["acquire", "k", "--hold"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn hold_waits_in_queue_then_runs_the_command() {
    let s = Server::start();
    let first = s.json(&["acquire", "k", "--actor", "alice", "--window", "60000"]);
    let token = first["token"].as_u64().unwrap().to_string();

    // bob holds `k` around a command (here: `dibs ping`), queued behind alice.
    let mut hold = Command::new(DIBS)
        .args([
            "--addr", &s.addr, "acquire", "k", "--actor", "bob", "--hold", "--",
        ])
        .args([DIBS, "--addr", &s.addr, "ping"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Wait until bob is queued.
    for _ in 0..100 {
        let st = s.json(&["status", "k"]);
        if st["queue"].as_array().is_some_and(|q| !q.is_empty()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(hold.try_wait().unwrap().is_none(), "must still be waiting");
    s.json(&["release", "k", &token]);

    let o = hold.wait_with_output().unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    // The command's own stdout (the ping reply) is clean; chatter is on stderr.
    assert!(
        String::from_utf8_lossy(&o.stdout).starts_with("ok"),
        "{:?}",
        o.stdout
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("granted"));
    // And the key is free again.
    assert_eq!(s.json(&["status", "k"])["record"], Value::Null);
}

#[test]
fn hold_exposes_the_fencing_token_and_releases_with_the_change() {
    let s = Server::start();
    let cmd = if cfg!(windows) {
        vec!["cmd", "/C", "exit 7"]
    } else {
        vec!["sh", "-c", "exit 7"]
    };
    let o = Command::new(DIBS)
        .args([
            "--addr",
            &s.addr,
            "acquire",
            "k",
            "--hold",
            "--version",
            "v9",
            "--",
        ])
        .args(&cmd)
        .output()
        .unwrap();
    // The command's exit code passes through, and a failed run reports no change.
    assert_eq!(o.status.code(), Some(7));
    assert_eq!(s.json(&["status", "k"])["record"], Value::Null);

    let ok = if cfg!(windows) {
        vec!["cmd", "/C", "exit 0"]
    } else {
        vec!["sh", "-c", "exit 0"]
    };
    let o = Command::new(DIBS)
        .args([
            "--addr",
            &s.addr,
            "acquire",
            "k",
            "--hold",
            "--version",
            "v9",
            "--fields",
            "a",
            "--idempotency-key",
            "idem-1",
            "--",
        ])
        .args(&ok)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    let out = s.json(&["outcome", "idem-1"]);
    assert_eq!(out["outcome"]["version"], "v9");
}

#[test]
fn wait_timeout_leaves_the_queue() {
    let s = Server::start();
    s.json(&["acquire", "k", "--actor", "alice", "--window", "60000"]);
    let (code, _, err) = s.dibs(&[
        "acquire",
        "k",
        "--actor",
        "bob",
        "--wait",
        "--wait-timeout",
        "300",
    ]);
    assert_eq!(code, 75, "{err}");
    let st = s.json(&["status", "k"]);
    assert!(st["queue"].as_array().unwrap().is_empty(), "left the queue");
}

#[test]
fn watch_streams_live_events() {
    let s = Server::start();
    let mut w = Command::new(DIBS)
        .args(["--addr", &s.addr, "watch", "title/42"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(w.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "watching title/42");
    let a = s.json(&["acquire", "title/42", "--actor", "alice"]);
    let token = a["token"].as_u64().unwrap().to_string();
    s.json(&["release", "title/42", &token, "--version", "v1"]);
    let mut seen = Vec::new();
    while seen.len() < 2 {
        let l = lines.next().unwrap().unwrap();
        seen.push(l);
    }
    let _ = w.kill();
    let _ = w.wait();
    assert!(
        seen.iter().any(|l| l.contains("ended title/42")),
        "{seen:?}"
    );
    assert!(
        seen.iter().any(|l| l.contains("changed title/42")),
        "{seen:?}"
    );
}

#[test]
fn watch_since_replays_missed_changes() {
    let s = Server::start();
    for v in ["v1", "v2", "v3"] {
        let a = s.json(&["acquire", "k", "--actor", "alice"]);
        let t = a["token"].as_u64().unwrap().to_string();
        s.json(&["release", "k", &t, "--version", v]);
    }
    let mut w = Command::new(DIBS)
        .args(["--addr", &s.addr, "--json", "watch", "k", "--since", "0"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(w.stdout.take().unwrap()).lines();
    let mut versions = Vec::new();
    while versions.len() < 3 {
        let v: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        if v["event"] == "changed" {
            versions.push(v["change"]["version"].as_str().unwrap().to_owned());
        }
    }
    let _ = w.kill();
    let _ = w.wait();
    assert_eq!(versions, ["v1", "v2", "v3"]);
}

#[test]
fn observe_shows_presence_to_status() {
    let s = Server::start();
    let mut o = Command::new(DIBS)
        .args([
            "--addr", &s.addr, "observe", "k", "--actor", "carol", "--kind", "human",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(o.stdout.take().unwrap()).lines();
    assert!(lines.next().unwrap().unwrap().starts_with("viewer"));
    let (_, out, _) = s.dibs(&["status", "k"]);
    assert!(out.contains("viewing: carol (human)"), "{out}");
    let _ = o.kill();
    let _ = o.wait();
}

#[test]
fn dev_starts_a_throwaway_server() {
    let mut d = Command::new(DIBS)
        .arg("dev")
        .env("DIBSD_BIN", dibsd())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(d.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let addr = line
        .trim()
        .strip_prefix("dibsd: listening on ")
        .expect(&line)
        .to_owned();
    let o = Command::new(DIBS)
        .args(["--addr", &addr, "ping"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    // Killing `dibs` alone would orphan the `dibsd` it started: kill the tree.
    let pid = d.id().to_string();
    if cfg!(windows) {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid])
            .output();
    } else {
        let _ = Command::new("pkill").args(["-P", &pid]).output();
        let _ = d.kill();
    }
    let _ = d.wait();
}

#[test]
fn no_wait_reports_busy_and_leaves_no_waiter() {
    let s = Server::start();
    let a = s.json(&["acquire", "k", "--actor", "alice", "--no-wait"]);
    assert_eq!(a["result"], "owner");

    let (code, out, _) = s.dibs(&["acquire", "k", "--actor", "bob", "--no-wait"]);
    assert_eq!(code, 4, "busy exits 4: {out}");
    assert!(out.starts_with("busy "), "{out}");
    let (code, out, _) = s.dibs(&["--json", "acquire", "k", "--actor", "bob", "--no-wait"]);
    assert_eq!(code, 4);
    let b: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(b["result"], "busy");
    assert_eq!(b["owner"]["id"], "alice");
    assert_eq!(b["queue_depth"], 0);

    let st = s.json(&["status", "k"]);
    assert_eq!(st["record"]["queue"].as_array().unwrap().len(), 0);

    let (code, _, err) = s.dibs(&["acquire", "k", "--no-wait", "--wait"]);
    assert_eq!(code, 2, "{err}");
}

#[test]
fn reserve_extend_status_and_break() {
    let dir = std::env::temp_dir().join(format!("dibs-cli-reserve-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let s = Server::start_with(&["--listen", "127.0.0.1:0", "--data", dir.to_str().unwrap()]);
    let a = s.json(&["acquire", "doc/7", "--actor", "ed", "--kind", "human"]);
    let token = a["token"].as_u64().unwrap().to_string();
    let b = s.json(&["acquire", "doc/7", "--actor", "bo", "--kind", "human"]);
    assert_eq!(b["result"], "queued");

    let (code, _, err) = s.dibs(&["reserve", "doc/7", &token]);
    assert_eq!(code, 2, "{err}");
    let r = s.json(&["reserve", "doc/7", &token, "--duration-ms", "3600000"]);
    assert_eq!(r["result"], "owner");
    let end = r["expires_at"].as_u64().unwrap();
    let r = s.json(&["extend", "doc/7", &token, "--duration-ms", "10"]);
    assert_eq!(
        r["expires_at"].as_u64().unwrap(),
        end,
        "extend never shortens"
    );

    let (code, out, _) = s.dibs(&["status", "doc/7"]);
    assert_eq!(code, 0);
    assert!(out.contains("reserved for offline editing"), "{out}");
    assert!(out.contains("1. bo"), "{out}");

    assert_eq!(s.json(&["break", "doc/7"])["result"], "ok");
    let (_, out, _) = s.dibs(&["status", "doc/7"]);
    assert!(out.contains("held by bo"), "{out}");
    // A plain lease can be broken too (ADR 0013).
    assert_eq!(s.json(&["break", "doc/7"])["result"], "ok");
    let (code, _, _) = s.dibs(&["break", "doc/7"]);
    assert_eq!(code, 1, "nobody holds the key any more");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn request_decline_requests_and_break_then() {
    let s = Server::start_with(&["--listen", "127.0.0.1:0", "--dev", "--request-gap-ms", "0"]);
    let a = s.json(&["acquire", "doc/9", "--actor", "ed", "--kind", "human"]);
    let at = a["token"].as_u64().unwrap().to_string();
    let b = s.json(&["acquire", "doc/9", "--actor", "bo", "--kind", "human"]);
    let bt = b["token"].as_u64().unwrap().to_string();
    let c = s.json(&["acquire", "doc/9", "--actor", "cy", "--kind", "human"]);
    let ct = c["token"].as_u64().unwrap().to_string();

    let r = s.json(&[
        "request",
        "doc/9",
        &ct,
        "--actor",
        "cy",
        "--kind",
        "human",
        "--reason",
        "release deadline",
        "--need-ms",
        "600000",
    ]);
    assert_eq!(r["result"], "ok", "{r}");
    let (_, out, _) = s.dibs(&["status", "doc/9"]);
    assert!(
        out.contains("asks for a turn: by cy, \"release deadline\", needs 600000 ms"),
        "{out}"
    );
    let (code, out, _) = s.dibs(&["requests", "--prefix", "doc/"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("doc/9: waiter cy") && out.contains("held by ed"),
        "{out}"
    );

    let r = s.json(&[
        "decline",
        "doc/9",
        &at,
        "--to",
        &ct,
        "--note",
        "after lunch",
    ]);
    assert_eq!(r["result"], "ok", "{r}");
    let (_, out, _) = s.dibs(&["requests"]);
    assert!(out.contains("no open requests"), "{out}");

    // break --then serves the named waiter, not the first in line.
    assert_eq!(s.json(&["break", "doc/9", "--then", &ct])["result"], "ok");
    let (_, out, _) = s.dibs(&["status", "doc/9"]);
    assert!(out.contains("held by cy"), "{out}");
    assert!(out.contains("1. bo") && out.contains(&bt), "{out}");
}
