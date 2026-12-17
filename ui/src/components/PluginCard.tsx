import {
  ArrowUpCircle,
  BookOpen,
  Download,
  History,
  Loader2,
  RefreshCw,
  Shield,
  Sliders,
} from "lucide-react";
import type { PluginSummaryDto } from "../types";
import { protocolBadgeClass, protocolLabel } from "../utils/format";

export interface PluginCardProps {
  plugin: PluginSummaryDto;
  busyAction?: string | null;
  onToggleEnabled: (plugin: PluginSummaryDto, enabled: boolean) => void;
  onOpenConfig: (plugin: PluginSummaryDto) => void;
  onOpenReadme: (plugin: PluginSummaryDto) => void;
  onReload: (plugin: PluginSummaryDto) => void;
  onExportZip: (plugin: PluginSummaryDto) => void;
  onUpdate: (plugin: PluginSummaryDto) => void;
  onRollback: (plugin: PluginSummaryDto) => void;
}

const SOURCE_META: Record<string, { label: string; className: string }> = {
  builtin: {
    label: "内置",
    className:
      "border-amber-500/30 bg-amber-500/12 text-amber-700 dark:text-amber-300",
  },
  local: {
    label: "本地",
    className:
      "border-zinc-400/30 bg-zinc-500/10 text-zinc-700 dark:text-zinc-300",
  },
  github: {
    label: "GitHub",
    className:
      "border-sky-500/30 bg-sky-500/12 text-sky-700 dark:text-sky-300",
  },
};

const PERMISSION_LABELS: Record<string, string> = {
  upstream_fetch: "上游请求",
  site_auth_delegate: "复用站点凭据",
  storage: "持久化 KV",
  fs_read_whitelist: "白名单读文件",
};

export function PluginCard({
  plugin,
  busyAction,
  onToggleEnabled,
  onOpenConfig,
  onOpenReadme,
  onReload,
  onExportZip,
  onUpdate,
  onRollback,
}: PluginCardProps) {
  const sourceMeta = SOURCE_META[plugin.source] ?? {
    label: plugin.source,
    className: "border-zinc-400/30 bg-zinc-500/10 text-zinc-600 dark:text-zinc-300",
  };
  const update = plugin.updateStatus;
  const hasUpdate = Boolean(update?.hasUpdate && update.latestVersion);
  const isBusy = Boolean(busyAction);

  return (
    <div
      className={`flex flex-col justify-between rounded-xl border bg-white p-4 transition-all dark:bg-[#13161c] ${
        plugin.enabled
          ? "border-zinc-200/90 hover:border-zinc-300 dark:border-[#242936] dark:hover:border-[#32394b]"
          : "border-zinc-200/60 opacity-75 dark:border-[#1c202b]"
      }`}
    >
      <div className="space-y-3">
        {/* Header */}
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
              <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-50">
                {plugin.displayName || plugin.name}
              </h3>
              <span className="font-mono text-[11px] text-zinc-500 dark:text-zinc-400">
                v{plugin.version}
              </span>
              <span
                className={`rounded border px-1.5 py-0.5 text-[10px] font-medium ${sourceMeta.className}`}
              >
                {sourceMeta.label}
              </span>
              {plugin.builtinOverride && (
                <span className="rounded border border-amber-500/30 bg-amber-500/10 px-1.5 py-0.5 text-[10px] text-amber-700 dark:text-amber-300">
                  已覆盖内置
                </span>
              )}
            </div>
            <p className="mt-0.5 font-mono text-[11px] text-zinc-400 dark:text-zinc-500">
              {plugin.id}
              {plugin.author ? ` · ${plugin.author}` : ""}
            </p>
          </div>

          <button
            type="button"
            role="switch"
            aria-checked={plugin.enabled}
            aria-label={`启用插件 ${plugin.displayName || plugin.id}`}
            disabled={isBusy}
            onClick={() => onToggleEnabled(plugin, !plugin.enabled)}
            className={`relative mt-0.5 inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors focus:outline-none focus:ring-2 focus:ring-amber-500/40 disabled:opacity-50 ${
              plugin.enabled ? "bg-amber-500" : "bg-zinc-300 dark:bg-zinc-700"
            }`}
          >
            <span
              className={`inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow transition-transform ${
                plugin.enabled ? "translate-x-4.5" : "translate-x-0.5"
              }`}
            />
          </button>
        </div>

        {/* Chinese Description */}
        <p className="text-xs leading-relaxed text-zinc-600 dark:text-zinc-300">
          {plugin.description}
        </p>

        {/* Update Banner (async SSE) */}
        {hasUpdate && update && (
          <div className="flex items-center justify-between gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 px-2.5 py-1.5">
            <div className="flex items-center gap-1.5 text-xs font-medium text-amber-800 dark:text-amber-200">
              <ArrowUpCircle className="h-3.5 w-3.5 shrink-0 text-amber-500" />
              <span>发现新版本</span>
              <span className="font-mono font-semibold">v{update.latestVersion}</span>
            </div>
            <button
              type="button"
              disabled={isBusy}
              onClick={() => onUpdate(plugin)}
              className="inline-flex h-6 items-center gap-1 rounded-md bg-amber-500 px-2 text-[11px] font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
            >
              {busyAction === "update" && <Loader2 className="h-3 w-3 animate-spin" />}
              更新
            </button>
          </div>
        )}

        {/* Protocols & Permissions */}
        <div className="flex flex-wrap items-center gap-1.5">
          {plugin.protocols.map((proto) => (
            <span
              key={proto}
              className={`rounded border px-1.5 py-0.5 font-mono text-[10px] font-medium ${protocolBadgeClass(
                proto
              )}`}
            >
              {protocolLabel(proto)}
            </span>
          ))}
          {plugin.permissions.map((perm) => (
            <span
              key={perm}
              className="inline-flex items-center gap-1 rounded border border-zinc-200 bg-zinc-100/80 px-1.5 py-0.5 text-[10px] text-zinc-600 dark:border-zinc-700/80 dark:bg-zinc-800/70 dark:text-zinc-300"
              title={`权限：${perm}`}
            >
              <Shield className="h-2.5 w-2.5 text-amber-500" />
              {PERMISSION_LABELS[perm] ?? perm}
            </span>
          ))}
        </div>
      </div>

      {/* Footer Actions */}
      <div className="mt-4 flex flex-wrap items-center justify-between gap-2 border-t border-zinc-200/70 pt-3 dark:border-[#1f2430]">
        <div className="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            disabled={isBusy}
            onClick={() => onOpenConfig(plugin)}
            className="inline-flex h-7 items-center gap-1 rounded-md border border-zinc-200 bg-zinc-50 px-2 text-[11px] font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 disabled:opacity-50 dark:border-zinc-700/80 dark:bg-zinc-800/60 dark:text-zinc-200 dark:hover:text-amber-300"
          >
            <Sliders className="h-3 w-3" />
            全局配置
          </button>

          {plugin.hasReadme && (
            <button
              type="button"
              disabled={isBusy}
              onClick={() => onOpenReadme(plugin)}
              className="inline-flex h-7 items-center gap-1 rounded-md border border-zinc-200 bg-zinc-50 px-2 text-[11px] font-medium text-zinc-700 hover:border-zinc-300 hover:text-zinc-900 disabled:opacity-50 dark:border-zinc-700/80 dark:bg-zinc-800/60 dark:text-zinc-300 dark:hover:text-zinc-100"
            >
              <BookOpen className="h-3 w-3" />
              说明
            </button>
          )}
        </div>

        <div className="flex items-center gap-1">
          {plugin.backups.length > 0 && (
            <button
              type="button"
              disabled={isBusy}
              onClick={() => onRollback(plugin)}
              title={`回滚到历史备份 (${plugin.backups.join(", ")})`}
              className="inline-flex h-7 items-center gap-1 rounded-md border border-zinc-200 px-2 text-[11px] text-zinc-600 hover:border-amber-500/40 hover:text-amber-600 disabled:opacity-50 dark:border-zinc-700/80 dark:text-zinc-300 dark:hover:text-amber-300"
            >
              {busyAction === "rollback" ? (
                <Loader2 className="h-3 w-3 animate-spin" />
              ) : (
                <History className="h-3 w-3" />
              )}
              回滚
            </button>
          )}

          <button
            type="button"
            disabled={isBusy}
            onClick={() => onReload(plugin)}
            title="热重载插件脚本"
            className="inline-flex h-7 items-center gap-1 rounded-md border border-zinc-200 px-2 text-[11px] text-zinc-600 hover:border-zinc-300 hover:text-zinc-900 disabled:opacity-50 dark:border-zinc-700/80 dark:text-zinc-300 dark:hover:text-zinc-100"
          >
            <RefreshCw className={`h-3 w-3 ${busyAction === "reload" ? "animate-spin" : ""}`} />
            重载
          </button>

          <button
            type="button"
            disabled={isBusy}
            onClick={() => onExportZip(plugin)}
            title="导出为插件 ZIP 包"
            className="inline-flex h-7 items-center gap-1 rounded-md border border-zinc-200 px-2 text-[11px] text-zinc-600 hover:border-zinc-300 hover:text-zinc-900 disabled:opacity-50 dark:border-zinc-700/80 dark:text-zinc-300 dark:hover:text-zinc-100"
          >
            {busyAction === "export" ? (
              <Loader2 className="h-3 w-3 animate-spin" />
            ) : (
              <Download className="h-3 w-3" />
            )}
            导出 ZIP
          </button>
        </div>
      </div>
    </div>
  );
}
