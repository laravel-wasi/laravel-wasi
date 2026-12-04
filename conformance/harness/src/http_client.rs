use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;

#[derive(Clone, Debug)]
pub struct HttpClient {
    base_url: String,
    client: Client<HttpConnector, Full<Bytes>>,
}

#[derive(Debug)]
pub struct HttpResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl HttpResponse {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Result<serde_json::Value, String> {
        serde_json::from_slice(&self.body)
            .map_err(|e| format!("invalid JSON body ({e}): {}", self.text()))
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// Collect `name=value` pairs from all `Set-Cookie` headers for forwarding in a `Cookie` header.
    pub fn cookie_header(&self) -> Option<String> {
        let pairs: Vec<String> = self
            .headers
            .get_all(http::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|s| s.split(';').next())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }
}

impl HttpClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let client = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            client,
        }
    }

    pub async fn send(
        &self,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<Bytes>,
    ) -> Result<HttpResponse, String> {
        let uri = format!("{}{}", self.base_url, path);
        let mut req = Request::builder().method(method).uri(&uri);
        for (k, v) in headers {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| format!("invalid header name {k}: {e}"))?;
            let value = HeaderValue::from_str(v)
                .map_err(|e| format!("invalid header value for {k}: {e}"))?;
            req = req.header(name, value);
        }
        let body = Full::new(body.unwrap_or_default());
        let request = req
            .body(body)
            .map_err(|e| format!("failed to build request for {uri}: {e}"))?;

        let response = self
            .client
            .request(request)
            .await
            .map_err(|e| format!("request to {uri} failed: {e}"))?;

        let status = response.status();
        let headers = response.headers().clone();
        let body = response
            .into_body()
            .collect()
            .await
            .map_err(|e| format!("failed to read body from {uri}: {e}"))?
            .to_bytes();

        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }

    pub async fn get(&self, path: &str) -> Result<HttpResponse, String> {
        self.send(Method::GET, path, &[], None).await
    }

    pub async fn get_with_headers(
        &self,
        path: &str,
        headers: &[(&str, &str)],
    ) -> Result<HttpResponse, String> {
        self.send(Method::GET, path, headers, None).await
    }

    pub async fn post_json(
        &self,
        path: &str,
        payload: &serde_json::Value,
    ) -> Result<HttpResponse, String> {
        let bytes = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
        self.send(
            Method::POST,
            path,
            &[
                ("content-type", "application/json"),
                ("accept", "application/json"),
            ],
            Some(Bytes::from(bytes)),
        )
        .await
    }
}
