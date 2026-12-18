import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { FireflyApiClient } from "../api/client";
import { LogsPage } from "../pages/LogsPage";
import type {
  RequestLogRow,
  RequestTrace,
  SitePublicView,
  TerminalTaskSummary,
  TerminalTasksResponse,
} from "../types";

const SAMPLE_SITES: SitePublicView[] = [
  {
    id: "main-site",
    name: "Main Relay",
    base_url: "https://relay.example.com",
    protocols: ["anthropic", "openai"],
    auth_mode: "use_site_key",
    has_api_key: true,
    api_key_masked: "sk-****",
    proxy_url: null,
    plugins: [],
  },
];

function makeLogRow(overrides: Partial<RequestLogRow> = {}): RequestLogRow {
  return {
    id: "req-1",
    created_at: "2026-12-18T11:58:00.000Z",
    site_id: "main-site",
    protocol: "anthropic",
    method: "POST",
    path: "/v1/messages",
    status: 200,
    response_status: "ok",
    duration_ms: 135_000,
    attempts: 1,
    retries: 0,
    rate_limit_kind: null,
    session_id: "sess-1",
    session_title: "Fallback session",
    terminal_key: "wt:4321",
    client_title: "Refactor auth middleware",
    client_title_is_explicit: true,
    client_app: "Windows Terminal",
    client_cwd: "D:\\Kai\\Project\\Rust\\firefly",
    client_pid: 4321,
    error_code: null,
    error_type: null,
    diagnostics_json: null,
    replay_payload_json: null,
    ...overrides,
  };
}

function makeTask(overrides: Partial<TerminalTaskSummary> = {}): TerminalTaskSummary {
  return {
    task_id: "task-1",
    terminal_key: "vscode:7788",
    client_title: "Fix retry backoff",
    client_app: "VS Code",
    client_cwd: "D:\\Kai\\Project\\Rust\\firefly",
    client_pid: 7788,
    is_active: true,
    is_retrying: false,
    started_at: "2026-12-18T11:30:00.000Z",
    last_active_at: "2026-12-18T11:59:00.000Z",
    span_duration_ms: 180_000,
    model_duration_ms: 120_000,
    max_request_duration_ms: 65_000,
    request_count: 5,
    retry_count: 1,
    error_count: 0,
    active_request_ids: ["req-live-1"],
    ...overrides,
  };
}

function createMockApi(overrides: Partial<FireflyApiClient> = {}): FireflyApiClient {
  return {
    queryLogs: vi.fn().mockResolvedValue([makeLogRow()]),
    getTerminalTasks: vi.fn().mockResolvedValue({
      window: "today",
      sort: "span_desc",
      idleGapMs: 900_000,
      activeTerminals: 1,
      items: [makeTask()],
    } satisfies TerminalTasksResponse),
    getLogTrace: vi.fn().mockResolvedValue({
      request: makeLogRow(),
      attempts: [],
      plugin_executions: [],
    } satisfies RequestTrace),
    replayRequest: vi.fn(),
    ...overrides,
  } as unknown as FireflyApiClient;
}

describe("LogsPage", () => {
  it("displays terminal drill-down chip, queries with terminal_key/since/created_desc, and clears on dismiss", async () => {
    const mockApi = createMockApi();
    const onClearTerminalDrilldown = vi.fn();

    render(
      <LogsPage
        api={mockApi}
        sites={SAMPLE_SITES}
        onNotify={vi.fn()}
        terminalDrilldown={{
          terminalKey: "wt:4321",
          label: "Refactor auth middleware",
          since: "2026-12-18T11:00:00.000Z",
        }}
        onClearTerminalDrilldown={onClearTerminalDrilldown}
      />
    );

    expect(screen.getByText("终端: Refactor auth middleware")).toBeInTheDocument();

    await waitFor(() => {
      expect(mockApi.queryLogs).toHaveBeenCalledWith(
        expect.objectContaining({
          terminal_key: "wt:4321",
          since: "2026-12-18T11:00:00.000Z",
          sort: "created_desc",
        })
      );
    });

    const clearBtn = screen.getByRole("button", { name: "清除终端筛选" });
    fireEvent.click(clearBtn);

    expect(onClearTerminalDrilldown).toHaveBeenCalledTimes(1);
    expect(
      screen.queryByText("终端: Refactor auth middleware")
    ).not.toBeInTheDocument();

    await waitFor(() => {
      const calls = vi.mocked(mockApi.queryLogs).mock.calls;
      const lastArg = calls[calls.length - 1]?.[0];
      expect(lastArg).toBeDefined();
      expect(lastArg?.terminal_key).toBeUndefined();
      expect(lastArg?.since).toBeUndefined();
      expect(lastArg?.sort).toBe("created_desc");
    });
  });

  it("sorts by duration_desc when clicking 耗时最长 and highlights slow rows with terminal attribution", async () => {
    const slowRow = makeLogRow({
      id: "req-slow",
      duration_ms: 145_000,
      client_title: "Long reasoning task",
      client_app: "Windows Terminal",
    });
    const mockApi = createMockApi({
      queryLogs: vi.fn().mockResolvedValue([slowRow]),
    });

    render(<LogsPage api={mockApi} sites={SAMPLE_SITES} onNotify={vi.fn()} />);

    expect(await screen.findByText("Long reasoning task")).toBeInTheDocument();
    expect(screen.getByText("Windows Terminal")).toBeInTheDocument();

    const durationCell = screen.getByText("2m 25s");
    expect(durationCell.className).toContain("text-rose-600");

    fireEvent.click(screen.getByRole("button", { name: "耗时最长" }));

    await waitFor(() => {
      expect(mockApi.queryLogs).toHaveBeenCalledWith(
        expect.objectContaining({
          sort: "duration_desc",
        })
      );
    });
  });

  it("switches to 终端任务汇总, fetches tasks, and drills down into 请求明细 when a task row is clicked", async () => {
    const task = makeTask();
    const mockApi = createMockApi({
      getTerminalTasks: vi.fn().mockResolvedValue({
        window: "today",
        sort: "span_desc",
        idleGapMs: 900_000,
        activeTerminals: 1,
        items: [task],
      } satisfies TerminalTasksResponse),
    });

    render(<LogsPage api={mockApi} sites={SAMPLE_SITES} onNotify={vi.fn()} />);

    fireEvent.click(screen.getByRole("button", { name: "终端任务汇总" }));

    await waitFor(() => {
      expect(mockApi.getTerminalTasks).toHaveBeenCalledWith({
        window: "today",
        sort: "span_desc",
        limit: 100,
      });
    });

    const taskBtn = await screen.findByRole("button", {
      name: /Fix retry backoff/,
    });
    fireEvent.click(taskBtn);

    expect(screen.getByText("终端: Fix retry backoff")).toBeInTheDocument();

    await waitFor(() => {
      expect(mockApi.queryLogs).toHaveBeenCalledWith(
        expect.objectContaining({
          terminal_key: "vscode:7788",
          since: "2026-12-18T11:30:00.000Z",
          until: undefined,
        })
      );
    });
  });

  it("opens trace drawer on row click and displays 来源终端 card details", async () => {
    const row = makeLogRow({
      id: "req-trace-1",
      client_title: "Debug SSE timeout",
      client_app: "WezTerm",
      client_cwd: "D:\\Kai\\Project\\Rust\\firefly",
      client_pid: 9012,
      terminal_key: "wezterm:9012",
    });
    const mockApi = createMockApi({
      queryLogs: vi.fn().mockResolvedValue([row]),
      getLogTrace: vi.fn().mockResolvedValue({
        request: row,
        attempts: [],
        plugin_executions: [],
      } satisfies RequestTrace),
    });

    render(<LogsPage api={mockApi} sites={SAMPLE_SITES} onNotify={vi.fn()} />);

    const pathText = await screen.findByText("/v1/messages");
    fireEvent.click(pathText);

    await waitFor(() => {
      expect(mockApi.getLogTrace).toHaveBeenCalledWith("req-trace-1");
    });

    const dialog = screen.getByRole("dialog", { name: "请求全链路追踪" });
    expect(await within(dialog).findByText("来源终端")).toBeInTheDocument();
    expect(within(dialog).getByText("Debug SSE timeout")).toBeInTheDocument();
    expect(within(dialog).getByText("WezTerm")).toBeInTheDocument();
    expect(within(dialog).getByText("PID: 9012")).toBeInTheDocument();
    expect(
      within(dialog).getByText(/D:\\Kai\\Project\\Rust\\firefly/)
    ).toBeInTheDocument();
    expect(
      within(dialog).getByText("Terminal Key: wezterm:9012")
    ).toBeInTheDocument();
  });
});
