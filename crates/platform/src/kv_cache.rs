//! Bridges [`crate::Kv`] to [`laravel_cache::cache::KvStore`].
//!
//! Plain cache values live in the target's KV binding (Spin `key-value@2.0.0`, host KV, or
//! Cloudflare Workers KV) with the expiry timestamp embedded inside the stored JSON envelope by
//! [`KvStore`]. Keys are namespaced under a prefix (default [`DEFAULT_KEY_PREFIX`]) so
//! `KvStore::flush` never deletes unrelated keys sharing the same KV binding.
//!
//! Because [`crate::Kv`] is not atomic, counters, rate limits, and distributed locks must use a
//! SQL-backed store (which can be attached for locks via [`kv_store_with_locks`]).

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use laravel_cache::cache::{KvBackend, KvStore, Store};

use crate::{Kv, KvError, Platform};

/// Default key prefix isolating cache entries from unrelated keys in the same KV binding.
pub const DEFAULT_KEY_PREFIX: &str = "laravel_cache:";

/// Adapts an `Arc<dyn crate::Kv>` into a [`laravel_cache::cache::KvBackend`].
#[derive(Clone, Debug)]
pub struct PlatformKvBackend {
    kv: Arc<dyn Kv>,
    prefix: String,
}

impl PlatformKvBackend {
    /// Wraps an already-opened [`Kv`] capability using [`DEFAULT_KEY_PREFIX`].
    #[must_use]
    pub fn new(kv: Arc<dyn Kv>) -> Self {
        Self {
            kv,
            prefix: DEFAULT_KEY_PREFIX.to_owned(),
        }
    }

    /// Sets a custom key namespace prefix isolating cache keys from other keys in the binding.
    #[must_use]
    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }

    /// Opens a named KV binding from `platform` and wraps it as a [`PlatformKvBackend`].
    pub fn from_platform(platform: &dyn Platform, name: &str) -> Result<Self, KvError> {
        Ok(Self::new(platform.kv(name)?))
    }

    /// Returns the underlying [`Kv`] capability.
    #[must_use]
    pub fn inner(&self) -> &Arc<dyn Kv> {
        &self.kv
    }

    /// Returns the key namespace prefix applied to every KV operation.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    fn scoped_key(&self, key: &str) -> String {
        if self.prefix.is_empty() {
            key.to_owned()
        } else {
            format!("{}{key}", self.prefix)
        }
    }
}

impl KvBackend for PlatformKvBackend {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, laravel_cache::Result<Option<Vec<u8>>>> {
        let scoped = self.scoped_key(key);
        Box::pin(async move {
            self.kv
                .get(&scoped)
                .await
                .map_err(|err| laravel_cache::Error::from(anyhow_like(err)))
        })
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: Vec<u8>,
        _ttl: Option<Duration>,
    ) -> BoxFuture<'a, laravel_cache::Result<()>> {
        let scoped = self.scoped_key(key);
        Box::pin(async move {
            self.kv
                .set(&scoped, &value)
                .await
                .map_err(|err| laravel_cache::Error::from(anyhow_like(err)))
        })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, laravel_cache::Result<()>> {
        let scoped = self.scoped_key(key);
        Box::pin(async move {
            self.kv
                .delete(&scoped)
                .await
                .map_err(|err| laravel_cache::Error::from(anyhow_like(err)))
        })
    }

    fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, laravel_cache::Result<Vec<String>>> {
        let scoped = self.scoped_key(prefix);
        Box::pin(async move {
            let filter = (!scoped.is_empty()).then_some(scoped.as_str());
            let keys = self
                .kv
                .keys(filter)
                .await
                .map_err(|err| laravel_cache::Error::from(anyhow_like(err)))?;
            Ok(keys
                .into_iter()
                .filter_map(|key| key.strip_prefix(&self.prefix).map(str::to_owned))
                .collect())
        })
    }
}

fn anyhow_like(err: KvError) -> std::io::Error {
    std::io::Error::other(err.to_string())
}

/// Builds a [`KvStore`] backed by `kv` for plain cache values.
#[must_use]
pub fn kv_store(kv: Arc<dyn Kv>) -> KvStore {
    KvStore::new(Arc::new(PlatformKvBackend::new(kv)))
}

/// Builds a [`KvStore`] backed by `kv` for plain cache values and `locks` (typically a SQL
/// database store) for atomic distributed locks.
#[must_use]
pub fn kv_store_with_locks<S: Store>(kv: Arc<dyn Kv>, locks: S) -> KvStore {
    kv_store(kv).with_lock_store(locks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::MemoryKv;
    use laravel_cache::cache::MemoryStore;

    #[tokio::test]
    async fn platform_kv_store_roundtrip_and_non_atomic_errors() {
        let kv: Arc<dyn Kv> = Arc::new(MemoryKv::new());
        kv.set("unrelated:keep", b"untouched")
            .await
            .expect("seed unrelated key");
        let store = kv_store(Arc::clone(&kv));

        store
            .put("greeting", "\"hello\"".into(), Duration::from_secs(60))
            .await
            .expect("put");
        assert_eq!(store.get("greeting").await.expect("get"), Some("\"hello\"".into()));
        assert!(store.touch("greeting", Duration::from_secs(120)).await.expect("touch"));

        let err = store.increment("hits", 1).await.expect_err("KV increment must fail");
        assert!(err.to_string().contains("not support atomic `increment`"));

        let err = store
            .compare_and_swap("rl", None, "1".into(), Duration::from_secs(60))
            .await
            .expect_err("KV CAS must fail");
        assert!(err.to_string().contains("not support atomic `compare_and_swap`"));

        assert!(store.forget("greeting").await.expect("forget"));
        assert_eq!(store.get("greeting").await.expect("get after forget"), None);

        store
            .put("a", "1".into(), Duration::from_secs(60))
            .await
            .expect("put a");
        store.flush().await.expect("flush");
        assert_eq!(store.get("a").await.expect("get after flush"), None);
        assert_eq!(
            kv.get("unrelated:keep").await.expect("get unrelated"),
            Some(b"untouched".to_vec()),
            "flush must not delete non-cache keys sharing the KV binding"
        );
    }

    #[tokio::test]
    async fn platform_kv_store_delegates_locks_to_atomic_store() {
        let kv: Arc<dyn Kv> = Arc::new(MemoryKv::new());
        let store = kv_store_with_locks(kv, MemoryStore::default());

        assert!(
            store
                .acquire_lock("job:1", "owner-a", Duration::from_secs(30))
                .await
                .expect("acquire")
        );
        assert!(
            !store
                .acquire_lock("job:1", "owner-b", Duration::from_secs(30))
                .await
                .expect("contend")
        );
        assert!(store.release_lock("job:1", "owner-a").await.expect("release"));
    }
}
