//! Resource guards and hostile input: a client can neither make the server buffer without bound nor take it down.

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
}

impl Client {
    fn new(s: &Server) -> Self {
        let w = TcpStream::connect(&s.addr).unwrap();
        w.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Client {
            r: BufReader::new(w.try_clone().unwrap()),
            w,
        }
    }

    fn send_raw(&mut self, bytes: &[u8]) {
        self.w.write_all(bytes).unwrap();
    }

    /// The next line as JSON, or `None` at end of stream (or a reset).
    fn next(&mut self) -> Option<Value> {
        let mut line = String::new();
        match self.r.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(
                serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON: {line:?} ({e})")),
            ),
        }
    }

    /// Send a request and read until the reply with its `id` (events in between are skipped).
    fn call(&mut self, req: Value) -> Value {
        let id = req["id"].clone();
        self.send_raw(format!("{req}\n").as_bytes());
        loop {
            let v = self.next().expect("connection closed before the reply");
            if v["id"] == id {
                return v;
            }
        }
    }
}

fn code(v: &Value) -> &str {
    v["code"].as_str().unwrap_or("")
}

#[test]
fn a_line_over_the_limit_is_refused_and_the_connection_closed() {
    let s = start(&["--max-line-bytes", "1000"]);
    let mut c = Client::new(&s);
    assert_eq!(c.call(json!({"id": 1, "op": "ping"}))["result"], "ok");
    // Never sends a newline: the server must stop at the limit, not buffer all of it.
    let big = vec![b'x'; 200_000];
    let _ = c.w.write_all(&big);
    let v = c.next().expect("an error before the close");
    assert_eq!(code(&v), "line_too_long");
    assert!(v["hint"].is_string());
    assert!(c.next().is_none(), "the connection should be closed");
    // Other connections are unaffected.
    let mut d = Client::new(&s);
    assert_eq!(d.call(json!({"id": 1, "op": "ping"}))["result"], "ok");
}

#[test]
fn a_line_exactly_at_the_limit_is_served() {
    let s = start(&["--max-line-bytes", "100"]);
    let mut c = Client::new(&s);
    let pad = " ".repeat(100 - r#"{"id":1,"op":"ping"}"#.len());
    c.send_raw(format!("{{\"id\":1,\"op\":\"ping\"{pad}}}\n").as_bytes());
    assert_eq!(c.next().unwrap()["result"], "ok");
}

#[test]
fn status_many_is_capped() {
    let s = start(&["--max-status-keys", "3"]);
    let mut c = Client::new(&s);
    let ok = c.call(json!({"id": 1, "op": "status_many", "keys": ["a", "b", "c"]}));
    assert_eq!(ok["result"], "status_many");
    let bad = c.call(json!({"id": 2, "op": "status_many", "keys": ["a", "b", "c", "d"]}));
    assert_eq!(code(&bad), "too_many_keys");
}

#[test]
fn a_connection_follows_a_limited_number_of_keys() {
    let s = start(&["--max-subscriptions", "2"]);
    let mut c = Client::new(&s);
    assert_eq!(
        c.call(json!({"id": 1, "op": "watch", "key": "a"}))["result"],
        "ok"
    );
    let hold = json!({"id": 2, "op": "acquire", "key": "b", "actor": {"id": "x", "kind": "code"}, "window_ms": 5000});
    assert_eq!(c.call(hold)["result"], "owner");
    let third = c.call(json!({"id": 3, "op": "watch", "key": "c"}));
    assert_eq!(code(&third), "too_many_subscriptions");
    let queued = json!({"id": 4, "op": "acquire", "key": "c", "actor": {"id": "x", "kind": "code"}, "window_ms": 5000});
    assert_eq!(code(&c.call(queued)), "too_many_subscriptions");
    // A key it already follows costs nothing more, and unwatching frees a place.
    assert_eq!(
        c.call(json!({"id": 5, "op": "watch", "key": "a"}))["result"],
        "ok"
    );
    assert_eq!(
        c.call(json!({"id": 6, "op": "unwatch", "key": "a"}))["result"],
        "ok"
    );
    assert_eq!(
        c.call(json!({"id": 7, "op": "watch", "key": "c"}))["result"],
        "ok"
    );
    // The limit is per connection.
    let mut d = Client::new(&s);
    assert_eq!(
        d.call(json!({"id": 1, "op": "watch", "key": "z"}))["result"],
        "ok"
    );
}

#[test]
fn a_silent_connection_is_closed_after_the_idle_timeout() {
    let s = start(&["--idle-timeout-ms", "300"]);
    let mut c = Client::new(&s);
    assert_eq!(c.call(json!({"id": 1, "op": "ping"}))["result"], "ok");
    std::thread::sleep(Duration::from_millis(900));
    assert!(c.next().is_none(), "an idle connection should be closed");
    // A connection that keeps talking stays open.
    let mut d = Client::new(&s);
    for i in 0..6 {
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(d.call(json!({"id": i, "op": "ping"}))["result"], "ok");
    }
}

/// splitmix64
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Replace one JSON value somewhere in `v` by something of a different type or an extreme number.
fn mutate_value(rng: &mut Rng, v: &mut Value) {
    const ODD: [&str; 12] = [
        "null",
        "true",
        "-1",
        "0",
        "18446744073709551615",
        "9223372036854775808",
        "1e308",
        "1.5",
        "\"\"",
        "[]",
        "{}",
        "[[[[[]]]]]",
    ];
    let slots = match v {
        Value::Object(m) => m.len(),
        Value::Array(a) => a.len(),
        _ => 0,
    };
    if slots == 0 || rng.below(4) == 0 {
        *v = serde_json::from_str(ODD[rng.below(ODD.len())]).unwrap();
        return;
    }
    match v {
        Value::Object(m) => {
            let k = m.keys().nth(rng.below(slots)).unwrap().clone();
            if rng.below(6) == 0 {
                m.remove(&k);
            } else {
                mutate_value(rng, m.get_mut(&k).unwrap());
            }
        }
        Value::Array(a) => {
            let i = rng.below(slots);
            mutate_value(rng, &mut a[i]);
        }
        _ => {}
    }
}

fn corpus() -> Vec<Value> {
    let actor = json!({"id": "a", "kind": "human"});
    vec![
        json!({"op": "ping"}),
        json!({"op": "acquire", "key": "k", "actor": actor, "window_ms": 1000, "class": "short", "urgency": "high", "wait": true, "intent": ["f"]}),
        json!({"op": "renew", "key": "k", "token": 1}),
        json!({"op": "release", "key": "k", "token": 1, "change": {"version": "v2", "fields": ["f"]}, "idempotency_key": "i"}),
        json!({"op": "leave", "key": "k", "token": 1}),
        json!({"op": "delegate", "key": "k", "token": 1, "to": 2}),
        json!({"op": "reprioritize", "key": "k", "token": 2, "urgency": "high", "actor": actor}),
        json!({"op": "observe", "key": "k", "actor": actor, "window_ms": 1000, "fields": ["f"]}),
        json!({"op": "set_policy", "prefix": "k", "policy": {"cutin_cap_ms": 10, "age_to_high_ms": 10}}),
        json!({"op": "status", "key": "k"}),
        json!({"op": "status_many", "keys": ["k", "j"]}),
        json!({"op": "outcome", "idempotency_key": "i"}),
        json!({"op": "watch", "key": "k", "since": 3}),
        json!({"op": "unwatch", "key": "k"}),
        json!({"op": "advance", "to": 5}),
        json!({"op": "tick"}),
    ]
}

/// Mutated requests, raw garbage and truncated lines: every line gets a JSON answer (or a clean close), and the
/// server still serves a new connection afterwards, so no request can panic it.
#[test]
fn hostile_input_never_takes_the_server_down() {
    let s = start(&["--max-line-bytes", "4096"]);
    let corpus = corpus();
    let mut rng = Rng(7);
    let mut c = Client::new(&s);
    // Holders to make renew, release and delegate reach real state.
    for (i, id) in ["a", "b", "c"].iter().enumerate() {
        let req = json!({"id": 100 + i, "op": "acquire", "key": "k",
            "actor": {"id": id, "kind": "human"}, "window_ms": 60000});
        c.call(req);
    }
    for n in 0..3000u64 {
        let mut bytes: Vec<u8> = match rng.below(10) {
            0 => (0..rng.below(64)).map(|_| rng.next() as u8).collect(),
            1 => {
                let mut b = corpus[rng.below(corpus.len())].to_string().into_bytes();
                b.truncate(rng.below(b.len() + 1));
                b
            }
            2 => {
                let mut b = corpus[rng.below(corpus.len())].to_string().into_bytes();
                let i = rng.below(b.len());
                b[i] = rng.next() as u8;
                b
            }
            _ => {
                let mut v = corpus[rng.below(corpus.len())].clone();
                for _ in 0..1 + rng.below(3) {
                    mutate_value(&mut rng, &mut v);
                }
                v.to_string().into_bytes()
            }
        };
        bytes.retain(|b| *b != b'\n');
        bytes.push(b'\n');
        c.send_raw(&bytes);
        // A marker request: everything before it has been answered once its reply arrives.
        let marker = format!("{{\"id\":\"m{n}\",\"op\":\"ping\"}}\n");
        c.send_raw(marker.as_bytes());
        loop {
            let Some(v) = c.next() else {
                // A line that crossed the limit or was refused closes the connection; carry on with a new one.
                c = Client::new(&s);
                break;
            };
            if v["id"] == json!(format!("m{n}")) {
                break;
            }
        }
    }
    let mut d = Client::new(&s);
    assert_eq!(d.call(json!({"id": 1, "op": "ping"}))["result"], "ok");
    // Not just alive: the engine still answers for the record it holds.
    let st = d.call(json!({"id": 2, "op": "status", "key": "k"}));
    assert_eq!(st["result"], "status");
}
