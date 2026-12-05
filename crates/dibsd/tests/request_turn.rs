//! Request for turn (ADR 0013): asking, declining, the administrator list and `break` with `then`, over the wire.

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
    let d = std::env::temp_dir().join(format!("dibs-turn-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

const AUTH2: &str = "ed-secret-0123456789ab ed doc/
    bo-secret-0123456789ab bo doc/
    op-secret-0123456789ab op +break
";

fn actor(id: &str) -> Value {
    json!({"id": id, "kind": "human"})
}

#[test]
fn ask_decline_list_and_break_with_then() {
    let d = dir("flow");
    let auth = d.join("auth.txt");
    std::fs::write(&auth, AUTH2).unwrap();
    let audit = d.join("audit.log");
    let s = start(&[
        "--listen",
        "127.0.0.1:0",
        "--auth-file",
        auth.to_str().unwrap(),
        "--audit-log",
        audit.to_str().unwrap(),
        "--request-gap-ms",
        "0",
    ]);
    let (mut ed, mut bo, mut op) = (
        Client::new(&s, Some("ed-secret-0123456789ab")),
        Client::new(&s, Some("bo-secret-0123456789ab")),
        Client::new(&s, Some("op-secret-0123456789ab")),
    );
    let et = ed.call(acquire("doc/1", "ed"))["token"].clone();
    let w = bo.call(
        json!({"op": "acquire", "key": "doc/1", "actor": actor("bo"),
        "window_ms": 30000, "wait": true}),
    );
    let bt = w["token"].clone();

    // Asking: the queue shows the request to anyone who can see the key.
    let r = bo.call(json!({"op": "request_turn", "key": "doc/1", "token": bt,
        "actor": actor("bo"), "reason": "release deadline", "need_ms": 600000}));
    assert_eq!(r["result"], "ok", "{r}");
    let st = ed.call(json!({"op": "status", "key": "doc/1"}));
    assert_eq!(
        st["queue"][0]["request"]["reason"], "release deadline",
        "{st}"
    );

    // Nobody may ask in another actor's name.
    let r = bo.call(json!({"op": "request_turn", "key": "doc/1", "token": bt,
        "actor": actor("ed"), "reason": "x"}));
    assert_eq!(code(&r), "forbidden", "{r}");

    // Only the owner, and only with its own token, may decline.
    let r = bo.call(json!({"op": "decline_turn", "key": "doc/1", "token": et, "to": bt}));
    assert_eq!(code(&r), "forbidden", "{r}");
    let r = ed.call(
        json!({"op": "decline_turn", "key": "doc/1", "token": et, "to": bt,
        "note": "after lunch"}),
    );
    assert_eq!(r["result"], "ok", "{r}");
    let st = ed.call(json!({"op": "status", "key": "doc/1"}));
    assert!(st["queue"][0].get("request").is_none(), "{st}");

    // The administrator list needs +break and scopes by prefix.
    bo.call(json!({"op": "request_turn", "key": "doc/1", "token": bt, "actor": actor("bo")}));
    let r = bo.call(json!({"op": "requests"}));
    assert_eq!(code(&r), "forbidden", "{r}");
    let r = op.call(json!({"op": "requests", "prefix": "doc/"}));
    assert_eq!(r["result"], "requests", "{r}");
    assert_eq!(r["requests"][0]["waiter"], "bo", "{r}");
    assert_eq!(r["requests"][0]["owner"], "ed", "{r}");

    // break with then: the named waiter goes next, and the audit names the administrator.
    let r = bo.call(json!({"op": "break", "key": "doc/1", "then": bt}));
    assert_eq!(code(&r), "forbidden", "{r}");
    let r = op.call(json!({"op": "break", "key": "doc/1", "then": bt, "by": "someone-else"}));
    assert_eq!(r["result"], "ok", "{r}");
    let st = op.call(json!({"op": "status", "key": "doc/1"}));
    assert_eq!(st["record"]["owner"]["actor"]["id"], "bo", "{st}");
    let r = ed.call(json!({"op": "renew", "key": "doc/1", "token": et}));
    assert_eq!(code(&r), "unknown_token", "{r}");
    std::thread::sleep(Duration::from_millis(200));
    let log = std::fs::read_to_string(&audit).unwrap();
    assert!(log.contains("\"event\":\"turn_requested\""), "{log}");
    assert!(log.contains("\"event\":\"turn_declined\""), "{log}");
    assert!(
        log.contains("\"event\":\"broken\"") && log.contains("\"by\":\"op\""),
        "{log}"
    );
    assert!(!log.contains("someone-else"), "{log}");
    let _ = std::fs::remove_dir_all(&d);
}
