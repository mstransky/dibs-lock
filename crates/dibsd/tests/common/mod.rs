//! Three `dibsd` processes on one machine, for the cluster tests.
#![allow(dead_code)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct Node {
    pub id: usize,
    pub client: String,
    pub admin: String,
    pub data: PathBuf,
    args: Vec<String>,
    child: Option<Child>,
}

impl Node {
    pub fn start(&mut self) {
        // The node's stderr goes beside its data, for a failing test to show.
        std::fs::create_dir_all(&self.data).unwrap();
        let log = std::fs::File::create(self.data.join("stderr.log")).unwrap();
        self.child = Some(
            Command::new(env!("CARGO_BIN_EXE_dibsd"))
                .args(&self.args)
                .stdout(Stdio::null())
                .stderr(log)
                .spawn()
                .expect("start dibsd"),
        );
    }

    /// The exit code, if the process has ended on its own.
    pub fn exited(&mut self) -> Option<i32> {
        let s = self.child.as_mut()?.try_wait().ok()??;
        Some(s.code().unwrap_or(-1))
    }

    /// Drop this node's messages to the nodes with these ids (needs `--features fault-injection`); `&[]` heals.
    pub fn cut_to(&self, ids: &[usize]) {
        let text: String = ids
            .iter()
            .map(|i| {
                format!(
                    "{i}
"
                )
            })
            .collect();
        std::fs::write(self.data.join("cut"), text).unwrap();
    }

    pub fn stderr(&self) -> String {
        std::fs::read_to_string(self.data.join("stderr.log")).unwrap_or_default()
    }

    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    pub fn call(&self, req: Value) -> Option<Value> {
        let mut s = TcpStream::connect(&self.client).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        writeln!(s, "{req}").ok()?;
        let mut line = String::new();
        BufReader::new(&s).read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    }

    pub fn metric(&self, name: &str) -> Option<u64> {
        let mut s = TcpStream::connect(&self.admin).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        write!(s, "GET /metrics HTTP/1.0\r\n\r\n").ok()?;
        let mut text = String::new();
        s.read_to_string(&mut text).ok()?;
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn cluster(tag: &str) -> (Vec<Node>, PathBuf) {
    let held: Vec<TcpListener> = (0..9)
        .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let p: Vec<u16> = held
        .iter()
        .map(|l| l.local_addr().unwrap().port())
        .collect();
    drop(held);
    let dir = std::env::temp_dir().join(format!("dibs-catchup-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let peers = (0..3)
        .map(|i| {
            format!(
                "{}=127.0.0.1:{}@127.0.0.1:{}",
                i + 1,
                p[3 * i],
                p[3 * i + 1]
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let nodes = (0..3)
        .map(|i| {
            let (client, admin) = (
                format!("127.0.0.1:{}", p[3 * i + 1]),
                format!("127.0.0.1:{}", p[3 * i + 2]),
            );
            let args = [
                "--node-id",
                &(i + 1).to_string(),
                "--peers",
                &peers,
                "--listen",
                &client,
                "--admin-listen",
                &admin,
                "--snapshot-every",
                "50",
                "--data",
                &dir.join(format!("n{}", i + 1)).to_string_lossy(),
            ]
            .map(String::from)
            .to_vec();
            Node {
                id: i + 1,
                client,
                admin,
                data: dir.join(format!("n{}", i + 1)),
                args,
                child: None,
            }
        })
        .collect();
    (nodes, dir)
}

pub fn leader(nodes: &[Node], within: Duration) -> usize {
    let end = Instant::now() + within;
    loop {
        for (i, n) in nodes.iter().enumerate() {
            if n.call(json!({"id":1,"op":"ping"}))
                .is_some_and(|r| r["role"] == "leader")
            {
                return i;
            }
        }
        assert!(Instant::now() < end, "no leader");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Send a write to the node at `*lead`, and if it answers `not_leader` (a leader that lost its term on a busy machine)
/// look for the new leader, remember it in `*lead` and send the write again. A `not_leader` answer means the request was
/// refused and nothing was applied, so resending cannot do it twice. Any other answer, and a connection error (`None`),
/// is returned as it is. It does not look for the leader before a send that works: that would open several extra
/// connections per call, and a long loop of calls would run out of local ports.
pub fn call_leader(nodes: &[Node], lead: &mut usize, req: Value) -> Option<Value> {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let reply = nodes[*lead].call(req.clone());
        let refused = reply
            .as_ref()
            .is_some_and(|r| r["result"] == "error" && r["code"] == "not_leader");
        if !refused || Instant::now() >= end {
            return reply;
        }
        std::thread::sleep(Duration::from_millis(100));
        *lead = leader(nodes, Duration::from_secs(30));
    }
}
