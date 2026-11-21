//! In-process network for tests: nodes call each other's `Raft` directly, and a
//! node can be cut off to simulate a crash or partition.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

use openraft::alias::{SnapshotOf, VoteOf};
use openraft::errors::{RPCError, ReplicationClosed, StreamingError, Unreachable};
use openraft::network::v2::RaftNetworkV2;
use openraft::network::{RPCOption, RaftNetworkFactory};
use openraft::raft::{
    AppendEntriesRequest, AppendResult, SnapshotResponse, VoteRequest, VoteResponse,
};
use openraft::OptionalSend;

use crate::{Node, NodeId, Raft, TypeConfig};

#[derive(Clone, Default)]
pub struct Router {
    nodes: Arc<Mutex<BTreeMap<NodeId, Raft>>>,
    cut: Arc<Mutex<BTreeSet<NodeId>>>,
    /// Directed pairs `(from, to)` whose messages are dropped.
    blocked: Arc<Mutex<BTreeSet<(NodeId, NodeId)>>>,
}

impl Router {
    pub fn register(&self, id: NodeId, raft: Raft) {
        self.nodes.lock().unwrap().insert(id, raft);
    }

    /// Cut a node off: nothing reaches it and nothing it sends is delivered.
    pub fn cut(&self, id: NodeId) {
        self.cut.lock().unwrap().insert(id);
    }

    pub fn heal(&self, id: NodeId) {
        self.cut.lock().unwrap().remove(&id);
    }

    /// Split the cluster: nodes in different groups cannot reach each other.
    /// Replaces any earlier split; a node in no group is cut off from all.
    pub fn partition(&self, groups: &[&[NodeId]]) {
        let all: BTreeSet<NodeId> = self.nodes.lock().unwrap().keys().copied().collect();
        let group_of = |n: NodeId| groups.iter().position(|g| g.contains(&n));
        let mut blocked = self.blocked.lock().unwrap();
        blocked.clear();
        for a in &all {
            for b in &all {
                if a != b && (group_of(*a).is_none() || group_of(*a) != group_of(*b)) {
                    blocked.insert((*a, *b));
                }
            }
        }
    }

    /// Remove any split made by `partition`.
    pub fn heal_partitions(&self) {
        self.blocked.lock().unwrap().clear();
    }

    fn route(&self, from: NodeId, to: NodeId) -> Result<Raft, Unreachable<TypeConfig>> {
        let cut = self.cut.lock().unwrap();
        if cut.contains(&from) || cut.contains(&to) {
            return Err(unreachable("partitioned"));
        }
        drop(cut);
        if self.blocked.lock().unwrap().contains(&(from, to)) {
            return Err(unreachable("partitioned"));
        }
        self.nodes
            .lock()
            .unwrap()
            .get(&to)
            .cloned()
            .ok_or_else(|| unreachable("no such node"))
    }
}

fn unreachable(why: &str) -> Unreachable<TypeConfig> {
    Unreachable::new(&std::io::Error::other(why.to_owned()))
}

pub struct NetworkFactory {
    me: NodeId,
    router: Router,
}

impl NetworkFactory {
    pub fn new(me: NodeId, router: Router) -> Self {
        Self { me, router }
    }
}

impl RaftNetworkFactory<TypeConfig> for NetworkFactory {
    type Network = Link;

    async fn new_client(&mut self, target: NodeId, _node: &Node) -> Link {
        Link {
            me: self.me,
            target,
            router: self.router.clone(),
        }
    }
}

pub struct Link {
    me: NodeId,
    target: NodeId,
    router: Router,
}

impl Link {
    fn peer(&self) -> Result<Raft, RPCError<TypeConfig>> {
        self.router
            .route(self.me, self.target)
            .map_err(RPCError::Unreachable)
    }
}

impl RaftNetworkV2<TypeConfig> for Link {
    type SnapshotData = Cursor<Vec<u8>>;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        self.peer()?
            .append_entries(rpc)
            .await
            .map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.peer()?
            .vote(rpc)
            .await
            .map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))
    }

    async fn pre_vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.peer()?
            .pre_vote(rpc)
            .await
            .map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<TypeConfig>,
        snapshot: SnapshotOf<TypeConfig, Self::SnapshotData>,
        _cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        let peer = self.peer()?;
        peer.install_full_snapshot(vote, snapshot)
            .await
            .map_err(|e| StreamingError::Unreachable(Unreachable::new(&e)))
    }
}
