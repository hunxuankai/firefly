import { useEffect, useMemo, useRef, useState } from "react";
import {
  CloudDownload,
  FileArchive,
  Github,
  Loader2,
  RefreshCw,
  Search,
  Upload,
  X,
} from "lucide-react";
import type { FireflyApiClient } from "../api/client";
import { PluginCard } from "../components/PluginCard";
import { SchemaForm } from "../components/SchemaForm";
import type { NotifyFn } from "../components/Toast";
import type {
  LivePluginUpdateCheckEvent,
  PluginDetailDto,
  PluginSummaryDto,
  PluginUpdateStatusDto,
} from "../types";

export interface PluginsPageProps {
  api: FireflyApiClient;
  onNotify: NotifyFn;
  subscribePluginUpdates?: (
    listener: (ev: LivePluginUpdateCheckEvent) => void
  ) => () => void;
  onPluginsChanged?: (plugins: PluginSummaryDto[]) => void;
}

const PROTOCOL_FILTERS = [
  { id: "all", label: "全部协议" },
  { id: "anthropic", label: "Anthropic" },
  { id: "openai", label: "OpenAI" },
  { id: "gemini", label: "Gemini" },
  { id: "*", label: "通用 (*)" },
] as const;

export function PluginsPage({
  api,
  onNotify,
  subscribePluginUpdates,
  onPluginsChanged,
}: PluginsPageProps) {
  const [plugins, setPlugins] = useState<PluginSummaryDto[]>([]);
  const [loading, setLoading] = useState(true);
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [search, setSearch] = useState("");
  const [protocolFilter, setProtocolFilter] = useState<string>("all");
  const [busyMap, setBusyMap] = useState<Record<string, string>>({});
  const [isDraggingZip, setIsDraggingZip] = useState(false);

  // Modals
  const [configPlugin, setConfigPlugin] = useState<PluginSummaryDto | null>(null);
  const [configDraft, setConfigDraft] = useState<Record<string, unknown>>({});
  const [savingConfig, setSavingConfig] = useState(false);

  const [readmeModal, setReadmeModal] = useState<{
    plugin: PluginSummaryDto;
    loading: boolean;
    detail: PluginDetailDto | null;
  } | null>(null);

  const [githubModalOpen, setGithubModalOpen] = useState(false);
  const [githubSpec, setGithubSpec] = useState("");
  const [githubOverwrite, setGithubOverwrite] = useState(false);
  const [installingGithub, setInstallingGithub] = useState(false);

  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const hasLoadedRef = useRef(false);
  const onPluginsChangedRef = useRef(onPluginsChanged);

  useEffect(() => {
    onPluginsChangedRef.current = onPluginsChanged;
  }, [onPluginsChanged]);

  useEffect(() => {
    if (!hasLoadedRef.current) return;
    onPluginsChangedRef.current?.(plugins);
  }, [plugins]);

  const mergeUpdateStatuses = (updates: PluginUpdateStatusDto[]) => {
    if (!updates || updates.length === 0) return;
    const byId = new Map(updates.map((u) => [u.pluginId, u]));
    setPlugins((prev) =>
      prev.map((p) => {
        const nextStatus = byId.get(p.id);
        return nextStatus ? { ...p, updateStatus: nextStatus } : p;
      })
    );
  };

  // Load local plugin list immediately on mount, and fire non-blocking update check in background
  useEffect(() => {
    let alive = true;

    api
      .listPlugins()
      .then((list) => {
        if (!alive) return;
        hasLoadedRef.current = true;
        setPlugins(list);
        setLoading(false);
      })
      .catch((err: unknown) => {
        if (!alive) return;
        setLoading(false);
        onNotify(
          `加载插件列表失败：${err instanceof Error ? err.message : String(err)}`,
          "error"
        );
      });

    // Non-blocking background update check; NEVER delays initial render
    void api
      .checkPluginUpdates({ force: false, blocking: false })
      .then((updates) => {
        if (!alive) return;
        mergeUpdateStatuses(updates);
      })
      .catch(() => {
        // Silent background check failure
      });

    return () => {
      alive = false;
    };
  }, [api]);

  // Subscribe to SSE plugin_update_check events to light up update badges smoothly
  useEffect(() => {
    if (!subscribePluginUpdates) return;
    return subscribePluginUpdates((ev) => {
      setPlugins((prev) =>
        prev.map((p) => {
          if (p.id !== ev.plugin_id) return p;
          return {
            ...p,
            updateStatus: {
              pluginId: ev.plugin_id,
              currentVersion: p.version,
              latestVersion: ev.latest_version,
              hasUpdate: ev.has_update,
              checking: false,
              checkedAt: new Date().toISOString(),
              downloadUrl: p.updateStatus?.downloadUrl ?? null,
              error: ev.error,
            },
          };
        })
      );
    });
  }, [subscribePluginUpdates]);

  const setBusy = (id: string, action: string | null) => {
    setBusyMap((prev) => {
      const next = { ...prev };
      if (action) {
        next[id] = action;
      } else {
        delete next[id];
      }
      return next;
    });
  };

  const replacePluginInState = (updated: PluginSummaryDto) => {
    hasLoadedRef.current = true;
    setPlugins((prev) => {
      const exists = prev.some((p) => p.id === updated.id);
      return exists
        ? prev.map((p) => (p.id === updated.id ? updated : p))
        : [...prev, updated];
    });
  };

  const handleCheckUpdates = async () => {
    setCheckingUpdates(true);
    try {
      const updates = await api.checkPluginUpdates({ force: true, blocking: false });
      mergeUpdateStatuses(updates);
      const updatable = updates.filter((u) => u.hasUpdate).length;
      onNotify(
        updatable > 0
          ? `检测到 ${updatable} 个插件有可用更新`
          : "已触发后台更新检查，结果将实时推送",
        "info"
      );
    } catch (err: unknown) {
      onNotify(
        `检查更新失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setCheckingUpdates(false);
    }
  };

  const handleToggleEnabled = async (plugin: PluginSummaryDto, enabled: boolean) => {
    setBusy(plugin.id, "toggle");
    try {
      const updated = await api.updatePluginConfig(plugin.id, { enabled });
      replacePluginInState(updated);
      onNotify(
        `已${enabled ? "启用" : "禁用"}插件「${plugin.displayName || plugin.id}」`,
        "success"
      );
    } catch (err: unknown) {
      onNotify(
        `切换插件状态失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setBusy(plugin.id, null);
    }
  };

  const handleOpenConfig = (plugin: PluginSummaryDto) => {
    setConfigPlugin(plugin);
    setConfigDraft({
      ...(plugin.defaultConfig ?? {}),
      ...(plugin.globalConfig ?? {}),
    });
  };

  const handleSaveGlobalConfig = async () => {
    if (!configPlugin) return;
    setSavingConfig(true);
    try {
      const updated = await api.updatePluginConfig(configPlugin.id, {
        config: configDraft,
      });
      replacePluginInState(updated);
      setConfigPlugin(null);
      onNotify(`已保存「${configPlugin.displayName || configPlugin.id}」全局配置`, "success");
    } catch (err: unknown) {
      onNotify(
        `保存全局配置失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setSavingConfig(false);
    }
  };

  const handleResetGlobalConfig = async () => {
    if (!configPlugin) return;
    setSavingConfig(true);
    try {
      const updated = await api.updatePluginConfig(configPlugin.id, {
        config: null,
      });
      replacePluginInState(updated);
      setConfigDraft({ ...(updated.defaultConfig ?? {}) });
      onNotify("已恢复插件默认配置", "success");
    } catch (err: unknown) {
      onNotify(
        `重置配置失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setSavingConfig(false);
    }
  };

  const handleOpenReadme = async (plugin: PluginSummaryDto) => {
    setReadmeModal({ plugin, loading: true, detail: null });
    try {
      const detail = await api.getPlugin(plugin.id);
      setReadmeModal({ plugin, loading: false, detail });
    } catch (err: unknown) {
      setReadmeModal(null);
      onNotify(
        `加载插件说明失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    }
  };

  const handleReload = async (plugin: PluginSummaryDto) => {
    setBusy(plugin.id, "reload");
    try {
      const updated = await api.reloadPlugin(plugin.id);
      replacePluginInState(updated);
      onNotify(`已热重载插件「${plugin.displayName || plugin.id}」`, "success");
    } catch (err: unknown) {
      onNotify(
        `热重载失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setBusy(plugin.id, null);
    }
  };

  const handleExportZip = async (plugin: PluginSummaryDto) => {
    setBusy(plugin.id, "export");
    try {
      const { blob, filename } = await api.exportPluginZip(plugin.id);
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = filename;
      document.body.appendChild(a);
      a.click();
      document.body.removeChild(a);
      window.setTimeout(() => URL.revokeObjectURL(url), 1000);
      onNotify(`已导出 ${filename}`, "success");
    } catch (err: unknown) {
      onNotify(
        `导出 ZIP 失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setBusy(plugin.id, null);
    }
  };

  const handleUpdatePlugin = async (plugin: PluginSummaryDto) => {
    setBusy(plugin.id, "update");
    try {
      const updated = await api.updatePlugin(plugin.id);
      replacePluginInState(updated);
      onNotify(
        `插件「${updated.displayName || updated.id}」已更新至 v${updated.version}`,
        "success"
      );
    } catch (err: unknown) {
      onNotify(
        `更新插件失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setBusy(plugin.id, null);
    }
  };

  const handleRollbackPlugin = async (plugin: PluginSummaryDto) => {
    setBusy(plugin.id, "rollback");
    try {
      const updated = await api.rollbackPlugin(plugin.id);
      replacePluginInState(updated);
      onNotify(
        `插件「${updated.displayName || updated.id}」已回滚至 v${updated.version}`,
        "success"
      );
    } catch (err: unknown) {
      onNotify(
        `回滚失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setBusy(plugin.id, null);
    }
  };

  const handleInstallZipFile = async (file: File) => {
    if (!file.name.toLowerCase().endsWith(".zip")) {
      onNotify("请选择 .zip 格式的萤火插件包", "error");
      return;
    }
    try {
      const installed = await api.installPluginZip(file, true);
      replacePluginInState(installed);
      onNotify(
        `已安装插件「${installed.displayName || installed.id}」v${installed.version}`,
        "success"
      );
    } catch (err: unknown) {
      onNotify(
        `导入 ZIP 失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    }
  };

  const handleInstallGithub = async () => {
    const trimmed = githubSpec.trim();
    if (!trimmed) {
      onNotify("请输入 GitHub 仓库或发布地址", "error");
      return;
    }
    setInstallingGithub(true);
    try {
      const installed = await api.installPluginGithub(trimmed, githubOverwrite);
      replacePluginInState(installed);
      setGithubModalOpen(false);
      setGithubSpec("");
      onNotify(
        `已从 GitHub 安装「${installed.displayName || installed.id}」v${installed.version}`,
        "success"
      );
    } catch (err: unknown) {
      onNotify(
        `GitHub 安装失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setInstallingGithub(false);
    }
  };

  const filteredPlugins = useMemo(() => {
    const kw = search.trim().toLowerCase();
    return plugins.filter((p) => {
      if (protocolFilter !== "all") {
        const matchesProto =
          p.protocols.includes(protocolFilter) ||
          (protocolFilter !== "*" && p.protocols.includes("*"));
        if (!matchesProto) return false;
      }
      if (!kw) return true;
      return (
        p.id.toLowerCase().includes(kw) ||
        p.displayName.toLowerCase().includes(kw) ||
        p.name.toLowerCase().includes(kw) ||
        p.description.toLowerCase().includes(kw) ||
        p.tags.some((t) => t.toLowerCase().includes(kw))
      );
    });
  }, [plugins, search, protocolFilter]);

  return (
    <div
      className="mx-auto max-w-6xl space-y-4"
      onDragOver={(e) => {
        e.preventDefault();
        if (!isDraggingZip) setIsDraggingZip(true);
      }}
      onDragLeave={(e) => {
        if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
        setIsDraggingZip(false);
      }}
      onDrop={(e) => {
        e.preventDefault();
        setIsDraggingZip(false);
        const file = e.dataTransfer.files?.[0];
        if (file) {
          void handleInstallZipFile(file);
        }
      }}
    >
      {/* Hidden ZIP input */}
      <input
        ref={fileInputRef}
        type="file"
        accept=".zip,application/zip"
        className="hidden"
        onChange={(e) => {
          const file = e.target.files?.[0];
          if (file) {
            void handleInstallZipFile(file);
          }
          e.target.value = "";
        }}
      />

      {/* Page Header & Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-base font-semibold tracking-tight text-zinc-900 dark:text-zinc-50">
            插件中心
          </h1>
          <p className="mt-0.5 text-xs text-zinc-500 dark:text-zinc-400">
            管理嵌入式 QuickJS 插件、支持拖拽导入 ZIP、GitHub HTTPS 安装与无阻塞异步更新检查
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => fileInputRef.current?.click()}
            className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-3 text-xs font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 dark:border-[#242936] dark:bg-[#13161c] dark:text-zinc-200 dark:hover:text-amber-300"
          >
            <Upload className="h-3.5 w-3.5" />
            导入 ZIP
          </button>

          <button
            type="button"
            onClick={() => setGithubModalOpen(true)}
            className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-3 text-xs font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 dark:border-[#242936] dark:bg-[#13161c] dark:text-zinc-200 dark:hover:text-amber-300"
          >
            <Github className="h-3.5 w-3.5" />
            从 GitHub 安装 (HTTPS)
          </button>

          <button
            type="button"
            disabled={checkingUpdates}
            onClick={() => void handleCheckUpdates()}
            className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-amber-500 px-3 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
          >
            {checkingUpdates ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <RefreshCw className="h-3.5 w-3.5" />
            )}
            检查更新
          </button>
        </div>
      </div>

      {/* Drag-and-drop indicator */}
      {isDraggingZip && (
        <div className="flex items-center justify-center gap-2 rounded-xl border-2 border-dashed border-amber-500 bg-amber-500/10 py-6 text-sm font-medium text-amber-700 dark:text-amber-300">
          <FileArchive className="h-5 w-5" />
          松开鼠标以导入萤火插件 .zip 包
        </div>
      )}

      {/* Search & Protocol Filter */}
      <div className="flex flex-wrap items-center justify-between gap-2.5 rounded-xl border border-zinc-200/90 bg-white px-3 py-2.5 dark:border-[#242936] dark:bg-[#13161c]">
        <div className="relative min-w-[220px] flex-1">
          <Search className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-zinc-400" />
          <input
            type="text"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="搜索插件名称、ID、标签或说明..."
            className="h-7 w-full rounded-md border border-zinc-200 bg-zinc-50 pr-3 pl-8 text-xs text-zinc-900 placeholder:text-zinc-400 focus:border-amber-500 focus:bg-white focus:outline-none dark:border-zinc-700/80 dark:bg-[#0e1117] dark:text-zinc-100 dark:placeholder:text-zinc-500"
          />
        </div>

        <div className="flex flex-wrap items-center gap-1">
          {PROTOCOL_FILTERS.map((pf) => (
            <button
              key={pf.id}
              type="button"
              onClick={() => setProtocolFilter(pf.id)}
              className={`h-7 rounded-md px-2.5 text-xs font-medium transition-colors ${
                protocolFilter === pf.id
                  ? "bg-amber-500/15 text-amber-700 dark:text-amber-300"
                  : "text-zinc-500 hover:bg-zinc-100 hover:text-zinc-800 dark:text-zinc-400 dark:hover:bg-zinc-800/70 dark:hover:text-zinc-200"
              }`}
            >
              {pf.label}
            </button>
          ))}
        </div>
      </div>

      {/* Plugin Cards Grid */}
      {loading ? (
        <div className="flex items-center justify-center py-12 text-xs text-zinc-500">
          <Loader2 className="mr-2 h-4 w-4 animate-spin text-amber-500" />
          正在读取本地插件清单...
        </div>
      ) : filteredPlugins.length === 0 ? (
        <div className="rounded-xl border border-dashed border-zinc-300 bg-white/60 py-12 text-center text-xs text-zinc-500 dark:border-zinc-800 dark:bg-[#13161c]/50 dark:text-zinc-400">
          未找到匹配的插件，可将 .zip 插件包直接拖拽到此页面导入
        </div>
      ) : (
        <div className="grid grid-cols-1 gap-3.5 md:grid-cols-2">
          {filteredPlugins.map((plugin) => (
            <PluginCard
              key={plugin.id}
              plugin={plugin}
              busyAction={busyMap[plugin.id] ?? null}
              onToggleEnabled={(p, en) => void handleToggleEnabled(p, en)}
              onOpenConfig={handleOpenConfig}
              onOpenReadme={(p) => void handleOpenReadme(p)}
              onReload={(p) => void handleReload(p)}
              onExportZip={(p) => void handleExportZip(p)}
              onUpdate={(p) => void handleUpdatePlugin(p)}
              onRollback={(p) => void handleRollbackPlugin(p)}
            />
          ))}
        </div>
      )}

      {/* Global Plugin Config Modal */}
      {configPlugin && (
        <div
          className="fixed inset-0 z-40 flex items-center justify-center bg-black/50 p-4 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label="插件全局配置"
        >
          <div className="flex max-h-[85vh] w-full max-w-xl flex-col overflow-hidden rounded-xl border border-zinc-200 bg-white shadow-2xl dark:border-[#2a3142] dark:bg-[#13161c]">
            <div className="flex items-center justify-between border-b border-zinc-200 px-4 py-3 dark:border-[#242936]">
              <div>
                <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-50">
                  {configPlugin.displayName || configPlugin.name} · 全局默认配置
                </h3>
                <p className="font-mono text-[11px] text-zinc-500 dark:text-zinc-400">
                  {configPlugin.id} (可在单个站点配置中按需覆盖)
                </p>
              </div>
              <button
                type="button"
                onClick={() => setConfigPlugin(null)}
                className="rounded-md p-1 text-zinc-400 hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div className="flex-1 overflow-y-auto p-4">
              <SchemaForm
                schema={configPlugin.configSchema}
                value={configDraft}
                onChange={setConfigDraft}
                disabled={savingConfig}
              />
            </div>

            <div className="flex items-center justify-between border-t border-zinc-200 bg-zinc-50/70 px-4 py-3 dark:border-[#242936] dark:bg-[#0f1218]">
              <button
                type="button"
                disabled={savingConfig}
                onClick={() => void handleResetGlobalConfig()}
                className="h-8 rounded-lg border border-zinc-200 px-3 text-xs text-zinc-600 hover:border-zinc-300 hover:text-zinc-900 disabled:opacity-50 dark:border-zinc-700 dark:text-zinc-300"
              >
                恢复默认
              </button>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={() => setConfigPlugin(null)}
                  className="h-8 rounded-lg border border-zinc-200 px-3 text-xs text-zinc-600 hover:bg-zinc-100 dark:border-zinc-700 dark:text-zinc-300 dark:hover:bg-zinc-800"
                >
                  取消
                </button>
                <button
                  type="button"
                  disabled={savingConfig}
                  onClick={() => void handleSaveGlobalConfig()}
                  className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-amber-500 px-3.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                >
                  {savingConfig && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
                  保存配置
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      {/* README Preview Modal */}
      {readmeModal && (
        <div
          className="fixed inset-0 z-40 flex items-center justify-center bg-black/50 p-4 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label="插件说明文档"
        >
          <div className="flex max-h-[85vh] w-full max-w-2xl flex-col overflow-hidden rounded-xl border border-zinc-200 bg-white shadow-2xl dark:border-[#2a3142] dark:bg-[#13161c]">
            <div className="flex items-center justify-between border-b border-zinc-200 px-4 py-3 dark:border-[#242936]">
              <div>
                <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-50">
                  {readmeModal.plugin.displayName || readmeModal.plugin.name} · README
                </h3>
                <p className="font-mono text-[11px] text-zinc-500">
                  {readmeModal.plugin.id} v{readmeModal.plugin.version}
                </p>
              </div>
              <button
                type="button"
                onClick={() => setReadmeModal(null)}
                className="rounded-md p-1 text-zinc-400 hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="flex-1 overflow-y-auto p-4">
              {readmeModal.loading ? (
                <div className="flex items-center justify-center py-8 text-xs text-zinc-500">
                  <Loader2 className="mr-2 h-4 w-4 animate-spin text-amber-500" />
                  正在加载 README.md...
                </div>
              ) : (
                <pre className="whitespace-pre-wrap font-mono text-xs leading-relaxed text-zinc-700 dark:text-zinc-300">
                  {readmeModal.detail?.readme || "该插件未提供 README 说明。"}
                </pre>
              )}
            </div>
          </div>
        </div>
      )}

      {/* GitHub HTTPS Install Modal */}
      {githubModalOpen && (
        <div
          className="fixed inset-0 z-40 flex items-center justify-center bg-black/50 p-4 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label="从 GitHub 安装插件"
        >
          <div className="w-full max-w-md overflow-hidden rounded-xl border border-zinc-200 bg-white shadow-2xl dark:border-[#2a3142] dark:bg-[#13161c]">
            <div className="flex items-center justify-between border-b border-zinc-200 px-4 py-3 dark:border-[#242936]">
              <h3 className="flex items-center gap-2 text-sm font-semibold text-zinc-900 dark:text-zinc-50">
                <CloudDownload className="h-4 w-4 text-amber-500" />
                从 GitHub 安装插件 (HTTPS)
              </h3>
              <button
                type="button"
                onClick={() => setGithubModalOpen(false)}
                className="rounded-md p-1 text-zinc-400 hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div className="space-y-3 p-4">
              <div className="space-y-1">
                <label
                  htmlFor="github-plugin-spec"
                  className="text-xs font-medium text-zinc-800 dark:text-zinc-200"
                >
                  仓库标识或 HTTPS ZIP 下载地址
                </label>
                <input
                  id="github-plugin-spec"
                  type="text"
                  value={githubSpec}
                  onChange={(e) => setGithubSpec(e.target.value)}
                  placeholder="例如 owner/repo 或 https://github.com/owner/repo/releases/..."
                  className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 placeholder:font-sans placeholder:text-zinc-400 focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-100"
                />
                <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
                  无需本机安装 Git，仅通过 HTTPS 拉取 Release ZIP 并自动校验 manifest 与 QuickJS 沙箱。
                </p>
              </div>

              <label className="flex items-center gap-2 text-xs text-zinc-700 dark:text-zinc-300">
                <input
                  type="checkbox"
                  checked={githubOverwrite}
                  onChange={(e) => setGithubOverwrite(e.target.checked)}
                  className="rounded border-zinc-300 text-amber-500 focus:ring-amber-500"
                />
                若本地已存在同 ID 插件则覆盖安装（自动备份旧版本）
              </label>
            </div>

            <div className="flex items-center justify-end gap-2 border-t border-zinc-200 bg-zinc-50/70 px-4 py-3 dark:border-[#242936] dark:bg-[#0f1218]">
              <button
                type="button"
                onClick={() => setGithubModalOpen(false)}
                className="h-8 rounded-lg border border-zinc-200 px-3 text-xs text-zinc-600 hover:bg-zinc-100 dark:border-zinc-700 dark:text-zinc-300 dark:hover:bg-zinc-800"
              >
                取消
              </button>
              <button
                type="button"
                disabled={installingGithub}
                onClick={() => void handleInstallGithub()}
                className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-amber-500 px-3.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
              >
                {installingGithub && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
                开始安装
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
