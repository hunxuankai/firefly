import { useEffect, useState } from "react";
import {
  AlertTriangle,
  Clock,
  Loader2,
  RefreshCw,
  RotateCw,
  Square,
  Terminal,
  Zap,
} from "lucide-react";
import type { LiveRequest } from "../types";
import {
  durationBadgeClass,
  durationHighlightClass,
  formatDurationMs,
  isLocalProxyRelayClient,
  phaseLabel,
  protocolBadgeClass,
  protocolLabel,
  rateLimitLabel,
  shortCwdName,
} from "../utils/format";

export interface LiveRequestBarProps {
  requests: LiveRequest[];
  onRetryNow: (requestId: string) => Promise<void> | void;
  onCancel: (requestId: string) => Promise<void> | void;
}

export function LiveRequestBar({
  requests,
  onRetryNow,
  onCancel,
}: LiveRequestBarProps) {
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [busyIds, setBusyIds] = useState<Record<string, "retry" | "cancel">>({});

  useEffect(() => {
    if (requests.length === 0) return;
    setNowMs(Date.now());
    const timer = setInterval(() => {
      setNowMs(Date.now());
    }, 200);
    return () => clearInterval(timer);
  }, [requests.length]);

  if (requests.length === 0) {
    return (
      <div className="flex items-center justify-between rounded-xl border border-zinc-200/90 bg-white px-4 py-3.5 dark:border-[#242936] dark:bg-[#13161c]">
        <div className="flex items-center gap-3">
          <div className="flex h-8 w-8 items-center justify-center rounded-lg bg-emerald-500/10 text-emerald-600 dark:text-emerald-400">
            <Zap className="h-4 w-4" />
          </div>
          <div>
            <p className="text-xs font-medium text-zinc-900 dark:text-zinc-100">
              当前无进行中的上游请求
            </p>
            <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
              当 AI 客户端通过萤火代理发起请求或触发 429/5xx 自动重试时，这里会实时展示进度与倒计时
            </p>
          </div>
        </div>
        <span className="rounded-full border border-emerald-500/25 bg-emerald-500/10 px-2.5 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-300">
          空闲待命
        </span>
      </div>
    );
  }

  const handleAction = async (reqId: string, action: "retry" | "cancel") => {
    setBusyIds((prev) => ({ ...prev, [reqId]: action }));
    try {
      if (action === "retry") {
        await onRetryNow(reqId);
      } else {
        await onCancel(reqId);
      }
    } finally {
      setBusyIds((prev) => {
        const next = { ...prev };
        delete next[reqId];
        return next;
      });
    }
  };

  const sortedRequests = requests
    .map((req) => {
      const startedMs = Date.parse(req.started_at);
      const liveElapsedMs = Number.isFinite(startedMs)
        ? Math.max(req.elapsed_ms, nowMs - startedMs)
        : req.elapsed_ms;
      return { req, startedMs, liveElapsedMs };
    })
    .sort((a, b) => {
      if (b.liveElapsedMs !== a.liveElapsedMs) {
        return b.liveElapsedMs - a.liveElapsedMs;
      }
      if (
        Number.isFinite(a.startedMs) &&
        Number.isFinite(b.startedMs) &&
        a.startedMs !== b.startedMs
      ) {
        return a.startedMs - b.startedMs;
      }
      if (a.req.started_at !== b.req.started_at) {
        return a.req.started_at.localeCompare(b.req.started_at);
      }
      return a.req.request_id.localeCompare(b.req.request_id);
    });

  return (
    <div className="space-y-2.5">
      {sortedRequests.map(({ req, liveElapsedMs }) => {
        const isRetrying = req.phase === "retrying";

        let countdownMs: number | null = null;
        if (isRetrying) {
          if (req.next_retry_at) {
            const targetMs = Date.parse(req.next_retry_at);
            if (Number.isFinite(targetMs)) {
              countdownMs = Math.max(0, targetMs - nowMs);
            }
          }
          if (countdownMs === null && req.retry_in_ms !== null) {
            countdownMs = Math.max(0, req.retry_in_ms);
          }
        }

        const displayTitle = req.client_title || req.session_title;
        const cwdLeaf = shortCwdName(req.client_cwd);
        const secondaryLabel = [req.client_app, cwdLeaf].filter(Boolean).join(" · ");
        const detailParts = [
          req.client_cwd || null,
          req.client_pid != null ? `PID ${req.client_pid}` : null,
        ].filter(Boolean);
        const distinctSessionNote =
          req.client_title && req.session_title && req.client_title !== req.session_title
            ? `会话：${req.session_title}`
            : null;
        const terminalTooltip = [displayTitle, distinctSessionNote, ...detailParts]
          .filter(Boolean)
          .join(" · ");
        const secondaryTooltip = [req.client_app, ...detailParts].filter(Boolean).join(" · ");

        const taskStartedMs = req.task_started_at ? Date.parse(req.task_started_at) : Number.NaN;
        const liveTaskElapsedMs = Number.isFinite(taskStartedMs)
          ? Math.max(liveElapsedMs, nowMs - taskStartedMs)
          : null;
        const showTaskElapsed =
          liveTaskElapsedMs !== null && liveTaskElapsedMs > liveElapsedMs + 1000;

        const busy = busyIds[req.request_id];
        const isProxyRelay =
          isLocalProxyRelayClient(req.client_app) ||
          isLocalProxyRelayClient(req.client_title);

        return (
          <div
            key={req.request_id}
            data-request-id={req.request_id}
            className={`rounded-xl border p-3.5 transition-colors ${
              isRetrying
                ? "border-amber-500/45 bg-amber-50/70 shadow-[0_0_24px_rgba(245,158,11,0.08)] dark:border-amber-500/35 dark:bg-amber-950/20"
                : "border-zinc-200/90 bg-white dark:border-[#242936] dark:bg-[#13161c]"
            }`}
          >
            <div className="flex flex-wrap items-start justify-between gap-3">
              {/* Left info */}
              <div className="min-w-0 flex-1 space-y-1.5">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="relative flex h-2 w-2 shrink-0">
                    <span
                      className={`absolute inline-flex h-full w-full animate-ping rounded-full opacity-75 ${
                        isRetrying ? "bg-amber-400" : "bg-emerald-400"
                      }`}
                    />
                    <span
                      className={`relative inline-flex h-2 w-2 rounded-full ${
                        isRetrying ? "bg-amber-500" : "bg-emerald-500"
                      }`}
                    />
                  </span>

                  <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-50">
                    {req.site_name || req.site_id}
                  </span>

                  <span
                    className={`rounded border px-1.5 py-0.5 font-mono text-[10px] font-medium ${protocolBadgeClass(
                      req.protocol
                    )}`}
                  >
                    {protocolLabel(req.protocol)}
                  </span>

                  <span
                    className={`rounded px-1.5 py-0.5 text-[10px] font-medium ${
                      isRetrying
                        ? "bg-amber-500/20 text-amber-800 dark:text-amber-200"
                        : "bg-zinc-200/70 text-zinc-700 dark:bg-zinc-800 dark:text-zinc-300"
                    }`}
                  >
                    {phaseLabel(req.phase)}
                  </span>

                  <span className="font-mono text-[11px] font-semibold text-zinc-700 tabular-nums dark:text-zinc-300">
                    尝试 #{req.attempt}
                  </span>

                  {req.rate_limit_kind && (
                    <span className="inline-flex items-center gap-1 rounded border border-amber-500/35 bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-800 dark:text-amber-300">
                      <AlertTriangle className="h-2.5 w-2.5" />
                      {rateLimitLabel(req.rate_limit_kind)}
                    </span>
                  )}

                  {displayTitle && (
                    <span
                      className="inline-flex max-w-[260px] items-center gap-1 rounded border border-zinc-200/90 bg-zinc-100/90 px-1.5 py-0.5 text-[11px] font-medium text-zinc-800 dark:border-zinc-700/80 dark:bg-zinc-800/90 dark:text-zinc-100"
                      title={terminalTooltip || displayTitle}
                    >
                      <Terminal className="h-3 w-3 shrink-0 text-amber-600 dark:text-amber-400" />
                      <span className="truncate">{displayTitle}</span>
                    </span>
                  )}

                  {isProxyRelay && (
                    <span
                      className="inline-flex items-center gap-1 rounded border border-amber-500/35 bg-amber-500/10 px-1.5 py-0.5 text-[10px] font-medium text-amber-800 dark:text-amber-300"
                      title="流量经本机代理内核中转，无法识别原始终端；建议设置 NO_PROXY=127.0.0.1,localhost,::1 直连 Firefly"
                    >
                      <AlertTriangle className="h-2.5 w-2.5" />
                      代理中转
                    </span>
                  )}

                  {secondaryLabel && (
                    <span
                      className="max-w-[220px] truncate rounded bg-zinc-100 px-1.5 py-0.5 font-mono text-[10px] text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-300"
                      title={secondaryTooltip || secondaryLabel}
                    >
                      {secondaryLabel}
                    </span>
                  )}
                </div>

                <div className="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] text-zinc-500 dark:text-zinc-400">
                  <span className="truncate max-w-[360px]" title={req.path}>
                    {req.path}
                  </span>
                  <span
                    className={
                      liveElapsedMs >= 30_000
                        ? `inline-flex items-center gap-1 rounded-full px-2 py-0.5 font-medium tabular-nums ${durationBadgeClass(
                            liveElapsedMs
                          )}`
                        : "inline-flex items-center gap-1 tabular-nums"
                    }
                  >
                    <Clock className="h-3 w-3" />
                    本次已耗时 {formatDurationMs(liveElapsedMs)}
                  </span>
                  {showTaskElapsed && liveTaskElapsedMs !== null && (
                    <span
                      className={`inline-flex items-center gap-1 tabular-nums ${durationHighlightClass(
                        liveTaskElapsedMs
                      )}`}
                    >
                      本轮任务 {formatDurationMs(liveTaskElapsedMs)}
                    </span>
                  )}
                  {req.retries > 0 && (
                    <span className="tabular-nums text-amber-700 dark:text-amber-300">
                      已重试 {req.retries} 次
                    </span>
                  )}
                </div>

                {(req.message || req.reason) && (
                  <p className="text-xs text-amber-900 dark:text-amber-200/90">
                    {req.message || req.reason}
                  </p>
                )}
              </div>

              {/* Right countdown + controls */}
              <div className="flex shrink-0 items-center gap-2">
                {isRetrying && countdownMs !== null && (
                  <div className="flex items-center gap-1.5 rounded-lg border border-amber-500/35 bg-amber-500/15 px-2.5 py-1 font-mono text-xs font-semibold text-amber-800 tabular-nums dark:text-amber-200">
                    <RotateCw className="h-3.5 w-3.5 animate-spin" />
                    <span>{(countdownMs / 1000).toFixed(1)}s 后重试</span>
                  </div>
                )}

                {isRetrying && (
                  <button
                    type="button"
                    disabled={Boolean(busy)}
                    onClick={() => void handleAction(req.request_id, "retry")}
                    className="inline-flex h-7 items-center gap-1 rounded-md border border-amber-500/50 bg-amber-500 px-2.5 text-xs font-medium text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                  >
                    {busy === "retry" ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <RefreshCw className="h-3 w-3" />
                    )}
                    立即重试
                  </button>
                )}

                <button
                  type="button"
                  disabled={Boolean(busy)}
                  onClick={() => void handleAction(req.request_id, "cancel")}
                  className="inline-flex h-7 items-center gap-1 rounded-md border border-rose-500/35 bg-rose-500/10 px-2.5 text-xs font-medium text-rose-700 hover:bg-rose-500/20 disabled:opacity-50 dark:text-rose-300"
                >
                  {busy === "cancel" ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : (
                    <Square className="h-3 w-3" />
                  )}
                  中止
                </button>
              </div>
            </div>
          </div>
        );
      })}
    </div>
  );
}
