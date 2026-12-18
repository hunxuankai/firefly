import {
  Activity,
  Check,
  CheckCircle2,
  Copy,
  Cpu,
  HardDrive,
  RefreshCw,
  RotateCcw,
  Timer,
  TrendingUp,
} from "lucide-react";
import { useState } from "react";
import { LiveRequestBar } from "../components/LiveRequestBar";
import { TerminalTaskBoard } from "../components/TerminalTaskBoard";
import type { NotifyFn } from "../components/Toast";
import type {
  LiveRequest,
  SitePublicView,
  SystemInfo,
  SystemMetrics,
  TerminalTaskSort,
  TerminalTaskSummary,
  TerminalTaskWindow,
} from "../types";
import {
  copyToClipboard,
  formatBytesToMb,
  formatUptime,
  protocolBadgeClass,
  protocolLabel,
} from "../utils/format";

export interface LivePageProps {
  systemInfo: SystemInfo | null;
  metrics: SystemMetrics | null;
  sites: SitePublicView[];
  activeSiteId: string | null;
  proxyUrl: string;
  liveRequests: LiveRequest[];
  onRetryNow: (requestId: string) => Promise<void>;
  onCancelRequest: (requestId: string) => Promise<void>;
  onRefresh: () => Promise<void>;
  onNotify: NotifyFn;
  terminalTasks?: TerminalTaskSummary[];
  activeTerminals?: number;
  terminalTasksLoading?: boolean;
  terminalWindow?: TerminalTaskWindow;
  terminalSort?: TerminalTaskSort;
  onChangeTerminalWindow?: (w: TerminalTaskWindow) => void;
  onChangeTerminalSort?: (s: TerminalTaskSort) => void;
  onInspectTerminalTask?: (task: TerminalTaskSummary) => void;
}

export function LivePage({
  systemInfo,
  metrics,
  sites,
  activeSiteId,
  proxyUrl,
  liveRequests,
  onRetryNow,
  onCancelRequest,
  onRefresh,
  onNotify,
  terminalTasks = [],
  activeTerminals,
  terminalTasksLoading = false,
  terminalWindow = "today",
  terminalSort = "span_desc",
  onChangeTerminalWindow = () => {},
  onChangeTerminalSort = () => {},
  onInspectTerminalTask = () => {},
}: LivePageProps) {
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  const normalizedProxy = proxyUrl.replace(/\/+$/, "");
  const today = metrics?.today;
  const totalReq = today?.total_requests ?? 0;
  const successRate =
    totalReq > 0 ? (((today?.success_count ?? 0) / totalReq) * 100).toFixed(1) : "100.0";
  const retriedReq = today?.retried_requests ?? 0;
  const recoveredReq = today?.recovered_requests ?? 0;
  const totalRetries = today?.total_retries ?? 0;
  const quickjs = metrics?.quickjs;

  const activeSite = sites.find((s) => s.id === activeSiteId) ?? null;

  const handleCopy = async (key: string, text: string, label: string) => {
    const ok = await copyToClipboard(text);
    if (ok) {
      setCopiedKey(key);
      onNotify(`已复制${label}：${text}`, "success");
      setTimeout(() => {
        setCopiedKey((prev) => (prev === key ? null : prev));
      }, 1600);
    } else {
      onNotify("复制失败，请手动复制", "error");
    }
  };

  const handleManualRefresh = async () => {
    setRefreshing(true);
    try {
      await onRefresh();
    } finally {
      setRefreshing(false);
    }
  };

  return (
    <div className="mx-auto max-w-6xl space-y-5">
      {/* Page Header */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-base font-semibold tracking-tight text-zinc-900 dark:text-zinc-50">
            总览与实时状态
          </h1>
          <p className="mt-0.5 text-xs text-zinc-500 dark:text-zinc-400">
            实时监控进行中的上游请求、自动重试倒计时、今日统计与 QuickJS 引擎健康指标
          </p>
        </div>

        <button
          type="button"
          onClick={() => void handleManualRefresh()}
          disabled={refreshing}
          className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-3 text-xs font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 disabled:opacity-50 dark:border-[#242936] dark:bg-[#13161c] dark:text-zinc-200 dark:hover:text-amber-300"
        >
          <RefreshCw className={`h-3.5 w-3.5 ${refreshing ? "animate-spin" : ""}`} />
          刷新指标
        </button>
      </div>

      {/* Live In-Flight Requests */}
      <section className="space-y-2">
        <div className="flex items-center justify-between">
          <h2 className="flex items-center gap-1.5 text-xs font-semibold tracking-wide text-zinc-600 uppercase dark:text-zinc-400">
            <Activity className="h-3.5 w-3.5 text-amber-500" />
            实时请求队列
            <span className="font-mono text-[11px] font-normal text-zinc-400 tabular-nums">
              ({liveRequests.length})
            </span>
          </h2>
        </div>
        <LiveRequestBar
          requests={liveRequests}
          onRetryNow={onRetryNow}
          onCancel={onCancelRequest}
        />
      </section>

      {/* Terminal Task Duration Leaderboard */}
      <TerminalTaskBoard
        tasks={terminalTasks}
        activeTerminals={activeTerminals}
        loading={terminalTasksLoading}
        window={terminalWindow}
        sort={terminalSort}
        onChangeWindow={onChangeTerminalWindow}
        onChangeSort={onChangeTerminalSort}
        onSelectTask={onInspectTerminalTask}
      />

      {/* Today's Stats Grid */}
      <section className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        <div className="rounded-xl border border-zinc-200/90 bg-white p-3.5 dark:border-[#242936] dark:bg-[#13161c]">
          <div className="flex items-center justify-between text-xs text-zinc-500 dark:text-zinc-400">
            <span>今日请求总数</span>
            <TrendingUp className="h-3.5 w-3.5 text-zinc-400" />
          </div>
          <p className="mt-2 font-mono text-2xl font-semibold text-zinc-900 tabular-nums dark:text-zinc-50">
            {totalReq.toLocaleString()}
          </p>
          <p className="mt-1 text-[11px] text-zinc-500 dark:text-zinc-400">
            失败 <span className="font-mono tabular-nums">{today?.error_count ?? 0}</span> 次
          </p>
        </div>

        <div className="rounded-xl border border-zinc-200/90 bg-white p-3.5 dark:border-[#242936] dark:bg-[#13161c]">
          <div className="flex items-center justify-between text-xs text-zinc-500 dark:text-zinc-400">
            <span>今日成功率</span>
            <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
          </div>
          <p className="mt-2 font-mono text-2xl font-semibold text-emerald-600 tabular-nums dark:text-emerald-400">
            {successRate}%
          </p>
          <p className="mt-1 text-[11px] text-zinc-500 dark:text-zinc-400">
            成功 <span className="font-mono tabular-nums">{today?.success_count ?? 0}</span> 次
          </p>
        </div>

        <div className="rounded-xl border border-zinc-200/90 bg-white p-3.5 dark:border-[#242936] dark:bg-[#13161c]">
          <div className="flex items-center justify-between text-xs text-zinc-500 dark:text-zinc-400">
            <span>重试 / 自动挽回</span>
            <RotateCcw className="h-3.5 w-3.5 text-amber-500" />
          </div>
          <p className="mt-2 font-mono text-2xl font-semibold text-amber-600 tabular-nums dark:text-amber-400">
            {recoveredReq}
            <span className="mx-1 text-base font-normal text-zinc-400">/</span>
            <span className="text-lg text-zinc-700 dark:text-zinc-300">{retriedReq}</span>
          </p>
          <p className="mt-1 text-[11px] text-zinc-500 dark:text-zinc-400">
            {retriedReq > 0
              ? `挽回率 ${((recoveredReq / retriedReq) * 100).toFixed(0)}%`
              : "今日暂无重试请求"}
          </p>
        </div>

        <div className="rounded-xl border border-zinc-200/90 bg-white p-3.5 dark:border-[#242936] dark:bg-[#13161c]">
          <div className="flex items-center justify-between text-xs text-zinc-500 dark:text-zinc-400">
            <span>今日总重试次数</span>
            <RefreshCw className="h-3.5 w-3.5 text-amber-500" />
          </div>
          <p className="mt-2 font-mono text-2xl font-semibold text-zinc-900 tabular-nums dark:text-zinc-50">
            {totalRetries.toLocaleString()}
          </p>
          <p className="mt-1 text-[11px] text-zinc-500 dark:text-zinc-400">
            当前活跃 <span className="font-mono tabular-nums">{metrics?.activeRequests ?? 0}</span> · 重试中{" "}
            <span className="font-mono tabular-nums">{metrics?.retryingRequests ?? 0}</span>
          </p>
        </div>
      </section>

      {/* Two-Column: Quick-Copy Proxy URLs + Engine Health */}
      <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
        {/* Quick Copy Proxy URLs */}
        <section className="rounded-xl border border-zinc-200/90 bg-white p-4 lg:col-span-2 dark:border-[#242936] dark:bg-[#13161c]">
          <div className="mb-3 flex items-center justify-between">
            <div>
              <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-50">
                代理接入地址
              </h2>
              <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
                在 Claude Code / Codex / Gemini CLI 中将 Base URL 指向下方本地地址即可接入
              </p>
            </div>
          </div>

          <div className="space-y-2">
            {/* Default active site URL */}
            <div className="flex items-center justify-between gap-3 rounded-lg border border-amber-500/30 bg-amber-500/8 px-3 py-2.5 dark:border-amber-500/25 dark:bg-amber-500/10">
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2">
                  <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-50">
                    默认入口
                  </span>
                  <span className="rounded bg-amber-500/20 px-1.5 py-0.5 text-[10px] font-medium text-amber-800 dark:text-amber-200">
                    {activeSite ? `当前指向：${activeSite.name}` : "尚未设置默认站点"}
                  </span>
                </div>
                <p className="mt-0.5 truncate font-mono text-xs text-zinc-700 dark:text-zinc-200">
                  {normalizedProxy}
                </p>
              </div>
              <button
                type="button"
                onClick={() => void handleCopy("default", normalizedProxy, "默认入口地址")}
                className="inline-flex h-7 shrink-0 items-center gap-1 rounded-md border border-amber-500/40 bg-white px-2.5 text-xs font-medium text-amber-700 hover:bg-amber-50 dark:bg-[#161a22] dark:text-amber-300 dark:hover:bg-[#1d222d]"
              >
                {copiedKey === "default" ? (
                  <>
                    <Check className="h-3.5 w-3.5 text-emerald-500" />
                    已复制
                  </>
                ) : (
                  <>
                    <Copy className="h-3.5 w-3.5" />
                    复制地址
                  </>
                )}
              </button>
            </div>

            {/* Per-site explicit /s/<id> URLs */}
            {sites.length === 0 ? (
              <div className="rounded-lg border border-dashed border-zinc-200 px-3 py-4 text-center text-xs text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">
                暂无已配置站点，请前往「站点管理」添加上游中转站
              </div>
            ) : (
              sites.map((site) => {
                const siteProxyUrl = `${normalizedProxy}/s/${site.id}`;
                const key = `site-${site.id}`;
                return (
                  <div
                    key={site.id}
                    className="flex items-center justify-between gap-3 rounded-lg border border-zinc-200/80 bg-zinc-50/70 px-3 py-2 dark:border-[#242936] dark:bg-[#0f1218]"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="text-xs font-medium text-zinc-900 dark:text-zinc-100">
                          {site.name}
                        </span>
                        {site.id === activeSiteId && (
                          <span className="rounded bg-emerald-500/15 px-1.5 py-0.5 text-[10px] font-medium text-emerald-700 dark:text-emerald-300">
                            默认
                          </span>
                        )}
                        {site.protocols.map((p) => (
                          <span
                            key={p}
                            className={`rounded border px-1 py-0.2 font-mono text-[10px] ${protocolBadgeClass(
                              p
                            )}`}
                          >
                            {protocolLabel(p)}
                          </span>
                        ))}
                      </div>
                      <p className="mt-0.5 truncate font-mono text-[11px] text-zinc-500 dark:text-zinc-400">
                        {siteProxyUrl}
                      </p>
                    </div>
                    <button
                      type="button"
                      onClick={() =>
                        void handleCopy(key, siteProxyUrl, `站点 ${site.name} 代理地址`)
                      }
                      className="inline-flex h-7 shrink-0 items-center gap-1 rounded-md border border-zinc-200 bg-white px-2 text-[11px] font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 dark:border-zinc-700/80 dark:bg-[#151922] dark:text-zinc-300 dark:hover:text-amber-300"
                    >
                      {copiedKey === key ? (
                        <>
                          <Check className="h-3 w-3 text-emerald-500" />
                          已复制
                        </>
                      ) : (
                        <>
                          <Copy className="h-3 w-3" />
                          复制
                        </>
                      )}
                    </button>
                  </div>
                );
              })
            )}
          </div>
        </section>

        {/* Engine Health Card */}
        <section className="rounded-xl border border-zinc-200/90 bg-white p-4 dark:border-[#242936] dark:bg-[#13161c]">
          <div className="mb-3 flex items-center justify-between">
            <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-50">
              引擎健康状态
            </h2>
            <span className="font-mono text-[10px] text-zinc-400">
              API v{systemInfo?.apiVersion ?? "1.0"}
            </span>
          </div>

          <div className="space-y-3">
            <div className="grid grid-cols-2 gap-2.5">
              <div className="rounded-lg border border-zinc-200/80 bg-zinc-50/70 p-2.5 dark:border-[#242936] dark:bg-[#0f1218]">
                <div className="flex items-center gap-1.5 text-[11px] text-zinc-500 dark:text-zinc-400">
                  <HardDrive className="h-3 w-3 text-amber-500" />
                  <span>内存占用 (RSS)</span>
                </div>
                <p className="mt-1 font-mono text-sm font-semibold text-zinc-900 tabular-nums dark:text-zinc-50">
                  {formatBytesToMb(metrics?.rssBytes ?? 0)}
                </p>
              </div>

              <div className="rounded-lg border border-zinc-200/80 bg-zinc-50/70 p-2.5 dark:border-[#242936] dark:bg-[#0f1218]">
                <div className="flex items-center gap-1.5 text-[11px] text-zinc-500 dark:text-zinc-400">
                  <Timer className="h-3 w-3 text-emerald-500" />
                  <span>持续运行</span>
                </div>
                <p className="mt-1 font-mono text-sm font-semibold text-zinc-900 tabular-nums dark:text-zinc-50">
                  {formatUptime(metrics?.uptimeMs ?? systemInfo?.uptimeMs ?? 0)}
                </p>
              </div>
            </div>

            <div className="rounded-lg border border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-[#242936] dark:bg-[#0f1218]">
              <div className="mb-2 flex items-center justify-between">
                <span className="flex items-center gap-1.5 text-xs font-medium text-zinc-800 dark:text-zinc-200">
                  <Cpu className="h-3.5 w-3.5 text-amber-500" />
                  QuickJS 插件池
                </span>
                <span className="font-mono text-[11px] text-zinc-500 tabular-nums dark:text-zinc-400">
                  {quickjs ? `${quickjs.activeWorkers}/${quickjs.poolSize} Workers` : "-"}
                </span>
              </div>

              <dl className="grid grid-cols-2 gap-y-1.5 text-[11px]">
                <dt className="text-zinc-500 dark:text-zinc-400">累计调用</dt>
                <dd className="text-right font-mono font-medium text-zinc-900 tabular-nums dark:text-zinc-100">
                  {(quickjs?.totalInvocations ?? 0).toLocaleString()}
                </dd>

                <dt className="text-zinc-500 dark:text-zinc-400">安全轮转</dt>
                <dd className="text-right font-mono font-medium text-zinc-900 tabular-nums dark:text-zinc-100">
                  {(quickjs?.rotations ?? 0).toLocaleString()}
                </dd>

                <dt className="text-zinc-500 dark:text-zinc-400">执行超时</dt>
                <dd
                  className={`text-right font-mono font-medium tabular-nums ${
                    (quickjs?.timeouts ?? 0) > 0
                      ? "text-amber-600 dark:text-amber-400"
                      : "text-zinc-900 dark:text-zinc-100"
                  }`}
                >
                  {(quickjs?.timeouts ?? 0).toLocaleString()}
                </dd>

                <dt className="text-zinc-500 dark:text-zinc-400">脚本异常</dt>
                <dd
                  className={`text-right font-mono font-medium tabular-nums ${
                    (quickjs?.errors ?? 0) > 0
                      ? "text-rose-600 dark:text-rose-400"
                      : "text-zinc-900 dark:text-zinc-100"
                  }`}
                >
                  {(quickjs?.errors ?? 0).toLocaleString()}
                </dd>
              </dl>
            </div>
          </div>
        </section>
      </div>
    </div>
  );
}
