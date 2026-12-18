import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { TerminalTaskBoard } from "../components/TerminalTaskBoard";
import type { TerminalTaskSummary } from "../types";

const BASE_NOW = Date.parse("2026-12-18T12:00:00.000Z");

function makeTask(overrides: Partial<TerminalTaskSummary> = {}): TerminalTaskSummary {
  return {
    task_id: "task-1",
    terminal_key: "wt:1001",
    client_title: "Frontend refactor",
    client_app: "Windows Terminal",
    client_cwd: "D:\\Kai\\Project\\Rust\\firefly",
    client_pid: 1001,
    is_active: true,
    is_retrying: false,
    started_at: new Date(BASE_NOW - 150_000).toISOString(),
    last_active_at: new Date(BASE_NOW).toISOString(),
    span_duration_ms: 150_000,
    model_duration_ms: 95_000,
    max_request_duration_ms: 48_000,
    request_count: 4,
    retry_count: 1,
    error_count: 0,
    active_request_ids: ["req-1"],
    ...overrides,
  };
}

describe("TerminalTaskBoard", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(BASE_NOW);
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("renders active and idle tasks with terminal metadata, durations, counts, and active badge", () => {
    const activeTask = makeTask();
    const idleTask = makeTask({
      task_id: "task-2",
      terminal_key: "vscode:2002",
      client_title: "Backend API tests",
      client_app: "VS Code",
      client_cwd: "/home/dev/services/billing/",
      client_pid: 2002,
      is_active: false,
      is_retrying: false,
      started_at: new Date(BASE_NOW - 600_000).toISOString(),
      last_active_at: new Date(BASE_NOW - 540_000).toISOString(),
      span_duration_ms: 42_000,
      model_duration_ms: 28_000,
      max_request_duration_ms: 14_000,
      request_count: 3,
      retry_count: 0,
      error_count: 1,
      active_request_ids: [],
    });

    render(
      <TerminalTaskBoard
        tasks={[activeTask, idleTask]}
        activeTerminals={1}
        window="today"
        sort="span_desc"
        onChangeWindow={vi.fn()}
        onChangeSort={vi.fn()}
        onSelectTask={vi.fn()}
      />
    );

    expect(screen.getByText("终端任务耗时排行")).toBeInTheDocument();
    expect(screen.getByText("1 个终端活跃")).toBeInTheDocument();

    expect(screen.getByText("Frontend refactor")).toBeInTheDocument();
    expect(screen.getByText("Windows Terminal · firefly")).toBeInTheDocument();
    expect(screen.getByText("2m 30s")).toBeInTheDocument();
    expect(screen.getByText("模型 1m 35s")).toBeInTheDocument();
    expect(screen.getByText("4 次")).toBeInTheDocument();
    expect(screen.getByText("重试 1")).toBeInTheDocument();

    expect(screen.getByText("Backend API tests")).toBeInTheDocument();
    expect(screen.getByText("VS Code · billing")).toBeInTheDocument();
    expect(screen.getByText("42s")).toBeInTheDocument();
    expect(screen.getByText("模型 28s")).toBeInTheDocument();
    expect(screen.getByText("3 次")).toBeInTheDocument();
    expect(screen.getByText("错误 1")).toBeInTheDocument();
  });

  it("invokes onChangeSort and onChangeWindow when segmented controls are clicked", () => {
    const onChangeWindow = vi.fn();
    const onChangeSort = vi.fn();

    render(
      <TerminalTaskBoard
        tasks={[makeTask()]}
        window="today"
        sort="span_desc"
        onChangeWindow={onChangeWindow}
        onChangeSort={onChangeSort}
        onSelectTask={vi.fn()}
      />
    );

    fireEvent.click(screen.getByRole("button", { name: "模型耗时" }));
    expect(onChangeSort).toHaveBeenCalledWith("model_desc");

    fireEvent.click(screen.getByRole("button", { name: "24h" }));
    expect(onChangeWindow).toHaveBeenCalledWith("24h");
  });

  it("invokes onSelectTask with the clicked task object", () => {
    const task = makeTask({ task_id: "task-click", client_title: "Inspect Me" });
    const onSelectTask = vi.fn();

    render(
      <TerminalTaskBoard
        tasks={[task]}
        window="today"
        sort="span_desc"
        onChangeWindow={vi.fn()}
        onChangeSort={vi.fn()}
        onSelectTask={onSelectTask}
      />
    );

    const rowButton = screen.getByRole("button", { name: /Inspect Me/ });
    fireEvent.click(rowButton);
    expect(onSelectTask).toHaveBeenCalledTimes(1);
    expect(onSelectTask).toHaveBeenCalledWith(task);
  });

  it("shows NO_PROXY hint banner and relay badge when traffic comes through a local proxy kernel like verge-mihomo", () => {
    const relayTask = makeTask({
      task_id: "task-relay",
      client_title: "verge-mihomo",
      client_app: "verge-mihomo",
      client_cwd: null,
      is_active: false,
      active_request_ids: [],
    });

    const { rerender } = render(
      <TerminalTaskBoard
        tasks={[relayTask]}
        window="today"
        sort="span_desc"
        onChangeWindow={vi.fn()}
        onChangeSort={vi.fn()}
        onSelectTask={vi.fn()}
      />
    );

    expect(screen.getByRole("note")).toHaveTextContent(
      "NO_PROXY=127.0.0.1,localhost,::1"
    );
    expect(screen.getByText("代理中转")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "复制 NO_PROXY" })).toBeInTheDocument();

    // Non-proxy terminal tasks should not display the hint banner.
    rerender(
      <TerminalTaskBoard
        tasks={[makeTask()]}
        window="today"
        sort="span_desc"
        onChangeWindow={vi.fn()}
        onChangeSort={vi.fn()}
        onSelectTask={vi.fn()}
      />
    );
    expect(screen.queryByRole("note")).not.toBeInTheDocument();
    expect(screen.queryByText("代理中转")).not.toBeInTheDocument();
  });
});
