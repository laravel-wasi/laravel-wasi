//! A map split across several locks, so threads working on different keys rarely wait for each
//! other.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hash, RandomState};
use std::sync::{Mutex, MutexGuard, PoisonError};

const SHARDS: usize = 64;

#[derive(Debug)]
pub(super) struct Shards<K, V> {
    shards: Box<[Mutex<HashMap<K, V>>]>,
    hasher: RandomState,
}

impl<K: Hash + Eq, V> Shards<K, V> {
    pub(super) fn new() -> Self {
        Self {
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            hasher: RandomState::new(),
        }
    }

    /// The shard that holds `key`, locked.
    pub(super) fn lock<Q>(&self, key: &Q) -> MutexGuard<'_, HashMap<K, V>>
    where
        K: Borrow<Q>,
        Q: Hash + ?Sized,
    {
        let index = usize::try_from(self.hasher.hash_one(key) % SHARDS as u64).expect("the index is under 64");

        self.shards[index].lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Calls `f` on each entry, locking one shard at a time.
    pub(super) fn for_each(&self, mut f: impl FnMut(&K, &V)) {
        for shard in &self.shards {
            let shard = shard.lock().unwrap_or_else(PoisonError::into_inner);
            for (key, value) in shard.iter() {
                f(key, value);
            }
        }
    }
}
