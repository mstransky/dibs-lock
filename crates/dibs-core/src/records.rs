//! The records of an engine, split into shards so that a snapshot can share them.
//!
//! A snapshot starts with a clone of the engine, and that clone runs under the state-machine lock. With one map, the
//! clone walks every key (a `String` and a reference count per record, a cache miss each: 190 ms at 1,000,000
//! records). Here the map is `SHARDS` smaller maps behind an `Arc` each, so the clone copies `SHARDS` pointers. A
//! write while a snapshot is being written copies the one shard it lands in (and then the one record), once.
//!
//! The shard of a key comes from a fixed hash (FNV-1a), the same on every node and in every build, so every node
//! lays out and serializes the same state the same way. Iteration is in shard order, not key order; code that
//! needs an order sorts its (small) result.

use crate::Record;
use serde::de::Deserializer;
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

const SHARDS: usize = 256;

type Shard = BTreeMap<String, Arc<Record>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Records {
    shards: Vec<Arc<Shard>>,
    len: usize,
}

impl Default for Records {
    fn default() -> Self {
        // One empty map shared by every shard; the first write to a shard copies it (it is empty).
        #[allow(clippy::same_item_push, clippy::rc_clone_in_vec_init)]
        Records {
            shards: vec![Arc::new(Shard::new()); SHARDS],
            len: 0,
        }
    }
}

fn shard_of(key: &str) -> usize {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    ((h ^ (h >> 32)) as usize) % SHARDS
}

impl Records {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn get(&self, key: &str) -> Option<&Arc<Record>> {
        self.shards[shard_of(key)].get(key)
    }

    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.shards[shard_of(key)].contains_key(key)
    }

    /// The record of `key` for writing, if there is one. A miss copies nothing.
    pub(crate) fn get_mut(&mut self, key: &str) -> Option<&mut Arc<Record>> {
        let shard = &mut self.shards[shard_of(key)];
        if !shard.contains_key(key) {
            return None;
        }
        Arc::make_mut(shard).get_mut(key)
    }

    /// The record of `key` for writing; an empty one is added if there is none.
    pub(crate) fn or_default(&mut self, key: &str) -> &mut Arc<Record> {
        let shard = Arc::make_mut(&mut self.shards[shard_of(key)]);
        if !shard.contains_key(key) {
            self.len += 1;
            shard.insert(key.to_owned(), Arc::default());
        }
        shard.get_mut(key).expect("just inserted")
    }

    pub(crate) fn remove(&mut self, key: &str) {
        let shard = &mut self.shards[shard_of(key)];
        if shard.contains_key(key) && Arc::make_mut(shard).remove(key).is_some() {
            self.len -= 1;
        }
    }

    /// Every record, in no particular order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Arc<Record>)> {
        self.shards.iter().flat_map(|s| s.iter())
    }

    /// Drop the records `keep` says no to. A shard that loses nothing is not copied.
    pub(crate) fn retain(&mut self, keep: impl Fn(&Record) -> bool) {
        for shard in &mut self.shards {
            if shard.values().all(|r| keep(r)) {
                continue;
            }
            let shard = Arc::make_mut(shard);
            let before = shard.len();
            shard.retain(|_, r| keep(r));
            self.len -= before - shard.len();
        }
    }
}

impl Serialize for Records {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_map(self.iter())
    }
}

impl<'de> Deserialize<'de> for Records {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let all = BTreeMap::<String, Arc<Record>>::deserialize(d)?;
        let mut records = Records::default();
        for (k, r) in all {
            *records.or_default(&k) = r;
        }
        Ok(records)
    }
}
