//! Local Control API HTTP client with `runtime.json` discovery and strict `no_proxy()` isolation.

use std::fmt;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use firefly_core::config::RuntimeInfo;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_TYPE};
use reqwest::{Client, Method, Response, StatusCode};
use serde_json::Value;
use url::Url;

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Marker error indicating that the Firefly daemon is not running or not reachable.
///
/// Commands with offline fallbacks (`sdk`, `plugin validate`) inspect this error to decide
/// whether to fall back to in-process execution.
#[derive(Debug)]
pub struct DaemonUnavailableError(pub String);

impl fmt::Display for DaemonUnavailableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DaemonUnavailableError {}

/// Structured error returned by Firefly's Control API (`{"error": {"code", "message", "details?"}}`).
#[derive(Debug)]
pub struct ApiResponseError {
    pub status: u16,
    pub code: Option<String>,
    pub message: String,
    pub details: Option<Value>,
}

impl fmt::Display for ApiResponseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(code) = &self.code {
            write!(f, "[{code}] {} (HTTP {})", self.message, self.status)
        } else {
            write!(f, "{} (HTTP {})", self.message, self.status)
        }
    }
}

impl std::error::Error for ApiResponseError {}

/// Returns `true` when `err` indicates that the Firefly daemon is stopped or unreachable.
pub fn is_daemon_unavailable(err: &anyhow::Error) -> bool {
    err.downcast_ref::<DaemonUnavailableError>().is_some()
}

/// Percent-encodes a single URL path segment (RFC 3986 unreserved characters preserved,
/// while encoding dot segments `.` and `..` so URL normalization cannot traverse upward).
pub fn encode_path_segment(segment: &str) -> String {
    if segment == "." {
        return "%2E".to_string();
    }
    if segment == ".." {
        return "%2E%2E".to_string();
    }
    let mut out = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        let is_unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            out.push(*byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

/// Resolves a path to an absolute, display-friendly path without Windows `\\?\` verbatim prefixes.
pub fn normalize_display_path(path: &std::path::Path) -> std::path::PathBuf {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    });
    strip_windows_verbatim_prefix(&abs)
}

#[cfg(windows)]
fn strip_windows_verbatim_prefix(path: &std::path::Path) -> std::path::PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        return std::path::PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        return std::path::PathBuf::from(stripped);
    }
    path.to_path_buf()
}

#[cfg(not(windows))]
fn strip_windows_verbatim_prefix(path: &std::path::Path) -> std::path::PathBuf {
    path.to_path_buf()
}

/// Authenticated HTTP client targeting Firefly's local Control API (`127.0.0.1`).
#[derive(Clone)]
pub struct ControlClient {
    base_url: String,
    token: String,
    http: Client,
    stream_http: Client,
}

impl ControlClient {
    /// Discovers the running Firefly daemon from `<data_dir>/runtime.json` and builds a
    /// `no_proxy()` HTTP client.
    pub fn from_data_dir(data_dir: &Path) -> Result<Self> {
        let runtime_path = RuntimeInfo::path_in_dir(data_dir);
        if !runtime_path.exists() {
            return Err(anyhow::Error::new(DaemonUnavailableError(format!(
                "Firefly daemon is not running (no runtime.json in {}). Start Firefly app or run 'firefly serve'.",
                data_dir.display()
            ))));
        }

        let info = match RuntimeInfo::read_from_dir(data_dir) {
            Ok(info) => info,
            Err(err) => {
                if err
                    .chain()
                    .any(|cause| cause.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == ErrorKind::NotFound))
                {
                    return Err(anyhow::Error::new(DaemonUnavailableError(format!(
                        "Firefly daemon is not running (no runtime.json in {}). Start Firefly app or run 'firefly serve'.",
                        data_dir.display()
                    ))));
                }
                return Err(err);
            }
        };

        let http = Client::builder()
            .no_proxy()
            .timeout(DEFAULT_REQUEST_TIMEOUT)
            .build()
            .context("failed to build Control API HTTP client")?;

        let stream_http = Client::builder()
            .no_proxy()
            .build()
            .context("failed to build Control API streaming HTTP client")?;

        Ok(Self {
            base_url: format!("http://127.0.0.1:{}", info.control_port),
            token: info.token,
            http,
            stream_http,
        })
    }

    fn build_url(&self, path: &str, query: &[(String, String)]) -> Result<Url> {
        let trimmed = path.trim_start_matches('/');
        let full = format!("{}/{trimmed}", self.base_url);
        let mut url = Url::parse(&full).with_context(|| format!("invalid Control API URL {full}"))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        Ok(url)
    }

    fn map_send_error(&self, err: reqwest::Error) -> anyhow::Error {
        if err.is_connect() {
            anyhow::Error::new(DaemonUnavailableError(format!(
                "Firefly daemon is not running or unreachable at {} (connection refused). Start Firefly app or run 'firefly serve'.",
                self.base_url
            )))
        } else {
            anyhow!("Control API request failed: {err}")
        }
    }

    async fn ensure_success(resp: Response) -> Result<Response> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }

        let body_text = resp.text().await.unwrap_or_default();
        if let Ok(json_val) = serde_json::from_str::<Value>(&body_text)
            && let Some(err_obj) = json_val.get("error").and_then(Value::as_object)
        {
            let code = err_obj
                .get("code")
                .and_then(Value::as_str)
                .map(str::to_string);
            let message = err_obj
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| default_status_message(status));
            let details = err_obj.get("details").cloned();
            return Err(anyhow::Error::new(ApiResponseError {
                status: status.as_u16(),
                code,
                message,
                details,
            }));
        }

        let message = if body_text.trim().is_empty() {
            default_status_message(status)
        } else {
            body_text.trim().to_string()
        };
        Err(anyhow::Error::new(ApiResponseError {
            status: status.as_u16(),
            code: None,
            message,
            details: None,
        }))
    }

    async fn send_json_request(
        &self,
        method: Method,
        path: &str,
        query: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<Value> {
        let url = self.build_url(path, query)?;
        let mut req = self
            .http
            .request(method, url)
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .header(ACCEPT, "application/json");
        if let Some(payload) = body {
            req = req.json(payload);
        }

        let resp = req.send().await.map_err(|e| self.map_send_error(e))?;
        let resp = Self::ensure_success(resp).await?;
        let text = resp
            .text()
            .await
            .context("failed to read Control API JSON response body")?;
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text)
            .with_context(|| format!("failed to parse Control API JSON response from {path}"))
    }

    pub async fn get_json(&self, path: &str) -> Result<Value> {
        self.send_json_request(Method::GET, path, &[], None).await
    }

    pub async fn get_json_query(&self, path: &str, query: &[(String, String)]) -> Result<Value> {
        self.send_json_request(Method::GET, path, query, None).await
    }

    pub async fn get_text(&self, path: &str) -> Result<String> {
        let url = self.build_url(path, &[])?;
        let resp = self
            .http
            .get(url)
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .header(ACCEPT, "text/plain")
            .send()
            .await
            .map_err(|e| self.map_send_error(e))?;
        let resp = Self::ensure_success(resp).await?;
        resp.text()
            .await
            .context("failed to read Control API text response")
    }

    pub async fn get_bytes(&self, path: &str) -> Result<(Option<String>, Vec<u8>)> {
        let url = self.build_url(path, &[])?;
        let resp = self
            .http
            .get(url)
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .send()
            .await
            .map_err(|e| self.map_send_error(e))?;
        let resp = Self::ensure_success(resp).await?;
        let filename = resp
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_disposition_filename);
        let bytes = resp
            .bytes()
            .await
            .context("failed to read Control API binary response")?
            .to_vec();
        Ok((filename, bytes))
    }

    pub async fn post_json(&self, path: &str, body: &Value) -> Result<Value> {
        self.send_json_request(Method::POST, path, &[], Some(body))
            .await
    }

    pub async fn post_empty(&self, path: &str) -> Result<Value> {
        self.send_json_request(Method::POST, path, &[], None).await
    }

    pub async fn put_json(&self, path: &str, body: &Value) -> Result<Value> {
        self.send_json_request(Method::PUT, path, &[], Some(body))
            .await
    }

    pub async fn delete_json(&self, path: &str) -> Result<Value> {
        self.send_json_request(Method::DELETE, path, &[], None)
            .await
    }

    pub async fn post_zip_bytes(
        &self,
        path: &str,
        query: &[(String, String)],
        zip_bytes: Vec<u8>,
    ) -> Result<Value> {
        let url = self.build_url(path, query)?;
        let resp = self
            .http
            .post(url)
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .header(CONTENT_TYPE, "application/zip")
            .header(ACCEPT, "application/json")
            .body(zip_bytes)
            .send()
            .await
            .map_err(|e| self.map_send_error(e))?;
        let resp = Self::ensure_success(resp).await?;
        let text = resp
            .text()
            .await
            .context("failed to read Control API response for ZIP install")?;
        serde_json::from_str(&text)
            .context("failed to parse Control API JSON response for ZIP install")
    }

    pub async fn open_sse_stream(&self, path: &str) -> Result<Response> {
        let url = self.build_url(path, &[])?;
        let resp = self
            .stream_http
            .get(url)
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .header(ACCEPT, "text/event-stream")
            .send()
            .await
            .map_err(|e| self.map_send_error(e))?;
        Self::ensure_success(resp).await
    }
}

fn default_status_message(status: StatusCode) -> String {
    status
        .canonical_reason()
        .map(str::to_string)
        .unwrap_or_else(|| format!("HTTP {}", status.as_u16()))
}

fn parse_content_disposition_filename(header: &str) -> Option<String> {
    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some(rest) = trimmed
            .strip_prefix("filename=")
            .or_else(|| trimmed.strip_prefix("FILENAME="))
        {
            let unquoted = rest.trim().trim_matches('"').trim();
            if !unquoted.is_empty() {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}
