//! The adapter for Cloudflare Workers bindings.
//!
//! | Capability | Backed by |
//! |---|---|
//! | [`Sql`] | a D1 database binding |
//! | [`Kv`] | a KV namespace binding |
//! | [`Blob`] | an R2 bucket binding |
//! | [`Variables`] | the Worker's variables and secrets |
//! | [`OutboundHttp`] | `fetch` |
//! | [`Clock`], [`Random`] | `Date.now()`, `crypto.getRandomValues` |
//!
//! Bindings are JavaScript objects, which are not `Send`. Each is held in a
//! [`SendWrapper`] and each call's future in a [`SendFuture`], which is sound because an isolate
//! runs on one thread.
//!
//! # What D1 changes
//!
//! - A number comes back as JavaScript's one number type: a whole `REAL` such as `2.0` reads as
//!   [`SqlValue::Integer`], an integer beyond 2^53 reads with lost precision, and binding one is
//!   an error.
//! - Rows come back keyed by column name, so two columns of one name in a result keep only the
//!   last, and a result without rows has no column names.
//! - [`Sql::batch`] is D1's `batch`, which is a transaction. There is no interactive transaction.
//!
//! # What Workers KV changes
//!
//! A deployed KV namespace is eventually consistent: a write can take up to a minute to be read
//! elsewhere, and [`Kv::keys`] can lag behind it. Anything that must be read back at once belongs
//! in [`Sql`].

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};
use worker::send::{SendFuture, SendWrapper};
use worker::wasm_bindgen::JsValue;
use worker::{Bucket, D1Database, D1PreparedStatement, D1Result, Env, Fetch, Headers, Method, Request, RequestInit};

use crate::system::{SystemClock, SystemRandom};
use crate::{
    Blob, BlobError, BlobMetadata, BlobObject, Clock, HttpError, HttpRequest, HttpResponse, Kv, KvError, OutboundHttp,
    Platform, Random, Sql, SqlError, SqlQueryResult, SqlRow, SqlStatement, SqlValue, Variables, VariablesError,
};

/// The capabilities of a Worker, looked up by binding name in its environment.
#[derive(Clone)]
pub struct WorkersPlatform {
    env: Env,
    blobs: Arc<Mutex<HashMap<String, Arc<dyn Blob>>>>,
}

impl WorkersPlatform {
    /// The platform of the Worker whose bindings are in `env`.
    #[must_use]
    pub fn new(env: Env) -> Self {
        Self {
            env,
            blobs: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl fmt::Debug for WorkersPlatform {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("WorkersPlatform").finish_non_exhaustive()
    }
}

impl Platform for WorkersPlatform {
    fn sql(&self, name: &str) -> Result<Arc<dyn Sql>, SqlError> {
        let database = self
            .env
            .d1(name)
            .map_err(|_| SqlError::NoSuchDatabase(name.to_owned()))?;
        Ok(Arc::new(D1Sql {
            name: name.to_owned(),
            database: SendWrapper::new(database),
        }))
    }

    fn kv(&self, label: &str) -> Result<Arc<dyn Kv>, KvError> {
        let store = self.env.kv(label).map_err(|_| KvError::NoSuchStore(label.to_owned()))?;
        Ok(Arc::new(WorkersKv {
            label: label.to_owned(),
            store: SendWrapper::new(store),
        }))
    }

    fn blob(&self, disk: &str) -> Result<Arc<dyn Blob>, BlobError> {
        let mut cache = self.blobs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = cache.get(disk) {
            return Ok(Arc::clone(existing));
        }
        let bucket = self
            .env
            .bucket(disk)
            .map_err(|_| BlobError::NoSuchBucket(disk.to_owned()))?;
        let handle: Arc<dyn Blob> = Arc::new(R2Blob {
            disk: disk.to_owned(),
            bucket: SendWrapper::new(bucket),
        });
        cache.insert(disk.to_owned(), Arc::clone(&handle));
        Ok(handle)
    }

    fn variables(&self) -> Arc<dyn Variables> {
        Arc::new(WorkersVariables { env: self.env.clone() })
    }

    fn http(&self) -> Arc<dyn OutboundHttp> {
        Arc::new(FetchHttp)
    }

    fn clock(&self) -> Arc<dyn Clock> {
        Arc::new(SystemClock)
    }

    fn random(&self) -> Arc<dyn Random> {
        Arc::new(SystemRandom)
    }
}

// ---------------------------------------------------------------------------
// D1
// ---------------------------------------------------------------------------

struct D1Sql {
    name: String,
    database: SendWrapper<D1Database>,
}

impl fmt::Debug for D1Sql {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("D1Sql").field("name", &self.name).finish()
    }
}

impl D1Sql {
    fn prepare(&self, statement: &str, params: &[SqlValue]) -> Result<D1PreparedStatement, SqlError> {
        let params = params.iter().map(to_js).collect::<Result<Vec<JsValue>, _>>()?;
        self.database.prepare(statement).bind(&params).map_err(query_error)
    }
}

#[async_trait]
impl Sql for D1Sql {
    async fn execute(&self, statement: &str, params: &[SqlValue]) -> Result<SqlQueryResult, SqlError> {
        SendFuture::new(async {
            let result = self.prepare(statement, params)?.all().await.map_err(query_error)?;
            from_d1(&result)
        })
        .await
    }

    async fn batch(&self, statements: &[SqlStatement]) -> Result<Vec<SqlQueryResult>, SqlError> {
        SendFuture::new(async {
            let prepared = statements
                .iter()
                .map(|statement| self.prepare(&statement.sql, &statement.params))
                .collect::<Result<Vec<_>, _>>()?;
            let results = self.database.batch(prepared).await.map_err(query_error)?;
            results.iter().map(from_d1).collect()
        })
        .await
    }
}

/// The largest magnitude at which every whole `f64` is still an exact integer.
const EXACT: i64 = 1 << 53;

fn to_js(value: &SqlValue) -> Result<JsValue, SqlError> {
    Ok(match value {
        SqlValue::Null => JsValue::NULL,
        // D1 binds a number, and refuses a `BigInt`, so a larger integer would be stored changed.
        SqlValue::Integer(integer) if integer.unsigned_abs() > EXACT.unsigned_abs() => {
            return Err(SqlError::Query(format!(
                "D1 can't bind the integer {integer}: it is beyond 2^53"
            )));
        }
        #[allow(clippy::cast_precision_loss)]
        SqlValue::Integer(integer) => JsValue::from_f64(*integer as f64),
        SqlValue::Real(real) => JsValue::from_f64(*real),
        SqlValue::Text(text) => JsValue::from_str(text),
        SqlValue::Blob(bytes) => js_sys::Uint8Array::from(bytes.as_slice()).into(),
    })
}

fn from_d1(result: &D1Result) -> Result<SqlQueryResult, SqlError> {
    if let Some(error) = result.error() {
        return Err(SqlError::Query(error));
    }
    let rows: Vec<Row> = result.results().map_err(query_error)?;
    let meta = result.meta().map_err(query_error)?;
    Ok(SqlQueryResult {
        columns: rows.first().map(|row| row.columns.clone()).unwrap_or_default(),
        rows: rows.into_iter().map(|row| SqlRow { values: row.values }).collect(),
        rows_affected: meta
            .as_ref()
            .and_then(|meta| meta.changes)
            .map_or(0, |changes| changes as u64),
        last_insert_rowid: meta.and_then(|meta| meta.last_row_id),
    })
}

#[allow(clippy::needless_pass_by_value)]
fn query_error(error: worker::Error) -> SqlError {
    SqlError::Query(error.to_string())
}

/// One row as D1 returns it: an object whose keys are the column names, in column order.
struct Row {
    columns: Vec<String>,
    values: Vec<SqlValue>,
}

impl<'de> Deserialize<'de> for Row {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RowVisitor;

        impl<'de> Visitor<'de> for RowVisitor {
            type Value = Row;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a row object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Row, A::Error> {
                let mut row = Row {
                    columns: Vec::new(),
                    values: Vec::new(),
                };
                while let Some((column, Cell(value))) = map.next_entry::<String, Cell>()? {
                    row.columns.push(column);
                    row.values.push(value);
                }
                Ok(row)
            }
        }

        deserializer.deserialize_map(RowVisitor)
    }
}

/// One value of a row: `null`, a number, a string, or the byte array of a `BLOB`.
struct Cell(SqlValue);

impl<'de> Deserialize<'de> for Cell {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CellVisitor;

        impl<'de> Visitor<'de> for CellVisitor {
            type Value = Cell;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("null, a number, a string or bytes")
            }

            fn visit_unit<E>(self) -> Result<Cell, E> {
                Ok(Cell(SqlValue::Null))
            }

            fn visit_none<E>(self) -> Result<Cell, E> {
                Ok(Cell(SqlValue::Null))
            }

            fn visit_bool<E>(self, value: bool) -> Result<Cell, E> {
                Ok(Cell(SqlValue::Integer(i64::from(value))))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Cell, E> {
                Ok(Cell(SqlValue::Integer(value)))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Cell, E> {
                #[allow(clippy::cast_precision_loss)]
                Ok(Cell(
                    i64::try_from(value).map_or(SqlValue::Real(value as f64), SqlValue::Integer),
                ))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Cell, E> {
                #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
                Ok(Cell(if value.fract() == 0.0 && value.abs() <= EXACT as f64 {
                    SqlValue::Integer(value as i64)
                } else {
                    SqlValue::Real(value)
                }))
            }

            fn visit_str<E>(self, value: &str) -> Result<Cell, E> {
                Ok(Cell(SqlValue::Text(value.to_owned())))
            }

            fn visit_string<E>(self, value: String) -> Result<Cell, E> {
                Ok(Cell(SqlValue::Text(value)))
            }

            fn visit_bytes<E>(self, value: &[u8]) -> Result<Cell, E> {
                Ok(Cell(SqlValue::Blob(value.to_vec())))
            }

            fn visit_byte_buf<E>(self, value: Vec<u8>) -> Result<Cell, E> {
                Ok(Cell(SqlValue::Blob(value)))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Cell, A::Error> {
                let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(byte) = seq.next_element::<u8>()? {
                    bytes.push(byte);
                }
                Ok(Cell(SqlValue::Blob(bytes)))
            }
        }

        deserializer.deserialize_any(CellVisitor)
    }
}

// ---------------------------------------------------------------------------
// KV
// ---------------------------------------------------------------------------

struct WorkersKv {
    label: String,
    store: SendWrapper<worker::kv::KvStore>,
}

impl fmt::Debug for WorkersKv {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("WorkersKv").field("label", &self.label).finish()
    }
}

#[allow(clippy::needless_pass_by_value)]
fn kv_error(error: worker::kv::KvError) -> KvError {
    KvError::Other(error.to_string())
}

#[async_trait]
impl Kv for WorkersKv {
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, KvError> {
        SendFuture::new(async { self.store.get(key).bytes().await.map_err(kv_error) }).await
    }

    async fn set(&self, key: &str, value: &[u8]) -> Result<(), KvError> {
        SendFuture::new(async {
            self.store
                .put_bytes(key, value)
                .map_err(kv_error)?
                .execute()
                .await
                .map_err(kv_error)
        })
        .await
    }

    async fn delete(&self, key: &str) -> Result<(), KvError> {
        SendFuture::new(async { self.store.delete(key).await.map_err(kv_error) }).await
    }

    async fn keys(&self, prefix: Option<&str>) -> Result<Vec<String>, KvError> {
        SendFuture::new(async {
            let mut keys = Vec::new();
            let mut cursor = None;
            loop {
                let mut list = self.store.list();
                if let Some(prefix) = prefix {
                    list = list.prefix(prefix.to_owned());
                }
                if let Some(cursor) = cursor.take() {
                    list = list.cursor(cursor);
                }
                let page = list.execute().await.map_err(kv_error)?;
                keys.extend(page.keys.into_iter().map(|key| key.name));
                match page.cursor {
                    Some(next) if !page.list_complete => cursor = Some(next),
                    _ => break,
                }
            }
            keys.sort_unstable();
            Ok(keys)
        })
        .await
    }
}

// ---------------------------------------------------------------------------
// R2
// ---------------------------------------------------------------------------

struct R2Blob {
    disk: String,
    bucket: SendWrapper<Bucket>,
}

impl fmt::Debug for R2Blob {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("R2Blob").field("disk", &self.disk).finish()
    }
}

#[allow(clippy::needless_pass_by_value)]
fn blob_error(error: worker::Error) -> BlobError {
    BlobError::Io(error.to_string())
}

fn metadata(object: &worker::Object) -> BlobMetadata {
    BlobMetadata {
        key: object.key(),
        size: object.size(),
        content_type: object.http_metadata().content_type,
        etag: Some(object.etag()),
    }
}

#[async_trait]
impl Blob for R2Blob {
    async fn get(&self, key: &str) -> Result<Option<BlobObject>, BlobError> {
        SendFuture::new(async {
            let Some(object) = self.bucket.get(key).execute().await.map_err(blob_error)? else {
                return Ok(None);
            };
            let metadata = metadata(&object);
            let bytes = match object.body() {
                Some(body) => body.bytes().await.map_err(blob_error)?,
                None => Vec::new(),
            };
            Ok(Some(BlobObject { metadata, bytes }))
        })
        .await
    }

    async fn put(&self, key: &str, data: Vec<u8>, content_type: Option<String>) -> Result<BlobMetadata, BlobError> {
        SendFuture::new(async {
            let size = data.len() as u64;
            let stored = self
                .bucket
                .put(key, data)
                .http_metadata(worker::HttpMetadata {
                    content_type: content_type.clone(),
                    ..worker::HttpMetadata::default()
                })
                .execute()
                .await
                .map_err(blob_error)?;
            Ok(stored.as_ref().map_or_else(
                || BlobMetadata {
                    key: key.to_owned(),
                    size,
                    content_type,
                    etag: None,
                },
                metadata,
            ))
        })
        .await
    }

    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        SendFuture::new(async { self.bucket.delete(key).await.map_err(blob_error) }).await
    }

    async fn head(&self, key: &str) -> Result<Option<BlobMetadata>, BlobError> {
        SendFuture::new(async {
            let object = self.bucket.head(key).await.map_err(blob_error)?;
            Ok(object.as_ref().map(metadata))
        })
        .await
    }

    async fn list(&self, prefix: Option<&str>) -> Result<Vec<BlobMetadata>, BlobError> {
        SendFuture::new(async {
            let mut found = Vec::new();
            let mut cursor = None;
            loop {
                let mut list = self.bucket.list().include(vec![worker::Include::HttpMetadata]);
                if let Some(prefix) = prefix {
                    list = list.prefix(prefix);
                }
                if let Some(cursor) = cursor.take() {
                    list = list.cursor(cursor);
                }
                let page = list.execute().await.map_err(blob_error)?;
                found.extend(page.objects().iter().map(metadata));
                match page.cursor() {
                    Some(next) if page.truncated() => cursor = Some(next),
                    _ => break,
                }
            }
            found.sort_unstable_by(|left: &BlobMetadata, right| left.key.cmp(&right.key));
            Ok(found)
        })
        .await
    }
}

// ---------------------------------------------------------------------------
// Variables
// ---------------------------------------------------------------------------

struct WorkersVariables {
    env: Env,
}

impl fmt::Debug for WorkersVariables {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("WorkersVariables").finish_non_exhaustive()
    }
}

impl Variables for WorkersVariables {
    fn get(&self, name: &str) -> Result<Option<String>, VariablesError> {
        // A variable and a secret are both a string property of the environment.
        Ok(self.env.var(name).ok().map(|value| value.to_string()))
    }
}

// ---------------------------------------------------------------------------
// fetch
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct FetchHttp;

#[async_trait]
impl OutboundHttp for FetchHttp {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let timeout = request.timeout;
        let exchange = SendFuture::new(fetch(request));
        match timeout {
            Some(limit) => laravel_rt::timeout(limit, exchange)
                .await
                .map_err(|_| HttpError::Timeout)?,
            None => exchange.await,
        }
    }
}

async fn fetch(request: HttpRequest) -> Result<HttpResponse, HttpError> {
    let invalid = |error: worker::Error| HttpError::InvalidRequest(error.to_string());
    let transport = |error: worker::Error| HttpError::Transport(error.to_string());

    let headers = Headers::new();
    for (name, value) in &request.headers {
        headers.append(name, value).map_err(invalid)?;
    }
    let mut init = RequestInit::new();
    // `Method::from` reads a name it doesn't know as `GET`.
    let method = Method::from(request.method.clone());
    if !method.as_ref().eq_ignore_ascii_case(&request.method) {
        return Err(HttpError::InvalidRequest(format!(
            "fetch can't send the method `{}`",
            request.method
        )));
    }
    init.with_method(method)
        .with_headers(headers)
        .with_body((!request.body.is_empty()).then(|| js_sys::Uint8Array::from(request.body.as_slice()).into()));

    let outgoing = Request::new_with_init(&request.url, &init).map_err(invalid)?;
    let mut response = Fetch::Request(outgoing).send().await.map_err(transport)?;
    Ok(HttpResponse {
        status: response.status_code(),
        headers: response.headers().entries().collect(),
        body: response.bytes().await.map_err(transport)?,
    })
}
