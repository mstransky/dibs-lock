//! The admin listener: plain HTTP on its own port (`--admin-listen`, off by
//! default). `/metrics` (Prometheus text), `/healthz`, `/readyz` and
//! `/debug/keys`. Read-only: nothing here can change a claim, and record data
//! (versions, intents) is never exposed.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use dibs_core::{EndReason, Event, Why};
use dibs_raft::openraft::async_runtime::watch::WatchReceiver;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::{leader_has_quorum, now_ms, Hub};

/// Counters of what the server has published since it started.
#[derive(Default)]
pub struct Metrics {
    granted: AtomicU64,
    granted_cut_in: AtomicU64,
    reverted: AtomicU64,
    ended_released: AtomicU64,
    ended_left: AtomicU64,
    ended_expired: AtomicU64,
    ended_not_acked: AtomicU64,
    ended_broken: AtomicU64,
    reserved: AtomicU64,
    changed: AtomicU64,
    queue_changed: AtomicU64,
    reprioritized: AtomicU64,
    turn_requested: AtomicU64,
    turn_declined: AtomicU64,
    turn_answered: AtomicU64,
    granted_admin: AtomicU64,
    viewers_joined: AtomicU64,
    requests: AtomicU64,
    slow_readers_closed: AtomicU64,
    connections_refused: AtomicU64,
    tls_reloads: AtomicU64,
    tls_reload_failures: AtomicU64,
    rate_limited: AtomicU64,
    auth_failed: AtomicU64,
    tick_lag_ms: AtomicU64,
    tick_lag_max_ms: AtomicU64,
    snapshot_ok_at: AtomicU64,
    snapshot_ms: AtomicU64,
    snapshot_failures: AtomicU64,
    no_leader_ms: AtomicU64,
    peer_skew_ms: AtomicU64,
    peer_config_mismatches: AtomicU64,
    snapshots_installed: AtomicU64,
}

impl Metrics {
    pub fn observe(&self, e: &Event) {
        let c = match e {
            Event::Granted {
                cut_in,
                why,
                request,
                ..
            } => {
                if *cut_in {
                    self.granted_cut_in.fetch_add(1, Relaxed);
                }
                if request.is_some() {
                    self.turn_answered.fetch_add(1, Relaxed);
                }
                if *why == Some(Why::Admin) {
                    self.granted_admin.fetch_add(1, Relaxed);
                }
                &self.granted
            }
            Event::TurnRequested { .. } => &self.turn_requested,
            Event::TurnDeclined { .. } => &self.turn_declined,
            Event::Reverted { .. } => &self.reverted,
            Event::Reserved { .. } => &self.reserved,
            Event::Ended { reason, .. } => match reason {
                EndReason::Released => &self.ended_released,
                EndReason::Left => &self.ended_left,
                EndReason::Expired => &self.ended_expired,
                EndReason::NotAcked => &self.ended_not_acked,
                EndReason::Broken => &self.ended_broken,
            },
            Event::Changed { .. } => &self.changed,
            Event::QueueChanged { .. } => &self.queue_changed,
            Event::Reprioritized { .. } => &self.reprioritized,
            Event::ViewerJoined { .. } => &self.viewers_joined,
            Event::ViewerLeft { .. } => return,
        };
        c.fetch_add(1, Relaxed);
    }

    /// How late the ticker ran against its interval.
    pub fn tick_lag(&self, ms: u64) {
        self.tick_lag_ms.store(ms, Relaxed);
        self.tick_lag_max_ms.fetch_max(ms, Relaxed);
    }

    pub fn snapshot_done(&self, at: u64, took_ms: u64, ok: bool) {
        if ok {
            self.snapshot_ok_at.store(at, Relaxed);
            self.snapshot_ms.store(took_ms, Relaxed);
        } else {
            self.snapshot_failures.fetch_add(1, Relaxed);
        }
    }

    /// Time this node spent with no leader known (cluster): new writes fail closed meanwhile.
    /// The largest clock difference to any peer and how many peers report other engine settings, from the last probe.
    pub fn peers_compared(&self, skew_ms: u64, config_mismatches: u64) {
        self.peer_skew_ms.store(skew_ms, Relaxed);
        self.peer_config_mismatches
            .store(config_mismatches, Relaxed);
    }

    pub fn no_leader(&self, ms: u64) {
        self.no_leader_ms.fetch_add(ms, Relaxed);
    }

    /// A snapshot from the leader replaced this node's state (it had fallen behind the purged log).
    pub fn snapshot_installed(&self) {
        self.snapshots_installed.fetch_add(1, Relaxed);
    }

    pub fn request(&self) {
        self.requests.fetch_add(1, Relaxed);
    }

    pub fn auth_failed(&self) {
        self.auth_failed.fetch_add(1, Relaxed);
    }

    pub fn slow_reader_closed(&self) {
        self.slow_readers_closed.fetch_add(1, Relaxed);
    }

    pub fn tls_reloaded(&self, ok: bool) {
        if ok {
            &self.tls_reloads
        } else {
            &self.tls_reload_failures
        }
        .fetch_add(1, Relaxed);
    }

    pub fn connection_refused(&self) {
        self.connections_refused.fetch_add(1, Relaxed);
    }

    pub fn rate_limited(&self) {
        self.rate_limited.fetch_add(1, Relaxed);
    }
}

fn metric(out: &mut String, name: &str, kind: &str, help: &str, samples: &[(&str, u64)]) {
    let _ = writeln!(out, "# HELP dibs_{name} {help}");
    let _ = writeln!(out, "# TYPE dibs_{name} {kind}");
    for (labels, v) in samples {
        if labels.is_empty() {
            let _ = writeln!(out, "dibs_{name} {v}");
        } else {
            let _ = writeln!(out, "dibs_{name}{{{labels}}} {v}");
        }
    }
}

fn render_metrics(hub: &Hub) -> String {
    let m = &hub.metrics;
    let (mut keys, mut owned, mut waiting, mut deepest, mut viewers, mut unacked) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut cutin_max, mut cutin_spent_keys) = (0u64, 0u64);
    hub.read(|e| {
        let cap = e.config.cutin_cap_ms;
        for (_, r) in e.records() {
            keys += 1;
            owned += r.owner.is_some() as u64;
            unacked += r.owner.as_ref().is_some_and(|o| !o.acked) as u64;
            waiting += r.queue.len() as u64;
            deepest = deepest.max(r.queue.len() as u64);
            viewers += r.viewers.len() as u64;
            cutin_max = cutin_max.max(r.cutin_spent_ms);
            cutin_spent_keys += (r.cutin_spent_ms >= cap) as u64;
        }
    });
    let g = |a: &AtomicU64| a.load(Relaxed);
    let mut o = String::new();
    let gauge = |o: &mut String, n: &str, h: &str, v: u64| metric(o, n, "gauge", h, &[("", v)]);
    let counter = |o: &mut String, n: &str, h: &str, v: u64| metric(o, n, "counter", h, &[("", v)]);
    gauge(
        &mut o,
        "active_keys",
        "Keys with an owner, a waiter or a viewer.",
        keys,
    );
    gauge(&mut o, "owned_keys", "Keys that have an owner.", owned);
    gauge(
        &mut o,
        "unacknowledged_owners",
        "Owners granted but not yet renewed.",
        unacked,
    );
    gauge(&mut o, "queue_depth", "Waiters over all keys.", waiting);
    gauge(
        &mut o,
        "queue_depth_max",
        "Longest queue of any key.",
        deepest,
    );
    gauge(&mut o, "viewers", "Read-presence claims.", viewers);
    gauge(
        &mut o,
        "cutin_spent_ms_max",
        "The most time any key has spent on cut-in grants since its cut-in budget last reset.",
        cutin_max,
    );
    gauge(
        &mut o,
        "cutin_budget_spent_keys",
        "Keys whose cut-in budget is used up (short waiters no longer jump the line there).",
        cutin_spent_keys,
    );
    gauge(
        &mut o,
        "connections",
        "Open client connections.",
        hub.conns.len() as u64,
    );
    gauge(
        &mut o,
        "uptime_seconds",
        "Seconds since the process started.",
        now_ms().saturating_sub(hub.boot) / 1000,
    );
    gauge(
        &mut o,
        "tick_lag_ms",
        "How late the last expiry tick ran against its interval.",
        hub.metrics.tick_lag_ms.load(Relaxed),
    );
    gauge(
        &mut o,
        "tick_lag_max_ms",
        "Worst tick lag since start.",
        hub.metrics.tick_lag_max_ms.load(Relaxed),
    );
    let ok_at = hub.metrics.snapshot_ok_at.load(Relaxed);
    if ok_at > 0 {
        gauge(
            &mut o,
            "snapshot_age_seconds",
            "Seconds since the last successful snapshot.",
            now_ms().saturating_sub(ok_at) / 1000,
        );
        gauge(
            &mut o,
            "snapshot_duration_ms",
            "Time the last successful snapshot took to write.",
            hub.metrics.snapshot_ms.load(Relaxed),
        );
    }
    counter(
        &mut o,
        "no_leader_seconds_total",
        "Seconds this node spent with no leader known (cluster); writes fail closed meanwhile.",
        hub.metrics.no_leader_ms.load(Relaxed) / 1000,
    );
    gauge(
        &mut o,
        "peer_clock_skew_ms",
        "Largest clock difference to any other node at the last probe (cluster). A failover to a node whose clock is ahead cuts leases short by this much.",
        hub.metrics.peer_skew_ms.load(Relaxed),
    );
    gauge(
        &mut o,
        "peer_config_mismatches",
        "Other nodes that report different engine settings (--max-records and the like) at the last probe (cluster). Replicas must have identical flags.",
        hub.metrics.peer_config_mismatches.load(Relaxed),
    );
    counter(
        &mut o,
        "snapshot_failures_total",
        "Snapshot writes that failed.",
        hub.metrics.snapshot_failures.load(Relaxed),
    );
    counter(
        &mut o,
        "requests_total",
        "Client requests handled.",
        g(&m.requests),
    );
    counter(
        &mut o,
        "slow_readers_closed_total",
        "Connections closed because they stopped reading and --max-outbound-bytes piled up.",
        g(&m.slow_readers_closed),
    );
    counter(
        &mut o,
        "connections_refused_total",
        "Connections closed at accept because --max-connections or --max-connections-per-ip was reached.",
        g(&m.connections_refused),
    );
    counter(
        &mut o,
        "tls_reloads_total",
        "Times a changed certificate, key or CA file was loaded without a restart.",
        g(&m.tls_reloads),
    );
    counter(
        &mut o,
        "tls_reload_failures_total",
        "Times a changed certificate, key or CA file could not be loaded; the old one stays in use.",
        g(&m.tls_reload_failures),
    );
    counter(
        &mut o,
        "rate_limited_total",
        "Requests refused because a connection went over --max-requests-per-sec.",
        g(&m.rate_limited),
    );
    counter(
        &mut o,
        "auth_failures_total",
        "Auth requests with an unknown token.",
        g(&m.auth_failed),
    );
    counter(&mut o, "grants_total", "Ownership grants.", g(&m.granted));
    counter(
        &mut o,
        "cut_in_grants_total",
        "Grants ahead of the FIFO head.",
        g(&m.granted_cut_in),
    );
    counter(
        &mut o,
        "reverts_total",
        "Delegations returned to the delegator.",
        g(&m.reverted),
    );
    metric(
        &mut o,
        "claims_ended_total",
        "counter",
        "Claims that ended, by reason (expired and not_acked mean the actor went away).",
        &[
            ("reason=\"released\"", g(&m.ended_released)),
            ("reason=\"left\"", g(&m.ended_left)),
            ("reason=\"expired\"", g(&m.ended_expired)),
            ("reason=\"not_acked\"", g(&m.ended_not_acked)),
            ("reason=\"broken\"", g(&m.ended_broken)),
        ],
    );
    counter(
        &mut o,
        "reservations_total",
        "Offline reservations granted or extended.",
        g(&m.reserved),
    );
    counter(
        &mut o,
        "changes_total",
        "Versions committed through release.",
        g(&m.changed),
    );
    counter(
        &mut o,
        "queue_changes_total",
        "Queue change events.",
        g(&m.queue_changed),
    );
    counter(
        &mut o,
        "turn_requests_total",
        "Requests for a turn made by waiters (ADR 0013).",
        g(&m.turn_requested),
    );
    counter(
        &mut o,
        "turn_declines_total",
        "Requests for a turn that the owner declined.",
        g(&m.turn_declined),
    );
    counter(
        &mut o,
        "turn_requests_answered_total",
        "Grants to a waiter that had a request for a turn open, by any route (delegate, an administrator, or the normal order).",
        g(&m.turn_answered),
    );
    counter(
        &mut o,
        "grants_admin_total",
        "Grants to the waiter an administrator named when breaking a hold.",
        g(&m.granted_admin),
    );
    counter(
        &mut o,
        "reprioritizations_total",
        "Waiter urgency changes.",
        g(&m.reprioritized),
    );
    counter(
        &mut o,
        "viewers_joined_total",
        "Viewers that started observing.",
        g(&m.viewers_joined),
    );
    if let Some(c) = &hub.cluster {
        let rm = c.raft.metrics().borrow_watched().clone();
        let single = c.peers.len() == 1;
        let serving =
            rm.current_leader == Some(c.me) && leader_has_quorum(&rm, single) == Some(true);
        let last = rm.last_log_index.unwrap_or(0);
        let applied = rm.last_applied.map_or(0, |l| l.index);
        gauge(
            &mut o,
            "raft_is_leader",
            "1 if this node leads with a recent quorum.",
            serving as u64,
        );
        gauge(
            &mut o,
            "raft_has_leader",
            "1 if this node knows a leader.",
            rm.current_leader.is_some() as u64,
        );
        gauge(&mut o, "raft_term", "Current Raft term.", rm.current_term);
        gauge(
            &mut o,
            "raft_last_log_index",
            "Last log index on this node.",
            last,
        );
        gauge(
            &mut o,
            "raft_last_applied_index",
            "Last applied log index.",
            applied,
        );
        counter(
            &mut o,
            "raft_snapshots_installed_total",
            "Snapshots received from the leader (this node had fallen behind the purged log).",
            hub.metrics.snapshots_installed.load(Relaxed),
        );
        #[cfg(feature = "fault-injection")]
        gauge(
            &mut o,
            "fault_injection",
            "1 in a build that obeys the test-only `fault` and `cut` files; absent in a normal build.",
            1,
        );
        let snap = rm.snapshot.map_or(0, |l| l.index);
        gauge(
            &mut o,
            "raft_snapshot_index",
            "Log index the last Raft snapshot covers (0 if none yet).",
            snap,
        );
        gauge(
            &mut o,
            "raft_entries_since_snapshot",
            "Applied log entries not yet covered by a snapshot: how much a restart replays and how far the log can grow.",
            applied.saturating_sub(snap),
        );
        gauge(
            &mut o,
            "raft_apply_lag",
            "Log entries not yet applied.",
            last.saturating_sub(applied),
        );
    }
    o
}

fn debug_keys(hub: &Hub) -> String {
    let now = hub.now();
    let rows: Vec<_> = hub.read(|e| {
        let mut all: Vec<_> = e.records().collect();
        all.sort_by(|a, b| a.0.cmp(b.0));
        all.into_iter()
            .map(|(k, r)| {
                json!({
                    "key": k,
                    "owner": r.owner.as_ref().map(|o| json!({
                        "actor": o.actor.id, "token": o.token, "acked": o.acked,
                        "expires_in_ms": o.expires_at as i64 - now as i64,
                    })),
                    "waiting": r.queue.iter().map(|w| json!({
                        "actor": w.actor.id, "token": w.token,
                        "waited_ms": now.saturating_sub(w.since),
                    })).collect::<Vec<_>>(),
                    "viewers": r.viewers.len(),
                })
            })
            .collect()
    });
    serde_json::to_string(&json!({"keys": rows})).expect("serializes")
}

/// `(status, content type, body)`.
fn route(hub: &Hub, path: &str) -> (u16, &'static str, String) {
    const TEXT: &str = "text/plain; version=0.0.4";
    match path {
        "/healthz" => (200, TEXT, "ok\n".into()),
        "/readyz" => match &hub.cluster {
            Some(c) if c.raft.metrics().borrow_watched().current_leader.is_none() => {
                (503, TEXT, "no leader\n".into())
            }
            _ => (200, TEXT, "ready\n".into()),
        },
        "/metrics" => (200, TEXT, render_metrics(hub)),
        "/debug/keys" => (200, "application/json", debug_keys(hub)),
        _ => (404, TEXT, "not found\n".into()),
    }
}

async fn handle(hub: Arc<Mutex<Hub>>, mut s: TcpStream) {
    // Read to the end of the headers, so closing never leaves unread bytes
    // behind (which would reset the connection under the client).
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while buf.len() < 8192 && !buf.windows(4).any(|w| w == [13, 10, 13, 10]) {
        match s.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let mut parts = head.split_whitespace();
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let path = path.split('?').next().unwrap_or("");
    let (status, ctype, body) = if method == "GET" || method == "HEAD" {
        route(&hub.lock().unwrap(), path)
    } else {
        (405, "text/plain", "read-only\n".into())
    };
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Service Unavailable",
    };
    let body = if method == "HEAD" {
        String::new()
    } else {
        body
    };
    let out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
    let _ = s.write_all(out.as_bytes()).await;
    let _ = s.shutdown().await;
}

pub async fn serve(hub: Arc<Mutex<Hub>>, listen: String) {
    let listener = TcpListener::bind(&listen).await.expect("bind admin");
    println!(
        "dibsd: admin listening on {}",
        listener.local_addr().expect("addr")
    );
    let _ = std::io::Write::flush(&mut std::io::stdout());
    loop {
        if let Ok((s, _)) = listener.accept().await {
            tokio::spawn(handle(hub.clone(), s));
        }
    }
}
