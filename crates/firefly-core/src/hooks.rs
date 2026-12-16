//! Decoupled plugin hook boundary between `firefly-core` and plugin runtime implementations.

use std::collections::HashMap;

use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::config::SiteConfig;
use crate::protocol::Protocol;
use crate::sse::SseFrame;

/// Default SSE heartbeat interval in milliseconds when not overridden by plugins.
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 15_000;
/// Default upstream idle timeout in milliseconds when not overridden by plugins.
pub const DEFAULT_UPSTREAM_IDLE_TIMEOUT_MS: u64 = 300_000;

/// A plugin-synthesized SSE event returned directly from an `on_request` respond action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SynthesizedSseEvent {
    pub event: Option<String>,
    pub data: String,
}

impl SynthesizedSseEvent {
    /// Formats this event into standard wire SSE bytes ending with `\n\n`.
    pub fn to_wire_bytes(&self) -> Bytes {
        let mut out = String::new();
        if let Some(ev) = &self.event
            && !ev.is_empty()
        {
            out.push_str("event: ");
            out.push_str(ev);
            out.push('\n');
        }
        for line in self.data.split('\n') {
            out.push_str("data: ");
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
        Bytes::from(out)
    }
}

/// Request-scoped context passed into every plugin hook invocation.
#[derive(Debug, Clone)]
pub struct HookContextInfo {
    pub request_id: String,
    pub site: SiteConfig,
    pub protocol: Protocol,
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub attempt: u32,
    pub bucket_retries: HashMap<String, u32>,
    pub total_retries: u32,
    pub elapsed_ms: u64,
    pub cancel: CancellationToken,
}

/// Input payload for `on_request`.
#[derive(Debug, Clone)]
pub struct RequestHookInput {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: HashMap<String, String>,
    pub body: Bytes,
    pub body_is_compressed: bool,
}

/// Decision returned by `on_request`.
#[derive(Debug, Clone, Default)]
pub enum RequestHookAction {
    #[default]
    Pass,
    Rewrite {
        path: Option<String>,
        query: Option<String>,
        headers: Option<HashMap<String, String>>,
        body: Option<Bytes>,
    },
    Respond {
        status: u16,
        headers: HashMap<String, String>,
        body: Option<Bytes>,
        sse_events: Option<Vec<SynthesizedSseEvent>>,
    },
}

/// Failure details passed to `classify_attempt` when an upstream attempt fails before output is committed.
#[derive(Debug, Clone)]
pub struct AttemptFailureInput {
    /// Stage where failure occurred: `"connect"`, `"headers"`, `"sse_probe"`, `"response_body"`, `"idle_timeout"`.
    pub stage: String,
    pub status: Option<u16>,
    pub headers: HashMap<String, String>,
    pub body_text: Option<String>,
    pub sse_event: Option<SseFrame>,
    pub connect_error_code: Option<String>,
    pub is_pre_connect: bool,
    pub consecutive_connect_retries: u32,
    pub output_committed: bool,
    pub has_response_output: bool,
}

/// Retry or terminal failure decision returned by `classify_attempt`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttemptDecision {
    #[default]
    Pass,
    Retry {
        bucket: String,
        delay_ms: u64,
        max_bucket_retries: Option<u32>,
        max_total_retries: Option<u32>,
        reason: String,
        rate_limit_kind: Option<String>,
        message: Option<String>,
        heartbeat_interval_ms: Option<u64>,
        upstream_idle_timeout_ms: Option<u64>,
    },
    Fail {
        stop_reason: Option<String>,
        rate_limit_kind: Option<String>,
        error_code: Option<String>,
        error_type: Option<String>,
    },
}

/// Input payload representing upstream response status and headers.
#[derive(Debug, Clone)]
pub struct ResponseHeadersInput {
    pub status: u16,
    pub headers: HashMap<String, String>,
}

/// Action returned by `on_response_headers`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ResponseHeadersAction {
    #[default]
    Pass,
    ModifyHeaders(HashMap<String, String>),
    ProtocolError {
        status: u16,
        code: String,
        message: String,
    },
}

/// Action returned by `on_sse_event`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SseEventAction {
    #[default]
    Pass,
    Replace(Vec<Bytes>),
    Drop,
}

/// Action returned by `on_response_body`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ResponseBodyAction {
    #[default]
    Pass,
    Replace(Bytes),
}

/// Input payload passed to `on_enrich_diagnostics`.
#[derive(Debug, Clone, Default)]
pub struct DiagnosticsInput {
    pub request_headers: HashMap<String, String>,
    pub request_body: Option<Bytes>,
    pub status: Option<u16>,
    pub response_status: Option<String>,
    pub attempts: u32,
    pub retries: u32,
    pub error_code: Option<String>,
    pub error_type: Option<String>,
}

/// Sanitized diagnostic metadata returned by `on_enrich_diagnostics`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticsEnrichment {
    pub session_id: Option<String>,
    pub session_title: Option<String>,
    #[serde(default)]
    pub extra: Map<String, Value>,
}

/// Telemetry record for a single plugin hook execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginExecutionRecord {
    pub plugin_id: String,
    pub hook: String,
    pub duration_ms: u64,
    pub action: String,
    pub error: Option<String>,
}

/// Combined outcome and per-plugin execution trace returned by [`PluginDispatcher`] methods.
#[derive(Debug, Clone)]
pub struct HookResult<T> {
    pub value: T,
    pub executions: Vec<PluginExecutionRecord>,
}

impl<T> HookResult<T> {
    pub fn new(value: T) -> Self {
        Self {
            value,
            executions: Vec::new(),
        }
    }
}

impl<T: Default> Default for HookResult<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

/// Trait implemented by plugin runtimes (e.g. `firefly-plugins`) to hook into proxy execution.
#[async_trait]
pub trait PluginDispatcher: Send + Sync {
    async fn on_request(
        &self,
        ctx: &HookContextInfo,
        input: &RequestHookInput,
    ) -> HookResult<RequestHookAction>;

    async fn classify_attempt(
        &self,
        ctx: &HookContextInfo,
        input: &AttemptFailureInput,
    ) -> HookResult<AttemptDecision>;

    async fn on_response_headers(
        &self,
        ctx: &HookContextInfo,
        status: u16,
        headers: &HashMap<String, String>,
    ) -> HookResult<ResponseHeadersAction>;

    async fn on_sse_event(
        &self,
        ctx: &HookContextInfo,
        frame: &SseFrame,
        heartbeat_opened: bool,
    ) -> HookResult<SseEventAction>;

    async fn on_response_body(
        &self,
        ctx: &HookContextInfo,
        status: u16,
        content_type: &str,
        body: &Bytes,
        heartbeat_opened: bool,
    ) -> HookResult<ResponseBodyAction>;

    async fn on_enrich_diagnostics(
        &self,
        ctx: &HookContextInfo,
        input: &DiagnosticsInput,
    ) -> HookResult<DiagnosticsEnrichment>;

    /// Returns `(heartbeat_interval_ms, upstream_idle_timeout_ms)` configured for `site`.
    fn site_timeouts(&self, _site: &SiteConfig) -> (u64, u64) {
        (
            DEFAULT_HEARTBEAT_INTERVAL_MS,
            DEFAULT_UPSTREAM_IDLE_TIMEOUT_MS,
        )
    }
}

/// No-op [`PluginDispatcher`] returning passthrough actions and empty diagnostics.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopDispatcher;

#[async_trait]
impl PluginDispatcher for NoopDispatcher {
    async fn on_request(
        &self,
        _ctx: &HookContextInfo,
        _input: &RequestHookInput,
    ) -> HookResult<RequestHookAction> {
        HookResult::default()
    }

    async fn classify_attempt(
        &self,
        _ctx: &HookContextInfo,
        _input: &AttemptFailureInput,
    ) -> HookResult<AttemptDecision> {
        HookResult::default()
    }

    async fn on_response_headers(
        &self,
        _ctx: &HookContextInfo,
        _status: u16,
        _headers: &HashMap<String, String>,
    ) -> HookResult<ResponseHeadersAction> {
        HookResult::default()
    }

    async fn on_sse_event(
        &self,
        _ctx: &HookContextInfo,
        _frame: &SseFrame,
        _heartbeat_opened: bool,
    ) -> HookResult<SseEventAction> {
        HookResult::default()
    }

    async fn on_response_body(
        &self,
        _ctx: &HookContextInfo,
        _status: u16,
        _content_type: &str,
        _body: &Bytes,
        _heartbeat_opened: bool,
    ) -> HookResult<ResponseBodyAction> {
        HookResult::default()
    }

    async fn on_enrich_diagnostics(
        &self,
        _ctx: &HookContextInfo,
        _input: &DiagnosticsInput,
    ) -> HookResult<DiagnosticsEnrichment> {
        HookResult::default()
    }
}
