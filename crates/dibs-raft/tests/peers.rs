//! Slow, silent and half-open peers: the nodes that are fine carry on, and a connection nobody uses is closed.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dibs_core::{Actor, ActorKind, Command, Config, Reply, Urgency, WorkClass};
use dibs_raft::{
    serve_peers, serve_peers_with, LogStore, Node as Member, PeerSecurity, Raft, Request,
    StateMachine, TcpNetwork,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

fn acquire(key: &str, who: &str) -> Command {
    Command::Acquire {
        wait: true,
        key: key.into(),
        actor: Actor {
            id: who.into(),
            kind: ActorKind::Code,
            principal: None,
        },
        class: WorkClass::Long,
        urgency: Urgency::Normal,
        window_ms: 60_000,
        intent: None,
    }
}

async fn raft(id: u64) -> Raft {
    let cfg = openraft::Config {
        heartbeat_interval: 50,
        election_timeout_min: 150,
        election_timeout_max: 300,
        ..Default::default()
    };
    Raft::new(
        id,
        Arc::new(cfg.validate().unwrap()),
        TcpNetwork::default(),
        LogStore::default(),
        StateMachine::new(Config::default()),
    )
    .await
    .unwrap()
}

#[derive(Clone, Copy, Debug)]
enum Tarpit {
    /// Accepts, reads everything, never answers: a peer whose machine is gone without a reset.
    Silent,
    /// Accepts and closes at once.
    Reset,
}

/// An address that behaves like a broken peer.
async fn tarpit(kind: Tarpit) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((mut s, _)) = l.accept().await {
            match kind {
                Tarpit::Reset => drop(s),
                Tarpit::Silent => {
                    tokio::spawn(async move {
                        let mut sink = [0u8; 4096];
                        while s.read(&mut sink).await.is_ok_and(|n| n > 0) {}
                    });
                    held.push(());
                }
            }
        }
    });
    addr
}

/// Two working nodes and a third member that is `kind`. Writes must still be quick.
async fn two_good_one_broken(kind: Tarpit) {
    let (l1, l2) = (
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
    );
    let members: BTreeMap<u64, Member> = [
        (1, Member::new(l1.local_addr().unwrap().to_string(), "")),
        (2, Member::new(l2.local_addr().unwrap().to_string(), "")),
        (3, Member::new(tarpit(kind).await, "")),
    ]
    .into_iter()
    .collect();
    let (r1, r2) = (raft(1).await, raft(2).await);
    tokio::spawn(serve_peers(r1.clone(), l1, PeerSecurity::default()));
    tokio::spawn(serve_peers(r2.clone(), l2, PeerSecurity::default()));
    r1.initialize(members).await.unwrap();

    let end = Instant::now() + Duration::from_secs(15);
    let lead = loop {
        let l = r1.current_leader().await.filter(|l| *l != 3);
        if let Some(l) = l {
            break if l == 1 { r1.clone() } else { r2.clone() };
        }
        assert!(
            Instant::now() < end,
            "{kind:?}: no leader among the two good nodes"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let mut slowest = Duration::ZERO;
    for i in 0..30 {
        let t = Instant::now();
        let r = lead
            .client_write(Request::new(acquire(&format!("k{i}"), "alice"), 1_000 + i))
            .await
            .unwrap();
        assert!(matches!(r.data.reply, Reply::Owner { .. }));
        slowest = slowest.max(t.elapsed());
    }
    assert!(
        slowest < Duration::from_secs(1),
        "{kind:?}: a write took {slowest:?} with one broken peer"
    );
}

#[tokio::test]
async fn a_silent_peer_does_not_slow_the_other_two() {
    two_good_one_broken(Tarpit::Silent).await;
}

#[tokio::test]
async fn a_peer_that_resets_every_connection_does_not_slow_the_other_two() {
    two_good_one_broken(Tarpit::Reset).await;
}

async fn peer_port(idle: Duration) -> std::net::SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(serve_peers_with(
        raft(1).await,
        l,
        PeerSecurity::default(),
        idle,
        1 << 20,
    ));
    addr
}

/// True when the server closed `s` within `within`.
async fn closed(s: &mut TcpStream, within: Duration) -> bool {
    let mut b = [0u8; 256];
    tokio::time::timeout(within, async {
        loop {
            match s.read(&mut b).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    })
    .await
    .is_ok()
}

#[tokio::test]
async fn a_silent_or_half_sent_peer_connection_is_closed_and_a_busy_one_is_not() {
    let addr = peer_port(Duration::from_millis(300)).await;

    // Connected, nothing sent.
    let mut s = TcpStream::connect(addr).await.unwrap();
    assert!(
        closed(&mut s, Duration::from_secs(3)).await,
        "silent connection stayed open"
    );

    // Half a message, then silence.
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"{\"Vote\":{\"vote\":").await.unwrap();
    assert!(
        closed(&mut s, Duration::from_secs(3)).await,
        "half-sent message stayed open"
    );

    // A connection that keeps talking is left alone for much longer than the limit...
    let s = TcpStream::connect(addr).await.unwrap();
    let (r, mut w) = s.into_split();
    let mut r = BufReader::new(r);
    for _ in 0..12 {
        w.write_all(b"not a message\n").await.unwrap();
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(2), r.read_line(&mut line))
            .await
            .expect("an answer")
            .unwrap();
        assert!(n > 0, "a busy connection was closed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // ... and closed once it goes quiet.
    let mut rest = Vec::new();
    let end = tokio::time::timeout(Duration::from_secs(3), r.read_to_end(&mut rest)).await;
    assert!(end.is_ok(), "an idle connection stayed open");
}

#[tokio::test]
async fn a_peer_that_never_reads_its_answers_is_cut_off() {
    let addr = peer_port(Duration::from_secs(60)).await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    // Each line gets an answer; with nobody reading them the server's writes block, and the server must give up.
    let chunk = "x\n".repeat(32 * 1024);
    let started = Instant::now();
    let outcome = loop {
        match tokio::time::timeout(Duration::from_secs(10), s.write_all(chunk.as_bytes())).await {
            Err(_) => break "the server never cut the connection",
            Ok(Err(_)) => break "cut",
            Ok(Ok(())) => {}
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "wrote for a minute"
        );
    };
    assert_eq!(outcome, "cut");
}

/// Writes without a newline until the server closes the connection; how many bytes it took, or `None` if it never did.
async fn endless_line(addr: std::net::SocketAddr, prefix: &[u8], limit: usize) -> Option<usize> {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(prefix).await.ok();
    let chunk = vec![b'x'; 64 * 1024];
    let mut sent = 0;
    while sent < limit {
        match tokio::time::timeout(Duration::from_secs(5), s.write_all(&chunk)).await {
            Ok(Ok(())) => sent += chunk.len(),
            _ => return Some(sent),
        }
    }
    None
}

#[tokio::test]
async fn a_peer_that_sends_a_line_without_end_is_cut_off_at_the_limit() {
    // serve with a 1 MiB message limit (see `peer_port`).
    let addr = peer_port(Duration::from_secs(60)).await;
    let sent = endless_line(addr, b"", 64 << 20).await;
    assert!(
        sent.is_some_and(|n| n < 16 << 20),
        "the server took {sent:?} bytes of one line"
    );
}

#[tokio::test]
async fn a_message_under_the_limit_is_still_answered() {
    let addr = peer_port(Duration::from_secs(60)).await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    let mut line = vec![b'x'; 512 << 10];
    line.push(b'\n');
    s.write_all(&line).await.unwrap();
    let mut r = BufReader::new(s);
    let mut answer = String::new();
    let n = tokio::time::timeout(Duration::from_secs(5), r.read_line(&mut answer))
        .await
        .expect("an answer")
        .unwrap();
    assert!(n > 0, "closed instead of answering a 512 KiB line");
}

#[tokio::test]
async fn the_secret_line_is_held_to_a_few_kilobytes() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let security = PeerSecurity {
        secret: Some("s3cret".into()),
        ..Default::default()
    };
    tokio::spawn(serve_peers_with(
        raft(1).await,
        l,
        security,
        Duration::from_secs(60),
        1 << 30,
    ));
    // The server reads at most `MAX_AUTH_LINE` and hangs up. What the client counts is what the kernel's socket
    // buffers took before the reset came back, which is a few MiB on Linux, so the bound is the same 16 MiB as above:
    // a server that read without a limit would take all 64 MiB.
    let sent = endless_line(addr, b"", 64 << 20).await;
    assert!(
        sent.is_some_and(|n| n < 16 << 20),
        "the server took {sent:?} bytes before the secret"
    );
}
