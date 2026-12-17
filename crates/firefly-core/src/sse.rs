//! Incremental Server-Sent Events (SSE) frame parser and output-commitment classifiers.

use bytes::{Buf, Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A single parsed SSE frame retaining its original wire bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SseFrame {
    #[serde(skip)]
    pub raw: Bytes,
    pub event_type: Option<String>,
    pub data: String,
    pub json: Option<Value>,
}

impl SseFrame {
    /// Returns `event_type` if present, otherwise falls back to `json["type"]`.
    pub fn effective_type(&self) -> Option<&str> {
        if let Some(ev) = self.event_type.as_deref()
            && !ev.is_empty()
        {
            return Some(ev);
        }
        self.json
            .as_ref()
            .and_then(|v| v.get("type"))
            .and_then(Value::as_str)
    }

    /// Returns `true` when this frame represents meaningful upstream progress
    /// (non-whitespace `data` and not a `ping` keepalive event).
    pub fn is_progress_event(&self) -> bool {
        !self.data.trim().is_empty() && self.effective_type() != Some("ping")
    }

    /// Returns `true` when this frame is a pure comment/keepalive or pre-output stream prelude
    /// that carries no committed model output.
    pub fn is_prelude_or_keepalive(&self) -> bool {
        if self.data.trim().is_empty() {
            return true;
        }
        if self.json.as_ref().is_some_and(has_embedded_output) {
            return false;
        }

        match self.effective_type() {
            Some(
                "ping"
                | "message_start"
                | "response.created"
                | "response.queued"
                | "response.in_progress"
                | "response.content_part.added"
                | "response.reasoning_summary_part.added",
            ) => true,
            Some("content_block_start") => self
                .json
                .as_ref()
                .and_then(|v| v.get("content_block"))
                .and_then(|block| block.get("type"))
                .and_then(Value::as_str)
                .is_some_and(|block_type| matches!(block_type, "text" | "thinking")),
            Some("message_delta") => !self.json.as_ref().is_some_and(has_delta_output),
            Some("response.output_item.added") => self
                .json
                .as_ref()
                .and_then(|v| v.get("item"))
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str)
                .is_some_and(|item_type| matches!(item_type, "message" | "reasoning")),
            _ => false,
        }
    }

    /// Returns `true` when this frame indicates model output has already been committed
    /// (meaning the proxy must latch `output_committed = true` and must not replay the request).
    pub fn has_committed_output(&self) -> bool {
        let trimmed = self.data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return false;
        }

        if let Some(json) = &self.json
            && (has_embedded_output(json) || has_delta_output(json))
        {
            return true;
        }

        if self.is_error_frame() || self.is_prelude_or_keepalive() {
            return false;
        }

        if let Some(json) = &self.json
            && self.is_empty_output_envelope(json)
        {
            return false;
        }

        true
    }

    /// Returns raw wire bytes if preserved, otherwise serializes `event:` and `data:` lines.
    pub fn to_wire_bytes(&self) -> Bytes {
        if !self.raw.is_empty() {
            return self.raw.clone();
        }
        format_sse_wire_bytes(self.event_type.as_deref(), &self.data)
    }

    fn is_empty_output_envelope(&self, json: &Value) -> bool {
        if json.get("choices").is_some_and(Value::is_array)
            || json.get("candidates").is_some_and(Value::is_array)
            || json.get("usageMetadata").is_some()
        {
            return true;
        }

        self.effective_type()
            .is_some_and(|ty| ty == "content_block_delta" || ty.ends_with(".delta"))
    }

    pub fn is_error_frame(&self) -> bool {
        if let Some(ty) = self.effective_type()
            && (matches!(ty, "error" | "response.failed" | "response.incomplete")
                || ty.ends_with(".error")
                || ty.ends_with(".failed"))
        {
            return true;
        }
        self.json
            .as_ref()
            .is_some_and(|v| v.get("error").is_some_and(|e| !e.is_null()))
    }
}

/// Serializes an optional SSE event name and data payload into normalized wire bytes.
/// Normalizes `\r\n` and `\r` to `\n`, and returns empty [`Bytes`] for completely empty frames.
pub(crate) fn format_sse_wire_bytes(event_type: Option<&str>, data: &str) -> Bytes {
    let event: Option<String> = event_type.and_then(|ev| {
        let cleaned: String = ev.chars().filter(|&c| c != '\r' && c != '\n').collect();
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    let has_data = !data.is_empty();
    if event.is_none() && !has_data {
        return Bytes::new();
    }

    let mut out = String::new();
    if let Some(ev) = event {
        out.push_str("event: ");
        out.push_str(&ev);
        out.push('\n');
    }
    if has_data {
        let normalized = data.replace("\r\n", "\n").replace('\r', "\n");
        for line in normalized.split('\n') {
            out.push_str("data: ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push('\n');
    Bytes::from(out)
}

/// Incremental byte-oriented SSE frame splitter handling arbitrary chunk boundaries
/// across `\r\n`, `\n`, `\r`, and mixed line endings.
#[derive(Debug, Default)]
pub struct SseFrameParser {
    buf: BytesMut,
    scan_pos: usize,
    line_start: usize,
    seen_non_empty_line: bool,
}

enum FrameScan {
    SkipLeadingBlank(usize),
    Frame(usize),
    NeedMore,
}

impl SseFrameParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of buffered bytes currently awaiting a frame delimiter.
    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }

    /// Appends a chunk of bytes and returns all complete SSE frames parsed so far.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        if !chunk.is_empty() {
            self.buf.extend_from_slice(chunk);
        }
        self.drain_frames(false)
    }

    /// Flushes any remaining buffered bytes as a final frame when the upstream stream ends.
    pub fn finish(&mut self) -> Vec<SseFrame> {
        self.drain_frames(true)
    }

    fn reset_scan_state(&mut self) {
        self.scan_pos = 0;
        self.line_start = 0;
        self.seen_non_empty_line = false;
    }

    fn drain_frames(&mut self, is_eof: bool) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        loop {
            if self.buf.is_empty() {
                self.reset_scan_state();
                break;
            }
            match self.scan_next_frame(is_eof) {
                FrameScan::SkipLeadingBlank(end) => {
                    self.buf.advance(end);
                    self.reset_scan_state();
                }
                FrameScan::Frame(end) => {
                    let raw_bytes = self.buf.split_to(end).freeze();
                    self.reset_scan_state();
                    frames.push(parse_frame(raw_bytes));
                }
                FrameScan::NeedMore => break,
            }
        }
        frames
    }

    fn scan_next_frame(&mut self, is_eof: bool) -> FrameScan {
        let len = self.buf.len();

        while self.scan_pos < len {
            let mut i = self.scan_pos;
            while i < len && self.buf[i] != b'\r' && self.buf[i] != b'\n' {
                i += 1;
            }

            if i == len {
                self.scan_pos = len;
                return if is_eof {
                    FrameScan::Frame(len)
                } else {
                    FrameScan::NeedMore
                };
            }

            let line_end_after_eol = if self.buf[i] == b'\r' {
                if i + 1 == len {
                    if !is_eof {
                        // Hold trailing `\r` until the next chunk arrives so we can tell
                        // whether it is `\r\n` or a standalone `\r` line terminator.
                        self.scan_pos = i;
                        return FrameScan::NeedMore;
                    }
                    i + 1
                } else if self.buf[i + 1] == b'\n' {
                    i + 2
                } else {
                    i + 1
                }
            } else {
                i + 1
            };

            if i == self.line_start {
                if !self.seen_non_empty_line {
                    return FrameScan::SkipLeadingBlank(line_end_after_eol);
                }
                return FrameScan::Frame(line_end_after_eol);
            }

            self.seen_non_empty_line = true;
            self.line_start = line_end_after_eol;
            self.scan_pos = line_end_after_eol;
        }

        if is_eof && (self.seen_non_empty_line || self.scan_pos > self.line_start) {
            FrameScan::Frame(len)
        } else {
            FrameScan::NeedMore
        }
    }
}

fn parse_frame(raw_bytes: Bytes) -> SseFrame {
    let text = String::from_utf8_lossy(&raw_bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);

    let mut event_type: Option<String> = None;
    let mut data_lines: Vec<&str> = Vec::new();

    for line in split_sse_lines(text) {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }

        let (field, rest) = match line.split_once(':') {
            Some((f, r)) => (f, r),
            None => (line, ""),
        };
        let value = rest.strip_prefix(' ').unwrap_or(rest);

        match field {
            "event" => {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    event_type = Some(trimmed.to_string());
                }
            }
            "data" => {
                data_lines.push(value);
            }
            _ => {}
        }
    }

    let data = data_lines.join("\n");
    let json = if data.is_empty() {
        None
    } else {
        serde_json::from_str::<Value>(&data).ok()
    };

    SseFrame {
        raw: raw_bytes,
        event_type,
        data,
        json,
    }
}

fn split_sse_lines(input: &str) -> Vec<&str> {
    let bytes = input.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                lines.push(&input[start..i]);
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 2;
                } else {
                    i += 1;
                }
                start = i;
            }
            b'\n' => {
                lines.push(&input[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }

    if start < bytes.len() {
        lines.push(&input[start..]);
    }

    lines
}

fn non_empty_str(val: Option<&Value>) -> bool {
    val.and_then(Value::as_str).is_some_and(|s| !s.is_empty())
}

fn non_empty_array(val: Option<&Value>) -> bool {
    val.and_then(Value::as_array).is_some_and(|a| !a.is_empty())
}

fn has_embedded_output(v: &Value) -> bool {
    if non_empty_array(v.get("output"))
        || non_empty_array(v.get("response").and_then(|r| r.get("output")))
        || non_empty_array(v.get("message").and_then(|m| m.get("content")))
    {
        return true;
    }

    if let Some(block) = v.get("content_block")
        && (non_empty_str(block.get("text"))
            || non_empty_str(block.get("thinking"))
            || non_empty_str(block.get("data")))
    {
        return true;
    }

    if let Some(item) = v.get("item")
        && (non_empty_array(item.get("content"))
            || non_empty_array(item.get("summary"))
            || non_empty_str(item.get("encrypted_content")))
    {
        return true;
    }

    if let Some(part) = v.get("part")
        && (non_empty_str(part.get("text")) || non_empty_str(part.get("refusal")))
    {
        return true;
    }

    false
}

fn has_delta_output(v: &Value) -> bool {
    // OpenAI Responses string delta (e.g., response.output_text.delta)
    if non_empty_str(v.get("delta")) {
        return true;
    }

    // Anthropic content_block_delta object
    if let Some(delta) = v.get("delta").and_then(Value::as_object)
        && (non_empty_str(delta.get("text"))
            || non_empty_str(delta.get("thinking"))
            || non_empty_str(delta.get("partial_json"))
            || non_empty_str(delta.get("signature")))
    {
        return true;
    }

    // OpenAI Chat / Legacy Completions choices
    if let Some(choices) = v.get("choices").and_then(Value::as_array) {
        for choice in choices {
            if non_empty_str(choice.get("text")) {
                return true;
            }
            if let Some(delta) = choice.get("delta").and_then(Value::as_object)
                && (non_empty_str(delta.get("content"))
                    || non_empty_str(delta.get("reasoning_content"))
                    || non_empty_str(delta.get("reasoning"))
                    || non_empty_str(delta.get("thinking"))
                    || non_empty_str(delta.get("refusal"))
                    || non_empty_array(delta.get("tool_calls"))
                    || delta.get("function_call").is_some_and(|fc| !fc.is_null()))
            {
                return true;
            }
            if let Some(msg) = choice.get("message").and_then(Value::as_object)
                && (non_empty_str(msg.get("content")) || non_empty_array(msg.get("tool_calls")))
            {
                return true;
            }
        }
    }

    // Gemini candidates[].content.parts[]
    if let Some(candidates) = v.get("candidates").and_then(Value::as_array) {
        for candidate in candidates {
            if let Some(parts) = candidate
                .get("content")
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
            {
                for part in parts {
                    if non_empty_str(part.get("text"))
                        || part.get("functionCall").is_some_and(|f| !f.is_null())
                        || part.get("executableCode").is_some_and(|e| !e.is_null())
                        || part.get("inlineData").is_some_and(|d| !d.is_null())
                    {
                        return true;
                    }
                }
            }
        }
    }

    false
}
