//! Continuous terminal task segmentation and aggregation.
//!
//! Groups completed and in-flight proxied requests belonging to the same local
//! terminal (`terminal_key`) into continuous task segments. A segment splits when:
//! 1. The idle gap between consecutive requests exceeds `idle_gap_ms`, or
//! 2. Both the current segment and the next request carry explicit terminal titles
//!    that differ case-insensitively.
//!
//! Fallback (non-explicit) titles never trigger a split and upgrade in place when
//! an explicit title later arrives within the same continuous task.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::db::RequestLogRow;
use crate::live::LiveRequest;

/// Default idle gap (5 minutes) after which a terminal's next request starts a new task segment.
pub const DEFAULT_IDLE_GAP_MS: i64 = 5 * 60 * 1000;

/// Sort mode for aggregated terminal task summaries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalTaskSort {
    /// Longest wall-clock task span first (with active tasks always pinned first).
    #[default]
    SpanDesc,
    /// Largest cumulative model execution time first (with active tasks always pinned first).
    ModelDesc,
    /// Most recently active tasks first (with active tasks always pinned first).
    Recent,
}

impl TerminalTaskSort {
    /// Returns the canonical snake_case wire representation of this sort mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SpanDesc => "span_desc",
            Self::ModelDesc => "model_desc",
            Self::Recent => "recent",
        }
    }

    /// Parses a sort mode from a query parameter or CLI string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "span_desc" | "span" => Some(Self::SpanDesc),
            "model_desc" | "model" => Some(Self::ModelDesc),
            "recent" | "last_active_desc" => Some(Self::Recent),
            _ => None,
        }
    }
}

/// Normalized per-request input used by [`aggregate_terminal_tasks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRequestSample {
    pub request_id: String,
    pub terminal_key: String,
    pub client_title: String,
    pub client_title_is_explicit: bool,
    pub client_app: Option<String>,
    pub client_cwd: Option<String>,
    pub client_pid: Option<u32>,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub duration_ms: i64,
    pub retries: u32,
    pub is_error: bool,
    pub is_active: bool,
    pub is_retrying: bool,
}

/// Aggregated summary of one continuous terminal task segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalTaskSummary {
    pub task_id: String,
    pub terminal_key: String,
    pub client_title: String,
    pub client_app: Option<String>,
    pub client_cwd: Option<String>,
    pub client_pid: Option<u32>,
    pub is_active: bool,
    pub is_retrying: bool,
    pub started_at: String,
    pub last_active_at: String,
    pub span_duration_ms: i64,
    pub model_duration_ms: i64,
    pub max_request_duration_ms: i64,
    pub request_count: u32,
    pub retry_count: u32,
    pub error_count: u32,
    pub active_request_ids: Vec<String>,
}

/// Lightweight rolling cursor tracking the active task boundary for one terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalTaskCursor {
    pub task_started_at: String,
    pub task_started_at_ms: i64,
    pub last_ended_at_ms: i64,
    pub title: String,
    pub title_is_explicit: bool,
}

/// Parses an RFC 3339 timestamp string into UTC epoch milliseconds.
pub fn parse_rfc3339_ms(ts: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// Formats UTC epoch milliseconds as fixed-width RFC 3339 with millisecond precision
/// (`YYYY-MM-DDTHH:MM:SS.sssZ`).
pub fn format_utc_ms(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Determines whether a subsequent request for the same terminal starts a new task segment.
///
/// Splits when:
/// - `next_start_ms - prev_end_ms > idle_gap_ms`, or
/// - both `prev_explicit` and `next_explicit` are `true` and the titles differ (ASCII case-insensitive).
pub fn should_split_task(
    prev_end_ms: i64,
    prev_title: &str,
    prev_explicit: bool,
    next_start_ms: i64,
    next_title: &str,
    next_explicit: bool,
    idle_gap_ms: i64,
) -> bool {
    if next_start_ms.saturating_sub(prev_end_ms) > idle_gap_ms {
        return true;
    }
    prev_explicit
        && next_explicit
        && !prev_title.trim().eq_ignore_ascii_case(next_title.trim())
}

/// Advances a terminal's rolling task cursor when a new request starts.
///
/// When continuing the existing task:
/// - preserves `task_started_at` and `task_started_at_ms`,
/// - upgrades the cursor's title in place if the prior title was a fallback and the new one is explicit,
/// - advances `last_ended_at_ms` to at least `started_at_ms`.
///
/// When splitting (or when `prior` is `None`), starts a fresh cursor at the new request.
pub fn advance_task_cursor(
    prior: Option<&TerminalTaskCursor>,
    started_at: &str,
    started_at_ms: i64,
    title: &str,
    title_is_explicit: bool,
    idle_gap_ms: i64,
) -> TerminalTaskCursor {
    if let Some(prev) = prior
        && !should_split_task(
            prev.last_ended_at_ms,
            &prev.title,
            prev.title_is_explicit,
            started_at_ms,
            title,
            title_is_explicit,
            idle_gap_ms,
        )
    {
        let (next_title, next_explicit) = if !prev.title_is_explicit && title_is_explicit {
            (title.to_string(), true)
        } else {
            (prev.title.clone(), prev.title_is_explicit)
        };
        return TerminalTaskCursor {
            task_started_at: prev.task_started_at.clone(),
            task_started_at_ms: prev.task_started_at_ms,
            last_ended_at_ms: prev.last_ended_at_ms.max(started_at_ms),
            title: next_title,
            title_is_explicit: next_explicit,
        };
    }

    TerminalTaskCursor {
        task_started_at: started_at.to_string(),
        task_started_at_ms: started_at_ms,
        last_ended_at_ms: started_at_ms,
        title: title.to_string(),
        title_is_explicit,
    }
}

/// Reconstructs a terminal's current [`TerminalTaskCursor`] by scanning chronological
/// (oldest-first) completed logs for that terminal.
pub fn cursor_from_recent_logs(
    logs: &[RequestLogRow],
    idle_gap_ms: i64,
) -> Option<TerminalTaskCursor> {
    let mut cursor: Option<TerminalTaskCursor> = None;

    for row in logs {
        let Some(started_ms) = parse_rfc3339_ms(&row.created_at) else {
            continue;
        };
        let (title, title_is_explicit) = resolve_row_title(row);
        let started_at = format_utc_ms(started_ms);
        let mut next = advance_task_cursor(
            cursor.as_ref(),
            &started_at,
            started_ms,
            &title,
            title_is_explicit,
            idle_gap_ms,
        );
        let ended_ms = started_ms.saturating_add(row.duration_ms.max(0));
        next.last_ended_at_ms = next.last_ended_at_ms.max(ended_ms);
        cursor = Some(next);
    }

    cursor
}

/// Converts a persisted [`RequestLogRow`] into a [`TaskRequestSample`].
///
/// Returns `None` if `row.terminal_key` is missing/blank or `row.created_at` cannot be
/// parsed as RFC 3339.
pub fn sample_from_log_row(row: &RequestLogRow) -> Option<TaskRequestSample> {
    let terminal_key = row
        .terminal_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let started_at_ms = parse_rfc3339_ms(&row.created_at)?;
    let duration_ms = row.duration_ms.max(0);
    let ended_at_ms = started_at_ms.saturating_add(duration_ms);
    let (client_title, client_title_is_explicit) = resolve_row_title(row);

    Some(TaskRequestSample {
        request_id: row.id.clone(),
        terminal_key: terminal_key.to_string(),
        client_title,
        client_title_is_explicit,
        client_app: row.client_app.clone(),
        client_cwd: row.client_cwd.clone(),
        client_pid: row.client_pid,
        started_at_ms,
        ended_at_ms,
        duration_ms,
        retries: row.retries,
        is_error: row.status.is_none_or(|s| s >= 400)
            || row
                .error_code
                .as_deref()
                .is_some_and(|c| !c.trim().is_empty()),
        is_active: false,
        is_retrying: false,
    })
}

/// Converts an active in-flight [`LiveRequest`] into a [`TaskRequestSample`].
///
/// Returns `None` if `req.terminal_key` is missing/blank or `req.started_at` cannot be
/// parsed as RFC 3339.
pub fn sample_from_live_request(req: &LiveRequest, now_ms: i64) -> Option<TaskRequestSample> {
    let terminal_key = req
        .terminal_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let started_at_ms = parse_rfc3339_ms(&req.started_at)?;
    let duration_ms = now_ms
        .saturating_sub(started_at_ms)
        .max(0)
        .max(i64::try_from(req.elapsed_ms).unwrap_or(0));
    let ended_at_ms = now_ms.max(started_at_ms);
    let (client_title, client_title_is_explicit) = resolve_title(
        req.client_title.as_deref(),
        req.client_title_is_explicit,
        req.session_title.as_deref(),
    );

    Some(TaskRequestSample {
        request_id: req.request_id.clone(),
        terminal_key: terminal_key.to_string(),
        client_title,
        client_title_is_explicit,
        client_app: req.client_app.clone(),
        client_cwd: req.client_cwd.clone(),
        client_pid: req.client_pid,
        started_at_ms,
        ended_at_ms,
        duration_ms,
        retries: req.retries,
        is_error: false,
        is_active: true,
        is_retrying: req.phase == "retrying",
    })
}

fn resolve_row_title(row: &RequestLogRow) -> (String, bool) {
    resolve_title(
        row.client_title.as_deref(),
        row.client_title_is_explicit,
        row.session_title.as_deref(),
    )
}

fn resolve_title(
    client_title: Option<&str>,
    client_title_is_explicit: bool,
    session_title: Option<&str>,
) -> (String, bool) {
    if let Some(title) = client_title.map(str::trim).filter(|s| !s.is_empty()) {
        return (title.to_string(), client_title_is_explicit);
    }
    if let Some(title) = session_title.map(str::trim).filter(|s| !s.is_empty()) {
        return (title.to_string(), false);
    }
    ("local-client".to_string(), false)
}

struct SegmentAccumulator {
    first_request_id: String,
    terminal_key: String,
    client_title: String,
    title_is_explicit: bool,
    client_app: Option<String>,
    client_cwd: Option<String>,
    client_pid: Option<u32>,
    started_at_ms: i64,
    last_ended_at_ms: i64,
    model_duration_ms: i64,
    max_request_duration_ms: i64,
    request_count: u32,
    retry_count: u32,
    error_count: u32,
    is_active: bool,
    is_retrying: bool,
    active_request_ids: Vec<String>,
}

impl SegmentAccumulator {
    fn from_first(sample: &TaskRequestSample) -> Self {
        let req_dur = sample.duration_ms.max(0);
        let sample_end_ms = sample.ended_at_ms.max(sample.started_at_ms);
        let active_request_ids = if sample.is_active {
            vec![sample.request_id.clone()]
        } else {
            Vec::new()
        };

        Self {
            first_request_id: sample.request_id.clone(),
            terminal_key: sample.terminal_key.trim().to_string(),
            client_title: sample.client_title.clone(),
            title_is_explicit: sample.client_title_is_explicit,
            client_app: sample.client_app.clone(),
            client_cwd: sample.client_cwd.clone(),
            client_pid: sample.client_pid,
            started_at_ms: sample.started_at_ms,
            last_ended_at_ms: sample_end_ms,
            model_duration_ms: req_dur,
            max_request_duration_ms: req_dur,
            request_count: 1,
            retry_count: sample.retries,
            error_count: u32::from(sample.is_error),
            is_active: sample.is_active,
            is_retrying: sample.is_retrying,
            active_request_ids,
        }
    }

    fn push(&mut self, sample: &TaskRequestSample) {
        if !self.title_is_explicit && sample.client_title_is_explicit {
            self.client_title = sample.client_title.clone();
            self.title_is_explicit = true;
        }
        if self.client_app.is_none() {
            self.client_app = sample.client_app.clone();
        }
        if self.client_cwd.is_none() {
            self.client_cwd = sample.client_cwd.clone();
        }
        if self.client_pid.is_none() {
            self.client_pid = sample.client_pid;
        }

        let req_dur = sample.duration_ms.max(0);
        let sample_end_ms = sample.ended_at_ms.max(sample.started_at_ms);

        self.last_ended_at_ms = self.last_ended_at_ms.max(sample_end_ms);
        if sample.is_active {
            self.is_active = true;
            self.active_request_ids.push(sample.request_id.clone());
        }
        if sample.is_retrying {
            self.is_retrying = true;
        }
        self.model_duration_ms = self.model_duration_ms.saturating_add(req_dur);
        self.max_request_duration_ms = self.max_request_duration_ms.max(req_dur);
        self.request_count = self.request_count.saturating_add(1);
        self.retry_count = self.retry_count.saturating_add(sample.retries);
        if sample.is_error {
            self.error_count = self.error_count.saturating_add(1);
        }
    }

    fn effective_end_ms(&self, now_ms: i64) -> i64 {
        if self.is_active {
            now_ms.max(self.last_ended_at_ms)
        } else {
            self.last_ended_at_ms
        }
    }

    fn finish(self, now_ms: i64) -> TerminalTaskSummary {
        let effective_end_ms = self.effective_end_ms(now_ms);
        let span_duration_ms = effective_end_ms.saturating_sub(self.started_at_ms).max(0);

        TerminalTaskSummary {
            task_id: format!("{}@{}", self.terminal_key, self.first_request_id),
            terminal_key: self.terminal_key,
            client_title: self.client_title,
            client_app: self.client_app,
            client_cwd: self.client_cwd,
            client_pid: self.client_pid,
            is_active: self.is_active,
            is_retrying: self.is_retrying,
            started_at: format_utc_ms(self.started_at_ms),
            last_active_at: format_utc_ms(effective_end_ms),
            span_duration_ms,
            model_duration_ms: self.model_duration_ms,
            max_request_duration_ms: self.max_request_duration_ms,
            request_count: self.request_count,
            retry_count: self.retry_count,
            error_count: self.error_count,
            active_request_ids: self.active_request_ids,
        }
    }
}

/// Aggregates completed and active request samples into continuous [`TerminalTaskSummary`]
/// segments, sorted with active tasks pinned first, and truncated to `limit`.
pub fn aggregate_terminal_tasks(
    completed: &[TaskRequestSample],
    active: &[TaskRequestSample],
    now_ms: i64,
    idle_gap_ms: i64,
    sort: TerminalTaskSort,
    limit: usize,
) -> Vec<TerminalTaskSummary> {
    if limit == 0 {
        return Vec::new();
    }

    // Deduplicate by request_id, preferring completed over active during persist race.
    let mut deduped: HashMap<&str, &TaskRequestSample> =
        HashMap::with_capacity(completed.len() + active.len());
    for sample in completed {
        if sample.terminal_key.trim().is_empty() {
            continue;
        }
        deduped.entry(sample.request_id.as_str()).or_insert(sample);
    }
    for sample in active {
        if sample.terminal_key.trim().is_empty() {
            continue;
        }
        deduped.entry(sample.request_id.as_str()).or_insert(sample);
    }

    // Group by trimmed terminal_key.
    let mut grouped: BTreeMap<&str, Vec<&TaskRequestSample>> = BTreeMap::new();
    for sample in deduped.into_values() {
        grouped
            .entry(sample.terminal_key.trim())
            .or_default()
            .push(sample);
    }

    let mut summaries = Vec::new();
    for mut samples in grouped.into_values() {
        samples.sort_by(|a, b| {
            a.started_at_ms
                .cmp(&b.started_at_ms)
                .then_with(|| a.request_id.cmp(&b.request_id))
        });

        let mut current: Option<SegmentAccumulator> = None;
        for sample in samples {
            match current.as_mut() {
                Some(seg) => {
                    let prev_end_ms = seg.effective_end_ms(now_ms);
                    if should_split_task(
                        prev_end_ms,
                        &seg.client_title,
                        seg.title_is_explicit,
                        sample.started_at_ms,
                        &sample.client_title,
                        sample.client_title_is_explicit,
                        idle_gap_ms,
                    ) {
                        if let Some(finished) = current.take() {
                            summaries.push(finished.finish(now_ms));
                        }
                        current = Some(SegmentAccumulator::from_first(sample));
                    } else {
                        seg.push(sample);
                    }
                }
                None => {
                    current = Some(SegmentAccumulator::from_first(sample));
                }
            }
        }
        if let Some(finished) = current.take() {
            summaries.push(finished.finish(now_ms));
        }
    }

    summaries.sort_by(|a, b| {
        b.is_active
            .cmp(&a.is_active)
            .then_with(|| match sort {
                TerminalTaskSort::SpanDesc => b
                    .span_duration_ms
                    .cmp(&a.span_duration_ms)
                    .then_with(|| b.last_active_at.cmp(&a.last_active_at)),
                TerminalTaskSort::ModelDesc => b
                    .model_duration_ms
                    .cmp(&a.model_duration_ms)
                    .then_with(|| b.span_duration_ms.cmp(&a.span_duration_ms)),
                TerminalTaskSort::Recent => b
                    .last_active_at
                    .cmp(&a.last_active_at)
                    .then_with(|| b.span_duration_ms.cmp(&a.span_duration_ms)),
            })
            .then_with(|| a.task_id.cmp(&b.task_id))
    });
    summaries.truncate(limit);
    summaries
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE_MS: i64 = 1_767_225_600_000; // 2026-01-01T00:00:00.000Z

    #[allow(clippy::too_many_arguments)]
    fn make_sample(
        request_id: &str,
        terminal_key: &str,
        title: &str,
        explicit: bool,
        start_offset_ms: i64,
        duration_ms: i64,
    ) -> TaskRequestSample {
        let started_at_ms = BASE_MS + start_offset_ms;
        TaskRequestSample {
            request_id: request_id.to_string(),
            terminal_key: terminal_key.to_string(),
            client_title: title.to_string(),
            client_title_is_explicit: explicit,
            client_app: None,
            client_cwd: None,
            client_pid: None,
            started_at_ms,
            ended_at_ms: started_at_ms + duration_ms,
            duration_ms,
            retries: 0,
            is_error: false,
            is_active: false,
            is_retrying: false,
        }
    }

    #[test]
    fn upgrades_fallback_title_in_place_without_splitting_and_splits_on_explicit_change_or_idle() {
        let mut r1 = make_sample(
            "req-1",
            "pid:100:1",
            "Windows Terminal · firefly",
            false,
            0,
            2_000,
        );
        r1.client_app = None;
        r1.client_cwd = None;
        r1.client_pid = None;

        // Explicit title arrives within idle gap -> upgrades in place and fills metadata.
        let mut r2 = make_sample("req-2", "pid:100:1", "Auth Refactor", true, 10_000, 3_000);
        r2.client_app = Some("Windows Terminal".to_string());
        r2.client_cwd = Some("D:\\work\\firefly".to_string());
        r2.client_pid = Some(100);

        // Same explicit title differing only in ASCII case -> does not split.
        let r3 = make_sample("req-3", "pid:100:1", "auth refactor", true, 20_000, 4_000);

        // Subsequent fallback title -> does not split and keeps upgraded explicit title.
        let r4 = make_sample(
            "req-4",
            "pid:100:1",
            "Windows Terminal · firefly",
            false,
            30_000,
            1_000,
        );

        // Idle gap == DEFAULT_IDLE_GAP_MS (exact boundary) -> does not split.
        let r5 = make_sample(
            "req-5",
            "pid:100:1",
            "Auth Refactor",
            true,
            31_000 + DEFAULT_IDLE_GAP_MS,
            2_000,
        );

        // Different explicit title within idle gap -> splits into segment 2.
        let r6 = make_sample(
            "req-6",
            "pid:100:1",
            "Billing Migration",
            true,
            35_000 + DEFAULT_IDLE_GAP_MS,
            5_000,
        );

        // Same explicit title after idle gap > DEFAULT_IDLE_GAP_MS -> splits into segment 3.
        let r7 = make_sample(
            "req-7",
            "pid:100:1",
            "Billing Migration",
            true,
            40_001 + 2 * DEFAULT_IDLE_GAP_MS,
            6_000,
        );

        // Pass out of order to verify chronological sorting inside each terminal group.
        let completed = vec![r7, r3, r1, r6, r4, r2, r5];
        let tasks = aggregate_terminal_tasks(
            &completed,
            &[],
            BASE_MS + 3 * DEFAULT_IDLE_GAP_MS,
            DEFAULT_IDLE_GAP_MS,
            TerminalTaskSort::Recent,
            10,
        );

        assert_eq!(tasks.len(), 3);

        // Recent order: seg3 (req-7), seg2 (req-6), seg1 (req-1).
        assert_eq!(tasks[0].task_id, "pid:100:1@req-7");
        assert_eq!(tasks[0].client_title, "Billing Migration");
        assert_eq!(tasks[0].request_count, 1);
        assert_eq!(tasks[0].span_duration_ms, 6_000);
        assert_eq!(tasks[0].model_duration_ms, 6_000);

        assert_eq!(tasks[1].task_id, "pid:100:1@req-6");
        assert_eq!(tasks[1].client_title, "Billing Migration");
        assert_eq!(tasks[1].request_count, 1);
        assert_eq!(tasks[1].span_duration_ms, 5_000);

        assert_eq!(tasks[2].task_id, "pid:100:1@req-1");
        assert_eq!(tasks[2].client_title, "Auth Refactor");
        assert_eq!(tasks[2].client_app.as_deref(), Some("Windows Terminal"));
        assert_eq!(tasks[2].client_cwd.as_deref(), Some("D:\\work\\firefly"));
        assert_eq!(tasks[2].client_pid, Some(100));
        assert_eq!(tasks[2].request_count, 5);
        assert_eq!(tasks[2].model_duration_ms, 2_000 + 3_000 + 4_000 + 1_000 + 2_000);
        assert_eq!(tasks[2].max_request_duration_ms, 4_000);
        assert_eq!(tasks[2].span_duration_ms, 33_000 + DEFAULT_IDLE_GAP_MS);
        assert_eq!(tasks[2].started_at, format_utc_ms(BASE_MS));
        assert_eq!(
            tasks[2].last_active_at,
            format_utc_ms(BASE_MS + 33_000 + DEFAULT_IDLE_GAP_MS)
        );
    }

    #[test]
    fn deduplicates_completed_and_active_by_request_id_and_pins_active_first() {
        let now_ms = BASE_MS + 120_000;

        // Long completed task on term-A (span = 60s), also racing in `active` with same request_id.
        let completed_a1 = make_sample("req-a1", "pid:1:1", "Long Finished Task", true, 0, 60_000);
        let mut stale_active_a1 =
            make_sample("req-a1", "pid:1:1", "Long Finished Task", true, 0, 58_000);
        stale_active_a1.is_active = true;
        stale_active_a1.is_retrying = true;

        // Short active task on term-B (started at +110s, so span at now_ms = 10s < 60s).
        let mut active_b1 = make_sample("req-b1", "pid:2:1", "Short Active Task", true, 110_000, 10_000);
        active_b1.is_active = true;
        active_b1.is_retrying = true;
        active_b1.retries = 2;

        let tasks = aggregate_terminal_tasks(
            &[completed_a1],
            &[stale_active_a1, active_b1],
            now_ms,
            DEFAULT_IDLE_GAP_MS,
            TerminalTaskSort::SpanDesc,
            10,
        );

        assert_eq!(tasks.len(), 2);

        // Active task is pinned first despite shorter span_duration_ms.
        assert_eq!(tasks[0].task_id, "pid:2:1@req-b1");
        assert!(tasks[0].is_active);
        assert!(tasks[0].is_retrying);
        assert_eq!(tasks[0].span_duration_ms, 10_000);
        assert_eq!(tasks[0].active_request_ids, vec!["req-b1".to_string()]);
        assert_eq!(tasks[0].retry_count, 2);
        assert_eq!(tasks[0].last_active_at, format_utc_ms(now_ms));

        // Deduplicated term-A preferred the completed sample (not active, not retrying, count = 1).
        assert_eq!(tasks[1].task_id, "pid:1:1@req-a1");
        assert!(!tasks[1].is_active);
        assert!(!tasks[1].is_retrying);
        assert_eq!(tasks[1].request_count, 1);
        assert_eq!(tasks[1].span_duration_ms, 60_000);
        assert_eq!(tasks[1].model_duration_ms, 60_000);
        assert!(tasks[1].active_request_ids.is_empty());
    }

    #[test]
    fn supports_all_sort_modes_and_limit_and_retry_error_counts() {
        // Verify sort parsing, canonical strings, and serde serialization.
        assert_eq!(TerminalTaskSort::parse("span_desc"), Some(TerminalTaskSort::SpanDesc));
        assert_eq!(TerminalTaskSort::parse("span"), Some(TerminalTaskSort::SpanDesc));
        assert_eq!(TerminalTaskSort::parse("model_desc"), Some(TerminalTaskSort::ModelDesc));
        assert_eq!(TerminalTaskSort::parse("model"), Some(TerminalTaskSort::ModelDesc));
        assert_eq!(TerminalTaskSort::parse("recent"), Some(TerminalTaskSort::Recent));
        assert_eq!(
            TerminalTaskSort::parse("last_active_desc"),
            Some(TerminalTaskSort::Recent)
        );
        assert_eq!(TerminalTaskSort::parse("invalid"), None);
        assert_eq!(TerminalTaskSort::SpanDesc.as_str(), "span_desc");
        assert_eq!(TerminalTaskSort::ModelDesc.as_str(), "model_desc");
        assert_eq!(TerminalTaskSort::Recent.as_str(), "recent");
        assert_eq!(
            serde_json::to_string(&TerminalTaskSort::ModelDesc).expect("serialize sort"),
            "\"model_desc\""
        );

        // Task A: largest span (100s), moderate model (20s), earliest end (100s).
        let mut a1 = make_sample("req-a1", "pid:1:1", "Task A", true, 0, 10_000);
        a1.retries = 1;
        let mut a2 = make_sample("req-a2", "pid:1:1", "Task A", true, 90_000, 10_000);
        a2.retries = 2;
        a2.is_error = true;

        // Task B: moderate span (50s), largest model (45s), middle end (150s).
        let mut b1 = make_sample("req-b1", "pid:2:1", "Task B", true, 100_000, 30_000);
        b1.is_error = true;
        let mut b2 = make_sample("req-b2", "pid:2:1", "Task B", true, 135_000, 15_000);
        b2.retries = 3;
        b2.is_error = true;

        // Task C: smallest span (15s), smallest model (15s), most recent end (215s).
        let c1 = make_sample("req-c1", "pid:3:1", "Task C", true, 200_000, 15_000);

        let completed = vec![a1, a2, b1, b2, c1];
        let now_ms = BASE_MS + 300_000;

        let by_span = aggregate_terminal_tasks(
            &completed,
            &[],
            now_ms,
            DEFAULT_IDLE_GAP_MS,
            TerminalTaskSort::SpanDesc,
            10,
        );
        let ids_span: Vec<&str> = by_span.iter().map(|t| t.task_id.as_str()).collect();
        assert_eq!(ids_span, vec!["pid:1:1@req-a1", "pid:2:1@req-b1", "pid:3:1@req-c1"]);

        // Verify retry, error, model, and max request duration counts on Task A & Task B.
        assert_eq!(by_span[0].request_count, 2);
        assert_eq!(by_span[0].retry_count, 3);
        assert_eq!(by_span[0].error_count, 1);
        assert_eq!(by_span[0].model_duration_ms, 20_000);
        assert_eq!(by_span[0].max_request_duration_ms, 10_000);
        assert_eq!(by_span[0].span_duration_ms, 100_000);

        assert_eq!(by_span[1].request_count, 2);
        assert_eq!(by_span[1].retry_count, 3);
        assert_eq!(by_span[1].error_count, 2);
        assert_eq!(by_span[1].model_duration_ms, 45_000);
        assert_eq!(by_span[1].max_request_duration_ms, 30_000);
        assert_eq!(by_span[1].span_duration_ms, 50_000);

        let by_model = aggregate_terminal_tasks(
            &completed,
            &[],
            now_ms,
            DEFAULT_IDLE_GAP_MS,
            TerminalTaskSort::ModelDesc,
            10,
        );
        let ids_model: Vec<&str> = by_model.iter().map(|t| t.task_id.as_str()).collect();
        assert_eq!(ids_model, vec!["pid:2:1@req-b1", "pid:1:1@req-a1", "pid:3:1@req-c1"]);

        let by_recent = aggregate_terminal_tasks(
            &completed,
            &[],
            now_ms,
            DEFAULT_IDLE_GAP_MS,
            TerminalTaskSort::Recent,
            10,
        );
        let ids_recent: Vec<&str> = by_recent.iter().map(|t| t.task_id.as_str()).collect();
        assert_eq!(ids_recent, vec!["pid:3:1@req-c1", "pid:2:1@req-b1", "pid:1:1@req-a1"]);

        // Limit truncation.
        let limited = aggregate_terminal_tasks(
            &completed,
            &[],
            now_ms,
            DEFAULT_IDLE_GAP_MS,
            TerminalTaskSort::SpanDesc,
            2,
        );
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].task_id, "pid:1:1@req-a1");
        assert_eq!(limited[1].task_id, "pid:2:1@req-b1");

        let zero_limit = aggregate_terminal_tasks(
            &completed,
            &[],
            now_ms,
            DEFAULT_IDLE_GAP_MS,
            TerminalTaskSort::SpanDesc,
            0,
        );
        assert!(zero_limit.is_empty());
    }

    #[test]
    fn cursor_from_recent_logs_tracks_upgrades_and_splits() {
        assert_eq!(cursor_from_recent_logs(&[], DEFAULT_IDLE_GAP_MS), None);

        let mut row1 = RequestLogRow::stub("log-1", "site-1", 200);
        row1.created_at = format_utc_ms(BASE_MS);
        row1.duration_ms = 2_000;
        row1.terminal_key = Some("pid:42:1".to_string());
        row1.client_title = Some("Windows Terminal · firefly".to_string());
        row1.client_title_is_explicit = false;

        // Upgrades title in place within idle gap.
        let mut row2 = RequestLogRow::stub("log-2", "site-1", 200);
        row2.created_at = format_utc_ms(BASE_MS + 10_000);
        row2.duration_ms = 3_000;
        row2.terminal_key = Some("pid:42:1".to_string());
        row2.client_title = Some("Feature Alpha".to_string());
        row2.client_title_is_explicit = true;

        let upgraded = cursor_from_recent_logs(&[row1.clone(), row2.clone()], DEFAULT_IDLE_GAP_MS)
            .expect("upgraded cursor");
        assert_eq!(upgraded.task_started_at, format_utc_ms(BASE_MS));
        assert_eq!(upgraded.task_started_at_ms, BASE_MS);
        assert_eq!(upgraded.last_ended_at_ms, BASE_MS + 13_000);
        assert_eq!(upgraded.title, "Feature Alpha");
        assert!(upgraded.title_is_explicit);

        // Splits on explicit title change within idle gap.
        let mut row3 = RequestLogRow::stub("log-3", "site-1", 200);
        row3.created_at = format_utc_ms(BASE_MS + 20_000);
        row3.duration_ms = 4_000;
        row3.terminal_key = Some("pid:42:1".to_string());
        row3.client_title = Some("Feature Beta".to_string());
        row3.client_title_is_explicit = true;

        let split_title = cursor_from_recent_logs(
            &[row1.clone(), row2.clone(), row3.clone()],
            DEFAULT_IDLE_GAP_MS,
        )
        .expect("title split cursor");
        assert_eq!(split_title.task_started_at, format_utc_ms(BASE_MS + 20_000));
        assert_eq!(split_title.task_started_at_ms, BASE_MS + 20_000);
        assert_eq!(split_title.last_ended_at_ms, BASE_MS + 24_000);
        assert_eq!(split_title.title, "Feature Beta");
        assert!(split_title.title_is_explicit);

        // Splits on idle gap > DEFAULT_IDLE_GAP_MS even with same explicit title.
        let mut row4 = RequestLogRow::stub("log-4", "site-1", 200);
        row4.created_at = format_utc_ms(BASE_MS + 24_001 + DEFAULT_IDLE_GAP_MS);
        row4.duration_ms = 5_000;
        row4.terminal_key = Some("pid:42:1".to_string());
        row4.client_title = Some("Feature Beta".to_string());
        row4.client_title_is_explicit = true;

        let split_idle =
            cursor_from_recent_logs(&[row1, row2, row3, row4], DEFAULT_IDLE_GAP_MS)
                .expect("idle split cursor");
        assert_eq!(
            split_idle.task_started_at,
            format_utc_ms(BASE_MS + 24_001 + DEFAULT_IDLE_GAP_MS)
        );
        assert_eq!(
            split_idle.task_started_at_ms,
            BASE_MS + 24_001 + DEFAULT_IDLE_GAP_MS
        );
        assert_eq!(
            split_idle.last_ended_at_ms,
            BASE_MS + 29_001 + DEFAULT_IDLE_GAP_MS
        );
        assert_eq!(split_idle.title, "Feature Beta");
        assert!(split_idle.title_is_explicit);
    }

    #[test]
    fn sample_from_log_row_skips_missing_terminal_key_and_computes_error_flag() {
        // Missing terminal_key -> None.
        let missing_key = RequestLogRow::stub("r-none", "site-1", 200);
        assert!(sample_from_log_row(&missing_key).is_none());

        // Blank terminal_key -> None.
        let mut blank_key = RequestLogRow::stub("r-blank", "site-1", 200);
        blank_key.terminal_key = Some("   ".to_string());
        assert!(sample_from_log_row(&blank_key).is_none());

        // Invalid created_at -> None.
        let mut bad_ts = RequestLogRow::stub("r-bad-ts", "site-1", 200);
        bad_ts.terminal_key = Some("pid:7:1".to_string());
        bad_ts.created_at = "not-a-timestamp".to_string();
        assert!(sample_from_log_row(&bad_ts).is_none());

        // Title fallback chain: client_title -> session_title -> "local-client".
        let mut row_client = RequestLogRow::stub("r-1", "site-1", 200);
        row_client.created_at = format_utc_ms(BASE_MS);
        row_client.duration_ms = 1_500;
        row_client.retries = 2;
        row_client.terminal_key = Some("pid:7:1".to_string());
        row_client.client_title = Some("Explicit Window".to_string());
        row_client.client_title_is_explicit = true;
        row_client.session_title = Some("Session Name".to_string());
        row_client.client_app = Some("VS Code".to_string());
        row_client.client_cwd = Some("/repo".to_string());
        row_client.client_pid = Some(7);

        let s1 = sample_from_log_row(&row_client).expect("sample with client_title");
        assert_eq!(s1.client_title, "Explicit Window");
        assert!(s1.client_title_is_explicit);
        assert_eq!(s1.ended_at_ms, BASE_MS + 1_500);
        assert_eq!(s1.retries, 2);
        assert!(!s1.is_error);
        assert!(!s1.is_active);
        assert!(!s1.is_retrying);

        let mut row_session = row_client.clone();
        row_session.client_title = None;
        row_session.status = Some(399);
        let s2 = sample_from_log_row(&row_session).expect("sample with session_title fallback");
        assert_eq!(s2.client_title, "Session Name");
        assert!(!s2.client_title_is_explicit);
        assert!(!s2.is_error);

        let mut row_default = row_session.clone();
        row_default.session_title = Some("  ".to_string());
        row_default.status = Some(400);
        let s3 = sample_from_log_row(&row_default).expect("sample with local-client fallback");
        assert_eq!(s3.client_title, "local-client");
        assert!(!s3.client_title_is_explicit);
        assert!(s3.is_error);

        let mut row_500 = row_default.clone();
        row_500.status = Some(502);
        assert!(sample_from_log_row(&row_500).expect("502 sample").is_error);

        let mut row_sse_err = row_client.clone();
        row_sse_err.status = Some(200);
        row_sse_err.error_code = Some("sse_probe_error".to_string());
        assert!(
            sample_from_log_row(&row_sse_err)
                .expect("200 + sse_probe_error sample")
                .is_error
        );

        let mut row_blank_err = row_client;
        row_blank_err.status = Some(200);
        row_blank_err.error_code = Some("   ".to_string());
        assert!(
            !sample_from_log_row(&row_blank_err)
                .expect("200 + blank error_code sample")
                .is_error
        );

        let mut row_none_status = row_default;
        row_none_status.status = None;
        assert!(
            sample_from_log_row(&row_none_status)
                .expect("None status sample")
                .is_error
        );
    }

    #[test]
    fn sample_from_live_request_handles_streaming_retrying_and_missing_terminal_key() {
        use crate::protocol::Protocol;

        let make_live = |id: &str, terminal_key: Option<&str>, phase: &str| LiveRequest {
            request_id: id.to_string(),
            site_id: "site-1".to_string(),
            site_name: "Site 1".to_string(),
            protocol: Protocol::Anthropic,
            path: "/v1/messages".to_string(),
            session_id: None,
            session_title: Some("Session Fallback".to_string()),
            terminal_key: terminal_key.map(str::to_string),
            client_title: Some("Live Window".to_string()),
            client_title_is_explicit: true,
            client_app: Some("Windows Terminal".to_string()),
            client_cwd: Some("D:\\work\\firefly".to_string()),
            client_pid: Some(777),
            task_started_at: Some(format_utc_ms(BASE_MS)),
            phase: phase.to_string(),
            attempt: 1,
            retries: 0,
            retry_in_ms: None,
            next_retry_at: None,
            started_at: format_utc_ms(BASE_MS),
            elapsed_ms: 4_500,
            reason: None,
            rate_limit_kind: None,
            message: None,
        };

        let now_ms = BASE_MS + 3_000;

        // Missing or blank terminal_key -> None.
        let no_key = make_live("live-none", None, "streaming");
        assert!(sample_from_live_request(&no_key, now_ms).is_none());

        let blank_key = make_live("live-blank", Some("   "), "streaming");
        assert!(sample_from_live_request(&blank_key, now_ms).is_none());

        // Invalid started_at -> None.
        let mut bad_ts = make_live("live-bad-ts", Some("pid:777:1"), "streaming");
        bad_ts.started_at = "invalid".to_string();
        assert!(sample_from_live_request(&bad_ts, now_ms).is_none());

        // Active streaming request: duration takes max(now - started, elapsed_ms).
        let streaming = make_live("live-stream", Some("  pid:777:1  "), "streaming");
        let s1 = sample_from_live_request(&streaming, now_ms).expect("streaming sample");
        assert_eq!(s1.request_id, "live-stream");
        assert_eq!(s1.terminal_key, "pid:777:1");
        assert_eq!(s1.client_title, "Live Window");
        assert!(s1.client_title_is_explicit);
        assert_eq!(s1.client_app.as_deref(), Some("Windows Terminal"));
        assert_eq!(s1.client_cwd.as_deref(), Some("D:\\work\\firefly"));
        assert_eq!(s1.client_pid, Some(777));
        assert_eq!(s1.started_at_ms, BASE_MS);
        assert_eq!(s1.ended_at_ms, now_ms);
        assert_eq!(s1.duration_ms, 4_500);
        assert!(s1.is_active);
        assert!(!s1.is_retrying);
        assert!(!s1.is_error);

        // Retrying request with session_title fallback.
        let mut retrying = make_live("live-retry", Some("pid:777:1"), "retrying");
        retrying.client_title = None;
        retrying.retries = 2;
        retrying.elapsed_ms = 1_000;
        let s2 = sample_from_live_request(&retrying, BASE_MS + 8_000).expect("retrying sample");
        assert_eq!(s2.client_title, "Session Fallback");
        assert!(!s2.client_title_is_explicit);
        assert_eq!(s2.duration_ms, 8_000);
        assert_eq!(s2.retries, 2);
        assert!(s2.is_active);
        assert!(s2.is_retrying);
        assert!(!s2.is_error);

        // Fallback to "local-client" when both client_title and session_title are blank/None.
        let mut fallback = retrying;
        fallback.session_title = Some("  ".to_string());
        let s3 = sample_from_live_request(&fallback, BASE_MS + 8_000).expect("fallback sample");
        assert_eq!(s3.client_title, "local-client");
        assert!(!s3.client_title_is_explicit);
    }

    #[test]
    fn trims_terminal_keys_and_explicit_titles_consistently() {
        assert!(!should_split_task(
            BASE_MS,
            "  Auth Refactor ",
            true,
            BASE_MS + 1_000,
            "auth refactor",
            true,
            DEFAULT_IDLE_GAP_MS,
        ));

        let s1 = make_sample("req-1", " pid:55:1 ", "  Auth Refactor ", true, 0, 2_000);
        let s2 = make_sample("req-2", "pid:55:1", "auth refactor", true, 5_000, 3_000);
        let tasks = aggregate_terminal_tasks(
            &[s1, s2],
            &[],
            BASE_MS + 10_000,
            DEFAULT_IDLE_GAP_MS,
            TerminalTaskSort::Recent,
            10,
        );
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].terminal_key, "pid:55:1");
        assert_eq!(tasks[0].task_id, "pid:55:1@req-1");
        assert_eq!(tasks[0].request_count, 2);
    }
}
