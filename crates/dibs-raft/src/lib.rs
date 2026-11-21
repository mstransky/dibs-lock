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

pub use log_store::LogStore;
pub use network::{NetworkFactory, Router};
pub use state_machine::StateMachine;
pub use tcp::{serve_peers, TcpLink, TcpNetwork};

/// One replicated log entry: the command and the leader's clock reading.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub cmd: Command,
    pub now: Millis,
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
        Node = openraft::BasicNode,
);

pub type NodeId = u64;
pub type Raft = openraft::Raft<TypeConfig, StateMachine>;
