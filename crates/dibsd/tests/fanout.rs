//! A long queue: `queue_changed` goes to the waiters inside the cut, not to every waiter (docs/protocol.md).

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
        w.set_read_timeout(Some(Duration::from_millis(400)))
            .unwrap();
        Client {
            r: BufReader::new(w.try_clone().unwrap()),
            w,
        }
    }

    fn next(&mut self) -> Option<Value> {
        let mut line = String::new();
        match self.r.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(serde_json::from_str(&line).unwrap()),
        }
    }

    /// Send a request, collecting the events that arrive before its reply.
    fn call(&mut self, req: Value) -> (Value, Vec<Value>) {
        let id = req["id"].clone();
        self.w.write_all(format!("{req}\n").as_bytes()).unwrap();
        let mut events = vec![];
        loop {
            let v = self.next().expect("connection closed before the reply");
            if v["id"] == id {
                return (v, events);
            }
            events.push(v);
        }
    }

    /// Every event that arrives within the read timeout.
    fn drain(&mut self) -> Vec<Value> {
        std::iter::from_fn(|| self.next()).collect()
    }
}

fn acquire(c: &mut Client, who: &str) -> (Value, Vec<Value>) {
    c.call(json!({"id": 1, "op": "acquire", "key": "k", "actor": {"id": who, "kind": "code"}, "window_ms": 60000}))
}

fn queue_changes(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|e| e["event"] == "queue_changed")
        .collect()
}

#[test]
fn a_waiter_outside_the_cut_is_not_told_until_it_gets_inside() {
    let s = start(&["--event-queue-max", "2"]);
    let mut owner = Client::new(&s);
    assert_eq!(acquire(&mut owner, "owner").0["result"], "owner");
    let mut waiters: Vec<Client> = (0..4).map(|_| Client::new(&s)).collect();
    let names = ["w1", "w2", "w3", "w4"];
    let mut tokens = vec![];
    for (w, n) in waiters.iter_mut().zip(names) {
        let (r, _) = acquire(w, n);
        assert_eq!(r["result"], "queued", "{r}");
        tokens.push(r["token"].clone());
    }

    // Four waiters, a cut of two: w1 and w2 hear the changes, w3 and w4 do not.
    let inside = waiters[0].drain();
    let outside = waiters[3].drain();
    assert!(
        queue_changes(&inside)
            .iter()
            .any(|e| e["depth"] == 4 && e["queue"].as_array().unwrap().len() == 2),
        "w1 hears the cut queue: {inside:?}"
    );
    assert!(
        queue_changes(&outside).is_empty(),
        "w4 is outside the cut and hears no queue_changed: {outside:?}"
    );

    // The holder lets go: w1 gets the key, the queue is w2, w3, w4 (still cut). w4 stays quiet.
    let (r, _) = owner.call(json!({"id": 2, "op": "release", "key": "k", "token": 1}));
    assert_eq!(r["result"], "ok", "{r}");
    let w1 = waiters[0].drain();
    assert!(w1.iter().any(|e| e["event"] == "granted"), "{w1:?}");
    assert!(queue_changes(&waiters[3].drain()).is_empty());

    // w1 releases: the queue is w3, w4, so it is no longer cut and w4 hears it.
    let (r, _) = waiters[0].call(json!({"id": 3, "op": "release", "key": "k", "token": tokens[0]}));
    assert_eq!(r["result"], "ok", "{r}");
    let heard = waiters[3].drain();
    let changes = queue_changes(&heard);
    assert!(
        changes
            .iter()
            .any(|e| e["depth"] == 2 && e["queue"].as_array().unwrap().len() == 2),
        "w4 is told once it is inside: {heard:?}"
    );
}

#[test]
fn without_a_cut_everyone_hears_the_queue() {
    let s = start(&[]);
    let mut owner = Client::new(&s);
    assert_eq!(acquire(&mut owner, "owner").0["result"], "owner");
    let mut a = Client::new(&s);
    let mut b = Client::new(&s);
    acquire(&mut a, "a");
    acquire(&mut b, "b");
    let heard = a.drain();
    assert!(
        !queue_changes(&heard).is_empty(),
        "a short queue is sent to all: {heard:?}"
    );
}
