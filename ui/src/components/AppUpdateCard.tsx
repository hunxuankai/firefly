import {
  AlertCircle,
  ArrowUpCircle,
  CheckCircle2,
  Download,
  ExternalLink,
  Loader2,
  RefreshCw,
} from "lucide-react";
import { RELEASES_PAGE_URL } from "../api/updater";
import type { AppUpdateSnapshot } from "../types";
import { formatBytesToMb, formatDateTime } from "../utils/format";

export interface AppUpdateCardProps {
  currentVersion?: string;
  updateState: AppUpdateSnapshot | null;
  desktopAvailable: boolean;
  onCheckUpdate: () => Promise<void>;
  onInstallUpdate: () => Promise<void>;
}

function calcDownloadPercent(state: AppUpdateSnapshot): number | null {
  if (!state.totalBytes || state.totalBytes <= 0) return null;
  return Math.min(
    100,
    Math.max(0, Math.round((state.downloadedBytes / state.totalBytes) * 100))
  );
}

export function AppUpdateCard({
  currentVersion,
  updateState,
  desktopAvailable,
  onCheckUpdate,
  onInstallUpdate,
}: AppUpdateCardProps) {
  const versionLabel = updateState?.currentVersion || currentVersion || "0.1.0";
  const status = updateState?.status ?? "idle";
  const isChecking = status === "checking";
  const isDownloading = status === "downloading";
  const isInstalling = status === "installing";
  const isBusy = isChecking || isDownloading || isInstalling;
  const hasUpdate = status === "available" && Boolean(updateState?.latestVersion);
  const progressPct = updateState ? calcDownloadPercent(updateState) : null;

  return (
    <section className="space-y-3 rounded-xl border border-zinc-200/90 bg-white p-4 dark:border-[#242936] dark:bg-[#13161c]">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="space-y-0.5">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="flex items-center gap-1.5 text-sm font-semibold text-zinc-900 dark:text-zinc-50">
              <ArrowUpCircle className="h-4 w-4 text-amber-500" />
              软件版本与自动更新
            </h2>
            <span className="rounded-md bg-zinc-100 px-1.5 py-0.5 font-mono text-[11px] font-medium text-zinc-700 dark:bg-zinc-800 dark:text-zinc-300">
              v{versionLabel}
            </span>
            {status === "up_to_date" && (
              <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-300">
                <CheckCircle2 className="h-3 w-3" />
                已是最新版本
              </span>
            )}
            {hasUpdate && updateState?.latestVersion && (
              <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/20 px-2 py-0.5 font-mono text-[11px] font-semibold text-amber-700 dark:text-amber-300">
                发现新版本 v{updateState.latestVersion}
              </span>
            )}
          </div>
          <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
            从 GitHub Releases 自动校验签名并安装更新，网络请求自动复用上方配置的上游代理
            {updateState?.checkedAt
              ? ` · 上次检查：${formatDateTime(updateState.checkedAt)}`
              : ""}
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <a
            href={RELEASES_PAGE_URL}
            target="_blank"
            rel="noreferrer"
            className="inline-flex h-8 items-center gap-1 rounded-lg border border-zinc-200 bg-zinc-50 px-2.5 text-xs font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 dark:border-zinc-700 dark:bg-zinc-800/60 dark:text-zinc-200 dark:hover:text-amber-300"
          >
            <ExternalLink className="h-3.5 w-3.5" />
            Release 页面
          </a>

          {desktopAvailable && (
            <button
              type="button"
              disabled={isBusy}
              onClick={() => void onCheckUpdate()}
              className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-zinc-200 bg-zinc-50 px-3 text-xs font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 disabled:opacity-50 dark:border-zinc-700 dark:bg-zinc-800/60 dark:text-zinc-200 dark:hover:text-amber-300"
            >
              {isChecking ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin text-amber-500" />
              ) : (
                <RefreshCw className="h-3.5 w-3.5" />
              )}
              {isChecking ? "正在检查..." : "检查更新"}
            </button>
          )}
        </div>
      </div>

      {!desktopAvailable && (
        <div className="rounded-lg border border-zinc-200/80 bg-zinc-50/70 px-3 py-2 text-[11px] text-zinc-500 dark:border-[#242936] dark:bg-[#0f1218] dark:text-zinc-400">
          当前运行在浏览器预览模式，应用内自动下载与安装仅在 Firefly 桌面端可用，可点击上方 Release 页面手动下载安装包。
        </div>
      )}

      {desktopAvailable && hasUpdate && updateState?.latestVersion && (
        <div className="space-y-3 rounded-lg border border-amber-500/35 bg-amber-500/8 px-3.5 py-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="min-w-0 flex-1">
              <p className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                新版本 v{updateState.latestVersion} 已就绪
                {updateState.releaseDate
                  ? `（发布于 ${formatDateTime(updateState.releaseDate)}）`
                  : ""}
              </p>
              <p className="mt-0.5 text-[11px] text-zinc-600 dark:text-zinc-300">
                下载并校验签名后，Firefly 会优雅关闭本地代理并启动 Windows 安装程序自动重启。
              </p>
            </div>
            <button
              type="button"
              onClick={() => void onInstallUpdate()}
              className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg bg-amber-500 px-3.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400"
            >
              <Download className="h-3.5 w-3.5" />
              下载并安装
            </button>
          </div>

          {updateState.releaseNotes && (
            <pre className="max-h-40 overflow-y-auto whitespace-pre-wrap rounded-md border border-zinc-200/80 bg-white/80 p-2.5 font-mono text-[11px] leading-relaxed text-zinc-700 dark:border-[#242936] dark:bg-[#0e1117] dark:text-zinc-300">
              {updateState.releaseNotes}
            </pre>
          )}
        </div>
      )}

      {desktopAvailable && (isDownloading || isInstalling) && updateState && (
        <div className="space-y-2 rounded-lg border border-amber-500/30 bg-amber-500/8 px-3.5 py-3">
          <div className="flex items-center justify-between gap-2 text-xs">
            <span className="flex items-center gap-1.5 font-medium text-zinc-900 dark:text-zinc-100">
              <Loader2 className="h-3.5 w-3.5 animate-spin text-amber-500" />
              {isInstalling
                ? "校验签名完成，正在启动安装程序并重启..."
                : `正在下载 v${updateState.latestVersion ?? ""} 更新包...`}
            </span>
            <span className="font-mono text-[11px] text-zinc-600 tabular-nums dark:text-zinc-300">
              {updateState.totalBytes
                ? `${formatBytesToMb(updateState.downloadedBytes)} / ${formatBytesToMb(updateState.totalBytes)}${progressPct !== null ? ` (${progressPct}%)` : ""}`
                : formatBytesToMb(updateState.downloadedBytes)}
            </span>
          </div>
          <div
            className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-200 dark:bg-zinc-800"
            role="progressbar"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={isInstalling ? 100 : progressPct ?? undefined}
          >
            <div
              className="h-full rounded-full bg-amber-500 transition-all duration-200"
              style={{
                width: `${isInstalling ? 100 : progressPct ?? 25}%`,
              }}
            />
          </div>
        </div>
      )}

      {desktopAvailable && status === "error" && updateState?.error && (
        <div className="flex items-start justify-between gap-3 rounded-lg border border-rose-500/35 bg-rose-500/10 px-3 py-2.5 text-xs text-rose-700 dark:text-rose-200">
          <div className="flex min-w-0 items-start gap-2">
            <AlertCircle className="mt-0.5 h-4 w-4 shrink-0 text-rose-500" />
            <div className="min-w-0">
              <p className="font-medium">检查或安装更新失败</p>
              <p className="mt-0.5 break-all font-mono text-[11px] opacity-90">
                {updateState.error}
              </p>
              <p className="mt-1 text-[11px] opacity-80">
                如果网络无法直连 GitHub，可在下方配置「默认上游代理」后重试。
              </p>
            </div>
          </div>
          {updateState.latestVersion && (
            <button
              type="button"
              onClick={() => void onInstallUpdate()}
              className="inline-flex h-7 shrink-0 items-center gap-1 rounded-md border border-rose-500/40 bg-white/80 px-2.5 text-[11px] font-medium text-rose-700 hover:bg-white dark:bg-rose-950/50 dark:text-rose-200"
            >
              重试安装
            </button>
          )}
        </div>
      )}
    </section>
  );
}
