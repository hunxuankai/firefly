import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { AppUpdateCard } from "../components/AppUpdateCard";
import { Layout } from "../components/Layout";
import type { AppUpdateSnapshot } from "../types";

function makeSnapshot(
  overrides: Partial<AppUpdateSnapshot> = {}
): AppUpdateSnapshot {
  return {
    status: "idle",
    currentVersion: "0.1.0",
    latestVersion: null,
    releaseNotes: null,
    releaseDate: null,
    checkedAt: null,
    downloadedBytes: 0,
    totalBytes: null,
    error: null,
    trayCheckSeq: 0,
    ...overrides,
  };
}

describe("AppUpdateCard", () => {
  it("renders available update metadata, release notes, and invokes install callback", async () => {
    const user = userEvent.setup();
    const onCheckUpdate = vi.fn().mockResolvedValue(undefined);
    const onInstallUpdate = vi.fn().mockResolvedValue(undefined);

    render(
      <AppUpdateCard
        currentVersion="0.1.0"
        desktopAvailable={true}
        updateState={makeSnapshot({
          status: "available",
          latestVersion: "0.2.0",
          releaseNotes: "- Added auto-updater\n- Improved Windows tray",
          releaseDate: "2026-12-18T10:00:00Z",
          checkedAt: "2026-12-18T11:00:00Z",
        })}
        onCheckUpdate={onCheckUpdate}
        onInstallUpdate={onInstallUpdate}
      />
    );

    expect(screen.getByText("v0.1.0")).toBeInTheDocument();
    expect(screen.getByText("发现新版本 v0.2.0")).toBeInTheDocument();
    expect(screen.getByText(/Added auto-updater/)).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "下载并安装" }));
    expect(onInstallUpdate).toHaveBeenCalledTimes(1);

    await user.click(screen.getByRole("button", { name: "检查更新" }));
    expect(onCheckUpdate).toHaveBeenCalledTimes(1);
  });

  it("renders download progress bar and disables check button while downloading", () => {
    render(
      <AppUpdateCard
        desktopAvailable={true}
        updateState={makeSnapshot({
          status: "downloading",
          latestVersion: "0.2.0",
          downloadedBytes: 5 * 1024 * 1024,
          totalBytes: 10 * 1024 * 1024,
        })}
        onCheckUpdate={vi.fn().mockResolvedValue(undefined)}
        onInstallUpdate={vi.fn().mockResolvedValue(undefined)}
      />
    );

    expect(screen.getByText(/正在下载 v0\.2\.0 更新包/)).toBeInTheDocument();
    expect(screen.getByText(/5\.0 MB \/ 10\.0 MB \(50%\)/)).toBeInTheDocument();
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "50");
    expect(screen.getByRole("button", { name: "检查更新" })).toBeDisabled();
  });

  it("renders up-to-date badge and error banner with retry option", async () => {
    const user = userEvent.setup();
    const onInstallUpdate = vi.fn().mockResolvedValue(undefined);

    const { rerender } = render(
      <AppUpdateCard
        desktopAvailable={true}
        updateState={makeSnapshot({ status: "up_to_date" })}
        onCheckUpdate={vi.fn().mockResolvedValue(undefined)}
        onInstallUpdate={onInstallUpdate}
      />
    );

    expect(screen.getByText("已是最新版本")).toBeInTheDocument();

    rerender(
      <AppUpdateCard
        desktopAvailable={true}
        updateState={makeSnapshot({
          status: "error",
          latestVersion: "0.2.0",
          error: "connection timed out",
        })}
        onCheckUpdate={vi.fn().mockResolvedValue(undefined)}
        onInstallUpdate={onInstallUpdate}
      />
    );

    expect(screen.getByText("检查或安装更新失败")).toBeInTheDocument();
    expect(screen.getByText("connection timed out")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "重试安装" }));
    expect(onInstallUpdate).toHaveBeenCalledTimes(1);
  });

  it("renders graceful fallback hint in non-desktop browser mode", () => {
    render(
      <AppUpdateCard
        currentVersion="0.1.0"
        desktopAvailable={false}
        updateState={null}
        onCheckUpdate={vi.fn().mockResolvedValue(undefined)}
        onInstallUpdate={vi.fn().mockResolvedValue(undefined)}
      />
    );

    expect(screen.getByText(/当前运行在浏览器预览模式/)).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "检查更新" })
    ).not.toBeInTheDocument();
  });
});

describe("Layout app update badge", () => {
  it("shows update version badge on Settings tab when hasAppUpdate is true", () => {
    render(
      <Layout
        activeTab="live"
        onSelectTab={vi.fn()}
        theme="system"
        onChangeTheme={vi.fn()}
        connected={true}
        proxyUrl="http://127.0.0.1:17890"
        version="0.1.0"
        activeCount={0}
        retryingCount={0}
        pluginUpdatesCount={0}
        hasAppUpdate={true}
        latestAppVersion="0.2.0"
      >
        <div>content</div>
      </Layout>
    );

    const badge = screen.getByTitle("发现新版本 v0.2.0");
    expect(badge).toBeInTheDocument();
    expect(badge).toHaveTextContent("v0.2.0");
  });
});
