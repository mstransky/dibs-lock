//! The replicated state machine: a `dibs_core::Engine` plus the leader's last
//! time, so replicas apply the same commands at the same times.

use std::io::{self, Cursor};
use std::sync::Arc;

use dibs_core::{Config, Engine, Millis};
use futures::{Stream, TryStreamExt};
use openraft::alias::{LogIdOf, SnapshotMetaOf, SnapshotOf, StoredMembershipOf};
use openraft::storage::{EntryResponder, RaftStateMachine};
use openraft::{EntryPayload, OptionalSend, RaftSnapshotBuilder};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

use crate::{Request, Response, TypeConfig};

#[derive(Serialize, Deserialize)]
struct Snap {
    engine: Engine,
    last_now: Millis,
}

struct Stored {
    meta: SnapshotMetaOf<TypeConfig>,
    data: Vec<u8>,
}

struct Inner {
    engine: Engine,
    /// Highest time applied. A replica never applies an earlier one (ADR 0002).
    last_now: Millis,
    last_applied: Option<LogIdOf<TypeConfig>>,
    last_membership: StoredMembershipOf<TypeConfig>,
    snapshot: Option<Stored>,
}

/// Called after each applied command, in log order, on every node. It runs with
/// no state-machine lock held.
pub type Hook = Arc<dyn Fn(&Request, &Response) + Send + Sync>;

#[derive(Clone)]
pub struct StateMachine {
    inner: Arc<Mutex<Inner>>,
    hook: Option<Hook>,
}

impl StateMachine {
    pub fn new(config: Config) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                engine: Engine::new(config),
                last_now: 0,
                last_applied: None,
                last_membership: StoredMembershipOf::<TypeConfig>::default(),
                snapshot: None,
            })),
            hook: None,
        }
    }

    pub fn with_hook(mut self, hook: Hook) -> Self {
        self.hook = Some(hook);
        self
    }

    /// Read the engine on this node. Leader reads are current; follower reads
    /// may lag (ADR 0002).
    pub fn with_engine<T>(&self, f: impl FnOnce(&Engine) -> T) -> T {
        f(&self.inner.lock().unwrap().engine)
    }

    pub async fn read<T>(&self, f: impl FnOnce(&Engine) -> T) -> T {
        self.with_engine(f)
    }

    pub async fn last_now(&self) -> Millis {
        self.inner.lock().unwrap().last_now
    }
}

impl RaftSnapshotBuilder<TypeConfig> for StateMachine {
    type SnapshotData = Cursor<Vec<u8>>;

    async fn build_snapshot(
        &mut self,
    ) -> Result<SnapshotOf<TypeConfig, Cursor<Vec<u8>>>, io::Error> {
        let mut inner = self.inner.lock().unwrap();
        let data = serde_json::to_vec(&Snap {
            engine: inner.engine.clone(),
            last_now: inner.last_now,
        })
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let meta = SnapshotMetaOf::<TypeConfig> {
            last_log_id: inner.last_applied,
            last_membership: inner.last_membership.clone(),
        };
        inner.snapshot = Some(Stored {
            meta: meta.clone(),
            data: data.clone(),
        });
        Ok(SnapshotOf::<TypeConfig, Cursor<Vec<u8>>> {
            meta,
            snapshot: Cursor::new(data),
        })
    }
}

impl RaftStateMachine<TypeConfig> for StateMachine {
    type SnapshotData = Cursor<Vec<u8>>;
    type SnapshotBuilder = Self;

    async fn applied_state(
        &mut self,
    ) -> Result<(Option<LogIdOf<TypeConfig>>, StoredMembershipOf<TypeConfig>), io::Error> {
        let inner = self.inner.lock().unwrap();
        Ok((inner.last_applied, inner.last_membership.clone()))
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where
        Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend,
    {
        while let Some((entry, responder)) = entries.try_next().await? {
            let applied = {
                let mut inner = self.inner.lock().unwrap();
                inner.last_applied = Some(entry.log_id);
                match entry.payload {
                    EntryPayload::Blank => None,
                    EntryPayload::Membership(m) => {
                        inner.last_membership =
                            StoredMembershipOf::<TypeConfig>::new(Some(entry.log_id), m);
                        None
                    }
                    EntryPayload::Normal(req) => {
                        let now = req.now.max(inner.last_now);
                        inner.last_now = now;
                        let (reply, events) = inner.engine.apply(req.cmd.clone(), now);
                        Some((req, Response { reply, events }))
                    }
                }
            };
            if let Some((req, resp)) = applied {
                if let Some(hook) = &self.hook {
                    hook(&req, &resp);
                }
                if let Some(responder) = responder {
                    responder.send(resp);
                }
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<TypeConfig>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        let data = snapshot.into_inner();
        let snap: Snap = serde_json::from_slice(&data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut inner = self.inner.lock().unwrap();
        inner.engine = snap.engine;
        inner.last_now = snap.last_now;
        inner.last_applied = meta.last_log_id;
        inner.last_membership = meta.last_membership.clone();
        inner.snapshot = Some(Stored {
            meta: meta.clone(),
            data,
        });
        Ok(())
    }

    async fn get_current_snapshot(
        &mut self,
    ) -> Result<Option<SnapshotOf<TypeConfig, Self::SnapshotData>>, io::Error> {
        let inner = self.inner.lock().unwrap();
        Ok(inner
            .snapshot
            .as_ref()
            .map(|s| SnapshotOf::<TypeConfig, Cursor<Vec<u8>>> {
                meta: s.meta.clone(),
                snapshot: Cursor::new(s.data.clone()),
            }))
    }
}
