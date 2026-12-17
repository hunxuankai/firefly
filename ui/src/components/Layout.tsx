import type { ReactNode } from "react";
import {
  Activity,
  Monitor,
  Moon,
  Puzzle,
  ScrollText,
  Server,
  Settings,
  Sun,
  Wifi,
  WifiOff,
} from "lucide-react";
import type { NavTab, ThemeMode } from "../types";

export interface LayoutProps {
  activeTab: NavTab;
  onSelectTab: (tab: NavTab) => void;
  theme: ThemeMode;
  onChangeTheme: (mode: ThemeMode) => void;
  connected: boolean;
  proxyUrl: string;
  version?: string;
  activeCount: number;
  retryingCount: number;
  pluginUpdatesCount: number;
  children: ReactNode;
}

const NAV_ITEMS: Array<{
  id: NavTab;
  label: string;
  icon: typeof Activity;
}> = [
  { id: "live", label: "总览与实时", icon: Activity },
  { id: "sites", label: "站点管理", icon: Server },
  { id: "plugins", label: "插件中心", icon: Puzzle },
  { id: "logs", label: "请求日志", icon: ScrollText },
  { id: "settings", label: "系统设置", icon: Settings },
];

export function Layout({
  activeTab,
  onSelectTab,
  theme,
  onChangeTheme,
  connected,
  proxyUrl,
  version,
  activeCount,
  retryingCount,
  pluginUpdatesCount,
  children,
}: LayoutProps) {
  return (
    <div className="flex h-screen w-screen overflow-hidden bg-[#f6f7f9] text-zinc-900 dark:bg-[#0c0e12] dark:text-zinc-100">
      {/* Sidebar */}
      <aside className="flex w-56 shrink-0 flex-col border-r border-zinc-200/90 bg-white dark:border-[#1f2430] dark:bg-[#10131a]">
        {/* Brand Header */}
        <div className="flex items-center gap-2.5 border-b border-zinc-200/80 px-4 py-3.5 dark:border-[#1f2430]">
          <div className="relative flex h-8 w-8 items-center justify-center rounded-lg bg-gradient-to-br from-amber-400 via-amber-500 to-orange-500 shadow-[0_0_16px_rgba(245,158,11,0.38)]">
            <svg
              viewBox="0 0 24 24"
              className="h-4.5 w-4.5 text-zinc-950"
              fill="none"
              stroke="currentColor"
              strokeWidth="2.1"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <path d="M12 3v3" />
              <path d="M5.6 5.6l2.1 2.1" />
              <path d="M18.4 5.6l-2.1 2.1" />
              <circle cx="12" cy="12" r="3.5" fill="currentColor" stroke="none" />
              <path d="M8.5 16.5c1 2.2 2.2 3.5 3.5 3.5s2.5-1.3 3.5-3.5" />
            </svg>
            {retryingCount > 0 && (
              <span
                className="firefly-glow-dot absolute -top-0.5 -right-0.5 h-2.5 w-2.5 rounded-full bg-amber-300 ring-2 ring-white dark:ring-[#10131a]"
                title={`当前有 ${retryingCount} 个请求正在自动重试`}
              />
            )}
          </div>
          <div className="min-w-0 flex-1">
            <div className="flex items-baseline gap-1.5">
              <span className="text-sm font-semibold tracking-tight text-zinc-900 dark:text-zinc-50">
                萤火
              </span>
              <span className="font-mono text-[11px] font-medium text-amber-600 dark:text-amber-400">
                Firefly
              </span>
            </div>
            <p className="truncate font-mono text-[10px] text-zinc-400 dark:text-zinc-500">
              {version ? `v${version}` : "本地 AI 代理控制台"}
            </p>
          </div>
        </div>

        {/* Navigation */}
        <nav className="flex-1 space-y-0.5 px-2.5 py-3" aria-label="主导航">
          {NAV_ITEMS.map((item) => {
            const Icon = item.icon;
            const active = activeTab === item.id;
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => onSelectTab(item.id)}
                className={`group flex w-full items-center justify-between rounded-lg px-2.5 py-2 text-left text-[13px] font-medium transition-colors ${
                  active
                    ? "bg-amber-500/12 text-amber-700 dark:bg-amber-400/12 dark:text-amber-300"
                    : "text-zinc-600 hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-white/[0.04] dark:hover:text-zinc-100"
                }`}
              >
                <span className="flex items-center gap-2.5">
                  <Icon
                    className={`h-4 w-4 shrink-0 ${
                      active
                        ? "text-amber-500 dark:text-amber-400"
                        : "text-zinc-400 group-hover:text-zinc-600 dark:text-zinc-500 dark:group-hover:text-zinc-300"
                    }`}
                  />
                  <span>{item.label}</span>
                </span>

                {item.id === "live" && retryingCount > 0 && (
                  <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-amber-700 tabular-nums dark:text-amber-300">
                    <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-500" />
                    重试 {retryingCount}
                  </span>
                )}

                {item.id === "live" && retryingCount === 0 && activeCount > 0 && (
                  <span className="rounded-full bg-emerald-500/15 px-1.5 py-0.5 font-mono text-[10px] font-medium text-emerald-700 tabular-nums dark:text-emerald-300">
                    {activeCount}
                  </span>
                )}

                {item.id === "plugins" && pluginUpdatesCount > 0 && (
                  <span className="rounded-full bg-amber-500/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-amber-700 tabular-nums dark:text-amber-300">
                    +{pluginUpdatesCount}
                  </span>
                )}
              </button>
            );
          })}
        </nav>

        {/* Bottom Status + Theme Switcher */}
        <div className="space-y-2.5 border-t border-zinc-200/80 p-3 dark:border-[#1f2430]">
          {/* Proxy Quick Status */}
          <div className="rounded-lg border border-zinc-200/80 bg-zinc-50/80 px-2.5 py-2 dark:border-[#242936] dark:bg-[#141821]">
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 text-[11px] font-medium">
                {connected ? (
                  <>
                    <span className="h-2 w-2 rounded-full bg-emerald-500 shadow-[0_0_8px_rgba(16,185,129,0.7)]" />
                    <span className="text-zinc-800 dark:text-zinc-200">内核运行中</span>
                  </>
                ) : (
                  <>
                    <span className="h-2 w-2 rounded-full bg-rose-500" />
                    <span className="text-rose-600 dark:text-rose-400">连接断开</span>
                  </>
                )}
              </div>
              {connected ? (
                <Wifi className="h-3.5 w-3.5 text-emerald-500" />
              ) : (
                <WifiOff className="h-3.5 w-3.5 text-rose-500" />
              )}
            </div>
            <p
              className="mt-1 truncate font-mono text-[11px] text-zinc-500 dark:text-zinc-400"
              title={proxyUrl}
            >
              {proxyUrl}
            </p>
          </div>

          {/* Theme Toggle */}
          <div
            className="grid grid-cols-3 gap-1 rounded-lg border border-zinc-200/80 bg-zinc-100/70 p-0.5 dark:border-[#242936] dark:bg-[#0d1016]"
            role="group"
            aria-label="主题切换"
          >
            {(
              [
                { id: "light", label: "浅色", icon: Sun },
                { id: "dark", label: "深色", icon: Moon },
                { id: "system", label: "系统", icon: Monitor },
              ] as const
            ).map((opt) => {
              const Icon = opt.icon;
              const selected = theme === opt.id;
              return (
                <button
                  key={opt.id}
                  type="button"
                  onClick={() => onChangeTheme(opt.id)}
                  className={`flex items-center justify-center gap-1 rounded-md py-1 text-[11px] font-medium transition-colors ${
                    selected
                      ? "bg-white text-zinc-900 shadow-xs dark:bg-[#1c212c] dark:text-amber-300"
                      : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                  }`}
                >
                  <Icon className="h-3 w-3" />
                  <span>{opt.label}</span>
                </button>
              );
            })}
          </div>
        </div>
      </aside>

      {/* Main Content */}
      <main className="flex min-w-0 flex-1 flex-col overflow-hidden">
        <div className="flex-1 overflow-y-auto px-5 py-4">{children}</div>
      </main>
    </div>
  );
}
