import { useCallback, useEffect, useRef, useState } from "react";
import { AlertTriangle, RefreshCw } from "lucide-react";
import { defaultApiClient, type FireflyApiClient } from "./api/client";
import {
  checkAppUpdate,
  getAppUpdateState,
  installAppUpdate,
  isDesktopUpdaterAvailable,
} from "./api/updater";
import { Layout } from "./components/Layout";
import { ToastStack, type NotifyFn, type ToastItem, type ToastKind } from "./components/Toast";
import { LivePage } from "./pages/LivePage";
import { LogsPage } from "./pages/LogsPage";
import { PluginsPage } from "./pages/PluginsPage";
import { SettingsPage } from "./pages/SettingsPage";
import { SitesPage } from "./pages/SitesPage";
import type {
  AppUpdateSnapshot,
  LivePluginUpdateCheckEvent,
  LiveRequest,
  LogsTerminalDrilldown,
  NavTab,
  PluginSummaryDto,
  SitePublicView,
  SystemInfo,
  SystemMetrics,
  TerminalTaskSort,
  TerminalTaskSummary,
  TerminalTaskWindow,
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
  const [terminalTasks, setTerminalTasks] = useState<TerminalTaskSummary[]>([]);
  const [activeTerminals, setActiveTerminals] = useState(0);
  const [terminalTasksLoading, setTerminalTasksLoading] = useState(false);
  const [terminalWindow, setTerminalWindow] = useState<TerminalTaskWindow>("today");
  const [terminalSort, setTerminalSort] = useState<TerminalTaskSort>("span_desc");
  const [logsDrilldown, setLogsDrilldown] = useState<LogsTerminalDrilldown | null>(
    null
  );
  const [desktopUpdaterAvailable] = useState<boolean>(() =>
    isDesktopUpdaterAvailable()
  );
  const [appUpdate, setAppUpdate] = useState<AppUpdateSnapshot | null>(null);
  const lastTrayCheckSeqRef = useRef(0);

  // Toast stack
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const toastIdRef = useRef(1);

  // Plugin update SSE listener registry
  const pluginUpdateListenersRef = useRef<
    Set<(ev: LivePluginUpdateCheckEvent) => void>
  >(new Set());
  const disconnectTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const terminalWindowRef = useRef<TerminalTaskWindow>(terminalWindow);
  const terminalSortRef = useRef<TerminalTaskSort>(terminalSort);
  const terminalTasksSeqRef = useRef(0);
  const terminalTasksDebounceRef = useRef<ReturnType<typeof setTimeout> | null>(
    null
  );
  const terminalParamsMountedRef = useRef(false);

  const clearDisconnectTimer = useCallback(() => {
    if (disconnectTimerRef.current !== null) {
      clearTimeout(disconnectTimerRef.current);
      disconnectTimerRef.current = null;
    }
  }, []);

  const clearTerminalTasksDebounce = useCallback(() => {
    if (terminalTasksDebounceRef.current !== null) {
      clearTimeout(terminalTasksDebounceRef.current);
      terminalTasksDebounceRef.current = null;
    }
  }, []);

  useEffect(() => {
    terminalWindowRef.current = terminalWindow;
  }, [terminalWindow]);

  useEffect(() => {
    terminalSortRef.current = terminalSort;
  }, [terminalSort]);

  useEffect(() => {
    return () => {
      terminalTasksSeqRef.current += 1;
      clearTerminalTasksDebounce();
    };
  }, [clearTerminalTasksDebounce]);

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

  const refreshTerminalTasks = useCallback(
    async (
      windowOverride?: TerminalTaskWindow,
      sortOverride?: TerminalTaskSort
    ) => {
      const reqSeq = ++terminalTasksSeqRef.current;
      const win = windowOverride ?? terminalWindowRef.current;
      const sort = sortOverride ?? terminalSortRef.current;
      setTerminalTasksLoading(true);
      try {
        const res = await api.getTerminalTasks({
          window: win,
          sort,
          limit: 30,
        });
        if (reqSeq !== terminalTasksSeqRef.current) return;
        setTerminalTasks(res.items);
        setActiveTerminals(res.activeTerminals);
      } finally {
        if (reqSeq === terminalTasksSeqRef.current) {
          setTerminalTasksLoading(false);
        }
      }
    },
    [api]
  );

  const scheduleTerminalTasksRefresh = useCallback(() => {
    clearTerminalTasksDebounce();
    terminalTasksDebounceRef.current = setTimeout(() => {
      terminalTasksDebounceRef.current = null;
      void refreshTerminalTasks().catch(() => {});
    }, 300);
  }, [clearTerminalTasksDebounce, refreshTerminalTasks]);

  const refreshOverview = useCallback(async () => {
    try {
      const [info, m, sitesRes, pluginList] = await Promise.all([
        api.getSystemInfo(),
        api.getSystemMetrics(),
        api.listSites(),
        api.listPlugins(),
        refreshTerminalTasks().catch(() => {}),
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
  }, [api, clearDisconnectTimer, refreshTerminalTasks]);

  // Initial bootstrap
  useEffect(() => {
    void refreshOverview();
  }, [refreshOverview]);

  const applyAppUpdateSnapshot = useCallback((snap: AppUpdateSnapshot | null) => {
    if (!snap) return;
    setAppUpdate(snap);
    if (snap.trayCheckSeq > lastTrayCheckSeqRef.current) {
      lastTrayCheckSeqRef.current = snap.trayCheckSeq;
      setActiveTab("settings");
    }
  }, []);

  const refreshAppUpdateState = useCallback(async () => {
    if (!desktopUpdaterAvailable) return;
    try {
      const snap = await getAppUpdateState();
      applyAppUpdateSnapshot(snap);
    } catch {
      // ignore transient IPC error
    }
  }, [desktopUpdaterAvailable, applyAppUpdateSnapshot]);

  // Initial desktop updater snapshot + sync on window focus (e.g. tray "检查更新")
  useEffect(() => {
    if (!desktopUpdaterAvailable) return;
    void refreshAppUpdateState();

    const onFocus = () => {
      void refreshAppUpdateState();
    };
    window.addEventListener("focus", onFocus);
    return () => {
      window.removeEventListener("focus", onFocus);
    };
  }, [desktopUpdaterAvailable, refreshAppUpdateState]);

  // Poll updater snapshot only while a startup/manual check or download is active
  const appUpdateStatus = appUpdate?.status ?? "idle";
  useEffect(() => {
    if (!desktopUpdaterAvailable) return;
    if (appUpdateStatus === "downloading" || appUpdateStatus === "installing") {
      const timer = setInterval(() => {
        void refreshAppUpdateState();
      }, 250);
      return () => clearInterval(timer);
    }
    if (appUpdateStatus === "idle" || appUpdateStatus === "checking") {
      let ticks = 0;
      const timer = setInterval(() => {
        ticks += 1;
        void refreshAppUpdateState();
        if (ticks >= 10) {
          clearInterval(timer);
        }
      }, 2000);
      return () => clearInterval(timer);
    }
  }, [desktopUpdaterAvailable, appUpdateStatus, refreshAppUpdateState]);

  const handleCheckAppUpdate = useCallback(async () => {
    if (!desktopUpdaterAvailable) return;
    setAppUpdate((prev) =>
      prev
        ? { ...prev, status: "checking", error: null }
        : {
            status: "checking",
            currentVersion: systemInfo?.version ?? "0.1.0",
            latestVersion: null,
            releaseNotes: null,
            releaseDate: null,
            checkedAt: null,
            downloadedBytes: 0,
            totalBytes: null,
            error: null,
            trayCheckSeq: lastTrayCheckSeqRef.current,
          }
    );
    try {
      const snap = await checkAppUpdate();
      applyAppUpdateSnapshot(snap);
      if (snap?.status === "available" && snap.latestVersion) {
        notify(`发现新版本 v${snap.latestVersion}`, "info");
      } else if (snap?.status === "up_to_date") {
        notify(`当前已是最新版本 v${snap.currentVersion}`, "success");
      } else if (snap?.status === "error" && snap.error) {
        notify(`检查更新失败：${snap.error}`, "error");
      }
    } catch (err: unknown) {
      notify(
        `检查更新失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
      void refreshAppUpdateState();
    }
  }, [
    desktopUpdaterAvailable,
    systemInfo?.version,
    applyAppUpdateSnapshot,
    notify,
    refreshAppUpdateState,
  ]);

  const handleInstallAppUpdate = useCallback(async () => {
    if (!desktopUpdaterAvailable) return;
    try {
      const snap = await installAppUpdate();
      applyAppUpdateSnapshot(snap);
      if (snap?.status === "downloading") {
        notify("开始下载更新包，校验完成后将自动安装重启", "info");
      }
    } catch (err: unknown) {
      notify(
        `启动更新安装失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
      void refreshAppUpdateState();
    }
  }, [
    desktopUpdaterAvailable,
    applyAppUpdateSnapshot,
    notify,
    refreshAppUpdateState,
  ]);

  // Refresh terminal tasks whenever window or sort changes
  useEffect(() => {
    if (!terminalParamsMountedRef.current) {
      terminalParamsMountedRef.current = true;
      return;
    }
    void refreshTerminalTasks(terminalWindow, terminalSort).catch(() => {});
  }, [terminalWindow, terminalSort, refreshTerminalTasks]);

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
          scheduleTerminalTasksRefresh();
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
          scheduleTerminalTasksRefresh();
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
      clearTerminalTasksDebounce();
      unsubscribe();
    };
  }, [
    api,
    refreshMetrics,
    clearDisconnectTimer,
    clearTerminalTasksDebounce,
    scheduleTerminalTasksRefresh,
  ]);

  // Periodic lightweight metrics & terminal tasks refresh while viewing Live tab
  useEffect(() => {
    if (activeTab !== "live") return;
    const timer = setInterval(() => {
      void refreshMetrics().catch(() => {});
      void refreshTerminalTasks().catch(() => {});
    }, 5000);
    return () => clearInterval(timer);
  }, [activeTab, refreshMetrics, refreshTerminalTasks]);

  const handleInspectTerminalTask = useCallback((task: TerminalTaskSummary) => {
    setLogsDrilldown({
      terminalKey: task.terminal_key,
      label: task.client_title,
      since: task.started_at,
      until: task.is_active ? undefined : task.last_active_at,
    });
    setActiveTab("logs");
  }, []);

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
  const hasAppUpdate =
    appUpdate !== null &&
    (appUpdate.status === "available" ||
      appUpdate.status === "downloading" ||
      appUpdate.status === "installing") &&
    Boolean(appUpdate.latestVersion);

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
        hasAppUpdate={hasAppUpdate}
        latestAppVersion={appUpdate?.latestVersion ?? null}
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
            terminalTasks={terminalTasks}
            activeTerminals={activeTerminals}
            terminalTasksLoading={terminalTasksLoading}
            terminalWindow={terminalWindow}
            terminalSort={terminalSort}
            onChangeTerminalWindow={setTerminalWindow}
            onChangeTerminalSort={setTerminalSort}
            onInspectTerminalTask={handleInspectTerminalTask}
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
          <LogsPage
            api={api}
            sites={sites}
            onNotify={notify}
            terminalDrilldown={logsDrilldown}
            onClearTerminalDrilldown={() => setLogsDrilldown(null)}
          />
        )}

        {activeTab === "settings" && (
          <SettingsPage
            api={api}
            onNotify={notify}
            onSystemReloaded={refreshOverview}
            appVersion={systemInfo?.version}
            appUpdate={appUpdate}
            desktopUpdaterAvailable={desktopUpdaterAvailable}
            onCheckAppUpdate={handleCheckAppUpdate}
            onInstallAppUpdate={handleInstallAppUpdate}
          />
        )}
      </Layout>

      <ToastStack toasts={toasts} onDismiss={dismissToast} />
    </>
  );
}

export default App;
