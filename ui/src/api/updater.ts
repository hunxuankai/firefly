import type { AppUpdateSnapshot } from "../types";

export const RELEASES_PAGE_URL = "https://github.com/hunxuankai/firefly/releases";

function getTauriInvoke():
  | (<T>(cmd: string, args?: Record<string, unknown>) => Promise<T>)
  | null {
  if (typeof window === "undefined") {
    return null;
  }
  const invoke = window.__TAURI_INTERNALS__?.invoke;
  return typeof invoke === "function" ? invoke : null;
}

export function isDesktopUpdaterAvailable(): boolean {
  return getTauriInvoke() !== null;
}

export async function getAppUpdateState(): Promise<AppUpdateSnapshot | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  return invoke<AppUpdateSnapshot>("get_app_update_state");
}

export async function checkAppUpdate(): Promise<AppUpdateSnapshot | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  return invoke<AppUpdateSnapshot>("check_app_update");
}

export async function installAppUpdate(): Promise<AppUpdateSnapshot | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  return invoke<AppUpdateSnapshot>("install_app_update");
}
