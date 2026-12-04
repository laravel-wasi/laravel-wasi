//! The disks behind `laravel-wasi:blob/store`: a directory, or an S3 bucket.
//!
//! A directory disk keeps each object as a plain file at its key. Content types and files being
//! written live under `.laravel-wasi/` in the directory, a name no key may start with. A write lands
//! whole or not at all: it is written beside its target, then renamed over it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use aws_sdk_s3::primitives::ByteStream;

use crate::bindings::laravel_wasi::blob::store::{Error, Metadata, Object};

/// The directory, inside a directory disk, that holds what is not an object.
const RESERVED: &str = ".laravel-wasi";

/// Where a disk keeps its objects.
#[derive(Clone)]
pub(crate) enum Disk {
    Directory(Arc<PathBuf>),
    S3(Arc<S3>),
}

impl std::fmt::Debug for Disk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Directory(root) => f.debug_tuple("Directory").field(root).finish(),
            Self::S3(s3) => f
                .debug_struct("S3")
                .field("bucket", &s3.bucket)
                .finish_non_exhaustive(),
        }
    }
}

/// An S3 bucket, and the client that reaches it.
pub(crate) struct S3 {
    pub(crate) bucket: String,
    pub(crate) client: aws_sdk_s3::Client,
}

/// Refuses a key that is not a `/`-separated relative path, or that names the reserved directory.
pub(crate) fn check_key(key: &str) -> Result<(), Error> {
    let invalid = |why: &str| Err(Error::InvalidKey(format!("`{key}`: {why}")));
    if key.is_empty() {
        return invalid("a key is not empty");
    }
    if key.contains(['\\', '\0']) {
        return invalid("a key has no `\\` or NUL");
    }
    if key
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return invalid("a key has no leading or trailing `/`, and no empty, `.` or `..` segment");
    }
    if key.split('/').next() == Some(RESERVED) {
        return invalid("the disk keeps its own files under `.laravel-wasi/`");
    }
    Ok(())
}

impl Disk {
    pub(crate) async fn get(
        &self,
        key: String,
        deadline: Option<Instant>,
    ) -> Result<Option<Object>, Error> {
        check_key(&key)?;
        match self {
            Self::Directory(root) => {
                let root = Arc::clone(root);
                blocking(deadline, move || directory_get(&root, &key)).await
            }
            Self::S3(s3) => within(deadline, s3.get(key)).await,
        }
    }

    pub(crate) async fn head(
        &self,
        key: String,
        deadline: Option<Instant>,
    ) -> Result<Option<Metadata>, Error> {
        check_key(&key)?;
        match self {
            Self::Directory(root) => {
                let root = Arc::clone(root);
                blocking(deadline, move || directory_head(&root, &key)).await
            }
            Self::S3(s3) => within(deadline, s3.head(key)).await,
        }
    }

    pub(crate) async fn put(
        &self,
        key: String,
        bytes: Vec<u8>,
        content_type: Option<String>,
        deadline: Option<Instant>,
    ) -> Result<Metadata, Error> {
        check_key(&key)?;
        match self {
            Self::Directory(root) => {
                let root = Arc::clone(root);
                blocking(deadline, move || {
                    directory_put(&root, &key, &bytes, content_type.as_deref(), deadline)
                })
                .await
            }
            Self::S3(s3) => within(deadline, s3.put(key, bytes, content_type)).await,
        }
    }

    pub(crate) async fn delete(&self, key: String, deadline: Option<Instant>) -> Result<(), Error> {
        check_key(&key)?;
        match self {
            Self::Directory(root) => {
                let root = Arc::clone(root);
                blocking(deadline, move || directory_delete(&root, &key)).await
            }
            Self::S3(s3) => within(deadline, s3.delete(key)).await,
        }
    }

    pub(crate) async fn list(
        &self,
        prefix: Option<String>,
        deadline: Option<Instant>,
    ) -> Result<Vec<Metadata>, Error> {
        let prefix = prefix.unwrap_or_default();
        match self {
            Self::Directory(root) => {
                let root = Arc::clone(root);
                blocking(deadline, move || directory_list(&root, &prefix)).await
            }
            Self::S3(s3) => within(deadline, s3.list(prefix)).await,
        }
    }
}

/// Runs `work` on a blocking thread, giving up waiting for it at `deadline`.
async fn blocking<R: Send + 'static>(
    deadline: Option<Instant>,
    work: impl FnOnce() -> Result<R, Error> + Send + 'static,
) -> Result<R, Error> {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Err(Error::Deadline);
    }
    let task = async {
        tokio::task::spawn_blocking(work)
            .await
            .unwrap_or_else(|error| Err(Error::Other(error.to_string())))
    };
    within(deadline, task).await
}

async fn within<R>(
    deadline: Option<Instant>,
    work: impl Future<Output = Result<R, Error>>,
) -> Result<R, Error> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline.into(), work)
            .await
            .unwrap_or(Err(Error::Deadline)),
        None => work.await,
    }
}

fn io(error: &std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => Error::AccessDenied,
        _ => Error::Other(error.to_string()),
    }
}

/// `path`, unless one of its directories inside `root` is a link that leads outside it.
fn confined(root: &Path, key: &str) -> Result<PathBuf, Error> {
    let path = root.join(key);
    let mut ancestor = path.parent();
    while let Some(directory) = ancestor {
        match directory.canonicalize() {
            Ok(real) => {
                let root = root.canonicalize().map_err(|e| io(&e))?;
                return if real.starts_with(&root) {
                    Ok(path)
                } else {
                    Err(Error::AccessDenied)
                };
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                ancestor = directory.parent();
            }
            Err(error) => return Err(io(&error)),
        }
    }
    Ok(path)
}

/// No file is there: nothing is, or a directory is, or a segment of the path is a file.
fn absent(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound
            | std::io::ErrorKind::NotADirectory
            | std::io::ErrorKind::IsADirectory
    )
}

fn type_file(root: &Path, key: &str) -> PathBuf {
    root.join(RESERVED).join("types").join(key)
}

fn metadata_of(root: &Path, key: &str, file: &std::fs::Metadata) -> Metadata {
    let modified = file
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    Metadata {
        key: key.to_owned(),
        size: file.len(),
        content_type: std::fs::read_to_string(type_file(root, key)).ok(),
        etag: modified.map(|time| format!("\"{:x}-{:x}\"", time.as_nanos(), file.len())),
        last_modified: modified.and_then(|time| u64::try_from(time.as_millis()).ok()),
    }
}

fn directory_head(root: &Path, key: &str) -> Result<Option<Metadata>, Error> {
    let path = confined(root, key)?;
    match std::fs::metadata(&path) {
        Ok(file) if file.is_file() => Ok(Some(metadata_of(root, key, &file))),
        Ok(_) => Ok(None),
        Err(error) if absent(&error) => Ok(None),
        Err(error) => Err(io(&error)),
    }
}

fn directory_get(root: &Path, key: &str) -> Result<Option<Object>, Error> {
    let Some(metadata) = directory_head(root, key)? else {
        return Ok(None);
    };
    match std::fs::read(confined(root, key)?) {
        Ok(bytes) => Ok(Some(Object { metadata, bytes })),
        Err(error) if absent(&error) => Ok(None),
        Err(error) => Err(io(&error)),
    }
}

/// Writes `bytes` to a new file under the reserved directory, then renames it to `target`, unless
/// `deadline` passed first.
fn replace(
    root: &Path,
    target: &Path,
    bytes: &[u8],
    deadline: Option<Instant>,
) -> Result<(), Error> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let staging = root.join(RESERVED).join("tmp");
    std::fs::create_dir_all(&staging).map_err(|e| io(&e))?;
    let temporary = staging.join(format!(
        "{}-{}",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io(&e))?;
        }
        std::fs::write(&temporary, bytes).map_err(|e| io(&e))?;
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(Error::Deadline);
        }
        std::fs::rename(&temporary, target).map_err(|e| io(&e))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

fn directory_put(
    root: &Path,
    key: &str,
    bytes: &[u8],
    content_type: Option<&str>,
    deadline: Option<Instant>,
) -> Result<Metadata, Error> {
    let path = confined(root, key)?;
    if path.is_dir() {
        return Err(Error::InvalidKey(format!(
            "`{key}`: other objects' keys start with `{key}/`"
        )));
    }
    replace(root, &path, bytes, deadline)?;
    // The object has landed, so its type follows it whatever the time.
    let types = type_file(root, key);
    match content_type {
        Some(content_type) => replace(root, &types, content_type.as_bytes(), None)?,
        None => match std::fs::remove_file(&types) {
            Ok(()) => {}
            Err(error) if absent(&error) => {}
            Err(error) => return Err(io(&error)),
        },
    }
    let file = std::fs::metadata(&path).map_err(|e| io(&e))?;
    Ok(metadata_of(root, key, &file))
}

fn directory_delete(root: &Path, key: &str) -> Result<(), Error> {
    for path in [confined(root, key)?, type_file(root, key)] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if absent(&error) => {}
            Err(error) => return Err(io(&error)),
        }
    }
    Ok(())
}

fn directory_list(root: &Path, prefix: &str) -> Result<Vec<Metadata>, Error> {
    fn walk(
        root: &Path,
        directory: &Path,
        key: &str,
        prefix: &str,
        found: &mut Vec<Metadata>,
    ) -> std::io::Result<()> {
        let entries = match std::fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if key.is_empty() && name == RESERVED {
                continue;
            }
            let path = if key.is_empty() {
                name
            } else {
                format!("{key}/{name}")
            };
            // Only directories that can hold a key with the prefix are entered.
            if !(path.starts_with(prefix) || prefix.starts_with(&format!("{path}/"))) {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                walk(root, &entry.path(), &path, prefix, found)?;
            } else if kind.is_file() && path.starts_with(prefix) {
                found.push(metadata_of(root, &path, &entry.metadata()?));
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    walk(root, root, "", prefix, &mut found).map_err(|e| io(&e))?;
    found.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(found)
}

fn s3_error(error: impl std::error::Error) -> Error {
    Error::Other(aws_sdk_s3::error::DisplayErrorContext(error).to_string())
}

fn millis(time: Option<&aws_sdk_s3::primitives::DateTime>) -> Option<u64> {
    time.and_then(|time| u64::try_from(time.to_millis().ok()?).ok())
}

impl S3 {
    async fn head(&self, key: String) -> Result<Option<Metadata>, Error> {
        match self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(&key)
            .send()
            .await
        {
            Ok(head) => Ok(Some(Metadata {
                size: head
                    .content_length()
                    .and_then(|n| u64::try_from(n).ok())
                    .unwrap_or(0),
                content_type: head.content_type().map(str::to_owned),
                etag: head.e_tag().map(str::to_owned),
                last_modified: millis(head.last_modified()),
                key,
            })),
            Err(error) if error.as_service_error().is_some_and(|e| e.is_not_found()) => Ok(None),
            Err(error) => Err(s3_error(error)),
        }
    }

    async fn get(&self, key: String) -> Result<Option<Object>, Error> {
        let object = match self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(&key)
            .send()
            .await
        {
            Ok(object) => object,
            Err(error) if error.as_service_error().is_some_and(|e| e.is_no_such_key()) => {
                return Ok(None);
            }
            Err(error) => return Err(s3_error(error)),
        };
        let metadata = Metadata {
            size: object
                .content_length()
                .and_then(|n| u64::try_from(n).ok())
                .unwrap_or(0),
            content_type: object.content_type().map(str::to_owned),
            etag: object.e_tag().map(str::to_owned),
            last_modified: millis(object.last_modified()),
            key,
        };
        let bytes = object.body.collect().await.map_err(s3_error)?.to_vec();
        Ok(Some(Object { metadata, bytes }))
    }

    async fn put(
        &self,
        key: String,
        bytes: Vec<u8>,
        content_type: Option<String>,
    ) -> Result<Metadata, Error> {
        let size = bytes.len() as u64;
        let put = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(&key)
            .set_content_type(content_type.clone())
            .body(ByteStream::from(bytes))
            .send()
            .await
            .map_err(s3_error)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok();
        Ok(Metadata {
            key,
            size,
            content_type,
            etag: put.e_tag().map(str::to_owned),
            last_modified: now.and_then(|time| u64::try_from(time.as_millis()).ok()),
        })
    }

    async fn delete(&self, key: String) -> Result<(), Error> {
        self.client
            .delete_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
            .map(drop)
            .map_err(s3_error)
    }

    async fn list(&self, prefix: String) -> Result<Vec<Metadata>, Error> {
        let mut found = Vec::new();
        let mut pages = self
            .client
            .list_objects_v2()
            .bucket(&self.bucket)
            .prefix(prefix)
            .into_paginator()
            .send();
        while let Some(page) = pages.next().await {
            for object in page.map_err(s3_error)?.contents() {
                let Some(key) = object.key() else { continue };
                found.push(Metadata {
                    key: key.to_owned(),
                    size: object
                        .size()
                        .and_then(|n| u64::try_from(n).ok())
                        .unwrap_or(0),
                    content_type: None,
                    etag: object.e_tag().map(str::to_owned),
                    last_modified: millis(object.last_modified()),
                });
            }
        }
        found.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(test: &str) -> (Disk, PathBuf) {
        let root =
            std::env::temp_dir().join(format!("laravel-wasi-blob-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        (Disk::Directory(Arc::new(root.clone())), root)
    }

    #[test]
    fn keys_are_relative_paths_outside_the_reserved_directory() {
        for key in ["a.txt", "a/b/c.png", ".hidden", "a/.laravel-wasi"] {
            assert!(check_key(key).is_ok(), "{key} was refused");
        }
        for key in [
            "",
            "/a",
            "a/",
            "a//b",
            "./a",
            "a/../b",
            "..",
            "a\\b",
            "a\0b",
            ".laravel-wasi",
            ".laravel-wasi/tmp/1",
        ] {
            assert!(
                matches!(check_key(key), Err(Error::InvalidKey(_))),
                "{key:?} was allowed"
            );
        }
    }

    #[tokio::test]
    async fn a_directory_keeps_objects_as_files_with_their_types() {
        let (disk, root) = disk("round-trip");
        let put = disk
            .put(
                "a/b.txt".into(),
                b"hello".to_vec(),
                Some("text/plain".into()),
                None,
            )
            .await
            .unwrap();
        assert_eq!((put.key.as_str(), put.size), ("a/b.txt", 5));
        assert_eq!(std::fs::read(root.join("a/b.txt")).unwrap(), b"hello");

        let object = disk.get("a/b.txt".into(), None).await.unwrap().unwrap();
        assert_eq!(object.bytes, b"hello");
        assert_eq!(object.metadata.content_type.as_deref(), Some("text/plain"));
        assert_eq!(object.metadata.etag, put.etag);
        assert!(object.metadata.last_modified.is_some());

        disk.put("a/b.txt".into(), b"bye".to_vec(), None, None)
            .await
            .unwrap();
        let head = disk.head("a/b.txt".into(), None).await.unwrap().unwrap();
        assert_eq!((head.size, head.content_type), (3, None));

        disk.put("c.txt".into(), b"c".to_vec(), None, None)
            .await
            .unwrap();
        let keys = |list: Vec<Metadata>| list.into_iter().map(|m| m.key).collect::<Vec<_>>();
        assert_eq!(
            keys(disk.list(None, None).await.unwrap()),
            ["a/b.txt", "c.txt"]
        );
        assert_eq!(
            keys(disk.list(Some("a/".into()), None).await.unwrap()),
            ["a/b.txt"]
        );
        assert_eq!(
            keys(disk.list(Some("a/b".into()), None).await.unwrap()),
            ["a/b.txt"]
        );

        assert!(
            disk.get("a".into(), None).await.unwrap().is_none(),
            "a directory read as an object"
        );
        assert!(disk.get("c.txt/d".into(), None).await.unwrap().is_none());
        assert!(matches!(
            disk.put("a".into(), vec![], None, None).await,
            Err(Error::InvalidKey(_))
        ));

        disk.delete("a/b.txt".into(), None).await.unwrap();
        disk.delete("a/b.txt".into(), None).await.unwrap();
        disk.delete("a".into(), None).await.unwrap();
        assert!(disk.get("a/b.txt".into(), None).await.unwrap().is_none());
        assert_eq!(keys(disk.list(None, None).await.unwrap()), ["c.txt"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_write_after_the_deadline_never_lands() {
        let (disk, root) = disk("deadline");
        let passed = Instant::now();
        let result = disk
            .put("late.txt".into(), b"x".to_vec(), None, Some(passed))
            .await;
        assert!(matches!(result, Err(Error::Deadline)));
        assert!(replace(&root, &root.join("late.txt"), b"x", Some(passed)).is_err());
        assert!(!root.join("late.txt").exists());
        assert_eq!(
            std::fs::read_dir(root.join(RESERVED).join("tmp"))
                .unwrap()
                .count(),
            0
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_out_of_the_directory_is_not_followed() {
        let (disk, root) = disk("link");
        let (_, outside) = self::disk("link-outside");
        std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("out")).unwrap();
        assert!(matches!(
            disk.get("out/secret.txt".into(), None).await,
            Err(Error::AccessDenied)
        ));
        assert!(matches!(
            disk.put("out/new.txt".into(), b"x".to_vec(), None, None)
                .await,
            Err(Error::AccessDenied)
        ));
        assert!(!outside.join("new.txt").exists());
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }
}
