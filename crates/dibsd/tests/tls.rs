//! TLS on the client port: encrypted when asked, mutual when asked, and a bad setup stops the server at startup.

use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio_rustls::rustls::crypto::ring::default_provider;
use tokio_rustls::rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

struct Pki {
    dir: PathBuf,
    ca: PathBuf,
    cert: PathBuf,
    key: PathBuf,
    client_cert: PathBuf,
    client_key: PathBuf,
}

impl Drop for Pki {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A CA, a server certificate for `localhost` / 127.0.0.1 and a client certificate, in a fresh temp directory.
fn pki(tag: &str) -> Pki {
    let dir = std::env::temp_dir().join(format!("dibs-tls-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca_key = KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::from_params(&ca_params, &ca_key);

    let leaf = |names: Vec<String>, usage: Vec<ExtendedKeyUsagePurpose>, name: &str| {
        let mut p = CertificateParams::new(names).unwrap();
        p.extended_key_usages = usage;
        let k = KeyPair::generate().unwrap();
        let c = p.signed_by(&k, &issuer).unwrap();
        let (cp, kp) = (
            dir.join(format!("{name}.pem")),
            dir.join(format!("{name}.key")),
        );
        std::fs::write(&cp, c.pem()).unwrap();
        std::fs::write(&kp, k.serialize_pem()).unwrap();
        (cp, kp)
    };
    let (cert, key) = leaf(
        vec!["localhost".into(), "127.0.0.1".into()],
        vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ],
        "server",
    );
    let (client_cert, client_key) = leaf(
        vec!["client".into()],
        vec![ExtendedKeyUsagePurpose::ClientAuth],
        "client",
    );
    let ca = dir.join("ca.pem");
    std::fs::write(&ca, ca_cert.pem()).unwrap();
    Pki {
        dir,
        ca,
        cert,
        key,
        client_cert,
        client_key,
    }
}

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

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn client_config(ca: &Path, identity: Option<(&Path, &Path)>) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    for c in CertificateDer::pem_file_iter(ca).unwrap() {
        roots.add(c.unwrap()).unwrap();
    }
    let b = ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots);
    Arc::new(match identity {
        None => b.with_no_client_auth(),
        Some((cert, key)) => b
            .with_client_auth_cert(
                CertificateDer::pem_file_iter(cert)
                    .unwrap()
                    .map(Result::unwrap)
                    .collect(),
                PrivateKeyDer::from_pem_file(key).unwrap(),
            )
            .unwrap(),
    })
}

type Tls = StreamOwned<ClientConnection, TcpStream>;

fn connect(srv: &Server, cfg: Arc<ClientConfig>) -> Tls {
    let tcp = TcpStream::connect(&srv.addr).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let conn = ClientConnection::new(cfg, ServerName::try_from("localhost").unwrap()).unwrap();
    StreamOwned::new(conn, tcp)
}

/// One request and its reply line, or `None` if the connection failed (handshake or read).
fn ask(t: &mut Tls, req: Value) -> Option<Value> {
    writeln!(t, "{req}").ok()?;
    t.flush().ok()?;
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    loop {
        match t.read(&mut b) {
            Ok(1) if b[0] == b'\n' => break,
            Ok(1) => line.push(b[0]),
            _ => return None,
        }
    }
    serde_json::from_slice(&line).ok()
}

#[test]
fn a_tls_server_answers_a_client_that_trusts_its_certificate() {
    let p = pki("basic");
    let srv = start(&["--tls-cert", s(&p.cert), "--tls-key", s(&p.key)]);
    let mut c = connect(&srv, client_config(&p.ca, None));
    assert_eq!(
        ask(&mut c, json!({"id": 1, "op": "ping"})).unwrap()["result"],
        "ok"
    );
    let r = ask(
        &mut c,
        json!({"id": 2, "op": "acquire", "key": "k", "window_ms": 30000,
               "actor": {"id": "a", "kind": "autonomous"}}),
    )
    .unwrap();
    assert_eq!(r["result"], "owner");
}

#[test]
fn a_plain_client_and_an_untrusting_client_get_nothing() {
    let p = pki("plain");
    let other = pki("other");
    let srv = start(&["--tls-cert", s(&p.cert), "--tls-key", s(&p.key)]);

    // Plain NDJSON to a TLS port: no answer, the connection is closed.
    let mut plain = TcpStream::connect(&srv.addr).unwrap();
    plain
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    writeln!(plain, r#"{{"id":1,"op":"ping"}}"#).unwrap();
    let mut buf = Vec::new();
    let _ = plain.read_to_end(&mut buf);
    assert!(!String::from_utf8_lossy(&buf).contains("\"ok\""), "{buf:?}");

    // A client that trusts a different CA refuses the server's certificate.
    let mut c = connect(&srv, client_config(&other.ca, None));
    assert!(ask(&mut c, json!({"id": 1, "op": "ping"})).is_none());

    // The server is still fine for a good client afterwards.
    let mut good = connect(&srv, client_config(&p.ca, None));
    assert!(ask(&mut good, json!({"id": 1, "op": "ping"})).is_some());
}

#[test]
fn a_client_certificate_is_required_when_a_client_ca_is_given() {
    let p = pki("mtls");
    let srv = start(&[
        "--tls-cert",
        s(&p.cert),
        "--tls-key",
        s(&p.key),
        "--tls-client-ca",
        s(&p.ca),
    ]);
    // Without a certificate the handshake completes on the client side (TLS 1.3) but the first read fails.
    let mut none = connect(&srv, client_config(&p.ca, None));
    assert!(ask(&mut none, json!({"id": 1, "op": "ping"})).is_none());
    let mut with = connect(
        &srv,
        client_config(&p.ca, Some((&p.client_cert, &p.client_key))),
    );
    assert_eq!(
        ask(&mut with, json!({"id": 1, "op": "ping"})).unwrap()["result"],
        "ok"
    );
}

#[test]
fn a_bad_tls_setup_stops_the_server_at_startup() {
    let p = pki("bad");
    let other = pki("bad2");
    let missing = p.dir.join("nope.pem");
    let garbage = p.dir.join("garbage.pem");
    std::fs::write(&garbage, "not a pem file").unwrap();
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("cert alone", vec!["--tls-cert", s(&p.cert)]),
        ("key alone", vec!["--tls-key", s(&p.key)]),
        ("client ca alone", vec!["--tls-client-ca", s(&p.ca)]),
        (
            "missing cert",
            vec!["--tls-cert", s(&missing), "--tls-key", s(&p.key)],
        ),
        (
            "garbage cert",
            vec!["--tls-cert", s(&garbage), "--tls-key", s(&p.key)],
        ),
        (
            "garbage key",
            vec!["--tls-cert", s(&p.cert), "--tls-key", s(&garbage)],
        ),
        (
            "key of another certificate",
            vec!["--tls-cert", s(&p.cert), "--tls-key", s(&other.key)],
        ),
    ];
    for (name, args) in cases {
        let out = Command::new(env!("CARGO_BIN_EXE_dibsd"))
            .arg("--dev")
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{name}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("tls") || err.contains("TLS"), "{name}: {err}");
    }
}

#[test]
fn auth_and_tls_work_together() {
    let p = pki("auth");
    let auth = p.dir.join("auth.txt");
    std::fs::write(&auth, "tls-secret-0123456789 alice doc/\n").unwrap();
    let srv = start(&[
        "--tls-cert",
        s(&p.cert),
        "--tls-key",
        s(&p.key),
        "--auth-file",
        s(&auth),
    ]);
    let mut c = connect(&srv, client_config(&p.ca, None));
    let r = ask(&mut c, json!({"id": 1, "op": "status", "key": "doc/1"})).unwrap();
    assert_eq!(r["code"], "unauthorized");
    let r = ask(
        &mut c,
        json!({"id": 2, "op": "auth", "token": "tls-secret-0123456789"}),
    )
    .unwrap();
    assert_eq!(r["identity"], "alice");
    let r = ask(&mut c, json!({"id": 3, "op": "status", "key": "doc/1"})).unwrap();
    assert_eq!(r["result"], "status");
}

fn free_addr() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().to_string()
}

struct Node {
    _srv: Server,
    client: String,
    dir: PathBuf,
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Three nodes with TLS on both ports and a peer secret. `certs[i]` is the PKI node `i + 1` uses for its own
/// certificate and for judging peers; clients trust `trust`.
fn cluster(tag: &str, certs: [&Pki; 3]) -> Vec<Node> {
    let addrs: Vec<(String, String)> = (0..3).map(|_| (free_addr(), free_addr())).collect();
    let peers = addrs
        .iter()
        .enumerate()
        .map(|(i, (p, c))| format!("{}={p}@{c}", i + 1))
        .collect::<Vec<_>>()
        .join(",");
    let secret = std::env::temp_dir().join(format!("dibs-tls-{tag}-secret-{}", std::process::id()));
    std::fs::write(&secret, "a-peer-secret-0123456789").unwrap();
    (0..3)
        .map(|i| {
            let dir =
                std::env::temp_dir().join(format!("dibs-tls-{tag}-n{i}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let p = certs[i];
            let srv = {
                let mut child = Command::new(env!("CARGO_BIN_EXE_dibsd"))
                    .args([
                        "--node-id",
                        &(i + 1).to_string(),
                        "--peers",
                        &peers,
                        "--no-flush",
                    ])
                    .args(["--listen", &addrs[i].1, "--data", s(&dir)])
                    .args(["--tls-cert", s(&p.cert), "--tls-key", s(&p.key)])
                    .args(["--peer-tls-cert", s(&p.cert), "--peer-tls-key", s(&p.key)])
                    .args(["--peer-tls-ca", s(&p.ca), "--peer-secret-file", s(&secret)])
                    .stdout(Stdio::piped())
                    .spawn()
                    .expect("start dibsd");
                let mut out = BufReader::new(child.stdout.take().unwrap());
                let mut line = String::new();
                out.read_line(&mut line).unwrap();
                assert!(line.contains("listening"), "{line}");
                std::mem::forget(out);
                Server {
                    child,
                    addr: addrs[i].1.clone(),
                }
            };
            Node {
                client: addrs[i].1.clone(),
                _srv: srv,
                dir,
            }
        })
        .collect()
}

fn role(n: &Node, trust: &Path) -> Option<Value> {
    let tcp = TcpStream::connect(&n.client).ok()?;
    tcp.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    let conn = ClientConnection::new(
        client_config(trust, None),
        ServerName::try_from("localhost").unwrap(),
    )
    .ok()?;
    ask(
        &mut StreamOwned::new(conn, tcp),
        json!({"id": 1, "op": "ping"}),
    )
}

fn wait_for_leader(nodes: &[Node], trust: &Path) -> Option<usize> {
    for _ in 0..80 {
        for (i, n) in nodes.iter().enumerate() {
            if role(n, trust).is_some_and(|r| r["role"] == "leader") {
                return Some(i);
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    None
}

/// One TLS cluster at a time: two side by side in debug builds starve each other's elections.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn a_cluster_runs_with_tls_on_both_ports() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let p = pki("cl");
    let nodes = cluster("cl", [&p, &p, &p]);
    // A leader can lose its place between the check and the write when the machine is busy; a client answers
    // `not_leader` by finding the leader again, so the test does too.
    let mut r = Value::Null;
    for _ in 0..40 {
        let leader = wait_for_leader(&nodes, &p.ca).expect("no leader over TLS");
        let tcp = TcpStream::connect(&nodes[leader].client).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let conn = ClientConnection::new(
            client_config(&p.ca, None),
            ServerName::try_from("localhost").unwrap(),
        )
        .unwrap();
        let mut c = StreamOwned::new(conn, tcp);
        r = ask(
            &mut c,
            json!({"id": 1, "op": "acquire", "key": "k", "window_ms": 30000,
                   "actor": {"id": "a", "kind": "autonomous"}}),
        )
        .unwrap_or(Value::Null);
        if r["code"] != "not_leader" {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert_eq!(r["result"], "owner", "{r}");
}

#[test]
fn a_node_with_a_certificate_from_another_ca_is_not_part_of_the_cluster() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let good = pki("cl2");
    let stranger = pki("cl2x");
    let nodes = cluster("cl2", [&good, &good, &stranger]);
    // Nodes 1 and 2 trust each other and form a quorum of two.
    let leader =
        wait_for_leader(&nodes[..2], &good.ca).expect("no leader among the two good nodes");
    assert!(leader < 2);
    // Node 3 can neither hear them nor be heard: it never learns of a leader. (Clients of it would trust the
    // stranger CA, so ask over that.)
    std::thread::sleep(Duration::from_secs(2));
    let r = role(&nodes[2], &stranger.ca).expect("node 3 answers its own clients");
    assert_ne!(r["role"], "leader", "{r}");
    assert_eq!(r["leader"], Value::Null, "{r}");
}

/// Ask until a client that trusts `ca` gets an answer, for up to `secs`.
fn answers_for(srv: &Server, ca: &Path, secs: u64) -> bool {
    let end = std::time::Instant::now() + Duration::from_secs(secs);
    while std::time::Instant::now() < end {
        let mut c = connect(srv, client_config(ca, None));
        if ask(&mut c, json!({"id": 1, "op": "ping"})).is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

#[test]
fn a_replaced_certificate_is_used_by_new_connections_without_a_restart() {
    let (a, b) = (pki("reload-a"), pki("reload-b"));
    // The server reads copies, so the test can replace them the way a renewal job would.
    let live = a.dir.join("live");
    std::fs::create_dir_all(&live).unwrap();
    let (cert, key) = (live.join("server.pem"), live.join("server.key"));
    std::fs::copy(&a.cert, &cert).unwrap();
    std::fs::copy(&a.key, &key).unwrap();
    let srv = start(&[
        "--tls-cert",
        s(&cert),
        "--tls-key",
        s(&key),
        "--tls-reload-secs",
        "1",
    ]);
    let mut open = connect(&srv, client_config(&a.ca, None));
    assert!(ask(&mut open, json!({"id": 1, "op": "ping"})).is_some());
    assert!(!answers_for(&srv, &b.ca, 1), "B is not trusted yet");

    // The pair arrives one file at a time: the half-way state does not match and must not take the server down.
    std::fs::copy(&b.cert, &cert).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        answers_for(&srv, &a.ca, 5),
        "a mismatched pair keeps the old certificate"
    );
    std::fs::copy(&b.key, &key).unwrap();
    assert!(
        answers_for(&srv, &b.ca, 10),
        "the new certificate is served"
    );
    assert!(
        !answers_for(&srv, &a.ca, 1),
        "the old one is gone for new connections"
    );
    assert!(
        ask(&mut open, json!({"id": 2, "op": "ping"})).is_some(),
        "a connection opened before the change keeps working"
    );

    // A broken file keeps what is loaded.
    std::fs::write(&cert, "not a certificate").unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    assert!(
        answers_for(&srv, &b.ca, 5),
        "a bad file keeps the loaded certificate"
    );
}
