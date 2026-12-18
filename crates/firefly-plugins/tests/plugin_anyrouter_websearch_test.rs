use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{head, post};
use firefly_core::client_source::HeaderOnlyClientSourceResolver;
use firefly_core::config::{AppConfig, AuthMode, SiteConfig, SitePluginBinding};
use firefly_core::db::Database;
use firefly_core::live::{LiveEvent, LiveStateManager};
use firefly_core::proxy::{ProxyState, SiteClientPool, router as proxy_router};
use firefly_plugins::PluginManager;
use firefly_plugins::bridge::BridgeDeps;
use firefly_plugins::manifest::PluginSource;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

struct ProxyHarness {
    _tmp: TempDir,
    proxy_base_url: String,
    live: LiveStateManager,
    manager: PluginManager,
    client: reqwest::Client,
}

async fn spawn_axum(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral localhost port");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve axum");
    });
    format!("http://{addr}")
}

async fn start_proxy_with_anyrouter_websearch(
    upstream_base_url: String,
    auth_mode: AuthMode,
    api_key: Option<String>,
    plugin_config: Value,
) -> ProxyHarness {
    let tmp = TempDir::new().expect("create temp dir");
    let db = Database::open(&tmp.path().join("firefly.db")).expect("open sqlite db");
    let live = LiveStateManager::new(None);
    let clients = Arc::new(SiteClientPool::new());

    let site = SiteConfig {
        id: "anyrouter".to_string(),
        name: "AnyRouter".to_string(),
        base_url: upstream_base_url,
        protocols: vec!["anthropic".into(), "gemini".into()],
        auth_mode,
        api_key,
        proxy_url: None,
        plugins: vec![SitePluginBinding {
            plugin_id: "anyrouter-websearch".to_string(),
            enabled: true,
            config: plugin_config,
        }],
    };

    let app_cfg = AppConfig {
        active_site_id: Some("anyrouter".to_string()),
        sites: vec![site],
        ..AppConfig::default()
    };
    let config = Arc::new(RwLock::new(app_cfg));

    let deps = BridgeDeps::new(db.clone(), live.clone(), clients.clone(), None);
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("create empty plugins dir");

    let manager = PluginManager::new(plugins_dir, config.clone(), deps)
        .await
        .expect("init PluginManager with embedded built-ins");

    let proxy_state = ProxyState {
        config,
        clients,
        db,
        live: live.clone(),
        dispatcher: Arc::new(manager.clone()),
        proxy_local_addr: None,
        client_resolver: Arc::new(HeaderOnlyClientSourceResolver),
    };
    let proxy_base_url = spawn_axum(proxy_router(proxy_state)).await;

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("build test client");

    ProxyHarness {
        _tmp: tmp,
        proxy_base_url,
        live,
        manager,
        client,
    }
}

fn parse_sse_frames(raw: &str) -> Vec<(Option<String>, Value)> {
    let mut frames = Vec::new();
    for block in raw.split("\n\n") {
        let trimmed = block.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut event_name: Option<String> = None;
        let mut data_lines: Vec<&str> = Vec::new();
        for line in trimmed.lines() {
            if let Some(ev) = line.strip_prefix("event:") {
                event_name = Some(ev.trim().to_string());
            } else if let Some(data) = line.strip_prefix("data:") {
                data_lines.push(data.trim());
            }
        }
        if !data_lines.is_empty() {
            let joined = data_lines.join("\n");
            let parsed: Value = serde_json::from_str(&joined)
                .unwrap_or_else(|e| panic!("invalid SSE JSON '{joined}': {e}"));
            frames.push((event_name, parsed));
        }
    }
    frames
}

#[derive(Clone, Default)]
struct RedirectorState {
    auth_leaked: Arc<AtomicBool>,
    hits: Arc<AtomicUsize>,
}

async fn spawn_mock_redirector(state: RedirectorState) -> String {
    let record_auth = |st: &RedirectorState, headers: &HeaderMap| {
        st.hits.fetch_add(1, Ordering::SeqCst);
        if headers.contains_key("authorization")
            || headers.contains_key("x-api-key")
            || headers.contains_key("x-goog-api-key")
        {
            st.auth_leaked.store(true, Ordering::SeqCst);
        }
    };

    let redirect_docs = move |State(st): State<RedirectorState>, headers: HeaderMap| async move {
        record_auth(&st, &headers);
        let mut out = HeaderMap::new();
        out.insert(
            "location",
            HeaderValue::from_static("https://docs.claude.com/en/overview"),
        );
        (StatusCode::FOUND, out).into_response()
    };

    let redirect_other = move |State(st): State<RedirectorState>, headers: HeaderMap| async move {
        record_auth(&st, &headers);
        let mut out = HeaderMap::new();
        out.insert(
            "location",
            HeaderValue::from_static("https://other-site.example/article"),
        );
        (StatusCode::FOUND, out).into_response()
    };

    let redirect_get_only_head =
        move |State(st): State<RedirectorState>, headers: HeaderMap| async move {
            record_auth(&st, &headers);
            StatusCode::METHOD_NOT_ALLOWED.into_response()
        };

    let redirect_get_only_get =
        move |State(st): State<RedirectorState>, headers: HeaderMap| async move {
            record_auth(&st, &headers);
            let mut out = HeaderMap::new();
            out.insert(
                "location",
                HeaderValue::from_static("https://claude.com/blog/release"),
            );
            (StatusCode::FOUND, out).into_response()
        };

    let redirect_broken = move |State(st): State<RedirectorState>, headers: HeaderMap| async move {
        record_auth(&st, &headers);
        (StatusCode::INTERNAL_SERVER_ERROR, "broken redirect").into_response()
    };

    let redirect_slow = move |State(st): State<RedirectorState>, headers: HeaderMap| async move {
        record_auth(&st, &headers);
        tokio::time::sleep(Duration::from_millis(900)).await;
        let mut out = HeaderMap::new();
        out.insert(
            "location",
            HeaderValue::from_static("https://docs.claude.com/en/too-slow"),
        );
        (StatusCode::FOUND, out).into_response()
    };

    let router = Router::new()
        .route(
            "/grounding-api-redirect/docs",
            head(redirect_docs).get(redirect_docs),
        )
        .route(
            "/grounding-api-redirect/other",
            head(redirect_other).get(redirect_other),
        )
        .route(
            "/grounding-api-redirect/get-only",
            head(redirect_get_only_head).get(redirect_get_only_get),
        )
        .route(
            "/grounding-api-redirect/broken",
            head(redirect_broken).get(redirect_broken),
        )
        .route(
            "/grounding-api-redirect/slow",
            head(redirect_slow).get(redirect_slow),
        )
        .with_state(state);

    spawn_axum(router).await
}

#[tokio::test]
async fn normal_anthropic_messages_passes_through_without_calling_gemini() {
    let anthropic_hits = Arc::new(AtomicUsize::new(0));
    let gemini_hits = Arc::new(AtomicUsize::new(0));

    let a_hits = anthropic_hits.clone();
    let g_hits = gemini_hits.clone();

    let upstream = Router::new()
        .route(
            "/v1/messages",
            post(move || {
                let hits = a_hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        [("content-type", "application/json")],
                        r#"{"id":"msg_normal","type":"message","role":"assistant","content":[{"type":"text","text":"normal reply"}],"stop_reason":"end_turn"}"#,
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/v1beta/models/gemini-4-neon:generateContent",
            post(move || {
                let hits = g_hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, "{}").into_response()
                }
            }),
        );

    let upstream_url = spawn_axum(upstream).await;
    let harness = start_proxy_with_anyrouter_websearch(
        upstream_url,
        AuthMode::UseSiteKey,
        Some("sk-anyrouter-secret".to_string()),
        json!({}),
    )
    .await;

    // Verify embedded built-in plugin metadata.
    let loaded = harness
        .manager
        .get_plugin("anyrouter-websearch")
        .expect("built-in anyrouter-websearch plugin must be embedded and loaded");
    assert_eq!(loaded.source, PluginSource::BuiltIn);
    assert_eq!(loaded.manifest.display_name, "AnyRouter 搜索复活");
    assert!(loaded.readme.as_deref().is_some_and(|r| !r.is_empty()));

    let resp = harness
        .client
        .post(format!("{}/v1/messages", harness.proxy_base_url))
        .header("content-type", "application/json")
        .json(&json!({
            "model": "gemini-4-neon-cc-format",
            "max_tokens": 1024,
            "messages": [
                { "role": "user", "content": "Hello without web search" }
            ],
            "tools": [
                { "name": "read_file", "description": "Read a file", "input_schema": { "type": "object" } }
            ]
        }))
        .send()
        .await
        .expect("normal messages request should succeed");

    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("parse normal response");
    assert_eq!(body["id"], json!("msg_normal"));
    assert_eq!(body["content"][0]["text"], json!("normal reply"));
    assert_eq!(
        anthropic_hits.load(Ordering::SeqCst),
        1,
        "normal Anthropic request must hit /v1/messages directly"
    );
    assert_eq!(
        gemini_hits.load(Ordering::SeqCst),
        0,
        "Gemini endpoint must NOT be called when web_search_* tool is absent"
    );
}

#[tokio::test]
async fn streaming_websearch_intercepts_resolves_redirects_filters_domains_and_never_leaks_auth() {
    #[derive(Clone)]
    struct MockUpstreamState {
        anthropic_hits: Arc<AtomicUsize>,
        gemini_hits: Arc<AtomicUsize>,
        captured_gemini_auth: Arc<tokio::sync::Mutex<Option<(String, String)>>>,
        captured_gemini_body: Arc<tokio::sync::Mutex<Option<Value>>>,
        redirector_url: String,
    }

    let redirector_state = RedirectorState::default();
    let redirector_url = spawn_mock_redirector(redirector_state.clone()).await;

    let up_state = MockUpstreamState {
        anthropic_hits: Arc::new(AtomicUsize::new(0)),
        gemini_hits: Arc::new(AtomicUsize::new(0)),
        captured_gemini_auth: Arc::new(tokio::sync::Mutex::new(None)),
        captured_gemini_body: Arc::new(tokio::sync::Mutex::new(None)),
        redirector_url: redirector_url.clone(),
    };

    let upstream = Router::new()
        .route(
            "/v1/messages",
            post(|State(st): State<MockUpstreamState>| async move {
                st.anthropic_hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::INTERNAL_SERVER_ERROR, "should not be called").into_response()
            }),
        )
        .route(
            "/v1beta/models/gemini-4-neon:generateContent",
            post(
                |State(st): State<MockUpstreamState>, headers: HeaderMap, body: axum::body::Bytes| async move {
                    st.gemini_hits.fetch_add(1, Ordering::SeqCst);
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let goog_key = headers
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    *st.captured_gemini_auth.lock().await = Some((auth, goog_key));
                    let parsed: Value =
                        serde_json::from_slice(&body).expect("valid Gemini request JSON");
                    *st.captured_gemini_body.lock().await = Some(parsed);

                    let payload = json!({
                        "candidates": [{
                            "content": {
                                "parts": [
                                    { "text": "Claude Code is Anthropic's agentic coding CLI. " },
                                    { "text": "See the official documentation for details." }
                                ]
                            },
                            "groundingMetadata": {
                                "groundingChunks": [
                                    {
                                        "web": {
                                            "title": "Claude Code Docs",
                                            "uri": format!("{}/grounding-api-redirect/docs", st.redirector_url)
                                        }
                                    },
                                    {
                                        "web": {
                                            "title": "Claude Code Docs Duplicate",
                                            "uri": format!("{}/grounding-api-redirect/docs", st.redirector_url)
                                        }
                                    },
                                    {
                                        "web": {
                                            "title": "Claude Blog Release",
                                            "uri": format!("{}/grounding-api-redirect/get-only", st.redirector_url)
                                        }
                                    },
                                    {
                                        "web": {
                                            "title": "Unrelated Site",
                                            "uri": format!("{}/grounding-api-redirect/other", st.redirector_url)
                                        }
                                    },
                                    {
                                        "web": {
                                            "title": "Broken Redirect",
                                            "uri": format!("{}/grounding-api-redirect/broken", st.redirector_url)
                                        }
                                    },
                                    {
                                        "web": {
                                            "title": "Slow Redirect",
                                            "uri": format!("{}/grounding-api-redirect/slow", st.redirector_url)
                                        }
                                    }
                                ]
                            }
                        }]
                    });
                    (
                        StatusCode::OK,
                        [("content-type", "application/json")],
                        payload.to_string(),
                    )
                        .into_response()
                },
            ),
        )
        .with_state(up_state.clone());

    let upstream_url = spawn_axum(upstream).await;
    let site_key = "sk-anyrouter-super-secret";
    let harness = start_proxy_with_anyrouter_websearch(
        upstream_url,
        AuthMode::UseSiteKey,
        Some(site_key.to_string()),
        json!({
            "redirectTimeoutMs": 500,
            "maxRedirectConcurrency": 4
        }),
    )
    .await;

    let resp = harness
        .client
        .post(format!("{}/v1/messages", harness.proxy_base_url))
        .header("content-type", "application/json")
        .json(&json!({
            "model": "gemini-4-neon-cc-format",
            "max_tokens": 32000,
            "stream": true,
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "text",
                            "text": "Perform a web search for the query: Claude Code documentation"
                        }
                    ]
                }
            ],
            "tools": [
                {
                    "type": "web_search_20250305",
                    "name": "web_search",
                    "max_uses": 8,
                    "allowed_domains": ["claude.com"]
                }
            ],
            "tool_choice": { "type": "tool", "name": "web_search" }
        }))
        .send()
        .await
        .expect("streaming websearch request should succeed");

    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        content_type.contains("text/event-stream"),
        "expected SSE content-type, got: {content_type}"
    );
    let sse_text = resp.text().await.expect("read SSE response");

    assert_eq!(
        up_state.anthropic_hits.load(Ordering::SeqCst),
        0,
        "Anthropic /v1/messages must NOT be called when web_search_20250305 is intercepted"
    );
    assert_eq!(up_state.gemini_hits.load(Ordering::SeqCst), 1);

    // Verify site auth delegation to Gemini endpoint.
    let (auth_hdr, goog_hdr) = up_state
        .captured_gemini_auth
        .lock()
        .await
        .clone()
        .expect("Gemini auth headers captured");
    assert_eq!(auth_hdr, format!("Bearer {site_key}"));
    assert_eq!(goog_hdr, site_key);

    // Verify NO auth header ever leaked to the redirector!
    assert!(
        redirector_state.hits.load(Ordering::SeqCst) >= 5,
        "redirector should have been called for redirect resolution"
    );
    assert!(
        !redirector_state.auth_leaked.load(Ordering::SeqCst),
        "site API key must NEVER be sent to redirector"
    );

    // Verify Gemini request payload.
    let gemini_body = up_state
        .captured_gemini_body
        .lock()
        .await
        .clone()
        .expect("Gemini payload captured");
    assert_eq!(gemini_body["tools"], json!([{ "google_search": {} }]));
    assert_eq!(
        gemini_body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        json!(0)
    );
    let prompt_text = gemini_body["contents"][0]["parts"][0]["text"]
        .as_str()
        .expect("Gemini prompt text");
    assert!(prompt_text.contains("Claude Code documentation"));
    assert!(prompt_text.contains("site:claude.com"));

    // Verify complete Anthropic SSE event sequence.
    let frames = parse_sse_frames(&sse_text);
    let event_names: Vec<&str> = frames
        .iter()
        .map(|(ev, _)| ev.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(
        event_names,
        vec![
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "content_block_start",
            "content_block_stop",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop",
        ]
    );

    assert_eq!(
        frames[0].1["message"]["model"],
        json!("gemini-4-neon-cc-format")
    );
    assert_eq!(
        frames[1].1["content_block"]["type"],
        json!("server_tool_use")
    );
    assert_eq!(frames[1].1["content_block"]["name"], json!("web_search"));
    let tool_use_id = frames[1].1["content_block"]["id"]
        .as_str()
        .expect("srvtoolu id");
    assert!(tool_use_id.starts_with("srvtoolu_"));

    assert_eq!(frames[2].1["delta"]["type"], json!("input_json_delta"));
    let partial_json: Value = serde_json::from_str(
        frames[2].1["delta"]["partial_json"]
            .as_str()
            .expect("partial_json"),
    )
    .expect("parse partial_json");
    assert_eq!(partial_json["query"], json!("Claude Code documentation"));

    assert_eq!(
        frames[4].1["content_block"]["type"],
        json!("web_search_tool_result")
    );
    assert_eq!(frames[4].1["content_block"]["tool_use_id"], json!(tool_use_id));
    let results = frames[4].1["content_block"]["content"]
        .as_array()
        .expect("results array");
    let urls: Vec<&str> = results
        .iter()
        .filter_map(|r| r["url"].as_str())
        .collect();
    assert_eq!(
        urls,
        vec![
            "https://docs.claude.com/en/overview",
            "https://claude.com/blog/release",
        ],
        "resolved URLs should be deduplicated, handle 405->GET fallback, drop broken/slow non-matching hosts, and filter by allowed_domains"
    );
    for item in results {
        assert_eq!(item["type"], json!("web_search_result"));
        assert_eq!(item["encrypted_content"], json!(""));
        assert!(item["page_age"].is_null());
    }

    assert_eq!(frames[7].1["delta"]["type"], json!("text_delta"));
    assert_eq!(
        frames[7].1["delta"]["text"],
        json!("Claude Code is Anthropic's agentic coding CLI. See the official documentation for details.")
    );
    assert_eq!(frames[9].1["delta"]["stop_reason"], json!("end_turn"));

    // Verify metric incremented.
    assert_eq!(
        harness
            .manager
            .deps()
            .metrics_snapshot()
            .get("websearch_revived_total"),
        Some(&1)
    );

    // Also test without allowed_domains + with blocked_domains: broken redirect gracefully falls back to original URI.
    let fallback_resp = harness
        .client
        .post(format!("{}/v1/messages", harness.proxy_base_url))
        .header("content-type", "application/json")
        .json(&json!({
            "model": "gemini-4-neon-cc-format",
            "stream": false,
            "messages": [{ "role": "user", "content": "Fallback check" }],
            "tools": [
                {
                    "type": "web_search_20250305",
                    "name": "web_search",
                    "blocked_domains": ["other-site.example"]
                }
            ]
        }))
        .send()
        .await
        .expect("fallback request should succeed");
    assert_eq!(fallback_resp.status(), StatusCode::OK);
    let fallback_json: Value = fallback_resp.json().await.expect("parse fallback json");
    let fb_urls: Vec<&str> = fallback_json["content"][1]["content"]
        .as_array()
        .expect("results array")
        .iter()
        .filter_map(|r| r["url"].as_str())
        .collect();
    assert!(
        fb_urls.contains(&"https://docs.claude.com/en/overview"),
        "resolved URL missing: {fb_urls:?}"
    );
    assert!(
        fb_urls.iter().any(|u| u.ends_with("/grounding-api-redirect/broken")),
        "broken redirect must fall back to original URI: {fb_urls:?}"
    );
    assert!(
        fb_urls.iter().any(|u| u.ends_with("/grounding-api-redirect/slow")),
        "timed-out redirect must fall back to original URI: {fb_urls:?}"
    );
    assert!(
        !fb_urls.iter().any(|u| u.contains("other-site.example")),
        "blocked_domains must filter out other-site.example: {fb_urls:?}"
    );
}

#[tokio::test]
async fn retries_on_gemini_429_and_reports_live_retry_state() {
    let gemini_hits = Arc::new(AtomicUsize::new(0));
    let g_hits = gemini_hits.clone();

    let upstream = Router::new().route(
        "/v1beta/models/gemini-4-neon:generateContent",
        post(move || {
            let hits = g_hits.clone();
            async move {
                let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        [("content-type", "application/json")],
                        r#"{"error":{"code":429,"message":"Too many requests per min (RPM)"}}"#,
                    )
                        .into_response();
                }
                (
                    StatusCode::OK,
                    [("content-type", "application/json")],
                    json!({
                        "candidates": [{
                            "content": { "parts": [{ "text": "Recovered search summary" }] },
                            "groundingMetadata": {
                                "groundingChunks": [
                                    { "web": { "title": "Firefly", "uri": "https://docs.claude.com/firefly" } }
                                ]
                            }
                        }]
                    })
                    .to_string(),
                )
                    .into_response()
            }
        }),
    );

    let upstream_url = spawn_axum(upstream).await;
    let harness = start_proxy_with_anyrouter_websearch(
        upstream_url,
        AuthMode::UseSiteKey,
        Some("sk-retry-test".to_string()),
        json!({
            "maxSearchRetries": 3,
            "retryDelayMs": 40,
            "resolveRedirects": false
        }),
    )
    .await;

    let mut live_rx = harness.live.subscribe();

    let resp = harness
        .client
        .post(format!("{}/v1/messages", harness.proxy_base_url))
        .header("content-type", "application/json")
        .json(&json!({
            "model": "gemini-4-neon-cc-format",
            "stream": true,
            "messages": [
                { "role": "user", "content": "Perform a web search for the query: retry test" }
            ],
            "tools": [
                { "type": "web_search_20250305", "name": "web_search" }
            ]
        }))
        .send()
        .await
        .expect("retry websearch request should succeed");

    assert_eq!(resp.status(), StatusCode::OK);
    let sse_text = resp.text().await.expect("read SSE response");
    assert!(sse_text.contains("Recovered search summary"));
    assert_eq!(
        gemini_hits.load(Ordering::SeqCst),
        2,
        "Gemini endpoint should have been called twice (1st 429 + 2nd 200)"
    );

    // Drain live broadcast channel and verify retrying state was reported!
    let mut saw_plugin_phase = false;
    let mut saw_retry_phase = false;
    while let Ok(ev) = live_rx.try_recv() {
        if let LiveEvent::Updated { request } = ev {
            if request.phase == "plugin" && request.reason.as_deref() == Some("websearch_gemini") {
                saw_plugin_phase = true;
            }
            if request.phase == "retrying"
                && request.reason.as_deref() == Some("websearch_gemini_retry")
            {
                assert_eq!(request.retries, 1);
                assert_eq!(request.retry_in_ms, Some(40));
                assert_eq!(request.rate_limit_kind.as_deref(), Some("requests"));
                assert!(
                    request
                        .message
                        .as_deref()
                        .unwrap_or("")
                        .contains("重试 #1/3"),
                    "unexpected retry message: {:?}",
                    request.message
                );
                saw_retry_phase = true;
            }
        }
    }

    assert!(saw_plugin_phase, "expected LiveEvent::Updated with plugin phase");
    assert!(
        saw_retry_phase,
        "expected LiveEvent::Updated with retrying phase during 429 retry"
    );
}

#[tokio::test]
async fn non_streaming_websearch_returns_valid_anthropic_message_json_and_supports_passthrough_auth() {
    #[derive(Clone)]
    struct PassthroughState {
        captured_auth: Arc<tokio::sync::Mutex<Option<(String, String)>>>,
        redirector_url: String,
    }

    let redirector_state = RedirectorState::default();
    let redirector_url = spawn_mock_redirector(redirector_state.clone()).await;

    let up_state = PassthroughState {
        captured_auth: Arc::new(tokio::sync::Mutex::new(None)),
        redirector_url,
    };

    let upstream = Router::new()
        .route(
            "/v1beta/models/gemini-4-neon:generateContent",
            post(
                |State(st): State<PassthroughState>, headers: HeaderMap| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let goog_key = headers
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    *st.captured_auth.lock().await = Some((auth, goog_key));

                    let payload = json!({
                        "candidates": [{
                            "content": { "parts": [{ "text": "Non-streaming search answer." }] },
                            "groundingMetadata": {
                                "groundingChunks": [
                                    {
                                        "web": {
                                            "title": "Claude Overview",
                                            "uri": format!("{}/grounding-api-redirect/docs", st.redirector_url)
                                        }
                                    }
                                ]
                            }
                        }]
                    });
                    (
                        StatusCode::OK,
                        [("content-type", "application/json")],
                        payload.to_string(),
                    )
                        .into_response()
                },
            ),
        )
        .with_state(up_state.clone());

    let upstream_url = spawn_axum(upstream).await;
    // Configure site in Passthrough mode with NO stored api_key!
    let harness = start_proxy_with_anyrouter_websearch(
        upstream_url,
        AuthMode::Passthrough,
        None,
        json!({}),
    )
    .await;

    let client_key = "sk-client-passthrough-key-42";
    let resp = harness
        .client
        .post(format!("{}/v1/messages", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("x-api-key", client_key)
        .json(&json!({
            "model": "gemini-4-neon-cc-format",
            "max_tokens": 4096,
            "stream": false,
            "messages": [
                { "role": "user", "content": "Perform a web search for the query: Anthropic Messages API" }
            ],
            "tools": [
                { "type": "web_search_20250305", "name": "web_search" }
            ]
        }))
        .send()
        .await
        .expect("non-streaming websearch request should succeed");

    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        content_type.contains("application/json"),
        "expected JSON content-type, got: {content_type}"
    );

    let msg: Value = resp.json().await.expect("parse Anthropic message JSON");
    assert_eq!(msg["type"], json!("message"));
    assert_eq!(msg["role"], json!("assistant"));
    assert_eq!(msg["model"], json!("gemini-4-neon-cc-format"));
    assert_eq!(msg["stop_reason"], json!("end_turn"));
    assert_eq!(
        msg["usage"]["server_tool_use"]["web_search_requests"],
        json!(1)
    );

    let content = msg["content"].as_array().expect("content array");
    assert_eq!(content.len(), 3);

    // Block 0: server_tool_use
    assert_eq!(content[0]["type"], json!("server_tool_use"));
    assert_eq!(content[0]["name"], json!("web_search"));
    assert_eq!(content[0]["input"]["query"], json!("Anthropic Messages API"));
    let tool_use_id = content[0]["id"].as_str().expect("tool_use_id");
    assert!(tool_use_id.starts_with("srvtoolu_"));

    // Block 1: web_search_tool_result
    assert_eq!(content[1]["type"], json!("web_search_tool_result"));
    assert_eq!(content[1]["tool_use_id"], json!(tool_use_id));
    assert_eq!(
        content[1]["content"],
        json!([{
            "type": "web_search_result",
            "url": "https://docs.claude.com/en/overview",
            "title": "Claude Overview",
            "encrypted_content": "",
            "page_age": null
        }])
    );

    // Block 2: text
    assert_eq!(content[2]["type"], json!("text"));
    assert_eq!(content[2]["text"], json!("Non-streaming search answer."));

    // Verify passthrough credentials reached Gemini and NEVER leaked to redirector.
    let (auth_hdr, goog_hdr) = up_state
        .captured_auth
        .lock()
        .await
        .clone()
        .expect("passthrough auth captured");
    assert_eq!(auth_hdr, format!("Bearer {client_key}"));
    assert_eq!(goog_hdr, client_key);
    assert!(
        !redirector_state.auth_leaked.load(Ordering::SeqCst),
        "client passthrough key must NEVER leak to redirector"
    );
}

#[tokio::test]
async fn passthrough_site_with_stale_api_key_does_not_overwrite_client_key_and_sleep_cancels_fast() {
    let captured_goog_key = Arc::new(tokio::sync::Mutex::new(None::<String>));
    let cap_clone = captured_goog_key.clone();
    let gemini_hits = Arc::new(AtomicUsize::new(0));
    let g_hits = gemini_hits.clone();

    let upstream = Router::new().route(
        "/v1beta/models/gemini-4-neon:generateContent",
        post(move |headers: HeaderMap| {
            let cap = cap_clone.clone();
            let hits = g_hits.clone();
            async move {
                let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                if let Some(v) = headers.get("x-goog-api-key").and_then(|v| v.to_str().ok()) {
                    *cap.lock().await = Some(v.to_string());
                }
                if n == 1 {
                    return (
                        StatusCode::OK,
                        [("content-type", "application/json")],
                        r#"{"candidates":[{"content":{"parts":[{"text":"ok"}]}}]}"#,
                    )
                        .into_response();
                }
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("content-type", "application/json")],
                    r#"{"error":{"message":"rate limited"}}"#,
                )
                    .into_response()
            }
        }),
    );

    let upstream_url = spawn_axum(upstream).await;
    // Passthrough site that ALSO has a stale api_key stored in config -> must NOT inject stale key!
    let harness = start_proxy_with_anyrouter_websearch(
        upstream_url,
        AuthMode::Passthrough,
        Some("sk-stale-unused-site-key".to_string()),
        json!({
            "maxSearchRetries": 2,
            "retryDelayMs": 10000,
            "resolveRedirects": false
        }),
    )
    .await;

    let resp = harness
        .client
        .post(format!("{}/v1/messages", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("x-api-key", "sk-live-client-key")
        .json(&json!({
            "model": "gemini-4-neon-cc-format",
            "stream": false,
            "messages": [{ "role": "user", "content": "passthrough key precedence" }],
            "tools": [{ "type": "web_search_20250305", "name": "web_search" }]
        }))
        .send()
        .await
        .expect("passthrough precedence request should succeed");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        captured_goog_key.lock().await.as_deref(),
        Some("sk-live-client-key"),
        "Passthrough mode must forward client key instead of stale site.api_key"
    );

    // Second request hits 429 and enters a 10s ctx.utils.sleep; cancelling via live manager must abort promptly!
    let mut live_rx = harness.live.subscribe();
    let client = harness.client.clone();
    let url = format!("{}/v1/messages", harness.proxy_base_url);
    let started = std::time::Instant::now();
    let req_task = tokio::spawn(async move {
        client
            .post(url)
            .header("content-type", "application/json")
            .header("x-api-key", "sk-live-client-key")
            .json(&json!({
                "model": "gemini-4-neon-cc-format",
                "stream": false,
                "messages": [{ "role": "user", "content": "cancel during sleep" }],
                "tools": [{ "type": "web_search_20250305", "name": "web_search" }]
            }))
            .send()
            .await
    });

    // Wait until plugin enters retrying phase and sleeps, then cancel the request.
    let cancel_id = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(LiveEvent::Updated { request }) = live_rx.recv().await
                && request.phase == "retrying"
            {
                return request.request_id;
            }
        }
    })
    .await
    .expect("should observe retrying phase");

    assert!(harness.live.cancel_request(&cancel_id));
    let _ = tokio::time::timeout(Duration::from_secs(2), req_task)
        .await
        .expect("request should abort promptly when cancelled during ctx.utils.sleep");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "cancel during 10s sleep took too long: {:?}",
        started.elapsed()
    );
}
