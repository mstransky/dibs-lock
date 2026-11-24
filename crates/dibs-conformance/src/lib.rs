#![forbid(unsafe_code)]
//! Conformance runner: plays `conformance/*.ndjson` against a fresh
//! `dibsd --dev --manual-clock` per file. A file containing `{"cluster":true}`
//! is played against a fresh three-node cluster instead (real clock; extra
//! steps `kill`, `connect`). Format: `docs/testing.md`.
//!
//! Std only: one reader thread per connection feeds a channel, so `expect`
//! can wait with a timeout.

use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// How long `expect` waits for the next message.
pub const EXPECT_WAIT: Duration = Duration::from_millis(2000);
/// How long `expect_none` watches a connection.
pub const NONE_WAIT: Duration = Duration::from_millis(50);

/// A scenario file failed.
#[derive(Debug)]
pub struct Failure {
    pub file: String,
    /// 1-based line number in the file.
    pub line: usize,
    /// 1-based index among the executable steps.
    pub step: usize,
    pub detail: String,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} line {} (step {}): {}",
            self.file, self.line, self.step, self.detail
        )
    }
}

impl std::error::Error for Failure {}

/// A running `dibsd --dev --manual-clock`; killed when dropped.
pub struct Server {
    child: Child,
    pub addr: String,
    // Keep the pipe open so the server never sees a broken stdout.
    _stdout: BufReader<std::process::ChildStdout>,
}

impl Server {
    pub fn start(dibsd: &Path, extra: &[String]) -> Result<Server, String> {
        let mut child = Command::new(dibsd)
            .args(["--dev", "--manual-clock"])
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", dibsd.display()))?;
        let mut out = BufReader::new(child.stdout.take().expect("piped"));
        let (tx, rx) = channel();
        // Read the first line on a helper thread so a silent server times out.
        std::thread::spawn(move || {
            let mut first = String::new();
            let r = out.read_line(&mut first).map(|_| first);
            let _ = tx.send(r.map(|l| (l, out)));
        });
        let (line, out) = match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(v)) => v,
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("dibsd printed no listening line: {other:?}"));
            }
        };
        let Some(addr) = line.trim().strip_prefix("dibsd: listening on ") else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("unexpected first stdout line: {line:?}"));
        };
        Ok(Server {
            child,
            addr: addr.to_owned(),
            _stdout: out,
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Three `dibsd` cluster nodes on localhost; killed when dropped.
pub struct ClusterProc {
    nodes: Vec<Option<Child>>,
    clients: Vec<String>,
    dir: PathBuf,
}

fn free_addr() -> String {
    let l = TcpListener::bind("127.0.0.1:0").expect("free port");
    l.local_addr().expect("local addr").to_string()
}

/// One request on a fresh connection; `None` if the node does not answer.
fn call_once(addr: &str, req: &Value) -> Option<Value> {
    let mut s = TcpStream::connect(addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    writeln!(s, "{req}").ok()?;
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

impl ClusterProc {
    pub fn start(dibsd: &Path, tag: &str) -> ClusterProc {
        let dir = std::env::temp_dir().join(format!("dibs-ha-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let addrs: Vec<(String, String)> = (0..3).map(|_| (free_addr(), free_addr())).collect();
        let peers = addrs
            .iter()
            .enumerate()
            .map(|(i, (p, c))| format!("{}={p}@{c}", i + 1))
            .collect::<Vec<_>>()
            .join(",");
        let nodes = (0..3)
            .map(|i| {
                Some(
                    Command::new(dibsd)
                        .args(["--node-id", &(i + 1).to_string(), "--peers", &peers])
                        .arg("--data")
                        .arg(dir.join(format!("n{}", i + 1)))
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .expect("start dibsd"),
                )
            })
            .collect();
        ClusterProc {
            nodes,
            clients: addrs.into_iter().map(|(_, c)| c).collect(),
            dir,
        }
    }

    fn ping(&self, i: usize) -> Option<Value> {
        self.nodes[i].as_ref()?;
        call_once(&self.clients[i], &serde_json::json!({"id":0,"op":"ping"}))
    }

    /// Index of the node that says it leads, waiting for an election.
    fn leader(&self) -> Result<usize, String> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            for i in 0..3 {
                if self.ping(i).is_some_and(|p| p["role"] == "leader") {
                    return Ok(i);
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err("no leader within 20 s".into())
    }

    /// A live node that follows a known leader.
    fn follower(&self) -> Result<usize, String> {
        let lead = self.leader()?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            for i in (0..3).filter(|i| *i != lead) {
                if self.ping(i).is_some_and(|p| p["leader"].is_string()) {
                    return Ok(i);
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err("no follower that knows the leader".into())
    }

    fn kill(&mut self, i: usize) {
        if let Some(mut c) = self.nodes[i].take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for ClusterProc {
    fn drop(&mut self) {
        for i in 0..3 {
            self.kill(i);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

enum Backend {
    Single(Server),
    Cluster(ClusterProc),
}

struct Conn {
    stream: TcpStream,
    rx: Receiver<Value>,
    buf: VecDeque<Value>,
}

impl Conn {
    fn open(addr: &str) -> Result<Conn, String> {
        let stream = TcpStream::connect(addr).map_err(|e| format!("connect {addr}: {e}"))?;
        let _ = stream.set_nodelay(true);
        let rd = stream.try_clone().map_err(|e| e.to_string())?;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(rd).lines() {
                let Ok(line) = line else { break };
                let v = serde_json::from_str(&line)
                    .unwrap_or_else(|e| Value::String(format!("<not json: {e}: {line}>")));
                if tx.send(v).is_err() {
                    break;
                }
            }
        });
        Ok(Conn {
            stream,
            rx,
            buf: VecDeque::new(),
        })
    }

    fn send(&mut self, v: &Value) -> Result<(), String> {
        let mut line = v.to_string();
        line.push('\n');
        self.stream
            .write_all(line.as_bytes())
            .map_err(|e| format!("write: {e}"))
    }

    /// Wait until a message is buffered (without consuming it).
    fn peek(&mut self, wait: Duration) -> bool {
        if !self.buf.is_empty() {
            return true;
        }
        match self.rx.recv_timeout(wait) {
            Ok(v) => {
                self.buf.push_back(v);
                true
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => false,
        }
    }

    fn next(&mut self, wait: Duration) -> Option<Value> {
        if self.peek(wait) {
            self.buf.pop_front()
        } else {
            None
        }
    }
}

type Binds = HashMap<String, Value>;

/// Subset match. Objects: every expected key must match. Arrays: same length,
/// element-wise. `"*"` matches anything; `"$name"` binds on first use and must
/// be equal afterwards. Everything else must be equal.
pub fn matches(exp: &Value, act: &Value, binds: &mut Binds) -> Result<(), String> {
    m(exp, act, "$", binds)
}

fn m(exp: &Value, act: &Value, path: &str, binds: &mut Binds) -> Result<(), String> {
    match exp {
        Value::String(s) if s == "*" => Ok(()),
        Value::String(s) if s.len() > 1 && s.starts_with('$') => match binds.get(s) {
            Some(prev) if prev == act => Ok(()),
            Some(prev) => Err(format!("at {path}: {s} was bound to {prev}, got {act}")),
            None => {
                binds.insert(s.clone(), act.clone());
                Ok(())
            }
        },
        Value::Object(eo) => {
            let Value::Object(ao) = act else {
                return Err(format!("at {path}: expected an object, got {act}"));
            };
            for (k, ev) in eo {
                match ao.get(k) {
                    Some(av) => m(ev, av, &format!("{path}.{k}"), binds)?,
                    None => return Err(format!("at {path}: missing field `{k}`")),
                }
            }
            Ok(())
        }
        Value::Array(ea) => {
            let Value::Array(aa) = act else {
                return Err(format!("at {path}: expected an array, got {act}"));
            };
            if ea.len() != aa.len() {
                return Err(format!(
                    "at {path}: expected {} elements, got {}",
                    ea.len(),
                    aa.len()
                ));
            }
            for (i, (e, a)) in ea.iter().zip(aa).enumerate() {
                m(e, a, &format!("{path}[{i}]"), binds)?;
            }
            Ok(())
        }
        _ if exp == act => Ok(()),
        _ => Err(format!("at {path}: expected {exp}, got {act}")),
    }
}

/// Replace `"$name"` strings in a request with their bound values.
fn substitute(v: &Value, binds: &Binds) -> Result<Value, String> {
    Ok(match v {
        Value::String(s) if s.len() > 1 && s.starts_with('$') => binds
            .get(s)
            .cloned()
            .ok_or_else(|| format!("{s} is used in `send` before it was bound"))?,
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| substitute(x, binds))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| Ok((k.clone(), substitute(x, binds)?)))
                .collect::<Result<_, String>>()?,
        ),
        other => other.clone(),
    })
}

/// Play one scenario file against a fresh server.
pub fn run_file(dibsd: &Path, file: &Path) -> Result<(), Failure> {
    let name = file.file_name().map_or_else(
        || file.display().to_string(),
        |n| n.to_string_lossy().into(),
    );
    let fail = |line: usize, step: usize, detail: String| Failure {
        file: name.clone(),
        line,
        step,
        detail,
    };
    let text = std::fs::read_to_string(file).map_err(|e| fail(0, 0, format!("read: {e}")))?;
    // An optional `{"server":["--max-queue","2"]}` line sets extra dibsd flags.
    let extra: Vec<String> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find_map(|v| v.get("server").cloned())
        .map(|a| {
            a.as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let is_cluster = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .any(|v| v.get("cluster").is_some());
    let mut backend = if is_cluster {
        Backend::Cluster(ClusterProc::start(dibsd, &name))
    } else {
        Backend::Single(Server::start(dibsd, &extra).map_err(|e| fail(0, 0, e))?)
    };
    let mut conns: HashMap<String, Conn> = HashMap::new();
    let mut to_follower: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut binds = Binds::new();
    let mut control: Option<Conn> = None;
    let mut step = 0;
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        if raw.trim().is_empty() || raw.trim_start().starts_with('#') {
            continue;
        }
        let s: Value = serde_json::from_str(raw)
            .map_err(|e| fail(line, step + 1, format!("not valid JSON: {e}")))?;
        if s.get("note").is_some() || s.get("server").is_some() || s.get("cluster").is_some() {
            continue;
        }
        step += 1;
        let err = |d: String| fail(line, step, d);

        if let Some(who) = s.get("kill") {
            let Backend::Cluster(c) = &mut backend else {
                return Err(err("`kill` needs a cluster file".into()));
            };
            if who != "leader" {
                return Err(err(format!("can only kill the `leader`, got {who}")));
            }
            let l = c.leader().map_err(err)?;
            c.kill(l);
            continue;
        }

        if let Some(to) = s.get("clock") {
            let Backend::Single(server) = &backend else {
                return Err(err("`clock` is not available in a cluster file".into()));
            };
            let Some(to) = to.as_u64() else {
                return Err(err(format!("`clock` must be an integer, got {to}")));
            };
            if control.is_none() {
                control = Some(Conn::open(&server.addr).map_err(err)?);
            }
            let c = control.as_mut().expect("just opened");
            c.send(&serde_json::json!({"id": 0, "op": "advance", "to": to}))
                .map_err(err)?;
            let reply = c.next(EXPECT_WAIT);
            let want = serde_json::json!({"id": 0, "result": "ok", "now": to});
            if reply.as_ref() != Some(&want) {
                return Err(err(format!(
                    "advance to {to} failed\n  expected: {want}\n  actual:   {}",
                    reply.map_or("<nothing>".into(), |v| v.to_string())
                )));
            }
            continue;
        }

        let Some(cname) = s.get("conn").and_then(Value::as_str) else {
            return Err(err("step needs a `conn` (or `clock`)".into()));
        };
        if s.get("close").is_some() {
            conns.remove(cname);
            continue;
        }
        // Where a new connection goes: the single server, or in a cluster the
        // leader (`$leader` is bound to its client address) unless the step
        // says `connect: follower`.
        let want = s.get("connect").and_then(Value::as_str);
        if want.is_some() {
            if want == Some("follower") {
                to_follower.insert(cname.to_owned());
            } else {
                to_follower.remove(cname);
            }
        }
        if want.is_some() || !conns.contains_key(cname) {
            let addr = match &backend {
                Backend::Single(server) => server.addr.clone(),
                Backend::Cluster(c) => {
                    let l = c.leader().map_err(err)?;
                    binds.insert("$leader".into(), c.clients[l].clone().into());
                    match want {
                        Some("follower") => c.clients[c.follower().map_err(err)?].clone(),
                        Some("leader") | None => c.clients[l].clone(),
                        Some(other) => {
                            return Err(err(format!("connect: leader or follower, got {other}")))
                        }
                    }
                }
            };
            conns.insert(cname.to_owned(), Conn::open(&addr).map_err(err)?);
            if want.is_some() {
                continue;
            }
        }
        let c = conns.get_mut(cname).expect("just opened");

        if let Some(req) = s.get("send") {
            let req = substitute(req, &binds).map_err(err)?;
            let give_up = Instant::now() + Duration::from_secs(15);
            loop {
                let c = conns.get_mut(cname).expect("opened above");
                let sent = c.send(&req);
                // Every request gets a reply, written under the server's lock.
                // Waiting for it to arrive (without consuming it) keeps steps
                // on different connections in file order.
                if sent.is_ok() {
                    c.peek(EXPECT_WAIT);
                }
                let Backend::Cluster(cl) = &backend else {
                    sent.map_err(err)?;
                    break;
                };
                // A connection meant for the leader follows it, as a client
                // would, when the leader changed under it.
                // `unavailable` leaves a write's outcome unknown, so only reads are
                // resent after it (protocol.md: read `outcome` before retrying).
                let is_read = matches!(
                    req["op"].as_str(),
                    Some("status" | "status_many" | "outcome")
                );
                let refused = c.buf.front().is_some_and(|m| {
                    m["result"] == "error"
                        && (m["code"] == "not_leader" || (m["code"] == "unavailable" && is_read))
                });
                if (sent.is_ok() && !refused) || to_follower.contains(cname) {
                    sent.map_err(err)?;
                    break;
                }
                if Instant::now() > give_up {
                    return Err(err(format!("conn `{cname}`: no leader took the request")));
                }
                std::thread::sleep(Duration::from_millis(100));
                let l = cl.leader().map_err(err)?;
                binds.insert("$leader".into(), cl.clients[l].clone().into());
                conns.insert(cname.to_owned(), Conn::open(&cl.clients[l]).map_err(err)?);
            }
        } else if let Some(exp) = s.get("expect") {
            match c.next(EXPECT_WAIT) {
                None => {
                    return Err(err(format!(
                        "conn `{cname}`: nothing arrived within {} ms\n  expected: {exp}",
                        EXPECT_WAIT.as_millis()
                    )))
                }
                Some(act) => {
                    if let Err(why) = matches(exp, &act, &mut binds) {
                        return Err(err(format!(
                            "conn `{cname}`: {why}\n  expected: {exp}\n  actual:   {act}\n  bound:    {}",
                            describe(&binds)
                        )));
                    }
                }
            }
        } else if s.get("expect_none").is_some() {
            if let Some(act) = c.next(NONE_WAIT) {
                return Err(err(format!(
                    "conn `{cname}`: expected no message, got\n  actual:   {act}"
                )));
            }
        } else {
            return Err(err(format!("unknown step: {raw}")));
        }
    }
    Ok(())
}

fn describe(b: &Binds) -> String {
    let mut v: Vec<_> = b.iter().map(|(k, x)| format!("{k}={x}")).collect();
    v.sort();
    v.join(" ")
}

/// All `*.ndjson` files of `dir`, sorted.
pub fn fixtures(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "ndjson"))
        .collect();
    v.sort();
    Ok(v)
}

fn dir_failure(dir: &Path, detail: String) -> Vec<Failure> {
    vec![Failure {
        file: dir.display().to_string(),
        line: 0,
        step: 0,
        detail,
    }]
}

/// Run every fixture of `dir`; returns the failures (empty = all passed).
pub fn run_dir(dibsd: &Path, dir: &Path, mut progress: impl FnMut(&Path, bool)) -> Vec<Failure> {
    let files = match fixtures(dir) {
        Ok(f) if !f.is_empty() => f,
        Ok(_) => return dir_failure(dir, "no *.ndjson fixtures found".into()),
        Err(e) => return dir_failure(dir, format!("cannot read fixture dir: {e}")),
    };
    let mut failures = Vec::new();
    for f in files {
        match run_file(dibsd, &f) {
            Ok(()) => progress(&f, true),
            Err(e) => {
                progress(&f, false);
                failures.push(e);
            }
        }
    }
    failures
}
