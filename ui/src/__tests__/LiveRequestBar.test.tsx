import { render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LiveRequestBar } from "../components/LiveRequestBar";
import type { LiveRequest } from "../types";

const BASE_NOW = Date.parse("2026-12-18T12:00:00.000Z");

function makeRequest(overrides: Partial<LiveRequest> = {}): LiveRequest {
  return {
    request_id: "req-1",
    site_id: "anthropic-main",
    site_name: "Anthropic Main",
    protocol: "anthropic",
    path: "/v1/messages",
    session_id: null,
    session_title: null,
    terminal_key: null,
    client_title: null,
    client_title_is_explicit: false,
    client_app: null,
    client_cwd: null,
    client_pid: null,
    task_started_at: null,
    phase: "streaming",
    attempt: 1,
    retries: 0,
    retry_in_ms: null,
    next_retry_at: null,
    started_at: new Date(BASE_NOW - 5_000).toISOString(),
    elapsed_ms: 5_000,
    reason: null,
    rate_limit_kind: null,
    message: null,
    ...overrides,
  };
}

describe("LiveRequestBar", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(BASE_NOW);
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("sorts requests descending by live elapsed duration so the slowest appears first", () => {
    const fast = makeRequest({
      request_id: "req-fast",
      client_title: "Fast Terminal",
      started_at: new Date(BASE_NOW - 4_000).toISOString(),
      elapsed_ms: 4_000,
    });
    const slowest = makeRequest({
      request_id: "req-slowest",
      client_title: "Slowest Terminal",
      started_at: new Date(BASE_NOW - 140_000).toISOString(),
      elapsed_ms: 140_000,
    });
    const medium = makeRequest({
      request_id: "req-medium",
      client_title: "Medium Terminal",
      started_at: new Date(BASE_NOW - 45_000).toISOString(),
      elapsed_ms: 45_000,
    });

    const { container } = render(
      <LiveRequestBar
        requests={[fast, medium, slowest]}
        onRetryNow={vi.fn()}
        onCancel={vi.fn()}
      />
    );

    const cards = Array.from(container.querySelectorAll("[data-request-id]"));
    expect(cards.map((el) => el.getAttribute("data-request-id"))).toEqual([
      "req-slowest",
      "req-medium",
      "req-fast",
    ]);
  });

  it("renders client_title, client_app, shortCwdName(client_cwd), and dual task timer", () => {
    const req = makeRequest({
      request_id: "req-task",
      client_title: "Refactor auth flow",
      client_title_is_explicit: true,
      client_app: "Windows Terminal",
      client_cwd: "D:\\Kai\\Project\\Rust\\firefly\\",
      client_pid: 4242,
      started_at: new Date(BASE_NOW - 15_000).toISOString(),
      elapsed_ms: 15_000,
      task_started_at: new Date(BASE_NOW - 185_000).toISOString(),
    });

    render(
      <LiveRequestBar
        requests={[req]}
        onRetryNow={vi.fn()}
        onCancel={vi.fn()}
      />
    );

    expect(screen.getByText("Refactor auth flow")).toBeInTheDocument();
    const secondaryChip = screen.getByText("Windows Terminal · firefly");
    expect(secondaryChip).toBeInTheDocument();
    expect(secondaryChip).toHaveAttribute(
      "title",
      expect.stringContaining("D:\\Kai\\Project\\Rust\\firefly\\")
    );
    expect(secondaryChip).toHaveAttribute("title", expect.stringContaining("PID 4242"));

    expect(screen.getByText(/本次已耗时\s*15s/)).toBeInTheDocument();
    expect(screen.getByText(/本轮任务\s*3m 5s/)).toBeInTheDocument();
  });

  it("applies rose highlight for >= 120_000 ms and amber highlight for >= 30_000 ms", () => {
    const roseReq = makeRequest({
      request_id: "req-rose",
      client_title: "Long Build",
      started_at: new Date(BASE_NOW - 125_000).toISOString(),
      elapsed_ms: 125_000,
    });
    const amberReq = makeRequest({
      request_id: "req-amber",
      client_title: "Medium Build",
      started_at: new Date(BASE_NOW - 35_000).toISOString(),
      elapsed_ms: 35_000,
    });
    const normalReq = makeRequest({
      request_id: "req-normal",
      client_title: "Quick Ping",
      started_at: new Date(BASE_NOW - 8_000).toISOString(),
      elapsed_ms: 8_000,
    });

    render(
      <LiveRequestBar
        requests={[normalReq, amberReq, roseReq]}
        onRetryNow={vi.fn()}
        onCancel={vi.fn()}
      />
    );

    const roseElapsed = screen.getByText(/本次已耗时\s*2m 5s/);
    expect(roseElapsed).toHaveClass("text-rose-700");

    const amberElapsed = screen.getByText(/本次已耗时\s*35s/);
    expect(amberElapsed).toHaveClass("text-amber-700");

    const normalElapsed = screen.getByText(/本次已耗时\s*8\.0s/);
    expect(normalElapsed).not.toHaveClass("text-rose-700");
    expect(normalElapsed).not.toHaveClass("text-amber-700");
  });
});
