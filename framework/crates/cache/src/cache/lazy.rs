use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;

use super::drivers::StoreDefinition;
use super::store::ErasedStore;
use crate::container::LazyDriver;
use crate::error::Result;

pub(super) type LazyStore = LazyDriver<StoreDefinition, Arc<dyn ErasedStore>>;

impl ErasedStore for LazyStore {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move { self.get().await?.get(key).await })
    }

    fn put<'a>(&'a self, key: &'a str, value: String, ttl: Duration) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { self.get().await?.put(key, value, ttl).await })
    }

    fn add<'a>(&'a self, key: &'a str, value: String, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.get().await?.add(key, value, ttl).await })
    }

    fn increment<'a>(&'a self, key: &'a str, by: i64) -> BoxFuture<'a, Result<Option<i64>>> {
        Box::pin(async move { self.get().await?.increment(key, by).await })
    }

    fn forget<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.get().await?.forget(key).await })
    }

    fn flush(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { self.get().await?.flush().await })
    }

    fn increment_or_add<'a>(&'a self, key: &'a str, by: i64, ttl: Duration) -> BoxFuture<'a, Result<i64>> {
        Box::pin(async move { self.get().await?.increment_or_add(key, by, ttl).await })
    }

    fn compare_and_swap<'a>(
        &'a self,
        key: &'a str,
        current: Option<&'a str>,
        new: String,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.get().await?.compare_and_swap(key, current, new, ttl).await })
    }

    fn touch<'a>(&'a self, key: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.get().await?.touch(key, ttl).await })
    }

    fn many<'a>(&'a self, keys: &'a [String]) -> BoxFuture<'a, Result<Vec<Option<String>>>> {
        Box::pin(async move { self.get().await?.many(keys).await })
    }

    fn put_many(&self, values: Vec<(String, String)>, ttl: Duration) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { self.get().await?.put_many(values, ttl).await })
    }

    fn prune(&self) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move { self.get().await?.prune().await })
    }

    fn acquire_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.get().await?.acquire_lock(name, owner, ttl).await })
    }

    fn release_lock<'a>(&'a self, name: &'a str, owner: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.get().await?.release_lock(name, owner).await })
    }

    fn force_release_lock<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { self.get().await?.force_release_lock(name).await })
    }

    fn refresh_lock<'a>(&'a self, name: &'a str, owner: &'a str, ttl: Duration) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move { self.get().await?.refresh_lock(name, owner, ttl).await })
    }

    fn lock_owner<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move { self.get().await?.lock_owner(name).await })
    }
}
