//! Protocol classification, multi-site route resolution, and protocol-aware SSE heartbeat framing.

use std::fmt;

use serde::{Deserialize, Serialize};

const HEALTH_PATH: &str = "/__firefly/health";
const PING_EVENT_FRAME: &[u8] = b"event: ping\ndata: {\"type\":\"ping\"}\n\n";
const PING_COMMENT_FRAME: &[u8] = b": ping\n\n";

/// Supported AI API protocol families detected from upstream request paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    OpenAi,
    Anthropic,
    Gemini,
    Unknown,
}

impl Protocol {
    /// Returns the canonical lowercase protocol identifier.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Resolved target for an incoming proxy HTTP request path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteTarget {
    /// Lightweight local proxy health probe (`/__firefly/health`).
    Health,
    /// Explicit site route (`/s/<site_id>[/<upstream_path>]`).
    Site {
        site_id: String,
        upstream_path: String,
    },
    /// Fallback route forwarded to the currently active default site.
    DefaultSite { upstream_path: String },
}

fn normalize_leading_slash(path: &str) -> String {
    if path.is_empty() {
        "/".to_string()
    } else if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

fn is_valid_site_id(site_id: &str) -> bool {
    if site_id.is_empty() || site_id == "." || site_id.contains("..") {
        return false;
    }
    if site_id.contains('\\') || site_id.contains('\0') {
        return false;
    }
    let lower = site_id.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
        return false;
    }
    true
}

/// Resolves an incoming proxy path into a health probe, explicit site route, or default site route.
pub fn resolve_route(path: &str) -> RouteTarget {
    let normalized = normalize_leading_slash(path);

    if normalized == HEALTH_PATH {
        return RouteTarget::Health;
    }

    if let Some(after_prefix) = normalized.strip_prefix("/s/") {
        let (site_id, rest) = match after_prefix.split_once('/') {
            Some((id, tail)) => (id, tail),
            None => (after_prefix, ""),
        };

        if is_valid_site_id(site_id) {
            let upstream_path = if rest.is_empty() {
                "/".to_string()
            } else if rest.starts_with('/') {
                rest.to_string()
            } else {
                format!("/{rest}")
            };

            return RouteTarget::Site {
                site_id: site_id.to_string(),
                upstream_path,
            };
        }
    }

    RouteTarget::DefaultSite {
        upstream_path: normalized,
    }
}

fn strip_query(path: &str) -> &str {
    path.split('?').next().unwrap_or(path)
}

fn matches_endpoint(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_openai_responses_path(path: &str) -> bool {
    matches_endpoint(path, "/v1/responses") || matches_endpoint(path, "/responses")
}

/// Detects the upstream AI API protocol family from a normalized upstream path.
pub fn detect_protocol(upstream_path: &str) -> Protocol {
    let path = strip_query(upstream_path);

    if matches_endpoint(path, "/v1/messages") || matches_endpoint(path, "/messages") {
        return Protocol::Anthropic;
    }

    if matches_endpoint(path, "/v1beta/models") {
        return Protocol::Gemini;
    }

    if let Some(rest) = path.strip_prefix("/v1/models/")
        && !rest.is_empty()
        && rest.contains(':')
    {
        return Protocol::Gemini;
    }

    if is_openai_responses_path(path)
        || matches_endpoint(path, "/v1/chat/completions")
        || matches_endpoint(path, "/chat/completions")
        || matches_endpoint(path, "/v1/completions")
        || matches_endpoint(path, "/v1/embeddings")
        || path == "/v1/models"
        || path == "/v1/models/"
    {
        return Protocol::OpenAi;
    }

    Protocol::Unknown
}

/// Returns a protocol-compliant SSE heartbeat frame for keeping streaming connections alive
/// during upstream retries or quiet intervals.
pub fn heartbeat_frame(protocol: Protocol, upstream_path: &str) -> &'static [u8] {
    let path = strip_query(upstream_path);
    match protocol {
        Protocol::Anthropic => PING_EVENT_FRAME,
        Protocol::OpenAi if is_openai_responses_path(path) => PING_EVENT_FRAME,
        _ => PING_COMMENT_FRAME,
    }
}
