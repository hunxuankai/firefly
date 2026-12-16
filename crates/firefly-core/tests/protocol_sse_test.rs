use std::collections::HashMap;
use std::time::Duration;

use bytes::Bytes;
use firefly_core::config::SiteConfig;
use firefly_core::hooks::{
    AttemptDecision, AttemptFailureInput, DiagnosticsInput, HookContextInfo, NoopDispatcher,
    PluginDispatcher, RequestHookAction, RequestHookInput, ResponseBodyAction,
    ResponseHeadersAction, SseEventAction, SynthesizedSseEvent,
};
use firefly_core::live::{LiveEvent, LivePatch, LiveStateManager, LiveStatusSnapshot};
use firefly_core::protocol::{
    Protocol, RouteTarget, detect_protocol, heartbeat_frame, resolve_route,
};
use firefly_core::sse::{SseFrame, SseFrameParser};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

#[test]
fn route_resolution_handles_explicit_site_default_health_and_malformed_paths() {
    assert_eq!(resolve_route("/__firefly/health"), RouteTarget::Health);

    assert_eq!(
        resolve_route("/s/anyrouter/v1/messages"),
        RouteTarget::Site {
            site_id: "anyrouter".into(),
            upstream_path: "/v1/messages".into(),
        }
    );

    assert_eq!(
        resolve_route("/s/anyrouter"),
        RouteTarget::Site {
            site_id: "anyrouter".into(),
            upstream_path: "/".into(),
        }
    );

    assert_eq!(
        resolve_route("/s/anyrouter/"),
        RouteTarget::Site {
            site_id: "anyrouter".into(),
            upstream_path: "/".into(),
        }
    );

    assert_eq!(
        resolve_route("/v1/responses"),
        RouteTarget::DefaultSite {
            upstream_path: "/v1/responses".into(),
        }
    );

    // Normalizes missing leading slash and empty path
    assert_eq!(
        resolve_route("v1/messages"),
        RouteTarget::DefaultSite {
            upstream_path: "/v1/messages".into(),
        }
    );
    assert_eq!(
        resolve_route(""),
        RouteTarget::DefaultSite {
            upstream_path: "/".into(),
        }
    );

    // Malformed /s/ paths and traversal attempts must not resolve to RouteTarget::Site
    for malformed in [
        "/s/",
        "/s//v1/messages",
        "/s/../etc/passwd",
        "/s/..",
        "/s/.",
        "/s/foo..bar/v1/messages",
        "/s/%2e%2e/v1/messages",
        "/s/bad\\id/v1/messages",
    ] {
        assert!(
            matches!(resolve_route(malformed), RouteTarget::DefaultSite { .. }),
            "expected malformed path {malformed:?} to fall back to DefaultSite"
        );
    }
}

#[test]
fn protocol_detection_identifies_all_three_vendors_and_edge_cases() {
    // Anthropic
    assert_eq!(detect_protocol("/v1/messages"), Protocol::Anthropic);
    assert_eq!(
        detect_protocol("/v1/messages/count_tokens"),
        Protocol::Anthropic
    );
    assert_eq!(detect_protocol("/messages"), Protocol::Anthropic);
    assert_eq!(Protocol::Anthropic.as_str(), "anthropic");
    assert_eq!(Protocol::Anthropic.to_string(), "anthropic");

    // OpenAI
    assert_eq!(detect_protocol("/v1/responses"), Protocol::OpenAi);
    assert_eq!(detect_protocol("/v1/responses/resp_123"), Protocol::OpenAi);
    assert_eq!(detect_protocol("/responses"), Protocol::OpenAi);
    assert_eq!(detect_protocol("/responses/resp_123"), Protocol::OpenAi);
    assert_eq!(detect_protocol("/v1/chat/completions"), Protocol::OpenAi);
    assert_eq!(detect_protocol("/chat/completions"), Protocol::OpenAi);
    assert_eq!(detect_protocol("/v1/completions"), Protocol::OpenAi);
    assert_eq!(detect_protocol("/v1/embeddings"), Protocol::OpenAi);
    assert_eq!(detect_protocol("/v1/models"), Protocol::OpenAi);
    assert_eq!(Protocol::OpenAi.as_str(), "openai");
    assert_eq!(Protocol::OpenAi.to_string(), "openai");

    // Gemini (including /v1/models/<name>:action vs /v1/models)
    assert_eq!(
        detect_protocol("/v1beta/models/gemini-4-neon:generateContent"),
        Protocol::Gemini
    );
    assert_eq!(
        detect_protocol("/v1beta/models/gemini-2.5-pro:streamGenerateContent"),
        Protocol::Gemini
    );
    assert_eq!(
        detect_protocol("/v1/models/gemini-2.5-flash:generateContent"),
        Protocol::Gemini
    );
    assert_eq!(Protocol::Gemini.as_str(), "gemini");
    assert_eq!(Protocol::Gemini.to_string(), "gemini");

    // Unknown
    assert_eq!(detect_protocol("/custom/path"), Protocol::Unknown);
    assert_eq!(Protocol::Unknown.as_str(), "unknown");
    assert_eq!(Protocol::Unknown.to_string(), "unknown");

    // Serde lowercase serialization
    assert_eq!(
        serde_json::to_string(&Protocol::OpenAi).unwrap(),
        "\"openai\""
    );
    assert_eq!(
        serde_json::from_str::<Protocol>("\"anthropic\"").unwrap(),
        Protocol::Anthropic
    );
}

#[test]
fn heartbeat_frame_matches_protocol_and_endpoint() {
    assert_eq!(
        heartbeat_frame(Protocol::Anthropic, "/v1/messages"),
        b"event: ping\ndata: {\"type\":\"ping\"}\n\n"
    );
    assert_eq!(
        heartbeat_frame(Protocol::OpenAi, "/v1/responses"),
        b"event: ping\ndata: {\"type\":\"ping\"}\n\n"
    );
    assert_eq!(
        heartbeat_frame(Protocol::OpenAi, "/responses"),
        b"event: ping\ndata: {\"type\":\"ping\"}\n\n"
    );
    assert_eq!(
        heartbeat_frame(Protocol::OpenAi, "/v1/chat/completions"),
        b": ping\n\n"
    );
    assert_eq!(
        heartbeat_frame(
            Protocol::Gemini,
            "/v1beta/models/gemini-4-neon:streamGenerateContent"
        ),
        b": ping\n\n"
    );
    assert_eq!(
        heartbeat_frame(Protocol::Unknown, "/other"),
        b": ping\n\n"
    );
}

#[test]
fn sse_parser_handles_split_chunks_crlf_cr_multiline_and_utf8() {
    let mut parser = SseFrameParser::new();

    // Split mid-JSON and CRLF boundary
    assert!(parser.push(b"event: ping\r\ndata: {\"type\":\"pi").is_empty());
    let f = parser.push(b"ng\"}\r\n\r\nevent: error\ndata: {\"error\":{\"code\":429}}\n\n");
    assert_eq!(f.len(), 2);
    assert_eq!(f[0].event_type.as_deref(), Some("ping"));
    assert_eq!(f[0].data, r#"{"type":"ping"}"#);
    assert_eq!(f[0].effective_type(), Some("ping"));
    assert_eq!(f[1].event_type.as_deref(), Some("error"));
    assert_eq!(f[1].data, r#"{"error":{"code":429}}"#);
    assert_eq!(f[1].json.as_ref().unwrap()["error"]["code"], 429);

    // Split directly between \r and \n of \r\n\r\n
    assert!(parser.push(b"data: line1\r\ndata: line2\r\n\r").is_empty());
    let f = parser.push(b"\n");
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].data, "line1\nline2");
    assert_eq!(f[0].raw.as_ref(), b"data: line1\r\ndata: line2\r\n\r\n");

    // CR-only delimiter and multi-byte UTF-8 split across chunks
    assert!(parser.push(b"data: \xe4\xb8").is_empty());
    assert!(parser.push(b"\xad\r\r").is_empty()); // waits on trailing \r
    let f = parser.push(b"data: tail");
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].data, "中");

    // Flush remaining unterminated buffer on finish()
    let remaining = parser.finish();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].data, "tail");
    assert!(parser.finish().is_empty());

    // Byte-by-byte streaming across mixed line endings and single-space stripping
    let payload = b"data:  leading-space\r\n\ndata:no-space\n\r\ndata: cr-only\r\r";
    let mut byte_frames = Vec::new();
    for b in payload {
        byte_frames.extend(parser.push(&[*b]));
    }
    byte_frames.extend(parser.finish());
    assert_eq!(byte_frames.len(), 3);
    assert_eq!(byte_frames[0].data, " leading-space");
    assert_eq!(byte_frames[1].data, "no-space");
    assert_eq!(byte_frames[2].data, "cr-only");
}

#[test]
fn sse_frame_classifies_prelude_keepalive_and_committed_output() {
    let mut parser = SseFrameParser::new();

    // Pure comment keepalive
    let frames = parser.push(b": ping\n\n");
    assert_eq!(frames.len(), 1);
    assert!(frames[0].is_prelude_or_keepalive());
    assert!(!frames[0].is_progress_event());
    assert!(!frames[0].has_committed_output());

    // Ping event
    let frames = parser.push(b"event: ping\ndata: {\"type\":\"ping\"}\n\n");
    assert!(frames[0].is_prelude_or_keepalive());
    assert!(!frames[0].is_progress_event());
    assert!(!frames[0].has_committed_output());

    // Anthropic message_start prelude
    let frames = parser.push(
        b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\n\n",
    );
    assert!(frames[0].is_prelude_or_keepalive());
    assert!(frames[0].is_progress_event());
    assert!(!frames[0].has_committed_output());

    // OpenAI Responses prelude frames
    let frames = parser.push(
        b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\",\"output\":[]}}\n\n\
          data: {\"type\":\"response.in_progress\",\"response\":{\"id\":\"r1\",\"output\":[]}}\n\n\
          data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"message\",\"content\":[]}}\n\n\
          data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"reasoning\",\"summary\":[]}}\n\n\
          data: {\"type\":\"response.content_part.added\",\"part\":{\"type\":\"output_text\",\"text\":\"\"}}\n\n",
    );
    assert_eq!(frames.len(), 5);
    for frame in &frames {
        assert!(
            frame.is_prelude_or_keepalive(),
            "expected prelude for {}",
            frame.data
        );
        assert!(
            !frame.has_committed_output(),
            "expected no committed output for {}",
            frame.data
        );
    }

    // Inline error before output: not prelude, not committed output (retry allowed)
    let frames = parser.push(
        b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\"}}\n\n",
    );
    assert!(!frames[0].is_prelude_or_keepalive());
    assert!(!frames[0].has_committed_output());

    // response.failed WITHOUT embedded output: retry allowed
    let frames = parser.push(
        b"data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"output\":[]}}\n\n",
    );
    assert!(!frames[0].is_prelude_or_keepalive());
    assert!(!frames[0].has_committed_output());

    // response.failed WITH embedded output: output IS committed (must NOT replay!)
    let frames = parser.push(
        b"data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"output\":[{\"type\":\"message\"}]}}\n\n",
    );
    assert!(!frames[0].is_prelude_or_keepalive());
    assert!(frames[0].has_committed_output());

    // [DONE] sentinel
    let frames = parser.push(b"data: [DONE]\n\n");
    assert!(!frames[0].is_prelude_or_keepalive());
    assert!(!frames[0].has_committed_output());

    // Anthropic text delta -> committed output
    let frames = parser.push(
        b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n",
    );
    assert!(!frames[0].is_prelude_or_keepalive());
    assert!(frames[0].has_committed_output());

    // OpenAI Chat delta -> committed output
    let frames = parser.push(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n",
    );
    assert!(frames[0].has_committed_output());

    // Gemini candidate text -> committed output
    let frames = parser.push(
        b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello\"}]}}]}\n\n",
    );
    assert!(frames[0].has_committed_output());

    // response.output_item.added for function_call -> committed output
    let frames = parser.push(
        b"data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"name\":\"search\"}}\n\n",
    );
    assert!(!frames[0].is_prelude_or_keepalive());
    assert!(frames[0].has_committed_output());

    // response.output_item.added for reasoning WITH encrypted_content -> committed output
    let frames = parser.push(
        b"data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"reasoning\",\"encrypted_content\":\"abc\"}}\n\n",
    );
    assert!(!frames[0].is_prelude_or_keepalive());
    assert!(frames[0].has_committed_output());

    // to_wire_bytes formats synthesized frames when raw is empty
    let synth = SseFrame {
        raw: Bytes::new(),
        event_type: Some("ping".into()),
        data: r#"{"type":"ping"}"#.into(),
        json: None,
    };
    assert_eq!(
        synth.to_wire_bytes().as_ref(),
        b"event: ping\ndata: {\"type\":\"ping\"}\n\n"
    );
}

#[tokio::test]
async fn live_state_tracks_lifecycle_events_controls_and_atomic_status_file() {
    let dir = TempDir::new().unwrap();
    let status_path = dir.path().join("live-status.json");
    let live = LiveStateManager::new(Some(status_path.clone()));
    let mut rx = live.subscribe();

    let mut guard = live.register(
        "req-1",
        "anyrouter",
        "AnyRouter",
        Protocol::Anthropic,
        "/v1/messages",
    );

    // Broadcast Started event
    match rx.recv().await.unwrap() {
        LiveEvent::Started { request } => {
            assert_eq!(request.request_id, "req-1");
            assert_eq!(request.site_id, "anyrouter");
            assert_eq!(request.phase, "connecting");
            assert_eq!(request.attempt, 1);
        }
        other => panic!("expected Started event, got {other:?}"),
    }

    // Update to retrying
    live.update(
        "req-1",
        LivePatch {
            phase: Some("retrying".into()),
            attempt: Some(3),
            retries: Some(2),
            retry_in_ms: Some(2500),
            reason: Some("rate_limit".into()),
            rate_limit_kind: Some("concurrency".into()),
            message: Some("Waiting for concurrency slot".into()),
            ..Default::default()
        },
    );

    match rx.recv().await.unwrap() {
        LiveEvent::Updated { request } => {
            assert_eq!(request.phase, "retrying");
            assert_eq!(request.attempt, 3);
            assert_eq!(request.retries, 2);
            assert_eq!(request.retry_in_ms, Some(2500));
            assert!(request.next_retry_at.is_some());
            assert_eq!(request.rate_limit_kind.as_deref(), Some("concurrency"));
        }
        other => panic!("expected Updated event, got {other:?}"),
    }

    // Verify atomic live-status.json contents
    live.flush_status_file();
    let raw = std::fs::read_to_string(&status_path).unwrap();
    let snap: LiveStatusSnapshot = serde_json::from_str(&raw).unwrap();
    assert_eq!(snap.active_count, 1);
    assert_eq!(snap.retrying_count, 1);
    assert_eq!(snap.requests.len(), 1);
    assert_eq!(snap.requests[0].site_id, "anyrouter");
    assert_eq!(snap.requests[0].phase, "retrying");

    // retry_now wakes the waiter
    let notify = guard.retry_notify();
    assert!(live.retry_now("req-1"));
    assert!(!live.retry_now("missing"));
    tokio::time::timeout(Duration::from_millis(200), notify.notified())
        .await
        .expect("retry_now should wake waiter");

    // cancel_request cancels the token
    let cancel = guard.cancel_token();
    assert!(!cancel.is_cancelled());
    assert!(live.cancel_request("req-1"));
    assert!(!live.cancel_request("missing"));
    assert!(cancel.is_cancelled());

    // Clear retry_in via patch and emit custom PluginUpdateCheck event
    live.update(
        "req-1",
        LivePatch {
            phase: Some("streaming".into()),
            clear_retry_in: true,
            ..Default::default()
        },
    );
    match rx.recv().await.unwrap() {
        LiveEvent::Updated { request } => {
            assert_eq!(request.phase, "streaming");
            assert_eq!(request.retry_in_ms, None);
            assert_eq!(request.next_retry_at, None);
        }
        other => panic!("expected Updated event, got {other:?}"),
    }

    live.emit_event(LiveEvent::PluginUpdateCheck {
        plugin_id: "auto-retry".into(),
        latest_version: Some("1.1.0".into()),
        has_update: true,
        error: None,
    });
    match rx.recv().await.unwrap() {
        LiveEvent::PluginUpdateCheck {
            plugin_id,
            latest_version,
            has_update,
            error,
        } => {
            assert_eq!(plugin_id, "auto-retry");
            assert_eq!(latest_version.as_deref(), Some("1.1.0"));
            assert!(has_update);
            assert!(error.is_none());
        }
        other => panic!("expected PluginUpdateCheck event, got {other:?}"),
    }

    // mark_finished removes entry and emits Finished once (Drop must not duplicate)
    guard.mark_finished(Some(200));
    match rx.recv().await.unwrap() {
        LiveEvent::Finished {
            request_id, status, ..
        } => {
            assert_eq!(request_id, "req-1");
            assert_eq!(status, Some(200));
        }
        other => panic!("expected Finished event, got {other:?}"),
    }

    drop(guard);
    assert!(live.snapshot().is_empty());

    // Dropping a guard without mark_finished auto-finishes it
    let guard2 = live.register("req-2", "openai", "OpenAI", Protocol::OpenAi, "/v1/responses");
    let _ = rx.recv().await.unwrap(); // Started
    assert_eq!(live.snapshot().len(), 1);
    drop(guard2);
    assert!(live.snapshot().is_empty());
    match rx.recv().await.unwrap() {
        LiveEvent::Finished {
            request_id, status, ..
        } => {
            assert_eq!(request_id, "req-2");
            assert_eq!(status, None);
        }
        other => panic!("expected Finished event on drop, got {other:?}"),
    }

    // Status file reflects empty state after drop
    let final_raw = std::fs::read_to_string(&status_path).unwrap();
    let final_snap: LiveStatusSnapshot = serde_json::from_str(&final_raw).unwrap();
    assert_eq!(final_snap.active_count, 0);
    assert_eq!(final_snap.retrying_count, 0);
}

#[tokio::test]
async fn noop_dispatcher_returns_pass_and_default_timeouts() {
    let dispatcher = NoopDispatcher;
    let site = SiteConfig {
        id: "test".into(),
        name: "Test".into(),
        base_url: "https://example.com".into(),
        protocols: vec!["anthropic".into()],
        auth_mode: Default::default(),
        api_key: None,
        proxy_url: None,
        plugins: Vec::new(),
    };
    let ctx = HookContextInfo {
        request_id: "req-1".into(),
        site: site.clone(),
        protocol: Protocol::Anthropic,
        method: "POST".into(),
        path: "/v1/messages".into(),
        query: None,
        attempt: 1,
        bucket_retries: HashMap::new(),
        total_retries: 0,
        elapsed_ms: 0,
        cancel: CancellationToken::new(),
    };

    let req_res = dispatcher
        .on_request(
            &ctx,
            &RequestHookInput {
                method: "POST".into(),
                path: "/v1/messages".into(),
                query: None,
                headers: HashMap::new(),
                body: Bytes::new(),
                body_is_compressed: false,
            },
        )
        .await;
    assert!(matches!(req_res.value, RequestHookAction::Pass));
    assert!(req_res.executions.is_empty());

    let attempt_res = dispatcher
        .classify_attempt(
            &ctx,
            &AttemptFailureInput {
                stage: "headers".into(),
                status: Some(429),
                headers: HashMap::new(),
                body_text: None,
                sse_event: None,
                connect_error_code: None,
                is_pre_connect: false,
                consecutive_connect_retries: 0,
                output_committed: false,
                has_response_output: false,
            },
        )
        .await;
    assert_eq!(attempt_res.value, AttemptDecision::Pass);

    let hdr_res = dispatcher
        .on_response_headers(&ctx, 200, &HashMap::new())
        .await;
    assert_eq!(hdr_res.value, ResponseHeadersAction::Pass);

    let frame = SseFrame {
        raw: Bytes::from_static(b"data: {}\n\n"),
        event_type: None,
        data: "{}".into(),
        json: Some(serde_json::json!({})),
    };
    let sse_res = dispatcher.on_sse_event(&ctx, &frame, false).await;
    assert_eq!(sse_res.value, SseEventAction::Pass);

    let body_res = dispatcher
        .on_response_body(&ctx, 200, "application/json", &Bytes::from_static(b"{}"), false)
        .await;
    assert_eq!(body_res.value, ResponseBodyAction::Pass);

    let diag_res = dispatcher
        .on_enrich_diagnostics(&ctx, &DiagnosticsInput::default())
        .await;
    assert!(diag_res.value.session_id.is_none());
    assert!(diag_res.value.extra.is_empty());

    assert_eq!(dispatcher.site_timeouts(&site), (15_000, 300_000));

    let synth_ev = SynthesizedSseEvent {
        event: Some("message_stop".into()),
        data: r#"{"type":"message_stop"}"#.into(),
    };
    assert_eq!(
        synth_ev.to_wire_bytes().as_ref(),
        b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
}
