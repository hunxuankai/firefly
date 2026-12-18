import type {
  ApiErrorEnvelope,
  CreateSitePayload,
  LivePluginUpdateCheckEvent,
  LiveSseEvent,
  LiveStatusSnapshot,
  LogsQueryParams,
  PluginDetailDto,
  PluginSummaryDto,
  PluginUpdateStatusDto,
  ReloadSystemResponse,
  ReplayResponse,
  RequestLogRow,
  RequestTrace,
  RuntimeConnectionInfo,
  SiteProbeResult,
  SitePublicView,
  SitesListResponse,
  SystemInfo,
  SystemMetrics,
  SystemSettings,
  TerminalTaskSort,
  TerminalTasksResponse,
  TerminalTaskWindow,
  UpdateSettingsPayload,
  UpdateSitePayload,
} from "../types";

export class ControlApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly details?: unknown;

  constructor(status: number, code: string, message: string, details?: unknown) {
    super(message);
    this.name = "ControlApiError";
    this.status = status;
    this.code = code;
    this.details = details;
  }
}

interface RawRuntimeShape {
  controlPort?: number;
  control_port?: number;
  proxyPort?: number;
  proxy_port?: number;
  proxyHost?: string;
  proxy_host?: string;
  token?: string;
}

declare global {
  interface Window {
    __FIREFLY_RUNTIME__?: RawRuntimeShape;
    __TAURI_INTERNALS__?: {
      invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
    };
  }
}

function normalizeRuntime(raw: RawRuntimeShape | null | undefined): RuntimeConnectionInfo | null {
  if (!raw) return null;
  const controlPort = Number(raw.controlPort ?? raw.control_port);
  const proxyPort = Number(raw.proxyPort ?? raw.proxy_port ?? 17890);
  const token = String(raw.token ?? "").trim();
  if (!Number.isFinite(controlPort) || controlPort <= 0) {
    return null;
  }
  return {
    controlPort,
    proxyPort: Number.isFinite(proxyPort) && proxyPort > 0 ? proxyPort : 17890,
    proxyHost: raw.proxyHost ?? raw.proxy_host ?? "127.0.0.1",
    token,
  };
}

export async function discoverRuntimeInfo(): Promise<RuntimeConnectionInfo> {
  if (typeof window !== "undefined") {
    // 1. Tauri 2 native invoke via injected __TAURI_INTERNALS__ (no hard dependency on @tauri-apps/api)
    const tauriInvoke = window.__TAURI_INTERNALS__?.invoke;
    if (typeof tauriInvoke === "function") {
      try {
        const res = await tauriInvoke<RawRuntimeShape>("get_runtime_info");
        const parsed = normalizeRuntime(res);
        if (parsed) {
          return parsed;
        }
      } catch {
        // Fall through to window global / Vite env vars
      }
    }

    // 2. Window global injection (useful for desktop bootstrapping or manual browser dev)
    const fromWindow = normalizeRuntime(window.__FIREFLY_RUNTIME__);
    if (fromWindow) {
      return fromWindow;
    }

    // 3. URL query override for quick local debugging (?controlPort=17891&token=...)
    const params = new URLSearchParams(window.location.search);
    const qPort = params.get("controlPort");
    const qToken = params.get("token");
    if (qPort || qToken) {
      const parsed = normalizeRuntime({
        controlPort: qPort ? Number(qPort) : 17891,
        proxyPort: params.get("proxyPort") ? Number(params.get("proxyPort")) : 17890,
        token: qToken ?? "",
      });
      if (parsed) {
        return parsed;
      }
    }
  }

  // 4. Vite environment variables in browser dev mode
  const env = (import.meta as unknown as { env?: Record<string, string | undefined> }).env ?? {};
  const envControlPort = Number(env.VITE_CONTROL_PORT ?? 17891);
  const envProxyPort = Number(env.VITE_PROXY_PORT ?? 17890);
  const envToken = env.VITE_CONTROL_TOKEN ?? "";

  return {
    controlPort: Number.isFinite(envControlPort) && envControlPort > 0 ? envControlPort : 17891,
    proxyPort: Number.isFinite(envProxyPort) && envProxyPort > 0 ? envProxyPort : 17890,
    proxyHost: "127.0.0.1",
    token: envToken,
  };
}

export interface LiveStreamCallbacks {
  onSnapshot?: (snapshot: LiveStatusSnapshot) => void;
  onEvent?: (event: LiveSseEvent) => void;
  onPluginUpdateCheck?: (ev: LivePluginUpdateCheckEvent) => void;
  onConnectionChange?: (connected: boolean) => void;
}

export class FireflyApiClient {
  private runtime: RuntimeConnectionInfo | null = null;
  private runtimePromise: Promise<RuntimeConnectionInfo> | null = null;

  constructor(initialRuntime?: RuntimeConnectionInfo) {
    if (initialRuntime) {
      this.runtime = initialRuntime;
    }
  }

  setRuntime(info: RuntimeConnectionInfo): void {
    this.runtime = info;
    this.runtimePromise = Promise.resolve(info);
  }

  async getRuntime(): Promise<RuntimeConnectionInfo> {
    if (this.runtime) {
      return this.runtime;
    }
    if (!this.runtimePromise) {
      this.runtimePromise = discoverRuntimeInfo().then((info) => {
        this.runtime = info;
        return info;
      });
    }
    return this.runtimePromise;
  }

  private async baseUrl(): Promise<string> {
    const rt = await this.getRuntime();
    return `http://127.0.0.1:${rt.controlPort}`;
  }

  private async request<T>(
    path: string,
    init: RequestInit = {},
    responseType: "json" | "blob" | "text" = "json"
  ): Promise<T> {
    const rt = await this.getRuntime();
    const url = `http://127.0.0.1:${rt.controlPort}${path}`;
    const headers = new Headers(init.headers);
    if (rt.token) {
      headers.set("Authorization", `Bearer ${rt.token}`);
    }
    if (init.body && !(init.body instanceof Uint8Array) && !(init.body instanceof ArrayBuffer) && !(init.body instanceof Blob) && !headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json");
    }

    const res = await fetch(url, {
      ...init,
      headers,
    });

    if (!res.ok) {
      let code = `http_${res.status}`;
      let message = `请求失败 (HTTP ${res.status})`;
      let details: unknown;
      const text = await res.text().catch(() => "");
      if (text.trim()) {
        try {
          const errJson = JSON.parse(text) as Partial<ApiErrorEnvelope>;
          if (errJson && typeof errJson === "object" && errJson.error) {
            code = errJson.error.code || code;
            message = errJson.error.message || message;
            details = errJson.error.details;
          } else {
            message = text.trim();
          }
        } catch {
          message = text.trim();
        }
      }
      throw new ControlApiError(res.status, code, message, details);
    }

    if (responseType === "blob") {
      return (await res.blob()) as T;
    }
    if (responseType === "text") {
      return (await res.text()) as T;
    }
    return (await res.json()) as T;
  }

  // --------------------------------------------------------------------------
  // System
  // --------------------------------------------------------------------------

  getSystemInfo(): Promise<SystemInfo> {
    return this.request<SystemInfo>("/api/v1/system/info");
  }

  getSystemMetrics(): Promise<SystemMetrics> {
    return this.request<SystemMetrics>("/api/v1/system/metrics");
  }

  getSystemSettings(): Promise<SystemSettings> {
    return this.request<SystemSettings>("/api/v1/system/settings");
  }

  updateSystemSettings(payload: UpdateSettingsPayload): Promise<SystemSettings> {
    return this.request<SystemSettings>("/api/v1/system/settings", {
      method: "PUT",
      body: JSON.stringify(payload),
    });
  }

  reloadSystem(): Promise<ReloadSystemResponse> {
    return this.request<ReloadSystemResponse>("/api/v1/system/reload", {
      method: "POST",
    });
  }

  // --------------------------------------------------------------------------
  // Sites
  // --------------------------------------------------------------------------

  listSites(): Promise<SitesListResponse> {
    return this.request<SitesListResponse>("/api/v1/sites");
  }

  createSite(payload: CreateSitePayload): Promise<SitePublicView> {
    return this.request<SitePublicView>("/api/v1/sites", {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  updateSite(id: string, payload: UpdateSitePayload): Promise<SitePublicView> {
    return this.request<SitePublicView>(`/api/v1/sites/${encodeURIComponent(id)}`, {
      method: "PUT",
      body: JSON.stringify(payload),
    });
  }

  deleteSite(id: string): Promise<{ deleted: boolean; id: string }> {
    return this.request<{ deleted: boolean; id: string }>(
      `/api/v1/sites/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    );
  }

  activateSite(id: string): Promise<{ activeSiteId: string; site: SitePublicView }> {
    return this.request<{ activeSiteId: string; site: SitePublicView }>(
      `/api/v1/sites/${encodeURIComponent(id)}/activate`,
      { method: "POST" }
    );
  }

  probeSite(id: string): Promise<SiteProbeResult> {
    return this.request<SiteProbeResult>(`/api/v1/sites/${encodeURIComponent(id)}/probe`, {
      method: "POST",
    });
  }

  // --------------------------------------------------------------------------
  // Plugins
  // --------------------------------------------------------------------------

  async listPlugins(): Promise<PluginSummaryDto[]> {
    const res = await this.request<{ plugins: PluginSummaryDto[] }>("/api/v1/plugins");
    return res.plugins;
  }

  getPlugin(id: string): Promise<PluginDetailDto> {
    return this.request<PluginDetailDto>(`/api/v1/plugins/${encodeURIComponent(id)}`);
  }

  updatePluginConfig(
    id: string,
    payload: { config?: Record<string, unknown> | null; enabled?: boolean }
  ): Promise<PluginSummaryDto> {
    return this.request<PluginSummaryDto>(`/api/v1/plugins/${encodeURIComponent(id)}/config`, {
      method: "PUT",
      body: JSON.stringify(payload),
    });
  }

  reloadPlugin(id: string): Promise<PluginSummaryDto> {
    return this.request<PluginSummaryDto>(`/api/v1/plugins/${encodeURIComponent(id)}/reload`, {
      method: "POST",
    });
  }

  async exportPluginZip(id: string): Promise<{ blob: Blob; filename: string }> {
    const blob = await this.request<Blob>(
      `/api/v1/plugins/${encodeURIComponent(id)}/export`,
      { method: "GET" },
      "blob"
    );
    return { blob, filename: `${id}.zip` };
  }

  async installPluginZip(file: File | Blob, overwrite = false): Promise<PluginSummaryDto> {
    const buffer = await file.arrayBuffer();
    const qs = overwrite ? "?overwrite=true" : "";
    return this.request<PluginSummaryDto>(`/api/v1/plugins/install/zip${qs}`, {
      method: "POST",
      headers: {
        "Content-Type": "application/zip",
      },
      body: new Uint8Array(buffer),
    });
  }

  installPluginGithub(spec: string, overwrite = false): Promise<PluginSummaryDto> {
    return this.request<PluginSummaryDto>("/api/v1/plugins/install/github", {
      method: "POST",
      body: JSON.stringify({ spec, overwrite }),
    });
  }

  async checkPluginUpdates(
    options: { force?: boolean; blocking?: boolean } = {}
  ): Promise<PluginUpdateStatusDto[]> {
    const res = await this.request<{ updates: PluginUpdateStatusDto[] }>(
      "/api/v1/plugins/check-updates",
      {
        method: "POST",
        body: JSON.stringify({
          force: options.force ?? false,
          blocking: options.blocking ?? false,
        }),
      }
    );
    return res.updates;
  }

  updatePlugin(id: string): Promise<PluginSummaryDto> {
    return this.request<PluginSummaryDto>(`/api/v1/plugins/${encodeURIComponent(id)}/update`, {
      method: "POST",
    });
  }

  rollbackPlugin(id: string, version?: string): Promise<PluginSummaryDto> {
    return this.request<PluginSummaryDto>(`/api/v1/plugins/${encodeURIComponent(id)}/rollback`, {
      method: "POST",
      body: JSON.stringify(version ? { version } : {}),
    });
  }

  // --------------------------------------------------------------------------
  // Live Requests & SSE Stream
  // --------------------------------------------------------------------------

  getLiveSnapshot(): Promise<LiveStatusSnapshot> {
    return this.request<LiveStatusSnapshot>("/api/v1/live");
  }

  retryNow(requestId: string): Promise<{ ok: boolean; requestId: string }> {
    return this.request<{ ok: boolean; requestId: string }>(
      `/api/v1/live/${encodeURIComponent(requestId)}/retry-now`,
      { method: "POST" }
    );
  }

  cancelLiveRequest(requestId: string): Promise<{ ok: boolean; requestId: string }> {
    return this.request<{ ok: boolean; requestId: string }>(
      `/api/v1/live/${encodeURIComponent(requestId)}/cancel`,
      { method: "POST" }
    );
  }

  /**
   * Opens an auto-reconnecting SSE connection to `GET /api/v1/live/stream?token=...`.
   * Returns a cleanup function to close the stream.
   */
  subscribeLiveStream(callbacks: LiveStreamCallbacks): () => void {
    let closed = false;
    let source: EventSource | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let attempt = 0;

    const connect = async () => {
      if (closed) return;
      if (typeof EventSource === "undefined") {
        callbacks.onConnectionChange?.(false);
        return;
      }

      try {
        const rt = await this.getRuntime();
        if (closed) return;
        const base = await this.baseUrl();
        const url = rt.token
          ? `${base}/api/v1/live/stream?token=${encodeURIComponent(rt.token)}`
          : `${base}/api/v1/live/stream`;

        source = new EventSource(url);

        source.onopen = () => {
          attempt = 0;
          callbacks.onConnectionChange?.(true);
        };

        source.addEventListener("snapshot", (ev) => {
          try {
            const data = JSON.parse((ev as MessageEvent).data) as LiveStatusSnapshot;
            callbacks.onSnapshot?.(data);
            callbacks.onEvent?.({ event: "snapshot", data });
          } catch {
            // ignore malformed frame
          }
        });

        source.addEventListener("started", (ev) => {
          try {
            const data = JSON.parse((ev as MessageEvent).data);
            callbacks.onEvent?.({ event: "started", data });
          } catch {
            // ignore
          }
        });

        source.addEventListener("updated", (ev) => {
          try {
            const data = JSON.parse((ev as MessageEvent).data);
            callbacks.onEvent?.({ event: "updated", data });
          } catch {
            // ignore
          }
        });

        source.addEventListener("finished", (ev) => {
          try {
            const data = JSON.parse((ev as MessageEvent).data);
            callbacks.onEvent?.({ event: "finished", data });
          } catch {
            // ignore
          }
        });

        source.addEventListener("plugin_update_check", (ev) => {
          try {
            const data = JSON.parse((ev as MessageEvent).data) as LivePluginUpdateCheckEvent;
            callbacks.onPluginUpdateCheck?.(data);
            callbacks.onEvent?.({ event: "plugin_update_check", data });
          } catch {
            // ignore
          }
        });

        source.onerror = () => {
          callbacks.onConnectionChange?.(false);
          source?.close();
          source = null;
          if (!closed) {
            const delay = Math.min(1000 * Math.pow(1.6, attempt), 8000);
            attempt += 1;
            reconnectTimer = setTimeout(() => {
              void connect();
            }, delay);
          }
        };
      } catch {
        callbacks.onConnectionChange?.(false);
      }
    };

    void connect();

    return () => {
      closed = true;
      if (reconnectTimer) {
        clearTimeout(reconnectTimer);
      }
      source?.close();
      source = null;
    };
  }

  // --------------------------------------------------------------------------
  // Logs, Trace & Replay
  // --------------------------------------------------------------------------

  async queryLogs(params: LogsQueryParams = {}): Promise<RequestLogRow[]> {
    const qs = new URLSearchParams();
    if (params.site) qs.set("site", params.site);
    if (params.protocol) qs.set("protocol", params.protocol);
    if (params.status !== undefined) qs.set("status", String(params.status));
    if (params.retried_only) qs.set("retried_only", "true");
    if (params.plugin) qs.set("plugin", params.plugin);
    if (params.session) qs.set("session", params.session);
    if (params.terminal_key) qs.set("terminal_key", params.terminal_key);
    if (params.client) qs.set("client", params.client);
    if (params.sort) qs.set("sort", params.sort);
    if (params.since) qs.set("since", params.since);
    if (params.until) qs.set("until", params.until);
    if (params.limit !== undefined) qs.set("limit", String(params.limit));
    if (params.offset !== undefined) qs.set("offset", String(params.offset));

    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    const res = await this.request<{ items: RequestLogRow[] }>(`/api/v1/logs${suffix}`);
    return res.items;
  }

  getTerminalTasks(
    params: {
      window?: TerminalTaskWindow;
      sort?: TerminalTaskSort;
      limit?: number;
      since?: string;
    } = {}
  ): Promise<TerminalTasksResponse> {
    const qs = new URLSearchParams();
    if (params.window) qs.set("window", params.window);
    if (params.sort) qs.set("sort", params.sort);
    if (params.limit !== undefined) qs.set("limit", String(params.limit));
    if (params.since) qs.set("since", params.since);

    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    return this.request<TerminalTasksResponse>(`/api/v1/terminals/tasks${suffix}`);
  }

  getLogTrace(requestId: string): Promise<RequestTrace> {
    return this.request<RequestTrace>(`/api/v1/logs/${encodeURIComponent(requestId)}`);
  }

  clearLogs(): Promise<{ deleted: number }> {
    return this.request<{ deleted: number }>("/api/v1/logs", { method: "DELETE" });
  }

  replayRequest(
    requestId: string,
    options: { siteId?: string; dryRun?: boolean } = {}
  ): Promise<ReplayResponse> {
    return this.request<ReplayResponse>("/api/v1/debug/replay", {
      method: "POST",
      body: JSON.stringify({
        requestId,
        siteId: options.siteId,
        dryRun: options.dryRun ?? true,
      }),
    });
  }
}

export const defaultApiClient = new FireflyApiClient();
