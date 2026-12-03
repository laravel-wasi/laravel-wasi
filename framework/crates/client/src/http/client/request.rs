use bytes::Bytes;
use http::Method;
use http::header::{self, HeaderMap};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use url::Url;

/// A request as it was sent, with its final URL, headers, body, and files.
///
/// Fakes receive it, and they record it for assertions.
#[derive(Debug, Clone)]
pub struct Request {
    pub(super) method: Method,
    pub(super) url: Url,
    pub(super) headers: HeaderMap,
    pub(super) body: SentBody,
}

#[derive(Debug, Clone)]
pub(super) enum SentBody {
    Bytes(Bytes),
    Multipart {
        fields: Vec<(String, String)>,
        files: Vec<SentFile>,
    },
}

impl Request {
    /// The request's method.
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// The full URL, with the base URL, placeholders, and query parameters applied.
    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    /// A header's value, if the request sent the header and its value is text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// Whether the request sent the header with exactly this value.
    pub fn has_header(&self, name: &str, value: &str) -> bool {
        self.headers.get_all(name).iter().any(|sent| sent == value)
    }

    /// Every header the request sent, including the client's `User-Agent`.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The raw body.
    ///
    /// The body is empty when the request had none, and for a multipart form. A multipart form's
    /// fields are in [`data`](Self::data), and its files are in [`files`](Self::files).
    pub fn body(&self) -> &[u8] {
        match &self.body {
            SentBody::Bytes(body) => body,
            SentBody::Multipart { .. } => &[],
        }
    }

    /// The body decoded as JSON.
    ///
    /// # Errors
    ///
    /// Fails when the body isn't JSON of this type.
    pub fn json<T: DeserializeOwned>(&self) -> serde_json::Result<T> {
        serde_json::from_slice(self.body())
    }

    /// The data of a JSON or form body, including a multipart form's text fields, for quick
    /// checks in assertions.
    ///
    /// Returns `Value::Null` when the request has no body, or when the body isn't JSON or a
    /// form. A form's fields come back as strings.
    ///
    /// ```
    /// # fn check(request: &laravel::http::client::Request) -> bool {
    /// request.data()["name"] == "Taylor"
    /// # }
    /// ```
    pub fn data(&self) -> Value {
        let fields: Vec<(String, String)> = match &self.body {
            SentBody::Multipart { fields, .. } => fields.clone(),
            SentBody::Bytes(body) if self.is_form() => serde_urlencoded::from_bytes(body).unwrap_or_default(),
            SentBody::Bytes(body) => return serde_json::from_slice(body).unwrap_or(Value::Null),
        };
        let fields: Map<String, Value> = fields
            .into_iter()
            .map(|(name, value)| (name, Value::String(value)))
            .collect();

        Value::Object(fields)
    }

    /// The files attached to a multipart form, in the order they were attached.
    pub fn files(&self) -> &[SentFile] {
        match &self.body {
            SentBody::Bytes(_) => &[],
            SentBody::Multipart { files, .. } => files,
        }
    }

    /// Whether the request attached a file with this file name under this field name.
    pub fn has_file(&self, name: &str, file_name: &str) -> bool {
        self.files()
            .iter()
            .any(|file| file.name == name && file.file_name == file_name)
    }

    fn is_form(&self) -> bool {
        self.header(header::CONTENT_TYPE.as_str())
            .is_some_and(|content_type| content_type.starts_with("application/x-www-form-urlencoded"))
    }
}

/// A file attached to a sent request, with its contents, for assertions.
#[derive(Debug, Clone)]
pub struct SentFile {
    pub(super) name: String,
    pub(super) file_name: String,
    pub(super) content_type: String,
    pub(super) contents: Bytes,
}

impl SentFile {
    /// The name of the form field the file was attached under.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The file name that the request sent with the file.
    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    /// The file's content type: the type that was set, or a type guessed from the file name.
    pub fn content_type(&self) -> &str {
        &self.content_type
    }

    /// The file's contents.
    pub fn contents(&self) -> &[u8] {
        &self.contents
    }
}
