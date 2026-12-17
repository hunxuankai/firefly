import { useMemo, useState } from "react";
import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Edit3,
  Globe,
  KeyRound,
  Loader2,
  Plus,
  Puzzle,
  Radar,
  Star,
  Trash2,
  X,
} from "lucide-react";
import type { FireflyApiClient } from "../api/client";
import { SchemaForm } from "../components/SchemaForm";
import type { NotifyFn } from "../components/Toast";
import type {
  AuthMode,
  PluginSummaryDto,
  SitePluginBinding,
  SiteProbeResult,
  SitePublicView,
} from "../types";
import {
  copyToClipboard,
  protocolBadgeClass,
  protocolLabel,
} from "../utils/format";

export interface SitesPageProps {
  api: FireflyApiClient;
  sites: SitePublicView[];
  activeSiteId: string | null;
  proxyUrl: string;
  plugins: PluginSummaryDto[];
  onRefreshSites: () => Promise<void>;
  onNotify: NotifyFn;
}

const ALL_PROTOCOLS = ["anthropic", "openai", "gemini"] as const;

interface SiteDraft {
  isNew: boolean;
  id: string;
  name: string;
  base_url: string;
  protocols: string[];
  auth_mode: AuthMode;
  api_key_input: string;
  clear_api_key: boolean;
  has_api_key: boolean;
  api_key_masked: string | null;
  proxy_url: string;
  plugins: SitePluginBinding[];
}

function emptyDraft(plugins: PluginSummaryDto[]): SiteDraft {
  const defaultAutoRetry = plugins.find((p) => p.id === "auto-retry");
  return {
    isNew: true,
    id: "",
    name: "",
    base_url: "",
    protocols: ["anthropic", "openai"],
    auth_mode: "passthrough",
    api_key_input: "",
    clear_api_key: false,
    has_api_key: false,
    api_key_masked: null,
    proxy_url: "",
    plugins: defaultAutoRetry
      ? [{ plugin_id: defaultAutoRetry.id, enabled: true, config: {} }]
      : [],
  };
}

function draftFromSite(site: SitePublicView): SiteDraft {
  return {
    isNew: false,
    id: site.id,
    name: site.name,
    base_url: site.base_url,
    protocols: [...site.protocols],
    auth_mode: site.auth_mode,
    api_key_input: "",
    clear_api_key: false,
    has_api_key: site.has_api_key,
    api_key_masked: site.api_key_masked,
    proxy_url: site.proxy_url ?? "",
    plugins: site.plugins.map((b) => ({
      plugin_id: b.plugin_id,
      enabled: b.enabled,
      config: { ...(b.config ?? {}) },
    })),
  };
}

export function SitesPage({
  api,
  sites,
  activeSiteId,
  proxyUrl,
  plugins,
  onRefreshSites,
  onNotify,
}: SitesPageProps) {
  const [drawerDraft, setDrawerDraft] = useState<SiteDraft | null>(null);
  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [activatingId, setActivatingId] = useState<string | null>(null);
  const [probingId, setProbingId] = useState<string | null>(null);
  const [probeResults, setProbeResults] = useState<Record<string, SiteProbeResult>>({});
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [expandedPluginIds, setExpandedPluginIds] = useState<Record<string, boolean>>({});
  const [pluginToAdd, setPluginToAdd] = useState<string>("");

  const pluginById = useMemo(
    () => new Map(plugins.map((p) => [p.id, p])),
    [plugins]
  );

  const normalizedProxy = proxyUrl.replace(/\/+$/, "");

  const handleCopySiteUrl = async (site: SitePublicView) => {
    const url = `${normalizedProxy}/s/${site.id}`;
    const ok = await copyToClipboard(url);
    if (ok) {
      setCopiedId(site.id);
      onNotify(`已复制站点地址：${url}`, "success");
      setTimeout(() => {
        setCopiedId((prev) => (prev === site.id ? null : prev));
      }, 1500);
    } else {
      onNotify("复制失败，请手动复制", "error");
    }
  };

  const handleActivate = async (site: SitePublicView) => {
    setActivatingId(site.id);
    try {
      await api.activateSite(site.id);
      await onRefreshSites();
      onNotify(`已将「${site.name}」设为默认站点`, "success");
    } catch (err: unknown) {
      onNotify(
        `设置默认站点失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setActivatingId(null);
    }
  };

  const handleProbe = async (site: SitePublicView) => {
    setProbingId(site.id);
    try {
      const res = await api.probeSite(site.id);
      setProbeResults((prev) => ({ ...prev, [site.id]: res }));
      if (res.ok) {
        onNotify(`站点「${site.name}」连通正常 (${res.latencyMs}ms)`, "success");
      } else {
        onNotify(
          `站点「${site.name}」连通性异常：${res.error ?? `HTTP ${res.status ?? "-"}`}`,
          "error"
        );
      }
    } catch (err: unknown) {
      onNotify(
        `连通性测试失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setProbingId(null);
    }
  };

  const openNewDrawer = () => {
    setExpandedPluginIds({});
    setPluginToAdd("");
    setDrawerDraft(emptyDraft(plugins));
  };

  const openEditDrawer = (site: SitePublicView) => {
    setExpandedPluginIds({});
    setPluginToAdd("");
    setDrawerDraft(draftFromSite(site));
  };

  const handleSaveSite = async () => {
    if (!drawerDraft) return;
    const trimmedName = drawerDraft.name.trim();
    const trimmedUrl = drawerDraft.base_url.trim();
    if (!trimmedName || !trimmedUrl) {
      onNotify("请填写站点名称和上游 Base URL", "error");
      return;
    }

    setSaving(true);
    try {
      if (drawerDraft.isNew) {
        const trimmedId = drawerDraft.id.trim().toLowerCase();
        if (!trimmedId) {
          onNotify("请填写站点唯一 ID（如 anyrouter）", "error");
          setSaving(false);
          return;
        }
        await api.createSite({
          id: trimmedId,
          name: trimmedName,
          base_url: trimmedUrl,
          protocols: drawerDraft.protocols,
          auth_mode: drawerDraft.auth_mode,
          api_key: drawerDraft.api_key_input.trim() || undefined,
          proxy_url: drawerDraft.proxy_url.trim() || null,
          plugins: drawerDraft.plugins,
        });
        onNotify(`已新增站点「${trimmedName}」`, "success");
      } else {
        await api.updateSite(drawerDraft.id, {
          name: trimmedName,
          base_url: trimmedUrl,
          protocols: drawerDraft.protocols,
          auth_mode: drawerDraft.auth_mode,
          api_key: drawerDraft.api_key_input.trim() || undefined,
          clear_api_key: drawerDraft.clear_api_key || undefined,
          proxy_url: drawerDraft.proxy_url.trim() || null,
          plugins: drawerDraft.plugins,
        });
        onNotify(`已保存站点「${trimmedName}」配置`, "success");
      }

      await onRefreshSites();
      setDrawerDraft(null);
    } catch (err: unknown) {
      onNotify(
        `保存站点失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setSaving(false);
    }
  };

  const handleDeleteSite = async () => {
    if (!drawerDraft || drawerDraft.isNew) return;
    if (!window.confirm(`确定要删除站点「${drawerDraft.name}」(${drawerDraft.id}) 吗？`)) {
      return;
    }
    setDeleting(true);
    try {
      await api.deleteSite(drawerDraft.id);
      await onRefreshSites();
      setDrawerDraft(null);
      onNotify(`已删除站点「${drawerDraft.name}」`, "success");
    } catch (err: unknown) {
      onNotify(
        `删除站点失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setDeleting(false);
    }
  };

  // Site plugin chain helpers
  const movePlugin = (index: number, delta: -1 | 1) => {
    setDrawerDraft((prev) => {
      if (!prev) return prev;
      const target = index + delta;
      if (target < 0 || target >= prev.plugins.length) return prev;
      const next = [...prev.plugins];
      const [item] = next.splice(index, 1);
      next.splice(target, 0, item);
      return { ...prev, plugins: next };
    });
  };

  const togglePluginBinding = (index: number) => {
    setDrawerDraft((prev) => {
      if (!prev) return prev;
      const next = prev.plugins.map((b, i) =>
        i === index ? { ...b, enabled: !b.enabled } : b
      );
      return { ...prev, plugins: next };
    });
  };

  const removePluginBinding = (index: number) => {
    setDrawerDraft((prev) => {
      if (!prev) return prev;
      return {
        ...prev,
        plugins: prev.plugins.filter((_, i) => i !== index),
      };
    });
  };

  const updatePluginBindingConfig = (
    index: number,
    nextConfig: Record<string, unknown>
  ) => {
    setDrawerDraft((prev) => {
      if (!prev) return prev;
      const next = prev.plugins.map((b, i) =>
        i === index ? { ...b, config: nextConfig } : b
      );
      return { ...prev, plugins: next };
    });
  };

  const addPluginToChain = (pluginId: string) => {
    if (!pluginId) return;
    setDrawerDraft((prev) => {
      if (!prev) return prev;
      if (prev.plugins.some((b) => b.plugin_id === pluginId)) return prev;
      return {
        ...prev,
        plugins: [...prev.plugins, { plugin_id: pluginId, enabled: true, config: {} }],
      };
    });
    setPluginToAdd("");
  };

  const availablePluginsToAdd = useMemo(() => {
    if (!drawerDraft) return [];
    const attached = new Set(drawerDraft.plugins.map((b) => b.plugin_id));
    return plugins.filter((p) => !attached.has(p.id));
  }, [drawerDraft, plugins]);

  return (
    <div className="mx-auto max-w-6xl space-y-4">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-base font-semibold tracking-tight text-zinc-900 dark:text-zinc-50">
            站点管理
          </h1>
          <p className="mt-0.5 text-xs text-zinc-500 dark:text-zinc-400">
            管理多个 AI API 上游站点、独立凭据/代理与按站点编排的有序插件链
          </p>
        </div>
        <button
          type="button"
          onClick={openNewDrawer}
          className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-amber-500 px-3 text-xs font-semibold text-zinc-950 hover:bg-amber-400"
        >
          <Plus className="h-3.5 w-3.5" />
          新增站点
        </button>
      </div>

      {/* Site Cards Grid */}
      {sites.length === 0 ? (
        <div className="rounded-xl border border-dashed border-zinc-300 bg-white/70 py-14 text-center dark:border-zinc-800 dark:bg-[#13161c]/60">
          <p className="text-sm font-medium text-zinc-800 dark:text-zinc-200">
            还没有配置任何上游站点
          </p>
          <p className="mt-1 text-xs text-zinc-500 dark:text-zinc-400">
            添加你的第一个中转站或官方 API 站点，即可按 /s/&lt;id&gt; 或默认入口接入
          </p>
          <button
            type="button"
            onClick={openNewDrawer}
            className="mt-4 inline-flex h-8 items-center gap-1.5 rounded-lg bg-amber-500 px-3.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400"
          >
            <Plus className="h-3.5 w-3.5" />
            立即新增站点
          </button>
        </div>
      ) : (
        <div className="grid grid-cols-1 gap-3.5 md:grid-cols-2">
          {sites.map((site) => {
            const isActive = site.id === activeSiteId;
            const probe = probeResults[site.id];
            const routeUrl = `${normalizedProxy}/s/${site.id}`;
            const enabledPluginsCount = site.plugins.filter((p) => p.enabled).length;

            return (
              <div
                key={site.id}
                className={`flex flex-col justify-between rounded-xl border bg-white p-4 transition-all dark:bg-[#13161c] ${
                  isActive
                    ? "border-amber-500/50 shadow-[0_0_24px_rgba(245,158,11,0.08)] dark:border-amber-400/40"
                    : "border-zinc-200/90 hover:border-zinc-300 dark:border-[#242936] dark:hover:border-[#32394b]"
                }`}
              >
                <div className="space-y-3">
                  {/* Top row */}
                  <div className="flex items-start justify-between gap-3">
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-50">
                          {site.name}
                        </h3>
                        <span className="font-mono text-[11px] text-zinc-400 dark:text-zinc-500">
                          #{site.id}
                        </span>
                        {isActive && (
                          <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/18 px-2 py-0.5 text-[10px] font-semibold text-amber-700 dark:text-amber-300">
                            <Star className="h-2.5 w-2.5 fill-current" />
                            默认站点
                          </span>
                        )}
                      </div>
                      <p
                        className="mt-1 truncate font-mono text-xs text-zinc-500 dark:text-zinc-400"
                        title={site.base_url}
                      >
                        {site.base_url}
                      </p>
                    </div>

                    <button
                      type="button"
                      onClick={() => openEditDrawer(site)}
                      className="inline-flex h-7 shrink-0 items-center gap-1 rounded-md border border-zinc-200 bg-zinc-50 px-2.5 text-xs font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 dark:border-zinc-700/80 dark:bg-zinc-800/60 dark:text-zinc-200 dark:hover:text-amber-300"
                    >
                      <Edit3 className="h-3 w-3" />
                      编辑
                    </button>
                  </div>

                  {/* Badges */}
                  <div className="flex flex-wrap items-center gap-1.5">
                    {site.protocols.map((proto) => (
                      <span
                        key={proto}
                        className={`rounded border px-1.5 py-0.5 font-mono text-[10px] font-medium ${protocolBadgeClass(
                          proto
                        )}`}
                      >
                        {protocolLabel(proto)}
                      </span>
                    ))}

                    <span className="inline-flex items-center gap-1 rounded border border-zinc-200 bg-zinc-50 px-1.5 py-0.5 text-[10px] text-zinc-600 dark:border-zinc-700/80 dark:bg-zinc-800/60 dark:text-zinc-300">
                      <KeyRound className="h-2.5 w-2.5 text-amber-500" />
                      {site.auth_mode === "use_site_key"
                        ? site.api_key_masked
                          ? `站点密钥 (${site.api_key_masked})`
                          : "站点密钥（未填）"
                        : "透传客户端密钥"}
                    </span>

                    <span className="inline-flex items-center gap-1 rounded border border-zinc-200 bg-zinc-50 px-1.5 py-0.5 text-[10px] text-zinc-600 dark:border-zinc-700/80 dark:bg-zinc-800/60 dark:text-zinc-300">
                      <Puzzle className="h-2.5 w-2.5 text-amber-500" />
                      {enabledPluginsCount}/{site.plugins.length} 插件
                    </span>

                    {site.proxy_url && (
                      <span
                        className="inline-flex max-w-[180px] items-center gap-1 truncate rounded border border-zinc-200 bg-zinc-50 px-1.5 py-0.5 font-mono text-[10px] text-zinc-600 dark:border-zinc-700/80 dark:bg-zinc-800/60 dark:text-zinc-300"
                        title={`独立代理：${site.proxy_url}`}
                      >
                        <Globe className="h-2.5 w-2.5 shrink-0 text-sky-500" />
                        <span className="truncate">{site.proxy_url}</span>
                      </span>
                    )}
                  </div>

                  {/* Route Copy Strip */}
                  <div className="flex items-center justify-between gap-2 rounded-lg border border-zinc-200/80 bg-zinc-50/70 px-2.5 py-1.5 dark:border-[#242936] dark:bg-[#0f1218]">
                    <span className="truncate font-mono text-[11px] text-zinc-600 dark:text-zinc-300">
                      {routeUrl}
                    </span>
                    <button
                      type="button"
                      onClick={() => void handleCopySiteUrl(site)}
                      className="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-[11px] font-medium text-amber-700 hover:bg-amber-500/10 dark:text-amber-300"
                    >
                      {copiedId === site.id ? (
                        <>
                          <Check className="h-3 w-3 text-emerald-500" />
                          已复制
                        </>
                      ) : (
                        <>
                          <Copy className="h-3 w-3" />
                          复制 /s/{site.id}
                        </>
                      )}
                    </button>
                  </div>

                  {/* Probe Result Pill */}
                  {probe && (
                    <div
                      className={`flex items-center justify-between rounded-lg border px-2.5 py-1.5 text-[11px] ${
                        probe.ok
                          ? "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
                          : "border-rose-500/30 bg-rose-500/10 text-rose-700 dark:text-rose-300"
                      }`}
                    >
                      <span className="truncate">
                        {probe.ok
                          ? `连通正常 (HTTP ${probe.status})`
                          : probe.error || `HTTP ${probe.status ?? "错误"}`}
                      </span>
                      <span className="ml-2 shrink-0 font-mono font-semibold tabular-nums">
                        {probe.latencyMs}ms
                      </span>
                    </div>
                  )}
                </div>

                {/* Footer Actions */}
                <div className="mt-4 flex items-center justify-between gap-2 border-t border-zinc-200/70 pt-3 dark:border-[#1f2430]">
                  <button
                    type="button"
                    disabled={probingId === site.id}
                    onClick={() => void handleProbe(site)}
                    className="inline-flex h-7 items-center gap-1 rounded-md border border-zinc-200 bg-white px-2.5 text-[11px] font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 disabled:opacity-50 dark:border-zinc-700/80 dark:bg-[#161a22] dark:text-zinc-300 dark:hover:text-amber-300"
                  >
                    {probingId === site.id ? (
                      <Loader2 className="h-3 w-3 animate-spin" />
                    ) : (
                      <Radar className="h-3 w-3" />
                    )}
                    连通性测试
                  </button>

                  {!isActive ? (
                    <button
                      type="button"
                      disabled={activatingId === site.id}
                      onClick={() => void handleActivate(site)}
                      className="inline-flex h-7 items-center gap-1 rounded-md bg-amber-500/15 px-2.5 text-[11px] font-semibold text-amber-700 hover:bg-amber-500/25 disabled:opacity-50 dark:text-amber-300"
                    >
                      {activatingId === site.id ? (
                        <Loader2 className="h-3 w-3 animate-spin" />
                      ) : (
                        <Star className="h-3 w-3" />
                      )}
                      设为默认站点
                    </button>
                  ) : (
                    <span className="text-[11px] text-zinc-400 dark:text-zinc-500">
                      当前默认路由生效中
                    </span>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}

      {/* Slide-Over Site Editor Drawer */}
      {drawerDraft && (
        <div
          className="fixed inset-0 z-40 flex justify-end bg-black/45 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label={drawerDraft.isNew ? "新增站点" : "编辑站点"}
        >
          <div className="flex h-full w-full max-w-2xl flex-col border-l border-zinc-200 bg-white shadow-2xl dark:border-[#242936] dark:bg-[#12151c]">
            {/* Drawer Header */}
            <div className="flex items-center justify-between border-b border-zinc-200 px-5 py-3.5 dark:border-[#242936]">
              <div>
                <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-50">
                  {drawerDraft.isNew ? "新增上游站点" : `编辑站点 · ${drawerDraft.name}`}
                </h2>
                <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
                  配置基础连接信息、鉴权模式、以及按顺序执行的站点插件链
                </p>
              </div>
              <button
                type="button"
                onClick={() => setDrawerDraft(null)}
                className="rounded-md p-1 text-zinc-400 hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            {/* Drawer Body */}
            <div className="flex-1 space-y-5 overflow-y-auto px-5 py-4">
              {/* Basic Info */}
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                <div className="space-y-1">
                  <label className="text-xs font-medium text-zinc-800 dark:text-zinc-200">
                    站点 ID (路由标识)
                  </label>
                  <input
                    type="text"
                    disabled={!drawerDraft.isNew}
                    value={drawerDraft.id}
                    onChange={(e) =>
                      setDrawerDraft((prev) =>
                        prev ? { ...prev, id: e.target.value } : prev
                      )
                    }
                    placeholder="例如 anyrouter"
                    className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 disabled:bg-zinc-100 disabled:text-zinc-500 focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-100 dark:disabled:bg-zinc-900"
                  />
                </div>

                <div className="space-y-1">
                  <label className="text-xs font-medium text-zinc-800 dark:text-zinc-200">
                    站点名称
                  </label>
                  <input
                    type="text"
                    value={drawerDraft.name}
                    onChange={(e) =>
                      setDrawerDraft((prev) =>
                        prev ? { ...prev, name: e.target.value } : prev
                      )
                    }
                    placeholder="例如 AnyRouter 主站"
                    className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 text-xs text-zinc-900 focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-100"
                  />
                </div>

                <div className="space-y-1 sm:col-span-2">
                  <label className="text-xs font-medium text-zinc-800 dark:text-zinc-200">
                    上游 Base URL
                  </label>
                  <input
                    type="url"
                    value={drawerDraft.base_url}
                    onChange={(e) =>
                      setDrawerDraft((prev) =>
                        prev ? { ...prev, base_url: e.target.value } : prev
                      )
                    }
                    placeholder="https://anyrouter.top"
                    className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-100"
                  />
                </div>
              </div>

              {/* Protocols */}
              <div className="space-y-1.5">
                <span className="text-xs font-medium text-zinc-800 dark:text-zinc-200">
                  支持协议
                </span>
                <div className="flex flex-wrap gap-2">
                  {ALL_PROTOCOLS.map((proto) => {
                    const checked = drawerDraft.protocols.includes(proto);
                    return (
                      <button
                        key={proto}
                        type="button"
                        onClick={() =>
                          setDrawerDraft((prev) => {
                            if (!prev) return prev;
                            const has = prev.protocols.includes(proto);
                            return {
                              ...prev,
                              protocols: has
                                ? prev.protocols.filter((p) => p !== proto)
                                : [...prev.protocols, proto],
                            };
                          })
                        }
                        className={`rounded-md border px-2.5 py-1 font-mono text-xs font-medium transition-colors ${
                          checked
                            ? "border-amber-500/60 bg-amber-500/15 text-amber-800 dark:text-amber-200"
                            : "border-zinc-200 bg-zinc-50 text-zinc-500 hover:text-zinc-800 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-400"
                        }`}
                      >
                        {protocolLabel(proto)}
                      </button>
                    );
                  })}
                </div>
              </div>

              {/* Auth Mode & API Key */}
              <div className="space-y-3 rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3.5 dark:border-[#242936] dark:bg-[#0f1218]">
                <div className="space-y-1.5">
                  <span className="text-xs font-medium text-zinc-800 dark:text-zinc-200">
                    上游鉴权方式
                  </span>
                  <div className="grid grid-cols-2 gap-2">
                    {(
                      [
                        {
                          value: "passthrough",
                          title: "透传客户端密钥",
                          desc: "原样转发客户端发送的 API Key",
                        },
                        {
                          value: "use_site_key",
                          title: "使用站点内置密钥",
                          desc: "由萤火自动注入站点保存的密钥",
                        },
                      ] as const
                    ).map((opt) => (
                      <button
                        key={opt.value}
                        type="button"
                        onClick={() =>
                          setDrawerDraft((prev) =>
                            prev ? { ...prev, auth_mode: opt.value } : prev
                          )
                        }
                        className={`rounded-lg border p-2.5 text-left transition-colors ${
                          drawerDraft.auth_mode === opt.value
                            ? "border-amber-500/60 bg-amber-500/10"
                            : "border-zinc-200 bg-white hover:border-zinc-300 dark:border-zinc-800 dark:bg-[#13161c]"
                        }`}
                      >
                        <p className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                          {opt.title}
                        </p>
                        <p className="mt-0.5 text-[11px] text-zinc-500 dark:text-zinc-400">
                          {opt.desc}
                        </p>
                      </button>
                    ))}
                  </div>
                </div>

                <div className="space-y-1.5">
                  <div className="flex items-center justify-between">
                    <label className="text-xs font-medium text-zinc-800 dark:text-zinc-200">
                      站点 API Key
                    </label>
                    {drawerDraft.has_api_key && !drawerDraft.clear_api_key && (
                      <div className="flex items-center gap-2">
                        <span className="font-mono text-[11px] text-emerald-600 dark:text-emerald-400">
                          已保存：{drawerDraft.api_key_masked}
                        </span>
                        <button
                          type="button"
                          onClick={() =>
                            setDrawerDraft((prev) =>
                              prev
                                ? { ...prev, clear_api_key: true, api_key_input: "" }
                                : prev
                            )
                          }
                          className="text-[11px] text-rose-600 hover:underline dark:text-rose-400"
                        >
                          清除密钥
                        </button>
                      </div>
                    )}
                    {drawerDraft.clear_api_key && (
                      <span className="text-[11px] text-amber-600 dark:text-amber-400">
                        保存后将清除现有密钥
                      </span>
                    )}
                  </div>
                  <input
                    type="password"
                    value={drawerDraft.api_key_input}
                    onChange={(e) =>
                      setDrawerDraft((prev) =>
                        prev
                          ? {
                              ...prev,
                              api_key_input: e.target.value,
                              clear_api_key: false,
                            }
                          : prev
                      )
                    }
                    placeholder={
                      drawerDraft.has_api_key
                        ? "留空保持原密钥不变，或输入新密钥替换"
                        : "sk-..."
                    }
                    className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 placeholder:font-sans focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#13161c] dark:text-zinc-100"
                  />
                </div>

                <div className="space-y-1">
                  <label className="text-xs font-medium text-zinc-800 dark:text-zinc-200">
                    站点专属上游代理（可选）
                  </label>
                  <input
                    type="text"
                    value={drawerDraft.proxy_url}
                    onChange={(e) =>
                      setDrawerDraft((prev) =>
                        prev ? { ...prev, proxy_url: e.target.value } : prev
                      )
                    }
                    placeholder="留空则沿用系统默认代理，支持 http:// 或 socks5://"
                    className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 placeholder:font-sans focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#13161c] dark:text-zinc-100"
                  />
                </div>
              </div>

              {/* Ordered Site Plugin Chain */}
              <div className="space-y-2.5">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h3 className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                      站点插件执行链（按从上到下顺序执行）
                    </h3>
                    <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
                      可启停、调整执行顺序，并展开针对当前站点覆盖插件配置参数
                    </p>
                  </div>

                  {availablePluginsToAdd.length > 0 && (
                    <div className="flex items-center gap-1.5">
                      <select
                        value={pluginToAdd}
                        onChange={(e) => setPluginToAdd(e.target.value)}
                        aria-label="选择要添加的插件"
                        className="h-7 rounded-md border border-zinc-200 bg-white px-2 text-xs text-zinc-800 focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-200"
                      >
                        <option value="">选择插件...</option>
                        {availablePluginsToAdd.map((p) => (
                          <option key={p.id} value={p.id}>
                            {p.displayName || p.name} ({p.id})
                          </option>
                        ))}
                      </select>
                      <button
                        type="button"
                        disabled={!pluginToAdd}
                        onClick={() => addPluginToChain(pluginToAdd)}
                        className="inline-flex h-7 items-center gap-1 rounded-md border border-amber-500/40 bg-amber-500/15 px-2 text-xs font-medium text-amber-800 hover:bg-amber-500/25 disabled:opacity-40 dark:text-amber-300"
                      >
                        <Plus className="h-3 w-3" />
                        加入链
                      </button>
                    </div>
                  )}
                </div>

                {drawerDraft.plugins.length === 0 ? (
                  <div className="rounded-lg border border-dashed border-zinc-200 px-3 py-5 text-center text-xs text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">
                    当前站点未挂载任何插件，可从右上角下拉选择并加入执行链
                  </div>
                ) : (
                  <div className="space-y-2">
                    {drawerDraft.plugins.map((binding, idx) => {
                      const meta = pluginById.get(binding.plugin_id);
                      const isExpanded = Boolean(expandedPluginIds[binding.plugin_id]);
                      const mergedConfig: Record<string, unknown> = {
                        ...(meta?.defaultConfig ?? {}),
                        ...(meta?.globalConfig ?? {}),
                        ...(binding.config ?? {}),
                      };

                      return (
                        <div
                          key={binding.plugin_id}
                          className="overflow-hidden rounded-lg border border-zinc-200/90 bg-white dark:border-[#242936] dark:bg-[#0f1218]"
                        >
                          <div className="flex items-center justify-between gap-2 px-3 py-2">
                            <div className="flex min-w-0 flex-1 items-center gap-2">
                              <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded bg-zinc-100 font-mono text-[10px] font-semibold text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                                {idx + 1}
                              </span>

                              <button
                                type="button"
                                onClick={() =>
                                  setExpandedPluginIds((prev) => ({
                                    ...prev,
                                    [binding.plugin_id]: !prev[binding.plugin_id],
                                  }))
                                }
                                className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                              >
                                {isExpanded ? (
                                  <ChevronDown className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
                                ) : (
                                  <ChevronRight className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
                                )}
                                <span className="truncate text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                                  {meta?.displayName || binding.plugin_id}
                                </span>
                                <span className="truncate font-mono text-[10px] text-zinc-400">
                                  {binding.plugin_id}
                                </span>
                              </button>
                            </div>

                            <div className="flex shrink-0 items-center gap-1">
                              <button
                                type="button"
                                disabled={idx === 0}
                                onClick={() => movePlugin(idx, -1)}
                                title="上移"
                                className="rounded p-1 text-zinc-500 hover:bg-zinc-100 hover:text-zinc-900 disabled:opacity-30 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
                              >
                                <ArrowUp className="h-3.5 w-3.5" />
                              </button>
                              <button
                                type="button"
                                disabled={idx === drawerDraft.plugins.length - 1}
                                onClick={() => movePlugin(idx, 1)}
                                title="下移"
                                className="rounded p-1 text-zinc-500 hover:bg-zinc-100 hover:text-zinc-900 disabled:opacity-30 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
                              >
                                <ArrowDown className="h-3.5 w-3.5" />
                              </button>

                              <button
                                type="button"
                                role="switch"
                                aria-checked={binding.enabled}
                                aria-label={`站点中启用 ${binding.plugin_id}`}
                                onClick={() => togglePluginBinding(idx)}
                                className={`relative mx-1 inline-flex h-4.5 w-8 items-center rounded-full transition-colors ${
                                  binding.enabled
                                    ? "bg-amber-500"
                                    : "bg-zinc-300 dark:bg-zinc-700"
                                }`}
                              >
                                <span
                                  className={`inline-block h-3 w-3 transform rounded-full bg-white shadow transition-transform ${
                                    binding.enabled ? "translate-x-4" : "translate-x-0.5"
                                  }`}
                                />
                              </button>

                              <button
                                type="button"
                                onClick={() => removePluginBinding(idx)}
                                title="从当前站点移除"
                                className="rounded p-1 text-zinc-400 hover:bg-rose-500/10 hover:text-rose-500"
                              >
                                <Trash2 className="h-3.5 w-3.5" />
                              </button>
                            </div>
                          </div>

                          {isExpanded && (
                            <div className="border-t border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-[#1f2430] dark:bg-[#131720]">
                              {meta ? (
                                <SchemaForm
                                  schema={meta.configSchema}
                                  value={mergedConfig}
                                  onChange={(nextCfg) =>
                                    updatePluginBindingConfig(idx, nextCfg)
                                  }
                                  compact
                                />
                              ) : (
                                <p className="text-[11px] text-zinc-500">
                                  未找到插件 {binding.plugin_id} 的本地定义，保留原始 JSON 配置
                                </p>
                              )}
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            </div>

            {/* Drawer Footer */}
            <div className="flex items-center justify-between border-t border-zinc-200 bg-zinc-50/80 px-5 py-3 dark:border-[#242936] dark:bg-[#0f1218]">
              <div>
                {!drawerDraft.isNew && (
                  <button
                    type="button"
                    disabled={deleting || saving}
                    onClick={() => void handleDeleteSite()}
                    className="inline-flex h-8 items-center gap-1 rounded-lg border border-rose-500/35 bg-rose-500/10 px-3 text-xs font-medium text-rose-700 hover:bg-rose-500/20 disabled:opacity-50 dark:text-rose-300"
                  >
                    {deleting ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <Trash2 className="h-3.5 w-3.5" />
                    )}
                    删除站点
                  </button>
                )}
              </div>

              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={() => setDrawerDraft(null)}
                  className="h-8 rounded-lg border border-zinc-200 px-3 text-xs text-zinc-600 hover:bg-zinc-100 dark:border-zinc-700 dark:text-zinc-300 dark:hover:bg-zinc-800"
                >
                  取消
                </button>
                <button
                  type="button"
                  disabled={saving || deleting}
                  onClick={() => void handleSaveSite()}
                  className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-amber-500 px-4 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                >
                  {saving && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
                  保存站点
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
