//! A follower that was down while the leader purged its log catches up with a snapshot, not with the log.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Node {
    id: usize,
    client: String,
    admin: String,
    args: Vec<String>,
    child: Option<Child>,
}

impl Node {
    fn start(&mut self) {
        self.child = Some(
            Command::new(env!("CARGO_BIN_EXE_dibsd"))
                .args(&self.args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start dibsd"),
        );
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn call(&self, req: Value) -> Option<Value> {
        let mut s = TcpStream::connect(&self.client).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        writeln!(s, "{req}").ok()?;
        let mut line = String::new();
        BufReader::new(&s).read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    }

    fn metric(&self, name: &str) -> Option<u64> {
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

fn cluster(tag: &str) -> (Vec<Node>, PathBuf) {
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
                args,
                child: None,
            }
        })
        .collect();
    (nodes, dir)
}

fn leader(nodes: &[Node], within: Duration) -> usize {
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

#[test]
fn a_follower_that_fell_behind_the_purged_log_installs_a_snapshot() {
    let (mut nodes, dir) = cluster("far");
    for n in nodes.iter_mut() {
        n.start();
    }
    let lead = leader(&nodes, Duration::from_secs(30));
    let behind = (lead + 1) % 3;
    nodes[behind].stop();

    // Far more entries than --snapshot-every keeps, so the leader purges what the follower is missing.
    let actor = json!({"id": "alice", "kind": "code"});
    for i in 0..300 {
        let key = format!("k{}", i % 10);
        let a = nodes[lead]
            .call(json!({"id":1,"op":"acquire","key":key,"actor":actor,"window_ms":60000}))
            .expect("acquire");
        assert_eq!(a["result"], "owner", "{a}");
        let r = nodes[lead].call(json!({"id":2,"op":"release","key":key,"token":a["token"]}));
        assert_eq!(r.unwrap()["result"], "ok");
    }
    // A last claim that must show up on the node that comes back.
    let held = nodes[lead]
        .call(json!({"id":3,"op":"acquire","key":"final","actor":actor,"window_ms":600000}))
        .unwrap();
    assert_eq!(held["result"], "owner", "{held}");

    assert_eq!(
        nodes[behind].metric("dibs_raft_snapshots_installed_total"),
        None,
        "down node"
    );
    nodes[behind].start();
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let n = &nodes[behind];
        let installed = n.metric("dibs_raft_snapshots_installed_total").unwrap_or(0);
        let owner = n
            .call(json!({"id":1,"op":"status","key":"final"}))
            .and_then(|r| r["record"]["owner"]["token"].as_u64());
        if installed >= 1 && owner == held["token"].as_u64() {
            break;
        }
        assert!(
            Instant::now() < end,
            "node {} after 30 s: installed {installed}, owner of `final` {owner:?}",
            n.id
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    // The nodes that never fell behind installed nothing.
    for (i, n) in nodes.iter().enumerate() {
        if i != behind {
            assert_eq!(
                n.metric("dibs_raft_snapshots_installed_total"),
                Some(0),
                "node {}",
                n.id
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
