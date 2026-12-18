export type Protocol = "openai" | "anthropic" | "gemini" | "unknown";

export type AuthMode = "passthrough" | "use_site_key";

export type PluginSource = "builtin" | "local" | "github";

export type ThemeMode = "light" | "dark" | "system";

export type NavTab = "live" | "sites" | "plugins" | "logs" | "settings";

export interface RuntimeConnectionInfo {
  controlPort: number;
  proxyPort: number;
  proxyHost?: string;
  token: string;
}

export interface ApiErrorEnvelope {
  error: {
    code: string;
    message: string;
    details?: unknown;
  };
}

// ============================================================================
// System DTOs
// ============================================================================

export interface SystemInfo {
  app: string;
  displayName: string;
  version: string;
  apiVersion: string;
  proxyUrl: string;
  startedAt: string;
  uptimeMs: number;
  activeSiteId: string | null;
  capabilities: string[];
}

export interface DailyStats {
  total_requests: number;
  success_count: number;
  error_count: number;
  retried_requests: number;
  recovered_requests: number;
  total_retries: number;
}

export interface PoolMetricsDto {
  poolSize: number;
  activeWorkers: number;
  totalInvocations: number;
  rotations: number;
  timeouts: number;
  errors: number;
}

export interface SystemMetrics {
  rssBytes: number;
  uptimeMs: number;
  activeRequests: number;
  retryingRequests: number;
  today: DailyStats;
  quickjs: PoolMetricsDto;
}

export interface SystemSettings {
  proxy_host: string;
  proxy_port: number;
  control_port: number;
  default_proxy_url: string | null;
  lightweight_tray_mode: boolean;
  launch_at_login: boolean;
  has_github_token: boolean;
  github_token_masked: string | null;
  log_retention_days: number;
  log_max_rows: number;
  max_request_body_bytes: number;
}

export interface UpdateSettingsPayload {
  proxy_host?: string;
  proxy_port?: number;
  control_port?: number;
  default_proxy_url?: string | null;
  lightweight_tray_mode?: boolean;
  launch_at_login?: boolean;
  github_token?: string;
  clear_github_token?: boolean;
  log_retention_days?: number;
  log_max_rows?: number;
  max_request_body_bytes?: number;
}

export interface ReloadSystemResponse {
  ok: boolean;
  sitesCount: number;
  pluginsCount: number;
}

// ============================================================================
// Sites DTOs
// ============================================================================

export interface SitePluginBinding {
  plugin_id: string;
  enabled: boolean;
  config: Record<string, unknown>;
}

export interface SitePublicView {
  id: string;
  name: string;
  base_url: string;
  protocols: string[];
  auth_mode: AuthMode;
  has_api_key: boolean;
  api_key_masked: string | null;
  proxy_url: string | null;
  plugins: SitePluginBinding[];
}

export interface SitesListResponse {
  sites: SitePublicView[];
  activeSiteId: string | null;
  proxyUrl: string;
}

export interface CreateSitePayload {
  id: string;
  name: string;
  base_url: string;
  protocols: string[];
  auth_mode: AuthMode;
  api_key?: string;
  proxy_url?: string | null;
  plugins: SitePluginBinding[];
}

export interface UpdateSitePayload {
  name?: string;
  base_url?: string;
  protocols?: string[];
  auth_mode?: AuthMode;
  api_key?: string;
  clear_api_key?: boolean;
  proxy_url?: string | null;
  plugins?: SitePluginBinding[];
}

export interface SiteProbeResult {
  ok: boolean;
  status: number | null;
  latencyMs: number;
  error: string | null;
}

// ============================================================================
// Plugins DTOs
// ============================================================================

export interface PluginRepositoryDto {
  type: string;
  repo: string;
  subdir?: string;
}

export interface PluginUpdateStatusDto {
  pluginId: string;
  currentVersion: string;
  latestVersion: string | null;
  hasUpdate: boolean;
  checking: boolean;
  checkedAt: string | null;
  downloadUrl: string | null;
  error: string | null;
}

export interface JsonSchemaProperty {
  type?: string | string[];
  title?: string;
  description?: string;
  enum?: Array<string | number | boolean>;
  default?: unknown;
  minimum?: number;
  maximum?: number;
  minLength?: number;
  items?: JsonSchemaProperty;
}

export interface JsonSchemaObject {
  type?: string;
  title?: string;
  description?: string;
  properties?: Record<string, JsonSchemaProperty>;
  required?: string[];
  additionalProperties?: boolean;
}

export interface PluginSummaryDto {
  id: string;
  version: string;
  name: string;
  displayName: string;
  description: string;
  author: string | null;
  tags: string[];
  protocols: string[];
  hooks: string[];
  permissions: string[];
  source: PluginSource | string;
  builtinOverride: boolean;
  enabled: boolean;
  repository: PluginRepositoryDto | null;
  configSchema: JsonSchemaObject;
  defaultConfig: Record<string, unknown>;
  globalConfig: Record<string, unknown> | null;
  hasReadme: boolean;
  backups: string[];
  updateStatus: PluginUpdateStatusDto | null;
}

export interface PluginDetailDto extends PluginSummaryDto {
  readme: string | null;
}

// ============================================================================
// Live State & SSE DTOs (snake_case matching crates/firefly-core/src/live.rs)
// ============================================================================

export interface LiveRequest {
  request_id: string;
  site_id: string;
  site_name: string;
  protocol: Protocol | string;
  path: string;
  session_id: string | null;
  session_title: string | null;
  terminal_key?: string | null;
  client_title?: string | null;
  client_title_is_explicit?: boolean;
  client_app?: string | null;
  client_cwd?: string | null;
  client_pid?: number | null;
  task_started_at?: string | null;
  phase: string;
  attempt: number;
  retries: number;
  retry_in_ms: number | null;
  next_retry_at: string | null;
  started_at: string;
  elapsed_ms: number;
  reason: string | null;
  rate_limit_kind: string | null;
  message: string | null;
}

export interface LiveStatusSnapshot {
  updated_at: string;
  active_count: number;
  retrying_count: number;
  requests: LiveRequest[];
}

export interface LivePluginUpdateCheckEvent {
  type: "plugin_update_check";
  plugin_id: string;
  latest_version: string | null;
  has_update: boolean;
  error: string | null;
}

export type LiveSseEvent =
  | { event: "snapshot"; data: LiveStatusSnapshot }
  | { event: "started"; data: { type: "started"; request: LiveRequest } }
  | { event: "updated"; data: { type: "updated"; request: LiveRequest } }
  | {
      event: "finished";
      data: {
        type: "finished";
        request_id: string;
        status: number | null;
        duration_ms: number;
      };
    }
  | { event: "plugin_update_check"; data: LivePluginUpdateCheckEvent };

// ============================================================================
// Logs & Trace DTOs (snake_case matching crates/firefly-core/src/db.rs)
// ============================================================================

export interface RequestLogRow {
  id: string;
  created_at: string;
  site_id: string;
  protocol: string;
  method: string;
  path: string;
  status: number | null;
  response_status: string | null;
  duration_ms: number;
  attempts: number;
  retries: number;
  rate_limit_kind: string | null;
  session_id: string | null;
  session_title: string | null;
  terminal_key?: string | null;
  client_title?: string | null;
  client_title_is_explicit?: boolean;
  client_app?: string | null;
  client_cwd?: string | null;
  client_pid?: number | null;
  error_code: string | null;
  error_type: string | null;
  diagnostics_json: string | null;
  replay_payload_json: string | null;
}

export interface AttemptLogRow {
  id: number | null;
  request_id: string;
  attempt: number;
  started_at: string;
  duration_ms: number;
  connection_phase: string | null;
  reused_socket: boolean | null;
  upstream_response_received: boolean;
  upstream_status: number | null;
  last_upstream_event: string | null;
  last_upstream_event_age_ms: number | null;
  retry_reason: string | null;
  retry_delay_ms: number | null;
  stop_reason: string | null;
  error_code: string | null;
}

export interface PluginExecutionRow {
  id: number | null;
  request_id: string;
  plugin_id: string;
  hook: string;
  duration_ms: number;
  action: string;
  error: string | null;
  created_at: string;
}

export interface RequestTrace {
  request: RequestLogRow;
  attempts: AttemptLogRow[];
  plugin_executions: PluginExecutionRow[];
}

export interface LogsQueryParams {
  site?: string;
  protocol?: string;
  status?: number;
  retried_only?: boolean;
  plugin?: string;
  session?: string;
  terminal_key?: string;
  client?: string;
  sort?: "created_desc" | "duration_desc";
  since?: string;
  until?: string;
  limit?: number;
  offset?: number;
}

// ============================================================================
// Terminal Task Attribution DTOs (matching crates/firefly-core/src/terminal_tasks.rs)
// ============================================================================

export type TerminalTaskWindow = "today" | "24h" | "7d";

export type TerminalTaskSort = "span_desc" | "model_desc" | "recent";

export interface TerminalTaskSummary {
  task_id: string;
  terminal_key: string;
  client_title: string;
  client_app: string | null;
  client_cwd: string | null;
  client_pid: number | null;
  is_active: boolean;
  is_retrying: boolean;
  started_at: string;
  last_active_at: string;
  span_duration_ms: number;
  model_duration_ms: number;
  max_request_duration_ms: number;
  request_count: number;
  retry_count: number;
  error_count: number;
  active_request_ids: string[];
}

export interface TerminalTasksResponse {
  window: TerminalTaskWindow;
  sort: TerminalTaskSort;
  idleGapMs: number;
  activeTerminals: number;
  items: TerminalTaskSummary[];
}

export interface LogsTerminalDrilldown {
  terminalKey: string;
  label: string;
  since?: string;
  until?: string;
}

export interface ReplayResponse {
  originalRequestId: string;
  original: {
    siteId: string;
    protocol: string;
    method: string;
    path: string;
    status: number | null;
    durationMs: number;
    attempts: number;
    retries: number;
    errorCode: string | null;
  };
  replay: {
    siteId: string;
    protocol: string;
    dryRun: boolean;
    action: string;
    rewritten: Record<string, unknown> | null;
    shortCircuit: Record<string, unknown> | null;
    executions: Array<{
      plugin_id: string;
      hook: string;
      duration_ms: number;
      action: string;
      error: string | null;
    }>;
    upstreamResponse: {
      status: number;
      headers: Record<string, string>;
      bodyText: string;
      bodyJson: unknown;
      truncated: boolean;
    } | null;
  };
}

// ============================================================================
// Desktop App Auto-Updater DTOs (matching src-tauri/src/updater.rs)
// ============================================================================

export type AppUpdateStatus =
  | "idle"
  | "checking"
  | "up_to_date"
  | "available"
  | "downloading"
  | "installing"
  | "error";

export interface AppUpdateSnapshot {
  status: AppUpdateStatus;
  currentVersion: string;
  latestVersion: string | null;
  releaseNotes: string | null;
  releaseDate: string | null;
  checkedAt: string | null;
  downloadedBytes: number;
  totalBytes: number | null;
  error: string | null;
  trayCheckSeq: number;
}
