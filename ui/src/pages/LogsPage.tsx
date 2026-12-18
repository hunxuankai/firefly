import { useCallback, useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  Clock,
  Filter,
  Loader2,
  Play,
  PlugZap,
  RefreshCw,
  RotateCcw,
  Terminal,
  X,
} from "lucide-react";
import type { FireflyApiClient } from "../api/client";
import { TerminalTaskBoard } from "../components/TerminalTaskBoard";
import type { NotifyFn } from "../components/Toast";
import type {
  LogsTerminalDrilldown,
  ReplayResponse,
  RequestLogRow,
  RequestTrace,
  SitePublicView,
  TerminalTaskSort,
  TerminalTaskSummary,
  TerminalTaskWindow,
} from "../types";
import {
  durationHighlightClass,
  formatDateTime,
  formatDurationMs,
  formatTimeShort,
  protocolBadgeClass,
  protocolLabel,
  rateLimitLabel,
  statusColorClass,
} from "../utils/format";

export interface LogsPageProps {
  api: FireflyApiClient;
  sites: SitePublicView[];
  onNotify: NotifyFn;
  terminalDrilldown?: LogsTerminalDrilldown | null;
  onClearTerminalDrilldown?: () => void;
}

export function LogsPage({
  api,
  sites,
  onNotify,
  terminalDrilldown = null,
  onClearTerminalDrilldown,
}: LogsPageProps) {
  const [viewMode, setViewMode] = useState<"requests" | "tasks">("requests");
  const [logs, setLogs] = useState<RequestLogRow[]>([]);
  const [loading, setLoading] = useState(true);

  // Filters & sorting
  const [siteFilter, setSiteFilter] = useState("");
  const [protocolFilter, setProtocolFilter] = useState("");
  const [statusFilter, setStatusFilter] = useState("");
  const [retriedOnly, setRetriedOnly] = useState(false);
  const [sessionFilter, setSessionFilter] = useState("");
  const [clientFilter, setClientFilter] = useState("");
  const [sortOrder, setSortOrder] = useState<"created_desc" | "duration_desc">(
    "created_desc"
  );
  const [activeDrilldown, setActiveDrilldown] =
    useState<LogsTerminalDrilldown | null>(terminalDrilldown ?? null);

  // Terminal task summary view state
  const [summaryTasks, setSummaryTasks] = useState<TerminalTaskSummary[]>([]);
  const [summaryActiveTerminals, setSummaryActiveTerminals] = useState(0);
  const [summaryLoading, setSummaryLoading] = useState(false);
  const [summaryWindow, setSummaryWindow] = useState<TerminalTaskWindow>("today");
  const [summarySort, setSummarySort] = useState<TerminalTaskSort>("span_desc");

  // Trace drawer
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [trace, setTrace] = useState<RequestTrace | null>(null);
  const [traceLoading, setTraceLoading] = useState(false);

  // Replay
  const [replaying, setReplaying] = useState(false);
  const [replayDryRun, setReplayDryRun] = useState(true);
  const [replayResult, setReplayResult] = useState<ReplayResponse | null>(null);

  // Monotonic request counters to discard stale out-of-order responses
  const logsRequestSeqRef = useRef(0);
  const traceRequestSeqRef = useRef(0);
  const tasksRequestSeqRef = useRef(0);

  useEffect(() => {
    return () => {
      logsRequestSeqRef.current += 1;
      traceRequestSeqRef.current += 1;
      tasksRequestSeqRef.current += 1;
    };
  }, []);

  useEffect(() => {
    setActiveDrilldown(terminalDrilldown ?? null);
    if (terminalDrilldown) {
      setViewMode("requests");
    }
  }, [terminalDrilldown]);

  const fetchLogs = useCallback(async () => {
    const reqSeq = ++logsRequestSeqRef.current;
    setLoading(true);
    try {
      const parsedStatus =
        statusFilter.trim() !== "" && /^\d+$/.test(statusFilter.trim())
          ? Number.parseInt(statusFilter.trim(), 10)
          : undefined;
      const items = await api.queryLogs({
        site: siteFilter || undefined,
        protocol: protocolFilter || undefined,
        status: parsedStatus,
        retried_only: retriedOnly || undefined,
        session: sessionFilter.trim() || undefined,
        terminal_key: activeDrilldown?.terminalKey,
        since: activeDrilldown?.since,
        until: activeDrilldown?.until,
        client: clientFilter.trim() || undefined,
        sort: sortOrder,
        limit: 150,
      });
      if (reqSeq !== logsRequestSeqRef.current) return;
      setLogs(items);
    } catch (err: unknown) {
      if (reqSeq !== logsRequestSeqRef.current) return;
      onNotify(
        `加载请求日志失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      if (reqSeq === logsRequestSeqRef.current) {
        setLoading(false);
      }
    }
  }, [
    api,
    siteFilter,
    protocolFilter,
    statusFilter,
    retriedOnly,
    sessionFilter,
    activeDrilldown,
    clientFilter,
    sortOrder,
    onNotify,
  ]);

  const fetchSummaryTasks = useCallback(async () => {
    const reqSeq = ++tasksRequestSeqRef.current;
    setSummaryLoading(true);
    try {
      const res = await api.getTerminalTasks({
        window: summaryWindow,
        sort: summarySort,
        limit: 100,
      });
      if (reqSeq !== tasksRequestSeqRef.current) return;
      setSummaryTasks(res.items);
      setSummaryActiveTerminals(res.activeTerminals);
    } catch (err: unknown) {
      if (reqSeq !== tasksRequestSeqRef.current) return;
      onNotify(
        `加载终端任务汇总失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      if (reqSeq === tasksRequestSeqRef.current) {
        setSummaryLoading(false);
      }
    }
  }, [api, summaryWindow, summarySort, onNotify]);

  useEffect(() => {
    if (viewMode !== "requests") return;
    const timer = window.setTimeout(() => {
      void fetchLogs();
    }, 150);
    return () => {
      window.clearTimeout(timer);
    };
  }, [fetchLogs, viewMode]);

  useEffect(() => {
    if (viewMode !== "tasks") return;
    void fetchSummaryTasks();
  }, [viewMode, fetchSummaryTasks]);

  const openTrace = async (reqId: string) => {
    const reqSeq = ++traceRequestSeqRef.current;
    setSelectedId(reqId);
    setTrace(null);
    setReplayResult(null);
    setTraceLoading(true);
    try {
      const data = await api.getLogTrace(reqId);
      if (reqSeq !== traceRequestSeqRef.current) return;
      setTrace(data);
    } catch (err: unknown) {
      if (reqSeq !== traceRequestSeqRef.current) return;
      onNotify(
        `加载请求轨迹失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
      setSelectedId(null);
    } finally {
      if (reqSeq === traceRequestSeqRef.current) {
        setTraceLoading(false);
      }
    }
  };

  const handleReplay = async () => {
    if (!trace) return;
    setReplaying(true);
    setReplayResult(null);
    try {
      const res = await api.replayRequest(trace.request.id, {
        dryRun: replayDryRun,
      });
      setReplayResult(res);
      onNotify(
        replayDryRun ? "已完成插件管线 Dry-Run 回放" : "已完成实机上游回放",
        "success"
      );
    } catch (err: unknown) {
      onNotify(
        `回放请求失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setReplaying(false);
    }
  };

  const parsedDiagnostics = (() => {
    if (!trace?.request.diagnostics_json) return null;
    try {
      return JSON.parse(trace.request.diagnostics_json) as Record<string, unknown>;
    } catch {
      return { raw: trace.request.diagnostics_json };
    }
  })();

  return (
    <div className="mx-auto max-w-6xl space-y-4">
      {/* Page Header */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-base font-semibold tracking-tight text-zinc-900 dark:text-zinc-50">
            请求日志与全链路追踪
          </h1>
          <p className="mt-0.5 text-xs text-zinc-500 dark:text-zinc-400">
            点击任意请求查看每次上游尝试详情、连接复用、最后 SSE 事件、插件耗时并支持一键回放
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <div
            role="group"
            aria-label="日志视图切换"
            className="inline-flex items-center rounded-lg border border-zinc-200/90 bg-zinc-100/70 p-0.5 dark:border-[#242936] dark:bg-[#0f1218]"
          >
            <button
              type="button"
              aria-pressed={viewMode === "requests"}
              onClick={() => setViewMode("requests")}
              className={`rounded-md px-2.5 py-1 text-xs font-medium transition-colors ${
                viewMode === "requests"
                  ? "bg-white text-zinc-900 shadow-xs dark:bg-[#1d222d] dark:text-zinc-50"
                  : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
              }`}
            >
              请求明细
            </button>
            <button
              type="button"
              aria-pressed={viewMode === "tasks"}
              onClick={() => setViewMode("tasks")}
              className={`rounded-md px-2.5 py-1 text-xs font-medium transition-colors ${
                viewMode === "tasks"
                  ? "bg-white text-zinc-900 shadow-xs dark:bg-[#1d222d] dark:text-zinc-50"
                  : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
              }`}
            >
              终端任务汇总
            </button>
          </div>

          <button
            type="button"
            disabled={viewMode === "tasks" ? summaryLoading : loading}
            onClick={() =>
              void (viewMode === "tasks" ? fetchSummaryTasks() : fetchLogs())
            }
            className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-3 text-xs font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 disabled:opacity-50 dark:border-[#242936] dark:bg-[#13161c] dark:text-zinc-200 dark:hover:text-amber-300"
          >
            <RefreshCw
              className={`h-3.5 w-3.5 ${
                (viewMode === "tasks" ? summaryLoading : loading)
                  ? "animate-spin"
                  : ""
              }`}
            />
            {viewMode === "tasks" ? "刷新汇总" : "刷新日志"}
          </button>
        </div>
      </div>

      {viewMode === "tasks" ? (
        <TerminalTaskBoard
          tasks={summaryTasks}
          activeTerminals={summaryActiveTerminals}
          loading={summaryLoading}
          window={summaryWindow}
          allowedWindows={["today", "24h", "7d"]}
          sort={summarySort}
          onChangeWindow={setSummaryWindow}
          onChangeSort={setSummarySort}
          onSelectTask={(task) => {
            setActiveDrilldown({
              terminalKey: task.terminal_key,
              label: task.client_title,
              since: task.started_at,
              until: task.is_active ? undefined : task.last_active_at,
            });
            setViewMode("requests");
          }}
        />
      ) : (
        <>
          {/* Filter Bar */}
          <div className="flex flex-wrap items-center gap-2 rounded-xl border border-zinc-200/90 bg-white p-3 dark:border-[#242936] dark:bg-[#13161c]">
            <Filter className="h-3.5 w-3.5 text-zinc-400" />

            {activeDrilldown && (
              <span className="inline-flex h-7 max-w-full items-center gap-1.5 rounded-md border border-sky-500/35 bg-sky-500/10 px-2 text-xs font-medium text-sky-700 dark:border-sky-400/30 dark:bg-sky-500/15 dark:text-sky-300">
                <Terminal className="h-3 w-3 shrink-0" />
                <span className="truncate">终端: {activeDrilldown.label}</span>
                <button
                  type="button"
                  aria-label="清除终端筛选"
                  onClick={() => {
                    setActiveDrilldown(null);
                    onClearTerminalDrilldown?.();
                  }}
                  className="ml-0.5 rounded p-0.5 text-sky-600 hover:bg-sky-500/20 hover:text-sky-900 dark:text-sky-300 dark:hover:text-sky-100"
                >
                  <X className="h-3 w-3" />
                </button>
              </span>
            )}

            <select
              value={siteFilter}
              onChange={(e) => setSiteFilter(e.target.value)}
              aria-label="按站点筛选"
              className="h-7 rounded-md border border-zinc-200 bg-zinc-50 px-2 text-xs text-zinc-800 focus:border-amber-500 focus:outline-none dark:border-zinc-700/80 dark:bg-[#0e1117] dark:text-zinc-200"
            >
              <option value="">全部站点</option>
              {sites.map((s) => (
                <option key={s.id} value={s.id}>
                  {s.name} ({s.id})
                </option>
              ))}
            </select>

            <select
              value={protocolFilter}
              onChange={(e) => setProtocolFilter(e.target.value)}
              aria-label="按协议筛选"
              className="h-7 rounded-md border border-zinc-200 bg-zinc-50 px-2 text-xs text-zinc-800 focus:border-amber-500 focus:outline-none dark:border-zinc-700/80 dark:bg-[#0e1117] dark:text-zinc-200"
            >
              <option value="">全部协议</option>
              <option value="anthropic">Anthropic</option>
              <option value="openai">OpenAI</option>
              <option value="gemini">Gemini</option>
            </select>

            <input
              type="text"
              value={statusFilter}
              onChange={(e) => setStatusFilter(e.target.value)}
              placeholder="状态码 (如 429)"
              aria-label="按 HTTP 状态码筛选"
              className="h-7 w-28 rounded-md border border-zinc-200 bg-zinc-50 px-2 font-mono text-xs text-zinc-800 placeholder:font-sans placeholder:text-zinc-400 focus:border-amber-500 focus:outline-none dark:border-zinc-700/80 dark:bg-[#0e1117] dark:text-zinc-200"
            />

            <input
              type="text"
              value={sessionFilter}
              onChange={(e) => setSessionFilter(e.target.value)}
              placeholder="Session ID 精确匹配"
              aria-label="按会话 ID 筛选"
              className="h-7 min-w-[140px] flex-1 rounded-md border border-zinc-200 bg-zinc-50 px-2 font-mono text-xs text-zinc-800 placeholder:font-sans placeholder:text-zinc-400 focus:border-amber-500 focus:outline-none dark:border-zinc-700/80 dark:bg-[#0e1117] dark:text-zinc-200"
            />

            <input
              type="text"
              value={clientFilter}
              onChange={(e) => setClientFilter(e.target.value)}
              placeholder="终端标题 / 宿主 / 目录"
              aria-label="按终端关键词筛选"
              className="h-7 min-w-[160px] flex-1 rounded-md border border-zinc-200 bg-zinc-50 px-2 text-xs text-zinc-800 placeholder:text-zinc-400 focus:border-amber-500 focus:outline-none dark:border-zinc-700/80 dark:bg-[#0e1117] dark:text-zinc-200"
            />

            <label className="inline-flex cursor-pointer items-center gap-1.5 rounded-md border border-zinc-200 bg-zinc-50 px-2.5 py-1 text-xs text-zinc-700 select-none dark:border-zinc-700/80 dark:bg-[#0e1117] dark:text-zinc-300">
              <input
                type="checkbox"
                checked={retriedOnly}
                onChange={(e) => setRetriedOnly(e.target.checked)}
                className="rounded border-zinc-300 text-amber-500 focus:ring-amber-500"
              />
              仅看重试
            </label>

            <div
              role="group"
              aria-label="日志排序"
              className="inline-flex items-center rounded-lg border border-zinc-200/90 bg-zinc-100/70 p-0.5 dark:border-[#242936] dark:bg-[#0f1218]"
            >
              <button
                type="button"
                aria-pressed={sortOrder === "created_desc"}
                onClick={() => setSortOrder("created_desc")}
                className={`rounded-md px-2 py-0.5 text-[11px] font-medium transition-colors ${
                  sortOrder === "created_desc"
                    ? "bg-white text-zinc-900 shadow-xs dark:bg-[#1d222d] dark:text-zinc-50"
                    : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                }`}
              >
                最新优先
              </button>
              <button
                type="button"
                aria-pressed={sortOrder === "duration_desc"}
                onClick={() => setSortOrder("duration_desc")}
                className={`rounded-md px-2 py-0.5 text-[11px] font-medium transition-colors ${
                  sortOrder === "duration_desc"
                    ? "bg-white text-zinc-900 shadow-xs dark:bg-[#1d222d] dark:text-zinc-50"
                    : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                }`}
              >
                耗时最长
              </button>
            </div>
          </div>

          {/* High-Density Monospace Table */}
          <div className="overflow-hidden rounded-xl border border-zinc-200/90 bg-white dark:border-[#242936] dark:bg-[#13161c]">
            <div className="overflow-x-auto">
              <table className="w-full border-collapse text-left text-xs">
                <thead>
                  <tr className="border-b border-zinc-200/80 bg-zinc-50/80 text-[11px] font-medium text-zinc-500 dark:border-[#1f2430] dark:bg-[#0f1218] dark:text-zinc-400">
                    <th className="px-3 py-2">时间</th>
                    <th className="px-3 py-2">站点</th>
                    <th className="px-3 py-2">协议</th>
                    <th className="px-3 py-2">请求路径 / 终端</th>
                    <th className="px-3 py-2 text-right">状态</th>
                    <th className="px-3 py-2 text-right">重试</th>
                    <th className="px-3 py-2 text-right">耗时</th>
                    <th className="px-3 py-2">诊断标记</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-zinc-200/70 dark:divide-[#1e232f]">
                  {loading && logs.length === 0 ? (
                    <tr>
                      <td colSpan={8} className="py-10 text-center text-zinc-500">
                        <Loader2 className="mr-2 inline h-4 w-4 animate-spin text-amber-500" />
                        正在查询 SQLite 日志...
                      </td>
                    </tr>
                  ) : logs.length === 0 ? (
                    <tr>
                      <td colSpan={8} className="py-10 text-center text-zinc-500 dark:text-zinc-400">
                        暂无符合条件的请求记录
                      </td>
                    </tr>
                  ) : (
                    logs.map((row) => {
                      const displayTitle = row.client_title || row.session_title;
                      const terminalTooltip = [
                        displayTitle,
                        row.client_app,
                        row.client_cwd,
                        row.client_pid != null ? `PID ${row.client_pid}` : null,
                      ]
                        .filter(Boolean)
                        .join(" · ");

                      return (
                        <tr
                          key={row.id}
                          onClick={() => void openTrace(row.id)}
                          className={`cursor-pointer transition-colors hover:bg-amber-500/[0.06] ${
                            selectedId === row.id ? "bg-amber-500/[0.1]" : ""
                          }`}
                        >
                          <td className="whitespace-nowrap px-3 py-2 font-mono text-[11px] text-zinc-500 tabular-nums dark:text-zinc-400">
                            {formatTimeShort(row.created_at)}
                          </td>
                          <td className="whitespace-nowrap px-3 py-2 font-mono text-[11px] font-medium text-zinc-800 dark:text-zinc-200">
                            {row.site_id}
                          </td>
                          <td className="whitespace-nowrap px-3 py-2">
                            <span
                              className={`rounded border px-1.5 py-0.5 font-mono text-[10px] ${protocolBadgeClass(
                                row.protocol
                              )}`}
                            >
                              {protocolLabel(row.protocol)}
                            </span>
                          </td>
                          <td className="max-w-[280px] px-3 py-2">
                            <div className="truncate font-mono text-[11px] text-zinc-800 dark:text-zinc-100">
                              <span className="mr-1.5 font-semibold text-zinc-400">
                                {row.method}
                              </span>
                              {row.path}
                            </div>
                            {displayTitle && (
                              <div
                                className="mt-0.5 flex items-center gap-1.5 text-[10px] text-zinc-500 dark:text-zinc-400"
                                title={terminalTooltip || displayTitle}
                              >
                                <Terminal className="h-3 w-3 shrink-0 text-zinc-400" />
                                <span className="truncate">{displayTitle}</span>
                                {row.client_app && (
                                  <span className="shrink-0 rounded bg-zinc-100 px-1 py-0.2 font-mono text-[9px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                                    {row.client_app}
                                  </span>
                                )}
                              </div>
                            )}
                          </td>
                          <td
                            className={`whitespace-nowrap px-3 py-2 text-right font-mono text-[11px] font-semibold tabular-nums ${statusColorClass(
                              row.status
                            )}`}
                          >
                            {row.status ?? "ERR"}
                          </td>
                          <td className="whitespace-nowrap px-3 py-2 text-right font-mono text-[11px] tabular-nums">
                            {row.retries > 0 ? (
                              <span className="rounded bg-amber-500/15 px-1.5 py-0.5 font-semibold text-amber-700 dark:text-amber-300">
                                {row.retries} / {row.attempts}
                              </span>
                            ) : (
                              <span className="text-zinc-400">0</span>
                            )}
                          </td>
                          <td
                            className={`whitespace-nowrap px-3 py-2 text-right font-mono text-[11px] tabular-nums ${durationHighlightClass(
                              row.duration_ms
                            )}`}
                          >
                            {formatDurationMs(row.duration_ms)}
                          </td>
                          <td className="whitespace-nowrap px-3 py-2 text-[11px]">
                            {row.rate_limit_kind ? (
                              <span className="rounded bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-700 dark:text-amber-300">
                                {rateLimitLabel(row.rate_limit_kind)}
                              </span>
                            ) : row.error_code ? (
                              <span className="rounded bg-rose-500/15 px-1.5 py-0.5 font-mono text-[10px] text-rose-700 dark:text-rose-300">
                                {row.error_code}
                              </span>
                            ) : (
                              <span className="text-zinc-400">-</span>
                            )}
                          </td>
                        </tr>
                      );
                    })
                  )}
                </tbody>
              </table>
            </div>
          </div>
        </>
      )}

      {/* Trace Timeline Drawer */}
      {selectedId && (
        <div
          className="fixed inset-0 z-40 flex justify-end bg-black/45 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label="请求全链路追踪"
        >
          <div className="flex h-full w-full max-w-2xl flex-col border-l border-zinc-200 bg-white shadow-2xl dark:border-[#242936] dark:bg-[#12151c]">
            {/* Header */}
            <div className="flex items-center justify-between border-b border-zinc-200 px-5 py-3.5 dark:border-[#242936]">
              <div className="min-w-0 flex-1">
                <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-50">
                  请求追踪详情
                </h2>
                <p className="truncate font-mono text-[11px] text-zinc-500 dark:text-zinc-400">
                  {selectedId}
                </p>
              </div>
              <button
                type="button"
                onClick={() => {
                  traceRequestSeqRef.current += 1;
                  setSelectedId(null);
                  setTrace(null);
                  setTraceLoading(false);
                  setReplayResult(null);
                }}
                className="rounded-md p-1 text-zinc-400 hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            {/* Body */}
            <div className="flex-1 space-y-5 overflow-y-auto px-5 py-4">
              {traceLoading || !trace ? (
                <div className="flex items-center justify-center py-12 text-xs text-zinc-500">
                  <Loader2 className="mr-2 h-4 w-4 animate-spin text-amber-500" />
                  正在加载全链路轨迹...
                </div>
              ) : (
                <>
                  {/* Summary & Diagnostics */}
                  <div className="space-y-2.5 rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3.5 dark:border-[#242936] dark:bg-[#0f1218]">
                    <div className="flex flex-wrap items-center gap-2">
                      <span
                        className={`font-mono text-sm font-bold tabular-nums ${statusColorClass(
                          trace.request.status
                        )}`}
                      >
                        HTTP {trace.request.status ?? "ERR"}
                      </span>
                      <span
                        className={`rounded border px-1.5 py-0.5 font-mono text-[10px] ${protocolBadgeClass(
                          trace.request.protocol
                        )}`}
                      >
                        {protocolLabel(trace.request.protocol)}
                      </span>
                      <span className="font-mono text-xs font-medium text-zinc-800 dark:text-zinc-100">
                        {trace.request.method} {trace.request.path}
                      </span>
                    </div>

                    <div className="grid grid-cols-2 gap-2 text-[11px] sm:grid-cols-3">
                      <div>
                        <span className="text-zinc-400">站点：</span>
                        <span className="font-mono text-zinc-800 dark:text-zinc-200">
                          {trace.request.site_id}
                        </span>
                      </div>
                      <div>
                        <span className="text-zinc-400">耗时：</span>
                        <span className="font-mono tabular-nums text-zinc-800 dark:text-zinc-200">
                          {formatDurationMs(trace.request.duration_ms)}
                        </span>
                      </div>
                      <div>
                        <span className="text-zinc-400">尝试/重试：</span>
                        <span className="font-mono tabular-nums text-zinc-800 dark:text-zinc-200">
                          {trace.request.attempts} 次 / {trace.request.retries} 次重试
                        </span>
                      </div>
                      <div>
                        <span className="text-zinc-400">时间：</span>
                        <span className="font-mono text-zinc-700 dark:text-zinc-300">
                          {formatDateTime(trace.request.created_at)}
                        </span>
                      </div>
                      {trace.request.rate_limit_kind && (
                        <div>
                          <span className="text-zinc-400">限流类型：</span>
                          <span className="text-amber-600 dark:text-amber-300">
                            {rateLimitLabel(trace.request.rate_limit_kind)}
                          </span>
                        </div>
                      )}
                      {trace.request.error_code && (
                        <div>
                          <span className="text-zinc-400">错误码：</span>
                          <span className="font-mono text-rose-600 dark:text-rose-400">
                            {trace.request.error_code}
                          </span>
                        </div>
                      )}
                    </div>

                    {(trace.request.client_title ||
                      trace.request.client_app ||
                      trace.request.client_cwd ||
                      trace.request.client_pid != null ||
                      trace.request.terminal_key) && (
                      <div className="space-y-1.5 rounded-md border border-zinc-200/80 bg-white px-3 py-2 text-[11px] dark:border-zinc-800 dark:bg-[#141821]">
                        <div className="flex items-center gap-1.5 font-semibold text-zinc-800 dark:text-zinc-100">
                          <Terminal className="h-3.5 w-3.5 shrink-0 text-amber-500" />
                          <span>来源终端</span>
                        </div>
                        {trace.request.client_title && (
                          <p className="font-medium text-zinc-800 dark:text-zinc-200">
                            <span className="font-normal text-zinc-400">终端标题：</span>
                            {trace.request.client_title}
                          </p>
                        )}
                        {(trace.request.client_app ||
                          trace.request.client_pid != null) && (
                          <div className="flex flex-wrap items-center gap-3 text-zinc-700 dark:text-zinc-300">
                            {trace.request.client_app && (
                              <span>
                                <span className="text-zinc-400">宿主应用：</span>
                                {trace.request.client_app}
                              </span>
                            )}
                            {trace.request.client_pid != null && (
                              <span className="font-mono">
                                PID: {trace.request.client_pid}
                              </span>
                            )}
                          </div>
                        )}
                        {trace.request.client_cwd && (
                          <p className="break-all font-mono text-[11px] text-zinc-700 select-all dark:text-zinc-300">
                            <span className="font-sans text-zinc-400 select-none">
                              工作目录：
                            </span>
                            {trace.request.client_cwd}
                          </p>
                        )}
                        {trace.request.terminal_key && (
                          <p className="break-all font-mono text-[10px] text-zinc-400 dark:text-zinc-500">
                            Terminal Key: {trace.request.terminal_key}
                          </p>
                        )}
                      </div>
                    )}

                    {(trace.request.session_title || trace.request.session_id) && (
                      <div className="rounded-md border border-zinc-200/80 bg-white px-2.5 py-1.5 text-[11px] dark:border-zinc-800 dark:bg-[#141821]">
                        {trace.request.session_title && (
                          <p className="font-medium text-zinc-800 dark:text-zinc-200">
                            会话标题：{trace.request.session_title}
                          </p>
                        )}
                        {trace.request.session_id && (
                          <p className="font-mono text-[10px] text-zinc-500">
                            Session ID: {trace.request.session_id}
                          </p>
                        )}
                      </div>
                    )}

                    {parsedDiagnostics && (
                      <div className="space-y-1">
                        <span className="text-[11px] font-medium text-zinc-500 dark:text-zinc-400">
                          诊断元数据 (diagnostics_json)
                        </span>
                        <pre className="max-h-36 overflow-auto rounded-md border border-zinc-200 bg-white p-2 font-mono text-[11px] text-zinc-700 dark:border-zinc-800 dark:bg-[#0b0e13] dark:text-zinc-300">
                          {JSON.stringify(parsedDiagnostics, null, 2)}
                        </pre>
                      </div>
                    )}
                  </div>

                  {/* Upstream Attempts Timeline */}
                  <section className="space-y-2">
                    <h3 className="flex items-center gap-1.5 text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                      <RotateCcw className="h-3.5 w-3.5 text-amber-500" />
                      上游尝试时间线 ({trace.attempts.length})
                    </h3>

                    {trace.attempts.length === 0 ? (
                      <p className="rounded-lg border border-dashed border-zinc-200 px-3 py-3 text-xs text-zinc-500 dark:border-zinc-800">
                        无上游尝试记录（可能由插件直接短路响应）
                      </p>
                    ) : (
                      <div className="space-y-2">
                        {trace.attempts.map((att) => (
                          <div
                            key={`${att.attempt}-${att.id ?? 0}`}
                            className="rounded-lg border border-zinc-200/80 bg-white p-3 dark:border-[#242936] dark:bg-[#0f1218]"
                          >
                            <div className="flex flex-wrap items-center justify-between gap-2">
                              <div className="flex items-center gap-2">
                                <span className="rounded bg-zinc-200/80 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-zinc-700 dark:bg-zinc-800 dark:text-zinc-200">
                                  Attempt #{att.attempt}
                                </span>
                                <span
                                  className={`font-mono text-xs font-semibold tabular-nums ${statusColorClass(
                                    att.upstream_status
                                  )}`}
                                >
                                  {att.upstream_status
                                    ? `HTTP ${att.upstream_status}`
                                    : att.error_code || "无响应"}
                                </span>
                                {att.connection_phase && (
                                  <span className="rounded bg-zinc-100 px-1.5 py-0.5 font-mono text-[10px] text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-300">
                                    phase: {att.connection_phase}
                                  </span>
                                )}
                                {att.reused_socket !== null && (
                                  <span className="inline-flex items-center gap-1 rounded bg-sky-500/10 px-1.5 py-0.5 text-[10px] text-sky-700 dark:text-sky-300">
                                    <PlugZap className="h-2.5 w-2.5" />
                                    {att.reused_socket ? "复用连接" : "新建连接"}
                                  </span>
                                )}
                              </div>

                              <span className="inline-flex items-center gap-1 font-mono text-[11px] text-zinc-500 tabular-nums">
                                <Clock className="h-3 w-3" />
                                {formatDurationMs(att.duration_ms)}
                              </span>
                            </div>

                            <div className="mt-2 space-y-1 text-[11px] text-zinc-600 dark:text-zinc-300">
                              {att.last_upstream_event && (
                                <p className="font-mono text-[11px]">
                                  <span className="text-zinc-400">最后 SSE 事件：</span>
                                  {att.last_upstream_event}
                                  {att.last_upstream_event_age_ms !== null && (
                                    <span className="ml-1.5 text-zinc-400">
                                      (距今 {formatDurationMs(att.last_upstream_event_age_ms)})
                                    </span>
                                  )}
                                </p>
                              )}
                              {att.retry_reason && (
                                <p className="text-amber-700 dark:text-amber-300">
                                  重试原因：{att.retry_reason}
                                  {att.retry_delay_ms !== null &&
                                    `（等待 ${formatDurationMs(att.retry_delay_ms)}）`}
                                </p>
                              )}
                              {att.stop_reason && (
                                <p className="text-rose-600 dark:text-rose-400">
                                  停止原因：{att.stop_reason}
                                </p>
                              )}
                            </div>
                          </div>
                        ))}
                      </div>
                    )}
                  </section>

                  {/* Plugin Hook Executions */}
                  <section className="space-y-2">
                    <h3 className="flex items-center gap-1.5 text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                      <Terminal className="h-3.5 w-3.5 text-amber-500" />
                      插件 Hook 执行记录 ({trace.plugin_executions.length})
                    </h3>

                    {trace.plugin_executions.length === 0 ? (
                      <p className="rounded-lg border border-dashed border-zinc-200 px-3 py-3 text-xs text-zinc-500 dark:border-zinc-800">
                        本次请求未触发插件执行
                      </p>
                    ) : (
                      <div className="divide-y divide-zinc-200/70 overflow-hidden rounded-lg border border-zinc-200/80 dark:divide-[#1f2430] dark:border-[#242936]">
                        {trace.plugin_executions.map((ex, i) => (
                          <div
                            key={`${ex.plugin_id}-${ex.hook}-${ex.id ?? i}`}
                            className="bg-white px-3 py-2 text-xs dark:bg-[#0f1218]"
                          >
                            <div className="flex items-center justify-between gap-2">
                              <div className="flex flex-wrap items-center gap-2 font-mono text-[11px]">
                                <span className="font-semibold text-zinc-900 dark:text-zinc-100">
                                  {ex.plugin_id}
                                </span>
                                <span className="rounded bg-amber-500/12 px-1.5 py-0.5 text-[10px] text-amber-700 dark:text-amber-300">
                                  {ex.hook}
                                </span>
                                <span className="rounded bg-zinc-100 px-1.5 py-0.5 text-[10px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                                  {ex.action}
                                </span>
                              </div>
                              <span className="font-mono text-[11px] text-zinc-500 tabular-nums">
                                {formatDurationMs(ex.duration_ms)}
                              </span>
                            </div>
                            {ex.error && (
                              <p className="mt-1 flex items-center gap-1 font-mono text-[11px] text-rose-600 dark:text-rose-400">
                                <AlertTriangle className="h-3 w-3 shrink-0" />
                                {ex.error}
                              </p>
                            )}
                          </div>
                        ))}
                      </div>
                    )}
                  </section>

                  {/* Replay Result Panel */}
                  {replayResult && (
                    <section className="space-y-2 rounded-xl border border-amber-500/35 bg-amber-500/8 p-3.5">
                      <div className="flex items-center justify-between">
                        <span className="flex items-center gap-1.5 text-xs font-semibold text-amber-800 dark:text-amber-200">
                          <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
                          回放结果 ({replayResult.replay.dryRun ? "Dry-Run" : "实机上游"})
                        </span>
                        <span className="font-mono text-[11px] text-zinc-600 dark:text-zinc-300">
                          action: {replayResult.replay.action}
                          {replayResult.replay.upstreamResponse
                            ? ` · HTTP ${replayResult.replay.upstreamResponse.status}`
                            : ""}
                        </span>
                      </div>
                      <pre className="max-h-56 overflow-auto rounded-md border border-zinc-200 bg-white p-2.5 font-mono text-[11px] text-zinc-800 dark:border-zinc-800 dark:bg-[#0b0e13] dark:text-zinc-200">
                        {JSON.stringify(replayResult.replay, null, 2)}
                      </pre>
                    </section>
                  )}
                </>
              )}
            </div>

            {/* Footer with One-Click Replay */}
            {trace && (
              <div className="flex flex-wrap items-center justify-between gap-2 border-t border-zinc-200 bg-zinc-50/80 px-5 py-3 dark:border-[#242936] dark:bg-[#0f1218]">
                <label className="inline-flex cursor-pointer items-center gap-1.5 text-xs text-zinc-600 dark:text-zinc-300">
                  <input
                    type="checkbox"
                    checked={replayDryRun}
                    onChange={(e) => setReplayDryRun(e.target.checked)}
                    className="rounded border-zinc-300 text-amber-500 focus:ring-amber-500"
                  />
                  仅测试插件管线 (Dry-Run，不发往真实上游)
                </label>

                <button
                  type="button"
                  disabled={replaying}
                  onClick={() => void handleReplay()}
                  className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-amber-500 px-3.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                >
                  {replaying ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : (
                    <Play className="h-3.5 w-3.5" />
                  )}
                  回放此请求
                </button>
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
