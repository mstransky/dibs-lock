//! Raft log. In memory, optionally journaled to disk (ADR 0008).
//!
//! The journal is an append-only file of JSON lines, replayed on open. With
//! `flush` on (the default) an append is fsynced before it is acknowledged to
//! Raft; with `--no-flush` it is only written to the OS and Raft acknowledges
//! once a majority holds the entry in memory. Votes are always fsynced: they are
//! rare and a lost vote can elect two leaders in one term.
//! A purge (Raft does it after a snapshot) rewrites the journal with only the
//! live entries, so the file stays bounded; a restart then replays the
//! snapshot plus the entries after it.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::ops::RangeBounds;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use openraft::alias::{LogIdOf, VoteOf};
use openraft::entry::RaftEntry;
use openraft::storage::{IOFlushed, RaftLogStorage};
use openraft::{LogState, RaftLogReader, RaftTypeConfig};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::TypeConfig;

type Entry = <TypeConfig as RaftTypeConfig>::Entry;

#[derive(Clone, Default)]
pub struct LogStore {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Serialize, Deserialize)]
enum Rec {
    Entry(Entry),
    Vote(VoteOf<TypeConfig>),
    Committed(Option<LogIdOf<TypeConfig>>),
    /// Drop every entry after this id.
    TruncateAfter(Option<LogIdOf<TypeConfig>>),
    Purge(LogIdOf<TypeConfig>),
}

/// Make a rename durable: fsync the directory that holds the new name. Windows
/// cannot open a directory this way, and its rename is already durable.
pub(crate) fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// A failing disk, for tests: production code never sets one.
#[derive(Clone, Copy, Debug)]
pub enum Fault {
    /// The next write puts only this many bytes on disk and then reports a full disk.
    DiskFull { after_bytes: usize },
    /// Writes reach the file but the fsync after them fails.
    SyncFails,
    /// Every write takes this many milliseconds longer (a disk that is slow, not broken).
    Slow { ms: u64 },
}

struct Journal {
    file: File,
    flush: bool,
    path: PathBuf,
    fault: Option<Fault>,
}

impl Journal {
    fn write(&mut self, recs: &[Rec], sync: bool) -> io::Result<()> {
        let mut buf = Vec::new();
        for r in recs {
            serde_json::to_writer(&mut buf, r).map_err(io::Error::other)?;
            buf.push(b'\n');
        }
        if let Some(Fault::DiskFull { after_bytes }) = self.fault {
            self.file.write_all(&buf[..after_bytes.min(buf.len())])?;
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "no space left on device",
            ));
        }
        if let Some(Fault::Slow { ms }) = self.fault {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        self.file.write_all(&buf)?;
        if sync && self.flush {
            if let Some(Fault::SyncFails) = self.fault {
                return Err(io::Error::other("fsync failed"));
            }
            self.file.sync_data()?;
        }
        Ok(())
    }
}

impl LogStore {
    /// Make the journal's disk fail from now on (`None` heals it). For tests.
    pub async fn inject(&self, fault: Option<Fault>) {
        if let Some(j) = &mut self.inner.lock().await.journal {
            j.fault = fault;
        }
    }

    /// Open (or create) the journal in `dir` and replay it.
    pub fn open(dir: &Path, flush: bool) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("raft.log");
        let mut inner = Inner::default();
        if path.exists() {
            // Bytes, not lines: a tear can fall inside a multibyte character.
            let bytes = std::fs::read(&path)?;
            let mut good = 0;
            let mut lines = bytes.split_inclusive(|b| *b == b'\n');
            for line in lines.by_ref() {
                // A line without its newline is the tear of a crash: the newline is the last byte of a record, so a
                // record that was written whole ends with it. A whole line that does not parse is not a tear when
                // it is JSON (a record from a newer version, say a command this build does not know: cutting it off
                // would drop an entry that was acknowledged) or when valid records follow it (damage in the middle).
                // A whole last line that is not JSON at all, such as zeroed or stale blocks a file system left
                // after a power cut with `--no-flush`, is a tear that happens to end in a newline.
                let Some(body) = line.strip_suffix(b"\n") else {
                    break;
                };
                let Ok(rec) = serde_json::from_slice::<Rec>(body) else {
                    let rest = &bytes[good..];
                    let json_follows = rest
                        .split(|b| *b == b'\n')
                        .any(|l| serde_json::from_slice::<serde_json::Value>(l).is_ok());
                    if json_follows {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "{}: record at byte {good} is complete but not readable: damaged, or written by a newer dibsd; refusing to start rather than drop it",
                                path.display()
                            ),
                        ));
                    }
                    eprintln!(
                        "{}: cutting off {} bytes at byte {good} that are not a record (a crash can leave this)",
                        path.display(),
                        rest.len()
                    );
                    break;
                };
                inner.replay(rec);
                good += line.len();
            }
            if good < bytes.len() {
                // Cut the tail off, or the next append would be glued onto it
                // and lost, with its fsync, at the following restart.
                let f = OpenOptions::new().write(true).open(&path)?;
                f.set_len(good as u64)?;
                f.sync_all()?;
            }
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        inner.journal = Some(Journal {
            file,
            flush,
            path,
            fault: None,
        });
        Ok(Self {
            inner: Arc::new(Mutex::new(inner)),
        })
    }
}

#[derive(Default)]
struct Inner {
    last_purged: Option<LogIdOf<TypeConfig>>,
    log: BTreeMap<u64, Entry>,
    committed: Option<LogIdOf<TypeConfig>>,
    vote: Option<VoteOf<TypeConfig>>,
    journal: Option<Journal>,
}

impl Inner {
    fn replay(&mut self, rec: Rec) {
        match rec {
            Rec::Entry(e) => {
                self.log.insert(e.index(), e);
            }
            Rec::Vote(v) => self.vote = Some(v),
            Rec::Committed(c) => self.committed = c,
            Rec::TruncateAfter(id) => self.truncate(id),
            Rec::Purge(id) => self.purge(id),
        }
    }

    fn truncate(&mut self, last: Option<LogIdOf<TypeConfig>>) {
        let from = last.map_or(0, |id| id.index() + 1);
        self.log.split_off(&from);
    }

    fn purge(&mut self, id: LogIdOf<TypeConfig>) {
        self.log = self.log.split_off(&(id.index() + 1));
        self.last_purged = Some(id);
    }

    /// Replace the journal by its live content: vote, commit point, purge
    /// point and the remaining entries. Written aside, fsynced, renamed.
    fn rewrite(&mut self) -> io::Result<()> {
        let mut recs = Vec::new();
        if let Some(v) = self.vote {
            recs.push(Rec::Vote(v));
        }
        if let Some(id) = self.last_purged {
            recs.push(Rec::Purge(id));
        }
        recs.push(Rec::Committed(self.committed));
        recs.extend(self.log.values().cloned().map(Rec::Entry));
        let Some(j) = &mut self.journal else {
            return Ok(());
        };
        let tmp = j.path.with_extension("log.tmp");
        let mut f = File::create(&tmp)?;
        let mut buf = Vec::new();
        for r in &recs {
            serde_json::to_writer(&mut buf, r).map_err(io::Error::other)?;
            buf.push(b'\n');
        }
        f.write_all(&buf)?;
        f.sync_all()?;
        drop(f);
        // Windows cannot replace a file that is open: close ours first.
        let placeholder = File::open(&tmp)?;
        drop(std::mem::replace(&mut j.file, placeholder));
        std::fs::rename(&tmp, &j.path)?;
        sync_dir(&j.path)?;
        j.file = OpenOptions::new().append(true).open(&j.path)?;
        Ok(())
    }

    fn persist(&mut self, recs: &[Rec], sync: bool) -> io::Result<()> {
        match &mut self.journal {
            Some(j) => j.write(recs, sync),
            None => Ok(()),
        }
    }
}

impl RaftLogReader<TypeConfig> for LogStore {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug>(
        &mut self,
        range: RB,
    ) -> Result<Vec<Entry>, io::Error> {
        let inner = self.inner.lock().await;
        Ok(inner.log.range(range).map(|(_, e)| e.clone()).collect())
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<TypeConfig>>, io::Error> {
        Ok(self.inner.lock().await.vote)
    }
}

impl RaftLogStorage<TypeConfig> for LogStore {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        let inner = self.inner.lock().await;
        let last = inner.log.values().next_back().map(|e| e.log_id());
        Ok(LogState {
            last_purged_log_id: inner.last_purged,
            last_log_id: last.or_else(|| inner.last_purged),
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<TypeConfig>) -> Result<(), io::Error> {
        let mut inner = self.inner.lock().await;
        inner.vote = Some(*vote);
        if let Some(j) = &mut inner.journal {
            // Always synced, even with --no-flush.
            let flush = std::mem::replace(&mut j.flush, true);
            let r = j.write(&[Rec::Vote(*vote)], true);
            j.flush = flush;
            r?;
        }
        Ok(())
    }

    async fn save_committed(
        &mut self,
        committed: Option<LogIdOf<TypeConfig>>,
    ) -> Result<(), io::Error> {
        let mut inner = self.inner.lock().await;
        inner.committed = committed;
        inner.persist(&[Rec::Committed(committed)], false)
    }

    async fn read_committed(&mut self) -> Result<Option<LogIdOf<TypeConfig>>, io::Error> {
        Ok(self.inner.lock().await.committed)
    }

    async fn append<I>(
        &mut self,
        entries: I,
        callback: IOFlushed<TypeConfig>,
    ) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = Entry> + openraft::OptionalSend,
        I::IntoIter: openraft::OptionalSend,
    {
        let mut inner = self.inner.lock().await;
        let mut recs = Vec::new();
        for e in entries {
            inner.log.insert(e.index(), e.clone());
            recs.push(Rec::Entry(e));
        }
        let r = inner.persist(&recs, true);
        callback.io_completed(
            r.as_ref()
                .map(|_| ())
                .map_err(|e| io::Error::new(e.kind(), e.to_string())),
        );
        r
    }

    async fn truncate_after(
        &mut self,
        last_log_id: Option<LogIdOf<TypeConfig>>,
    ) -> Result<(), io::Error> {
        let mut inner = self.inner.lock().await;
        inner.truncate(last_log_id);
        inner.persist(&[Rec::TruncateAfter(last_log_id)], true)
    }

    async fn purge(&mut self, log_id: LogIdOf<TypeConfig>) -> Result<(), io::Error> {
        let mut inner = self.inner.lock().await;
        inner.purge(log_id);
        inner.rewrite()
    }
}
