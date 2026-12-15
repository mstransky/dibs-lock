#![forbid(unsafe_code)]
//! `dibs` — command-line client for a running `dibsd`.
//!
//! Speaks the NDJSON/TCP wire protocol (`docs/protocol.md`). It holds no state
//! of its own: every command is one or more requests to the server named by
//! `--addr` / `DIBS_ADDR` (default `127.0.0.1:7878`). `dibs dev` starts a
//! throwaway `dibsd --dev` for trying things out.
//!
//! Std, `serde_json` and `rustls` (for `--tls-ca`): one reader thread per connection feeds a
//! channel, so every loop here can wait with a timeout.

mod init;
mod lint;
mod scan;
mod secure;

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const EXIT_ERROR: i32 = 1;
const EXIT_USAGE: i32 = 2;
/// `dibsd` unreachable: fail closed, like the SDKs.
const EXIT_UNAVAILABLE: i32 = 3;
/// `--hold`: the lease was lost while the command ran.
const EXIT_LOST: i32 = 70;
/// `acquire --no-wait` and the key is taken: nothing was queued.
const EXIT_BUSY: i32 = 4;
/// `--wait-timeout` elapsed before the key was granted.
const EXIT_TIMEOUT: i32 = 75;

const DEFAULT_ADDR: &str = "127.0.0.1:7878";
const DEFAULT_WINDOW_MS: u64 = 30_000;
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);

const USAGE: &str = "\
dibs [--addr HOST:PORT[,HOST:PORT...]] [--json] <command> [args]
     [--secret-file FILE] [--tls-ca FILE [--tls-cert FILE --tls-key FILE]]

  status <key>                       who owns it, who waits, who views
  status-many <key>...               records for many keys (idle keys omitted)
  watch <key> [--since SEQ]          stream events; reconnects and resumes
  acquire <key> [--wait | --no-wait] [--hold -- CMD...]
        --no-wait                    busy (exit 4) instead of queueing if taken
        --actor ID --kind human|assisted|autonomous|code --principal P
        --window MS --class short|long --urgency normal|high --intent a,b
        --wait-timeout MS            (with --wait or --hold)
        --version V --fields a,b --idempotency-key K   (--hold: sent on release)
  renew <key> <token>
  release <key> <token> [--version V --fields a,b] [--idempotency-key K]
  leave <key> <token>
  delegate <key> <token> --to <token>
  reserve <key> <token> --duration-ms N   offline reservation: no heartbeat, ends at a fixed time (needs +reserve)
  extend <key> <token> --duration-ms N    move a reservation's end later, never earlier
  request <key> <token> [--reason TEXT --need-ms N --actor ... --kind ...]   a waiter asks the owner for a turn
  decline <key> <token> --to <token> [--note TEXT]   the owner declines a waiter's request
  requests [--prefix P]              open requests, oldest first (needs +break)
  break <key> [--token <t>] [--then <token>]
                                     end the hold of anyone, a lease or a reservation, and say who goes next (needs +break).
                                     --token ends it only if <t> still owns the key, so a retry cannot end the next one
  observe <key> [--actor ... --window MS --fields a,b]   stays and renews
  reprioritize <key> <token> [--urgency high] [--actor ...]
  set-policy <prefix> [--cutin-cap-ms N] [--age-to-high-ms N] [--reserve-max-total-ms N] | --remove
  outcome <idempotency-key>
  ping
  dev [--manual-clock]               run a throwaway dibsd --dev
  scan [DIR] [--out FILE]            list write paths and propose a key map (heuristic)
  lint [DIR] [--warn-only]           fail when a write route has no hold or no version check (CI, any editor)
  init [DIR]                         write the Dibs rules into AGENTS.md and a skill

Environment: DIBS_ADDR, DIBS_ACTOR, DIBS_ACTOR_KIND, DIBSD_BIN (for `dev`).
A server run with --auth-file needs the client secret: --secret-file FILE or $DIBS_SECRET. A server run with
--tls-cert needs --tls-ca FILE (or $DIBS_TLS_CA), the CA that signed its certificate; --tls-cert and --tls-key
send a client certificate for --tls-client-ca.
--hold runs CMD while owning the key, renewing the lease, with DIBS_KEY,
DIBS_TOKEN (a fencing token) and DIBS_ADDR set; messages go to stderr.
Exit codes: 0 ok, 1 server error, 2 usage, 3 cannot reach dibsd, 4 busy,
70 lease lost during --hold, 75 --wait-timeout.
";

fn fail(code: i32, msg: impl AsRef<str>) -> ! {
    eprintln!("dibs: {}", msg.as_ref());
    std::process::exit(code);
}

fn usage_err(msg: impl AsRef<str>) -> ! {
    fail(EXIT_USAGE, format!("{} (try `dibs --help`)", msg.as_ref()))
}

// ---------------------------------------------------------------- arguments

const BOOL_FLAGS: &[&str] = &[
    "json",
    "warn-only",
    "wait",
    "no-wait",
    "hold",
    "remove",
    "manual-clock",
    "help",
];

#[derive(Default)]
struct Args {
    pos: Vec<String>,
    flags: HashMap<String, String>,
    bools: HashSet<String>,
    /// Everything after a bare `--`.
    rest: Vec<String>,
}

impl Args {
    fn parse(argv: impl IntoIterator<Item = String>) -> Args {
        let mut a = Args::default();
        let mut it = argv.into_iter();
        while let Some(arg) = it.next() {
            if arg == "--" {
                a.rest = it.by_ref().collect();
                break;
            }
            if arg == "-h" {
                a.bools.insert("help".into());
            } else if let Some(name) = arg.strip_prefix("--") {
                if let Some((n, v)) = name.split_once('=') {
                    a.flags.insert(n.into(), v.into());
                } else if BOOL_FLAGS.contains(&name) {
                    a.bools.insert(name.into());
                } else {
                    let Some(v) = it.next() else {
                        usage_err(format!("--{name} needs a value"));
                    };
                    a.flags.insert(name.into(), v);
                }
            } else {
                a.pos.push(arg);
            }
        }
        a
    }

    fn flag(&self, name: &str) -> Option<&str> {
        self.flags.get(name).map(String::as_str)
    }

    fn has(&self, name: &str) -> bool {
        self.bools.contains(name)
    }

    fn num(&self, name: &str) -> Option<u64> {
        self.flag(name).map(|v| {
            v.parse()
                .unwrap_or_else(|_| usage_err(format!("--{name} needs a number, got {v:?}")))
        })
    }

    fn list(&self, name: &str) -> Option<Vec<String>> {
        self.flag(name).map(|v| {
            v.split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
    }

    /// Positional argument `i`, named for the error message.
    fn arg(&self, i: usize, what: &str) -> &str {
        self.pos
            .get(i)
            .map(String::as_str)
            .unwrap_or_else(|| usage_err(format!("missing <{what}>")))
    }

    fn token(&self, i: usize) -> u64 {
        let t = self.arg(i, "token");
        t.parse()
            .unwrap_or_else(|_| usage_err(format!("<token> must be a number, got {t:?}")))
    }

    fn window(&self) -> u64 {
        self.num("window").unwrap_or(DEFAULT_WINDOW_MS)
    }

    fn actor(&self) -> Value {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let id = self
            .flag("actor")
            .map(str::to_owned)
            .or_else(|| env("DIBS_ACTOR"))
            .unwrap_or_else(|| {
                let user = env("USER").or_else(|| env("USERNAME")).unwrap_or_default();
                format!("cli:{user}")
            });
        let kind = self
            .flag("kind")
            .map(str::to_owned)
            .or_else(|| env("DIBS_ACTOR_KIND"))
            .unwrap_or_else(|| "code".into());
        let mut actor = json!({"id": id, "kind": kind});
        if let Some(p) = self.flag("principal") {
            actor["principal"] = json!(p);
        }
        actor
    }

    /// `{version, fields}` when `--version` was given.
    fn change(&self) -> Option<Value> {
        self.flag("version")
            .map(|v| json!({"version": v, "fields": self.list("fields").unwrap_or_default()}))
    }
}

// --------------------------------------------------------------- connection

enum Msg {
    Line(Value),
    Timeout,
    Closed,
}

struct Conn {
    wr: Box<dyn Write + Send>,
    rx: Receiver<Value>,
    /// Events that arrived while waiting for a reply.
    pending: VecDeque<Value>,
    next_id: u64,
}

impl Conn {
    /// `spec` is one address or a comma-separated list (a cluster's client
    /// addresses). On a cluster this connects to the leader: it asks each node
    /// who leads (`ping`), follows the hint, and waits up to 10 s for an
    /// election. A single `dibsd` has no role and is used as it is.
    fn connect(spec: &str) -> std::io::Result<Conn> {
        Conn::connect_with(spec, Duration::from_secs(10), false)
    }

    /// For reads, which need no leader (rule 10: reads never depend on Dibs
    /// being fully up): prefer the leader for a moment, then take any node
    /// that answers, possibly a follower with slightly stale state.
    fn connect_for_read(spec: &str) -> std::io::Result<Conn> {
        Conn::connect_with(spec, Duration::from_millis(1500), true)
    }

    fn connect_with(spec: &str, wait: Duration, any_node: bool) -> std::io::Result<Conn> {
        let addrs: Vec<&str> = spec
            .split(',')
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .collect();
        let deadline = Instant::now() + wait;
        let mut last = std::io::Error::other("no address given");
        let mut fallback: Option<Conn> = None;
        loop {
            for a in &addrs {
                let mut c = match Conn::open(a) {
                    Ok(c) => c,
                    Err(e) => {
                        last = e;
                        continue;
                    }
                };
                let Ok(p) = c.call(json!({"op": "ping"})) else {
                    continue;
                };
                if any_node && fallback.is_none() {
                    if let Ok(f) = Conn::open(a) {
                        fallback = Some(f);
                    }
                }
                match (p["role"].as_str(), p["leader"].as_str()) {
                    (None | Some("leader"), _) => return Ok(c),
                    (_, Some(l)) => match Conn::open(l) {
                        Ok(c) => return Ok(c),
                        Err(e) => last = e,
                    },
                    _ => last = std::io::Error::other("no leader elected yet"),
                }
            }
            if Instant::now() >= deadline {
                return fallback.ok_or(last);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn open(addr: &str) -> std::io::Result<Conn> {
        let (wr, rx) = secure::open(addr)?;
        let mut c = Conn {
            wr,
            rx,
            pending: VecDeque::new(),
            next_id: 0,
        };
        if let Some(secret) = secure::secret() {
            // The first request on a connection. A refusal is a setup mistake, so no retrying.
            match c.call(json!({"op": "auth", "token": secret})) {
                Ok(r) if r["result"] == "error" => fail(
                    EXIT_ERROR,
                    format!(
                        "{addr} refused the secret: {}",
                        r["code"].as_str().unwrap_or("error")
                    ),
                ),
                Ok(_) => {}
                Err(e) => return Err(std::io::Error::other(e)),
            }
        }
        Ok(c)
    }

    fn connect_or_die(addr: &str) -> Conn {
        Conn::connect(addr).unwrap_or_else(|e| unreachable(addr, &e))
    }

    /// Send a request and wait for its reply. A `rate_limited` reply means dibsd did not run it, so wait as long as it
    /// says (10 ms to 2 s, a little jittered) and send it again, for up to `CALL_TIMEOUT`.
    fn call(&mut self, req: Value) -> Result<Value, String> {
        let end = Instant::now() + CALL_TIMEOUT;
        loop {
            let r = self.call_once(req.clone())?;
            if r.get("code").and_then(Value::as_str) != Some("rate_limited") {
                return Ok(r);
            }
            let ms = r
                .get("retry_after_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .clamp(10, 2000);
            let jitter = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos() as u64)
                % (ms / 4 + 1);
            let wait = Duration::from_millis(ms + jitter);
            if Instant::now() + wait >= end {
                return Ok(r);
            }
            std::thread::sleep(wait);
        }
    }

    fn call_once(&mut self, mut req: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        req["id"] = json!(id);
        let mut line = req.to_string();
        line.push('\n');
        self.wr
            .write_all(line.as_bytes())
            .map_err(|e| format!("write failed: {e}"))?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(v) if v.get("id").and_then(Value::as_u64) == Some(id) => return Ok(v),
                Ok(v) => self.pending.push_back(v),
                Err(RecvTimeoutError::Timeout) => return Err("timed out waiting for dibsd".into()),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("connection closed by dibsd".into())
                }
            }
        }
    }

    /// Like `call`, but a failure ends the program (fail closed). So does a
    /// cluster that cannot take the request: `not_leader` (the leader changed
    /// under us) or `unavailable` (no quorum; the outcome is unknown).
    fn call_or_die(&mut self, req: Value) -> Value {
        let r = self.call(req).unwrap_or_else(|e| fail(EXIT_UNAVAILABLE, e));
        refuse_if_unavailable(&r);
        r
    }

    /// `call_or_die`, but `None` on `not_leader` so the caller can reconnect.
    fn call_or_die_unless_not_leader(&mut self, req: Value) -> Option<Value> {
        let r = self.call(req).unwrap_or_else(|e| fail(EXIT_UNAVAILABLE, e));
        if r["code"] == "not_leader" {
            std::thread::sleep(Duration::from_millis(300));
            return None;
        }
        refuse_if_unavailable(&r);
        Some(r)
    }

    fn next(&mut self, wait: Duration) -> Msg {
        if let Some(v) = self.pending.pop_front() {
            return Msg::Line(v);
        }
        match self.rx.recv_timeout(wait) {
            Ok(v) => Msg::Line(v),
            Err(RecvTimeoutError::Timeout) => Msg::Timeout,
            Err(RecvTimeoutError::Disconnected) => Msg::Closed,
        }
    }
}

fn unreachable(addr: &str, e: &std::io::Error) -> ! {
    fail(
        EXIT_UNAVAILABLE,
        format!("cannot reach dibsd at {addr}: {e} (start one, or try `dibs dev`)"),
    )
}

// ------------------------------------------------------------------- output

#[derive(Clone, Copy)]
struct Out {
    json: bool,
    /// Chatter goes to stderr (`--hold`, so the command's stdout stays clean).
    err: bool,
}

impl Out {
    fn line(&self, s: &str) {
        let r = if self.err {
            writeln!(std::io::stderr(), "{s}")
        } else {
            writeln!(std::io::stdout().lock(), "{s}")
        };
        if r.is_err() {
            // Reader went away (`dibs watch | head -1`).
            std::process::exit(0);
        }
    }

    fn reply(&self, key: &str, v: &Value, now: Option<u64>) {
        if self.json {
            self.line(&v.to_string());
        } else {
            self.line(&fmt_reply(key, v, now));
        }
    }

    fn event(&self, v: &Value) {
        if self.json {
            self.line(&v.to_string());
        } else {
            self.line(&fmt_event(v));
        }
    }
}

fn compact(x: &Value) -> String {
    match x {
        Value::String(s) => s.clone(),
        _ => x.to_string(),
    }
}

fn fmt_fields(v: &Value, skip: &[&str]) -> String {
    v.as_object()
        .map(|m| {
            m.iter()
                .filter(|(k, _)| !skip.contains(&k.as_str()))
                .map(|(k, x)| format!("{k}={}", compact(x)))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

fn fmt_event(e: &Value) -> String {
    let name = e["event"].as_str().unwrap_or("?");
    let seq = e["seq"].as_u64().unwrap_or(0);
    let key = e["key"].as_str().unwrap_or("");
    let rest = fmt_fields(e, &["event", "seq", "key"]);
    format!("#{seq} {name} {key} {rest}").trim_end().to_owned()
}

fn fmt_reply(key: &str, v: &Value, now: Option<u64>) -> String {
    match v["result"].as_str().unwrap_or("?") {
        "status" => fmt_status(key, v, now),
        "requests" => fmt_requests(v),
        "error" => {
            let msg = v["message"].as_str().map(|m| format!(" ({m})"));
            let hint = v["hint"].as_str().map(|h| {
                format!(
                    "
  hint: {h}"
                )
            });
            format!(
                "error {}{}{}",
                v["code"].as_str().unwrap_or("?"),
                msg.unwrap_or_default(),
                hint.unwrap_or_default()
            )
        }
        r => format!("{r} {}", fmt_fields(v, &["id", "result"]))
            .trim_end()
            .to_owned(),
    }
}

fn actor_str(claim: &Value) -> String {
    let a = &claim["actor"];
    match a {
        Value::String(s) => s.clone(),
        _ => format!(
            "{} ({})",
            a["id"].as_str().unwrap_or("?"),
            a["kind"].as_str().unwrap_or("?")
        ),
    }
}

fn expiry(claim: &Value, now: Option<u64>) -> String {
    if claim.get("reservation").is_some_and(|r| r.is_object()) {
        let left = match (claim["expires_at"].as_u64(), now) {
            (Some(at), Some(now)) => format!("ends in {} ms", at.saturating_sub(now)),
            (Some(at), None) => format!("ends at {at}"),
            _ => "end unknown".into(),
        };
        return format!(", reserved for offline editing (no heartbeat), {left}");
    }
    match (claim["expires_at"].as_u64(), now) {
        (Some(at), Some(now)) if at >= now => format!(", lease ends in {} ms", at - now),
        (Some(at), Some(now)) => format!(", lease lapsed {} ms ago", now - at),
        (Some(at), None) => format!(", expires_at={at}"),
        _ => String::new(),
    }
}

/// One request in a line: who, why, how long they need.
fn fmt_request(r: &Value) -> String {
    let mut s = format!("by {}", r["actor"].as_str().unwrap_or("?"));
    if let Some(t) = r["reason"].as_str() {
        s += &format!(", \"{t}\"");
    }
    if let Some(n) = r["need_ms"].as_u64() {
        s += &format!(", needs {n} ms");
    }
    s
}

fn fmt_requests(v: &Value) -> String {
    let list = v["requests"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if list.is_empty() {
        return "no open requests".into();
    }
    list.iter()
        .map(|q| {
            let owner = match q["owner"].as_str() {
                Some(o) => format!("held by {o}"),
                None => "no owner".into(),
            };
            let left = q["reserved_ms_left"]
                .as_u64()
                .map(|n| format!(", reservation ends in {n} ms"))
                .unwrap_or_default();
            format!(
                "{}: waiter {} token {} {} ({owner}{left})",
                q["key"].as_str().unwrap_or("?"),
                q["waiter"].as_str().unwrap_or("?"),
                q["token"],
                fmt_request(&q["request"]),
            )
        })
        .collect::<Vec<_>>()
        .join(
            "
",
        )
}

fn fmt_status(key: &str, v: &Value, now: Option<u64>) -> String {
    let Some(rec) = v.get("record").filter(|r| !r.is_null()) else {
        return format!("{key}: idle");
    };
    let mut s = match rec.get("owner").filter(|o| !o.is_null()) {
        Some(o) => format!(
            "{key}: held by {}, token {}{}{}",
            actor_str(o),
            o["token"],
            if o["acked"] == json!(false) {
                " (granted, awaiting ack)"
            } else {
                ""
            },
            expiry(o, now)
        ),
        None => format!("{key}: no owner"),
    };
    if let Some(d) = rec.get("suspended").filter(|d| !d.is_null()) {
        s += &format!("\n  delegated away: {}, token {}", actor_str(d), d["token"]);
    }
    for (i, q) in v["queue"].as_array().into_iter().flatten().enumerate() {
        s += &format!(
            "\n  {}. {} token {} [{}, {}] why={}",
            i + 1,
            actor_str(q),
            q["token"],
            q["class"].as_str().unwrap_or("?"),
            q["effective"].as_str().unwrap_or("?"),
            q["why"].as_str().unwrap_or("?")
        );
        if let Some(r) = q.get("request").filter(|r| r.is_object()) {
            s += &format!(
                "
     asks for a turn: {}",
                fmt_request(r)
            );
        }
    }
    for w in rec["viewers"].as_array().into_iter().flatten() {
        s += &format!("\n  viewing: {} token {}", actor_str(w), w["token"]);
    }
    if let Some(ver) = rec["version"].as_str() {
        s += &format!("\n  last version: {ver}");
    }
    s
}

// ----------------------------------------------------------------- commands

/// Exit `EXIT_UNAVAILABLE` if the reply says the cluster cannot take the request.
fn refuse_if_unavailable(r: &Value) {
    if r["result"] == "error" && matches!(r["code"].as_str(), Some("not_leader" | "unavailable")) {
        let why = if r["code"] == "unavailable" {
            "no quorum; the command may or may not have been applied (check `dibs status`)"
        } else {
            "the leader changed; retry"
        };
        fail(
            EXIT_UNAVAILABLE,
            format!("dibsd cannot take this now: {why}"),
        );
    }
}

/// Send one request, print the reply, return the exit code. A `not_leader`
/// (an election between connecting and sending) is retried on the new leader.
fn one_shot(addr: &str, out: Out, key: &str, req: Value) -> i32 {
    let read = matches!(
        req["op"].as_str(),
        Some("status" | "status_many" | "outcome")
    );
    let mut tries = 0;
    let (mut conn, reply) = loop {
        let mut conn = if read {
            Conn::connect_for_read(addr).unwrap_or_else(|e| unreachable(addr, &e))
        } else {
            Conn::connect_or_die(addr)
        };
        let reply = conn.call_or_die_unless_not_leader(req.clone());
        match reply {
            Some(r) => break (conn, r),
            None if tries < 3 => tries += 1,
            None => fail(EXIT_UNAVAILABLE, "dibsd has no stable leader"),
        }
    };
    let now = if reply["result"] == "status" && !out.json {
        conn.call(json!({"op": "ping"}))
            .ok()
            .and_then(|p| p["now"].as_u64())
    } else {
        None
    };
    out.reply(key, &reply, now);
    exit_code(&reply)
}

fn exit_code(reply: &Value) -> i32 {
    match reply["result"].as_str() {
        Some("error") => EXIT_ERROR,
        Some("busy") => EXIT_BUSY,
        _ => 0,
    }
}

fn acquire_request(key: &str, a: &Args) -> Value {
    let mut req = json!({
        "op": "acquire", "key": key, "actor": a.actor(), "window_ms": a.window(),
    });
    for f in ["class", "urgency"] {
        if let Some(v) = a.flag(f) {
            req[f] = json!(v);
        }
    }
    if let Some(i) = a.list("intent") {
        req["intent"] = json!(i);
    }
    if a.has("no-wait") {
        req["wait"] = json!(false);
    }
    req
}

fn is_event(v: &Value, name: &str, token: u64) -> bool {
    v["event"] == name && v["token"].as_u64() == Some(token)
}

/// `acquire --wait` / `--hold`: queue if needed, wait for the grant, ack it.
/// Returns the connection and our token with the key owned.
fn acquire_and_wait(addr: &str, key: &str, a: &Args, out: Out) -> (Conn, u64) {
    let mut conn = Conn::connect_or_die(addr);
    let reply = conn.call_or_die(acquire_request(key, a));
    out.reply(key, &reply, None);
    if exit_code(&reply) != 0 {
        std::process::exit(exit_code(&reply));
    }
    let token = reply["token"].as_u64().unwrap_or(0);
    if reply["result"] == "queued" {
        let deadline = a
            .num("wait-timeout")
            .map(|ms| Instant::now() + Duration::from_millis(ms));
        loop {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                let _ = conn.call(json!({"op": "leave", "key": key, "token": token}));
                fail(
                    EXIT_TIMEOUT,
                    "timed out waiting for the key; left the queue",
                );
            }
            match conn.next(Duration::from_millis(250)) {
                Msg::Line(e) if e.get("event").is_some() => {
                    out.event(&e);
                    if is_event(&e, "granted", token) {
                        break;
                    }
                    if is_event(&e, "ended", token) {
                        fail(
                            EXIT_ERROR,
                            format!("claim ended while queued: {}", e["reason"]),
                        );
                    }
                }
                Msg::Line(_) | Msg::Timeout => {}
                Msg::Closed => fail(EXIT_UNAVAILABLE, "connection closed by dibsd"),
            }
        }
        // A grant must be acknowledged with a renew (rule 5).
        let ack = conn.call_or_die(json!({"op": "renew", "key": key, "token": token}));
        out.reply(key, &ack, None);
        if ack["result"] == "error" {
            std::process::exit(EXIT_ERROR);
        }
    }
    (conn, token)
}

fn cmd_acquire(addr: &str, a: &Args, json_out: bool) -> i32 {
    let key = a.arg(0, "key");
    let hold = a.has("hold");
    if a.has("no-wait") && (hold || a.has("wait")) {
        usage_err("--no-wait cannot be combined with --wait or --hold");
    }
    if !hold && !a.has("wait") {
        let out = Out {
            json: json_out,
            err: false,
        };
        return one_shot(addr, out, key, acquire_request(key, a));
    }
    if hold && a.rest.is_empty() {
        usage_err("--hold needs a command after `--`, e.g. dibs acquire k --hold -- make deploy");
    }
    let out = Out {
        json: json_out,
        err: hold,
    };
    let (mut conn, token) = acquire_and_wait(addr, key, a, out);
    if !hold {
        // Granted and acknowledged. The lease keeps running: renew or release
        // it with other commands, or use --hold to have dibs do that.
        return 0;
    }

    let mut cmd = Command::new(&a.rest[0]);
    cmd.args(&a.rest[1..])
        .env("DIBS_KEY", key)
        .env("DIBS_TOKEN", token.to_string())
        .env("DIBS_ADDR", addr);
    secure::export(&mut cmd);
    let mut child = cmd.spawn().unwrap_or_else(|e| {
        let _ = conn.call(json!({"op": "leave", "key": key, "token": token}));
        fail(EXIT_ERROR, format!("cannot run {}: {e}", a.rest[0]))
    });
    let every = Duration::from_millis((a.window() / 3).max(10));
    let mut next_renew = Instant::now() + every;
    let lost = |child: &mut std::process::Child, why: String| -> ! {
        let _ = child.kill();
        let _ = child.wait();
        fail(EXIT_LOST, format!("lease lost, command stopped: {why}"));
    };
    let status = loop {
        if let Ok(Some(st)) = child.try_wait() {
            break st;
        }
        if Instant::now() >= next_renew {
            match conn.call(json!({"op": "renew", "key": key, "token": token})) {
                Ok(r) if r["result"] == "error" => lost(&mut child, compact(&r["code"])),
                Ok(_) => next_renew = Instant::now() + every,
                Err(e) => lost(&mut child, e),
            }
        }
        let until = next_renew.saturating_duration_since(Instant::now());
        match conn.next(until.min(POLL)) {
            Msg::Line(e) if e.get("event").is_some() => {
                out.event(&e);
                if is_event(&e, "ended", token) {
                    lost(&mut child, format!("claim ended: {}", e["reason"]));
                }
            }
            Msg::Closed => lost(&mut child, "connection closed by dibsd".into()),
            _ => {}
        }
    };
    let code = status.code().unwrap_or(EXIT_ERROR);
    let mut rel = json!({"op": "release", "key": key, "token": token});
    // Report the change only when the command succeeded.
    if let Some(ch) = a.change().filter(|_| code == 0) {
        rel["change"] = ch;
    }
    if let Some(ik) = a.flag("idempotency-key") {
        rel["idempotency_key"] = json!(ik);
    }
    match conn.call(rel) {
        Ok(r) => out.reply(key, &r, None),
        Err(e) => eprintln!("dibs: release failed: {e} (the lease will lapse)"),
    }
    code
}

fn cmd_observe(addr: &str, a: &Args, json_out: bool) -> i32 {
    let key = a.arg(0, "key");
    let out = Out {
        json: json_out,
        err: false,
    };
    let mut conn = Conn::connect_or_die(addr);
    let mut req = json!({"op": "observe", "key": key, "actor": a.actor(), "window_ms": a.window()});
    if let Some(f) = a.list("fields") {
        req["fields"] = json!(f);
    }
    let reply = conn.call_or_die(req);
    out.reply(key, &reply, None);
    if reply["result"] == "error" {
        return EXIT_ERROR;
    }
    let token = reply["token"].as_u64().unwrap_or(0);
    let every = Duration::from_millis((a.window() / 3).max(10));
    let mut next_renew = Instant::now() + every;
    // Runs until interrupted; an unrenewed viewer expires on the server.
    loop {
        if Instant::now() >= next_renew {
            match conn.call(json!({"op": "renew", "key": key, "token": token})) {
                Ok(r) if r["result"] == "error" => {
                    out.reply(key, &r, None);
                    return EXIT_ERROR;
                }
                Ok(_) => next_renew = Instant::now() + every,
                Err(e) => fail(EXIT_UNAVAILABLE, e),
            }
        }
        match conn.next(next_renew.saturating_duration_since(Instant::now())) {
            Msg::Line(e) if e.get("event").is_some() => out.event(&e),
            Msg::Closed => fail(EXIT_UNAVAILABLE, "connection closed by dibsd"),
            _ => {}
        }
    }
}

/// Stream a key's events. Reconnects with `since` = last seen `seq`, so a
/// dropped connection replays the missed `changed` events (rule 8).
fn cmd_watch(addr: &str, a: &Args, json_out: bool) -> i32 {
    let key = a.arg(0, "key");
    let out = Out {
        json: json_out,
        err: false,
    };
    let mut last = a.num("since");
    let mut first = true;
    loop {
        let mut conn = if first {
            Conn::connect_or_die(addr)
        } else {
            match Conn::connect(addr) {
                Ok(c) => c,
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            }
        };
        first = false;
        let mut req = json!({"op": "watch", "key": key});
        if let Some(s) = last {
            req["since"] = json!(s);
        }
        if let Ok(reply) = conn.call(req) {
            match reply["result"].as_str() {
                Some("error") => {
                    out.reply(key, &reply, None);
                    return EXIT_ERROR;
                }
                Some("gap") => {
                    // The log no longer reaches back: the caller re-reads its data.
                    out.reply(key, &reply, None);
                    last = reply["seq"].as_u64().or(last);
                }
                _ if !out.json => out.line(&format!("watching {key}")),
                _ => {}
            }
            loop {
                match conn.next(Duration::from_secs(3600)) {
                    Msg::Line(e) if e.get("event").is_some() => {
                        out.event(&e);
                        last = e["seq"].as_u64().max(last);
                    }
                    Msg::Closed => break,
                    _ => {}
                }
            }
        }
        eprintln!("dibs: connection lost, reconnecting");
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn find_dibsd() -> PathBuf {
    if let Some(p) = std::env::var_os("DIBSD_BIN") {
        return p.into();
    }
    let name = format!("dibsd{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join(&name)))
        .filter(|p| p.exists())
        .unwrap_or_else(|| name.into())
}

fn cmd_dev(a: &Args) -> i32 {
    let bin = find_dibsd();
    let mut cmd = Command::new(&bin);
    cmd.arg("--dev").stdin(Stdio::null());
    if a.has("manual-clock") {
        cmd.arg("--manual-clock");
    }
    cmd.args(&a.rest);
    match cmd.status() {
        Ok(st) => st.code().unwrap_or(EXIT_ERROR),
        Err(e) => fail(EXIT_ERROR, format!("cannot run {}: {e}", bin.display())),
    }
}

fn dir_arg(a: &Args) -> PathBuf {
    let dir = PathBuf::from(a.pos.first().map_or(".", String::as_str));
    if !dir.is_dir() {
        fail(EXIT_USAGE, format!("{}: not a directory", dir.display()));
    }
    dir
}

fn cmd_scan(a: &Args, json_out: bool) -> i32 {
    let hits = scan::scan(&dir_arg(a));
    let text = if json_out {
        scan::render_json(&hits)
    } else {
        scan::render_md(&hits)
    };
    match a.flag("out") {
        Some(path) => {
            if let Err(e) = std::fs::write(
                path,
                format!(
                    "{}
",
                    text.trim_end()
                ),
            ) {
                fail(EXIT_ERROR, format!("{path}: {e}"));
            }
            eprintln!("wrote {path} ({} write path(s))", hits.len());
        }
        None => println!("{text}"),
    }
    0
}

fn cmd_lint(a: &Args, json_out: bool) -> i32 {
    let findings = lint::lint(&scan::scan(&dir_arg(a)));
    if json_out {
        println!("{}", lint::render_json(&findings));
    } else {
        print!("{}", lint::render_text(&findings));
    }
    if findings.is_empty() {
        eprintln!("dibs lint: no findings");
        0
    } else {
        eprintln!(
            "dibs lint: {} finding(s). Fix them, or write `{}: why` on the route to exempt it.",
            findings.len(),
            scan::IGNORE
        );
        if a.has("warn-only") {
            0
        } else {
            EXIT_ERROR
        }
    }
}

fn cmd_init(a: &Args) -> i32 {
    match init::init(&dir_arg(a)) {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            println!("next: run `dibs scan` and read .claude/skills/dibs-integrate/SKILL.md");
            0
        }
        Err(e) => fail(EXIT_ERROR, format!("init: {e}")),
    }
}

fn main() {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        print!("{USAGE}");
        std::process::exit(EXIT_USAGE);
    }
    let cmd = argv.remove(0);
    if matches!(cmd.as_str(), "-h" | "--help" | "help") {
        print!("{USAGE}");
        return;
    }
    if matches!(cmd.as_str(), "-V" | "--version" | "version") {
        println!("dibs {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    // Global flags may come before or after the command: re-parse together.
    argv.insert(0, cmd);
    let a = Args::parse(argv);
    if a.has("help") {
        print!("{USAGE}");
        return;
    }
    if let Err(e) = secure::configure(&|n| a.flag(n).map(str::to_owned)) {
        usage_err(e);
    }
    let addr = a
        .flag("addr")
        .map(str::to_owned)
        .or_else(|| std::env::var("DIBS_ADDR").ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| DEFAULT_ADDR.into());
    let json_out = a.has("json");
    // The command is the first positional; the rest shift down by one.
    let mut a = a;
    if a.pos.is_empty() {
        usage_err("missing command");
    }
    let cmd = a.pos.remove(0);
    let out = Out {
        json: json_out,
        err: false,
    };
    let code = match cmd.as_str() {
        "status" => {
            let key = a.arg(0, "key");
            one_shot(&addr, out, key, json!({"op": "status", "key": key}))
        }
        "status-many" => {
            if a.pos.is_empty() {
                usage_err("missing <key>...");
            }
            one_shot(&addr, out, "", json!({"op": "status_many", "keys": a.pos}))
        }
        "watch" => cmd_watch(&addr, &a, json_out),
        "acquire" => cmd_acquire(&addr, &a, json_out),
        "renew" | "leave" => {
            let key = a.arg(0, "key");
            let req = json!({"op": cmd, "key": key, "token": a.token(1)});
            one_shot(&addr, out, key, req)
        }
        "release" => {
            let key = a.arg(0, "key");
            let mut req = json!({"op": "release", "key": key, "token": a.token(1)});
            if let Some(ch) = a.change() {
                req["change"] = ch;
            }
            if let Some(ik) = a.flag("idempotency-key") {
                req["idempotency_key"] = json!(ik);
            }
            one_shot(&addr, out, key, req)
        }
        "delegate" => {
            let key = a.arg(0, "key");
            let to = a
                .num("to")
                .unwrap_or_else(|| usage_err("delegate needs --to <waiter token>"));
            let req = json!({"op": "delegate", "key": key, "token": a.token(1), "to": to});
            one_shot(&addr, out, key, req)
        }
        "reserve" | "extend" => {
            let key = a.arg(0, "key");
            let ms = a
                .num("duration-ms")
                .unwrap_or_else(|| usage_err(format!("{cmd} needs --duration-ms N")));
            let req = json!({"op": cmd, "key": key, "token": a.token(1), "duration_ms": ms});
            one_shot(&addr, out, key, req)
        }
        "break" => {
            let key = a.arg(0, "key");
            // With --token only that owner's hold is ended: a different op, so a server that lacks it says so.
            let mut req = json!({"op": "break", "key": key});
            if let Some(t) = a.num("token") {
                req["op"] = json!("break_owner");
                req["token"] = json!(t);
            }
            if let Some(t) = a.num("then") {
                req["then"] = json!(t);
            }
            one_shot(&addr, out, key, req)
        }
        "request" => {
            let key = a.arg(0, "key");
            let mut req = json!({
                "op": "request_turn", "key": key, "token": a.token(1), "actor": a.actor(),
            });
            if let Some(t) = a.flag("reason") {
                req["reason"] = json!(t);
            }
            if let Some(n) = a.num("need-ms") {
                req["need_ms"] = json!(n);
            }
            one_shot(&addr, out, key, req)
        }
        "decline" => {
            let key = a.arg(0, "key");
            let to = a
                .num("to")
                .unwrap_or_else(|| usage_err("decline needs --to <waiter token>"));
            let mut req = json!({"op": "decline_turn", "key": key, "token": a.token(1), "to": to});
            if let Some(t) = a.flag("note") {
                req["note"] = json!(t);
            }
            one_shot(&addr, out, key, req)
        }
        "requests" => {
            let mut req = json!({"op": "requests"});
            if let Some(p) = a.flag("prefix") {
                req["prefix"] = json!(p);
            }
            one_shot(&addr, out, "", req)
        }
        "observe" => cmd_observe(&addr, &a, json_out),
        "reprioritize" => {
            let key = a.arg(0, "key");
            let req = json!({
                "op": "reprioritize", "key": key, "token": a.token(1),
                "urgency": a.flag("urgency").unwrap_or("high"), "actor": a.actor(),
            });
            one_shot(&addr, out, key, req)
        }
        "set-policy" => {
            let prefix = a.arg(0, "prefix");
            let mut req = json!({"op": "set_policy", "prefix": prefix});
            if !a.has("remove") {
                let mut p = json!({});
                if let Some(n) = a.num("cutin-cap-ms") {
                    p["cutin_cap_ms"] = json!(n);
                }
                if let Some(n) = a.num("age-to-high-ms") {
                    p["age_to_high_ms"] = json!(n);
                }
                if let Some(n) = a.num("reserve-max-total-ms") {
                    p["reserve_max_total_ms"] = json!(n);
                }
                req["policy"] = p;
            }
            one_shot(&addr, out, prefix, req)
        }
        "outcome" => {
            let ik = a.arg(0, "idempotency-key");
            one_shot(
                &addr,
                out,
                ik,
                json!({"op": "outcome", "idempotency_key": ik}),
            )
        }
        "ping" => one_shot(&addr, out, "", json!({"op": "ping"})),
        "dev" => cmd_dev(&a),
        "scan" => cmd_scan(&a, json_out),
        "lint" => cmd_lint(&a, json_out),
        "init" => cmd_init(&a),
        other => usage_err(format!("unknown command {other:?}")),
    };
    std::process::exit(code);
}
