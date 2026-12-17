import { act, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { PluginsPage } from "../pages/PluginsPage";
import type { FireflyApiClient } from "../api/client";
import type {
  LivePluginUpdateCheckEvent,
  PluginSummaryDto,
  PluginUpdateStatusDto,
} from "../types";

const BUILTIN_PLUGINS: PluginSummaryDto[] = [
  {
    id: "auto-retry",
    version: "1.0.0",
    name: "Auto Retry",
    displayName: "智能自动重试",
    description:
      "针对不同中转站的 HTTP 429 限流、高并发拥堵、5xx 波动及 SSE 流内嵌错误自动原样重试。",
    author: "Firefly",
    tags: ["retry", "429"],
    protocols: ["*"],
    hooks: ["classifyAttempt"],
    permissions: [],
    source: "builtin",
    builtinOverride: false,
    enabled: true,
    repository: {
      type: "github",
      repo: "hunxuankai/firefly",
      subdir: "plugins/auto-retry",
    },
    configSchema: { type: "object", properties: {} },
    defaultConfig: {},
    globalConfig: null,
    hasReadme: true,
    backups: [],
    updateStatus: null,
  },
  {
    id: "codex-compat",
    version: "1.0.0",
    name: "Codex Compat",
    displayName: "Codex 协议兼容",
    description:
      "完整迁移 codex-api-compat 能力：原样保留加密推理上下文、/responses 路径补齐与错误归一化。",
    author: "Firefly",
    tags: ["openai", "codex"],
    protocols: ["openai"],
    hooks: ["onRequest", "classifyAttempt"],
    permissions: ["fs_read_whitelist"],
    source: "builtin",
    builtinOverride: false,
    enabled: true,
    repository: {
      type: "github",
      repo: "hunxuankai/firefly",
      subdir: "plugins/codex-compat",
    },
    configSchema: { type: "object", properties: {} },
    defaultConfig: {},
    globalConfig: null,
    hasReadme: true,
    backups: [],
    updateStatus: null,
  },
  {
    id: "anyrouter-websearch",
    version: "1.0.0",
    name: "AnyRouter WebSearch",
    displayName: "AnyRouter 搜索复活",
    description:
      "解决 AnyRouter 等中转站将 Anthropic 请求桥接至 Gemini 时因不支持原生工具 web_search_20250305 导致的 500 报错。",
    author: "Firefly",
    tags: ["anthropic", "websearch"],
    protocols: ["anthropic"],
    hooks: ["onRequest"],
    permissions: ["upstream_fetch", "site_auth_delegate"],
    source: "builtin",
    builtinOverride: false,
    enabled: true,
    repository: {
      type: "github",
      repo: "hunxuankai/firefly",
      subdir: "plugins/anyrouter-websearch",
    },
    configSchema: { type: "object", properties: {} },
    defaultConfig: {},
    globalConfig: null,
    hasReadme: true,
    backups: [],
    updateStatus: null,
  },
];

describe("PluginsPage", () => {
  it("renders all 3 built-in plugins immediately before async checkPluginUpdates resolves, then lights up update badge on SSE event", async () => {
    let resolveCheckUpdates!: (updates: PluginUpdateStatusDto[]) => void;
    const pendingCheckUpdates = new Promise<PluginUpdateStatusDto[]>((resolve) => {
      resolveCheckUpdates = resolve;
    });

    const mockApi = {
      listPlugins: vi.fn().mockResolvedValue(BUILTIN_PLUGINS),
      checkPluginUpdates: vi.fn().mockReturnValue(pendingCheckUpdates),
      updatePluginConfig: vi.fn(),
      reloadPlugin: vi.fn(),
      exportPluginZip: vi.fn(),
      installPluginZip: vi.fn(),
      installPluginGithub: vi.fn(),
      updatePlugin: vi.fn(),
      rollbackPlugin: vi.fn(),
      getPlugin: vi.fn(),
    } as unknown as FireflyApiClient;

    let emitPluginUpdateEvent: ((ev: LivePluginUpdateCheckEvent) => void) | null = null;
    const subscribePluginUpdates = vi.fn((listener: (ev: LivePluginUpdateCheckEvent) => void) => {
      emitPluginUpdateEvent = listener;
      return () => {
        emitPluginUpdateEvent = null;
      };
    });

    render(
      <PluginsPage
        api={mockApi}
        onNotify={vi.fn()}
        subscribePluginUpdates={subscribePluginUpdates}
      />
    );

    // 1. All 3 built-in plugins render IMMEDIATELY with Chinese displayName and description
    //    while checkPluginUpdates is still unresolved!
    expect(await screen.findByText("智能自动重试")).toBeInTheDocument();
    expect(screen.getByText("Codex 协议兼容")).toBeInTheDocument();
    expect(screen.getByText("AnyRouter 搜索复活")).toBeInTheDocument();
    expect(
      screen.getByText(/针对不同中转站的 HTTP 429 限流/)
    ).toBeInTheDocument();
    expect(
      screen.getByText(/完整迁移 codex-api-compat 能力/)
    ).toBeInTheDocument();
    expect(
      screen.getByText(/解决 AnyRouter 等中转站将 Anthropic 请求桥接至 Gemini/)
    ).toBeInTheDocument();

    // Verify async non-blocking update check was triggered in background
    expect(mockApi.checkPluginUpdates).toHaveBeenCalledWith({
      force: false,
      blocking: false,
    });

    // No update badge yet before update check resolves / SSE arrives
    expect(screen.queryByText(/发现新版本/)).not.toBeInTheDocument();

    // 2. Simulate SSE plugin_update_check event arriving asynchronously
    act(() => {
      emitPluginUpdateEvent?.({
        type: "plugin_update_check",
        plugin_id: "auto-retry",
        latest_version: "1.2.0",
        has_update: true,
        error: null,
      });
    });

    // Badge and one-click update button appear smoothly without re-fetching or flashing the list
    await waitFor(() => {
      expect(screen.getByText(/发现新版本/)).toBeInTheDocument();
      expect(screen.getByText(/v1\.2\.0/)).toBeInTheDocument();
    });
    expect(screen.getByRole("button", { name: "更新" })).toBeInTheDocument();

    // All 3 plugins remain rendered continuously
    expect(screen.getByText("智能自动重试")).toBeInTheDocument();
    expect(screen.getByText("Codex 协议兼容")).toBeInTheDocument();
    expect(screen.getByText("AnyRouter 搜索复活")).toBeInTheDocument();

    // Resolve the pending promise cleanly to avoid dangling promises
    await act(async () => {
      resolveCheckUpdates([
        {
          pluginId: "auto-retry",
          currentVersion: "1.0.0",
          latestVersion: "1.2.0",
          hasUpdate: true,
          checking: false,
          checkedAt: "2026-12-17T00:00:00.000Z",
          downloadUrl: "https://github.com/hunxuankai/firefly/releases/download/v1.2.0/auto-retry.zip",
          error: null,
        },
      ]);
    });
  });
});
