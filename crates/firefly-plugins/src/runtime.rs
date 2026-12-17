//! Bounded QuickJS `AsyncRuntime` worker pool with memory/stack limits,
//! interrupt-based timeout & cancellation guards, periodic GC, and worker rotation.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use firefly_core::hooks::HookContextInfo;
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Function, Promise, async_with};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Semaphore};

use crate::bridge::{HookBridgeState, build_host_object, sanitized_site_for_js};
use crate::manifest::LoadedPlugin;
use crate::protocols_js::PROTOCOLS_JS_BOOTSTRAP;

/// Default number of QuickJS workers in the pool.
pub const DEFAULT_POOL_SIZE: usize = 2;
/// Hard upper bound on QuickJS worker count.
pub const MAX_POOL_SIZE: usize = 4;
/// Default QuickJS heap memory limit per worker (32 MiB).
pub const DEFAULT_MEMORY_LIMIT_BYTES: usize = 32 * 1024 * 1024;
/// Default QuickJS stack size limit per worker (1 MiB).
pub const DEFAULT_MAX_STACK_SIZE_BYTES: usize = 1024 * 1024;
/// Default execution timeout for non-fetch hooks (5 seconds).
pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 5_000;
/// Execution timeout for `onRequest` hooks with `upstream_fetch` permission (120 seconds).
pub const DEFAULT_FETCH_HOOK_TIMEOUT_MS: u64 = 120_000;
/// Run `rt.run_gc()` every N invocations on a worker.
pub const DEFAULT_GC_INTERVAL: u64 = 200;
/// Replace a worker with a fresh `AsyncRuntime` every N invocations.
pub const DEFAULT_ROTATE_INTERVAL: u64 = 2_000;

/// Configuration parameters for [`QuickJsPool`].
#[derive(Debug, Clone)]
pub struct PoolConfig {
    pub pool_size: usize,
    pub memory_limit_bytes: usize,
    pub max_stack_size_bytes: usize,
    pub default_timeout_ms: u64,
    pub fetch_hook_timeout_ms: u64,
    pub gc_interval: u64,
    pub rotate_interval: u64,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            pool_size: DEFAULT_POOL_SIZE,
            memory_limit_bytes: DEFAULT_MEMORY_LIMIT_BYTES,
            max_stack_size_bytes: DEFAULT_MAX_STACK_SIZE_BYTES,
            default_timeout_ms: DEFAULT_HOOK_TIMEOUT_MS,
            fetch_hook_timeout_ms: DEFAULT_FETCH_HOOK_TIMEOUT_MS,
            gc_interval: DEFAULT_GC_INTERVAL,
            rotate_interval: DEFAULT_ROTATE_INTERVAL,
        }
    }
}

/// Runtime telemetry snapshot for [`QuickJsPool`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolMetrics {
    pub pool_size: usize,
    pub active_workers: usize,
    pub total_invocations: u64,
    pub rotations: u64,
    pub timeouts: u64,
    pub errors: u64,
}

struct PluginContextSlot {
    code_hash: String,
    ctx: AsyncContext,
}

struct QuickJsWorker {
    // IMPORTANT: `contexts` MUST be declared before `rt` so Rust drops every
    // `AsyncContext` BEFORE dropping the owning `AsyncRuntime`.
    contexts: HashMap<String, PluginContextSlot>,
    rt: AsyncRuntime,
    invocations: u64,
}

async fn create_bootstrapped_context(rt: &AsyncRuntime) -> Result<AsyncContext> {
    let ctx = AsyncContext::full(rt)
        .await
        .context("failed to create QuickJS AsyncContext")?;

    let bootstrap_res: Result<(), String> = ctx
        .with(|ctx| {
            ctx.eval::<(), _>(PROTOCOLS_JS_BOOTSTRAP)
                .catch(&ctx)
                .map_err(|e| e.to_string())
        })
        .await;
    if let Err(err) = bootstrap_res {
        return Err(anyhow!(
            "failed to evaluate QuickJS protocol bootstrap: {err}"
        ));
    }

    Ok(ctx)
}

impl QuickJsWorker {
    async fn create(config: &PoolConfig) -> Result<Self> {
        let rt = AsyncRuntime::new().context("failed to create QuickJS AsyncRuntime")?;
        rt.set_memory_limit(config.memory_limit_bytes).await;
        rt.set_max_stack_size(config.max_stack_size_bytes).await;

        Ok(Self {
            contexts: HashMap::new(),
            rt,
            invocations: 0,
        })
    }
}

struct ActiveWorkerGuard<'a> {
    counter: &'a AtomicUsize,
}

impl Drop for ActiveWorkerGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Bounded pool of sandboxed QuickJS `AsyncRuntime` workers.
pub struct QuickJsPool {
    config: PoolConfig,
    semaphore: Arc<Semaphore>,
    workers: Mutex<Vec<QuickJsWorker>>,
    active_workers: AtomicUsize,
    total_invocations: AtomicU64,
    rotations: AtomicU64,
    timeouts: AtomicU64,
    errors: AtomicU64,
}

impl QuickJsPool {
    /// Creates a new pool with `pool_size` workers (clamped to `1..=4`) and default limits.
    pub async fn new(pool_size: usize) -> Result<Self> {
        let cfg = PoolConfig {
            pool_size,
            ..PoolConfig::default()
        };
        Self::with_config(cfg).await
    }

    /// Creates a new pool with custom [`PoolConfig`] (e.g. shorter timeouts for tests).
    pub async fn with_config(mut config: PoolConfig) -> Result<Self> {
        config.pool_size = config.pool_size.clamp(1, MAX_POOL_SIZE);
        if config.gc_interval == 0 {
            config.gc_interval = DEFAULT_GC_INTERVAL;
        }
        if config.rotate_interval == 0 {
            config.rotate_interval = DEFAULT_ROTATE_INTERVAL;
        }

        let mut workers = Vec::with_capacity(config.pool_size);
        for _ in 0..config.pool_size {
            workers.push(QuickJsWorker::create(&config).await?);
        }

        Ok(Self {
            semaphore: Arc::new(Semaphore::new(config.pool_size)),
            workers: Mutex::new(workers),
            config,
            active_workers: AtomicUsize::new(0),
            total_invocations: AtomicU64::new(0),
            rotations: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
            errors: AtomicU64::new(0),
        })
    }

    /// Returns a snapshot of pool health and execution metrics.
    pub fn metrics(&self) -> PoolMetrics {
        PoolMetrics {
            pool_size: self.config.pool_size,
            active_workers: self.active_workers.load(Ordering::Relaxed),
            total_invocations: self.total_invocations.load(Ordering::Relaxed),
            rotations: self.rotations.load(Ordering::Relaxed),
            timeouts: self.timeouts.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
        }
    }

    /// Validates that `code` parses and exports a valid plugin object inside an isolated QuickJS worker.
    pub async fn validate_plugin_code(&self, plugin_id: &str, code: &str) -> Result<()> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .context("QuickJS pool semaphore closed")?;

        let worker = QuickJsWorker::create(&self.config).await?;
        let ctx = create_bootstrapped_context(&worker.rt).await?;
        let deadline = Instant::now() + Duration::from_millis(self.config.default_timeout_ms);
        let timed_out = Arc::new(AtomicBool::new(false));
        let timed_out_ih = timed_out.clone();

        worker
            .rt
            .set_interrupt_handler(Some(Box::new(move || {
                if Instant::now() >= deadline {
                    timed_out_ih.store(true, Ordering::Relaxed);
                    return true;
                }
                false
            })))
            .await;

        let id_owned = plugin_id.to_string();
        let code_owned = code.to_string();
        let res: Result<(), String> = ctx
            .with(|ctx| {
                let loader: Function = ctx
                    .globals()
                    .get("__fireflyLoadPlugin")
                    .catch(&ctx)
                    .map_err(|e| e.to_string())?;
                loader
                    .call::<_, bool>((id_owned, code_owned))
                    .catch(&ctx)
                    .map_err(|e| e.to_string())?;
                Ok(())
            })
            .await;

        worker.rt.set_interrupt_handler(None).await;
        drop(ctx);
        drop(worker);

        if timed_out.load(Ordering::Relaxed) {
            return Err(anyhow!(
                "plugin '{plugin_id}' timed out during load validation"
            ));
        }

        res.map_err(|err| anyhow!("plugin '{plugin_id}' failed JS validation: {err}"))
    }

    /// Executes a single plugin hook on a bounded QuickJS worker with timeout, cancellation,
    /// interrupt guard, periodic GC, and automatic tainted-worker rotation.
    pub async fn invoke_hook(
        &self,
        plugin: &LoadedPlugin,
        hook_name: &str,
        input_json: Value,
        merged_config: Value,
        hook_ctx: &HookContextInfo,
        bridge_state: HookBridgeState,
    ) -> Result<Option<Value>> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .context("QuickJS pool semaphore closed")?;

        self.active_workers.fetch_add(1, Ordering::Relaxed);
        let _active_guard = ActiveWorkerGuard {
            counter: &self.active_workers,
        };

        let mut worker = {
            let mut guard = self.workers.lock().await;
            guard.pop()
        };
        let mut worker = match worker.take() {
            Some(w) => w,
            None => QuickJsWorker::create(&self.config).await?,
        };

        self.total_invocations.fetch_add(1, Ordering::Relaxed);

        let timeout_ms =
            if hook_name == "onRequest" && plugin.manifest.has_permission("upstream_fetch") {
                self.config.fetch_hook_timeout_ms
            } else {
                self.config.default_timeout_ms
            };
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let tokio_deadline = tokio::time::Instant::from_std(deadline);

        let interrupt_flag = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));

        let flag_ih = interrupt_flag.clone();
        let timed_out_ih = timed_out.clone();
        let cancelled_ih = cancelled.clone();
        let cancel_ih = hook_ctx.cancel.clone();

        worker
            .rt
            .set_interrupt_handler(Some(Box::new(move || {
                if flag_ih.load(Ordering::Relaxed) {
                    return true;
                }
                if cancel_ih.is_cancelled() {
                    cancelled_ih.store(true, Ordering::Relaxed);
                    return true;
                }
                if Instant::now() >= deadline {
                    timed_out_ih.store(true, Ordering::Relaxed);
                    return true;
                }
                false
            })))
            .await;

        let plugin_id = plugin.manifest.id.clone();
        let code_hash = plugin.code_hash();
        let existing_slot = match worker.contexts.remove(&plugin_id) {
            Some(slot) if slot.code_hash == code_hash => Some(slot),
            _ => None,
        };
        let (plugin_ctx, plugin_code) = match existing_slot {
            Some(slot) => (slot.ctx, None),
            None => (
                create_bootstrapped_context(&worker.rt).await?,
                Some(plugin.code.clone()),
            ),
        };
        let loaded_ok = Arc::new(AtomicBool::new(plugin_code.is_none()));
        let loaded_ok_exec = loaded_ok.clone();

        let input_str = serde_json::to_string(&input_json)
            .context("failed to serialize plugin hook input")?;
        let meta_json = json!({
            "config": merged_config,
            "site": sanitized_site_for_js(&hook_ctx.site),
            "request": {
                "requestId": hook_ctx.request_id,
                "protocol": hook_ctx.protocol.as_str(),
                "method": hook_ctx.method,
                "path": hook_ctx.path,
                "query": hook_ctx.query,
                "attempt": hook_ctx.attempt,
                "bucketRetries": hook_ctx.bucket_retries,
                "totalRetries": hook_ctx.total_retries,
                "elapsedMs": hook_ctx.elapsed_ms,
            }
        });
        let meta_str = serde_json::to_string(&meta_json)
            .context("failed to serialize plugin hook meta")?;

        let hook_name_owned = hook_name.to_string();
        let plugin_id_for_js = plugin_id.clone();

        let exec_fut = async_with!(plugin_ctx => |ctx| {
            if let Some(code_src) = plugin_code {
                let loader: Function = ctx
                    .globals()
                    .get("__fireflyLoadPlugin")
                    .catch(&ctx)
                    .map_err(|e| e.to_string())?;
                loader
                    .call::<_, bool>((plugin_id_for_js.clone(), code_src))
                    .catch(&ctx)
                    .map_err(|e| e.to_string())?;
                loaded_ok_exec.store(true, Ordering::Relaxed);
            }

            let host_obj = build_host_object(&ctx, bridge_state)
                .catch(&ctx)
                .map_err(|e| e.to_string())?;

            let invoke_fn: Function = ctx
                .globals()
                .get("__fireflyInvokeHook")
                .catch(&ctx)
                .map_err(|e| e.to_string())?;

            let promise: Promise = invoke_fn
                .call((plugin_id_for_js, hook_name_owned, input_str, meta_str, host_obj))
                .catch(&ctx)
                .map_err(|e| e.to_string())?;

            let output: Option<String> = promise
                .into_future()
                .await
                .catch(&ctx)
                .map_err(|e| e.to_string())?;

            Ok::<Option<String>, String>(output)
        });

        let mut tainted = false;
        let outcome: Result<Option<Value>> = tokio::select! {
            biased;
            _ = hook_ctx.cancel.cancelled() => {
                interrupt_flag.store(true, Ordering::Relaxed);
                cancelled.store(true, Ordering::Relaxed);
                tainted = true;
                Err(anyhow!("plugin '{plugin_id}' hook '{hook_name}' cancelled"))
            }
            _ = tokio::time::sleep_until(tokio_deadline) => {
                interrupt_flag.store(true, Ordering::Relaxed);
                timed_out.store(true, Ordering::Relaxed);
                tainted = true;
                self.timeouts.fetch_add(1, Ordering::Relaxed);
                self.errors.fetch_add(1, Ordering::Relaxed);
                Err(anyhow!("plugin '{plugin_id}' hook '{hook_name}' timed out after {timeout_ms}ms"))
            }
            res = exec_fut => {
                match res {
                    Ok(maybe_json) => {
                        match maybe_json {
                            None => Ok(None),
                            Some(raw) => serde_json::from_str::<Value>(&raw)
                                .map(Some)
                                .with_context(|| format!("invalid JSON returned by plugin '{plugin_id}' hook '{hook_name}'")),
                        }
                    }
                    Err(err_str) => {
                        if cancelled.load(Ordering::Relaxed) {
                            tainted = true;
                            Err(anyhow!("plugin '{plugin_id}' hook '{hook_name}' cancelled"))
                        } else if timed_out.load(Ordering::Relaxed) {
                            tainted = true;
                            self.timeouts.fetch_add(1, Ordering::Relaxed);
                            self.errors.fetch_add(1, Ordering::Relaxed);
                            Err(anyhow!("plugin '{plugin_id}' hook '{hook_name}' timed out after {timeout_ms}ms"))
                        } else {
                            let lower = err_str.to_ascii_lowercase();
                            if lower.contains("out of memory") || lower.contains("stack overflow") {
                                tainted = true;
                            }
                            self.errors.fetch_add(1, Ordering::Relaxed);
                            Err(anyhow!("plugin '{plugin_id}' hook '{hook_name}' failed: {err_str}"))
                        }
                    }
                }
            }
        };

        // Return healthy worker (with periodic GC / rotation) or replace tainted worker.
        if tainted {
            drop(plugin_ctx);
            drop(worker);
            self.rotations.fetch_add(1, Ordering::Relaxed);
            if let Ok(fresh) = QuickJsWorker::create(&self.config).await {
                let mut guard = self.workers.lock().await;
                guard.push(fresh);
            }
        } else {
            if loaded_ok.load(Ordering::Relaxed) {
                worker.contexts.insert(
                    plugin_id,
                    PluginContextSlot {
                        code_hash,
                        ctx: plugin_ctx,
                    },
                );
            } else {
                drop(plugin_ctx);
            }
            worker.rt.set_interrupt_handler(None).await;
            worker.invocations += 1;

            if worker.invocations >= self.config.rotate_interval {
                drop(worker);
                self.rotations.fetch_add(1, Ordering::Relaxed);
                if let Ok(fresh) = QuickJsWorker::create(&self.config).await {
                    let mut guard = self.workers.lock().await;
                    guard.push(fresh);
                }
            } else {
                if worker.invocations % self.config.gc_interval == 0 {
                    worker.rt.run_gc().await;
                }
                let mut guard = self.workers.lock().await;
                guard.push(worker);
            }
        }

        outcome
    }
}
