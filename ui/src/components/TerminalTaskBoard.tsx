import { useEffect, useState } from "react";
import { AlertTriangle, Check, ChevronRight, Copy, Loader2, Terminal } from "lucide-react";
import type {
  TerminalTaskSort,
  TerminalTaskSummary,
  TerminalTaskWindow,
} from "../types";
import {
  copyToClipboard,
  durationHighlightClass,
  formatDurationMs,
  isLocalProxyRelayClient,
  shortCwdName,
} from "../utils/format";

export interface TerminalTaskBoardProps {
  tasks: TerminalTaskSummary[];
  activeTerminals?: number;
  loading?: boolean;
  window: TerminalTaskWindow;
  allowedWindows?: TerminalTaskWindow[];
  sort: TerminalTaskSort;
  onChangeWindow: (w: TerminalTaskWindow) => void;
  onChangeSort: (s: TerminalTaskSort) => void;
  onSelectTask: (task: TerminalTaskSummary) => void;
  compact?: boolean;
}

const WINDOW_LABELS: Record<TerminalTaskWindow, string> = {
  today: "今日",
  "24h": "24h",
  "7d": "7天",
};

const SORT_OPTIONS: Array<{ value: TerminalTaskSort; label: string }> = [
  { value: "span_desc", label: "任务跨度" },
  { value: "model_desc", label: "模型耗时" },
  { value: "recent", label: "最近活跃" },
];

const DEFAULT_ALLOWED_WINDOWS: TerminalTaskWindow[] = ["today", "24h"];

export function TerminalTaskBoard({
  tasks,
  activeTerminals,
  loading = false,
  window: activeWindow,
  allowedWindows = DEFAULT_ALLOWED_WINDOWS,
  sort,
  onChangeWindow,
  onChangeSort,
  onSelectTask,
  compact = false,
}: TerminalTaskBoardProps) {
  const hasActive = tasks.some((t) => t.is_active);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [copiedNoProxy, setCopiedNoProxy] = useState(false);
  const [snapshot, setSnapshot] = useState<{
    tasks: TerminalTaskSummary[];
    atMs: number;
  }>(() => ({ tasks, atMs: Date.now() }));

  useEffect(() => {
    const now = Date.now();
    setSnapshot({ tasks, atMs: now });
    setNowMs(now);
  }, [tasks]);

  useEffect(() => {
    if (!hasActive) return;
    const timer = setInterval(() => {
      setNowMs(Date.now());
    }, 1000);
    return () => clearInterval(timer);
  }, [hasActive, tasks]);

  const activeCount =
    activeTerminals !== undefined
      ? activeTerminals
      : new Set(tasks.filter((t) => t.is_active).map((t) => t.terminal_key)).size;

  const deltaSinceSnapshot =
    snapshot.tasks === tasks ? Math.max(0, nowMs - snapshot.atMs) : 0;
  const rows = tasks.map((task) => {
    const startedMs = Date.parse(task.started_at);
    const effectiveSpanMs =
      task.is_active && Number.isFinite(startedMs)
        ? Math.max(task.span_duration_ms, nowMs - startedMs)
        : task.span_duration_ms;
    const effectiveModelMs = task.is_active
      ? task.model_duration_ms +
        deltaSinceSnapshot * Math.max(1, task.active_request_ids.length)
      : task.model_duration_ms;
    return {
      task,
      effectiveSpanMs,
      effectiveModelMs,
    };
  });

  const maxPrimaryMs = Math.max(
    ...rows.map((r) => (sort === "model_desc" ? r.effectiveModelMs : r.effectiveSpanMs)),
    1
  );

  const relayTask = tasks.find(
    (t) =>
      isLocalProxyRelayClient(t.client_app) ||
      isLocalProxyRelayClient(t.client_title)
  );
  const relayName = relayTask?.client_app || relayTask?.client_title || null;

  const handleCopyNoProxy = async () => {
    const ok = await copyToClipboard("NO_PROXY=127.0.0.1,localhost,::1");
    if (ok) {
      setCopiedNoProxy(true);
      setTimeout(() => setCopiedNoProxy(false), 1800);
    }
  };

  return (
    <section className="rounded-xl border border-zinc-200/90 bg-white dark:border-[#242936] dark:bg-[#13161c]">
      {/* Header Bar */}
      <div
        className={`flex flex-wrap items-center justify-between gap-2.5 border-b border-zinc-200/80 dark:border-[#242936] ${
          compact ? "px-3.5 py-2.5" : "px-4 py-3"
        }`}
      >
        <div className="flex flex-wrap items-center gap-2">
          <Terminal className="h-4 w-4 shrink-0 text-amber-500" />
          <h2 className="text-xs font-semibold tracking-wide text-zinc-900 dark:text-zinc-50">
            终端任务耗时排行
          </h2>
          {activeCount > 0 && (
            <span className="inline-flex items-center gap-1.5 rounded-full border border-emerald-500/25 bg-emerald-500/10 px-2 py-0.5 text-[10px] font-medium text-emerald-700 tabular-nums dark:text-emerald-300">
              <span className="h-1.5 w-1.5 rounded-full bg-emerald-500" />
              {activeCount} 个终端活跃
            </span>
          )}
          {loading && tasks.length > 0 && (
            <Loader2 className="h-3 w-3 animate-spin text-zinc-400" />
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {/* Window Segmented Control */}
          <div
            role="group"
            aria-label="时间范围"
            className="inline-flex items-center rounded-lg border border-zinc-200/90 bg-zinc-100/70 p-0.5 dark:border-[#242936] dark:bg-[#0f1218]"
          >
            {allowedWindows.map((win) => {
              const selected = win === activeWindow;
              return (
                <button
                  key={win}
                  type="button"
                  aria-pressed={selected}
                  onClick={() => onChangeWindow(win)}
                  className={`rounded-md px-2 py-0.5 text-[11px] font-medium transition-colors ${
                    selected
                      ? "bg-white text-zinc-900 shadow-xs dark:bg-[#1d222d] dark:text-zinc-50"
                      : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                  }`}
                >
                  {WINDOW_LABELS[win]}
                </button>
              );
            })}
          </div>

          {/* Sort Segmented Control */}
          <div
            role="group"
            aria-label="排序方式"
            className="inline-flex items-center rounded-lg border border-zinc-200/90 bg-zinc-100/70 p-0.5 dark:border-[#242936] dark:bg-[#0f1218]"
          >
            {SORT_OPTIONS.map((opt) => {
              const selected = opt.value === sort;
              return (
                <button
                  key={opt.value}
                  type="button"
                  aria-pressed={selected}
                  onClick={() => onChangeSort(opt.value)}
                  className={`rounded-md px-2 py-0.5 text-[11px] font-medium transition-colors ${
                    selected
                      ? "bg-white text-zinc-900 shadow-xs dark:bg-[#1d222d] dark:text-zinc-50"
                      : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                  }`}
                >
                  {opt.label}
                </button>
              );
            })}
          </div>
        </div>
      </div>

      {/* Local Proxy Relay Hint Banner */}
      {relayName && (
        <div
          role="note"
          className="flex flex-wrap items-center justify-between gap-2 border-b border-amber-500/25 bg-amber-50/75 px-4 py-2 text-[11px] text-amber-900 dark:border-amber-500/20 dark:bg-amber-950/25 dark:text-amber-200"
        >
          <div className="flex min-w-0 flex-1 items-center gap-2">
            <AlertTriangle className="h-3.5 w-3.5 shrink-0 text-amber-600 dark:text-amber-400" />
            <span className="leading-relaxed">
              检测到请求经本机代理内核{" "}
              <code className="rounded bg-amber-500/15 px-1 py-0.5 font-mono text-[10px]">
                {relayName}
              </code>{" "}
              中转，无法识别原始终端标题。建议设置环境变量{" "}
              <code className="rounded bg-amber-500/15 px-1 py-0.5 font-mono text-[10px]">
                NO_PROXY=127.0.0.1,localhost,::1
              </code>{" "}
              并重启终端直连 Firefly。
            </span>
          </div>
          <button
            type="button"
            onClick={() => void handleCopyNoProxy()}
            className="inline-flex shrink-0 items-center gap-1 rounded-md border border-amber-500/35 bg-white/80 px-2 py-0.5 font-mono text-[10px] font-medium text-amber-800 transition-colors hover:bg-amber-100/80 dark:border-amber-500/30 dark:bg-amber-950/50 dark:text-amber-200 dark:hover:bg-amber-900/50"
          >
            {copiedNoProxy ? (
              <>
                <Check className="h-3 w-3 text-emerald-600 dark:text-emerald-400" />
                已复制
              </>
            ) : (
              <>
                <Copy className="h-3 w-3" />
                复制 NO_PROXY
              </>
            )}
          </button>
        </div>
      )}

      {/* Body */}
      {loading && tasks.length === 0 ? (
        <div className="flex items-center justify-center gap-2 px-4 py-6 text-xs text-zinc-500 dark:text-zinc-400">
          <Loader2 className="h-3.5 w-3.5 animate-spin text-amber-500" />
          正在统计终端任务耗时...
        </div>
      ) : tasks.length === 0 ? (
        <div className="px-4 py-5 text-center text-xs text-zinc-500 dark:text-zinc-400">
          当前时间窗口内暂无终端任务记录
        </div>
      ) : (
        <div className="divide-y divide-zinc-100 dark:divide-[#1f2430]">
          {rows.map(({ task, effectiveSpanMs, effectiveModelMs }) => {
            const isProxyRelay =
              isLocalProxyRelayClient(task.client_app) ||
              isLocalProxyRelayClient(task.client_title);
            const cwdLeaf = shortCwdName(task.client_cwd);
            const secondaryParts = [task.client_app, cwdLeaf].filter(Boolean);
            const secondaryLine = secondaryParts.join(" · ");
            const secondaryTooltip = [
              task.client_app,
              task.client_cwd,
              task.client_pid != null ? `PID ${task.client_pid}` : null,
            ]
              .filter(Boolean)
              .join(" · ");

            const primaryMs =
              sort === "model_desc" ? effectiveModelMs : effectiveSpanMs;
            const barPercent =
              primaryMs > 0
                ? Math.max(4, Math.min(100, Math.round((primaryMs / maxPrimaryMs) * 100)))
                : 0;
            const barColorClass =
              primaryMs >= 120_000
                ? "bg-rose-500/75 dark:bg-rose-400/75"
                : primaryMs >= 30_000 || task.is_retrying
                  ? "bg-amber-500/75 dark:bg-amber-400/75"
                  : task.is_active
                    ? "bg-emerald-500/75 dark:bg-emerald-400/75"
                    : "bg-zinc-300 dark:bg-zinc-600";

            return (
              <button
                key={task.task_id}
                type="button"
                onClick={() => onSelectTask(task)}
                className={`group flex w-full flex-col gap-1.5 text-left transition-colors hover:bg-zinc-50/90 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-amber-500/40 dark:hover:bg-[#181c25] ${
                  compact ? "px-3.5 py-2" : "px-4 py-2.5"
                }`}
              >
                <div className="flex w-full items-start justify-between gap-3">
                  {/* Left: Status dot + Title + App/Cwd */}
                  <div className="flex min-w-0 flex-1 items-start gap-2.5">
                    <span className="relative mt-1.5 flex h-2 w-2 shrink-0">
                      {task.is_retrying ? (
                        <>
                          <span className="absolute inline-flex h-full w-full animate-ping rounded-full bg-amber-400 opacity-75" />
                          <span className="relative inline-flex h-2 w-2 rounded-full bg-amber-500" />
                        </>
                      ) : task.is_active ? (
                        <>
                          <span className="absolute inline-flex h-full w-full animate-ping rounded-full bg-emerald-400 opacity-75" />
                          <span className="relative inline-flex h-2 w-2 rounded-full bg-emerald-500" />
                        </>
                      ) : (
                        <span className="relative inline-flex h-2 w-2 rounded-full bg-zinc-300 dark:bg-zinc-600" />
                      )}
                    </span>

                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-2">
                        <span
                          className="truncate text-xs font-semibold text-zinc-900 dark:text-zinc-100"
                          title={task.client_title}
                        >
                          {task.client_title}
                        </span>
                        {isProxyRelay && (
                          <span
                            className="shrink-0 rounded border border-amber-500/30 bg-amber-500/10 px-1.5 py-0.5 text-[10px] font-medium text-amber-700 dark:text-amber-300"
                            title="请求经本机代理中转，设置 NO_PROXY=127.0.0.1,localhost,::1 可直连 Firefly 并识别真实终端"
                          >
                            代理中转
                          </span>
                        )}
                        {task.is_retrying && (
                          <span className="shrink-0 rounded bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-700 dark:text-amber-300">
                            重试中
                          </span>
                        )}
                      </div>

                      {secondaryLine && (
                        <p
                          className="mt-0.5 truncate font-mono text-[11px] text-zinc-500 dark:text-zinc-400"
                          title={secondaryTooltip || secondaryLine}
                        >
                          {secondaryLine}
                        </p>
                      )}
                    </div>
                  </div>

                  {/* Right: Metrics */}
                  <div className="flex shrink-0 items-center gap-2">
                    <div className="text-right">
                      <div className="flex items-baseline justify-end gap-1.5">
                        <span className="text-[10px] text-zinc-500 dark:text-zinc-400">
                          任务跨度
                        </span>
                        <span
                          className={`font-mono text-xs tabular-nums ${durationHighlightClass(
                            effectiveSpanMs
                          )}`}
                        >
                          {formatDurationMs(effectiveSpanMs)}
                        </span>
                      </div>

                      <div className="mt-0.5 flex flex-wrap items-center justify-end gap-1.5 font-mono text-[10px] text-zinc-500 tabular-nums dark:text-zinc-400">
                        <span>模型 {formatDurationMs(effectiveModelMs)}</span>
                        <span className="text-zinc-300 dark:text-zinc-700">·</span>
                        <span>{task.request_count} 次</span>
                        <span className="text-zinc-300 dark:text-zinc-700">·</span>
                        <span>最长 {formatDurationMs(task.max_request_duration_ms)}</span>
                        {task.retry_count > 0 && (
                          <span className="rounded bg-amber-500/15 px-1 py-0.5 font-sans text-[10px] font-medium text-amber-700 dark:text-amber-300">
                            重试 {task.retry_count}
                          </span>
                        )}
                        {task.error_count > 0 && (
                          <span className="rounded bg-rose-500/15 px-1 py-0.5 font-sans text-[10px] font-medium text-rose-700 dark:text-rose-300">
                            错误 {task.error_count}
                          </span>
                        )}
                      </div>
                    </div>

                    <ChevronRight className="h-3.5 w-3.5 shrink-0 text-zinc-300 transition-transform group-hover:translate-x-0.5 group-hover:text-zinc-500 dark:text-zinc-600 dark:group-hover:text-zinc-400" />
                  </div>
                </div>

                {/* Subtle Relative Duration Bar */}
                <div className="h-1 w-full overflow-hidden rounded-full bg-zinc-100 dark:bg-[#1c202a]">
                  <div
                    className={`h-full rounded-full transition-all duration-300 ${barColorClass}`}
                    style={{ width: `${barPercent}%` }}
                  />
                </div>
              </button>
            );
          })}
        </div>
      )}
    </section>
  );
}
