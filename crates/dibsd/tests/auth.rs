//! `--auth-file`: an unauthenticated client can do nothing but fail, and a client cannot act as another or touch keys
//! outside its prefixes.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Server {
    child: Child,
    addr: String,
    admin: String,
    _dir: std::path::PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self._dir);
    }
}

const FILE: &str = "# test credentials\n\
    alice-secret-0123456789 alice doc/ form/\n\
    bot-secret-0123456789ab bot\n";

fn auth_file(tag: &str, text: &str) -> (std::path::PathBuf, String) {
    let dir = std::env::temp_dir().join(format!("dibs-auth-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("auth.txt");
    std::fs::write(&path, text).unwrap();
    (dir, path.to_string_lossy().into_owned())
}

fn start(tag: &str) -> Server {
    let (dir, path) = auth_file(tag, FILE);
    let mut child = Command::new(env!("CARGO_BIN_EXE_dibsd"))
        .args([
            "--dev",
            "--auth-file",
            &path,
            "--admin-listen",
            "127.0.0.1:0",
        ])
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
    let mut l = String::new();
    out.read_line(&mut l).unwrap();
    let admin = l
        .trim()
        .strip_prefix("dibsd: admin listening on ")
        .unwrap()
        .to_string();
    std::mem::forget(out);
    Server {
        child,
        addr,
        admin,
        _dir: dir,
    }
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

    fn auth(&mut self, token: &str) -> Value {
        self.call(json!({"op": "auth", "token": token}))
    }
}

fn acquire(key: &str, actor: &str) -> Value {
    json!({"op": "acquire", "key": key, "actor": {"id": actor, "kind": "autonomous"}, "window_ms": 30000, "wait": false})
}

fn code(v: &Value) -> &str {
    v["code"].as_str().unwrap_or("")
}

#[test]
fn an_unauthenticated_client_can_do_nothing_but_fail() {
    let s = start("none");
    let mut c = Client::new(&s);
    for req in [
        acquire("doc/1", "alice"),
        json!({"op": "status", "key": "doc/1"}),
        json!({"op": "status_many", "keys": ["doc/1"]}),
        json!({"op": "watch", "key": "doc/1"}),
        json!({"op": "outcome", "idempotency_key": "x"}),
        json!({"op": "release", "key": "doc/1", "token": 1}),
    ] {
        let r = c.call(req.clone());
        assert_eq!(code(&r), "unauthorized", "{req} -> {r}");
    }
    // A probe can still ping, and a wrong token is refused (and counted).
    assert_eq!(c.call(json!({"op": "ping"}))["result"], "ok");
    assert_eq!(code(&c.auth("not-a-real-secret-abc")), "unauthorized");
    assert_eq!(code(&c.auth("")), "unauthorized");
    assert_eq!(
        code(&c.call(json!({"op": "status", "key": "doc/1"}))),
        "unauthorized"
    );
    let m = http_get(&s.admin, "/metrics");
    assert!(m.contains("dibs_auth_failures_total 2"), "{m}");
}

fn http_get(addr: &str, path: &str) -> String {
    let mut s = TcpStream::connect(addr).unwrap();
    write!(s, "GET {path} HTTP/1.0\r\n\r\n").unwrap();
    let mut out = String::new();
    std::io::Read::read_to_string(&mut s, &mut out).unwrap();
    out
}

#[test]
fn a_client_acts_only_as_its_own_name() {
    let s = start("actor");
    let mut c = Client::new(&s);
    let r = c.auth("alice-secret-0123456789");
    assert_eq!(
        (r["result"].as_str(), r["identity"].as_str()),
        (Some("ok"), Some("alice"))
    );
    assert_eq!(c.call(acquire("doc/1", "alice"))["result"], "owner");
    assert_eq!(c.call(acquire("doc/2", "alice/agent-7"))["result"], "owner");
    for other in ["bob", "bot", "alice2", "alicex/y", ""] {
        let r = c.call(acquire("doc/3", other));
        assert_eq!(code(&r), "forbidden", "{other}: {r}");
    }
    // The key was never touched by the refused attempts.
    assert_eq!(
        c.call(json!({"op": "status", "key": "doc/3"}))["record"]["owner"],
        Value::Null
    );
}

#[test]
fn a_client_uses_only_keys_under_its_prefixes() {
    let s = start("prefix");
    let mut alice = Client::new(&s);
    alice.auth("alice-secret-0123456789");
    assert_eq!(alice.call(acquire("form/9", "alice"))["result"], "owner");
    for req in [
        acquire("secret/1", "alice"),
        json!({"op": "status", "key": "secret/1"}),
        json!({"op": "watch", "key": "secret/1"}),
        json!({"op": "status_many", "keys": ["doc/1", "secret/1"]}),
        json!({"op": "release", "key": "secret/1", "token": 1}),
    ] {
        let r = alice.call(req.clone());
        assert_eq!(code(&r), "forbidden", "{req} -> {r}");
    }
    assert_eq!(
        alice.call(json!({"op": "status_many", "keys": ["doc/1", "form/9"]}))["result"],
        "status_many"
    );
    // A credential without prefixes may use any key.
    let mut bot = Client::new(&s);
    bot.auth("bot-secret-0123456789ab");
    assert_eq!(bot.call(acquire("secret/1", "bot"))["result"], "owner");
    // And what bot holds is visible to it but not to alice.
    assert_eq!(
        code(&alice.call(json!({"op": "status", "key": "secret/1"}))),
        "forbidden"
    );
}

#[test]
fn a_new_connection_starts_unauthenticated() {
    let s = start("conn");
    let mut a = Client::new(&s);
    assert_eq!(a.auth("alice-secret-0123456789")["result"], "ok");
    drop(a);
    let mut b = Client::new(&s);
    assert_eq!(code(&b.call(acquire("doc/1", "alice"))), "unauthorized");
}

#[test]
fn a_server_refuses_weak_or_broken_credential_files_at_startup() {
    for (tag, text) in [
        ("short", "tooshort alice\n"),
        ("noname", "alice-secret-0123456789\n"),
        (
            "dup",
            "alice-secret-0123456789 a\nalice-secret-0123456789 b\n",
        ),
        ("empty", "# nothing\n"),
    ] {
        let (dir, path) = auth_file(tag, text);
        let out = Command::new(env!("CARGO_BIN_EXE_dibsd"))
            .args(["--dev", "--auth-file", &path])
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!(out.status.code(), Some(2), "{tag}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("--auth-file"), "{tag}: {err}");
        assert!(
            !err.contains("alice-secret-0123456789"),
            "the secret must not be printed: {err}"
        );
    }
    let out = Command::new(env!("CARGO_BIN_EXE_dibsd"))
        .args(["--dev", "--auth-file", "/no/such/file"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
