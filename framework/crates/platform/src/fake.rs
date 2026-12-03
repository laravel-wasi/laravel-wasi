//! In-memory fakes for every capability trait in [`crate`].
//!
//! Used by contract tests and unit tests across tracks A–F without requiring a live host,
//! Spin runtime, or Cloudflare workerd process.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

use crate::{
    Blob, BlobError, BlobMetadata, BlobObject, Clock, HttpError, HttpRequest, HttpResponse, Kv, KvError, OutboundHttp,
    Platform, Random, RandomError, Sql, SqlError, SqlQueryResult, SqlStatement, SqlValue, Variables, VariablesError,
};

// ---------------------------------------------------------------------------
// MemorySql
// ---------------------------------------------------------------------------

/// In-memory fake [`Sql`] that records executed statements and replays queued responses.
#[derive(Debug, Default)]
pub struct MemorySql {
    recorded: Mutex<Vec<SqlStatement>>,
    responses: Mutex<VecDeque<Result<SqlQueryResult, SqlError>>>,
}

impl MemorySql {
    /// Creates an empty [`MemorySql`] fake.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues a response to be returned by the next [`Sql::execute`] call.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned.
    pub fn push_response(&self, response: Result<SqlQueryResult, SqlError>) {
        self.responses.lock().expect("lock responses").push_back(response);
    }

    /// Returns a snapshot of all statements executed so far.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned.
    #[must_use]
    pub fn recorded(&self) -> Vec<SqlStatement> {
        self.recorded.lock().expect("lock recorded").clone()
    }
}

#[async_trait]
impl Sql for MemorySql {
    async fn execute(&self, statement: &str, params: &[SqlValue]) -> Result<SqlQueryResult, SqlError> {
        self.recorded.lock().expect("lock recorded").push(SqlStatement {
            sql: statement.to_owned(),
            params: params.to_vec(),
        });
        match self.responses.lock().expect("lock responses").pop_front() {
            Some(result) => result,
            None => Ok(SqlQueryResult::empty()),
        }
    }

    async fn batch(&self, statements: &[SqlStatement]) -> Result<Vec<SqlQueryResult>, SqlError> {
        let mut results = Vec::with_capacity(statements.len());
        for statement in statements {
            results.push(self.execute(&statement.sql, &statement.params).await?);
        }
        Ok(results)
    }
}

// ---------------------------------------------------------------------------
// MemoryKv
// ---------------------------------------------------------------------------

/// In-memory fake [`Kv`] store.
#[derive(Debug, Default)]
pub struct MemoryKv {
    entries: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryKv {
    /// Creates an empty [`MemoryKv`] store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl Kv for MemoryKv {
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, KvError> {
        Ok(self.entries.lock().expect("lock kv").get(key).cloned())
    }

    async fn set(&self, key: &str, value: &[u8]) -> Result<(), KvError> {
        self.entries
            .lock()
            .expect("lock kv")
            .insert(key.to_owned(), value.to_vec());
        Ok(())
    }

    async fn delete(&self, key: &str) -> Result<(), KvError> {
        self.entries.lock().expect("lock kv").remove(key);
        Ok(())
    }

    async fn keys(&self, prefix: Option<&str>) -> Result<Vec<String>, KvError> {
        Ok(self
            .entries
            .lock()
            .expect("lock kv")
            .keys()
            .filter(|key| prefix.is_none_or(|prefix| key.starts_with(prefix)))
            .cloned()
            .collect())
    }
}

// ---------------------------------------------------------------------------
// MemoryBlob
// ---------------------------------------------------------------------------

/// In-memory fake [`Blob`] object store.
#[derive(Debug, Default)]
pub struct MemoryBlob {
    objects: Mutex<BTreeMap<String, BlobObject>>,
}

impl MemoryBlob {
    /// Creates an empty [`MemoryBlob`] store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

fn etag_of(data: &[u8]) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    data.hash(&mut hasher);
    format!("mem-{:016x}", hasher.finish())
}

#[async_trait]
impl Blob for MemoryBlob {
    async fn get(&self, key: &str) -> Result<Option<BlobObject>, BlobError> {
        Ok(self.objects.lock().expect("lock blob").get(key).cloned())
    }

    async fn put(&self, key: &str, data: Vec<u8>, content_type: Option<String>) -> Result<BlobMetadata, BlobError> {
        let metadata = BlobMetadata {
            key: key.to_owned(),
            size: u64::try_from(data.len()).unwrap_or(u64::MAX),
            content_type,
            etag: Some(etag_of(&data)),
        };
        let object = BlobObject {
            metadata: metadata.clone(),
            bytes: data,
        };
        self.objects.lock().expect("lock blob").insert(key.to_owned(), object);
        Ok(metadata)
    }

    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        self.objects.lock().expect("lock blob").remove(key);
        Ok(())
    }

    async fn head(&self, key: &str) -> Result<Option<BlobMetadata>, BlobError> {
        Ok(self
            .objects
            .lock()
            .expect("lock blob")
            .get(key)
            .map(|o| o.metadata.clone()))
    }

    async fn list(&self, prefix: Option<&str>) -> Result<Vec<BlobMetadata>, BlobError> {
        Ok(self
            .objects
            .lock()
            .expect("lock blob")
            .iter()
            .filter(|(k, _)| prefix.is_none_or(|p| k.starts_with(p)))
            .map(|(_, v)| v.metadata.clone())
            .collect())
    }
}

// ---------------------------------------------------------------------------
// MemoryVariables
// ---------------------------------------------------------------------------

/// In-memory fake [`Variables`] map.
#[derive(Debug, Default)]
pub struct MemoryVariables {
    values: Mutex<BTreeMap<String, String>>,
}

impl MemoryVariables {
    /// Creates an empty [`MemoryVariables`] map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a variable binding.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned.
    pub fn set(&self, name: impl Into<String>, value: impl Into<String>) {
        self.values.lock().expect("lock vars").insert(name.into(), value.into());
    }
}

impl Variables for MemoryVariables {
    fn get(&self, name: &str) -> Result<Option<String>, VariablesError> {
        if name.is_empty() {
            return Err(VariablesError::InvalidName(name.to_owned()));
        }
        Ok(self.values.lock().expect("lock vars").get(name).cloned())
    }
}

// ---------------------------------------------------------------------------
// MemoryHttp
// ---------------------------------------------------------------------------

/// In-memory fake [`OutboundHttp`] that records requests and replays queued responses.
#[derive(Debug, Default)]
pub struct MemoryHttp {
    recorded: Mutex<Vec<HttpRequest>>,
    responses: Mutex<VecDeque<Result<HttpResponse, HttpError>>>,
}

impl MemoryHttp {
    /// Creates an empty [`MemoryHttp`] fake.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues a response for the next [`OutboundHttp::send`] call.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned.
    pub fn push_response(&self, response: Result<HttpResponse, HttpError>) {
        self.responses.lock().expect("lock http responses").push_back(response);
    }

    /// Returns all recorded outbound requests.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned.
    #[must_use]
    pub fn recorded(&self) -> Vec<HttpRequest> {
        self.recorded.lock().expect("lock http recorded").clone()
    }
}

#[async_trait]
impl OutboundHttp for MemoryHttp {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.recorded.lock().expect("lock http recorded").push(request);
        match self.responses.lock().expect("lock http responses").pop_front() {
            Some(result) => result,
            None => Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: Vec::new(),
            }),
        }
    }
}

// ---------------------------------------------------------------------------
// FixedClock
// ---------------------------------------------------------------------------

/// Deterministic [`Clock`] fake whose wall and monotonic clocks advance only when told.
#[derive(Debug)]
pub struct FixedClock {
    unix_ms: AtomicU64,
    monotonic_ms: AtomicU64,
}

impl FixedClock {
    /// Creates a [`FixedClock`] initialized to `unix_ms` (and monotonic time `0`).
    #[must_use]
    pub fn new(unix_ms: u64) -> Self {
        Self {
            unix_ms: AtomicU64::new(unix_ms),
            monotonic_ms: AtomicU64::new(0),
        }
    }

    /// Advances both the wall clock and monotonic clock by `duration`.
    pub fn advance(&self, duration: Duration) {
        let delta = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        self.unix_ms.fetch_add(delta, Ordering::SeqCst);
        self.monotonic_ms.fetch_add(delta, Ordering::SeqCst);
    }
}

impl Clock for FixedClock {
    fn now_unix_millis(&self) -> u64 {
        self.unix_ms.load(Ordering::SeqCst)
    }

    fn monotonic_millis(&self) -> u64 {
        self.monotonic_ms.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// SeededRandom
// ---------------------------------------------------------------------------

/// Deterministic pseudo-random [`Random`] fake for repeatable tests (not cryptographic).
#[derive(Debug)]
pub struct SeededRandom {
    state: Mutex<u64>,
}

impl SeededRandom {
    /// Creates a [`SeededRandom`] initialized with a non-zero seed (0 is remapped to 1).
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self {
            state: Mutex::new(if seed == 0 { 1 } else { seed }),
        }
    }

    fn next_u64(&self) -> u64 {
        // xorshift64*
        let mut state = self.state.lock().expect("lock random");
        let mut x = *state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

impl Random for SeededRandom {
    fn fill_bytes(&self, dest: &mut [u8]) -> Result<(), RandomError> {
        for chunk in dest.chunks_mut(8) {
            let bytes = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// MemoryPlatform
// ---------------------------------------------------------------------------

/// In-memory fake [`Platform`]. Databases, stores and disks exist once they are added.
#[derive(Debug)]
pub struct MemoryPlatform {
    sql: Mutex<BTreeMap<String, Arc<MemorySql>>>,
    kv: Mutex<BTreeMap<String, Arc<MemoryKv>>>,
    blob: Mutex<BTreeMap<String, Arc<MemoryBlob>>>,
    /// The platform's variables.
    pub variables: Arc<MemoryVariables>,
    /// The platform's outbound HTTP fake.
    pub http: Arc<MemoryHttp>,
    /// The platform's clock.
    pub clock: Arc<FixedClock>,
    /// The platform's random source.
    pub random: Arc<SeededRandom>,
}

impl Default for MemoryPlatform {
    fn default() -> Self {
        Self {
            sql: Mutex::default(),
            kv: Mutex::default(),
            blob: Mutex::default(),
            variables: Arc::default(),
            http: Arc::default(),
            clock: Arc::new(FixedClock::new(0)),
            random: Arc::new(SeededRandom::new(1)),
        }
    }
}

impl MemoryPlatform {
    /// Creates a platform with no databases, stores or disks.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds, or returns, the database bound as `name`.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned.
    pub fn add_sql(&self, name: &str) -> Arc<MemorySql> {
        Arc::clone(self.sql.lock().expect("lock sql").entry(name.to_owned()).or_default())
    }

    /// Adds, or returns, the key-value store labelled `label`.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned.
    pub fn add_kv(&self, label: &str) -> Arc<MemoryKv> {
        Arc::clone(self.kv.lock().expect("lock kv").entry(label.to_owned()).or_default())
    }

    /// Adds, or returns, the blob bucket behind the disk `disk`.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned.
    pub fn add_blob(&self, disk: &str) -> Arc<MemoryBlob> {
        Arc::clone(self.blob.lock().expect("lock blob").entry(disk.to_owned()).or_default())
    }
}

impl Platform for MemoryPlatform {
    fn sql(&self, name: &str) -> Result<Arc<dyn Sql>, SqlError> {
        match self.sql.lock().expect("lock sql").get(name) {
            Some(sql) => Ok(Arc::clone(sql) as Arc<dyn Sql>),
            None => Err(SqlError::NoSuchDatabase(name.to_owned())),
        }
    }

    fn kv(&self, label: &str) -> Result<Arc<dyn Kv>, KvError> {
        match self.kv.lock().expect("lock kv").get(label) {
            Some(kv) => Ok(Arc::clone(kv) as Arc<dyn Kv>),
            None => Err(KvError::NoSuchStore(label.to_owned())),
        }
    }

    fn blob(&self, disk: &str) -> Result<Arc<dyn Blob>, BlobError> {
        match self.blob.lock().expect("lock blob").get(disk) {
            Some(blob) => Ok(Arc::clone(blob) as Arc<dyn Blob>),
            None => Err(BlobError::NoSuchBucket(disk.to_owned())),
        }
    }

    fn variables(&self) -> Arc<dyn Variables> {
        Arc::clone(&self.variables) as Arc<dyn Variables>
    }

    fn http(&self) -> Arc<dyn OutboundHttp> {
        Arc::clone(&self.http) as Arc<dyn OutboundHttp>
    }

    fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock) as Arc<dyn Clock>
    }

    fn random(&self) -> Arc<dyn Random> {
        Arc::clone(&self.random) as Arc<dyn Random>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqlRow;

    #[tokio::test]
    async fn memory_sql_records_and_replays() {
        let sql = MemorySql::new();
        sql.push_response(Ok(SqlQueryResult {
            columns: vec!["id".into()],
            rows: vec![SqlRow {
                values: vec![SqlValue::Integer(1)],
            }],
            rows_affected: 0,
            last_insert_rowid: None,
        }));
        let res = sql
            .execute(
                "SELECT id FROM users WHERE email = ?",
                &[SqlValue::Text("a@b.c".into())],
            )
            .await
            .unwrap();
        assert_eq!(res.rows.len(), 1);
        assert_eq!(sql.recorded().len(), 1);

        let batch = sql
            .batch(&[
                SqlStatement {
                    sql: "INSERT INTO t VALUES (1)".into(),
                    params: vec![],
                },
                SqlStatement {
                    sql: "INSERT INTO t VALUES (2)".into(),
                    params: vec![],
                },
            ])
            .await
            .unwrap();
        assert_eq!(batch.len(), 2);
        assert_eq!(sql.recorded().len(), 3);
    }

    #[tokio::test]
    async fn memory_kv_supports_prefix_listing_and_delete() {
        let kv = MemoryKv::new();

        kv.set("app:a", b"hello").await.unwrap();
        kv.set("other:b", b"world").await.unwrap();
        assert_eq!(kv.get("app:a").await.unwrap(), Some(b"hello".to_vec()));
        assert_eq!(kv.keys(Some("app:")).await.unwrap(), vec!["app:a"]);
        assert!(kv.exists("other:b").await.unwrap());

        kv.delete("app:a").await.unwrap();
        assert_eq!(kv.get("app:a").await.unwrap(), None);
        assert!(!kv.exists("app:a").await.unwrap());
    }

    #[tokio::test]
    async fn memory_platform_hands_out_capabilities_by_name() {
        let platform = MemoryPlatform::new();
        assert_eq!(
            platform.sql("default").unwrap_err(),
            SqlError::NoSuchDatabase("default".into())
        );
        assert_eq!(
            platform.kv("default").unwrap_err(),
            KvError::NoSuchStore("default".into())
        );
        assert_eq!(
            platform.blob("uploads").unwrap_err(),
            BlobError::NoSuchBucket("uploads".into())
        );

        let kv = platform.add_kv("default");
        platform.kv("default").unwrap().set("k", b"v").await.unwrap();
        assert_eq!(kv.get("k").await.unwrap(), Some(b"v".to_vec()));

        platform.add_sql("default");
        platform.add_blob("uploads");
        assert!(platform.sql("default").is_ok());
        assert!(platform.blob("uploads").is_ok());

        platform.variables.set("APP_ENV", "testing");
        assert_eq!(platform.variables().get("APP_ENV").unwrap(), Some("testing".into()));
        platform.clock.advance(Duration::from_secs(1));
        assert_eq!(platform.clock().now_unix_millis(), 1_000);
        assert_eq!(platform.random().bytes(8).unwrap().len(), 8);
    }

    #[tokio::test]
    async fn memory_blob_round_trips() {
        let blob = MemoryBlob::new();
        let meta = blob
            .put("uploads/hi.txt", b"hi".to_vec(), Some("text/plain".into()))
            .await
            .unwrap();
        assert_eq!(meta.size, 2);
        assert_eq!(blob.head("uploads/hi.txt").await.unwrap(), Some(meta));
        let obj = blob.get("uploads/hi.txt").await.unwrap().unwrap();
        assert_eq!(obj.bytes, b"hi");
        assert_eq!(blob.list(Some("uploads/")).await.unwrap().len(), 1);
        blob.delete("uploads/hi.txt").await.unwrap();
        assert!(blob.get("uploads/hi.txt").await.unwrap().is_none());
    }

    #[test]
    fn memory_variables_validates_and_reads() {
        let vars = MemoryVariables::new();
        vars.set("APP_KEY", "base64:abc");
        assert_eq!(vars.get("APP_KEY").unwrap(), Some("base64:abc".into()));
        assert_eq!(vars.get("MISSING").unwrap(), None);
        assert_eq!(vars.get("").unwrap_err(), VariablesError::InvalidName(String::new()));
    }

    #[tokio::test]
    async fn memory_http_records_and_replays() {
        let http = MemoryHttp::new();
        http.push_response(Ok(HttpResponse {
            status: 201,
            headers: vec![("Set-Cookie".into(), "a=1".into()), ("set-cookie".into(), "b=2".into())],
            body: b"created".to_vec(),
        }));
        let res = http
            .send(HttpRequest {
                method: "POST".into(),
                url: "https://example.test/items".into(),
                headers: Vec::new(),
                body: b"{}".to_vec(),
                timeout: Some(Duration::from_secs(5)),
            })
            .await
            .unwrap();
        assert_eq!(res.status, 201);
        assert_eq!(res.header("set-cookie"), Some("a=1"));
        assert_eq!(res.headers("SET-COOKIE").collect::<Vec<_>>(), ["a=1", "b=2"]);
        assert_eq!(http.recorded().len(), 1);
    }

    #[test]
    fn fixed_clock_and_seeded_random_are_deterministic() {
        let clock = FixedClock::new(1_000);
        assert_eq!(clock.now_unix_millis(), 1_000);
        clock.advance(Duration::from_millis(250));
        assert_eq!(clock.now_unix_millis(), 1_250);
        assert_eq!(clock.monotonic_millis(), 250);

        let r1 = SeededRandom::new(42);
        let r2 = SeededRandom::new(42);
        assert_eq!(r1.bytes(32).unwrap(), r2.bytes(32).unwrap());
    }
}
