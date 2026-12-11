//! `acquire_many` (ADR 0014) over the wire: off by default, then all or nothing.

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
        .arg("--dev")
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
    fn new(s: &Server) -> Self {
        let w = TcpStream::connect(&s.addr).unwrap();
        w.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Client {
            r: BufReader::new(w.try_clone().unwrap()),
            w,
            n: 0,
        }
    }

    /// Send a request and read until the reply with its `id` (events in between are skipped).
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

    fn many(&mut self, who: &str, keys: &[&str]) -> Value {
        self.call(json!({"op": "acquire_many", "keys": keys,
            "actor": {"id": who, "kind": "autonomous"}, "window_ms": 60_000}))
    }
}

#[test]
fn acquire_many_is_off_unless_the_operator_turns_it_on() {
    let s = start(&[]);
    let mut c = Client::new(&s);
    let r = c.many("a", &["k/a"]);
    assert_eq!(r["result"], "error");
    assert_eq!(r["code"], "bad_request");
    assert!(r["message"]
        .as_str()
        .unwrap()
        .contains("--enable-acquire-many"));
    // Nothing was proposed or taken.
    let st = c.call(json!({"op": "status", "key": "k/a"}));
    assert!(st["record"].is_null());
}

#[test]
fn acquire_many_takes_all_or_nothing() {
    let s = start(&["--enable-acquire-many"]);
    let mut a = Client::new(&s);
    let mut b = Client::new(&s);

    let first = a.many("a", &["k/b", "k/a"]);
    assert_eq!(first["result"], "owners", "{first}");
    assert_eq!(first["owners"][0]["key"], "k/a");
    assert_eq!(first["owners"][1]["key"], "k/b");

    // b wants a set that includes one of a's keys: nothing of it is taken.
    let r = b.many("b", &["k/b", "k/c"]);
    assert_eq!(r["result"], "busy_many", "{r}");
    assert_eq!(r["blockers"].as_array().unwrap().len(), 1);
    assert_eq!(r["blockers"][0]["key"], "k/b");
    assert_eq!(r["blockers"][0]["owner"]["id"], "a");
    let st = b.call(json!({"op": "status", "key": "k/c"}));
    assert!(st["record"].is_null());

    // A retry by a gets the same tokens.
    let again = a.many("a", &["k/a", "k/b"]);
    for i in 0..2 {
        assert_eq!(again["owners"][i]["key"], first["owners"][i]["key"]);
        assert_eq!(again["owners"][i]["token"], first["owners"][i]["token"]);
    }
}

#[test]
fn acquire_many_refuses_an_empty_or_oversized_set() {
    let s = start(&["--enable-acquire-many"]);
    let mut c = Client::new(&s);
    let r = c.many("a", &[]);
    assert_eq!(r["code"], "bad_request", "{r}");
    let keys: Vec<String> = (0..33).map(|i| format!("k/{i}")).collect();
    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let r = c.many("a", &refs);
    assert_eq!(r["code"], "bad_request", "{r}");
}

#[test]
fn acquire_many_counts_against_the_subscription_limit() {
    let s = start(&["--enable-acquire-many", "--max-subscriptions", "3"]);
    let mut c = Client::new(&s);
    let r = c.many("a", &["k/a", "k/b", "k/c", "k/d"]);
    assert_eq!(r["code"], "too_many_subscriptions", "{r}");
    let st = c.call(json!({"op": "status", "key": "k/a"}));
    assert!(st["record"].is_null());
    assert_eq!(c.many("a", &["k/a", "k/b", "k/c"])["result"], "owners");
    // Keys already followed are free.
    assert_eq!(c.many("a", &["k/a", "k/b"])["result"], "owners");
}
