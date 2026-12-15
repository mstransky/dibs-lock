//! Offline reservations (ADR 0012): the capabilities in the auth file, the need for `--data`, survival of a restart,
//! and ending one with `break`.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Server {
    child: Child,
    addr: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const AUTH: &str = "ed-secret-0123456789ab ed doc/ +reserve\n\
    op-secret-0123456789ab op +break\n\
    bo-secret-0123456789ab bo doc/\n";

fn start(args: &[&str]) -> Server {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dibsd"))
        .args(args)
        .stdout(Stdio::piped())
        .spawn()
        .expect("start dibsd");
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let addr = line
        .trim()
        .strip_prefix("dibsd: listening on ")
        .unwrap_or_else(|| panic!("unexpected line {line:?}"))
        .to_string();
    std::mem::forget(out);
    Server { child, addr }
}

struct Client {
    r: BufReader<TcpStream>,
    w: TcpStream,
    n: u64,
}

impl Client {
    fn new(s: &Server, secret: Option<&str>) -> Self {
        let w = TcpStream::connect(&s.addr).unwrap();
        w.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut c = Client {
            r: BufReader::new(w.try_clone().unwrap()),
            w,
            n: 0,
        };
        if let Some(t) = secret {
            assert_eq!(c.call(json!({"op": "auth", "token": t}))["result"], "ok");
        }
        c
    }

    fn call(&mut self, mut req: Value) -> Value {
        self.n += 1;
        req["id"] = json!(self.n);
        writeln!(self.w, "{req}").unwrap();
        loop {
            let mut line = String::new();
            assert!(self.r.read_line(&mut line).unwrap() > 0, "closed");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == json!(self.n) {
                return v;
            }
        }
    }
}

fn acquire(key: &str, actor: &str) -> Value {
    json!({"op": "acquire", "key": key, "actor": {"id": actor, "kind": "human"}, "window_ms": 30000, "wait": false})
}

fn code(v: &Value) -> &str {
    v["code"].as_str().unwrap_or("")
}

fn dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dibs-reserve-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn a_server_without_data_refuses_to_reserve() {
    let s = start(&["--listen", "127.0.0.1:0"]);
    let mut c = Client::new(&s, None);
    let t = c.call(acquire("doc/1", "ed"))["token"].clone();
    let r = c.call(json!({"op": "reserve", "key": "doc/1", "token": t, "duration_ms": 60000}));
    assert_eq!(code(&r), "bad_request", "{r}");
    assert!(r["message"].as_str().unwrap().contains("--data"));
}

#[test]
fn capabilities_gate_reserve_extend_and_break() {
    let d = dir("caps");
    let auth = d.join("auth.txt");
    std::fs::write(&auth, AUTH).unwrap();
    let data = d.join("data");
    let s = start(&[
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
        "--auth-file",
        auth.to_str().unwrap(),
    ]);
    let (mut ed, mut bo, mut op) = (
        Client::new(&s, Some("ed-secret-0123456789ab")),
        Client::new(&s, Some("bo-secret-0123456789ab")),
        Client::new(&s, Some("op-secret-0123456789ab")),
    );
    let t = ed.call(acquire("doc/1", "ed"))["token"].clone();
    let bt = bo.call(acquire("doc/2", "bo"))["token"].clone();
    // No +reserve: refused, though it owns the token.
    let r = bo.call(json!({"op": "reserve", "key": "doc/2", "token": bt, "duration_ms": 60000}));
    assert_eq!(code(&r), "forbidden", "{r}");
    // +reserve: the lease becomes a reservation, extended later, never earlier.
    let r = ed.call(json!({"op": "reserve", "key": "doc/1", "token": t, "duration_ms": 600000}));
    assert_eq!(r["result"], "owner", "{r}");
    let first = r["expires_at"].as_u64().unwrap();
    let r = ed.call(json!({"op": "extend", "key": "doc/1", "token": t, "duration_ms": 1000}));
    assert_eq!(r["expires_at"].as_u64().unwrap(), first, "{r}");
    // Another client cannot extend someone else's token, and the key prefix still applies.
    let r = bo.call(json!({"op": "extend", "key": "doc/1", "token": t, "duration_ms": 1000}));
    assert_eq!(code(&r), "forbidden", "{r}");
    let r = ed.call(json!({"op": "reserve", "key": "other/1", "token": 1, "duration_ms": 1000}));
    assert_eq!(code(&r), "forbidden", "{r}");
    // A waiter queues behind it; break needs +break, then the waiter is promoted.
    let w = bo.call(
        json!({"op": "acquire", "key": "doc/1", "actor": {"id": "bo", "kind": "human"},
        "window_ms": 30000, "wait": true}),
    );
    assert_ne!(w["result"], "owner", "{w}");
    let r = ed.call(json!({"op": "break", "key": "doc/1"}));
    assert_eq!(code(&r), "forbidden", "{r}");
    // doc/2 is held by a plain lease; break ends that too (ADR 0013).
    let r = op.call(json!({"op": "break", "key": "doc/2"}));
    assert_eq!(r["result"], "ok", "{r}");
    let r = op.call(json!({"op": "break", "key": "doc/1"}));
    assert_eq!(r["result"], "ok", "{r}");
    let st = op.call(json!({"op": "status", "key": "doc/1"}));
    assert_eq!(st["record"]["owner"]["actor"]["id"], "bo", "{st}");
    // A break that names the owner it means ends only that hold: the retry of the break above names ed's old token.
    let r = op.call(json!({"op": "break_owner", "key": "doc/1", "token": t}));
    assert_eq!(code(&r), "unknown_token", "{r}");
    let st = op.call(json!({"op": "status", "key": "doc/1"}));
    assert_eq!(st["record"]["owner"]["actor"]["id"], "bo", "{st}");
    let r = op.call(json!({"op": "break_owner", "key": "doc/1", "token": w["token"]}));
    assert_eq!(r["result"], "ok", "{r}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_reservation_survives_a_restart_and_a_dropped_connection() {
    let d = dir("restart");
    let data = d.join("data");
    let args = [
        "--listen",
        "127.0.0.1:0",
        "--data",
        data.to_str().unwrap(),
        "--snapshot-ms",
        "50",
    ];
    let s = start(&args);
    let t;
    {
        let mut c = Client::new(&s, None);
        t = c.call(acquire("doc/1", "ed"))["token"].clone();
        let r =
            c.call(json!({"op": "reserve", "key": "doc/1", "token": t, "duration_ms": 3600000}));
        assert_eq!(r["result"], "owner", "{r}");
    } // the connection closes: a lease would go into grace, a reservation stays
    std::thread::sleep(Duration::from_millis(600));
    drop(s);
    let s = start(&args);
    let mut c = Client::new(&s, None);
    let st = c.call(json!({"op": "status", "key": "doc/1"}));
    assert_eq!(st["record"]["owner"]["token"], t, "{st}");
    assert!(st["record"]["owner"]["reservation"].is_object(), "{st}");
    // The holder comes back, extends, and releases.
    let r = c.call(json!({"op": "extend", "key": "doc/1", "token": t, "duration_ms": 7200000}));
    assert_eq!(r["result"], "owner", "{r}");
    let r = c.call(json!({"op": "release", "key": "doc/1", "token": t}));
    assert_eq!(r["result"], "ok", "{r}");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}
