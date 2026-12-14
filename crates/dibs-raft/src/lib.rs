#![forbid(unsafe_code)]
//! Raft replication for `dibs-core` (ADR 0002, ADR 0008).
//!
//! Each mutating [`Command`] is one log entry. The leader stamps `now` into the
//! entry; every replica applies `max(entry.now, last applied now)`, so time
//! never goes backwards across a failover. `dibs-core` itself stays pure.

mod log_store;
mod network;
mod state_machine;
mod tcp;

use std::fmt;

use dibs_core::{Command, Event, Millis, Reply};
use serde::{Deserialize, Serialize};

pub use log_store::{Fault, LogStore};
pub use network::{NetworkFactory, Router};
pub use state_machine::{InstallHook, SnapshotHook, StateMachine};
pub use tcp::{
    serve_peers, serve_peers_info, serve_peers_with, InfoFn, LinkFaults, PeerCaps, PeerInfo,
    PeerSecurity, PeerTls, TcpLink, TcpNetwork, FEATURES,
};

pub use openraft;

/// A cluster member: where peers reach it and where clients reach it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    /// Raft peer address.
    pub addr: String,
    /// Client (NDJSON) address, handed out in `not_leader` redirects.
    #[serde(default)]
    pub client: String,
}

impl Node {
    pub fn new(addr: impl Into<String>, client: impl Into<String>) -> Self {
        Self {
            addr: addr.into(),
            client: client.into(),
        }
    }
}

impl fmt::Display for Node {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} (clients {})", self.addr, self.client)
    }
}

/// Who proposed an entry, so the node holding the client connection can send
/// the reply in log order, before the events it caused.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Origin {
    pub node: NodeId,
    /// Process start time of the proposing node: a replayed entry from an earlier
    /// run must not reach a new connection that reuses its number.
    pub boot: Millis,
    pub conn: u64,
    pub id: serde_json::Value,
}

/// One replicated log entry: the command and the leader's clock reading.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub cmd: Command,
    pub now: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

impl Request {
    pub fn new(cmd: Command, now: Millis) -> Self {
        Self {
            cmd,
            now,
            origin: None,
        }
    }
}

impl fmt::Display for Request {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:?}@{}", self.cmd, self.now)
    }
}

/// What applying a [`Request`] produced.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Response {
    pub reply: Reply,
    pub events: Vec<Event>,
}

openraft::declare_raft_types!(
    /// Raft type configuration for Dibs.
    pub TypeConfig:
        D = Request,
        R = Response,
        Node = Node,
);

pub type NodeId = u64;
pub type Raft = openraft::Raft<TypeConfig, StateMachine>;
