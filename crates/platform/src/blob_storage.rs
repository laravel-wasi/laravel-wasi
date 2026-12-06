//! Bridges [`crate::Blob`] (such as Cloudflare Workers R2) to
//! [`laravel_http::storage::BlobBackend`] and [`laravel_http::storage::Disk`].
//!
//! ```ignore
//! use laravel_platform::blob_storage::disk_from_platform;
//! use laravel_platform::workers::WorkersPlatform;
//!
//! let platform = WorkersPlatform::new(env);
//! let disk = disk_from_platform(&platform, "BUCKET")?;
//! disk.put("uploads/hello.txt", "hi").await?;
//! ```

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use laravel_http::storage::{BlobBackend, BlobEntry, Disk, Metadata};

use crate::{Blob, BlobError, BlobMetadata, Platform};

/// Adapts an `Arc<dyn crate::Blob>` (Cloudflare R2, host blob, or `FakeBlob`) into a
/// [`laravel_http::storage::BlobBackend`].
#[derive(Clone, Debug)]
pub struct PlatformBlobBackend {
    blob: Arc<dyn Blob>,
}

impl PlatformBlobBackend {
    /// Wraps an already-opened [`Blob`] capability.
    #[must_use]
    pub fn new(blob: Arc<dyn Blob>) -> Self {
        Self { blob }
    }

    /// Opens a named blob binding from `platform` and wraps it as a [`PlatformBlobBackend`].
    pub fn from_platform(platform: &dyn Platform, disk: &str) -> Result<Self, BlobError> {
        Ok(Self::new(platform.blob(disk)?))
    }

    /// Returns a shared [`Arc<PlatformBlobBackend>`] for `blob`, reusing an existing live
    /// wrapper for the same `Arc<dyn Blob>` so cross-disk self-move detection (`Arc::ptr_eq`)
    /// recognizes separately opened handles to the same bucket.
    #[must_use]
    pub fn shared(blob: Arc<dyn Blob>) -> Arc<Self> {
        static CACHE: OnceLock<Mutex<HashMap<usize, Weak<PlatformBlobBackend>>>> = OnceLock::new();
        let key = Arc::as_ptr(&blob) as *const () as usize;
        let mut guard = CACHE
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = guard.get(&key).and_then(Weak::upgrade) {
            return existing;
        }
        let backend = Arc::new(Self::new(blob));
        guard.insert(key, Arc::downgrade(&backend));
        backend
    }

    /// Returns the underlying [`Blob`] capability.
    #[must_use]
    pub fn inner(&self) -> &Arc<dyn Blob> {
        &self.blob
    }
}

/// Opens a named [`Blob`] binding from `platform` and wraps it directly as a
/// [`laravel_http::storage::Disk`].
pub fn disk_from_platform(platform: &dyn Platform, disk: &str) -> Result<Disk, BlobError> {
    let backend = PlatformBlobBackend::shared(platform.blob(disk)?);
    Ok(Disk::from_backend(disk, backend))
}

fn to_metadata(meta: &BlobMetadata) -> Metadata {
    Metadata::new(meta.size, meta.content_type.clone(), None)
}

fn map_err(err: BlobError) -> laravel_http::Error {
    laravel_http::Error::from(anyhow_like(err))
}

#[derive(Debug)]
struct PlatformBlobError(BlobError);

impl std::fmt::Display for PlatformBlobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for PlatformBlobError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

fn anyhow_like(err: BlobError) -> PlatformBlobError {
    PlatformBlobError(err)
}

impl BlobBackend for PlatformBlobBackend {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, laravel_http::Result<Option<BlobEntry>>> {
        let key = key.to_owned();
        Box::pin(async move {
            let Some(obj) = self.blob.get(&key).await.map_err(map_err)? else {
                return Ok(None);
            };
            let meta = to_metadata(&obj.metadata);
            Ok(Some((meta, obj.metadata.etag, Bytes::from(obj.bytes))))
        })
    }

    fn head<'a>(&'a self, key: &'a str) -> BoxFuture<'a, laravel_http::Result<Option<Metadata>>> {
        let key = key.to_owned();
        Box::pin(async move {
            let meta = self.blob.head(&key).await.map_err(map_err)?;
            Ok(meta.as_ref().map(to_metadata))
        })
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        content_type: Option<String>,
    ) -> BoxFuture<'a, laravel_http::Result<()>> {
        let key = key.to_owned();
        Box::pin(async move {
            self.blob
                .put(&key, bytes.to_vec(), content_type)
                .await
                .map_err(map_err)?;
            Ok(())
        })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, laravel_http::Result<()>> {
        let key = key.to_owned();
        Box::pin(async move { self.blob.delete(&key).await.map_err(map_err) })
    }

    fn delete_if<'a>(&'a self, key: &'a str, etag: &'a str) -> BoxFuture<'a, laravel_http::Result<bool>> {
        let key = key.to_owned();
        let etag = etag.to_owned();
        Box::pin(async move {
            // `crate::Blob` (and Cloudflare R2's JS `R2Bucket.delete`) has no atomic conditional
            // delete; verify the current ETag with `head` first so a concurrent upload that
            // replaced the object during `move_to` is not deleted.
            let Some(meta) = self.blob.head(&key).await.map_err(map_err)? else {
                return Ok(false);
            };
            if meta.etag.as_deref() != Some(etag.as_str()) {
                return Ok(false);
            }
            self.blob.delete(&key).await.map_err(map_err)?;
            Ok(true)
        })
    }

    fn list<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, laravel_http::Result<Vec<String>>> {
        let prefix = (!prefix.is_empty()).then(|| prefix.to_owned());
        Box::pin(async move {
            let objects = self.blob.list(prefix.as_deref()).await.map_err(map_err)?;
            // Exclude zero-byte folder marker objects (e.g. `reports/` created by the R2 dashboard)
            // while keeping any non-empty slash-suffixed raw objects so `delete_directory` removes them.
            Ok(objects
                .into_iter()
                .filter(|m| m.size != 0 || !m.key.ends_with('/'))
                .map(|m| m.key)
                .collect())
        })
    }
}
