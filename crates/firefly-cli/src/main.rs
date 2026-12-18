//! Firefly (萤火) Command-Line & Agent Harness interface (`firefly`).

mod client;
mod scaffold;
mod skill;

use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use firefly_core::config::{AppConfig, ConfigStore, default_data_dir};
use firefly_core::control_api::{PluginAdmin, SdkExampleSummaryDto};
use firefly_core::db::Database;
use firefly_core::live::LiveStateManager;
use firefly_core::proxy::SiteClientPool;
use firefly_plugins::PluginManager;
use firefly_plugins::bridge::BridgeDeps;
use firefly_plugins::builtin::{
    SDK_TYPES_DTS, sdk_example as builtin_sdk_example, sdk_examples as builtin_sdk_examples,
    sdk_manifest_schema as builtin_sdk_manifest_schema, sdk_overview as builtin_sdk_overview,
};
use firefly_plugins::runtime::{PoolConfig, QuickJsPool};
use futures::StreamExt as _;
use serde_json::{Map, Value, json};

use crate::client::{ApiResponseError, ControlClient, encode_path_segment, is_daemon_unavailable};
use crate::scaffold::{ScaffoldOptions, scaffold_plugin};
use crate::skill::{SkillTarget, install_skill};

const LOG_PRUNE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Debug, Parser)]
#[command(
    name = "firefly",
    version = firefly_core::VERSION,
    about = "Firefly (萤火) — Lightweight local multi-site AI proxy CLI & Agent Harness"
)]
struct Cli {
    /// Emit structured JSON to stdout (and structured JSON errors to stderr).
    #[arg(long, global = true)]
    json: bool,

    /// Override Firefly data directory (defaults to $FIREFLY_DATA_DIR or ~/.firefly).
    #[arg(long, global = true, value_name = "PATH")]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run Firefly proxy and Control API in headless daemon mode.
    Serve(ServeArgs),
    /// Show daemon status, runtime metrics, today's stats, and QuickJS pool health.
    Status,
    /// Inspect active and retrying requests (or stream live SSE events with --watch).
    Live(LiveArgs),
    /// Query persisted SQLite request logs.
    Logs(LogsArgs),
    /// Inspect full request diagnostics, upstream attempts, and plugin executions.
    Trace(TraceArgs),
    /// Manage upstream AI sites.
    Site {
        #[command(subcommand)]
        command: SiteCommands,
    },
    /// Manage, scaffold, validate, pack, install, and update QuickJS plugins.
    Plugin {
        #[command(subcommand)]
        command: PluginCommands,
    },
    /// Inspect embedded Plugin SDK documentation, types, manifest schema, and examples.
    Sdk {
        #[command(subcommand)]
        command: SdkCommands,
    },
    /// Dry-run or execute test requests and replay logged traces through the plugin pipeline.
    Debug {
        #[command(subcommand)]
        command: DebugCommands,
    },
    /// Install the official Firefly Agent Harness SKILL.md.
    Skill {
        #[command(subcommand)]
        command: SkillCommands,
    },
}

#[derive(Debug, Args)]
struct ServeArgs {
    /// Override proxy listen port for this daemon session.
    #[arg(long)]
    proxy_port: Option<u16>,

    /// Override Control API listen port for this daemon session.
    #[arg(long)]
    control_port: Option<u16>,

    /// Override proxy bind host IP for this daemon session (e.g. 127.0.0.1).
    #[arg(long)]
    host: Option<String>,
}

#[derive(Debug, Args)]
struct LiveArgs {
    /// Stream real-time live events over SSE until Ctrl-C.
    #[arg(long)]
    watch: bool,
}

#[derive(Debug, Args)]
struct LogsArgs {
    /// Filter by site ID.
    #[arg(long)]
    site: Option<String>,

    /// Filter by detected protocol (anthropic, openai, gemini, unknown).
    #[arg(long)]
    protocol: Option<String>,

    /// Filter by final HTTP status code.
    #[arg(long)]
    status: Option<u16>,

    /// Only show requests that underwent at least one retry.
    #[arg(long)]
    retried_only: bool,

    /// Filter by plugin ID executed during the request.
    #[arg(long)]
    plugin: Option<String>,

    /// Filter by extracted session ID.
    #[arg(long)]
    session: Option<String>,

    /// Maximum number of log entries to return (1..=1000).
    #[arg(long)]
    limit: Option<usize>,

    /// Pagination offset.
    #[arg(long)]
    offset: Option<usize>,
}

#[derive(Debug, Args)]
struct TraceArgs {
    /// Request ID to inspect.
    request_id: String,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum AuthModeArg {
    Passthrough,
    #[value(name = "use_site_key", alias = "use-site-key")]
    UseSiteKey,
}

impl AuthModeArg {
    fn as_api_str(self) -> &'static str {
        match self {
            Self::Passthrough => "passthrough",
            Self::UseSiteKey => "use_site_key",
        }
    }
}

#[derive(Debug, Subcommand)]
enum SiteCommands {
    /// List configured sites and the currently active site.
    List,
    /// Show detailed (redacted) configuration for a site.
    Show {
        /// Site ID.
        id: String,
    },
    /// Add a new upstream site.
    Add(SiteAddArgs),
    /// Set a site as the active default site.
    Activate {
        /// Site ID.
        id: String,
    },
    /// Probe upstream reachability and latency for a site.
    Probe {
        /// Site ID.
        id: String,
    },
    /// Remove a configured site.
    Remove {
        /// Site ID.
        id: String,
    },
}

#[derive(Debug, Args)]
struct SiteAddArgs {
    /// Unique site slug (^[a-z0-9][a-z0-9_-]{0,63}$).
    #[arg(long)]
    id: String,

    /// Human-readable site name.
    #[arg(long)]
    name: String,

    /// Upstream base URL (http:// or https://).
    #[arg(long)]
    base_url: String,

    /// Comma-separated supported protocols (e.g. anthropic,openai,gemini).
    #[arg(long, value_delimiter = ',')]
    protocols: Vec<String>,

    /// Upstream authentication mode.
    #[arg(long, value_enum, default_value = "passthrough")]
    auth_mode: AuthModeArg,

    /// Optional site API key (stored securely in config.json and always redacted in outputs).
    #[arg(long)]
    api_key: Option<String>,

    /// Optional per-site proxy URL (http, https, socks5, socks5h).
    #[arg(long)]
    proxy_url: Option<String>,

    /// Comma-separated plugin IDs to attach to this site in order (e.g. auto-retry,anyrouter-websearch).
    #[arg(long, value_delimiter = ',')]
    plugins: Vec<String>,
}

#[derive(Debug, Subcommand)]
enum PluginCommands {
    /// List all loaded built-in and installed plugins.
    List,
    /// Show detailed plugin metadata, schemas, and README.
    Show {
        /// Plugin ID.
        id: String,
    },
    /// Hot-reload a single plugin by ID, or reload all configs and plugins when omitted.
    Reload {
        /// Optional plugin ID.
        id: Option<String>,
    },
    /// Globally enable a plugin.
    Enable {
        /// Plugin ID.
        id: String,
    },
    /// Globally disable a plugin.
    Disable {
        /// Plugin ID.
        id: String,
    },
    /// Inspect, update, or clear a plugin's global JSON configuration.
    Config(PluginConfigArgs),
    /// Install a plugin from a local .zip archive or a GitHub spec (owner/repo[@tag][/subdir]).
    Install {
        /// Local .zip path or GitHub repository spec.
        source: String,
        /// Overwrite an existing plugin with the same ID.
        #[arg(long)]
        overwrite: bool,
    },
    /// Export a loaded plugin into a deterministic .zip package with SHA-256 checksums.
    Pack {
        /// Plugin ID.
        id: String,
        /// Output .zip file path (defaults to <id>-<version>.zip in current directory).
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
    },
    /// Check GitHub-backed plugins for newer SemVer releases.
    CheckUpdates(CheckUpdatesArgs),
    /// Update an installed or built-in plugin from its declared GitHub repository.
    Update {
        /// Plugin ID.
        id: String,
    },
    /// Roll back a plugin to its latest or specified backup version.
    Rollback {
        /// Plugin ID.
        id: String,
        /// Specific backup version to restore (defaults to latest backup).
        #[arg(long)]
        version: Option<String>,
    },
    /// Scaffold a new TypeScript QuickJS plugin project locally (works offline).
    Scaffold(ScaffoldArgs),
    /// Validate a plugin directory or .zip package against manifest schema and QuickJS sandbox.
    Validate {
        /// Path to a plugin directory or .zip archive.
        path: PathBuf,
    },
}

#[derive(Debug, Args)]
struct PluginConfigArgs {
    /// Plugin ID.
    id: String,

    /// Set global plugin configuration as a JSON object string.
    #[arg(long, conflicts_with = "clear", value_name = "JSON")]
    set: Option<String>,

    /// Clear the plugin's global configuration override.
    #[arg(long, conflicts_with = "set")]
    clear: bool,
}

#[derive(Debug, Args)]
struct CheckUpdatesArgs {
    /// Bypass the SQLite update check debounce cache.
    #[arg(long)]
    force: bool,

    /// Wait for fresh network results before returning (defaults to true in CLI).
    #[arg(
        long,
        default_value_t = true,
        num_args = 0..=1,
        default_missing_value = "true",
        action = clap::ArgAction::Set
    )]
    blocking: bool,
}

#[derive(Debug, Args)]
struct ScaffoldArgs {
    /// Target directory to generate the plugin project into.
    dir: PathBuf,

    /// Plugin ID (kebab-case: ^[a-z0-9][a-z0-9-]{0,63}$).
    #[arg(long)]
    id: String,

    /// Chinese display name for Firefly UI.
    #[arg(long)]
    display_name: Option<String>,

    /// Chinese functional description for Firefly UI.
    #[arg(long)]
    description: Option<String>,

    /// Target AI protocol (anthropic, openai, gemini, or *).
    #[arg(long, default_value = "*")]
    protocol: String,
}

#[derive(Debug, Subcommand)]
enum SdkCommands {
    /// Show SDK architecture, lifecycle hooks, permissions, and bundle format.
    Overview,
    /// Print @firefly/plugin-sdk TypeScript definitions (.d.ts).
    Types,
    /// Print the JSON Schema for plugin manifest.json.
    Schema,
    /// List embedded reference plugin examples or show full source for a specific example.
    Examples {
        /// Optional example plugin ID (e.g. auto-retry, codex-compat, anyrouter-websearch).
        id: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum DebugCommands {
    /// Test a request against a site's plugin pipeline (dry-run by default).
    Test(DebugTestArgs),
    /// Replay a previously logged request by ID (dry-run by default).
    Replay(DebugReplayArgs),
}

#[derive(Debug, Args)]
struct DebugTestArgs {
    /// Target site ID.
    #[arg(long)]
    site: String,

    /// Path to request JSON file ({method?, path, query?, headers?, body?}), or '-' for stdin.
    #[arg(long, value_name = "FILE")]
    request: String,

    /// Actually send the request upstream through the real proxy pipeline instead of dry-run.
    #[arg(long)]
    execute_upstream: bool,
}

#[derive(Debug, Args)]
struct DebugReplayArgs {
    /// Request ID from SQLite logs to replay.
    request_id: String,

    /// Optional override site ID for replay.
    #[arg(long)]
    site: Option<String>,

    /// Actually send the replayed request upstream instead of dry-run.
    #[arg(long)]
    execute_upstream: bool,
}

#[derive(Debug, Subcommand)]
enum SkillCommands {
    /// Install the embedded official Firefly SKILL.md into Claude Code, Agents, or a custom directory.
    Install {
        /// Target agent directory preset (claude -> ~/.claude/skills, agents -> ~/.agents/skills).
        #[arg(long, value_enum, conflicts_with = "dest")]
        target: Option<SkillTarget>,

        /// Custom parent directory (installs to <dest>/firefly/SKILL.md).
        #[arg(long, value_name = "DIR", conflicts_with = "target")]
        dest: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    if firefly_core::client_source::maybe_run_console_title_worker() {
        return ExitCode::SUCCESS;
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("Error: failed to initialize async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    runtime.block_on(async_main())
}

async fn async_main() -> ExitCode {
    let raw_json_flag = std::env::args().any(|a| a == "--json");
    let cli = match Cli::try_parse() {
        Ok(parsed) => parsed,
        Err(err) => {
            if err.exit_code() == 0 {
                let _ = err.print();
                return ExitCode::SUCCESS;
            }
            if raw_json_flag {
                let payload = json!({
                    "error": {
                        "code": "invalid_arguments",
                        "message": err.to_string().trim(),
                    }
                });
                eprintln!("{payload}");
                return ExitCode::from(err.exit_code() as u8);
            }
            err.exit();
        }
    };

    let json_mode = cli.json;
    let data_dir = cli.data_dir.unwrap_or_else(default_data_dir);

    match run(cli.command, &data_dir, json_mode).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            emit_error(&err, json_mode);
            ExitCode::FAILURE
        }
    }
}

fn emit_error(err: &anyhow::Error, json_mode: bool) {
    if json_mode {
        let payload = if let Some(api_err) = err.downcast_ref::<ApiResponseError>() {
            let mut obj = Map::new();
            if let Some(code) = &api_err.code {
                obj.insert("code".to_string(), Value::String(code.clone()));
            }
            obj.insert("status".to_string(), Value::from(api_err.status));
            obj.insert("message".to_string(), Value::String(api_err.message.clone()));
            if let Some(details) = &api_err.details {
                obj.insert("details".to_string(), details.clone());
            }
            json!({ "error": Value::Object(obj) })
        } else {
            json!({
                "error": {
                    "message": format!("{err:#}"),
                }
            })
        };
        eprintln!("{payload}");
    } else {
        eprintln!("Error: {err:#}");
    }
}

fn emit_json(value: &Value) -> Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, value).context("failed to write JSON output")?;
    writeln!(&mut stdout).context("failed to flush JSON newline")?;
    stdout.flush().context("failed to flush stdout")
}

async fn run(command: Commands, data_dir: &Path, json_mode: bool) -> Result<bool> {
    match command {
        Commands::Serve(args) => {
            cmd_serve(args, data_dir, json_mode).await?;
            Ok(true)
        }
        Commands::Status => {
            cmd_status(data_dir, json_mode).await?;
            Ok(true)
        }
        Commands::Live(args) => {
            cmd_live(args, data_dir, json_mode).await?;
            Ok(true)
        }
        Commands::Logs(args) => {
            cmd_logs(args, data_dir, json_mode).await?;
            Ok(true)
        }
        Commands::Trace(args) => {
            cmd_trace(args, data_dir, json_mode).await?;
            Ok(true)
        }
        Commands::Site { command } => {
            cmd_site(command, data_dir, json_mode).await?;
            Ok(true)
        }
        Commands::Plugin { command } => cmd_plugin(command, data_dir, json_mode).await,
        Commands::Sdk { command } => {
            cmd_sdk(command, data_dir, json_mode).await?;
            Ok(true)
        }
        Commands::Debug { command } => {
            cmd_debug(command, data_dir, json_mode).await?;
            Ok(true)
        }
        Commands::Skill { command } => {
            cmd_skill(command, json_mode)?;
            Ok(true)
        }
    }
}

// ============================================================================
// 1. serve
// ============================================================================

async fn cmd_serve(args: ServeArgs, data_dir: &Path, json_mode: bool) -> Result<()> {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(io::stderr)
        .try_init();

    fs::create_dir_all(data_dir)
        .with_context(|| format!("failed to create data directory {}", data_dir.display()))?;

    let config_store = Arc::new(ConfigStore::new(data_dir.to_path_buf()));
    let mut cfg = config_store.load_or_default()?;

    if let Some(host) = args.host {
        let trimmed = host.trim();
        if trimmed.is_empty() {
            bail!("--host must not be empty");
        }
        cfg.proxy_host = trimmed.to_string();
    }
    if let Some(proxy_port) = args.proxy_port {
        cfg.proxy_port = proxy_port;
    }
    if let Some(control_port) = args.control_port {
        cfg.control_port = control_port;
    }

    let global_proxy = cfg.default_proxy_url.clone();
    let active_site_id = cfg.active_site_id.clone();
    let config = Arc::new(RwLock::new(cfg));

    let db = Database::open(&data_dir.join("data.db"))?;
    let live = LiveStateManager::new(Some(data_dir.join("live-status.json")));
    let clients = Arc::new(SiteClientPool::new());
    let deps = BridgeDeps::new(db.clone(), live.clone(), clients.clone(), global_proxy);

    let plugins_dir = data_dir.join("plugins");
    fs::create_dir_all(&plugins_dir)
        .with_context(|| format!("failed to create plugins dir {}", plugins_dir.display()))?;
    let manager = PluginManager::new(plugins_dir, config.clone(), deps).await?;
    let plugins_count = manager.list_plugins().len();

    let bundle = firefly_core::start_servers(
        config_store,
        config.clone(),
        clients,
        db.clone(),
        live,
        Arc::new(manager.clone()),
        Arc::new(manager),
    )
    .await?;

    // Background SQLite log pruning every 6 hours.
    let prune_cancel = bundle.shutdown.clone();
    let prune_db = db.clone();
    let prune_cfg = config.clone();
    let prune_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(LOG_PRUNE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = prune_cancel.cancelled() => break,
                _ = interval.tick() => {
                    let (retention_days, max_rows) = {
                        let guard = prune_cfg.read().unwrap_or_else(|p| p.into_inner());
                        (guard.log_retention_days, guard.log_max_rows)
                    };
                    let db_for_prune = prune_db.clone();
                    match tokio::task::spawn_blocking(move || {
                        db_for_prune.prune_logs(retention_days, max_rows)
                    }).await {
                        Ok(Ok(pruned)) if pruned > 0 => {
                            tracing::info!(pruned, retention_days, max_rows, "pruned old SQLite request logs");
                        }
                        Ok(Ok(_)) => {}
                        Ok(Err(err)) => {
                            tracing::warn!(error = %err, "background SQLite log pruning failed");
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "background SQLite log pruning task panicked");
                        }
                    }
                }
            }
        }
    });

    let proxy_url = format!("http://{}", bundle.proxy_addr);
    let control_url = format!("http://{}", bundle.control_addr);

    if json_mode {
        let startup = json!({
            "status": "running",
            "app": "firefly",
            "version": firefly_core::VERSION,
            "proxyUrl": proxy_url,
            "controlUrl": control_url,
            "dataDir": data_dir.display().to_string(),
            "activeSiteId": active_site_id,
            "pluginsLoaded": plugins_count,
            "pid": bundle.runtime_info.pid,
            "startedAt": bundle.runtime_info.started_at,
        });
        println!("{startup}");
        let _ = io::stdout().flush();
    } else {
        println!(
            "Firefly (萤火) v{} daemon running (pid {})",
            firefly_core::VERSION,
            bundle.runtime_info.pid
        );
        println!("  Proxy URL   : {proxy_url}");
        println!("  Control API : {control_url}");
        println!("  Data Dir    : {}", data_dir.display());
        println!(
            "  Active Site : {}",
            active_site_id.as_deref().unwrap_or("(none)")
        );
        println!("  Plugins     : {plugins_count} loaded");
        println!("Press Ctrl-C to stop.");
    }

    tokio::signal::ctrl_c()
        .await
        .context("failed to listen for Ctrl-C signal")?;

    tracing::info!("received Ctrl-C, shutting down Firefly daemon");
    bundle.shutdown().await;
    let _ = prune_task.await;
    Ok(())
}

// ============================================================================
// 2. status
// ============================================================================

async fn cmd_status(data_dir: &Path, json_mode: bool) -> Result<()> {
    let client = ControlClient::from_data_dir(data_dir)?;
    let (info, metrics) = tokio::try_join!(
        client.get_json("/api/v1/system/info"),
        client.get_json("/api/v1/system/metrics"),
    )?;

    if json_mode {
        return emit_json(&json!({
            "info": info,
            "metrics": metrics,
        }));
    }

    let version = str_field(&info, "version");
    let api_version = str_field(&info, "apiVersion");
    let proxy_url = str_field(&info, "proxyUrl");
    let active_site = info
        .get("activeSiteId")
        .and_then(Value::as_str)
        .unwrap_or("(none)");
    let uptime_ms = metrics
        .get("uptimeMs")
        .or_else(|| info.get("uptimeMs"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let rss_bytes = metrics
        .get("rssBytes")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let rss_mb = rss_bytes as f64 / (1024.0 * 1024.0);
    let active_reqs = metrics
        .get("activeRequests")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let retrying_reqs = metrics
        .get("retryingRequests")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let today = metrics.get("today");
    let t_total = nested_u64(today, "total_requests");
    let t_ok = nested_u64(today, "success_count");
    let t_err = nested_u64(today, "error_count");
    let t_retried = nested_u64(today, "retried_requests");
    let t_recovered = nested_u64(today, "recovered_requests");
    let t_retries = nested_u64(today, "total_retries");

    let qjs = metrics.get("quickjs");
    let q_active = nested_u64(qjs, "activeWorkers");
    let q_size = nested_u64(qjs, "poolSize");
    let q_invocations = nested_u64(qjs, "totalInvocations");
    let q_rotations = nested_u64(qjs, "rotations");
    let q_timeouts = nested_u64(qjs, "timeouts");
    let q_errors = nested_u64(qjs, "errors");

    println!("Firefly (萤火) v{version} (Control API v{api_version})");
    println!("  Proxy URL   : {proxy_url}");
    println!("  Active Site : {active_site}");
    println!("  Uptime      : {}", format_duration_ms(uptime_ms));
    println!("  Memory RSS  : {rss_mb:.1} MB");
    println!("  Live        : {active_reqs} active, {retrying_reqs} retrying");
    println!(
        "  Today       : {t_total} reqs ({t_ok} ok, {t_err} err, {t_retried} retried, {t_recovered} recovered, {t_retries} retries)"
    );
    println!(
        "  QuickJS Pool: {q_active}/{q_size} active | {q_invocations} calls | {q_rotations} rotations | {q_timeouts} timeouts | {q_errors} errors"
    );
    Ok(())
}

// ============================================================================
// 3. live
// ============================================================================

async fn cmd_live(args: LiveArgs, data_dir: &Path, json_mode: bool) -> Result<()> {
    let client = ControlClient::from_data_dir(data_dir)?;
    if !args.watch {
        let snapshot = client.get_json("/api/v1/live").await?;
        if json_mode {
            return emit_json(&snapshot);
        }
        print_live_snapshot(&snapshot);
        return Ok(());
    }

    let resp = client.open_sse_stream("/api/v1/live/stream").await?;
    let mut stream = resp.bytes_stream();
    let mut buf = String::new();
    let mut pending_utf8: Vec<u8> = Vec::new();

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                break;
            }
            next_chunk = stream.next() => {
                let Some(chunk_res) = next_chunk else {
                    break;
                };
                let chunk = chunk_res.context("SSE stream interrupted")?;
                pending_utf8.extend_from_slice(&chunk);
                match std::str::from_utf8(&pending_utf8) {
                    Ok(valid) => {
                        buf.push_str(valid);
                        pending_utf8.clear();
                    }
                    Err(err) => {
                        let valid_up_to = err.valid_up_to();
                        if valid_up_to > 0 {
                            if let Ok(valid) = std::str::from_utf8(&pending_utf8[..valid_up_to]) {
                                buf.push_str(valid);
                            }
                            pending_utf8.drain(..valid_up_to);
                        }
                        if err.error_len().is_some() {
                            // Skip invalid byte sequence safely.
                            let bad_len = err.error_len().unwrap_or(1);
                            buf.push('\u{FFFD}');
                            pending_utf8.drain(..bad_len.min(pending_utf8.len()));
                        }
                    }
                }

                // Normalize CRLF to LF before splitting SSE event frames.
                if buf.contains("\r\n") {
                    buf = buf.replace("\r\n", "\n");
                }

                while let Some(sep_idx) = buf.find("\n\n") {
                    let frame = buf[..sep_idx].to_string();
                    buf.drain(..sep_idx + 2);
                    handle_live_sse_frame(&frame, json_mode)?;
                }
            }
        }
    }

    Ok(())
}

fn handle_live_sse_frame(frame: &str, json_mode: bool) -> Result<()> {
    let mut event_name: Option<String> = None;
    let mut data_lines: Vec<&str> = Vec::new();

    for line in frame.lines() {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event_name = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            let value = rest.strip_prefix(' ').unwrap_or(rest);
            data_lines.push(value);
        }
    }

    if data_lines.is_empty() {
        return Ok(());
    }

    let event = event_name.unwrap_or_else(|| "message".to_string());
    let data_raw = data_lines.join("\n");
    let data_val: Value = serde_json::from_str(&data_raw).unwrap_or(Value::String(data_raw));

    if json_mode {
        let line = json!({
            "event": event,
            "data": data_val,
        });
        let mut stdout = io::stdout().lock();
        writeln!(&mut stdout, "{line}")?;
        stdout.flush()?;
        return Ok(());
    }

    match event.as_str() {
        "snapshot" => print_live_snapshot(&data_val),
        "started" | "updated" => {
            if let Some(req) = data_val.get("request") {
                println!("[{event}] {}", format_live_request_line(req));
            }
        }
        "finished" => {
            let req_id = str_field(&data_val, "request_id");
            let status = data_val
                .get("status")
                .and_then(Value::as_u64)
                .map(|s| s.to_string())
                .unwrap_or_else(|| "-".to_string());
            let dur = data_val
                .get("duration_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            println!("[finished] {req_id} status={status} duration={dur}ms");
        }
        "plugin_update_check" => {
            let plugin_id = str_field(&data_val, "plugin_id");
            let latest = data_val
                .get("latest_version")
                .and_then(Value::as_str)
                .unwrap_or("-");
            let has_update = data_val
                .get("has_update")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            println!("[plugin_update_check] {plugin_id} latest={latest} hasUpdate={has_update}");
        }
        _ => {
            println!("[{event}] {data_val}");
        }
    }
    let _ = io::stdout().flush();
    Ok(())
}

fn print_live_snapshot(snapshot: &Value) {
    let active = snapshot
        .get("active_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let retrying = snapshot
        .get("retrying_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    println!("Live Requests: {active} active, {retrying} retrying");

    if let Some(requests) = snapshot.get("requests").and_then(Value::as_array) {
        if requests.is_empty() {
            println!("  (no active requests)");
        } else {
            for req in requests {
                println!("  {}", format_live_request_line(req));
            }
        }
    }
}

fn format_live_request_line(req: &Value) -> String {
    let id = str_field(req, "request_id");
    let site = req
        .get("site_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| req.get("site_id").and_then(Value::as_str))
        .unwrap_or("-");
    let phase = str_field(req, "phase");
    let attempt = req.get("attempt").and_then(Value::as_u64).unwrap_or(1);
    let retries = req.get("retries").and_then(Value::as_u64).unwrap_or(0);
    let elapsed = req.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0);

    let mut parts = vec![
        id.to_string(),
        format!("site={site}"),
        format!("phase={phase}"),
        format!("attempt={attempt}"),
        format!("retries={retries}"),
        format!("elapsed={elapsed}ms"),
    ];

    if let Some(retry_in) = req.get("retry_in_ms").and_then(Value::as_u64) {
        parts.push(format!("retryIn={retry_in}ms"));
    }
    if let Some(kind) = req.get("rate_limit_kind").and_then(Value::as_str) {
        parts.push(format!("rateLimitKind={kind}"));
    }
    if let Some(reason) = req.get("reason").and_then(Value::as_str) {
        parts.push(format!("reason={reason}"));
    }
    if let Some(title) = req.get("session_title").and_then(Value::as_str) {
        parts.push(format!("session=\"{title}\""));
    }

    parts.join(" | ")
}

// ============================================================================
// 4. logs
// ============================================================================

async fn cmd_logs(args: LogsArgs, data_dir: &Path, json_mode: bool) -> Result<()> {
    let client = ControlClient::from_data_dir(data_dir)?;
    let mut query: Vec<(String, String)> = Vec::new();
    if let Some(site) = args.site {
        query.push(("site".to_string(), site));
    }
    if let Some(proto) = args.protocol {
        query.push(("protocol".to_string(), proto));
    }
    if let Some(status) = args.status {
        query.push(("status".to_string(), status.to_string()));
    }
    if args.retried_only {
        query.push(("retried_only".to_string(), "true".to_string()));
    }
    if let Some(plugin) = args.plugin {
        query.push(("plugin".to_string(), plugin));
    }
    if let Some(session) = args.session {
        query.push(("session".to_string(), session));
    }
    if let Some(limit) = args.limit {
        query.push(("limit".to_string(), limit.to_string()));
    }
    if let Some(offset) = args.offset {
        query.push(("offset".to_string(), offset.to_string()));
    }

    let resp = client.get_json_query("/api/v1/logs", &query).await?;
    if json_mode {
        return emit_json(&resp);
    }

    let Some(items) = resp.get("items").and_then(Value::as_array) else {
        println!("No log entries.");
        return Ok(());
    };
    if items.is_empty() {
        println!("No log entries found.");
        return Ok(());
    }

    println!(
        "{:<18} {:<20} {:<12} {:<10} {:<6} {:<6} {:<8} {:<7} PATH",
        "ID", "CREATED", "SITE", "PROTO", "STATUS", "DUR", "ATT/RET", "METHOD"
    );
    for row in items {
        let id = truncate_str(str_field(row, "id"), 18);
        let created = truncate_str(str_field(row, "created_at"), 19);
        let site = truncate_str(str_field(row, "site_id"), 12);
        let proto = truncate_str(str_field(row, "protocol"), 10);
        let status = row
            .get("status")
            .and_then(Value::as_u64)
            .map(|s| s.to_string())
            .unwrap_or_else(|| "-".to_string());
        let dur = format!(
            "{}ms",
            row.get("duration_ms").and_then(Value::as_i64).unwrap_or(0)
        );
        let att_ret = format!(
            "{}/{}",
            row.get("attempts").and_then(Value::as_u64).unwrap_or(1),
            row.get("retries").and_then(Value::as_u64).unwrap_or(0)
        );
        let method = str_field(row, "method");
        let path = str_field(row, "path");
        println!(
            "{id:<18} {created:<20} {site:<12} {proto:<10} {status:<6} {dur:<6} {att_ret:<8} {method:<7} {path}"
        );
    }
    Ok(())
}

// ============================================================================
// 5. trace
// ============================================================================

async fn cmd_trace(args: TraceArgs, data_dir: &Path, json_mode: bool) -> Result<()> {
    let client = ControlClient::from_data_dir(data_dir)?;
    let path = format!("/api/v1/logs/{}", encode_path_segment(&args.request_id));
    let trace = client.get_json(&path).await?;
    if json_mode {
        return emit_json(&trace);
    }

    if let Some(req) = trace.get("request") {
        println!("Request Trace: {}", str_field(req, "id"));
        println!("  Created At  : {}", str_field(req, "created_at"));
        println!(
            "  Target      : {} [{}] {} {}",
            str_field(req, "site_id"),
            str_field(req, "protocol"),
            str_field(req, "method"),
            str_field(req, "path")
        );
        let status = req
            .get("status")
            .and_then(Value::as_u64)
            .map(|s| s.to_string())
            .unwrap_or_else(|| "-".to_string());
        let resp_status = req
            .get("response_status")
            .and_then(Value::as_str)
            .unwrap_or("-");
        println!(
            "  Status      : {} (response_status: {}) | Duration: {}ms",
            status,
            resp_status,
            req.get("duration_ms").and_then(Value::as_i64).unwrap_or(0)
        );
        println!(
            "  Attempts    : {} (retries: {})",
            req.get("attempts").and_then(Value::as_u64).unwrap_or(1),
            req.get("retries").and_then(Value::as_u64).unwrap_or(0)
        );
        if let Some(kind) = req.get("rate_limit_kind").and_then(Value::as_str) {
            println!("  Rate Limit  : {kind}");
        }
        if let Some(sid) = req.get("session_id").and_then(Value::as_str) {
            let title = req
                .get("session_title")
                .and_then(Value::as_str)
                .unwrap_or("");
            println!("  Session     : {sid} {}", if title.is_empty() { String::new() } else { format!("({title})") });
        }
        if let Some(code) = req.get("error_code").and_then(Value::as_str) {
            let err_type = req.get("error_type").and_then(Value::as_str).unwrap_or("-");
            println!("  Error       : {code} (type: {err_type})");
        }
        if let Some(diag) = req.get("diagnostics_json").and_then(Value::as_str) {
            println!("  Diagnostics : {diag}");
        }
    }

    println!("\nUpstream Attempts:");
    if let Some(attempts) = trace.get("attempts").and_then(Value::as_array) {
        if attempts.is_empty() {
            println!("  (none)");
        } else {
            for att in attempts {
                let num = att.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                let phase = att
                    .get("connection_phase")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let reused = att
                    .get("reused_socket")
                    .and_then(Value::as_bool)
                    .map(|b| b.to_string())
                    .unwrap_or_else(|| "-".to_string());
                let status = att
                    .get("upstream_status")
                    .and_then(Value::as_u64)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "-".to_string());
                let dur = att.get("duration_ms").and_then(Value::as_i64).unwrap_or(0);
                let mut line = format!(
                    "  #{num} phase={phase} reusedSocket={reused} status={status} duration={dur}ms"
                );
                if let Some(ev) = att.get("last_upstream_event").and_then(Value::as_str) {
                    line.push_str(&format!(" lastUpstreamEvent={ev}"));
                }
                if let Some(rr) = att.get("retry_reason").and_then(Value::as_str) {
                    line.push_str(&format!(" retryReason={rr}"));
                }
                if let Some(rd) = att.get("retry_delay_ms").and_then(Value::as_i64) {
                    line.push_str(&format!(" retryDelay={rd}ms"));
                }
                if let Some(sr) = att.get("stop_reason").and_then(Value::as_str) {
                    line.push_str(&format!(" stopReason={sr}"));
                }
                if let Some(ec) = att.get("error_code").and_then(Value::as_str) {
                    line.push_str(&format!(" errorCode={ec}"));
                }
                println!("{line}");
            }
        }
    }

    println!("\nPlugin Executions:");
    if let Some(execs) = trace.get("plugin_executions").and_then(Value::as_array) {
        if execs.is_empty() {
            println!("  (none)");
        } else {
            for ex in execs {
                let plugin_id = str_field(ex, "plugin_id");
                let hook = str_field(ex, "hook");
                let action = str_field(ex, "action");
                let dur = ex.get("duration_ms").and_then(Value::as_i64).unwrap_or(0);
                let mut line = format!("  {plugin_id}.{hook} -> {action} ({dur}ms)");
                if let Some(err) = ex.get("error").and_then(Value::as_str) {
                    line.push_str(&format!(" error=\"{err}\""));
                }
                println!("{line}");
            }
        }
    }

    Ok(())
}

// ============================================================================
// 6. site
// ============================================================================

async fn cmd_site(command: SiteCommands, data_dir: &Path, json_mode: bool) -> Result<()> {
    let client = ControlClient::from_data_dir(data_dir)?;
    match command {
        SiteCommands::List => {
            let resp = client.get_json("/api/v1/sites").await?;
            if json_mode {
                return emit_json(&resp);
            }
            let active_id = resp.get("activeSiteId").and_then(Value::as_str);
            let proxy_url = str_field(&resp, "proxyUrl");
            println!("Proxy URL: {proxy_url}");
            let Some(sites) = resp.get("sites").and_then(Value::as_array) else {
                println!("No sites configured.");
                return Ok(());
            };
            if sites.is_empty() {
                println!("No sites configured.");
                return Ok(());
            }
            println!(
                "{:<3} {:<16} {:<18} {:<12} {:<24} BASE URL",
                "ACT", "ID", "NAME", "AUTH", "PROTOCOLS"
            );
            for site in sites {
                let id = str_field(site, "id");
                let marker = if active_id == Some(id) { "*" } else { "" };
                let name = truncate_str(str_field(site, "name"), 18);
                let auth = str_field(site, "auth_mode");
                let protos = string_array_join(site.get("protocols"), ",");
                let base_url = str_field(site, "base_url");
                println!("{marker:<3} {id:<16} {name:<18} {auth:<12} {protos:<24} {base_url}");
            }
            Ok(())
        }
        SiteCommands::Show { id } => {
            let resp = client
                .get_json(&format!("/api/v1/sites/{}", encode_path_segment(&id)))
                .await?;
            if json_mode {
                return emit_json(&resp);
            }
            print_site_detail(&resp);
            Ok(())
        }
        SiteCommands::Add(args) => {
            let protocols: Vec<String> = args
                .protocols
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let plugins: Vec<Value> = args
                .plugins
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(|plugin_id| {
                    json!({
                        "plugin_id": plugin_id,
                        "enabled": true,
                        "config": {}
                    })
                })
                .collect();

            let payload = json!({
                "id": args.id,
                "name": args.name,
                "base_url": args.base_url,
                "protocols": protocols,
                "auth_mode": args.auth_mode.as_api_str(),
                "api_key": args.api_key,
                "proxy_url": args.proxy_url,
                "plugins": plugins,
            });
            let resp = client.post_json("/api/v1/sites", &payload).await?;
            if json_mode {
                return emit_json(&resp);
            }
            println!(
                "Added site '{}' ({}) -> {}",
                str_field(&resp, "id"),
                str_field(&resp, "name"),
                str_field(&resp, "base_url")
            );
            Ok(())
        }
        SiteCommands::Activate { id } => {
            let resp = client
                .post_empty(&format!(
                    "/api/v1/sites/{}/activate",
                    encode_path_segment(&id)
                ))
                .await?;
            if json_mode {
                return emit_json(&resp);
            }
            println!("Activated site '{}'", str_field(&resp, "activeSiteId"));
            Ok(())
        }
        SiteCommands::Probe { id } => {
            let resp = client
                .post_empty(&format!("/api/v1/sites/{}/probe", encode_path_segment(&id)))
                .await?;
            if json_mode {
                return emit_json(&resp);
            }
            let ok = resp.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let status = resp
                .get("status")
                .and_then(Value::as_u64)
                .map(|s| s.to_string())
                .unwrap_or_else(|| "-".to_string());
            let latency = resp
                .get("latencyMs")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            println!(
                "Probe '{}': {} (status={status}, latency={latency}ms)",
                id,
                if ok { "OK" } else { "FAILED" }
            );
            if let Some(err) = resp.get("error").and_then(Value::as_str) {
                println!("  Error: {err}");
            }
            Ok(())
        }
        SiteCommands::Remove { id } => {
            let resp = client
                .delete_json(&format!("/api/v1/sites/{}", encode_path_segment(&id)))
                .await?;
            if json_mode {
                return emit_json(&resp);
            }
            println!("Removed site '{id}'");
            Ok(())
        }
    }
}

fn print_site_detail(site: &Value) {
    println!("Site: {} ({})", str_field(site, "name"), str_field(site, "id"));
    println!("  Base URL  : {}", str_field(site, "base_url"));
    println!("  Protocols : {}", string_array_join(site.get("protocols"), ", "));
    println!("  Auth Mode : {}", str_field(site, "auth_mode"));
    let has_key = site
        .get("has_api_key")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let masked = site
        .get("api_key_masked")
        .and_then(Value::as_str)
        .unwrap_or("(none)");
    println!("  API Key   : {}", if has_key { masked } else { "(none)" });
    if let Some(proxy) = site.get("proxy_url").and_then(Value::as_str) {
        println!("  Proxy URL : {proxy}");
    }
    if let Some(plugins) = site.get("plugins").and_then(Value::as_array) {
        let names: Vec<String> = plugins
            .iter()
            .filter_map(|p| {
                let pid = p.get("plugin_id").and_then(Value::as_str)?;
                let enabled = p.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                Some(if enabled {
                    pid.to_string()
                } else {
                    format!("{pid}(disabled)")
                })
            })
            .collect();
        println!(
            "  Plugins   : {}",
            if names.is_empty() {
                "(none)".to_string()
            } else {
                names.join(", ")
            }
        );
    }
}

// ============================================================================
// 7. plugin
// ============================================================================

async fn cmd_plugin(command: PluginCommands, data_dir: &Path, json_mode: bool) -> Result<bool> {
    match command {
        PluginCommands::Scaffold(args) => {
            let res = scaffold_plugin(&ScaffoldOptions {
                dir: args.dir,
                id: args.id,
                display_name: args.display_name,
                description: args.description,
                protocol: args.protocol,
            })?;
            if json_mode {
                emit_json(&serde_json::to_value(&res)?)?;
            } else {
                println!(
                    "Scaffolded Firefly plugin '{}' ({}) in {}",
                    res.id, res.display_name, res.directory
                );
                for f in &res.files {
                    println!("  + {f}");
                }
            }
            return Ok(true);
        }
        PluginCommands::Validate { path } => {
            return cmd_plugin_validate(&path, data_dir, json_mode).await;
        }
        _ => {}
    }

    let client = ControlClient::from_data_dir(data_dir)?;
    match command {
        PluginCommands::List => {
            let resp = client.get_json("/api/v1/plugins").await?;
            if json_mode {
                emit_json(&resp)?;
                return Ok(true);
            }
            let Some(plugins) = resp.get("plugins").and_then(Value::as_array) else {
                println!("No plugins loaded.");
                return Ok(true);
            };
            println!(
                "{:<22} {:<16} {:<8} {:<8} {:<7} {:<6} DESCRIPTION",
                "ID", "DISPLAY NAME", "VERSION", "SOURCE", "ENABLED", "UPDATE"
            );
            for p in plugins {
                let id = str_field(p, "id");
                let display = str_field(p, "displayName");
                let version = str_field(p, "version");
                let source = str_field(p, "source");
                let enabled = p.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                let has_update = p
                    .get("updateStatus")
                    .and_then(|u| u.get("hasUpdate"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let desc = truncate_str(str_field(p, "description"), 48);
                println!(
                    "{id:<22} {display:<16} {version:<8} {source:<8} {:<7} {:<6} {desc}",
                    if enabled { "yes" } else { "no" },
                    if has_update { "yes" } else { "-" }
                );
            }
            Ok(true)
        }
        PluginCommands::Show { id } => {
            let resp = client
                .get_json(&format!("/api/v1/plugins/{}", encode_path_segment(&id)))
                .await?;
            if json_mode {
                emit_json(&resp)?;
                return Ok(true);
            }
            println!(
                "Plugin: {} ({}) v{}",
                str_field(&resp, "displayName"),
                str_field(&resp, "id"),
                str_field(&resp, "version")
            );
            println!("  Description : {}", str_field(&resp, "description"));
            println!("  Source      : {}", str_field(&resp, "source"));
            println!(
                "  Enabled     : {}",
                resp.get("enabled").and_then(Value::as_bool).unwrap_or(true)
            );
            println!(
                "  Protocols   : {}",
                string_array_join(resp.get("protocols"), ", ")
            );
            println!("  Hooks       : {}", string_array_join(resp.get("hooks"), ", "));
            println!(
                "  Permissions : {}",
                string_array_join(resp.get("permissions"), ", ")
            );
            if let Some(readme) = resp.get("readme").and_then(Value::as_str) {
                println!("\n--- README ---\n{readme}");
            }
            Ok(true)
        }
        PluginCommands::Reload { id } => {
            let resp = match &id {
                Some(plugin_id) => {
                    client
                        .post_empty(&format!(
                            "/api/v1/plugins/{}/reload",
                            encode_path_segment(plugin_id)
                        ))
                        .await?
                }
                None => client.post_empty("/api/v1/system/reload").await?,
            };
            if json_mode {
                emit_json(&resp)?;
                return Ok(true);
            }
            match id {
                Some(plugin_id) => {
                    println!(
                        "Reloaded plugin '{}' v{}",
                        plugin_id,
                        str_field(&resp, "version")
                    );
                }
                None => {
                    println!(
                        "Reloaded system: {} sites, {} plugins",
                        resp.get("sitesCount").and_then(Value::as_u64).unwrap_or(0),
                        resp.get("pluginsCount").and_then(Value::as_u64).unwrap_or(0)
                    );
                }
            }
            Ok(true)
        }
        PluginCommands::Enable { id } => {
            let resp = client
                .put_json(
                    &format!("/api/v1/plugins/{}/config", encode_path_segment(&id)),
                    &json!({ "enabled": true }),
                )
                .await?;
            if json_mode {
                emit_json(&resp)?;
                return Ok(true);
            }
            println!("Enabled plugin '{id}'");
            Ok(true)
        }
        PluginCommands::Disable { id } => {
            let resp = client
                .put_json(
                    &format!("/api/v1/plugins/{}/config", encode_path_segment(&id)),
                    &json!({ "enabled": false }),
                )
                .await?;
            if json_mode {
                emit_json(&resp)?;
                return Ok(true);
            }
            println!("Disabled plugin '{id}'");
            Ok(true)
        }
        PluginCommands::Config(args) => {
            if args.clear {
                let resp = client
                    .put_json(
                        &format!("/api/v1/plugins/{}/config", encode_path_segment(&args.id)),
                        &json!({ "config": Value::Null }),
                    )
                    .await?;
                if json_mode {
                    emit_json(&resp)?;
                    return Ok(true);
                }
                println!("Cleared global config override for plugin '{}'", args.id);
                return Ok(true);
            }
            if let Some(raw_json) = args.set {
                let parsed: Value = serde_json::from_str(&raw_json)
                    .context("invalid JSON passed to --set (expected a JSON object)")?;
                if !parsed.is_object() {
                    bail!("--set value must be a JSON object");
                }
                let resp = client
                    .put_json(
                        &format!("/api/v1/plugins/{}/config", encode_path_segment(&args.id)),
                        &json!({ "config": parsed }),
                    )
                    .await?;
                if json_mode {
                    emit_json(&resp)?;
                    return Ok(true);
                }
                println!("Updated global config for plugin '{}'", args.id);
                return Ok(true);
            }
            // No --set or --clear: display current config.
            let detail = client
                .get_json(&format!("/api/v1/plugins/{}", encode_path_segment(&args.id)))
                .await?;
            let view = json!({
                "id": detail.get("id").cloned().unwrap_or(Value::String(args.id.clone())),
                "defaultConfig": detail.get("defaultConfig").cloned().unwrap_or(Value::Null),
                "globalConfig": detail.get("globalConfig").cloned().unwrap_or(Value::Null),
            });
            if json_mode {
                emit_json(&view)?;
                return Ok(true);
            }
            println!("{}", serde_json::to_string_pretty(&view)?);
            Ok(true)
        }
        PluginCommands::Install { source, overwrite } => {
            let source_path = Path::new(&source);
            let is_local_zip = source_path.is_file()
                && source.to_ascii_lowercase().ends_with(".zip");
            let resp = if is_local_zip {
                let bytes = fs::read(source_path)
                    .with_context(|| format!("failed to read plugin ZIP {}", source_path.display()))?;
                client
                    .post_zip_bytes(
                        "/api/v1/plugins/install/zip",
                        &[("overwrite".to_string(), overwrite.to_string())],
                        bytes,
                    )
                    .await?
            } else if source.to_ascii_lowercase().ends_with(".zip") {
                bail!("ZIP file not found: {source}");
            } else {
                client
                    .post_json(
                        "/api/v1/plugins/install/github",
                        &json!({
                            "spec": source,
                            "overwrite": overwrite,
                        }),
                    )
                    .await?
            };
            if json_mode {
                emit_json(&resp)?;
                return Ok(true);
            }
            println!(
                "Installed plugin '{}' ({}) v{} [source: {}]",
                str_field(&resp, "id"),
                str_field(&resp, "displayName"),
                str_field(&resp, "version"),
                str_field(&resp, "source")
            );
            Ok(true)
        }
        PluginCommands::Pack { id, out } => {
            let (suggested_name, bytes) = client
                .get_bytes(&format!(
                    "/api/v1/plugins/{}/export",
                    encode_path_segment(&id)
                ))
                .await?;
            let out_path = out.unwrap_or_else(|| {
                PathBuf::from(suggested_name.unwrap_or_else(|| format!("{id}.zip")))
            });
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent).with_context(|| {
                    format!("failed to create output directory {}", parent.display())
                })?;
            }
            fs::write(&out_path, &bytes)
                .with_context(|| format!("failed to write {}", out_path.display()))?;

            let display_path = client::normalize_display_path(&out_path)
                .display()
                .to_string();
            if json_mode {
                emit_json(&json!({
                    "pluginId": id,
                    "path": display_path,
                    "bytes": bytes.len(),
                }))?;
                return Ok(true);
            }
            println!("Packed plugin '{id}' -> {display_path} ({} bytes)", bytes.len());
            Ok(true)
        }
        PluginCommands::CheckUpdates(args) => {
            let resp = client
                .post_json(
                    "/api/v1/plugins/check-updates",
                    &json!({
                        "force": args.force,
                        "blocking": args.blocking,
                    }),
                )
                .await?;
            if json_mode {
                emit_json(&resp)?;
                return Ok(true);
            }
            let Some(updates) = resp.get("updates").and_then(Value::as_array) else {
                println!("No GitHub-backed plugins to check.");
                return Ok(true);
            };
            if updates.is_empty() {
                println!("No GitHub-backed plugins to check.");
                return Ok(true);
            }
            for u in updates {
                let pid = str_field(u, "pluginId");
                let cur = str_field(u, "currentVersion");
                let latest = u
                    .get("latestVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let has_up = u.get("hasUpdate").and_then(Value::as_bool).unwrap_or(false);
                let err = u.get("error").and_then(Value::as_str);
                if let Some(e) = err {
                    println!("  {pid}: v{cur} (error: {e})");
                } else if has_up {
                    println!("  {pid}: v{cur} -> v{latest} [UPDATE AVAILABLE]");
                } else {
                    println!("  {pid}: v{cur} (up to date, latest={latest})");
                }
            }
            Ok(true)
        }
        PluginCommands::Update { id } => {
            let resp = client
                .post_empty(&format!(
                    "/api/v1/plugins/{}/update",
                    encode_path_segment(&id)
                ))
                .await?;
            if json_mode {
                emit_json(&resp)?;
                return Ok(true);
            }
            println!(
                "Updated plugin '{}' to v{}",
                str_field(&resp, "id"),
                str_field(&resp, "version")
            );
            Ok(true)
        }
        PluginCommands::Rollback { id, version } => {
            let body = match version {
                Some(v) => json!({ "version": v }),
                None => json!({}),
            };
            let resp = client
                .post_json(
                    &format!("/api/v1/plugins/{}/rollback", encode_path_segment(&id)),
                    &body,
                )
                .await?;
            if json_mode {
                emit_json(&resp)?;
                return Ok(true);
            }
            println!(
                "Rolled back plugin '{}' to v{}",
                str_field(&resp, "id"),
                str_field(&resp, "version")
            );
            Ok(true)
        }
        PluginCommands::Scaffold(_) | PluginCommands::Validate { .. } => unreachable!(),
    }
}

async fn cmd_plugin_validate(path: &Path, data_dir: &Path, json_mode: bool) -> Result<bool> {
    let target = client::normalize_display_path(path);
    let target_str = target.display().to_string();

    let result_val = match ControlClient::from_data_dir(data_dir) {
        Ok(client) => {
            match client
                .post_json(
                    "/api/v1/debug/validate-plugin",
                    &json!({ "path": target_str }),
                )
                .await
            {
                Ok(val) => val,
                Err(err) if is_daemon_unavailable(&err) => validate_plugin_offline(&target).await?,
                Err(err) => return Err(err),
            }
        }
        Err(err) if is_daemon_unavailable(&err) => validate_plugin_offline(&target).await?,
        Err(err) => return Err(err),
    };

    let valid = result_val
        .get("valid")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if json_mode {
        emit_json(&result_val)?;
        return Ok(valid);
    }

    println!(
        "Plugin validation ({}): {}",
        target.display(),
        if valid { "VALID" } else { "INVALID" }
    );
    if let Some(errors) = result_val.get("errors").and_then(Value::as_array) {
        for err in errors {
            if let Some(msg) = err.as_str() {
                println!("  ERROR   : {msg}");
            }
        }
    }
    if let Some(warnings) = result_val.get("warnings").and_then(Value::as_array) {
        for warn in warnings {
            if let Some(msg) = warn.as_str() {
                println!("  WARNING : {msg}");
            }
        }
    }

    Ok(valid)
}

async fn validate_plugin_offline(target: &Path) -> Result<Value> {
    let tmp_dir = std::env::temp_dir().join(format!(
        "firefly-cli-validate-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    fs::create_dir_all(&tmp_dir)
        .with_context(|| format!("failed to create temp dir {}", tmp_dir.display()))?;

    let result = async {
        let db = Database::open(&tmp_dir.join("validate.db"))?;
        let live = LiveStateManager::new(None);
        let clients = Arc::new(SiteClientPool::new());
        let deps = BridgeDeps::new(db, live, clients, None);
        let config = Arc::new(RwLock::new(AppConfig::default()));
        let pool = Arc::new(
            QuickJsPool::with_config(PoolConfig {
                pool_size: 1,
                ..PoolConfig::default()
            })
            .await?,
        );
        let manager = PluginManager::with_pool(tmp_dir.join("plugins"), config, deps, pool).await?;
        let dto = manager.validate_plugin_dir_or_zip(target).await?;
        serde_json::to_value(dto).context("failed to serialize validation result")
    }
    .await;

    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

// ============================================================================
// 8. sdk (online with embedded offline fallback)
// ============================================================================

async fn cmd_sdk(command: SdkCommands, data_dir: &Path, json_mode: bool) -> Result<()> {
    match command {
        SdkCommands::Overview => {
            let val = match ControlClient::from_data_dir(data_dir) {
                Ok(client) => match client.get_json("/api/v1/sdk/overview").await {
                    Ok(v) => v,
                    Err(err) if is_daemon_unavailable(&err) => builtin_sdk_overview(),
                    Err(err) => return Err(err),
                },
                Err(err) if is_daemon_unavailable(&err) => builtin_sdk_overview(),
                Err(err) => return Err(err),
            };
            if json_mode {
                return emit_json(&val);
            }
            println!(
                "Firefly Plugin SDK Overview (Host v{}, API v{})",
                str_field(&val, "hostVersion"),
                str_field(&val, "apiVersion")
            );
            if let Some(arch) = val.get("architecture") {
                println!("  Runtime : {}", str_field(arch, "runtime"));
                println!("  Sandbox : {}", str_field(arch, "sandbox"));
            }
            println!(
                "  Hooks   : {}",
                string_array_join(val.get("validHooks"), ", ")
            );
            println!(
                "  Perms   : {}",
                string_array_join(val.get("validPermissions"), ", ")
            );
            println!("Use `firefly sdk overview --json` for full structured documentation.");
            Ok(())
        }
        SdkCommands::Types => {
            let dts = match ControlClient::from_data_dir(data_dir) {
                Ok(client) => match client.get_text("/api/v1/sdk/types").await {
                    Ok(t) => t,
                    Err(err) if is_daemon_unavailable(&err) => SDK_TYPES_DTS.to_string(),
                    Err(err) => return Err(err),
                },
                Err(err) if is_daemon_unavailable(&err) => SDK_TYPES_DTS.to_string(),
                Err(err) => return Err(err),
            };
            if json_mode {
                return emit_json(&json!({ "types": dts }));
            }
            print!("{dts}");
            Ok(())
        }
        SdkCommands::Schema => {
            let val = match ControlClient::from_data_dir(data_dir) {
                Ok(client) => match client.get_json("/api/v1/sdk/manifest-schema").await {
                    Ok(v) => v,
                    Err(err) if is_daemon_unavailable(&err) => builtin_sdk_manifest_schema(),
                    Err(err) => return Err(err),
                },
                Err(err) if is_daemon_unavailable(&err) => builtin_sdk_manifest_schema(),
                Err(err) => return Err(err),
            };
            emit_json(&val)
        }
        SdkCommands::Examples { id } => match id {
            None => {
                let val = match ControlClient::from_data_dir(data_dir) {
                    Ok(client) => match client.get_json("/api/v1/sdk/examples").await {
                        Ok(v) => v,
                        Err(err) if is_daemon_unavailable(&err) => offline_sdk_examples_summary(),
                        Err(err) => return Err(err),
                    },
                    Err(err) if is_daemon_unavailable(&err) => offline_sdk_examples_summary(),
                    Err(err) => return Err(err),
                };
                if json_mode {
                    return emit_json(&val);
                }
                if let Some(list) = val.get("examples").and_then(Value::as_array) {
                    for ex in list {
                        println!(
                            "  {:<22} {:<16} {}",
                            str_field(ex, "id"),
                            str_field(ex, "displayName"),
                            str_field(ex, "description")
                        );
                    }
                }
                Ok(())
            }
            Some(ex_id) => {
                let val = match ControlClient::from_data_dir(data_dir) {
                    Ok(client) => match client
                        .get_json(&format!(
                            "/api/v1/sdk/examples/{}",
                            encode_path_segment(&ex_id)
                        ))
                        .await
                    {
                        Ok(v) => v,
                        Err(err) if is_daemon_unavailable(&err) => offline_sdk_example(&ex_id)?,
                        Err(err) => return Err(err),
                    },
                    Err(err) if is_daemon_unavailable(&err) => offline_sdk_example(&ex_id)?,
                    Err(err) => return Err(err),
                };
                if json_mode {
                    return emit_json(&val);
                }
                println!(
                    "SDK Example: {} ({})",
                    str_field(&val, "displayName"),
                    str_field(&val, "id")
                );
                println!("Description: {}", str_field(&val, "description"));
                if let Some(manifest) = val.get("manifest") {
                    println!("\n--- manifest.json ---\n{}", serde_json::to_string_pretty(manifest)?);
                }
                if let Some(src) = val.get("sourceTs").and_then(Value::as_str) {
                    println!("\n--- src/index.ts ---\n{src}");
                }
                Ok(())
            }
        },
    }
}

fn offline_sdk_examples_summary() -> Value {
    let summaries: Vec<SdkExampleSummaryDto> = builtin_sdk_examples()
        .into_iter()
        .map(|ex| SdkExampleSummaryDto {
            id: ex.id,
            display_name: ex.display_name,
            description: ex.description,
        })
        .collect();
    json!({ "examples": summaries })
}

fn offline_sdk_example(id: &str) -> Result<Value> {
    let example = builtin_sdk_example(id)
        .ok_or_else(|| anyhow!("SDK example '{id}' not found"))?;
    serde_json::to_value(example).context("failed to serialize SDK example")
}

// ============================================================================
// 9. debug
// ============================================================================

async fn cmd_debug(command: DebugCommands, data_dir: &Path, json_mode: bool) -> Result<()> {
    let client = ControlClient::from_data_dir(data_dir)?;
    match command {
        DebugCommands::Test(args) => {
            let raw = if args.request == "-" {
                let mut buf = String::new();
                io::stdin()
                    .read_to_string(&mut buf)
                    .context("failed to read request spec JSON from stdin")?;
                buf
            } else {
                fs::read_to_string(&args.request)
                    .with_context(|| format!("failed to read request spec file {}", args.request))?
            };

            let spec: Value = serde_json::from_str(&raw)
                .context("failed to parse request spec JSON")?;
            let mut obj = spec
                .as_object()
                .cloned()
                .ok_or_else(|| anyhow!("request spec must be a JSON object"))?;

            if !obj.contains_key("path") {
                bail!("request spec JSON must include a 'path' string field");
            }
            obj.insert("siteId".to_string(), Value::String(args.site));
            obj.insert(
                "executeUpstream".to_string(),
                Value::Bool(args.execute_upstream),
            );

            let resp = client
                .post_json("/api/v1/debug/test-pipeline", &Value::Object(obj))
                .await?;
            if json_mode {
                return emit_json(&resp);
            }
            print_pipeline_result(&resp);
            Ok(())
        }
        DebugCommands::Replay(args) => {
            let payload = json!({
                "requestId": args.request_id,
                "siteId": args.site,
                "dryRun": !args.execute_upstream,
            });
            let resp = client.post_json("/api/v1/debug/replay", &payload).await?;
            if json_mode {
                return emit_json(&resp);
            }
            println!(
                "Replayed Request: {}",
                str_field(&resp, "originalRequestId")
            );
            if let Some(replay) = resp.get("replay") {
                print_pipeline_result(replay);
            }
            Ok(())
        }
    }
}

fn print_pipeline_result(res: &Value) {
    println!(
        "Site: {} | Protocol: {} | DryRun: {} | Action: {}",
        str_field(res, "siteId"),
        str_field(res, "protocol"),
        res.get("dryRun").and_then(Value::as_bool).unwrap_or(true),
        str_field(res, "action")
    );
    if let Some(execs) = res.get("executions").and_then(Value::as_array) {
        println!("Executions ({}):", execs.len());
        for ex in execs {
            println!(
                "  {}.{} -> {} ({}ms)",
                str_field(ex, "plugin_id"),
                str_field(ex, "hook"),
                str_field(ex, "action"),
                ex.get("duration_ms").and_then(Value::as_u64).unwrap_or(0)
            );
        }
    }
    if let Some(upstream) = res.get("upstreamResponse").filter(|v| !v.is_null()) {
        println!(
            "Upstream Response: HTTP {}",
            upstream
                .get("status")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        );
    }
}

// ============================================================================
// 10. skill
// ============================================================================

fn cmd_skill(command: SkillCommands, json_mode: bool) -> Result<()> {
    match command {
        SkillCommands::Install { target, dest } => {
            let res = install_skill(target, dest)?;
            if json_mode {
                return emit_json(&serde_json::to_value(&res)?);
            }
            println!(
                "Installed official Firefly Agent Harness skill ({}) -> {} ({} bytes)",
                res.target, res.path, res.bytes
            );
            Ok(())
        }
    }
}

// ============================================================================
// Formatting Helpers
// ============================================================================

fn str_field<'a>(val: &'a Value, key: &str) -> &'a str {
    val.get(key).and_then(Value::as_str).unwrap_or("-")
}

fn nested_u64(val: Option<&Value>, key: &str) -> u64 {
    val.and_then(|v| v.get(key))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn string_array_join(val: Option<&Value>, sep: &str) -> String {
    let Some(arr) = val.and_then(Value::as_array) else {
        return "-".to_string();
    };
    let items: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
    if items.is_empty() {
        "-".to_string()
    } else {
        items.join(sep)
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let prefix: String = s.chars().take(max_chars - 1).collect();
    format!("{prefix}…")
}

fn format_duration_ms(ms: u64) -> String {
    let secs = ms / 1000;
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem_secs = secs % 60;
    if hours > 0 {
        format!("{hours}h {mins}m {rem_secs}s")
    } else if mins > 0 {
        format!("{mins}m {rem_secs}s")
    } else {
        format!("{rem_secs}s")
    }
}
