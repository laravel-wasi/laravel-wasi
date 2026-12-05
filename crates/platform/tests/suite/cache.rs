//! Shared D1 cache suite exercising `laravel_cache::cache::KvStore` over real platform KV
//! bindings: Spin `key-value@2.0.0`, `laravel-wasi` host KV, and Cloudflare Workers KV.

use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use laravel_cache::cache::{MemoryStore, Store};
use laravel_platform::kv_cache::{kv_store, kv_store_with_locks};
use laravel_platform::{Kv, Platform};

type Outcome = Pin<Box<dyn Future<Output = Result<(), String>>>>;
type Case = fn(Arc<dyn Kv>) -> Outcome;

const CASES: &[(&str, Case)] = &[
    ("kv-cache plain put, get, touch, forget and flush", |kv| {
        Box::pin(plain_kv_roundtrip(kv))
    }),
    ("kv-cache rejects non-atomic ops and delegates locks", |kv| {
        Box::pin(non_atomic_rejection_and_locks(kv))
    }),
];

/// Runs every D1 KV cache case against `binding` on `platform`.
pub async fn run(platform: &dyn Platform, binding: &str) -> (bool, String) {
    let kv = match platform.kv(binding) {
        Ok(kv) => kv,
        Err(err) => {
            return (false, format!("FAIL cache-d1 open kv `{binding}`: {err}\n"));
        }
    };
    let mut report = String::new();
    let mut failed = 0;
    for (name, case) in CASES {
        match case(Arc::clone(&kv)).await {
            Ok(()) => _ = writeln!(report, "ok   {name}"),
            Err(error) => {
                failed += 1;
                _ = writeln!(report, "FAIL {name}: {error}");
            }
        }
    }
    _ = writeln!(report, "cache-d1: {} passed, {failed} failed", CASES.len() - failed);
    (failed == 0, report)
}

fn check(condition: bool, message: impl FnOnce() -> String) -> Result<(), String> {
    if condition { Ok(()) } else { Err(message()) }
}

fn text<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

async fn plain_kv_roundtrip(kv: Arc<dyn Kv>) -> Result<(), String> {
    let store = kv_store(Arc::clone(&kv));
    let key = "d1:cache:greeting";
    kv.set("d1:outside:keep", b"stay").await.map_err(text)?;

    store
        .put(key, "\"hello-d1\"".into(), Duration::from_secs(60))
        .await
        .map_err(text)?;
    let got = store.get(key).await.map_err(text)?;
    check(got.as_deref() == Some("\"hello-d1\""), || {
        format!("expected cached value, got {got:?}")
    })?;

    let touched = store.touch(key, Duration::from_secs(120)).await.map_err(text)?;
    check(touched, || "touch on live key should return true".into())?;

    let forgot = store.forget(key).await.map_err(text)?;
    check(forgot, || "forget on existing key should return true".into())?;
    let after = store.get(key).await.map_err(text)?;
    check(after.is_none(), || format!("expected None after forget, got {after:?}"))?;

    store
        .put("d1:cache:flush-a", "1".into(), Duration::from_secs(60))
        .await
        .map_err(text)?;
    store.flush().await.map_err(text)?;
    let after_flush = store.get("d1:cache:flush-a").await.map_err(text)?;
    check(after_flush.is_none(), || {
        format!("expected None after flush, got {after_flush:?}")
    })?;
    let kept = kv.get("d1:outside:keep").await.map_err(text)?;
    check(kept.as_deref() == Some(b"stay".as_slice()), || {
        format!("flush deleted non-cache key: {kept:?}")
    })?;
    kv.delete("d1:outside:keep").await.map_err(text)?;
    Ok(())
}

async fn non_atomic_rejection_and_locks(kv: Arc<dyn Kv>) -> Result<(), String> {
    let store = kv_store(Arc::clone(&kv));

    let add_err = store
        .add("d1:atomic", "1".into(), Duration::from_secs(60))
        .await
        .err()
        .ok_or_else(|| "KvStore::add must fail".to_string())?;
    check(add_err.to_string().contains("not support atomic `add`"), || {
        format!("unexpected add error: {add_err}")
    })?;

    let inc_err = store
        .increment("d1:atomic", 1)
        .await
        .err()
        .ok_or_else(|| "KvStore::increment must fail".to_string())?;
    check(inc_err.to_string().contains("not support atomic `increment`"), || {
        format!("unexpected increment error: {inc_err}")
    })?;

    let cas_err = store
        .compare_and_swap("d1:atomic", None, "1".into(), Duration::from_secs(60))
        .await
        .err()
        .ok_or_else(|| "KvStore::compare_and_swap must fail".to_string())?;
    check(
        cas_err.to_string().contains("not support atomic `compare_and_swap`"),
        || format!("unexpected CAS error: {cas_err}"),
    )?;

    let lock_err = store
        .acquire_lock("d1:lock", "a", Duration::from_secs(30))
        .await
        .err()
        .ok_or_else(|| "KvStore without lock store must fail locks".to_string())?;
    check(lock_err.to_string().contains("not support atomic lock"), || {
        format!("unexpected lock error: {lock_err}")
    })?;

    let locked = kv_store_with_locks(kv, MemoryStore::default());
    check(
        locked
            .acquire_lock("d1:lock", "owner-1", Duration::from_secs(30))
            .await
            .map_err(text)?,
        || "delegated lock acquire should succeed".into(),
    )?;
    check(
        !locked
            .acquire_lock("d1:lock", "owner-2", Duration::from_secs(30))
            .await
            .map_err(text)?,
        || "contending lock acquire should fail".into(),
    )?;
    check(locked.release_lock("d1:lock", "owner-1").await.map_err(text)?, || {
        "delegated lock release should succeed".into()
    })?;
    Ok(())
}
