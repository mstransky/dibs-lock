//! Node-to-node transport: one JSON line per request and per response over a
//! persistent TCP connection. Peers are addressed by `Node::addr`.

use std::collections::BTreeSet;
use std::future::Future;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use openraft::alias::{LogIdOf, SnapshotMetaOf, SnapshotOf, VoteOf};
use openraft::errors::{RPCError, ReplicationClosed, StreamingError, Unreachable};
use openraft::network::v2::RaftNetworkV2;
use openraft::network::{RPCOption, RaftNetworkFactory};
use openraft::raft::{
    AppendEntriesRequest, AppendError, AppendResult, SnapshotResponse, StreamAppendError,
    VoteRequest, VoteResponse,
};
use openraft::OptionalSend;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::{Node, Raft, TypeConfig};

/// Mutual-TLS parts that can be swapped while the node runs: each new connection reads the current pair.
pub type PeerTls = std::sync::Arc<std::sync::RwLock<(TlsAcceptor, TlsConnector)>>;

/// What protects the peer port. Both parts are optional and independent.
#[derive(Clone, Default)]
pub struct PeerSecurity {
    /// A shared secret each peer sends as its first line.
    pub secret: Option<String>,
    /// Mutual TLS: `acceptor` for the listener, `connector` for links to other nodes. The server name a link checks
    /// is the host part of the peer's address.
    pub tls: Option<PeerTls>,
}

impl PeerSecurity {
    pub fn secret(secret: Option<String>) -> Self {
        Self { secret, tls: None }
    }
}

trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + Sync {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + Sync> Io for T {}
type Conn = Box<dyn Io>;

const RPC_TIMEOUT: Duration = Duration::from_secs(2);
/// A snapshot chunk is large, so it gets longer.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(30);
/// A peer connection that sends nothing for this long is closed. A peer that is gone without a FIN (power loss, a
/// dropped route) would otherwise hold a task and a socket for ever; a live peer reconnects on its next call.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest message a peer may send. A snapshot travels in chunks of `CHUNK` bytes (twice that as hex), so this is
/// generous. The shared-secret line is held to `MAX_AUTH_LINE`.
const MAX_MESSAGE: usize = 4 << 20;
/// Raw snapshot bytes per message.
const CHUNK: usize = 256 << 10;
/// The most a receiver will gather for one snapshot before it gives up on it.
const MAX_SNAPSHOT: usize = 4 << 30;
const MAX_AUTH_LINE: usize = 4096;

/// One line of at most `max` bytes (without the newline), or `None` at end of input. A longer line is an error and
/// at most `max + 1` bytes are buffered.
async fn read_capped<R: AsyncBufRead + Unpin>(
    r: &mut R,
    max: usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    let n = (&mut *r)
        .take(max as u64 + 1)
        .read_until(b'\n', &mut buf)
        .await?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    } else if buf.len() > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "message too long",
        ));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| std::io::ErrorKind::InvalidData.into())
}

/// The optional log commands this build can apply. A leader proposes one only when every other member lists it, so an
/// older node never receives an entry it cannot read (ADR 0014).
pub const FEATURES: &[&str] = &["acquire_many", "break_guard"];

/// What a node tells its peers besides its features, so an operator can see a difference before it matters (ADR 0015):
/// a fingerprint of the engine settings that every replica must share, and the node's own clock.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    /// Empty when the node does not report one.
    #[serde(default)]
    pub config: String,
    /// The node's time in milliseconds when it answered; 0 when it does not report one.
    #[serde(default)]
    pub now_ms: u64,
}

/// Produces a node's [`PeerInfo`] each time a peer asks.
pub type InfoFn = Arc<dyn Fn() -> PeerInfo + Send + Sync>;

/// A peer's answer to [`TcpNetwork::probe`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerCaps {
    pub features: Vec<String>,
    pub info: PeerInfo,
}

#[derive(Serialize, Deserialize)]
enum Rpc {
    Append(AppendEntriesRequest<TypeConfig>),
    Vote(VoteRequest<TypeConfig>),
    PreVote(VoteRequest<TypeConfig>),
    /// Which optional log commands this node can apply (see [`FEATURES`]). A node that does not know this request
    /// answers `Resp::Err`, which is how the asker learns it is older.
    Caps,
    /// One piece of a snapshot, in order on one connection; `offset` is where it starts and `last` ends the snapshot.
    SnapshotChunk {
        vote: VoteOf<TypeConfig>,
        meta: SnapshotMetaOf<TypeConfig>,
        offset: u64,
        last: bool,
        /// Hex of the bytes (a JSON array of numbers would be 3-4 times larger).
        data: String,
    },
}

fn to_hex(b: &[u8]) -> String {
    const D: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(D[(x >> 4) as usize] as char);
        s.push(D[(x & 15) as usize] as char);
    }
    s
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    let d = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) {
        return None;
    }
    b.chunks(2)
        .map(|p| Some(d(p[0])? << 4 | d(p[1])?))
        .collect()
}

#[derive(Serialize, Deserialize)]
enum Resp {
    Append(Result<Option<LogIdOf<TypeConfig>>, StreamAppendError<TypeConfig>>),
    Vote(VoteResponse<TypeConfig>),
    Snapshot(SnapshotResponse<TypeConfig>),
    /// A snapshot chunk was taken; more follow.
    Chunk,
    Caps {
        features: Vec<String>,
        #[serde(default)]
        info: PeerInfo,
    },
    Err(String),
}

fn down(why: impl ToString) -> Unreachable<TypeConfig> {
    Unreachable::new(&std::io::Error::other(why.to_string()))
}

/// Answer peers' RPCs against `raft` until the listener fails.
/// Answer peers' RPCs against `raft` until the listener fails. With a secret in `security`, a peer must send it as its
/// first line (`{"auth": SECRET}`) or the connection is closed; with TLS it must complete a mutual handshake first.
pub async fn serve_peers(raft: Raft, listener: TcpListener, security: PeerSecurity) {
    serve_peers_with(raft, listener, security, IDLE_TIMEOUT, MAX_MESSAGE).await;
}

/// `serve_peers` that also reports `info` when a peer asks for this node's capabilities.
pub async fn serve_peers_info(
    raft: Raft,
    listener: TcpListener,
    security: PeerSecurity,
    info: InfoFn,
) {
    serve_inner(
        raft,
        listener,
        security,
        IDLE_TIMEOUT,
        MAX_MESSAGE,
        Some(info),
    )
    .await;
}

/// `serve_peers` with its own limits (a connection that sends nothing for `idle` is closed; a message longer than
/// `max_message` bytes closes it too), for tests.
pub async fn serve_peers_with(
    raft: Raft,
    listener: TcpListener,
    security: PeerSecurity,
    idle: Duration,
    max_message: usize,
) {
    serve_inner(raft, listener, security, idle, max_message, None).await;
}

async fn serve_inner(
    raft: Raft,
    listener: TcpListener,
    security: PeerSecurity,
    idle: Duration,
    max_message: usize,
    info: Option<InfoFn>,
) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let _ = stream.set_nodelay(true);
        let raft = raft.clone();
        let info = info.clone();
        let PeerSecurity { secret, tls } = security.clone();
        tokio::spawn(async move {
            let stream: Conn = match tls {
                None => Box::new(stream),
                Some(cell) => {
                    let acceptor = cell.read().unwrap().0.clone();
                    match tokio::time::timeout(RPC_TIMEOUT, acceptor.accept(stream)).await {
                        Ok(Ok(s)) => Box::new(s),
                        _ => return,
                    }
                }
            };
            let (r, mut w) = tokio::io::split(stream);
            let mut lines = BufReader::new(r);
            if let Some(secret) = secret {
                let first =
                    tokio::time::timeout(RPC_TIMEOUT, read_capped(&mut lines, MAX_AUTH_LINE)).await;
                let ok = matches!(&first, Ok(Ok(Some(l))) if secret_matches(l, &secret));
                if !ok {
                    return;
                }
            }
            // The snapshot being gathered on this connection.
            let mut partial: Vec<u8> = Vec::new();
            while let Ok(Ok(Some(line))) =
                tokio::time::timeout(idle, read_capped(&mut lines, max_message)).await
            {
                let resp = match serde_json::from_str::<Rpc>(&line) {
                    Ok(rpc) => handle(&raft, rpc, &mut partial, info.as_ref()).await,
                    Err(e) => Resp::Err(e.to_string()),
                };
                let Ok(mut out) = serde_json::to_vec(&resp) else {
                    return;
                };
                out.push(b'\n');
                // A peer that stopped reading must not hold this task for ever.
                if !matches!(
                    tokio::time::timeout(RPC_TIMEOUT, w.write_all(&out)).await,
                    Ok(Ok(()))
                ) {
                    return;
                }
            }
        });
    }
}

async fn handle(raft: &Raft, rpc: Rpc, partial: &mut Vec<u8>, info: Option<&InfoFn>) -> Resp {
    match rpc {
        Rpc::Append(r) => match raft.append_entries(r).await {
            Ok(x) => Resp::Append(x.map_err(|e| match e {
                AppendError::Conflict { log_id, .. } => StreamAppendError::Conflict(log_id),
                AppendError::HigherVote(v) => StreamAppendError::HigherVote(v),
            })),
            Err(e) => Resp::Err(e.to_string()),
        },
        Rpc::Vote(r) => match raft.vote(r).await {
            Ok(x) => Resp::Vote(x),
            Err(e) => Resp::Err(e.to_string()),
        },
        Rpc::PreVote(r) => match raft.pre_vote(r).await {
            Ok(x) => Resp::Vote(x),
            Err(e) => Resp::Err(e.to_string()),
        },
        Rpc::Caps => Resp::Caps {
            features: FEATURES.iter().map(|f| f.to_string()).collect(),
            info: info.map(|f| f()).unwrap_or_default(),
        },
        Rpc::SnapshotChunk {
            vote,
            meta,
            offset,
            last,
            data,
        } => {
            let Some(bytes) = from_hex(&data) else {
                partial.clear();
                return Resp::Err("bad snapshot chunk".into());
            };
            if offset != partial.len() as u64 || partial.len() + bytes.len() > MAX_SNAPSHOT {
                partial.clear();
                return Resp::Err("snapshot chunk out of order or too large".into());
            }
            partial.extend_from_slice(&bytes);
            if !last {
                return Resp::Chunk;
            }
            let snapshot = SnapshotOf::<TypeConfig, Cursor<Vec<u8>>> {
                meta,
                snapshot: Cursor::new(std::mem::take(partial)),
            };
            match raft.install_full_snapshot(vote, snapshot).await {
                Ok(x) => Resp::Snapshot(x),
                Err(e) => Resp::Err(e.to_string()),
            }
        }
    }
}

/// Does this first line carry the shared secret? Compared without stopping at the first difference.
fn secret_matches(line: &str, secret: &str) -> bool {
    let given = serde_json::from_str::<serde_json::Value>(line)
        .ok()
        .and_then(|v| v.get("auth").and_then(|a| a.as_str().map(str::to_owned)))
        .unwrap_or_default();
    let (a, b) = (given.as_bytes(), secret.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0
}

/// Which directed links silently drop everything, for tests: a call over a cut link hangs for its timeout and then
/// fails, as it does when a network is partitioned. Production code never sets one.
#[derive(Clone, Default)]
pub struct LinkFaults(Arc<Mutex<BTreeSet<(u64, u64)>>>);

impl LinkFaults {
    /// Drop what `from` sends to `to` (one direction only).
    pub fn cut(&self, from: u64, to: u64) {
        self.0.lock().unwrap().insert((from, to));
    }

    /// Nodes in different groups cannot reach each other; a node in no group is cut off from all of `all`.
    pub fn split(&self, all: &[u64], groups: &[&[u64]]) {
        let group = |n: u64| groups.iter().position(|g| g.contains(&n));
        let mut cut = self.0.lock().unwrap();
        cut.clear();
        for a in all {
            for b in all {
                if a != b && (group(*a).is_none() || group(*a) != group(*b)) {
                    cut.insert((*a, *b));
                }
            }
        }
    }

    pub fn heal(&self) {
        self.0.lock().unwrap().clear();
    }

    fn is_cut(&self, from: u64, to: u64) -> bool {
        self.0.lock().unwrap().contains(&(from, to))
    }
}

/// Opens links to peers; each new connection follows `security`.
#[derive(Default)]
pub struct TcpNetwork {
    security: PeerSecurity,
    faults: Option<(u64, LinkFaults)>,
}

impl TcpNetwork {
    pub fn new(security: PeerSecurity) -> Self {
        Self {
            security,
            faults: None,
        }
    }

    /// Ask `node` which optional commands it can apply. `None` if it cannot be reached or does not know the question
    /// (an older build).
    pub async fn probe(&mut self, target: u64, node: &Node) -> Option<PeerCaps> {
        match self.new_client(target, node).await.call(&Rpc::Caps).await {
            Ok(Resp::Caps { features, info }) => Some(PeerCaps { features, info }),
            _ => None,
        }
    }

    /// Make this node's links obey `faults` (node `me` is the sender). For tests.
    pub fn with_faults(mut self, me: u64, faults: LinkFaults) -> Self {
        self.faults = Some((me, faults));
        self
    }
}

impl RaftNetworkFactory<TypeConfig> for TcpNetwork {
    type Network = TcpLink;

    async fn new_client(&mut self, target: u64, node: &Node) -> TcpLink {
        TcpLink {
            addr: node.addr.clone(),
            security: self.security.clone(),
            conn: None,
            cut: self.faults.clone().map(|(me, f)| (me, target, f)),
        }
    }
}

pub struct TcpLink {
    addr: String,
    security: PeerSecurity,
    conn: Option<BufReader<Conn>>,
    cut: Option<(u64, u64, LinkFaults)>,
}

impl TcpLink {
    /// One request, one response. Any failure drops the connection so the next
    /// call reconnects.
    async fn call(&mut self, rpc: &Rpc) -> Result<Resp, Unreachable<TypeConfig>> {
        let limit = if matches!(rpc, Rpc::SnapshotChunk { .. }) {
            SNAPSHOT_TIMEOUT
        } else {
            RPC_TIMEOUT
        };
        if self
            .cut
            .as_ref()
            .is_some_and(|(from, to, f)| f.is_cut(*from, *to))
        {
            // A dropped packet is silence, not an error: the caller finds out when its timeout runs out.
            self.conn = None;
            tokio::time::sleep(limit).await;
            return Err(down("timed out"));
        }
        let r = tokio::time::timeout(limit, self.call_inner(rpc)).await;
        match r {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(e)) => {
                self.conn = None;
                Err(down(e))
            }
            Err(_) => {
                self.conn = None;
                Err(down("timed out"))
            }
        }
    }

    async fn call_inner(&mut self, rpc: &Rpc) -> std::io::Result<Resp> {
        if self.conn.is_none() {
            let s = TcpStream::connect(&self.addr).await?;
            s.set_nodelay(true)?;
            let mut s: Conn = match &self.security.tls {
                None => Box::new(s),
                Some(cell) => {
                    let connector = cell.read().unwrap().1.clone();
                    let host = self.addr.rsplit_once(':').map_or(&*self.addr, |(h, _)| h);
                    let name =
                        ServerName::try_from(host.to_owned()).map_err(std::io::Error::other)?;
                    Box::new(connector.connect(name, s).await?)
                }
            };
            if let Some(secret) = &self.security.secret {
                let mut hello = serde_json::to_vec(&serde_json::json!({ "auth": secret }))
                    .map_err(std::io::Error::other)?;
                hello.push(b'\n');
                s.write_all(&hello).await?;
            }
            self.conn = Some(BufReader::new(s));
        }
        let conn = self.conn.as_mut().unwrap();
        let mut out = serde_json::to_vec(rpc).map_err(std::io::Error::other)?;
        out.push(b'\n');
        conn.get_mut().write_all(&out).await?;
        let Some(line) = read_capped(conn, MAX_MESSAGE).await? else {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        };
        serde_json::from_str(&line).map_err(std::io::Error::other)
    }
}

impl RaftNetworkV2<TypeConfig> for TcpLink {
    type SnapshotData = Cursor<Vec<u8>>;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        match self.call(&Rpc::Append(rpc)).await? {
            Resp::Append(x) => Ok(x.map_err(|e| match e {
                StreamAppendError::Conflict(log_id) => AppendError::Conflict { log_id, hint: None },
                StreamAppendError::HigherVote(v) => AppendError::HigherVote(v),
            })),
            Resp::Err(e) => Err(down(e).into()),
            _ => Err(down("unexpected response").into()),
        }
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        match self.call(&Rpc::Vote(rpc)).await? {
            Resp::Vote(x) => Ok(x),
            Resp::Err(e) => Err(down(e).into()),
            _ => Err(down("unexpected response").into()),
        }
    }

    async fn pre_vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        match self.call(&Rpc::PreVote(rpc)).await? {
            Resp::Vote(x) => Ok(x),
            Resp::Err(e) => Err(down(e).into()),
            _ => Err(down("unexpected response").into()),
        }
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<TypeConfig>,
        snapshot: SnapshotOf<TypeConfig, Self::SnapshotData>,
        _cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        let data = snapshot.snapshot.into_inner();
        let mut offset = 0;
        loop {
            let end = (offset + CHUNK).min(data.len());
            let last = end == data.len();
            let rpc = Rpc::SnapshotChunk {
                vote,
                meta: snapshot.meta.clone(),
                offset: offset as u64,
                last,
                data: to_hex(&data[offset..end]),
            };
            match self.call(&rpc).await? {
                Resp::Chunk if !last => offset = end,
                Resp::Snapshot(x) if last => return Ok(x),
                Resp::Err(e) => return Err(StreamingError::Unreachable(down(e))),
                _ => return Err(StreamingError::Unreachable(down("unexpected response"))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_every_byte() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(from_hex(&to_hex(&all)).unwrap(), all);
        assert_eq!(from_hex("").unwrap(), Vec::<u8>::new());
        assert!(from_hex("abc").is_none());
        assert!(from_hex("zz").is_none());
    }
}
