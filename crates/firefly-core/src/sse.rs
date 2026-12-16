//! Incremental Server-Sent Events (SSE) frame parser and output-commitment classifiers.

use bytes::Bytes;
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
    /// (non-empty `data` and not a `ping` keepalive event).
    pub fn is_progress_event(&self) -> bool {
        !self.data.is_empty() && self.effective_type() != Some("ping")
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
                | "response.in_progress"
                | "response.content_part.added",
            ) => true,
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

        if self.is_prelude_or_keepalive() || self.is_error_frame() {
            return false;
        }

        true
    }

    /// Returns raw wire bytes if preserved, otherwise serializes `event:` and `data:` lines.
    pub fn to_wire_bytes(&self) -> Bytes {
        if !self.raw.is_empty() {
            return self.raw.clone();
        }

        let mut out = String::new();
        if let Some(ev) = &self.event_type
            && !ev.is_empty()
        {
            out.push_str("event: ");
            out.push_str(ev);
            out.push('\n');
        }
        if !self.data.is_empty() {
            for line in self.data.split('\n') {
                out.push_str("data: ");
                out.push_str(line);
                out.push('\n');
            }
        }
        out.push('\n');
        Bytes::from(out)
    }

    fn is_error_frame(&self) -> bool {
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

/// Incremental byte-oriented SSE frame splitter handling arbitrary chunk boundaries
/// across `\r\n`, `\n`, `\r`, and mixed line endings.
#[derive(Debug, Default)]
pub struct SseFrameParser {
    buf: Vec<u8>,
}

enum FrameScan {
    SkipLeadingBlank(usize),
    Frame(usize),
    NeedMore,
}

impl SseFrameParser {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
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

    fn drain_frames(&mut self, is_eof: bool) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        loop {
            if self.buf.is_empty() {
                break;
            }
            match scan_next_frame(&self.buf, is_eof) {
                FrameScan::SkipLeadingBlank(end) => {
                    self.buf.drain(..end);
                }
                FrameScan::Frame(end) => {
                    let raw_bytes: Vec<u8> = self.buf.drain(..end).collect();
                    frames.push(parse_frame(raw_bytes));
                }
                FrameScan::NeedMore => break,
            }
        }
        frames
    }
}

fn scan_next_frame(buf: &[u8], is_eof: bool) -> FrameScan {
    let mut pos = 0;
    let mut seen_non_empty_line = false;

    while pos < buf.len() {
        let line_start = pos;
        let mut i = pos;
        while i < buf.len() && buf[i] != b'\r' && buf[i] != b'\n' {
            i += 1;
        }

        if i == buf.len() {
            return if is_eof {
                FrameScan::Frame(buf.len())
            } else {
                FrameScan::NeedMore
            };
        }

        let line_end_after_eol = if buf[i] == b'\r' {
            if i + 1 == buf.len() {
                if !is_eof {
                    // Hold trailing `\r` until we see whether the next chunk starts with `\n`.
                    return FrameScan::NeedMore;
                }
                i + 1
            } else if buf[i + 1] == b'\n' {
                i + 2
            } else {
                i + 1
            }
        } else {
            i + 1
        };

        if i == line_start {
            if !seen_non_empty_line {
                return FrameScan::SkipLeadingBlank(line_end_after_eol);
            }
            return FrameScan::Frame(line_end_after_eol);
        }

        seen_non_empty_line = true;
        pos = line_end_after_eol;
    }

    if is_eof && seen_non_empty_line {
        FrameScan::Frame(buf.len())
    } else {
        FrameScan::NeedMore
    }
}

fn parse_frame(raw_bytes: Vec<u8>) -> SseFrame {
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
        raw: Bytes::from(raw_bytes),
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
