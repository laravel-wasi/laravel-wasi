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
    Random, RandomError, Sql, SqlError, SqlQueryResult, SqlStatement, SqlValue, Variables, VariablesError,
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
}

// ---------------------------------------------------------------------------
// MemoryKv
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct KvEntry {
    value: Vec<u8>,
    expires_at_ms: Option<u64>,
}

/// In-memory fake [`Kv`] with optional TTL support driven by a [`Clock`].
#[derive(Debug)]
pub struct MemoryKv {
    entries: Mutex<BTreeMap<String, KvEntry>>,
    clock: Arc<dyn Clock>,
}

impl Default for MemoryKv {
    fn default() -> Self {
        Self::new(Arc::new(FixedClock::new(0)))
    }
}

impl MemoryKv {
    /// Creates a new [`MemoryKv`] backed by the provided [`Clock`] for TTL checks.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
            clock,
        }
    }

    fn is_expired(&self, entry: &KvEntry) -> bool {
        entry
            .expires_at_ms
            .is_some_and(|exp| self.clock.monotonic_millis() >= exp)
    }
}

#[async_trait]
impl Kv for MemoryKv {
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, KvError> {
        let mut entries = self.entries.lock().expect("lock kv");
        if let Some(entry) = entries.get(key) {
            if self.is_expired(entry) {
                entries.remove(key);
                return Ok(None);
            }
            return Ok(Some(entry.value.clone()));
        }
        Ok(None)
    }

    async fn set(&self, key: &str, value: &[u8], ttl: Option<Duration>) -> Result<(), KvError> {
        let expires_at_ms = ttl.map(|d| {
            let add = u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
            self.clock.monotonic_millis().saturating_add(add)
        });
        self.entries.lock().expect("lock kv").insert(
            key.to_owned(),
            KvEntry {
                value: value.to_vec(),
                expires_at_ms,
            },
        );
        Ok(())
    }

    async fn delete(&self, key: &str) -> Result<(), KvError> {
        self.entries.lock().expect("lock kv").remove(key);
        Ok(())
    }

    async fn keys(&self, prefix: Option<&str>) -> Result<Vec<String>, KvError> {
        let mut entries = self.entries.lock().expect("lock kv");
        let now = self.clock.monotonic_millis();
        entries.retain(|_, v| v.expires_at_ms.is_none_or(|exp| now < exp));
        Ok(entries
            .keys()
            .filter(|k| prefix.is_none_or(|p| k.starts_with(p)))
            .cloned()
            .collect())
    }

    async fn increment(&self, key: &str, delta: i64) -> Result<i64, KvError> {
        let mut entries = self.entries.lock().expect("lock kv");
        let current = match entries.get(key) {
            Some(entry) if !self.is_expired(entry) => {
                let text = std::str::from_utf8(&entry.value).map_err(|_| KvError::NotAnInteger(key.to_owned()))?;
                text.parse::<i64>()
                    .map_err(|_| KvError::NotAnInteger(key.to_owned()))?
            }
            _ => 0,
        };
        let next = current.saturating_add(delta);
        entries.insert(
            key.to_owned(),
            KvEntry {
                value: next.to_string().into_bytes(),
                expires_at_ms: None,
            },
        );
        Ok(next)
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
            etag: Some(format!("mem-{}", data.len())),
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
        self.values
            .lock()
            .expect("lock vars")
            .insert(name.into(), value.into());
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
                headers: BTreeMap::new(),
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
    state: AtomicU64,
}

impl SeededRandom {
    /// Creates a [`SeededRandom`] initialized with a non-zero seed (0 is remapped to 1).
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self {
            state: AtomicU64::new(if seed == 0 { 1 } else { seed }),
        }
    }

    fn next_u64(&self) -> u64 {
        let mut x = self.state.load(Ordering::SeqCst);
        // xorshift64*
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state.store(x, Ordering::SeqCst);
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
            .execute("SELECT id FROM users WHERE email = ?", &[SqlValue::Text("a@b.c".into())])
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
    async fn memory_kv_supports_ttl_prefix_and_increment() {
        let clock = Arc::new(FixedClock::new(1_700_000_000_000));
        let kv = MemoryKv::new(clock.clone());

        kv.set("app:a", b"hello", Some(Duration::from_secs(10))).await.unwrap();
        kv.set("other:b", b"world", None).await.unwrap();
        assert_eq!(kv.get("app:a").await.unwrap(), Some(b"hello".to_vec()));
        assert_eq!(kv.keys(Some("app:")).await.unwrap(), vec!["app:a"]);

        clock.advance(Duration::from_secs(11));
        assert_eq!(kv.get("app:a").await.unwrap(), None);
        assert!(!kv.exists("app:a").await.unwrap());

        assert_eq!(kv.increment("hits", 1).await.unwrap(), 1);
        assert_eq!(kv.increment("hits", 4).await.unwrap(), 5);
        assert_eq!(kv.increment("hits", -2).await.unwrap(), 3);
        kv.delete("hits").await.unwrap();
        assert_eq!(kv.get("hits").await.unwrap(), None);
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
            headers: BTreeMap::new(),
            body: b"created".to_vec(),
        }));
        let res = http
            .send(HttpRequest {
                method: "POST".into(),
                url: "https://example.test/items".into(),
                headers: BTreeMap::new(),
                body: b"{}".to_vec(),
                timeout: Some(Duration::from_secs(5)),
            })
            .await
            .unwrap();
        assert_eq!(res.status, 201);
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
