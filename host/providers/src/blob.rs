//! The disks behind `laravel-wasi:blob/store`: a directory, or an S3 bucket.
//!
//! A directory disk keeps each object as a plain file at its key. Content types and files being
//! written live under `.laravel-wasi/` in the directory, a name no key may start with. A write lands
//! whole or not at all: it is written beside its target, then renamed over it. Reads, writes and
//! deletes of one key take turns within the host, so an object's bytes and type always match; two
//! hosts should not share a directory.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::primitives::ByteStream;

use crate::ConditionalDelete;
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
    /// The disk's name in the manifest.
    pub(crate) disk: String,
    pub(crate) bucket: String,
    /// With no endpoint, the region's partition holds the bucket.
    pub(crate) region: String,
    /// The endpoint, or none for AWS's.
    pub(crate) endpoint: Option<String>,
    pub(crate) conditional_delete: crate::ConditionalDelete,
    /// Whether the endpoint honours `If-Match` on a delete, when it is to be probed.
    pub(crate) honours_if_match: tokio::sync::OnceCell<bool>,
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
                mutating(deadline, move || {
                    directory_put(&root, &key, &bytes, content_type.as_deref(), deadline)
                })
                .await
            }
            Self::S3(s3) => sent(deadline, s3.put(key, bytes, content_type)).await,
        }
    }

    pub(crate) async fn delete(&self, key: String, deadline: Option<Instant>) -> Result<(), Error> {
        check_key(&key)?;
        match self {
            Self::Directory(root) => {
                let root = Arc::clone(root);
                mutating(deadline, move || directory_delete(&root, &key, deadline)).await
            }
            Self::S3(s3) => sent(deadline, s3.delete(key)).await,
        }
    }

    /// Deletes the object at `key` if `etag` still names it, and says whether it did.
    pub(crate) async fn delete_if(
        &self,
        key: String,
        etag: String,
        deadline: Option<Instant>,
    ) -> Result<bool, Error> {
        check_key(&key)?;
        match self {
            Self::Directory(root) => {
                let root = Arc::clone(root);
                mutating(deadline, move || {
                    directory_delete_if(&root, &key, &etag, deadline)
                })
                .await
            }
            Self::S3(s3) => sent(deadline, s3.delete_if(key, etag)).await,
        }
    }

    /// Whether `key` here and `other_key` on `other` are one object, so writing one replaces the
    /// other: one file, through a link or two disks on one directory, or one key in one bucket.
    pub(crate) async fn same_object(
        &self,
        key: String,
        other: &Self,
        other_key: String,
        deadline: Option<Instant>,
    ) -> Result<bool, Error> {
        check_key(&key)?;
        check_key(&other_key)?;
        match (self, other) {
            (Self::Directory(root), Self::Directory(other_root)) => {
                let (root, other_root) = (Arc::clone(root), Arc::clone(other_root));
                blocking(deadline, move || {
                    let here = confined(&root, &key)?;
                    let there = confined(&other_root, &other_key)?;
                    Ok(one_file(&here, &there))
                })
                .await
            }
            (Self::S3(here), Self::S3(there)) => {
                if here.bucket != there.bucket || key != other_key {
                    return Ok(false);
                }
                within(deadline, here.shares_buckets_with(there)).await
            }
            _ => Ok(false),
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

/// Runs a read on a blocking thread, giving up waiting for it at `deadline`.
async fn blocking<R: Send + 'static>(
    deadline: Option<Instant>,
    work: impl FnOnce() -> Result<R, Error> + Send + 'static,
) -> Result<R, Error> {
    if passed(deadline) {
        return Err(Error::Deadline);
    }
    let task = async {
        tokio::task::spawn_blocking(work)
            .await
            .unwrap_or_else(|error| Err(Error::Other(error.to_string())))
    };
    within(deadline, task).await
}

/// Runs a change on a blocking thread and waits for it, whatever the time: `work` checks `deadline`
/// itself before it commits, so a change that reports [`Error::Deadline`] has not landed.
async fn mutating<R: Send + 'static>(
    deadline: Option<Instant>,
    work: impl FnOnce() -> Result<R, Error> + Send + 'static,
) -> Result<R, Error> {
    if passed(deadline) {
        return Err(Error::Deadline);
    }
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(Error::Other(error.to_string())))
}

/// Sends a change to S3, unless `deadline` has passed. S3 may apply a change whose answer comes too
/// late, so that is not [`Error::Deadline`], which promises nothing landed.
async fn sent<R>(
    deadline: Option<Instant>,
    work: impl Future<Output = Result<R, Error>>,
) -> Result<R, Error> {
    if passed(deadline) {
        return Err(Error::Deadline);
    }
    within(deadline, work).await.map_err(|error| match error {
        Error::Deadline => Error::Other(
            "the deadline passed before S3 answered, so the change may have landed; compare the \
             object's etag before trying again"
                .to_owned(),
        ),
        error => error,
    })
}

fn passed(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|deadline| Instant::now() >= deadline)
}

/// Holds `key` on the disk at `root` against other reads, writes and deletes of the file it names
/// in this host, by any key or disk that reaches it.
fn hold(root: &Path, key: &str) -> MutexGuard<'static, ()> {
    static STRIPES: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];
    STRIPES[stripe(root, key)]
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn stripe(root: &Path, key: &str) -> usize {
    let mut hasher = std::hash::DefaultHasher::new();
    entry(root, key).hash(&mut hasher);
    (hasher.finish() % 64) as usize
}

/// The directory entry `key` names: its directory resolved through links, then its own name, which
/// a write renames over and a delete unlinks.
fn entry(root: &Path, key: &str) -> PathBuf {
    let path = root.join(key);
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => resolved(parent).join(name),
        _ => path,
    }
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

/// `path`, unless it, or one of its directories inside `root`, is a link that leads outside it.
fn confined(root: &Path, key: &str) -> Result<PathBuf, Error> {
    let path = root.join(key);
    let mut existing = Some(path.as_path());
    while let Some(nearest) = existing {
        match nearest.canonicalize() {
            Ok(real) => {
                let root = root.canonicalize().map_err(|e| io(&e))?;
                return if real.starts_with(&root) {
                    Ok(path)
                } else {
                    Err(Error::AccessDenied)
                };
            }
            // Nothing is there, or a file stands where a directory would: try the one above.
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                existing = nearest.parent();
            }
            Err(error) => return Err(io(&error)),
        }
    }
    Ok(path)
}

/// Whether two paths are one file: hard links to it, or paths that resolve to it through links. A
/// path with nothing there yet is compared by where it resolves to.
fn one_file(here: &Path, there: &Path) -> bool {
    #[cfg(unix)]
    if let (Ok(a), Ok(b)) = (std::fs::metadata(here), std::fs::metadata(there)) {
        use std::os::unix::fs::MetadataExt;
        return a.dev() == b.dev() && a.ino() == b.ino();
    }
    resolved(here) == resolved(there)
}

/// `path` with its nearest existing ancestor resolved through links, and the rest appended.
fn resolved(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut nearest = path;
    loop {
        if let Ok(real) = nearest.canonicalize() {
            return rest.iter().rev().fold(real, |real, part| real.join(part));
        }
        match (nearest.parent(), nearest.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                nearest = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

/// Removes the empty directories from `directory` up to, not including, `stop`.
fn prune(stop: &Path, directory: Option<&Path>) {
    let mut directory = directory;
    while let Some(current) = directory {
        if current == stop || !current.starts_with(stop) || std::fs::remove_dir(current).is_err() {
            break;
        }
        directory = current.parent();
    }
}

/// Removes `directory` if it holds nothing but directories.
fn clear(directory: &Path) {
    if let Ok(entries) = std::fs::read_dir(directory) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                clear(&entry.path());
            }
        }
    }
    let _ = std::fs::remove_dir(directory);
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

fn types(root: &Path) -> PathBuf {
    root.join(RESERVED).join("types")
}

/// Where the content type of the file `key` names is kept: by that file's own key, so every key
/// that reaches it through a link shares it.
fn type_file(root: &Path, key: &str) -> PathBuf {
    let entry = entry(root, key);
    let own = entry
        .strip_prefix(resolved(root))
        .unwrap_or_else(|_| Path::new(key));
    types(root).join(own)
}

/// The file's inode, which a write changes: it renames a new file over the old one.
fn inode(file: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        file.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        0
    }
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
        etag: modified.map(|time| {
            format!(
                "\"{:x}-{:x}-{:x}\"",
                inode(file),
                time.as_nanos(),
                file.len()
            )
        }),
        last_modified: modified.and_then(|time| u64::try_from(time.as_millis()).ok()),
    }
}

fn directory_head(root: &Path, key: &str) -> Result<Option<Metadata>, Error> {
    let _held = hold(root, key);
    head_held(root, key)
}

fn head_held(root: &Path, key: &str) -> Result<Option<Metadata>, Error> {
    let path = confined(root, key)?;
    match std::fs::metadata(&path) {
        Ok(file) if file.is_file() => Ok(Some(metadata_of(root, key, &file))),
        Ok(_) => Ok(None),
        Err(error) if absent(&error) => Ok(None),
        Err(error) => Err(io(&error)),
    }
}

fn directory_get(root: &Path, key: &str) -> Result<Option<Object>, Error> {
    let _held = hold(root, key);
    let Some(metadata) = head_held(root, key)? else {
        return Ok(None);
    };
    match std::fs::read(confined(root, key)?) {
        Ok(bytes) => Ok(Some(Object { metadata, bytes })),
        Err(error) if absent(&error) => Ok(None),
        Err(error) => Err(io(&error)),
    }
}

/// Writes `bytes` to a new file under the reserved directory, to be renamed into place.
fn stage(root: &Path, bytes: &[u8]) -> Result<PathBuf, Error> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let staging = root.join(RESERVED).join("tmp");
    std::fs::create_dir_all(&staging).map_err(|e| io(&e))?;
    let temporary = staging.join(format!(
        "{}-{}",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(error) = std::fs::write(&temporary, bytes) {
        let _ = std::fs::remove_file(&temporary);
        return Err(io(&error));
    }
    Ok(temporary)
}

/// Renames a staged file to `target`, making its directories. Another key's delete may remove an
/// emptied directory in between, so that is tried once more.
fn publish(staged: &Path, target: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::rename(staged, target) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && tries == 0 => tries += 1,
            result => return result,
        }
    }
}

fn directory_put(
    root: &Path,
    key: &str,
    bytes: &[u8],
    content_type: Option<&str>,
    deadline: Option<Instant>,
) -> Result<Metadata, Error> {
    let _held = hold(root, key);
    let path = confined(root, key)?;
    // A directory left by deleted objects is no object's prefix any more.
    if path.is_dir() {
        clear(&path);
        if path.exists() {
            return Err(Error::InvalidKey(format!(
                "`{key}`: other objects' keys start with `{key}/`"
            )));
        }
    }
    let type_path = type_file(root, key);
    if type_path.is_dir() {
        clear(&type_path);
    }
    let staged_bytes = stage(root, bytes)?;
    let staged_type = match content_type.map(|content_type| stage(root, content_type.as_bytes())) {
        Some(Err(error)) => {
            let _ = std::fs::remove_file(&staged_bytes);
            return Err(error);
        }
        staged => staged.transpose()?,
    };
    let discard = || {
        let _ = std::fs::remove_file(&staged_bytes);
        if let Some(staged) = &staged_type {
            let _ = std::fs::remove_file(staged);
        }
    };
    if passed(deadline) {
        discard();
        return Err(Error::Deadline);
    }
    if let Err(error) = publish(&staged_bytes, &path) {
        discard();
        return Err(io(&error));
    }
    // The bytes have landed, so their type follows whatever the time.
    let typed = match &staged_type {
        Some(staged) => publish(staged, &type_path),
        None => match std::fs::remove_file(&type_path) {
            Err(error) if absent(&error) => Ok(()),
            result => result,
        },
    };
    typed.map_err(|error| {
        Error::Other(format!(
            "`{key}` was written, but its content type was not: {error}"
        ))
    })?;
    let file = std::fs::metadata(&path).map_err(|e| io(&e))?;
    Ok(metadata_of(root, key, &file))
}

fn directory_delete(root: &Path, key: &str, deadline: Option<Instant>) -> Result<(), Error> {
    let _held = hold(root, key);
    delete_held(root, key, deadline)
}

fn directory_delete_if(
    root: &Path,
    key: &str,
    etag: &str,
    deadline: Option<Instant>,
) -> Result<bool, Error> {
    let _held = hold(root, key);
    let current = head_held(root, key)?;
    if current.and_then(|metadata| metadata.etag).as_deref() != Some(etag) {
        return Ok(false);
    }
    delete_held(root, key, deadline)?;
    Ok(true)
}

fn delete_held(root: &Path, key: &str, deadline: Option<Instant>) -> Result<(), Error> {
    let path = confined(root, key)?;
    if passed(deadline) {
        return Err(Error::Deadline);
    }
    let type_path = type_file(root, key);
    for file in [&path, &type_path] {
        match std::fs::remove_file(file) {
            Ok(()) => {}
            Err(error) if absent(&error) => {}
            Err(error) => return Err(io(&error)),
        }
    }
    prune(root, path.parent());
    prune(&types(root), type_path.parent());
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
                let _held = hold(root, &path);
                match entry.metadata() {
                    Ok(file) => found.push(metadata_of(root, &path, &file)),
                    Err(error) if absent(&error) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    walk(root, root, "", prefix, &mut found).map_err(|e| io(&e))?;
    found.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(found)
}

/// S3's answer in a few words: its error code and message, or the whole failure when it never
/// answered.
fn s3_error(error: impl std::error::Error + ProvideErrorMetadata) -> Error {
    match (error.code(), error.message()) {
        (Some("AccessDenied"), _) => Error::AccessDenied,
        (Some(code), Some(message)) => Error::Other(format!("S3 answered {code}: {message}")),
        (Some(code), None) => Error::Other(format!("S3 answered {code}")),
        _ => Error::Other(aws_sdk_s3::error::DisplayErrorContext(error).to_string()),
    }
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
        let bytes = object
            .body
            .collect()
            .await
            .map_err(|error| Error::Other(error.to_string()))?
            .to_vec();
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

    /// Deletes `key` if `etag` still names it. An endpoint that ignores `If-Match` on a delete,
    /// like MinIO, can't do that atomically, so the delete is refused there unless the disk is
    /// configured to `head` before deleting.
    async fn delete_if(&self, key: String, etag: String) -> Result<bool, Error> {
        let enforced = match self.conditional_delete {
            ConditionalDelete::Enforced => true,
            ConditionalDelete::BestEffort => false,
            ConditionalDelete::Probe => {
                if !self.honours_if_match().await? {
                    return Err(Error::Other(format!(
                        "`{key}` was kept: disk `{0}`'s S3 endpoint ignores `If-Match` on deletes, \
                         so it can't delete only the version it was shown. Set \
                         `storage.disks.{0}.conditional_delete = \"best-effort\"` to `head` before \
                         deleting, which loses a write landing in between",
                        self.disk
                    )));
                }
                true
            }
        };
        if !enforced {
            let current = self.head(key.clone()).await?;
            if current.and_then(|metadata| metadata.etag).as_deref() != Some(etag.as_str()) {
                return Ok(false);
            }
            return self.delete(key).await.map(|()| true);
        }
        match self
            .client
            .delete_object()
            .bucket(&self.bucket)
            .key(key)
            .if_match(etag)
            .send()
            .await
        {
            Ok(_) => Ok(true),
            Err(error)
                if error
                    .raw_response()
                    .is_some_and(|response| matches!(response.status().as_u16(), 404 | 412)) =>
            {
                Ok(false)
            }
            Err(error) => Err(s3_error(error)),
        }
    }

    /// Whether a delete whose `If-Match` names another version leaves the object there, found out
    /// with a probe object under `.laravel-wasi/`, which listings skip.
    async fn honours_if_match(&self) -> Result<bool, Error> {
        let probed = self
            .honours_if_match
            .get_or_try_init(|| async {
                let probe = probe_key();
                let written = self.put(probe.clone(), b"probe".to_vec(), None).await?;
                let refused = self
                    .client
                    .delete_object()
                    .bucket(&self.bucket)
                    .key(&probe)
                    .if_match("\"laravel-wasi-probe\"")
                    .send()
                    .await
                    .is_err();
                let kept = self.head(probe.clone()).await?.is_some();
                if kept {
                    let mut cleanup = self.client.delete_object().bucket(&self.bucket).key(&probe);
                    if let Some(etag) = written.etag {
                        cleanup = cleanup.if_match(etag);
                    }
                    if let Err(error) = cleanup.send().await {
                        tracing::warn!(
                            disk = %self.disk,
                            error = ?s3_error(error),
                            "couldn't remove the conditional-delete probe `{probe}`"
                        );
                    }
                }
                let honoured = refused && kept;
                if !honoured {
                    tracing::warn!(
                        disk = %self.disk,
                        "the S3 endpoint ignores If-Match on deletes, so conditional deletes are \
                         refused; see `conditional_delete`"
                    );
                }
                Ok(honoured)
            })
            .await;
        probed.copied().map_err(|error| {
            Error::Other(format!(
                "couldn't find out whether disk `{0}`'s S3 endpoint enforces `If-Match` on \
                 deletes: {1}. Set `storage.disks.{0}.conditional_delete` to say, or allow the \
                 disk's credentials to write and delete under `{RESERVED}/probe/`",
                self.disk,
                match error {
                    Error::Other(why) => why,
                    Error::AccessDenied =>
                        format!("its credentials may not write `{RESERVED}/probe/`"),
                    error => format!("{error:?}"),
                }
            ))
        })
    }

    /// Whether a bucket name here and there is one bucket: on one endpoint, or with none, in one
    /// AWS partition. Two endpoints are one when they name the same host and port, or their names
    /// share an address.
    async fn shares_buckets_with(&self, other: &Self) -> Result<bool, Error> {
        let (here, there) = match (&self.endpoint, &other.endpoint) {
            (None, None) => return Ok(partition(&self.region) == partition(&other.region)),
            (Some(here), Some(there)) => (Endpoint::parse(here), Endpoint::parse(there)),
            _ => return Ok(false),
        };
        let (Some(here), Some(there)) = (here, there) else {
            return Ok(self.endpoint == other.endpoint);
        };
        if here.path != there.path || here.port != there.port {
            return Ok(false);
        }
        if here.host == there.host {
            return Ok(true);
        }
        let addresses = |endpoint: Endpoint| async move {
            tokio::net::lookup_host((endpoint.host.as_str(), endpoint.port))
                .await
                .map(|found| found.map(|address| address.ip()).collect::<Vec<_>>())
                .map_err(|error| {
                    Error::Other(format!(
                        "couldn't tell whether disks `{}` and `{}` share bucket `{}`: `{}`: \
                         {error}",
                        self.disk, other.disk, self.bucket, endpoint.host
                    ))
                })
        };
        let here = addresses(here).await?;
        let there = addresses(there).await?;
        Ok(here.iter().any(|address| there.contains(address)))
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
                // A key ending in `/` is a folder marker, which other S3 tools make, and the host's
                // own keys are under `.laravel-wasi/`: neither is an object.
                let Some(key) = object
                    .key()
                    .filter(|key| !key.ends_with('/') && key.split('/').next() != Some(RESERVED))
                else {
                    continue;
                };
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

/// A key of its own for each conditional-delete probe, so probes of one bucket by other disks or
/// hosts never see each other's object.
fn probe_key() -> String {
    static PROBES: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{RESERVED}/probe/conditional-delete-{now:x}-{:x}-{:x}",
        std::process::id(),
        PROBES.fetch_add(1, Ordering::Relaxed)
    )
}

/// The AWS partition a region is in: a bucket name is unique within one.
fn partition(region: &str) -> &str {
    [
        "cn-", "us-gov-", "us-iso-", "us-isob-", "eu-isoe-", "us-isof-",
    ]
    .into_iter()
    .find(|prefix| region.starts_with(prefix))
    .unwrap_or("aws")
}

/// An endpoint URL's host, port and path, as compared between disks.
#[derive(Debug, PartialEq, Eq)]
struct Endpoint {
    host: String,
    port: u16,
    path: String,
}

impl Endpoint {
    fn parse(url: &str) -> Option<Self> {
        let (scheme, rest) = url.split_once("://")?;
        let default_port = match scheme.to_ascii_lowercase().as_str() {
            "http" => 80,
            "https" => 443,
            _ => return None,
        };
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let authority = authority.rsplit('@').next()?;
        let (host, port) = match authority.strip_prefix('[') {
            Some(bracketed) => {
                let (host, after) = bracketed.split_once(']')?;
                (host, after.strip_prefix(':'))
            }
            None => match authority.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            },
        };
        let port = match port {
            Some(port) => port.parse().ok()?,
            None => default_port,
        };
        Some(Self {
            host: host.trim_end_matches('.').to_ascii_lowercase(),
            port,
            path: path.trim_end_matches('/').to_owned(),
        })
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
        assert!(directory_put(&root, "late.txt", b"x", Some("text/plain"), Some(passed)).is_err());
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

    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_link_out_of_the_directory_is_not_followed() {
        let (disk, root) = disk("file-link");
        let (_, outside) = self::disk("file-link-outside");
        std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("leak")).unwrap();
        std::fs::write(root.join("inside.txt"), b"inside").unwrap();
        std::os::unix::fs::symlink(root.join("inside.txt"), root.join("alias")).unwrap();
        assert!(matches!(
            disk.get("leak".into(), None).await,
            Err(Error::AccessDenied)
        ));
        assert!(matches!(
            disk.head("leak".into(), None).await,
            Err(Error::AccessDenied)
        ));
        assert!(matches!(
            disk.put("leak".into(), b"x".to_vec(), None, None).await,
            Err(Error::AccessDenied)
        ));
        assert!(matches!(
            disk.delete("leak".into(), None).await,
            Err(Error::AccessDenied)
        ));
        assert_eq!(
            std::fs::read(outside.join("secret.txt")).unwrap(),
            b"secret"
        );
        let alias = disk.get("alias".into(), None).await.unwrap().unwrap();
        assert_eq!(alias.bytes, b"inside");
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    #[tokio::test]
    async fn a_delete_after_the_deadline_never_lands() {
        let (disk, root) = disk("late-delete");
        disk.put(
            "kept.txt".into(),
            b"x".to_vec(),
            Some("text/plain".into()),
            None,
        )
        .await
        .unwrap();
        let result = disk.delete("kept.txt".into(), Some(Instant::now())).await;
        assert!(matches!(result, Err(Error::Deadline)));
        let kept = directory_delete(&root, "kept.txt", Some(Instant::now()));
        assert!(matches!(kept, Err(Error::Deadline)));
        let head = disk.head("kept.txt".into(), None).await.unwrap().unwrap();
        assert_eq!(head.content_type.as_deref(), Some("text/plain"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_former_prefix_is_a_key_again_once_its_objects_are_deleted() {
        let (disk, root) = disk("former-prefix");
        disk.put(
            "report/drafts/one.txt".into(),
            b"1".to_vec(),
            Some("text/plain".into()),
            None,
        )
        .await
        .unwrap();
        disk.delete("report/drafts/one.txt".into(), None)
            .await
            .unwrap();
        assert!(!root.join("report").exists());
        assert!(!type_file(&root, "report").exists());
        let put = disk
            .put(
                "report".into(),
                b"r".to_vec(),
                Some("text/csv".into()),
                None,
            )
            .await;
        assert_eq!(put.unwrap().content_type.as_deref(), Some("text/csv"));

        // A prefix emptied by hand is reclaimed by the put too, and one still in use is not.
        std::fs::create_dir_all(root.join("left/over")).unwrap();
        disk.put("left".into(), b"l".to_vec(), None, None)
            .await
            .unwrap();
        disk.put("used/file".into(), b"u".to_vec(), None, None)
            .await
            .unwrap();
        assert!(matches!(
            disk.put("used".into(), b"x".to_vec(), None, None).await,
            Err(Error::InvalidKey(_))
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_key_below_a_file_is_missing() {
        let (disk, root) = disk("below-a-file");
        disk.put("report".into(), b"r".to_vec(), None, None)
            .await
            .unwrap();
        for key in ["report/drafts", "report/drafts/current"] {
            assert!(disk.get(key.into(), None).await.unwrap().is_none(), "{key}");
            assert!(
                disk.head(key.into(), None).await.unwrap().is_none(),
                "{key}"
            );
            disk.delete(key.into(), None).await.unwrap();
        }
        assert!(disk.get("report".into(), None).await.unwrap().is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn one_object_is_recognized_through_links_and_other_disks() {
        let (elsewhere, elsewhere_root) = disk("same-object-elsewhere");
        let (disk, root) = disk("same-object");
        disk.put("real/file.txt".into(), b"safe".to_vec(), None, None)
            .await
            .unwrap();
        std::os::unix::fs::symlink("real", root.join("alias")).unwrap();
        std::fs::hard_link(root.join("real/file.txt"), root.join("hardlink")).unwrap();
        let other = Disk::Directory(Arc::new(root.clone()));
        let same = |key: &'static str, on: &Disk, other_key: &'static str| {
            let on = on.clone();
            let disk = disk.clone();
            async move {
                disk.same_object(key.into(), &on, other_key.into(), None)
                    .await
                    .unwrap()
            }
        };
        assert!(same("real/file.txt", &other, "real/file.txt").await);
        assert!(same("real/file.txt", &disk, "alias/file.txt").await);
        assert!(same("real/file.txt", &disk, "hardlink").await);
        assert!(same("real/new.txt", &disk, "alias/new.txt").await);
        assert!(!same("real/file.txt", &disk, "real/copy.txt").await);
        assert!(!same("real/file.txt", &elsewhere, "real/file.txt").await);
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(elsewhere_root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn keys_through_a_linked_directory_share_the_files_turn_and_type() {
        let (disk, root) = disk("linked-turns");
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::os::unix::fs::symlink("real", root.join("alias")).unwrap();
        let nested = root.join("real");
        assert_eq!(
            stripe(&root, "alias/report.csv"),
            stripe(&root, "real/report.csv")
        );
        assert_eq!(
            stripe(&root, "real/report.csv"),
            stripe(&nested, "report.csv")
        );
        assert_eq!(
            type_file(&root, "alias/new/a.txt"),
            type_file(&root, "real/new/a.txt")
        );

        disk.put(
            "alias/report.csv".into(),
            b"v2".to_vec(),
            Some("text/csv".into()),
            None,
        )
        .await
        .unwrap();
        let read = disk
            .head("real/report.csv".into(), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(read.content_type.as_deref(), Some("text/csv"));
        assert!(
            disk.delete_if("alias/report.csv".into(), read.etag.unwrap(), None)
                .await
                .unwrap()
        );
        assert!(!root.join("real/report.csv").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A move's delete of its source, after a write replaced what the move read.
    async fn a_replaced_object_is_kept(disk: &Disk) {
        let read = disk
            .put("moving/q1.csv".into(), b"v1".to_vec(), None, None)
            .await
            .unwrap()
            .etag
            .unwrap();
        let replaced = disk
            .put("moving/q1.csv".into(), b"v2".to_vec(), None, None)
            .await
            .unwrap()
            .etag
            .unwrap();
        assert_ne!(read, replaced);
        assert!(
            !disk
                .delete_if("moving/q1.csv".into(), read.clone(), None)
                .await
                .unwrap()
        );
        let kept = disk
            .get("moving/q1.csv".into(), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept.bytes, b"v2");
        assert!(
            disk.delete_if("moving/q1.csv".into(), replaced, None)
                .await
                .unwrap()
        );
        assert!(
            disk.get("moving/q1.csv".into(), None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !disk
                .delete_if("moving/q1.csv".into(), read, None)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_directory_deletes_only_the_object_it_was_shown() {
        let (disk, root) = disk("delete-if");
        a_replaced_object_is_kept(&disk).await;
        std::fs::remove_dir_all(root).unwrap();
    }

    fn s3(
        name: &str,
        endpoint: Option<&str>,
        region: Option<&str>,
        mode: ConditionalDelete,
    ) -> Disk {
        let mut providers = crate::Providers::default();
        providers.s3_disk(
            name,
            crate::S3Config {
                bucket: std::env::var("MINIO_BUCKET").unwrap_or_else(|_| "laravel-wasi".into()),
                region: region.map(str::to_owned),
                endpoint: endpoint.map(str::to_owned),
                path_style: true,
                access_key: std::env::var("MINIO_ACCESS_KEY").unwrap_or_default(),
                secret_key: std::env::var("MINIO_SECRET_KEY").unwrap_or_default(),
                session_token: None,
                conditional_delete: mode,
            },
        );
        providers.disks.remove(name).unwrap()
    }

    /// The bucket `scripts/test-platform-host.sh` starts in MinIO, when it sets
    /// `LARAVEL_WASI_TEST_S3_ENDPOINT`.
    fn minio(mode: ConditionalDelete) -> Option<(Disk, Arc<S3>)> {
        let endpoint = std::env::var("LARAVEL_WASI_TEST_S3_ENDPOINT").ok()?;
        let disk = s3("minio", Some(&endpoint), None, mode);
        let Disk::S3(s3) = &disk else { return None };
        let s3 = Arc::clone(s3);
        Some((disk, s3))
    }

    #[tokio::test]
    async fn s3_deletes_only_the_object_it_was_shown() {
        let Some((disk, _)) = minio(ConditionalDelete::BestEffort) else {
            return;
        };
        a_replaced_object_is_kept(&disk).await;
    }

    /// Credentials that `scripts/test-platform-host.sh` lets write only under `uploads/`.
    #[tokio::test]
    async fn s3_credentials_kept_from_the_probe_still_delete_when_told_how() {
        let (Ok(endpoint), Ok(access_key), Ok(secret_key)) = (
            std::env::var("LARAVEL_WASI_TEST_S3_ENDPOINT"),
            std::env::var("LARAVEL_WASI_TEST_S3_UPLOADS_KEY"),
            std::env::var("LARAVEL_WASI_TEST_S3_UPLOADS_SECRET"),
        ) else {
            return;
        };
        let restricted = |mode| {
            let mut providers = crate::Providers::default();
            providers.s3_disk(
                "uploads",
                crate::S3Config {
                    bucket: std::env::var("MINIO_BUCKET").unwrap_or_else(|_| "laravel-wasi".into()),
                    endpoint: Some(endpoint.clone()),
                    path_style: true,
                    access_key: access_key.clone(),
                    secret_key: secret_key.clone(),
                    conditional_delete: mode,
                    ..crate::S3Config::default()
                },
            );
            providers.disks.remove("uploads").unwrap()
        };
        let probing = restricted(ConditionalDelete::Probe);
        let etag = probing
            .put("uploads/report.csv".into(), b"v1".to_vec(), None, None)
            .await
            .unwrap()
            .etag
            .unwrap();
        let refused = probing
            .delete_if("uploads/report.csv".into(), etag.clone(), None)
            .await;
        assert!(
            matches!(&refused, Err(Error::Other(why))
                if why.contains("conditional_delete") && why.contains("may not write")),
            "{refused:?}"
        );
        assert!(
            probing
                .head("uploads/report.csv".into(), None)
                .await
                .unwrap()
                .is_some()
        );

        let told = restricted(ConditionalDelete::Enforced);
        assert!(
            told.delete_if("uploads/report.csv".into(), etag, None)
                .await
                .unwrap()
        );
        assert!(
            told.head("uploads/report.csv".into(), None)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn an_s3_endpoint_that_ignores_if_match_refuses_conditional_deletes() {
        let Some((disk, _)) = minio(ConditionalDelete::Probe) else {
            return;
        };
        let etag = disk
            .put("refused/q1.csv".into(), b"v1".to_vec(), None, None)
            .await
            .unwrap()
            .etag
            .unwrap();
        let refused = disk.delete_if("refused/q1.csv".into(), etag, None).await;
        assert!(
            matches!(&refused, Err(Error::Other(why)) if why.contains("conditional_delete")),
            "{refused:?}"
        );
        let kept = disk.get("refused/q1.csv".into(), None).await.unwrap();
        assert_eq!(kept.unwrap().bytes, b"v1");
        disk.delete("refused/q1.csv".into(), None).await.unwrap();
    }

    #[tokio::test]
    async fn s3_folder_markers_and_host_keys_are_not_objects() {
        let Some((disk, s3)) = minio(ConditionalDelete::Probe) else {
            return;
        };
        for key in ["marked/", "marked/a.txt", ".laravel-wasi/probe/left-over"] {
            s3.client
                .put_object()
                .bucket(&s3.bucket)
                .key(key)
                .body(ByteStream::from_static(b""))
                .send()
                .await
                .unwrap();
        }
        let listed = disk.list(Some("marked/".into()), None).await.unwrap();
        let keys: Vec<_> = listed
            .iter()
            .map(|metadata| metadata.key.as_str())
            .collect();
        assert_eq!(keys, ["marked/a.txt"]);
        let everything = disk.list(None, None).await.unwrap();
        assert!(
            everything
                .iter()
                .all(|metadata| !metadata.key.starts_with(RESERVED)),
            "{everything:?}"
        );
        disk.delete("marked/a.txt".into(), None).await.unwrap();
        for key in ["marked/", ".laravel-wasi/probe/left-over"] {
            s3.client
                .delete_object()
                .bucket(&s3.bucket)
                .key(key)
                .send()
                .await
                .unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s3_probes_of_one_bucket_at_once_agree_and_leave_nothing() {
        assert_ne!(probe_key(), probe_key());
        let Some((_, s3)) = minio(ConditionalDelete::Probe) else {
            return;
        };
        let probes = (0..8).map(|_| {
            let Disk::S3(disk) = minio(ConditionalDelete::Probe).unwrap().0 else {
                unreachable!()
            };
            tokio::spawn(async move { disk.honours_if_match().await.unwrap() })
        });
        let mut found = Vec::new();
        for probe in probes.collect::<Vec<_>>() {
            found.push(probe.await.unwrap());
        }
        assert!(found.windows(2).all(|pair| pair[0] == pair[1]), "{found:?}");
        let left = s3
            .client
            .list_objects_v2()
            .bucket(&s3.bucket)
            .prefix(format!("{RESERVED}/probe/conditional-delete-"))
            .send()
            .await
            .unwrap();
        assert!(left.contents().is_empty(), "{:?}", left.contents());
    }

    #[tokio::test]
    async fn s3_disks_are_one_bucket_by_the_storage_they_reach() {
        let same = |a: &Disk, b: &Disk| {
            let (a, b) = (a.clone(), b.clone());
            async move {
                a.same_object("k".into(), &b, "k".into(), None)
                    .await
                    .unwrap()
            }
        };
        let mode = ConditionalDelete::Probe;
        let by_name = s3("a", Some("http://localhost:9000"), None, mode);
        let by_address = s3("b", Some("http://127.0.0.1:9000/"), None, mode);
        let other_port = s3("c", Some("http://127.0.0.1:9001"), None, mode);
        let explicit_port = s3("d", Some("HTTP://LOCALHOST:9000"), None, mode);
        assert!(same(&by_name, &by_address).await);
        assert!(same(&by_name, &explicit_port).await);
        assert!(!same(&by_address, &other_port).await);

        let virginia = s3("e", None, None, mode);
        let ireland = s3("f", None, Some("eu-west-1"), mode);
        let beijing = s3("g", None, Some("cn-north-1"), mode);
        assert!(same(&virginia, &ireland).await);
        assert!(!same(&virginia, &beijing).await);
        assert!(!same(&virginia, &by_name).await);
    }

    #[test]
    fn endpoints_are_compared_by_host_port_and_path() {
        let parsed = |url| Endpoint::parse(url).unwrap();
        assert_eq!(
            parsed("https://user@S3.Example.com./"),
            parsed("https://s3.example.com:443")
        );
        assert_eq!(parsed("http://[::1]:9000").host, "::1");
        assert_eq!(parsed("http://[::1]:9000").port, 9000);
        assert_eq!(parsed("http://minio/store/").path, "/store");
        assert!(Endpoint::parse("minio:9000").is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_replacements_keep_bytes_and_type_together() {
        let (disk, root) = disk("concurrent");
        let writer = |bytes: &'static [u8], content_type: &'static str| {
            let disk = disk.clone();
            tokio::spawn(async move {
                for _ in 0..100 {
                    disk.put(
                        "avatar".into(),
                        bytes.to_vec(),
                        Some(content_type.into()),
                        None,
                    )
                    .await
                    .unwrap();
                }
            })
        };
        let writers = [writer(b"png", "image/png"), writer(b"jpeg", "image/jpeg")];
        let reader = {
            let disk = disk.clone();
            tokio::spawn(async move {
                for _ in 0..200 {
                    if let Some(object) = disk.get("avatar".into(), None).await.unwrap() {
                        let expected = format!("image/{}", String::from_utf8_lossy(&object.bytes));
                        assert_eq!(object.metadata.content_type, Some(expected));
                    }
                }
            })
        };
        for task in writers.into_iter().chain([reader]) {
            task.await.unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn an_s3_change_answered_too_late_is_not_reported_as_not_landed() {
        let late = sent(
            Some(Instant::now() + std::time::Duration::from_millis(10)),
            async {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                Ok(())
            },
        );
        assert!(matches!(late.await, Err(Error::Other(_))));
        let unsent = sent(Some(Instant::now()), async { Ok(()) });
        assert!(matches!(unsent.await, Err(Error::Deadline)));
    }
}
