#![forbid(unsafe_code)]
//! `dibsd` — single-node server around `dibs-core`.
//!
//! Wire protocol: newline-delimited JSON over TCP (see `docs/protocol.md`).
//! Single node: state lives in memory; a snapshot is written atomically to
//! `--data` when it changed, and loaded on start.
//! Cluster (`--node-id` + `--peers`): every command is a Raft log entry
//! (ADR 0008); the engine is the same, driven by the replicated log.

use dibs_core::{wants, Command, Config, Engine, Event, Millis, Policy, Reply, Token};
use dibs_raft::openraft::async_runtime::watch::WatchReceiver;
use dibs_raft::openraft::errors::{ClientWriteError, LinearizableReadError, RaftError};
use dibs_raft::openraft::impls::ProgressResponder;
use dibs_raft::openraft::Instant;
use dibs_raft::openraft::ReadPolicy;
use dibs_raft::{
    serve_peers_info, LogStore, Node, NodeId, Origin, PeerInfo, Raft, Request, Response,
    StateMachine, TcpNetwork,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

mod admin;
mod audit;
mod auth;
mod guard;
mod tls;

type ConnId = u64;

/// Resource guards for what one client can make the server hold or read.
#[derive(Clone, Copy)]
struct Limits {
    /// Longest request line; a longer one closes the connection.
    max_line_bytes: usize,
    /// Most keys in one `status_many`.
    max_status_keys: usize,
    /// Accept `acquire_many` (ADR 0014). On by default; `--disable-acquire-many` turns it off. In a cluster the leader
    /// also needs every other member to say it can apply the entry (`Cluster::many_ok`).
    acquire_many: bool,
    /// Most keys one connection follows (`watch`, holding, waiting, `observe`).
    max_subscriptions: usize,
    /// Close a connection that sends nothing for this long; 0 = never.
    idle_timeout_ms: u64,
    /// A connection must send a request (with `--auth-file`: authenticate) within this long of connecting, or it is
    /// closed. Frees slots held by clients that connect and say nothing. 0 = no deadline.
    first_request_timeout_ms: u64,
    /// Bytes the server may hold for one connection that is not reading; past it the connection is closed.
    /// 0 = no limit.
    max_outbound_bytes: usize,
    /// Most client connections at once; past it a new one gets `too_many_connections` and is closed. 0 = no limit.
    max_connections: usize,
    /// The same for one remote address. 0 = no limit.
    max_connections_per_ip: usize,
    /// Requests per second one connection may send; past it a request gets `rate_limited`. 0 = no limit.
    max_requests_per_sec: u64,
    /// Requests a connection may send at once before the rate applies. 0 = one second's worth.
    request_burst: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_line_bytes: 1 << 20,
            max_status_keys: 1_000,
            acquire_many: true,
            max_subscriptions: 10_000,
            idle_timeout_ms: 0,
            first_request_timeout_ms: 15_000,
            max_outbound_bytes: 16 << 20,
            max_connections: 10_000,
            max_connections_per_ip: 0,
            max_requests_per_sec: 0,
            request_burst: 0,
        }
    }
}

struct Opts {
    limits: Limits,
    /// Credentials clients must present (`--auth-file`); none = open.
    auth: Option<Arc<auth::Auth>>,
    /// Shared secret for the Raft peer port (`--peer-secret-file`).
    peer_secret: Option<String>,
    /// Mutual TLS on the peer port: certificate, key and the CA all nodes' certificates are signed by.
    peer_tls: [Option<PathBuf>; 3],
    tls_cert: Option<PathBuf>,
    tls_key: Option<PathBuf>,
    tls_client_ca: Option<PathBuf>,
    /// How often (seconds) the certificate, key and CA files are checked for a change; 0 = never reload.
    tls_reload_secs: u64,
    listen: String,
    /// Plain-HTTP monitoring listener; off unless given.
    admin_listen: Option<String>,
    /// Audit log of grants, ends and delegations: a file, or `-` for stderr.
    audit_log: Option<String>,
    data: Option<PathBuf>,
    tick_ms: u64,
    snapshot_ms: u64,
    /// JSON file of `{prefix: policy}`; authoritative when given.
    policy: Option<PathBuf>,
    /// Test mode: ephemeral port, no data dir, no snapshots.
    dev: bool,
    /// Test-only clock that moves only through the `advance` op (needs `dev`).
    manual_clock: bool,
    /// Cluster: this node's id, every member (including this one), and whether
    /// to skip fsync on the Raft log (ADR 0008).
    node_id: Option<NodeId>,
    peers: BTreeMap<NodeId, Node>,
    no_flush: bool,
    /// Cluster: take a snapshot and purge the log every this many entries.
    snapshot_every: u64,
    config: Config,
}

/// `ID=PEER_ADDR@CLIENT_ADDR,...`
fn parse_peers(spec: &str) -> Result<BTreeMap<NodeId, Node>, String> {
    let mut m = BTreeMap::new();
    for part in spec.split(',').filter(|p| !p.is_empty()) {
        let bad = || format!("--peers: expected ID=PEER_ADDR@CLIENT_ADDR, got `{part}`");
        let (id, rest) = part.split_once('=').ok_or_else(bad)?;
        let (peer, client) = rest.split_once('@').ok_or_else(bad)?;
        let id = id.parse::<NodeId>().map_err(|_| bad())?;
        m.insert(id, Node::new(peer, client));
    }
    Ok(m)
}

fn parse_opts() -> Result<Opts, String> {
    let mut o = Opts {
        limits: Limits::default(),
        auth: None,
        peer_secret: None,
        peer_tls: [None, None, None],
        tls_cert: None,
        tls_key: None,
        tls_client_ca: None,
        tls_reload_secs: 30,
        listen: "127.0.0.1:7878".into(),
        admin_listen: None,
        audit_log: None,
        data: None,
        tick_ms: 50,
        snapshot_ms: 1_000,
        policy: None,
        dev: false,
        manual_clock: false,
        node_id: None,
        peers: BTreeMap::new(),
        no_flush: false,
        snapshot_every: 5_000,
        config: Config::default(),
    };
    let mut listen_given = false;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut val = || args.next().ok_or_else(|| format!("{flag} needs a value"));
        let num = |s: String| s.parse::<u64>().map_err(|e| format!("{flag}: {e}"));
        match flag.as_str() {
            "--listen" => {
                o.listen = val()?;
                listen_given = true;
            }
            "--auth-file" => {
                let path = val()?;
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("--auth-file {path}: {e}"))?;
                o.auth = Some(Arc::new(
                    auth::Auth::parse(&text).map_err(|e| format!("--auth-file {path}: {e}"))?,
                ));
            }
            "--peer-secret-file" => {
                let path = val()?;
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("--peer-secret-file {path}: {e}"))?;
                let secret = text.trim().to_owned();
                if secret.len() < auth::MIN_SECRET_LEN {
                    return Err(format!(
                        "--peer-secret-file {path}: the secret is shorter than {} characters",
                        auth::MIN_SECRET_LEN
                    ));
                }
                o.peer_secret = Some(secret);
            }
            "--peer-tls-cert" => o.peer_tls[0] = Some(val()?.into()),
            "--peer-tls-key" => o.peer_tls[1] = Some(val()?.into()),
            "--peer-tls-ca" => o.peer_tls[2] = Some(val()?.into()),
            "--tls-cert" => o.tls_cert = Some(val()?.into()),
            "--tls-key" => o.tls_key = Some(val()?.into()),
            "--tls-client-ca" => o.tls_client_ca = Some(val()?.into()),
            "--tls-reload-secs" => o.tls_reload_secs = num(val()?)?,
            "--dev" => o.dev = true,
            "--manual-clock" => o.manual_clock = true,
            "--data" => o.data = Some(val()?.into()),
            "--node-id" => o.node_id = Some(num(val()?)?),
            "--peers" => o.peers = parse_peers(&val()?)?,
            "--no-flush" => o.no_flush = true,
            "--admin-listen" => o.admin_listen = Some(val()?),
            "--audit-log" => o.audit_log = Some(val()?),
            "--snapshot-every" => o.snapshot_every = num(val()?)?,
            "--tick-ms" => o.tick_ms = num(val()?)?,
            "--snapshot-ms" => o.snapshot_ms = num(val()?)?,
            "--cutin-cap-ms" => o.config.cutin_cap_ms = num(val()?)?,
            "--age-to-high-ms" => o.config.age_to_high_ms = num(val()?)?,
            "--policy" => o.policy = Some(val()?.into()),
            "--outcome-ttl-ms" => o.config.outcome_ttl_ms = num(val()?)?,
            "--max-queue" => o.config.max_queue = num(val()?)? as usize,
            "--max-line-bytes" => o.limits.max_line_bytes = num(val()?)?.max(1) as usize,
            "--max-status-keys" => o.limits.max_status_keys = num(val()?)? as usize,
            "--disable-acquire-many" => o.limits.acquire_many = false,
            "--max-subscriptions" => o.limits.max_subscriptions = num(val()?)? as usize,
            "--max-outbound-bytes" => o.limits.max_outbound_bytes = num(val()?)? as usize,
            "--idle-timeout-ms" => o.limits.idle_timeout_ms = num(val()?)?,
            "--first-request-timeout-ms" => o.limits.first_request_timeout_ms = num(val()?)?,
            "--max-key-bytes" => o.config.max_key_bytes = num(val()?)? as usize,
            "--max-list-entries" => o.config.max_list_entries = num(val()?)? as usize,
            "--max-viewers" => o.config.max_viewers = num(val()?)? as usize,
            "--max-records" => o.config.max_records = num(val()?)? as usize,
            "--max-outcomes" => o.config.max_outcomes = num(val()?)? as usize,
            "--refuse-behind" => {
                o.config.refuse_behind = val()?
                    .split(',')
                    .filter(|w| !w.is_empty())
                    .map(str::to_owned)
                    .collect()
            }
            "--max-connections" => o.limits.max_connections = num(val()?)? as usize,
            "--max-connections-per-ip" => o.limits.max_connections_per_ip = num(val()?)? as usize,
            "--max-requests-per-sec" => o.limits.max_requests_per_sec = num(val()?)?,
            "--request-burst" => o.limits.request_burst = num(val()?)?,
            "--max-window-ms" => o.config.max_window_ms = num(val()?)?,
            "--reserve-max-ms" => o.config.reserve_max_ms = num(val()?)?,
            "--reserve-max-total-ms" => o.config.reserve_max_total_ms = num(val()?)?,
            "--request-ttl-ms" => o.config.request_ttl_ms = num(val()?)?,
            "--request-gap-ms" => o.config.request_gap_ms = num(val()?)?,
            "--max-reason-bytes" => o.config.max_reason_bytes = num(val()?)? as usize,
            "--event-queue-max" => o.config.event_queue_max = num(val()?)? as usize,
            "--change-log-len" => o.config.change_log_len = num(val()?)? as usize,
            "--change-log-ttl-ms" => o.config.change_log_ttl_ms = num(val()?)?,
            "-h" | "--help" => {
                println!(
                    "dibsd [--dev [--manual-clock]] [--listen ADDR] [--data DIR] [--tick-ms N] [--snapshot-ms N]\n      \
                     [--cutin-cap-ms N] [--outcome-ttl-ms N] [--max-queue N] [--event-queue-max N]\n      \
                     [--tls-cert FILE --tls-key FILE [--tls-client-ca FILE]] [--tls-reload-secs N] [--auth-file FILE] [--peer-secret-file FILE] [--peer-tls-cert FILE --peer-tls-key FILE --peer-tls-ca FILE] [--max-window-ms N] [--reserve-max-ms N] [--reserve-max-total-ms N] [--request-ttl-ms N] [--request-gap-ms N] [--max-reason-bytes N] [--max-line-bytes N] [--max-status-keys N] [--disable-acquire-many] [--max-subscriptions N] [--max-outbound-bytes N] [--idle-timeout-ms N] [--first-request-timeout-ms N] [--max-key-bytes N] [--max-list-entries N] [--max-viewers N] [--max-records N] [--max-outcomes N] [--refuse-behind INTENT,...] [--max-connections N] [--max-connections-per-ip N] [--max-requests-per-sec N] [--request-burst N]\n      \
                     [--change-log-len N] [--change-log-ttl-ms N]\n      \
                     [--age-to-high-ms N] [--policy FILE] [--admin-listen ADDR] [--audit-log FILE|-]\n      \
                     [--node-id N --peers ID=PEER@CLIENT,... --data DIR [--no-flush]]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown flag {other}")),
        }
    }
    let given = o.peer_tls.iter().filter(|p| p.is_some()).count();
    if given != 0 && given != 3 {
        return Err("--peer-tls-cert, --peer-tls-key and --peer-tls-ca go together".into());
    }
    if given == 3 && o.node_id.is_none() {
        return Err("--peer-tls-* need --node-id".into());
    }
    if o.tls_cert.is_some() != o.tls_key.is_some() {
        return Err("--tls-cert and --tls-key go together".into());
    }
    if o.tls_client_ca.is_some() && o.tls_cert.is_none() {
        return Err("--tls-client-ca needs --tls-cert and --tls-key".into());
    }
    if o.manual_clock && !o.dev {
        return Err("--manual-clock is only allowed together with --dev".into());
    }
    if o.manual_clock {
        o.config.resume_gap_ms = 0; // the test clock jumps by design
    }
    if let Some(me) = o.node_id {
        if o.dev {
            return Err("--node-id (cluster) cannot be combined with --dev".into());
        }
        if o.data.is_none() {
            return Err("a cluster node needs --data for its Raft log".into());
        }
        let Some(mine) = o.peers.get(&me) else {
            return Err(format!("--peers must include this node (id {me})"));
        };
        if !listen_given {
            o.listen = mine.client.clone();
        }
    } else if !o.peers.is_empty() || o.no_flush {
        return Err("--peers and --no-flush need --node-id".into());
    }
    if o.dev {
        if o.data.is_some() {
            return Err("--dev runs without a data dir; drop --data".into());
        }
        if !listen_given {
            o.listen = "127.0.0.1:0".into();
        }
    }
    Ok(o)
}

/// Server time in milliseconds: the wall clock read once at start, then advanced by the monotonic clock. An NTP step
/// or a manual change of the system clock (back or forward) cannot move it, so leases are never stretched or cut
/// short by one and time never goes backwards (ADR 0002). It drifts from the wall clock only as far as the two
/// clocks disagree in rate.
fn now_ms() -> Millis {
    static ANCHOR: std::sync::OnceLock<(Millis, std::time::Instant)> = std::sync::OnceLock::new();
    let (wall, start) = ANCHOR.get_or_init(|| {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as Millis)
            .unwrap_or(0);
        (wall, std::time::Instant::now())
    });
    wall + start.elapsed().as_millis() as Millis
}

/// The queue of lines waiting to be written to one client, with a bound on its size in bytes. A client that stops
/// reading would otherwise make the server hold every event for it, without limit.
#[derive(Clone)]
struct Outbox {
    tx: UnboundedSender<String>,
    /// Bytes queued and not yet taken by the writer.
    queued: Arc<AtomicUsize>,
    /// 0 = no limit.
    max: usize,
    /// Set once the limit was passed; the connection is being closed.
    overflowed: Arc<AtomicBool>,
    kick: Arc<tokio::sync::Notify>,
}

impl Outbox {
    /// Queue a line. `false` if it was dropped because the client is too far behind (the connection is closed).
    fn send(&self, line: String) -> bool {
        if self.overflowed.load(Ordering::Relaxed) {
            return false;
        }
        let now = self.queued.fetch_add(line.len() + 1, Ordering::Relaxed) + line.len() + 1;
        if self.max > 0 && now > self.max {
            if !self.overflowed.swap(true, Ordering::Relaxed) {
                self.kick.notify_one();
            }
            return false;
        }
        self.tx.send(line).is_ok()
    }
}

/// One command on its way into the Raft log, in the order the hub saw it.
struct Proposal {
    req: Request,
    /// Where to send an error if the log refuses it.
    reply: Option<(Outbox, Value)>,
}

struct Cluster {
    me: NodeId,
    raft: Raft,
    peers: BTreeMap<NodeId, Node>,
    sm: StateMachine,
    propose: UnboundedSender<Proposal>,
    /// For each optional feature (`dibs_raft::FEATURES`): when every other member last said it can apply it. The leader
    /// proposes such a command only while this is recent, so a member that still runs an older build never receives
    /// an entry it cannot read or would read differently.
    ready: Ready,
}

type Ready = Arc<Mutex<HashMap<&'static str, std::time::Instant>>>;

/// Whether every other member said, recently, that it can apply `feature`.
fn feature_fresh(ready: &Ready, feature: &str) -> bool {
    ready
        .lock()
        .unwrap()
        .get(feature)
        .is_some_and(|t| t.elapsed() < FEATURE_OK_FOR)
}

/// The optional feature (see `dibs_raft::FEATURES`) a command needs every member to have.
fn feature_for(cmd: &Command) -> Option<&'static str> {
    match cmd {
        Command::AcquireMany { .. } => Some("acquire_many"),
        Command::BreakOwner { .. } => Some("break_guard"),
        _ => None,
    }
}

impl Cluster {
    /// Whether the leader may propose a command that needs `feature` (a single node always may).
    fn can_apply_everywhere(&self, feature: &str) -> bool {
        self.peers.len() == 1 || feature_fresh(&self.ready, feature)
    }
}

/// How long a "every member can apply it" answer is good for.
const FEATURE_OK_FOR: Duration = Duration::from_secs(10);

/// A fingerprint of the engine settings every replica must share (FNV-1a over their JSON). Peers compare it; a
/// difference is reported, never acted on (ADR 0015, item 2).
fn config_fingerprint(c: &Config) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in serde_json::to_string(c).unwrap_or_default().bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// A difference of clocks between two nodes above this is worth a line in the log (ADR 0015, item 3).
const SKEW_WARN_MS: u64 = 1_000;

/// Ask every other member, every 2 s, which optional commands it can apply (an older build does not know the question
/// and says so), and compare its settings fingerprint and clock with ours. The comparison only feeds two gauges and a
/// log line; it never refuses anything.
async fn probe_features(
    me: NodeId,
    peers: BTreeMap<NodeId, Node>,
    security: dibs_raft::PeerSecurity,
    ok: Arc<Mutex<HashMap<&'static str, std::time::Instant>>>,
    hub: Arc<Mutex<Hub>>,
    mine: String,
) {
    let mut net = TcpNetwork::new(security);
    let (mut warned_skew, mut warned_cfg) = (false, 0u64);
    loop {
        let round_start = std::time::Instant::now();
        let mut all: Vec<&str> = dibs_raft::FEATURES.to_vec();
        let (mut skew, mut differ) = (0u64, 0u64);
        for (id, node) in peers.iter().filter(|(id, _)| **id != me) {
            let t0 = now_ms();
            let c = net.probe(*id, node).await;
            let t1 = now_ms();
            if let Some(c) = &c {
                if c.info.now_ms > 0 {
                    skew = skew.max(c.info.now_ms.abs_diff(t0 + (t1 - t0) / 2));
                }
                differ += u64::from(!c.info.config.is_empty() && c.info.config != mine);
            }
            all.retain(|f| {
                c.as_ref()
                    .is_some_and(|c| c.features.iter().any(|x| x == f))
            });
            // a peer that does not confirm a feature ends its freshness now, not when the round is over
            ok.lock().unwrap().retain(|f, _| all.contains(f));
        }
        {
            // a feature a peer did not confirm this round stops counting at once; a confirmed one counts from the
            // start of the round, so a slow round cannot make an early answer look fresh
            let mut ok = ok.lock().unwrap();
            ok.retain(|f, _| all.contains(f));
            for f in all {
                ok.insert(f, round_start);
            }
        }
        hub.lock().unwrap().metrics.peers_compared(skew, differ);
        if (skew > SKEW_WARN_MS) != warned_skew {
            warned_skew = skew > SKEW_WARN_MS;
            if warned_skew {
                eprintln!("dibsd: a peer's clock differs from this node's by {skew} ms; a failover to the faster one cuts leases short (docs/deploy.md)");
            } else {
                eprintln!("dibsd: peer clocks agree again (within {SKEW_WARN_MS} ms)");
            }
        }
        if differ != warned_cfg {
            warned_cfg = differ;
            if differ > 0 {
                eprintln!("dibsd: {differ} peer(s) run with different engine settings (--max-records and the like); replicas must be started with identical flags (docs/deploy.md)");
            } else {
                eprintln!("dibsd: engine settings agree on every peer again");
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Add `hint` and `doc` to an error reply (design: errors an agent can act on).
fn annotate(mut v: Value) -> Value {
    if v["result"] == "error" {
        if let Some(info) = v["code"].as_str().and_then(dibs_core::errors::info) {
            v["hint"] = json!(info.hint);
            v["doc"] = json!(dibs_core::errors::DOC);
        }
    }
    v
}

/// The reply for a command the log did not take. `not_leader` names the leader's
/// client address when known; anything else is `unavailable`, and the caller
/// must treat the outcome as unknown (fail closed).
/// Take a snapshot when the log since the last one is as long as `every` entries
/// and twice the number of records in the state. A snapshot costs about as much as
/// the state is big, so a fixed count would write a large state over and over
/// (125 MB/s at 100 MB of state and 16k writes/s); this keeps the cost per log
/// entry about constant, and a small state still snapshots every `every` entries.
async fn snapshot_by_size(raft: Raft, sm: StateMachine, every: u64) {
    let mut asked: Option<(u64, std::time::Instant)> = None;
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (applied, snap) = {
            let m = raft.metrics().borrow_watched().clone();
            (
                m.last_applied.map_or(0, |l| l.index),
                m.snapshot.map_or(0, |l| l.index),
            )
        };
        let since = applied.saturating_sub(snap);
        if since < every {
            continue;
        }
        let records = sm.read(|e| e.len() as u64).await;
        if since < records.saturating_mul(2) {
            continue;
        }
        // One request per snapshot: wait for the index to move, or for 30 s.
        if matches!(asked, Some((at, when)) if at == snap && when.elapsed() < Duration::from_secs(30))
        {
            continue;
        }
        asked = Some((snap, std::time::Instant::now()));
        let _ = raft.trigger().snapshot().await;
    }
}

fn write_error(id: &Value, e: Option<&ClientWriteError<dibs_raft::TypeConfig>>) -> String {
    annotate(match e {
        Some(ClientWriteError::ForwardToLeader(f)) => {
            let leader = f.leader_node.as_ref().map(|n| n.client.clone());
            json!({"id": id, "result": "error", "code": "not_leader", "leader": leader})
        }
        _ => json!({"id": id, "result": "error", "code": "unavailable",
            "message": "the command may or may not have been applied; check outcome"}),
    })
    .to_string()
}

/// How long a client waits for a write to be committed and applied. A leader
/// that lost its quorum keeps entries it appended pending until the partition
/// heals; the client is told `unavailable` instead of waiting for that.
const WRITE_DEADLINE: Duration = Duration::from_secs(3);

/// A leader whose last quorum acknowledgement is older than this is treated as
/// stranded: it still thinks it leads, but nothing it writes can commit.
const QUORUM_FRESH: Duration = Duration::from_millis(1_500);

/// `Some(true)` if this node leads with a quorum that acknowledged recently,
/// `Some(false)` if it leads but the quorum has gone quiet, `None` if it does
/// not lead (or has not yet heard from a quorum).
fn leader_has_quorum(
    m: &dibs_raft::openraft::RaftMetrics<dibs_raft::TypeConfig>,
    single_node: bool,
) -> Option<bool> {
    if !m.state.is_leader() {
        return None;
    }
    if single_node {
        return Some(true);
    }
    m.last_quorum_acked
        .as_ref()
        .map(|t| t.elapsed() < QUORUM_FRESH)
}

async fn propose_loop(
    hub: Arc<Mutex<Hub>>,
    raft: Raft,
    single: bool,
    ready: Ready,
    mut rx: UnboundedReceiver<Proposal>,
) {
    while let Some(p) = rx.recv().await {
        let Some((tx, id)) = p.reply else {
            let _ = raft.client_write_ff(p.req, None).await;
            continue;
        };
        // The check in `handle` ran when the request came in, and a leader change can land between it and here: this
        // node may have become the leader since, or a member may have stopped answering. Ask again at the last moment.
        if let Some(f) = feature_for(&p.req.cmd) {
            if !single && !feature_fresh(&ready, f) {
                let r = json!({"id": id, "result": "error", "code": "bad_request",
                    "message": format!("{f} is not available yet: some member of the cluster does not report that it can apply it (still on an older version?)")});
                let _ = tx.send(annotate(r).to_string());
                continue;
            }
        }
        // A stranded leader would take the entry and never commit it.
        let stranded = {
            let m = raft.metrics().borrow_watched().clone();
            leader_has_quorum(&m, single) == Some(false)
        };
        let origin = p.req.origin.clone();
        let (resp, done) = ProgressResponder::complete_only();
        if stranded || raft.client_write_ff(p.req, Some(resp)).await.is_err() {
            let _ = tx.send(write_error(&id, None));
            continue;
        }
        let hub = hub.clone();
        tokio::spawn(async move {
            match tokio::time::timeout(WRITE_DEADLINE, done).await {
                // Applied: the hook already sent the reply.
                Ok(Ok(Ok(_))) => {}
                Ok(Ok(Err(e))) => {
                    let _ = tx.send(write_error(&id, Some(&e)));
                }
                Ok(Err(_)) => {
                    let _ = tx.send(write_error(&id, None));
                }
                Err(_) => {
                    // Still pending: answer now, and drop the reply the hook
                    // would send if the entry commits later.
                    if let Some(o) = origin {
                        hub.lock()
                            .unwrap()
                            .abandoned
                            .insert((o.conn, o.id.to_string()));
                    }
                    let _ = tx.send(write_error(&id, None));
                }
            }
        });
    }
}

#[derive(Default)]
struct Hub {
    limits: Limits,
    auth: Option<Arc<auth::Auth>>,
    /// Who each authenticated connection is.
    who: HashMap<ConnId, Arc<auth::Identity>>,
    /// Keys each connection follows, for `Limits::max_subscriptions`.
    sub_count: HashMap<ConnId, usize>,
    /// What each connection is in, so closing it costs what it holds and not a scan of every key (a reconnect storm
    /// closes thousands at once): the keys it follows, and its claims.
    conn_keys: HashMap<ConnId, HashSet<String>>,
    conn_claims: HashMap<ConnId, HashSet<(String, Token)>>,
    engine: Engine,
    cluster: Option<Cluster>,
    /// Start time of this process; tags proposals (see `Origin`).
    boot: Millis,
    /// `Some(t)` in `--manual-clock` mode: the server time, moved only by `advance`.
    manual: Option<Millis>,
    dirty: bool,
    /// Whether state survives a restart (`--data` or a cluster), or the server is `--dev` and throwaway by intent, so
    /// tests can use reservations. Reservations need it.
    durable: bool,
    next_conn: ConnId,
    conns: HashMap<ConnId, Outbox>,
    /// Wakes a connection's reader so the server can close it.
    kick: HashMap<ConnId, Arc<tokio::sync::Notify>>,
    subs: HashMap<String, HashSet<ConnId>>,
    /// `(key, conn)` pairs whose only subscription is as a field-filtered
    /// viewer, with the union of the fields observed (empty = everything).
    /// Holding, waiting or `watch` removes the entry: that connection hears
    /// every event.
    viewer_only: HashMap<(String, ConnId), Vec<String>>,
    /// `(key, conn)` pairs that `watch` or `observe` the key: they hear every
    /// `granted`, `reverted` and `ended`. A connection that only holds or waits
    /// hears those for its own tokens (see `claims`), so a hand-off costs one
    /// message to the new owner instead of one to every waiter.
    watching: HashSet<(String, ConnId)>,
    /// Which connection holds or waits with each token.
    claims: HashMap<String, HashMap<Token, ConnId>>,
    /// Per key whose queue is longer than `--event-queue-max`: the tokens that were inside the cut at the last
    /// `queue_changed`. A waiter hears the event while it is inside, and once more when it falls out.
    inside_cut: HashMap<String, HashSet<Token>>,
    /// Cluster: writes answered `unavailable` after their deadline, as
    /// `(conn, request id)`. If one commits later its reply is not sent.
    abandoned: HashSet<(ConnId, String)>,
    metrics: admin::Metrics,
    audit: Option<Arc<audit::Audit>>,
}

impl Hub {
    fn now(&self) -> Millis {
        self.manual.unwrap_or_else(now_ms)
    }

    /// Read the engine: the replicated one in a cluster, else the local one.
    /// In a cluster a follower's answer may lag the leader's.
    fn read<T>(&self, f: impl FnOnce(&Engine) -> T) -> T {
        match &self.cluster {
            Some(c) => c.sm.with_engine(f),
            None => f(&self.engine),
        }
    }

    fn audit(&self, ts: Millis, cmd: Option<&Command>, reply: Option<&Reply>, events: &[Event]) {
        if let Some(a) = &self.audit {
            a.record(ts, cmd, reply, events);
        }
    }

    fn publish(&mut self, events: &[Event]) {
        self.publish_to_subscribers(events);
        // A claim that ended has no more events to deliver.
        for e in events {
            if let Event::Ended { key, token, .. } = e {
                if let Some(m) = self.claims.get_mut(key) {
                    if let Some(conn) = m.remove(token) {
                        if let Some(set) = self.conn_claims.get_mut(&conn) {
                            set.remove(&(key.clone(), *token));
                            if set.is_empty() {
                                self.conn_claims.remove(&conn);
                            }
                        }
                    }
                    if m.is_empty() {
                        self.claims.remove(key);
                    }
                }
            }
        }
    }

    fn publish_to_subscribers(&mut self, events: &[Event]) {
        for e in events {
            self.metrics.observe(e);
            let cut = self.cut_audience(e);
            let Some(ids) = self.subs.get(e.key()) else {
                continue;
            };
            let line = serde_json::to_string(e).expect("events serialize");
            let own = match e {
                Event::Granted { key, token, .. }
                | Event::Reverted { key, token, .. }
                | Event::Ended { key, token, .. } => {
                    Some(self.claims.get(key).and_then(|m| m.get(token)))
                }
                _ => None,
            };
            for id in ids {
                if let Some((hear, waiting)) = &cut {
                    // A waiter outside the cut asks `status`; watchers and viewers still hear it.
                    if waiting.contains(id)
                        && !hear.contains(id)
                        && !self.watching.contains(&(e.key().to_owned(), *id))
                    {
                        continue;
                    }
                }
                if let Some(owner) = own {
                    if owner != Some(id) && !self.watching.contains(&(e.key().to_owned(), *id)) {
                        continue;
                    }
                }
                if let Event::Changed { key, change, .. } = e {
                    if let Some(f) = self.viewer_only.get(&(key.clone(), *id)) {
                        if !wants(f, &change.fields) {
                            continue;
                        }
                    }
                }
                if let Some(tx) = self.conns.get(id) {
                    let _ = tx.send(line.clone());
                }
            }
        }
    }

    /// For a `queue_changed` whose `queue` was cut (`depth` is more than it lists): the connections that should hear it
    /// (waiters inside the cut, and those that were inside at the last event and are not now) and every connection
    /// that waits or holds on the key. `None` when
    /// everyone hears it (the queue was not cut, or this is another event).
    fn cut_audience(&mut self, e: &Event) -> Option<(HashSet<ConnId>, HashSet<ConnId>)> {
        let Event::QueueChanged {
            key, depth, queue, ..
        } = e
        else {
            return None;
        };
        if *depth <= queue.len() {
            self.inside_cut.remove(key);
            return None;
        }
        let now: HashSet<Token> = queue.iter().map(|q| q.token).collect();
        let before = self.inside_cut.insert(key.clone(), now.clone());
        let mut tokens = now;
        tokens.extend(before.unwrap_or_default());
        let claims = self.claims.get(key);
        let hear = tokens
            .into_iter()
            .filter_map(|t| claims.and_then(|m| m.get(&t)).copied())
            .collect();
        let waiting = claims.map_or_else(HashSet::new, |m| m.values().copied().collect());
        Some((hear, waiting))
    }

    /// Holding, waiting or observing is itself a subscription. In a cluster
    /// this runs when the command is applied, so a follower that only refuses
    /// the command never subscribes the connection.
    fn subscribe_for(&mut self, cmd: &Command, reply: &Reply, conn: ConnId) {
        match cmd {
            Command::Acquire { key, .. } => {
                self.subscribe(key, conn);
                if let Reply::Owner { token, .. } | Reply::Queued { token, .. } = reply {
                    if let Some(old) = self
                        .claims
                        .entry(key.clone())
                        .or_default()
                        .insert(*token, conn)
                    {
                        if old != conn {
                            if let Some(set) = self.conn_claims.get_mut(&old) {
                                set.remove(&(key.clone(), *token));
                            }
                        }
                    }
                    self.conn_claims
                        .entry(conn)
                        .or_default()
                        .insert((key.clone(), *token));
                }
            }
            Command::AcquireMany { .. } => {
                if let Reply::Owners { owners } = reply {
                    for h in owners {
                        self.subscribe(&h.key, conn);
                        self.claims
                            .entry(h.key.clone())
                            .or_default()
                            .insert(h.token, conn);
                        self.conn_claims
                            .entry(conn)
                            .or_default()
                            .insert((h.key.clone(), h.token));
                    }
                }
            }
            Command::Observe { key, fields, .. } => self.subscribe_viewer(key, conn, fields),
            _ => {}
        }
    }

    /// Full subscription: the connection hears every event of the key.
    fn subscribe(&mut self, key: &str, conn: ConnId) {
        if self.subs.entry(key.to_owned()).or_default().insert(conn) {
            *self.sub_count.entry(conn).or_default() += 1;
            self.conn_keys
                .entry(conn)
                .or_default()
                .insert(key.to_owned());
        }
        self.viewer_only.remove(&(key.to_owned(), conn));
    }

    /// Viewer subscription: filtered unless the connection already has a full one.
    fn subscribe_viewer(&mut self, key: &str, conn: ConnId, fields: &[String]) {
        self.watching.insert((key.to_owned(), conn));
        let fresh = self.subs.entry(key.to_owned()).or_default().insert(conn);
        let entry = (key.to_owned(), conn);
        if fresh {
            *self.sub_count.entry(conn).or_default() += 1;
            self.conn_keys
                .entry(conn)
                .or_default()
                .insert(key.to_owned());
            self.viewer_only.insert(entry, fields.to_vec());
        } else if let Some(f) = self.viewer_only.get_mut(&entry) {
            if f.is_empty() || fields.is_empty() {
                f.clear();
            } else {
                for x in fields {
                    if !f.contains(x) {
                        f.push(x.clone());
                    }
                }
            }
        }
    }

    fn unsubscribe(&mut self, key: &str, conn: ConnId) {
        self.watching.remove(&(key.to_owned(), conn));
        self.viewer_only.remove(&(key.to_owned(), conn));
        if let Some(set) = self.subs.get_mut(key) {
            if set.remove(&conn) {
                if let Some(k) = self.conn_keys.get_mut(&conn) {
                    k.remove(key);
                }
                if let Some(n) = self.sub_count.get_mut(&conn) {
                    *n = n.saturating_sub(1);
                }
            }
            if set.is_empty() {
                self.subs.remove(key);
            }
        }
    }

    fn drop_conn(&mut self, conn: ConnId) {
        self.who.remove(&conn);
        self.conns.remove(&conn);
        self.kick.remove(&conn);
        self.sub_count.remove(&conn);
        self.abandoned.retain(|(c, _)| *c != conn);
        for key in self.conn_keys.remove(&conn).unwrap_or_default() {
            self.viewer_only.remove(&(key.clone(), conn));
            self.watching.remove(&(key.clone(), conn));
            if let Some(set) = self.subs.get_mut(&key) {
                set.remove(&conn);
                if set.is_empty() {
                    self.subs.remove(&key);
                }
            }
        }
        for (key, token) in self.conn_claims.remove(&conn).unwrap_or_default() {
            if let Some(m) = self.claims.get_mut(&key) {
                if m.get(&token) == Some(&conn) {
                    m.remove(&token);
                }
                if m.is_empty() {
                    self.claims.remove(&key);
                }
            }
        }
    }

    /// Would following `key` push `conn` past `max_subscriptions`? A key it already follows is free.
    fn over_subscription_limit(&self, conn: ConnId, key: &str) -> bool {
        self.sub_count.get(&conn).copied().unwrap_or(0) >= self.limits.max_subscriptions
            && !self.subs.get(key).is_some_and(|s| s.contains(&conn))
    }

    /// With `--auth-file`: refuse what this connection may not do. `None` = go ahead (or auth is off).
    fn check_auth(&mut self, conn: ConnId, req: &Value, id: &Value, op: &str) -> Option<Value> {
        let auth = self.auth.clone()?;
        let deny = |code: &str, message: String| {
            Some(json!({"id": id, "result": "error", "code": code, "message": message}))
        };
        if op == "auth" {
            let token = req.get("token").and_then(Value::as_str).unwrap_or("");
            return match auth.check(token) {
                Some(who) => {
                    let name = who.name.clone();
                    self.who.insert(conn, who);
                    Some(json!({"id": id, "result": "ok", "identity": name}))
                }
                None => {
                    self.metrics.auth_failed();
                    deny("unauthorized", "unknown token".into())
                }
            };
        }
        if op == "ping" {
            return None;
        }
        let Some(who) = self.who.get(&conn) else {
            return deny(
                "unauthorized",
                "send an auth request with your token first".into(),
            );
        };
        if let Some(actor) = req
            .get("actor")
            .and_then(|a| a.get("id"))
            .and_then(Value::as_str)
        {
            if !who.may_act_as(actor) {
                return deny(
                    "forbidden",
                    format!(
                        "`{}` may act only as `{}` or `{}/...`",
                        who.name, who.name, who.name
                    ),
                );
            }
        }
        let mut keys = Vec::new();
        if let Some(k) = req.get("key").and_then(Value::as_str) {
            keys.push(k);
        }
        if let Some(ks) = req.get("keys").and_then(Value::as_array) {
            keys.extend(ks.iter().filter_map(Value::as_str));
        }
        if let Some(k) = keys.into_iter().find(|k| !who.may_use_key(k)) {
            return deny("forbidden", format!("`{}` may not use key `{k}`", who.name));
        }
        // Offline reservations are an extra power, given per secret (ADR 0012).
        if matches!(op, "reserve" | "extend") && !who.reserve {
            return deny(
                "forbidden",
                format!(
                    "`{}` has no `+reserve` capability in the auth file",
                    who.name
                ),
            );
        }
        if matches!(op, "break" | "break_owner" | "requests") && !who.break_ {
            return deny(
                "forbidden",
                format!("`{}` has no `+break` capability in the auth file", who.name),
            );
        }
        // `requests` names a range of keys by `prefix`: the same scoping as `set_policy`, and no prefix at all means
        // every key, so only an identity without key prefixes may ask that.
        if op == "requests" {
            let p = req.get("prefix").and_then(Value::as_str).unwrap_or("");
            if !who.may_set_policy(p) {
                return deny(
                    "forbidden",
                    format!("`{}` may not list requests for prefix `{p}`", who.name),
                );
            }
        }
        // `set_policy` names a range of keys by `prefix`, not by `key`, so it needs the same scoping: every key under
        // the prefix must be one the client may use. A missing prefix falls through to the parse error.
        if op == "set_policy" {
            if let Some(p) = req.get("prefix").and_then(Value::as_str) {
                if !who.may_set_policy(p) {
                    return deny(
                        "forbidden",
                        format!("`{}` may not set a policy for prefix `{p}`", who.name),
                    );
                }
            }
        }
        // A token belongs to the actor it was issued to. Tokens are small sequential numbers, so without this a client
        // could renew, release or hand over another client's claim on a key it may use. A token that is not on the
        // key (ended, or never issued) goes through: the engine answers it as it would anyway.
        if matches!(
            op,
            "renew" | "release" | "leave" | "delegate" | "decline_turn" | "reserve" | "extend"
        ) {
            let key = req.get("key").and_then(Value::as_str);
            let token = req.get("token").and_then(Value::as_u64);
            if let (Some(key), Some(token)) = (key, token) {
                let holder = self.read(|e| e.status(key).and_then(|r| r.actor_of(token)));
                if holder.is_some_and(|h| !who.may_act_as(&h)) {
                    return deny(
                        "forbidden",
                        format!(
                            "token {token} was issued to another client; `{}` may use only its own",
                            who.name
                        ),
                    );
                }
            }
        }
        None
    }

    /// Handle one request line; returns the reply line.
    fn handle(&mut self, conn: ConnId, line: &str) -> Value {
        self.metrics.request();
        let mut req: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                return json!({"result": "error", "code": "bad_request", "message": e.to_string()})
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let op = req.get("op").and_then(Value::as_str).unwrap_or("");
        let key = req.get("key").and_then(Value::as_str).map(str::to_owned);
        if let Some(refusal) = self.check_auth(conn, &req, &id, op) {
            return refusal;
        }
        // The audit names who broke a hold: the authenticated client, never a name the caller sends.
        if matches!(op, "break" | "break_owner") {
            let by = self.who.get(&conn).map(|w| json!(w.name));
            if let Some(o) = req.as_object_mut() {
                match by {
                    Some(by) => o.insert("by".into(), by),
                    None => o.remove("by"),
                };
            }
        }
        let op = req.get("op").and_then(Value::as_str).unwrap_or("");
        if matches!(op, "reserve" | "extend") && !self.durable {
            return json!({"id": id, "result": "error", "code": "bad_request",
                "message": "a reservation must survive a restart: start dibsd with --data (or as a cluster node; --dev is for tests)"});
        }
        // A guarded break is a command an older node cannot read: the leader holds it back until every member reports
        // `break_guard`. A follower falls through to `not_leader` as usual. (An older server answers the unknown op
        // `bad_request` itself, so the guard is never silently dropped.)
        if op == "break_owner" {
            if let Some(c) = &self.cluster {
                let lead = c.raft.metrics().borrow_watched().current_leader == Some(c.me);
                if lead && !c.can_apply_everywhere("break_guard") {
                    return json!({"id": id, "result": "error", "code": "bad_request",
                        "message": "break_owner is not available yet: some member of the cluster does not report that it can apply it (still on an older version?)"});
                }
            }
        }
        if op == "acquire_many" {
            if !self.limits.acquire_many {
                return json!({"id": id, "result": "error", "code": "bad_request",
                    "message": "acquire_many is disabled on this server (--disable-acquire-many)"});
            }
            // Only the leader proposes, and it proposes only what every member can read. A follower falls through to
            // the usual `not_leader` redirect, so a client is never told "unsupported" by a node that is not asked.
            if let Some(c) = &self.cluster {
                let lead = c.raft.metrics().borrow_watched().current_leader == Some(c.me);
                if lead && !c.can_apply_everywhere("acquire_many") {
                    return json!({"id": id, "result": "error", "code": "bad_request",
                        "message": "acquire_many is not available yet: some member of the cluster does not report that it can apply it (still on an older version?)"});
                }
            }
            let n = req
                .get("keys")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            if n == 0 || n > dibs_core::MAX_MANY_KEYS {
                return json!({"id": id, "result": "error", "code": "bad_request",
                    "message": format!("acquire_many needs 1 to {} keys, got {n}", dibs_core::MAX_MANY_KEYS)});
            }
            let distinct: HashSet<&str> = req
                .get("keys")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if distinct.len() != n {
                return json!({"id": id, "result": "error", "code": "bad_request",
                    "message": "acquire_many needs distinct string keys"});
            }
            let fresh = distinct
                .iter()
                .filter(|k| !self.subs.get(**k).is_some_and(|s| s.contains(&conn)))
                .count();
            if self.sub_count.get(&conn).copied().unwrap_or(0) + fresh
                > self.limits.max_subscriptions
            {
                return json!({"id": id, "result": "error", "code": "too_many_subscriptions",
                    "message": format!("this connection follows {} keys", self.limits.max_subscriptions)});
            }
        }
        if matches!(op, "watch" | "acquire" | "observe") {
            if let Some(k) = &key {
                if self.over_subscription_limit(conn, k) {
                    return json!({"id": id, "result": "error", "code": "too_many_subscriptions",
                        "message": format!("this connection follows {} keys", self.limits.max_subscriptions)});
                }
            }
        }
        let mut reply = match (op, key) {
            ("ping", _) => {
                let mut r = json!({"result": "ok", "now": self.now()});
                if let Some(c) = &self.cluster {
                    // Who leads, as this node sees it (clients and probes use it).
                    let m = c.raft.metrics().borrow_watched().clone();
                    let leader = m.current_leader;
                    // "leader" only while it serves: it leads and a quorum has
                    // acknowledged it recently. A leader cut off from its quorum
                    // says "follower" with no leader, so clients look elsewhere.
                    let serving = leader == Some(c.me)
                        && leader_has_quorum(&m, c.peers.len() == 1) == Some(true);
                    let hint = if leader == Some(c.me) && !serving {
                        None
                    } else {
                        leader
                    };
                    r["role"] = json!(if serving { "leader" } else { "follower" });
                    r["leader"] = json!(hint.and_then(|l| c.peers.get(&l)).map(|n| &n.client));
                }
                r
            }
            ("advance", _) => {
                let Some(to) = req.get("to").and_then(Value::as_u64) else {
                    return json!({"id": id, "result": "error", "code": "bad_request",
                        "message": "advance needs an integer `to`"});
                };
                if self.cluster.is_some() {
                    return json!({"id": id, "result": "error", "code": "bad_request",
                        "message": "advance is not available in a cluster"});
                }
                let Some(cur) = self.manual else {
                    return json!({"id": id, "result": "error", "code": "bad_request",
                        "message": "advance needs dibsd --dev --manual-clock"});
                };
                if to < cur {
                    return json!({"id": id, "result": "error", "code": "bad_request",
                        "message": format!("time never goes backwards ({cur} -> {to})")});
                }
                self.manual = Some(to);
                let (_, events) = self.engine.apply(Command::Tick, to);
                if let Some(tx) = self.conns.get(&conn) {
                    let _ = tx.send(json!({"id": id, "result": "ok", "now": to}).to_string());
                }
                self.audit(to, None, None, &events);
                self.publish(&events);
                return Value::Null;
            }
            ("status", Some(k)) => json!({
                "result": "status",
                "record": self.read(|e| serde_json::to_value(e.status(&k)).expect("serialize")),
                "queue": self.read(|e| serde_json::to_value(e.queue_view(&k, self.now())).expect("serialize")),
            }),
            ("status_many", _) => {
                let asked = req
                    .get("keys")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                if asked > self.limits.max_status_keys {
                    return json!({"id": id, "result": "error", "code": "too_many_keys",
                        "message": format!("{asked} keys asked, at most {}", self.limits.max_status_keys)});
                }
                let keys: Vec<&str> = req
                    .get("keys")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let records =
                    self.read(|e| serde_json::to_value(e.status_many(keys)).expect("serialize"));
                json!({"result": "status_many", "records": records})
            }
            ("outcome", _) => {
                let ik = req
                    .get("idempotency_key")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                json!({"result": "outcome",
                    "outcome": self.read(|e| serde_json::to_value(e.outcome(ik)).expect("serialize"))})
            }
            ("watch", Some(k)) => {
                let since = req.get("since").and_then(Value::as_u64);
                let replay = match since {
                    Some(s) => self.read(|e| e.changes_since(&k, s)),
                    None => Ok(Vec::new()),
                };
                let mut r = match &replay {
                    Ok(_) => json!({"result": "ok"}),
                    Err(gap) => json!({"result": "gap", "seq": gap.seq}),
                };
                r["id"] = id;
                // Reply first, then the replay, then live events: the
                // subscription and the replay are one step under the hub lock.
                if let Some(tx) = self.conns.get(&conn) {
                    let _ = tx.send(r.to_string());
                    for e in replay.iter().flatten() {
                        let _ = tx.send(serde_json::to_string(e).expect("events serialize"));
                    }
                }
                self.subscribe(&k, conn);
                self.watching.insert((k.clone(), conn));
                return Value::Null;
            }
            ("requests", _) => {
                let prefix = req.get("prefix").and_then(Value::as_str).unwrap_or("");
                let now = self.now();
                let list = self
                    .read(|e| serde_json::to_value(e.requests(prefix, now)).expect("serialize"));
                json!({"result": "requests", "requests": list})
            }
            ("unwatch", Some(k)) => {
                self.unsubscribe(&k, conn);
                json!({"result": "ok"})
            }
            _ => match serde_json::from_value::<Command>(req) {
                Ok(cmd) => {
                    let now = self.now();
                    if let Some(c) = &self.cluster {
                        let req = Request {
                            cmd,
                            now,
                            origin: Some(Origin {
                                node: c.me,
                                boot: self.boot,
                                conn,
                                id: id.clone(),
                            }),
                        };
                        let reply = self.conns.get(&conn).map(|tx| (tx.clone(), id.clone()));
                        let _ = c.propose.send(Proposal { req, reply });
                        return Value::Null;
                    }
                    let (reply, events) = self.engine.apply(cmd.clone(), now);
                    if !matches!(reply, Reply::Busy { .. }) {
                        self.subscribe_for(&cmd, &reply, conn);
                    }
                    self.audit(now, Some(&cmd), Some(&reply), &events);
                    self.dirty = true;
                    // Reply goes out before the events it caused.
                    let mut r = annotate(serde_json::to_value(reply).expect("replies serialize"));
                    r["id"] = id.clone();
                    if let Some(tx) = self.conns.get(&conn) {
                        let _ = tx.send(r.to_string());
                    }
                    self.publish(&events);
                    return Value::Null;
                }
                Err(e) => {
                    json!({"result": "error", "code": "bad_request", "message": e.to_string()})
                }
            },
        };
        reply["id"] = id;
        reply
    }
}

/// `"consistent":true` on `status`, `status_many` or `outcome` in a cluster:
/// confirm with a quorum that this node still leads and has applied everything
/// committed before the read (Raft ReadIndex), so the answer is linearizable.
/// Returns the error line to send when that fails (a follower redirects).
async fn read_barrier(hub: &Arc<Mutex<Hub>>, line: &str) -> Option<String> {
    let req: Value = serde_json::from_str(line).ok()?;
    if req.get("consistent") != Some(&Value::Bool(true))
        || !matches!(
            req.get("op").and_then(Value::as_str),
            Some("status" | "status_many" | "outcome")
        )
    {
        return None;
    }
    let raft = hub.lock().unwrap().cluster.as_ref()?.raft.clone();
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    match raft.ensure_linearizable(ReadPolicy::ReadIndex).await {
        Ok(_) => None,
        Err(RaftError::APIError(LinearizableReadError::ForwardToLeader(f))) => {
            let leader = f.leader_node.as_ref().map(|n| n.client.clone());
            Some(
                annotate(
                    json!({"id": id, "result": "error", "code": "not_leader", "leader": leader}),
                )
                .to_string(),
            )
        }
        Err(_) => Some(
            annotate(json!({"id": id, "result": "error", "code": "unavailable",
                "message": "a quorum did not confirm this read"}))
            .to_string(),
        ),
    }
}

enum Line {
    Eof,
    Text(String),
    /// Longer than the limit; the reader stopped without reading the rest.
    TooLong,
}

/// One `\n`-terminated line of at most `max` bytes, without buffering more than that.
async fn read_line<R: tokio::io::AsyncBufRead + Unpin>(
    r: &mut R,
    max: usize,
) -> std::io::Result<Line> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let chunk = r.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(if buf.is_empty() {
                Line::Eof
            } else {
                Line::Text(String::from_utf8_lossy(&buf).into_owned())
            });
        }
        let (take, done) = match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => (i, true),
            None => (chunk.len(), false),
        };
        if buf.len() + take > max {
            return Ok(Line::TooLong);
        }
        buf.extend_from_slice(&chunk[..take]);
        r.consume(take + usize::from(done));
        if done {
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Line::Text(String::from_utf8_lossy(&buf).into_owned()));
        }
    }
}

async fn serve_conn<S>(hub: Arc<Mutex<Hub>>, stream: S)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    let (rd, mut wr) = tokio::io::split(stream);
    let (tx, mut rx) = unbounded_channel::<String>();
    let kick = Arc::new(tokio::sync::Notify::new());
    let queued = Arc::new(AtomicUsize::new(0));
    let (conn, limits, out) = {
        let mut h = hub.lock().unwrap();
        h.next_conn += 1;
        let id = h.next_conn;
        let out = Outbox {
            tx,
            queued: queued.clone(),
            max: h.limits.max_outbound_bytes,
            overflowed: Arc::new(AtomicBool::new(false)),
            kick: kick.clone(),
        };
        h.conns.insert(id, out.clone());
        h.kick.insert(id, kick.clone());
        (id, h.limits, out)
    };
    let writer = tokio::spawn(async move {
        while let Some(mut line) = rx.recv().await {
            queued.fetch_sub(line.len() + 1, Ordering::Relaxed);
            line.push('\n');
            // Coalesce whatever else is already queued into one write.
            while let Ok(mut more) = rx.try_recv() {
                queued.fetch_sub(more.len() + 1, Ordering::Relaxed);
                more.push('\n');
                line.push_str(&more);
            }
            if wr.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    });
    let mut rd = BufReader::new(rd);
    let idle = Duration::from_millis(limits.idle_timeout_ms);
    let first = Duration::from_millis(limits.first_request_timeout_ms);
    // Until the connection has shown itself (sent a request; with auth, authenticated) the shorter deadline applies.
    let mut proven = false;
    let mut bucket = guard::Bucket::new(limits.max_requests_per_sec, limits.request_burst);
    loop {
        let wait = if proven { idle } else { first };
        let next = async {
            if wait.is_zero() {
                read_line(&mut rd, limits.max_line_bytes).await
            } else {
                tokio::time::timeout(wait, read_line(&mut rd, limits.max_line_bytes))
                    .await
                    .unwrap_or(Ok(Line::Eof))
            }
        };
        let line = tokio::select! {
            l = next => match l {
                Ok(Line::Text(l)) => l,
                Ok(Line::TooLong) => {
                    // The rest of the line is unread, so the stream cannot be resynchronised: tell the client, close.
                    out.send(annotate(json!({"result": "error", "code": "line_too_long",
                        "message": format!("a request line is limited to {} bytes", limits.max_line_bytes)}))
                    .to_string());
                    break;
                }
                _ => break,
            },
            _ = kick.notified() => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        if let Err(retry_after_ms) = bucket.take() {
            hub.lock().unwrap().metrics.rate_limited();
            out.send(annotate(json!({"id": request_id(&line), "result": "error", "code": "rate_limited",
                "retry_after_ms": retry_after_ms,
                "message": format!("more than {} requests a second on one connection", limits.max_requests_per_sec)}))
            .to_string());
            continue;
        }
        if let Some(refusal) = read_barrier(&hub, &line).await {
            out.send(refusal);
            continue;
        }
        let reply = {
            let mut h = hub.lock().unwrap();
            let reply = h.handle(conn, &line);
            proven = proven || h.auth.is_none() || h.who.contains_key(&conn);
            reply
        };
        if !reply.is_null() {
            out.send(annotate(reply).to_string());
        }
    }
    {
        let mut h = hub.lock().unwrap();
        if out.overflowed.load(Ordering::Relaxed) {
            eprintln!(
                "dibsd: closed connection {conn}: it stopped reading and {} bytes were waiting",
                limits.max_outbound_bytes
            );
            h.metrics.slow_reader_closed();
        }
        h.drop_conn(conn);
    }
    drop(out);
    let _ = writer.await;
}

fn snapshot_path(dir: &std::path::Path) -> PathBuf {
    dir.join("dibs.snapshot.json")
}

/// Tokens granted after the last snapshot are lost in a crash. Jumping ahead
/// keeps them from being issued twice (a million per snapshot interval).
const TOKEN_SKIP_ON_RESTORE: u64 = 1_000_000;

/// No snapshot file is a fresh start. One that exists but cannot be read stops startup: starting empty would restart
/// the fencing tokens at 1 and could hand out a number a client still holds. The operator restores the file or removes it.
fn load(dir: &std::path::Path, config: Config) -> Result<Engine, String> {
    let path = snapshot_path(dir);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Engine::new(config)),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let mut e = serde_json::from_slice::<Engine>(&bytes)
        .map_err(|err| format!("{}: unreadable snapshot: {err}", path.display()))?;
    e.config = config;
    e.skip_tokens(TOKEN_SKIP_ON_RESTORE);
    eprintln!("dibsd: loaded snapshot with {} active keys", e.len());
    Ok(e)
}

fn save(dir: &std::path::Path, engine: &Engine) -> std::io::Result<()> {
    let tmp = dir.join("dibs.snapshot.json.tmp");
    let bytes = serde_json::to_vec(engine).map_err(std::io::Error::other)?;
    {
        let mut f = std::fs::File::create(&tmp)?;
        std::io::Write::write_all(&mut f, &bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(tmp, snapshot_path(dir))
}

fn load_policy(path: &std::path::Path) -> Result<BTreeMap<String, Policy>, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// Make the engine's policy table equal to `file`, proposing only the
/// differences as `SetPolicy` commands (the same path Raft will replicate).
fn sync_policies(engine: &mut Engine, file: BTreeMap<String, Policy>) {
    let now = now_ms();
    let stale: Vec<String> = engine
        .policies()
        .keys()
        .filter(|k| !file.contains_key(*k))
        .cloned()
        .collect();
    for prefix in stale {
        engine.apply(
            Command::SetPolicy {
                prefix,
                policy: None,
            },
            now,
        );
    }
    for (prefix, p) in file {
        if engine.policies().get(&prefix) != Some(&p) {
            engine.apply(
                Command::SetPolicy {
                    prefix,
                    policy: Some(p),
                },
                now,
            );
        }
    }
}

/// Raft stops itself when its storage fails (a full disk, a failed fsync). A node that stays up in that state would
/// keep answering `ping` and `/healthz` while taking no writes, so exit instead: a supervisor restarts it, the journal
/// drops a torn tail on open, and the cluster carries on with the other nodes meanwhile.
async fn stop_when_raft_stops(raft: Raft) {
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if raft.metrics().borrow_watched().state == dibs_raft::openraft::ServerState::Shutdown {
            eprintln!("dibsd: the Raft node stopped (storage error?); exiting");
            std::process::exit(2);
        }
    }
}

/// Test builds only: a file `fault` in the data directory holding `full`, `sync` or `slow` (150 ms per write) makes the journal's disk fail
/// that way; removing it heals the disk.
#[cfg(feature = "fault-injection")]
async fn fault_watch(log: dibs_raft::LogStore, dir: PathBuf) {
    use dibs_raft::Fault;
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let fault = match std::fs::read_to_string(dir.join("fault"))
            .as_deref()
            .map(str::trim)
        {
            Ok("full") => Some(Fault::DiskFull { after_bytes: 40 }),
            Ok("sync") => Some(Fault::SyncFails),
            Ok("slow") => Some(Fault::Slow { ms: 150 }),
            _ => None,
        };
        log.inject(fault).await;
    }
}

/// Test builds only: a file `cut` in the data directory lists node ids, one per line; this node's messages to those
/// nodes are dropped until the file is emptied or removed (a partition, one direction at a time).
#[cfg(feature = "fault-injection")]
async fn cut_watch(me: NodeId, faults: dibs_raft::LinkFaults, dir: PathBuf) {
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let text = std::fs::read_to_string(dir.join("cut")).unwrap_or_default();
        faults.heal();
        for id in text.lines().filter_map(|l| l.trim().parse::<NodeId>().ok()) {
            faults.cut(me, id);
        }
    }
}

/// Start this node's part of a cluster: the Raft node, the peer listener, the
/// proposal pipe and the leader's ticker. Returns once the node is running.
async fn start_cluster(hub: &Arc<Mutex<Hub>>, opts: &Opts) {
    let me = opts.node_id.expect("cluster mode");
    let boot = hub.lock().unwrap().boot;
    let dir = opts.data.clone().expect("cluster needs --data");
    let security = peer_security(opts, hub);

    // Called for every applied entry, in log order, on every node: send the
    // requester's reply first, then the events to whoever watches.
    let hook = {
        let hub = hub.clone();
        Arc::new(move |_index: u64, req: &Request, resp: &Response| {
            let mut h = hub.lock().unwrap();
            h.audit(req.now, Some(&req.cmd), Some(&resp.reply), &resp.events);
            if let Some(o) = req
                .origin
                .as_ref()
                .filter(|o| o.node == me && o.boot == boot)
            {
                // A connection that closed before its command applied has no
                // subscription to make and nobody to reply to.
                if !h.conns.contains_key(&o.conn) {
                    h.publish(&resp.events);
                    return;
                }
                if !matches!(resp.reply, Reply::Busy { .. }) {
                    h.subscribe_for(&req.cmd, &resp.reply, o.conn);
                }
                if h.abandoned.remove(&(o.conn, o.id.to_string())) {
                    // The client was already told `unavailable`.
                } else if let Some(tx) = h.conns.get(&o.conn) {
                    let mut r =
                        annotate(serde_json::to_value(&resp.reply).expect("replies serialize"));
                    r["id"] = o.id.clone();
                    let _ = tx.send(r.to_string());
                }
            }
            h.publish(&resp.events);
        })
    };
    // A snapshot from the leader skips the events of the entries it covers.
    // Close the connections that watch something: clients already reconnect
    // and resume with `watch since`, which answers `gap` when needed.
    let on_install = {
        let hub = hub.clone();
        Arc::new(move || {
            let h = hub.lock().unwrap();
            h.metrics.snapshot_installed();
            let watching: HashSet<ConnId> = h.subs.values().flatten().copied().collect();
            for c in watching {
                if let Some(k) = h.kick.get(&c) {
                    k.notify_one();
                }
            }
        })
    };
    let sm = StateMachine::open(opts.config.clone(), &dir)
        .expect("open snapshot")
        .with_hook(hook)
        .with_install_hook(on_install)
        .with_snapshot_hook({
            let hub = hub.clone();
            Arc::new(move |took_ms, ok| {
                hub.lock()
                    .unwrap()
                    .metrics
                    .snapshot_done(now_ms(), took_ms, ok);
            })
        });
    let log = LogStore::open(&dir, !opts.no_flush).expect("open raft log");
    #[cfg(feature = "fault-injection")]
    tokio::spawn(fault_watch(log.clone(), dir.clone()));
    let cfg = dibs_raft::openraft::Config {
        heartbeat_interval: 100,
        election_timeout_min: 400,
        election_timeout_max: 800,
        // Raft's fixed count does not know the size of the state; `snapshot_by_size` asks instead.
        snapshot_policy: dibs_raft::openraft::SnapshotPolicy::Never,
        max_in_snapshot_log_to_keep: opts.snapshot_every.min(1_000),
        ..Default::default()
    };
    let network = TcpNetwork::new(security.clone());
    #[cfg(feature = "fault-injection")]
    let network = {
        let faults = dibs_raft::LinkFaults::default();
        tokio::spawn(cut_watch(me, faults.clone(), dir.clone()));
        network.with_faults(me, faults)
    };
    let raft = Raft::new(
        me,
        Arc::new(cfg.validate().expect("raft config")),
        network,
        log,
        sm.clone(),
    )
    .await
    .expect("start raft");

    let (propose, rx) = unbounded_channel();
    let ready = Arc::new(Mutex::new(HashMap::new()));
    let policy_sm = sm.clone();
    let snap_sm = sm.clone();
    hub.lock().unwrap().cluster = Some(Cluster {
        me,
        raft: raft.clone(),
        peers: opts.peers.clone(),
        sm,
        propose: propose.clone(),
        ready: ready.clone(),
    });
    tokio::spawn(probe_features(
        me,
        opts.peers.clone(),
        security.clone(),
        ready.clone(),
        hub.clone(),
        config_fingerprint(&opts.config),
    ));
    tokio::spawn(propose_loop(
        hub.clone(),
        raft.clone(),
        opts.peers.len() == 1,
        ready,
        rx,
    ));
    tokio::spawn(stop_when_raft_stops(raft.clone()));

    let peer_addr = &opts.peers[&me].addr;
    let listener = TcpListener::bind(peer_addr)
        .await
        .expect("bind peer address");
    let mine = config_fingerprint(&opts.config);
    tokio::spawn(serve_peers_info(
        raft.clone(),
        listener,
        security,
        Arc::new(move || PeerInfo {
            config: mine.clone(),
            now_ms: now_ms(),
        }),
    ));

    // Every node may call this with the same members; only the first takes effect.
    let init = raft.clone();
    let members = opts.peers.clone();
    tokio::spawn(async move {
        let _ = init.initialize(members).await;
    });

    // `--policy`: the first node that is serving as leader makes the cluster's
    // table equal to the file, through the log. Later leaders find nothing to do.
    if let Some(path) = &opts.policy {
        let file = match load_policy(path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("dibsd: --policy {}: {e}", path.display());
                std::process::exit(2);
            }
        };
        let raft = raft.clone();
        let single = opts.peers.len() == 1;
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let m = raft.metrics().borrow_watched().clone();
                if m.current_leader != Some(me) || leader_has_quorum(&m, single) != Some(true) {
                    continue;
                }
                let have = policy_sm.read(|e| e.policies().clone()).await;
                let mut cmds = Vec::new();
                for prefix in have.keys().filter(|k| !file.contains_key(*k)) {
                    cmds.push(Command::SetPolicy {
                        prefix: prefix.clone(),
                        policy: None,
                    });
                }
                for (prefix, p) in &file {
                    if have.get(prefix) != Some(p) {
                        cmds.push(Command::SetPolicy {
                            prefix: prefix.clone(),
                            policy: Some(p.clone()),
                        });
                    }
                }
                let mut ok = true;
                for cmd in cmds {
                    ok &= raft.client_write(Request::new(cmd, now_ms())).await.is_ok();
                }
                if ok {
                    return;
                }
            }
        });
    }

    tokio::spawn(snapshot_by_size(raft.clone(), snap_sm, opts.snapshot_every));

    // Only the leader proposes ticks. Each is a log entry, so the interval is
    // coarser than a single node's.
    let every = Duration::from_millis(opts.tick_ms.max(200));
    let tick_hub = hub.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(every);
        let mut last = std::time::Instant::now();
        loop {
            iv.tick().await;
            // Time with no leader known here: writes fail closed meanwhile.
            let leader = raft.current_leader().await;
            if leader.is_none() {
                let ms = last.elapsed().as_millis() as u64;
                tick_hub.lock().unwrap().metrics.no_leader(ms);
            }
            last = std::time::Instant::now();
            if leader == Some(me) {
                let req = Request::new(Command::Tick, now_ms());
                let _ = propose.send(Proposal { req, reply: None });
            }
        }
    });
}

/// Open `--audit-log`, if given. Exit 2 if it cannot be opened.
fn open_audit(opts: &Opts, seed: Option<&Engine>) -> Option<Arc<audit::Audit>> {
    let path = opts.audit_log.as_ref()?;
    match audit::Audit::open(path, opts.node_id) {
        Ok(a) => {
            if let Some(e) = seed {
                a.seed(e);
            }
            Some(Arc::new(a))
        }
        Err(e) => {
            eprintln!("dibsd: --audit-log {path}: {e}");
            std::process::exit(2);
        }
    }
}

#[tokio::main]
async fn main() {
    let opts = match parse_opts() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("dibsd: {e}");
            std::process::exit(2);
        }
    };
    if opts.node_id.is_none() && !opts.dev && opts.data.is_none() {
        eprintln!("dibsd: no --data, state lives in memory only and is lost on restart");
    }
    if opts.node_id.is_some() {
        let hub = Arc::new(Mutex::new(Hub {
            limits: opts.limits,
            auth: opts.auth.clone(),
            boot: now_ms(),
            durable: true,
            audit: open_audit(&opts, None),
            ..Default::default()
        }));
        start_cluster(&hub, &opts).await;
        let acceptor = tls_acceptor(&opts, &hub);
        return serve(hub, &opts.listen, opts.admin_listen.clone(), acceptor).await;
    }
    let engine = match &opts.data {
        Some(dir) => {
            std::fs::create_dir_all(dir).expect("create data dir");
            load(dir, opts.config.clone()).unwrap_or_else(|e| {
                eprintln!(
                    "dibsd: {e}
dibsd: restore the snapshot or delete it to start empty (tokens then restart at 1)"
                );
                std::process::exit(2);
            })
        }
        None => Engine::new(opts.config.clone()),
    };
    let mut engine = engine;
    if let Some(path) = &opts.policy {
        match load_policy(path) {
            Ok(file) => sync_policies(&mut engine, file),
            Err(e) => {
                eprintln!("dibsd: --policy {}: {e}", path.display());
                std::process::exit(2);
            }
        }
    }
    let hub = Arc::new(Mutex::new(Hub {
        limits: opts.limits,
        auth: opts.auth.clone(),
        audit: open_audit(&opts, Some(&engine)),
        engine,
        durable: opts.data.is_some() || opts.dev,
        manual: opts.manual_clock.then_some(0),
        ..Default::default()
    }));

    if !opts.manual_clock {
        let hub = hub.clone();
        let every = Duration::from_millis(opts.tick_ms.max(1));
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(every);
            let mut last = std::time::Instant::now();
            loop {
                iv.tick().await;
                let mut h = hub.lock().unwrap();
                let now = now_ms();
                let lag = last.elapsed().saturating_sub(every);
                last = std::time::Instant::now();
                h.metrics.tick_lag(lag.as_millis() as u64);
                let (_, events) = h.engine.apply(Command::Tick, now);
                if !events.is_empty() {
                    h.audit(now, None, None, &events);
                    h.dirty = true;
                    h.publish(&events);
                }
            }
        });
    }

    if let Some(dir) = opts.data.clone() {
        let hub = hub.clone();
        let every = Duration::from_millis(opts.snapshot_ms.max(10));
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(every);
            loop {
                iv.tick().await;
                let snap = {
                    let mut h = hub.lock().unwrap();
                    if !h.dirty {
                        continue;
                    }
                    h.dirty = false;
                    h.engine.clone()
                };
                let dir = dir.clone();
                let started = std::time::Instant::now();
                let res = tokio::task::spawn_blocking(move || save(&dir, &snap)).await;
                let ok = matches!(res, Ok(Ok(())));
                let took = started.elapsed().as_millis() as u64;
                hub.lock()
                    .unwrap()
                    .metrics
                    .snapshot_done(now_ms(), took, ok);
                if !ok {
                    eprintln!("dibsd: snapshot failed: {res:?}");
                    hub.lock().unwrap().dirty = true;
                }
            }
        });
    }

    let acceptor = tls_acceptor(&opts, &hub);

    serve(hub, &opts.listen, opts.admin_listen.clone(), acceptor).await
}

/// What the peer port needs from the flags; a bad certificate or key stops startup. Later changes to the files are
/// picked up while the node runs.
fn peer_security(opts: &Opts, hub: &Arc<Mutex<Hub>>) -> dibs_raft::PeerSecurity {
    let tls = match &opts.peer_tls {
        [Some(cert), Some(key), Some(ca)] => match tls::peer_tls(cert, key, ca) {
            Ok(t) => {
                let cell: dibs_raft::PeerTls = Arc::new(std::sync::RwLock::new(t));
                if opts.tls_reload_secs > 0 {
                    let (c, k, a) = (cert.clone(), key.clone(), ca.clone());
                    let (swap, hub) = (cell.clone(), hub.clone());
                    tls::watch(
                        vec![c.clone(), k.clone(), a.clone()],
                        Duration::from_secs(opts.tls_reload_secs),
                        "peer TLS",
                        move || {
                            *swap.write().unwrap() = tls::peer_tls(&c, &k, &a)?;
                            Ok(())
                        },
                        move |ok| hub.lock().unwrap().metrics.tls_reloaded(ok),
                    );
                }
                Some(cell)
            }
            Err(e) => {
                eprintln!("dibsd: peer TLS: {e}");
                std::process::exit(2);
            }
        },
        _ => None,
    };
    dibs_raft::PeerSecurity {
        secret: opts.peer_secret.clone(),
        tls,
    }
}

/// The TLS acceptor the flags ask for; a bad certificate or key stops startup. Later changes to the files are picked
/// up while the node runs: new connections use the new certificate, open ones are not touched.
fn tls_acceptor(opts: &Opts, hub: &Arc<Mutex<Hub>>) -> Option<tls::SharedAcceptor> {
    let (cert, key) = (opts.tls_cert.as_ref()?, opts.tls_key.as_ref()?);
    let ca = opts.tls_client_ca.clone();
    let shared = match tls::server_config(cert, key, ca.as_deref()) {
        Ok(c) => tls::SharedAcceptor::new(tokio_rustls::TlsAcceptor::from(c)),
        Err(e) => {
            eprintln!("dibsd: TLS: {e}");
            std::process::exit(2);
        }
    };
    if opts.tls_reload_secs > 0 {
        let mut paths = vec![cert.clone(), key.clone()];
        paths.extend(ca.clone());
        let (c, k) = (cert.clone(), key.clone());
        let (swap, hub) = (shared.clone(), hub.clone());
        tls::watch(
            paths,
            Duration::from_secs(opts.tls_reload_secs),
            "TLS certificate",
            move || {
                swap.replace(tokio_rustls::TlsAcceptor::from(tls::server_config(
                    &c,
                    &k,
                    ca.as_deref(),
                )?));
                Ok(())
            },
            move |ok| hub.lock().unwrap().metrics.tls_reloaded(ok),
        );
    }
    Some(shared)
}

/// The `id` of a request line, for an error that answers it without running it (`null` if the line has none).
fn request_id(line: &str) -> Value {
    #[derive(serde::Deserialize)]
    struct OnlyId {
        id: Option<Value>,
    }
    serde_json::from_str::<OnlyId>(line)
        .ok()
        .and_then(|r| r.id)
        .unwrap_or(Value::Null)
}

/// Tell a client it was turned away, if it can be told: a TLS client has not started a handshake, so it only sees the close.
async fn refuse(mut stream: tokio::net::TcpStream, why: guard::Refused, limits: Limits, tls: bool) {
    if !tls {
        let message = match why {
            guard::Refused::Total => {
                format!("the server holds {} connections", limits.max_connections)
            }
            guard::Refused::PerAddress => format!(
                "this address already has {} connections",
                limits.max_connections_per_ip
            ),
        };
        let line = annotate(
            json!({"result": "error", "code": "too_many_connections", "message": message}),
        );
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            stream.write_all(format!("{line}\n").as_bytes()),
        )
        .await;
    }
    let _ = stream.shutdown().await;
    // Read what the client already sent, for a moment, before the socket is dropped: closing with unread bytes makes the OS
    // send a reset, and a reset can throw away the line above before the client has read it. It ends at once when the
    // client closes (the SDKs do, after the line), and it never waits more than 200 ms, so a flood holds no place for long.
    use tokio::io::AsyncReadExt;
    let mut sink = [0u8; 1024];
    let _ = tokio::time::timeout(Duration::from_millis(200), async {
        while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {}
    })
    .await;
}

/// Listens like `TcpListener::bind`, but with a queue of 4096 waiting connections (tokio's is 1024), so a burst of a
/// couple of thousand clients connecting at once is not dropped by the kernel. The OS caps it at its own limit.
async fn listen_backlog(addr: &str) -> std::io::Result<TcpListener> {
    let addr = tokio::net::lookup_host(addr)
        .await?
        .next()
        .ok_or_else(|| std::io::Error::other("no address"))?;
    let socket = if addr.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind(addr)?;
    socket.listen(4096)
}

async fn serve(
    hub: Arc<Mutex<Hub>>,
    listen: &str,
    admin: Option<String>,
    tls: Option<tls::SharedAcceptor>,
) {
    let limits = hub.lock().unwrap().limits;
    let gate = guard::Admission::new(limits.max_connections, limits.max_connections_per_ip);
    let listener = listen_backlog(listen).await.expect("bind");
    let bound = listener.local_addr().expect("local addr");
    println!("dibsd: listening on {bound}");
    let _ = std::io::Write::flush(&mut std::io::stdout());
    if let Some(addr) = admin {
        tokio::spawn(admin::serve(hub.clone(), addr));
    }
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                let _ = stream.set_nodelay(true);
                let hub = hub.clone();
                let permit = match gate.admit(peer.ip()) {
                    Ok(p) => p,
                    Err(why) => {
                        hub.lock().unwrap().metrics.connection_refused();
                        tokio::spawn(refuse(stream, why, limits, tls.is_some()));
                        continue;
                    }
                };
                match tls.as_ref().map(|t| t.current()) {
                    None => {
                        tokio::spawn(async move {
                            serve_conn(hub, stream).await;
                            drop(permit);
                        });
                    }
                    Some(acceptor) => {
                        tokio::spawn(async move {
                            let _permit = permit;
                            // A client that never finishes the handshake must not hold a task for ever.
                            match tokio::time::timeout(
                                Duration::from_secs(10),
                                acceptor.accept(stream),
                            )
                            .await
                            {
                                Ok(Ok(s)) => serve_conn(hub, s).await,
                                Ok(Err(e)) => eprintln!("dibsd: TLS handshake failed: {e}"),
                                Err(_) => eprintln!("dibsd: TLS handshake timed out"),
                            }
                        });
                    }
                }
            }
            Err(e) => {
                // Out of descriptors (or similar) fails again at once; without a pause this loop spins a core and floods stderr.
                eprintln!("dibsd: accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    #[test]
    fn server_time_never_goes_backwards_and_follows_real_elapsed_time() {
        let a = now_ms();
        std::thread::sleep(Duration::from_millis(30));
        let b = now_ms();
        assert!(b >= a + 30, "{a} -> {b}");
        assert!(b < a + 5_000, "{a} -> {b}");
        // Close to the wall clock when the process starts (the anchor is the wall clock at the first call).
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as Millis;
        assert!(wall.abs_diff(b) < 5_000);
    }
}
