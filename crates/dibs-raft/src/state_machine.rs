//! The replicated state machine: a `dibs_core::Engine` plus the leader's last
//! time, so replicas apply the same commands at the same times.

use std::io::{self, Cursor, Write};
use std::path::{Path, PathBuf};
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

const SNAPSHOT_FILE: &str = "snapshot.json";

/// Write the snapshot beside the journal: the meta as one JSON line, then the
/// data. Written to a temporary file, fsynced and renamed, so a crash leaves
/// either the old snapshot or the new one. The log is purged only after this
/// returns, so the journal never loses entries the snapshot does not hold.
fn save_snapshot(dir: &Path, s: &Stored) -> io::Result<()> {
    let tmp = dir.join("snapshot.json.tmp");
    let mut f = std::fs::File::create(&tmp)?;
    serde_json::to_writer(&mut f, &s.meta).map_err(io::Error::other)?;
    f.write_all(b"\n")?;
    f.write_all(&s.data)?;
    f.sync_all()?;
    drop(f);
    let dest = dir.join(SNAPSHOT_FILE);
    std::fs::rename(&tmp, &dest)?;
    crate::log_store::sync_dir(&dest)
}

fn load_snapshot(dir: &Path) -> io::Result<Option<Stored>> {
    let bytes = match std::fs::read(dir.join(SNAPSHOT_FILE)) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    let nl = bytes
        .iter()
        .position(|b| *b == b'\n')
        .ok_or_else(|| bad("snapshot has no header"))?;
    let meta = serde_json::from_slice(&bytes[..nl]).map_err(io::Error::other)?;
    Ok(Some(Stored {
        meta,
        data: bytes[nl + 1..].to_vec(),
    }))
}

struct Inner {
    engine: Engine,
    /// Highest time applied. A replica never applies an earlier one (ADR 0002).
    last_now: Millis,
    last_applied: Option<LogIdOf<TypeConfig>>,
    last_membership: StoredMembershipOf<TypeConfig>,
    snapshot: Option<Stored>,
}

/// Called after each applied command, in log order, on every node, with the entry's log index. It runs with
/// no state-machine lock held.
pub type Hook = Arc<dyn Fn(u64, &Request, &Response) + Send + Sync>;

/// Called after a snapshot from the leader replaced this node's state. The
/// events of the entries it covers were never produced here.
pub type InstallHook = Arc<dyn Fn() + Send + Sync>;

/// Called after a snapshot build: the time it took in ms, and whether it was saved.
pub type SnapshotHook = Arc<dyn Fn(u64, bool) + Send + Sync>;

#[derive(Clone)]
pub struct StateMachine {
    inner: Arc<Mutex<Inner>>,
    hook: Option<Hook>,
    on_install: Option<InstallHook>,
    on_snapshot: Option<SnapshotHook>,
    /// This node's own settings. They are not replicated, so a snapshot never
    /// overrides them: every node must be started with the same flags.
    config: Config,
    /// Where snapshots are kept; `None` keeps them in memory only.
    dir: Option<PathBuf>,
    /// Log index of the snapshot file on disk. A builder that finishes late never replaces a newer file.
    saved: Arc<Mutex<Option<u64>>>,
}

impl StateMachine {
    pub fn new(config: Config) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                engine: Engine::new(config.clone()),
                last_now: 0,
                last_applied: None,
                last_membership: StoredMembershipOf::<TypeConfig>::default(),
                snapshot: None,
            })),
            hook: None,
            on_install: None,
            on_snapshot: None,
            config,
            dir: None,
            saved: Arc::new(Mutex::new(None)),
        }
    }

    /// Like `new`, but keeps snapshots in `dir` and starts from the last one
    /// there. Raft then replays only the log entries after it.
    pub fn open(config: Config, dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let mut sm = Self::new(config);
        sm.dir = Some(dir.to_owned());
        if let Some(stored) = load_snapshot(dir)? {
            *sm.saved.lock().unwrap() = stored.meta.last_log_id.map(|l| l.index);
            let snap: Snap = serde_json::from_slice(&stored.data)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let mut inner = sm.inner.lock().unwrap();
            inner.engine = snap.engine;
            inner.engine.config = sm.config.clone();
            inner.last_now = snap.last_now;
            inner.last_applied = stored.meta.last_log_id;
            inner.last_membership = stored.meta.last_membership.clone();
            inner.snapshot = Some(stored);
        }
        Ok(sm)
    }

    pub fn with_install_hook(mut self, hook: InstallHook) -> Self {
        self.on_install = Some(hook);
        self
    }

    /// Called after each snapshot this node builds, with how long it took in ms and whether it was saved.
    pub fn with_snapshot_hook(mut self, hook: SnapshotHook) -> Self {
        self.on_snapshot = Some(hook);
        self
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
        let started = std::time::Instant::now();
        let built = self.build_snapshot_inner().await;
        if let Some(hook) = &self.on_snapshot {
            hook(started.elapsed().as_millis() as u64, built.is_ok());
        }
        built
    }
}

impl StateMachine {
    async fn build_snapshot_inner(
        &mut self,
    ) -> Result<SnapshotOf<TypeConfig, Cursor<Vec<u8>>>, io::Error> {
        // Under the lock only copy pointers (the engine holds its records in `Arc`s). Serializing, copying and
        // the fsync take as long as the state is big, and `apply` and every read wait on this lock.
        let (snap, meta) = {
            let inner = self.inner.lock().unwrap();
            (
                Snap {
                    engine: inner.engine.clone(),
                    last_now: inner.last_now,
                },
                SnapshotMetaOf::<TypeConfig> {
                    last_log_id: inner.last_applied,
                    last_membership: inner.last_membership.clone(),
                },
            )
        };
        let dir = self.dir.clone();
        let saved = self.saved.clone();
        let saved_meta = meta.clone();
        let (data, kept) = tokio::task::spawn_blocking(move || {
            let data = serde_json::to_vec(&snap)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let stored = Stored {
                meta: saved_meta,
                data: data.clone(),
            };
            if let Some(dir) = &dir {
                let mut on_disk = saved.lock().unwrap();
                let index = stored.meta.last_log_id.map(|l| l.index);
                if *on_disk <= index {
                    save_snapshot(dir, &stored)?;
                    *on_disk = index;
                }
            }
            Ok::<_, io::Error>((data, stored))
        })
        .await
        .map_err(io::Error::other)??;
        let mut inner = self.inner.lock().unwrap();
        let newer = |a: &Option<Stored>| {
            a.as_ref().is_some_and(|s| {
                s.meta.last_log_id.map(|l| l.index) >= meta.last_log_id.map(|l| l.index)
            })
        };
        if !newer(&inner.snapshot) {
            inner.snapshot = Some(kept);
        }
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
                        Some((entry.log_id.index, req, Response { reply, events }))
                    }
                }
            };
            if let Some((index, req, resp)) = applied {
                if let Some(hook) = &self.hook {
                    hook(index, &req, &resp);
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
        inner.engine.config = self.config.clone();
        inner.last_now = snap.last_now;
        inner.last_applied = meta.last_log_id;
        inner.last_membership = meta.last_membership.clone();
        let stored = Stored {
            meta: meta.clone(),
            data,
        };
        if let Some(dir) = &self.dir {
            let mut on_disk = self.saved.lock().unwrap();
            save_snapshot(dir, &stored)?;
            *on_disk = stored.meta.last_log_id.map(|l| l.index);
        }
        inner.snapshot = Some(stored);
        drop(inner);
        if let Some(hook) = &self.on_install {
            hook();
        }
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
