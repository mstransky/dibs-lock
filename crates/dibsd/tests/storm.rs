//! Reconnect storm: every client drops at once (a failover, a network blip) and comes back together. The server must
//! stay responsive, forget the dead connections quickly and give each client its claim back.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Server {
    child: Child,
    addr: String,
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
        .args([
            "--dev",
            "--admin-listen",
            "127.0.0.1:0",
            "--max-connections",
            "100000",
            "--max-queue",
            "100000",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("start dibsd");
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut l = String::new();
    out.read_line(&mut l).unwrap();
    let addr = l
        .trim()
        .strip_prefix("dibsd: listening on ")
        .unwrap()
        .to_string();
    l.clear();
    out.read_line(&mut l).unwrap();
    let admin = l
        .trim()
        .strip_prefix("dibsd: admin listening on ")
        .unwrap()
        .to_string();
    std::mem::forget(out);
    Server { child, addr, admin }
}

struct Client {
    r: BufReader<TcpStream>,
    w: TcpStream,
}

impl Client {
    fn new(addr: &str) -> Self {
        let w = TcpStream::connect(addr).unwrap();
        w.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        Client {
            r: BufReader::new(w.try_clone().unwrap()),
            w,
        }
    }

    fn call(&mut self, req: Value) -> Value {
        let id = req["id"].clone();
        self.w.write_all(format!("{req}\n").as_bytes()).unwrap();
        loop {
            let mut line = String::new();
            self.r.read_line(&mut line).expect("reply");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    }
}

fn connections(admin: &str) -> u64 {
    let mut s = TcpStream::connect(admin).unwrap();
    s.write_all(b"GET /metrics HTTP/1.0\r\n\r\n").unwrap();
    let mut body = String::new();
    std::io::Read::read_to_string(&mut s, &mut body).unwrap();
    body.lines()
        .find_map(|l| l.strip_prefix("dibs_connections "))
        .and_then(|v| v.trim().parse().ok())
        .expect("dibs_connections")
}

fn acquire(c: &mut Client, key: &str, who: &str) -> Value {
    c.call(json!({"id": 1, "op": "acquire", "key": key, "actor": {"id": who, "kind": "code"}, "window_ms": 600000}))
}

#[test]
fn a_reconnect_storm_is_forgotten_fast_and_every_claim_comes_back() {
    let n: usize = std::env::var("STORM_CLIENTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1500);
    let s = start();
    let mut first: Vec<Client> = (0..n).map(|_| Client::new(&s.addr)).collect();
    let mut tokens = vec![];
    for (i, c) in first.iter_mut().enumerate() {
        let r = acquire(c, &format!("doc/{i}"), &format!("a{i}"));
        assert_eq!(r["result"], "owner", "{r}");
        tokens.push(r["token"].clone());
        // Everyone also waits on one hot key, so the waiters' bookkeeping is large too.
        if i == 0 {
            assert_eq!(acquire(c, "hot", "a0")["result"], "owner");
        } else {
            let r = acquire(c, "hot", &format!("a{i}"));
            assert_eq!(r["result"], "queued", "{r}");
        }
    }
    assert_eq!(connections(&s.admin), n as u64);

    // Every connection goes at once.
    let t = Instant::now();
    drop(first);
    let mut probe = Client::new(&s.addr);
    assert_eq!(probe.call(json!({"id": 1, "op": "ping"}))["result"], "ok");
    let first_answer = t.elapsed();
    while connections(&s.admin) > 1 {
        assert!(
            t.elapsed() < Duration::from_secs(30),
            "the dead connections were not forgotten"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let forgotten = t.elapsed();
    eprintln!("storm of {n}: first ping answered after {first_answer:?}, all forgotten after {forgotten:?}");
    assert!(
        forgotten < Duration::from_secs(10),
        "forgetting {n} connections took {forgotten:?}"
    );

    // They all come back and take their claims up again (the same actor gets its token back).
    let t = Instant::now();
    let mut second: Vec<Client> = (0..n).map(|_| Client::new(&s.addr)).collect();
    let (mut doc_t, mut hot_t) = (Duration::ZERO, Duration::ZERO);
    for (i, c) in second.iter_mut().enumerate() {
        let t1 = Instant::now();
        let r = acquire(c, &format!("doc/{i}"), &format!("a{i}"));
        doc_t += t1.elapsed();
        assert_eq!(r["result"], "owner", "{r}");
        assert_eq!(r["token"], tokens[i], "doc/{i} keeps its token");
        let t1 = Instant::now();
        let h = acquire(c, "hot", &format!("a{i}"));
        hot_t += t1.elapsed();
        assert!(h["result"] == "owner" || h["result"] == "queued", "{h}");
    }
    eprintln!(
        "storm of {n}: all back after {:?} (own keys {doc_t:?}, hot key {hot_t:?})",
        t.elapsed()
    );
    assert_eq!(connections(&s.admin), n as u64 + 1);
}
