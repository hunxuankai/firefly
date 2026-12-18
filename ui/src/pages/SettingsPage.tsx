import { useEffect, useState } from "react";
import {
  Check,
  Copy,
  KeyRound,
  Loader2,
  Power,
  RefreshCw,
  Save,
  Sparkles,
  Terminal,
  Trash2,
} from "lucide-react";
import type { FireflyApiClient } from "../api/client";
import { AppUpdateCard } from "../components/AppUpdateCard";
import type { NotifyFn } from "../components/Toast";
import type { AppUpdateSnapshot, SystemSettings } from "../types";
import { copyToClipboard } from "../utils/format";

export interface SettingsPageProps {
  api: FireflyApiClient;
  onNotify: NotifyFn;
  onSystemReloaded?: () => Promise<void>;
  appVersion?: string;
  appUpdate?: AppUpdateSnapshot | null;
  desktopUpdaterAvailable?: boolean;
  onCheckAppUpdate?: () => Promise<void>;
  onInstallAppUpdate?: () => Promise<void>;
}

const CLI_SNIPPETS = [
  {
    label: "查看引擎状态、RSS 内存与 QuickJS 池",
    cmd: "firefly status --json",
  },
  {
    label: "实时查看重试倒计时与活跃请求",
    cmd: "firefly live --watch --json",
  },
  {
    label: "查询最近 429 或自动重试日志并追踪详情",
    cmd: "firefly logs --retried-only --limit 20 --json",
  },
  {
    label: "创建新插件脚手架并在沙箱中校验",
    cmd: 'firefly plugin scaffold ./my-plugin --id my-plugin --protocol anthropic --display-name "示例插件" --json',
  },
  {
    label: "获取 SDK 契约与官方插件示例（支持离线）",
    cmd: "firefly sdk overview --json && firefly sdk examples --json",
  },
];

export function SettingsPage({
  api,
  onNotify,
  onSystemReloaded,
  appVersion,
  appUpdate = null,
  desktopUpdaterAvailable = false,
  onCheckAppUpdate,
  onInstallAppUpdate,
}: SettingsPageProps) {
  const [settings, setSettings] = useState<SystemSettings | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [clearingLogs, setClearingLogs] = useState(false);
  const [reloading, setReloading] = useState(false);
  const [copiedCmd, setCopiedCmd] = useState<string | null>(null);

  // Form states
  const [proxyHost, setProxyHost] = useState("127.0.0.1");
  const [proxyPort, setProxyPort] = useState("17890");
  const [controlPort, setControlPort] = useState("17891");
  const [defaultProxyUrl, setDefaultProxyUrl] = useState("");
  const [lightweightTrayMode, setLightweightTrayMode] = useState(true);
  const [launchAtLogin, setLaunchAtLogin] = useState(false);
  const [githubTokenInput, setGithubTokenInput] = useState("");
  const [clearGithubToken, setClearGithubToken] = useState(false);
  const [logRetentionDays, setLogRetentionDays] = useState("7");
  const [logMaxRows, setLogMaxRows] = useState("20000");

  const hydrateForm = (data: SystemSettings) => {
    setSettings(data);
    setProxyHost(data.proxy_host);
    setProxyPort(String(data.proxy_port));
    setControlPort(String(data.control_port));
    setDefaultProxyUrl(data.default_proxy_url ?? "");
    setLightweightTrayMode(data.lightweight_tray_mode);
    setLaunchAtLogin(data.launch_at_login);
    setGithubTokenInput("");
    setClearGithubToken(false);
    setLogRetentionDays(String(data.log_retention_days));
    setLogMaxRows(String(data.log_max_rows));
  };

  useEffect(() => {
    let alive = true;
    api
      .getSystemSettings()
      .then((data) => {
        if (!alive) return;
        hydrateForm(data);
        setLoading(false);
      })
      .catch((err: unknown) => {
        if (!alive) return;
        setLoading(false);
        onNotify(
          `加载系统设置失败：${err instanceof Error ? err.message : String(err)}`,
          "error"
        );
      });
    return () => {
      alive = false;
    };
  }, [api, onNotify]);

  const handleSave = async () => {
    const pPort = Number.parseInt(proxyPort, 10);
    const cPort = Number.parseInt(controlPort, 10);
    const retention = Number.parseInt(logRetentionDays, 10);
    const maxRows = Number.parseInt(logMaxRows, 10);

    if (!Number.isFinite(pPort) || pPort <= 0 || pPort > 65535) {
      onNotify("代理端口必须在 1-65535 之间", "error");
      return;
    }
    if (!Number.isFinite(cPort) || cPort <= 0 || cPort > 65535) {
      onNotify("控制 API 端口必须在 1-65535 之间", "error");
      return;
    }
    if (!Number.isFinite(retention) || retention < 0) {
      onNotify("日志保留天数不能为负数", "error");
      return;
    }
    if (!Number.isFinite(maxRows) || maxRows < 1) {
      onNotify("最大日志行数必须大于等于 1", "error");
      return;
    }

    setSaving(true);
    try {
      const updated = await api.updateSystemSettings({
        proxy_host: proxyHost.trim(),
        proxy_port: pPort,
        control_port: cPort,
        default_proxy_url: defaultProxyUrl.trim() || null,
        lightweight_tray_mode: lightweightTrayMode,
        launch_at_login: launchAtLogin,
        github_token: githubTokenInput.trim() || undefined,
        clear_github_token: clearGithubToken || undefined,
        log_retention_days: retention,
        log_max_rows: maxRows,
      });
      hydrateForm(updated);
      onNotify("系统设置已保存", "success");
    } catch (err: unknown) {
      onNotify(
        `保存设置失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setSaving(false);
    }
  };

  const handleClearLogs = async () => {
    if (!window.confirm("确定要清空所有历史请求日志、尝试记录与插件追踪数据吗？")) {
      return;
    }
    setClearingLogs(true);
    try {
      const res = await api.clearLogs();
      onNotify(`已清理 ${res.deleted} 条历史日志`, "success");
    } catch (err: unknown) {
      onNotify(
        `清理日志失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setClearingLogs(false);
    }
  };

  const handleReloadSystem = async () => {
    setReloading(true);
    try {
      const res = await api.reloadSystem();
      await onSystemReloaded?.();
      onNotify(
        `内核重载完成：${res.sitesCount} 个站点，${res.pluginsCount} 个插件`,
        "success"
      );
    } catch (err: unknown) {
      onNotify(
        `重载内核失败：${err instanceof Error ? err.message : String(err)}`,
        "error"
      );
    } finally {
      setReloading(false);
    }
  };

  const handleCopyCmd = async (cmd: string) => {
    const ok = await copyToClipboard(cmd);
    if (ok) {
      setCopiedCmd(cmd);
      onNotify("已复制 CLI 命令", "success");
      setTimeout(() => {
        setCopiedCmd((prev) => (prev === cmd ? null : prev));
      }, 1500);
    }
  };

  if (loading) {
    return (
      <div className="flex items-center justify-center py-16 text-xs text-zinc-500">
        <Loader2 className="mr-2 h-4 w-4 animate-spin text-amber-500" />
        正在读取系统配置...
      </div>
    );
  }

  return (
    <div className="mx-auto max-w-4xl space-y-5">
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-base font-semibold tracking-tight text-zinc-900 dark:text-zinc-50">
            系统设置
          </h1>
          <p className="mt-0.5 text-xs text-zinc-500 dark:text-zinc-400">
            配置监听端口、默认上游代理、轻量托盘内存策略、GitHub 令牌与 SQLite 日志保留策略
          </p>
        </div>

        <button
          type="button"
          disabled={saving}
          onClick={() => void handleSave()}
          className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-amber-500 px-3.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
        >
          {saving ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
          ) : (
            <Save className="h-3.5 w-3.5" />
          )}
          保存设置
        </button>
      </div>

      {/* App Version & Auto Updater */}
      <AppUpdateCard
        currentVersion={appVersion}
        updateState={appUpdate}
        desktopAvailable={desktopUpdaterAvailable}
        onCheckUpdate={onCheckAppUpdate ?? (async () => {})}
        onInstallUpdate={onInstallAppUpdate ?? (async () => {})}
      />

      {/* Network & Proxy */}
      <section className="space-y-3 rounded-xl border border-zinc-200/90 bg-white p-4 dark:border-[#242936] dark:bg-[#13161c]">
        <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-50">
          监听地址与上游代理
        </h2>
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
          <div className="space-y-1">
            <label className="text-xs font-medium text-zinc-700 dark:text-zinc-300">
              代理监听主机 (proxy_host)
            </label>
            <input
              type="text"
              value={proxyHost}
              onChange={(e) => setProxyHost(e.target.value)}
              className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-100"
            />
          </div>

          <div className="space-y-1">
            <label className="text-xs font-medium text-zinc-700 dark:text-zinc-300">
              代理端口 (proxy_port)
            </label>
            <input
              type="number"
              value={proxyPort}
              onChange={(e) => setProxyPort(e.target.value)}
              className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 tabular-nums focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-100"
            />
          </div>

          <div className="space-y-1">
            <label className="text-xs font-medium text-zinc-700 dark:text-zinc-300">
              控制 API 端口 (control_port)
            </label>
            <input
              type="number"
              value={controlPort}
              onChange={(e) => setControlPort(e.target.value)}
              className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 tabular-nums focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-100"
            />
          </div>

          <div className="space-y-1 sm:col-span-3">
            <label className="text-xs font-medium text-zinc-700 dark:text-zinc-300">
              默认上游代理 (default_proxy_url，可选)
            </label>
            <input
              type="text"
              value={defaultProxyUrl}
              onChange={(e) => setDefaultProxyUrl(e.target.value)}
              placeholder="例如 http://127.0.0.1:7890 或 socks5://127.0.0.1:1080（留空直连）"
              className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 placeholder:font-sans focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-100"
            />
            <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
              端口变更将在下次重启萤火后生效；上游代理变更保存后立即重建连接池生效。
            </p>
          </div>
        </div>
      </section>

      {/* Desktop & Memory Mode */}
      <section className="space-y-3 rounded-xl border border-zinc-200/90 bg-white p-4 dark:border-[#242936] dark:bg-[#13161c]">
        <h2 className="flex items-center gap-1.5 text-sm font-semibold text-zinc-900 dark:text-zinc-50">
          <Power className="h-4 w-4 text-amber-500" />
          桌面驻留与内存优化
        </h2>

        <div className="space-y-2.5">
          <div className="flex items-start justify-between gap-4 rounded-lg border border-amber-500/30 bg-amber-500/8 px-3.5 py-3">
            <div className="min-w-0 flex-1">
              <p className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                轻量后台模式（关闭窗口销毁 WebView2 释放内存）
              </p>
              <p className="mt-0.5 text-[11px] leading-relaxed text-zinc-600 dark:text-zinc-300">
                推荐开启：点击关闭按钮时退出前端 WebView2 进程，仅保留极低占用的 Rust 代理与托盘常驻后台（约 15–25 MB），再次点击托盘图标可秒级重建控制台窗口。
              </p>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={lightweightTrayMode}
              aria-label="轻量后台模式"
              onClick={() => setLightweightTrayMode((v) => !v)}
              className={`relative mt-0.5 inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors ${
                lightweightTrayMode ? "bg-amber-500" : "bg-zinc-300 dark:bg-zinc-700"
              }`}
            >
              <span
                className={`inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow transition-transform ${
                  lightweightTrayMode ? "translate-x-4.5" : "translate-x-0.5"
                }`}
              />
            </button>
          </div>

          <div className="flex items-start justify-between gap-4 rounded-lg border border-zinc-200/80 bg-zinc-50/70 px-3.5 py-2.5 dark:border-[#242936] dark:bg-[#0f1218]">
            <div>
              <p className="text-xs font-medium text-zinc-900 dark:text-zinc-100">
                开机自启动
              </p>
              <p className="mt-0.5 text-[11px] text-zinc-500 dark:text-zinc-400">
                登录系统后自动在托盘静默启动萤火本地代理引擎
              </p>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={launchAtLogin}
              aria-label="开机自启动"
              onClick={() => setLaunchAtLogin((v) => !v)}
              className={`relative mt-0.5 inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors ${
                launchAtLogin ? "bg-amber-500" : "bg-zinc-300 dark:bg-zinc-700"
              }`}
            >
              <span
                className={`inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow transition-transform ${
                  launchAtLogin ? "translate-x-4.5" : "translate-x-0.5"
                }`}
              />
            </button>
          </div>
        </div>
      </section>

      {/* GitHub PAT & Logs Retention */}
      <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
        {/* GitHub PAT */}
        <section className="space-y-3 rounded-xl border border-zinc-200/90 bg-white p-4 dark:border-[#242936] dark:bg-[#13161c]">
          <div className="flex items-center justify-between">
            <h2 className="flex items-center gap-1.5 text-sm font-semibold text-zinc-900 dark:text-zinc-50">
              <KeyRound className="h-4 w-4 text-amber-500" />
              GitHub 访问令牌 (可选)
            </h2>
            {settings?.has_github_token && !clearGithubToken && (
              <button
                type="button"
                onClick={() => {
                  setClearGithubToken(true);
                  setGithubTokenInput("");
                }}
                className="text-[11px] text-rose-600 hover:underline dark:text-rose-400"
              >
                清除令牌
              </button>
            )}
          </div>
          <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
            提升从 GitHub 检查插件更新和下载 Release ZIP 时的 API 速率配额，支持访问私有插件仓库。
          </p>

          {settings?.has_github_token && !clearGithubToken && (
            <p className="font-mono text-[11px] text-emerald-600 dark:text-emerald-400">
              当前已保存：{settings.github_token_masked}
            </p>
          )}
          {clearGithubToken && (
            <p className="text-[11px] text-amber-600 dark:text-amber-400">
              点击右上角「保存设置」后将清除现有 GitHub 令牌
            </p>
          )}

          <input
            type="password"
            value={githubTokenInput}
            onChange={(e) => {
              setGithubTokenInput(e.target.value);
              setClearGithubToken(false);
            }}
            placeholder={
              settings?.has_github_token
                ? "留空保持不变，或粘贴新 Token 替换"
                : "ghp_... / github_pat_..."
            }
            className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 placeholder:font-sans focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-100"
          />
        </section>

        {/* Log Retention & Maintenance */}
        <section className="space-y-3 rounded-xl border border-zinc-200/90 bg-white p-4 dark:border-[#242936] dark:bg-[#13161c]">
          <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-50">
            日志保留与引擎维护
          </h2>

          <div className="grid grid-cols-2 gap-2.5">
            <div className="space-y-1">
              <label className="text-xs font-medium text-zinc-700 dark:text-zinc-300">
                保留天数
              </label>
              <input
                type="number"
                value={logRetentionDays}
                onChange={(e) => setLogRetentionDays(e.target.value)}
                className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 tabular-nums focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-100"
              />
            </div>

            <div className="space-y-1">
              <label className="text-xs font-medium text-zinc-700 dark:text-zinc-300">
                最大行数
              </label>
              <input
                type="number"
                value={logMaxRows}
                onChange={(e) => setLogMaxRows(e.target.value)}
                className="h-8 w-full rounded-md border border-zinc-200 bg-white px-2.5 font-mono text-xs text-zinc-900 tabular-nums focus:border-amber-500 focus:outline-none dark:border-zinc-700 dark:bg-[#0e1117] dark:text-zinc-100"
              />
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-2 pt-1">
            <button
              type="button"
              disabled={clearingLogs}
              onClick={() => void handleClearLogs()}
              className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-rose-500/35 bg-rose-500/10 px-3 text-xs font-medium text-rose-700 hover:bg-rose-500/20 disabled:opacity-50 dark:text-rose-300"
            >
              {clearingLogs ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Trash2 className="h-3.5 w-3.5" />
              )}
              清理历史日志
            </button>

            <button
              type="button"
              disabled={reloading}
              onClick={() => void handleReloadSystem()}
              className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-zinc-200 bg-zinc-50 px-3 text-xs font-medium text-zinc-700 hover:border-amber-500/50 hover:text-amber-600 disabled:opacity-50 dark:border-zinc-700 dark:bg-zinc-800/60 dark:text-zinc-200 dark:hover:text-amber-300"
            >
              {reloading ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <RefreshCw className="h-3.5 w-3.5" />
              )}
              重载内核
            </button>
          </div>
        </section>
      </div>

      {/* Agent Skill & CLI Usage Guide */}
      <section className="space-y-3 rounded-xl border border-zinc-200/90 bg-white p-4 dark:border-[#242936] dark:bg-[#13161c]">
        <div className="flex items-center justify-between gap-2">
          <div>
            <h2 className="flex items-center gap-1.5 text-sm font-semibold text-zinc-900 dark:text-zinc-50">
              <Sparkles className="h-4 w-4 text-amber-500" />
              Agent Skill 与 CLI 协同指南
            </h2>
            <p className="mt-0.5 text-[11px] text-zinc-500 dark:text-zinc-400">
              支持 Claude Code / Codex / Cursor 等 Coding Agent 通过 <code className="font-mono text-amber-600 dark:text-amber-400">skill/firefly/SKILL.md</code> 与 <code className="font-mono text-amber-600 dark:text-amber-400">firefly</code> CLI 自动诊断 429、回放日志与编写 QuickJS 插件
            </p>
          </div>
          <Terminal className="h-4 w-4 text-zinc-400" />
        </div>

        <div className="space-y-2">
          {CLI_SNIPPETS.map((item) => (
            <div
              key={item.cmd}
              className="flex items-center justify-between gap-3 rounded-lg border border-zinc-200/80 bg-zinc-50/70 px-3 py-2 dark:border-[#242936] dark:bg-[#0f1218]"
            >
              <div className="min-w-0 flex-1">
                <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
                  {item.label}
                </p>
                <p className="mt-0.5 truncate font-mono text-xs text-zinc-800 dark:text-zinc-100">
                  {item.cmd}
                </p>
              </div>
              <button
                type="button"
                onClick={() => void handleCopyCmd(item.cmd)}
                className="inline-flex h-7 shrink-0 items-center gap-1 rounded-md border border-zinc-200 bg-white px-2 text-[11px] text-zinc-600 hover:border-amber-500/50 hover:text-amber-600 dark:border-zinc-700 dark:bg-[#151922] dark:text-zinc-300 dark:hover:text-amber-300"
              >
                {copiedCmd === item.cmd ? (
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
          ))}
        </div>
      </section>
    </div>
  );
}
