import { useCallback, useEffect, useRef, useState } from "react";
import { AlertTriangle, RefreshCw } from "lucide-react";
import { defaultApiClient, type FireflyApiClient } from "./api/client";
import { Layout } from "./components/Layout";
import { ToastStack, type NotifyFn, type ToastItem, type ToastKind } from "./components/Toast";
import { LivePage } from "./pages/LivePage";
import { LogsPage } from "./pages/LogsPage";
import { PluginsPage } from "./pages/PluginsPage";
import { SettingsPage } from "./pages/SettingsPage";
import { SitesPage } from "./pages/SitesPage";
import type {
  LivePluginUpdateCheckEvent,
  LiveRequest,
  NavTab,
  PluginSummaryDto,
  SitePublicView,
  SystemInfo,
  SystemMetrics,
  ThemeMode,
} from "./types";

const THEME_STORAGE_KEY = "firefly.theme";

function loadInitialTheme(): ThemeMode {
  try {
    const raw = window.localStorage.getItem(THEME_STORAGE_KEY);
    if (raw === "light" || raw === "dark" || raw === "system") {
      return raw;
    }
  } catch {
    // ignore
  }
  return "system";
}

function applyThemeToDocument(mode: ThemeMode): void {
  if (typeof document === "undefined") return;
  const prefersDark =
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-color-scheme: dark)").matches;
  const isDark = mode === "dark" || (mode === "system" && prefersDark);
  document.documentElement.classList.toggle("dark", isDark);
}

export interface AppProps {
  api?: FireflyApiClient;
}

export function App({ api = defaultApiClient }: AppProps) {
  const [activeTab, setActiveTab] = useState<NavTab>("live");
  const [theme, setTheme] = useState<ThemeMode>(loadInitialTheme);
  const [connected, setConnected] = useState(false);
  const [connectionError, setConnectionError] = useState<string | null>(null);

  const [systemInfo, setSystemInfo] = useState<SystemInfo | null>(null);
  const [metrics, setMetrics] = useState<SystemMetrics | null>(null);
  const [sites, setSites] = useState<SitePublicView[]>([]);
  const [activeSiteId, setActiveSiteId] = useState<string | null>(null);
  const [proxyUrl, setProxyUrl] = useState("http://127.0.0.1:17890");
  const [plugins, setPlugins] = useState<PluginSummaryDto[]>([]);
  const [liveRequests, setLiveRequests] = useState<LiveRequest[]>([]);

  // Toast stack
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const toastIdRef = useRef(1);

  // Plugin update SSE listener registry
  const pluginUpdateListenersRef = useRef<
    Set<(ev: LivePluginUpdateCheckEvent) => void>
  >(new Set());
  const disconnectTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const clearDisconnectTimer = useCallback(() => {
    if (disconnectTimerRef.current !== null) {
      clearTimeout(disconnectTimerRef.current);
      disconnectTimerRef.current = null;
    }
  }, []);

  const notify: NotifyFn = useCallback((message: string, kind: ToastKind = "info") => {
    const id = toastIdRef.current++;
    setToasts((prev) => [...prev.slice(-3), { id, kind, message }]);
    setTimeout(() => {
      setToasts((prev) => prev.filter((t) => t.id !== id));
    }, 3600);
  }, []);

  const dismissToast = useCallback((id: number) => {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  // Theme application + system preference subscription
  useEffect(() => {
    applyThemeToDocument(theme);
    try {
      window.localStorage.setItem(THEME_STORAGE_KEY, theme);
    } catch {
      // ignore
    }

    if (theme !== "system" || typeof window.matchMedia !== "function") {
      return;
    }
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const listener = () => applyThemeToDocument("system");
    mq.addEventListener("change", listener);
    return () => mq.removeEventListener("change", listener);
  }, [theme]);

  const refreshSites = useCallback(async () => {
    const res = await api.listSites();
    setSites(res.sites);
    setActiveSiteId(res.activeSiteId);
    if (res.proxyUrl) {
      setProxyUrl(res.proxyUrl);
    }
  }, [api]);

  const refreshMetrics = useCallback(async () => {
    const m = await api.getSystemMetrics();
    setMetrics(m);
  }, [api]);

  const refreshOverview = useCallback(async () => {
    try {
      const [info, m, sitesRes, pluginList] = await Promise.all([
        api.getSystemInfo(),
        api.getSystemMetrics(),
        api.listSites(),
        api.listPlugins(),
      ]);
      setSystemInfo(info);
      setMetrics(m);
      setSites(sitesRes.sites);
      setActiveSiteId(sitesRes.activeSiteId);
      setProxyUrl(sitesRes.proxyUrl || info.proxyUrl);
      setPlugins(pluginList);
      clearDisconnectTimer();
      setConnected(true);
      setConnectionError(null);
    } catch (err: unknown) {
      clearDisconnectTimer();
      setConnected(false);
      setConnectionError(
        err instanceof Error ? err.message : "无法连接到本地 Firefly Control API"
      );
    }
  }, [api, clearDisconnectTimer]);

  // Initial bootstrap
  useEffect(() => {
    void refreshOverview();
  }, [refreshOverview]);

  // Live SSE subscription
  useEffect(() => {
    const unsubscribe = api.subscribeLiveStream({
      onConnectionChange: (isUp) => {
        if (isUp) {
          clearDisconnectTimer();
          setConnected(true);
          setConnectionError(null);
        } else if (disconnectTimerRef.current === null) {
          disconnectTimerRef.current = setTimeout(() => {
            disconnectTimerRef.current = null;
            setConnected(false);
            setConnectionError(
              (prev) => prev ?? "实时事件流已断开，正在尝试重新连接"
            );
          }, 2500);
        }
      },
      onSnapshot: (snap) => {
        setLiveRequests(snap.requests);
      },
      onEvent: (ev) => {
        if (ev.event === "started") {
          setLiveRequests((prev) => {
            const exists = prev.some(
              (r) => r.request_id === ev.data.request.request_id
            );
            return exists
              ? prev.map((r) =>
                  r.request_id === ev.data.request.request_id ? ev.data.request : r
                )
              : [...prev, ev.data.request];
          });
        } else if (ev.event === "updated") {
          setLiveRequests((prev) => {
            const exists = prev.some(
              (r) => r.request_id === ev.data.request.request_id
            );
            return exists
              ? prev.map((r) =>
                  r.request_id === ev.data.request.request_id ? ev.data.request : r
                )
              : [...prev, ev.data.request];
          });
        } else if (ev.event === "finished") {
          setLiveRequests((prev) =>
            prev.filter((r) => r.request_id !== ev.data.request_id)
          );
          void refreshMetrics().catch(() => {});
        }
      },
      onPluginUpdateCheck: (ev) => {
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
        for (const listener of pluginUpdateListenersRef.current) {
          listener(ev);
        }
      },
    });

    return () => {
      clearDisconnectTimer();
      unsubscribe();
    };
  }, [api, refreshMetrics, clearDisconnectTimer]);

  // Periodic lightweight metrics refresh while viewing Live tab
  useEffect(() => {
    if (activeTab !== "live") return;
    const timer = setInterval(() => {
      void refreshMetrics().catch(() => {});
    }, 5000);
    return () => clearInterval(timer);
  }, [activeTab, refreshMetrics]);

  const subscribePluginUpdates = useCallback(
    (listener: (ev: LivePluginUpdateCheckEvent) => void) => {
      pluginUpdateListenersRef.current.add(listener);
      return () => {
        pluginUpdateListenersRef.current.delete(listener);
      };
    },
    []
  );

  const handleRetryNow = async (requestId: string) => {
    try {
      await api.retryNow(requestId);
      notify("已触发立即重试", "success");
    } catch (err: unknown) {
      notify(
        `立即重试失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    }
  };

  const handleCancelRequest = async (requestId: string) => {
    try {
      await api.cancelLiveRequest(requestId);
      notify("已中止该请求", "info");
    } catch (err: unknown) {
      notify(
        `中止请求失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    }
  };

  const retryingCount = liveRequests.filter((r) => r.phase === "retrying").length;
  const pluginUpdatesCount = plugins.filter((p) => p.updateStatus?.hasUpdate).length;

  return (
    <>
      <Layout
        activeTab={activeTab}
        onSelectTab={setActiveTab}
        theme={theme}
        onChangeTheme={setTheme}
        connected={connected}
        proxyUrl={proxyUrl}
        version={systemInfo?.version}
        activeCount={liveRequests.length}
        retryingCount={retryingCount}
        pluginUpdatesCount={pluginUpdatesCount}
      >
        {connectionError && !connected && (
          <div className="mx-auto mb-4 flex max-w-6xl items-center justify-between gap-3 rounded-xl border border-rose-500/35 bg-rose-500/10 px-4 py-2.5 text-xs text-rose-700 dark:text-rose-200">
            <div className="flex items-center gap-2">
              <AlertTriangle className="h-4 w-4 shrink-0 text-rose-500" />
              <span>
                尚未连接到本地萤火内核 ({connectionError})。请确认 Firefly 守护进程已启动，或在浏览器开发模式下配置 VITE_CONTROL_TOKEN。
              </span>
            </div>
            <button
              type="button"
              onClick={() => void refreshOverview()}
              className="inline-flex h-7 shrink-0 items-center gap-1 rounded-md border border-rose-500/40 bg-white/80 px-2.5 text-xs font-medium text-rose-700 hover:bg-white dark:bg-rose-950/50 dark:text-rose-200"
            >
              <RefreshCw className="h-3 w-3" />
              重新连接
            </button>
          </div>
        )}

        {activeTab === "live" && (
          <LivePage
            systemInfo={systemInfo}
            metrics={metrics}
            sites={sites}
            activeSiteId={activeSiteId}
            proxyUrl={proxyUrl}
            liveRequests={liveRequests}
            onRetryNow={handleRetryNow}
            onCancelRequest={handleCancelRequest}
            onRefresh={refreshOverview}
            onNotify={notify}
          />
        )}

        {activeTab === "sites" && (
          <SitesPage
            api={api}
            sites={sites}
            activeSiteId={activeSiteId}
            proxyUrl={proxyUrl}
            plugins={plugins}
            onRefreshSites={refreshSites}
            onNotify={notify}
          />
        )}

        {activeTab === "plugins" && (
          <PluginsPage
            api={api}
            onNotify={notify}
            subscribePluginUpdates={subscribePluginUpdates}
            onPluginsChanged={setPlugins}
          />
        )}

        {activeTab === "logs" && (
          <LogsPage api={api} sites={sites} onNotify={notify} />
        )}

        {activeTab === "settings" && (
          <SettingsPage
            api={api}
            onNotify={notify}
            onSystemReloaded={refreshOverview}
          />
        )}
      </Layout>

      <ToastStack toasts={toasts} onDismiss={dismissToast} />
    </>
  );
}

export default App;
