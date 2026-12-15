//! The audit log (rule 5, "auditable"): one JSON object per line for every
//! grant, delegation, revert, end (released, left, expired, skipped because it
//! was never acknowledged) and reprioritization. `--audit-log FILE` appends to a
//! file, `--audit-log -` writes to stderr.
//!
//! Events do not carry the actor, so the log keeps a token -> actor map learned
//! from the commands it sees. Claims that predate this process (loaded from a
//! snapshot, or from the Raft log before a restart) show `"actor": null` until
//! they are seen again. On a cluster every node logs what it applies, and a node
//! that restarts replays entries after its last snapshot, so those lines can
//! repeat: `(key, seq)` identifies a line.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Mutex;

use dibs_core::{Command, Engine, Event, Millis, Reply};
use serde_json::{json, Value};

pub struct Audit {
    sink: Mutex<Box<dyn Write + Send>>,
    node: Option<u64>,
    actors: Mutex<HashMap<u64, String>>,
}

impl Audit {
    pub fn open(path: &str, node: Option<u64>) -> std::io::Result<Audit> {
        let sink: Box<dyn Write + Send> = if path == "-" {
            Box::new(std::io::stderr())
        } else {
            Box::new(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)?,
            )
        };
        Ok(Audit {
            sink: Mutex::new(sink),
            node,
            actors: Mutex::default(),
        })
    }

    /// Learn who holds the claims of a loaded engine.
    pub fn seed(&self, e: &Engine) {
        let mut a = self.actors.lock().unwrap();
        for (_, r) in e.records() {
            for c in r.owner.iter().chain(&r.suspended).chain(&r.queue) {
                a.insert(c.token, c.actor.id.clone());
            }
            for v in &r.viewers {
                a.insert(v.token, v.actor.id.clone());
            }
        }
    }

    fn line(&self, ts: Millis, mut v: Value) {
        v["ts"] = json!(ts);
        if let Some(n) = self.node {
            v["node"] = json!(n);
        }
        let mut s = serde_json::to_string(&v).expect("audit serializes");
        s.push('\n');
        let mut sink = self.sink.lock().unwrap();
        let _ = sink.write_all(s.as_bytes());
        let _ = sink.flush();
    }

    /// Record what one applied command (or tick, with `cmd: None`) did.
    pub fn record(
        &self,
        ts: Millis,
        cmd: Option<&Command>,
        reply: Option<&Reply>,
        events: &[Event],
    ) {
        let actor = |t: u64| self.actors.lock().unwrap().get(&t).cloned();
        if let (Some(cmd), Some(reply)) = (cmd, reply) {
            let who = match cmd {
                Command::Acquire { actor, .. } | Command::Observe { actor, .. } => Some(actor),
                _ => None,
            };
            if let (Command::Break { key, then, by }, Reply::Ok) = (cmd, reply) {
                self.line(
                    ts,
                    json!({"event": "broken", "key": key, "by": by, "then": then}),
                );
            }
            if let (
                Command::BreakOwner {
                    key,
                    token,
                    then,
                    by,
                },
                Reply::Ok,
            ) = (cmd, reply)
            {
                self.line(
                    ts,
                    json!({"event": "broken", "key": key, "token": token, "by": by, "then": then}),
                );
            }
            if let (Command::AcquireMany { actor, .. }, Reply::Owners { owners }) = (cmd, reply) {
                for h in owners {
                    self.actors
                        .lock()
                        .unwrap()
                        .insert(h.token, actor.id.clone());
                    self.line(
                        ts,
                        json!({"event": "granted", "key": h.key, "token": h.token,
                               "actor": actor.id, "why": "immediate", "expires_at": h.expires_at}),
                    );
                }
            }
            let token = match reply {
                Reply::Owner { token, .. }
                | Reply::Queued { token, .. }
                | Reply::Viewer { token, .. } => Some(*token),
                _ => None,
            };
            if let (Some(who), Some(token)) = (who, token) {
                self.actors.lock().unwrap().insert(token, who.id.clone());
                // An acquire on a free key owns it at once, with no event.
                if let (Command::Acquire { key, .. }, Reply::Owner { expires_at, .. }) =
                    (cmd, reply)
                {
                    self.line(
                        ts,
                        json!({"event": "granted", "key": key, "token": token,
                               "actor": who.id, "why": "immediate", "expires_at": expires_at}),
                    );
                }
            }
        }
        for e in events {
            match e {
                Event::Granted {
                    seq,
                    key,
                    token,
                    expires_at,
                    cut_in,
                    why,
                    request,
                } => self.line(
                    ts,
                    json!({"event": "granted", "key": key, "seq": seq, "token": token,
                           "actor": actor(*token), "why": why, "cut_in": cut_in,
                           "delegated": why.is_none(), "expires_at": expires_at,
                           "answered_request": request}),
                ),
                Event::TurnRequested {
                    seq,
                    key,
                    token,
                    request,
                } => self.line(
                    ts,
                    json!({"event": "turn_requested", "key": key, "seq": seq, "token": token,
                           "actor": actor(*token), "by": request.actor, "reason": request.reason,
                           "need_ms": request.need_ms}),
                ),
                Event::TurnDeclined {
                    seq,
                    key,
                    token,
                    actor: by,
                    note,
                } => self.line(
                    ts,
                    json!({"event": "turn_declined", "key": key, "seq": seq, "token": token,
                           "actor": actor(*token), "by": by.id, "note": note}),
                ),
                Event::Reverted {
                    seq, key, token, ..
                } => self.line(
                    ts,
                    json!({"event": "reverted", "key": key, "seq": seq, "token": token,
                           "actor": actor(*token)}),
                ),
                Event::Ended {
                    seq,
                    key,
                    token,
                    reason,
                } => {
                    self.line(
                        ts,
                        json!({"event": "ended", "key": key, "seq": seq, "token": token,
                               "actor": actor(*token), "reason": reason}),
                    );
                    self.actors.lock().unwrap().remove(token);
                }
                Event::Reprioritized {
                    seq,
                    key,
                    token,
                    from,
                    to,
                    actor: by,
                } => self.line(
                    ts,
                    json!({"event": "reprioritized", "key": key, "seq": seq, "token": token,
                           "actor": actor(*token), "from": from, "to": to, "by": by.id}),
                ),
                Event::Reserved {
                    seq,
                    key,
                    token,
                    expires_at,
                    first_at,
                } => self.line(
                    ts,
                    json!({"event": "reserved", "key": key, "seq": seq, "token": token,
                           "actor": actor(*token), "expires_at": expires_at, "first_at": first_at}),
                ),
                Event::ViewerLeft { token, .. } => {
                    self.actors.lock().unwrap().remove(token);
                }
                Event::Changed { .. } | Event::QueueChanged { .. } | Event::ViewerJoined { .. } => {
                }
            }
        }
    }
}
