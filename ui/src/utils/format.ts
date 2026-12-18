export function formatDurationMs(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) return "-";
  if (ms < 1000) return `${Math.max(0, Math.round(ms))}ms`;
  const sec = ms / 1000;
  if (sec < 60) return `${sec.toFixed(sec < 10 ? 1 : 0)}s`;
  const mins = Math.floor(sec / 60);
  const remSec = Math.floor(sec % 60);
  if (mins < 60) return `${mins}m ${remSec}s`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return `${hours}h ${remMins}m`;
}

export function formatUptime(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return "0s";
  const totalSec = Math.floor(ms / 1000);
  const days = Math.floor(totalSec / 86400);
  const hours = Math.floor((totalSec % 86400) / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  const secs = totalSec % 60;
  if (days > 0) return `${days}d ${hours}h ${mins}m`;
  if (hours > 0) return `${hours}h ${mins}m ${secs}s`;
  if (mins > 0) return `${mins}m ${secs}s`;
  return `${secs}s`;
}

export function formatBytesToMb(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0.0 MB";
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function formatTimeShort(iso: string | null | undefined): string {
  if (!iso) return "-";
  const dt = new Date(iso);
  if (Number.isNaN(dt.getTime())) return iso;
  return dt.toLocaleTimeString("zh-CN", {
    hour12: false,
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function formatDateTime(iso: string | null | undefined): string {
  if (!iso) return "-";
  const dt = new Date(iso);
  if (Number.isNaN(dt.getTime())) return iso;
  return dt.toLocaleString("zh-CN", {
    hour12: false,
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function protocolLabel(protocol: string): string {
  switch (protocol.toLowerCase()) {
    case "openai":
      return "OpenAI";
    case "anthropic":
      return "Anthropic";
    case "gemini":
      return "Gemini";
    case "*":
      return "全协议";
    default:
      return protocol || "Unknown";
  }
}

export function protocolBadgeClass(protocol: string): string {
  switch (protocol.toLowerCase()) {
    case "anthropic":
      return "bg-amber-500/12 text-amber-700 border-amber-500/25 dark:text-amber-300 dark:border-amber-400/25";
    case "openai":
      return "bg-emerald-500/12 text-emerald-700 border-emerald-500/25 dark:text-emerald-300 dark:border-emerald-400/25";
    case "gemini":
      return "bg-sky-500/12 text-sky-700 border-sky-500/25 dark:text-sky-300 dark:border-sky-400/25";
    case "*":
      return "bg-zinc-500/10 text-zinc-700 border-zinc-400/25 dark:text-zinc-300 dark:border-zinc-600/40";
    default:
      return "bg-zinc-500/10 text-zinc-600 border-zinc-400/25 dark:text-zinc-400 dark:border-zinc-700";
  }
}

export function rateLimitLabel(kind: string | null | undefined): string {
  if (!kind) return "";
  const map: Record<string, string> = {
    rpm: "RPM 限流",
    tpm: "TPM 限流",
    concurrency: "并发拥堵",
    quota: "额度受限",
    overloaded: "服务过载",
    rate_limit: "触发限流",
    server_error: "上游 5xx",
    network: "网络波动",
    encrypted_content: "密文校验异常",
  };
  return map[kind.toLowerCase()] ?? kind;
}

export function phaseLabel(phase: string): string {
  const map: Record<string, string> = {
    connecting: "连接中",
    sending: "发送请求",
    waiting_headers: "等待首包",
    streaming: "流式传输中",
    retrying: "等待重试",
    done: "已完成",
  };
  return map[phase] ?? phase;
}

export function statusColorClass(status: number | null | undefined): string {
  if (status === null || status === undefined) {
    return "text-zinc-500 dark:text-zinc-400";
  }
  if (status >= 200 && status < 300) {
    return "text-emerald-600 dark:text-emerald-400";
  }
  if (status === 429) {
    return "text-amber-600 dark:text-amber-400";
  }
  if (status >= 400) {
    return "text-rose-600 dark:text-rose-400";
  }
  return "text-sky-600 dark:text-sky-400";
}

export function shortCwdName(cwd: string | null | undefined): string | null {
  if (!cwd) return null;
  const trimmed = cwd.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return null;
  const parts = trimmed.split(/[\\/]+/).filter(Boolean);
  const last = parts[parts.length - 1];
  if (!last || last.endsWith(":")) {
    return null;
  }
  return last;
}

export function durationHighlightClass(ms: number | null | undefined): string {
  if (ms !== null && ms !== undefined && Number.isFinite(ms)) {
    if (ms >= 120_000) {
      return "font-semibold text-rose-600 dark:text-rose-400";
    }
    if (ms >= 30_000) {
      return "font-semibold text-amber-600 dark:text-amber-300";
    }
  }
  return "text-zinc-600 dark:text-zinc-300";
}

export function durationBadgeClass(ms: number | null | undefined): string {
  if (ms !== null && ms !== undefined && Number.isFinite(ms)) {
    if (ms >= 120_000) {
      return "bg-rose-500/15 text-rose-700 dark:text-rose-300";
    }
    if (ms >= 30_000) {
      return "bg-amber-500/15 text-amber-700 dark:text-amber-300";
    }
  }
  return "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300";
}

const LOCAL_PROXY_RELAY_PATTERNS = [
  "verge-mihomo",
  "mihomo",
  "clash",
  "sing-box",
  "v2ray",
  "xray",
  "hysteria",
  "nekobox",
  "flclash",
  "privoxy",
  "shadowsocks",
];

/**
 * Returns true when an attributed client app or title looks like a local proxy kernel
 * (e.g. Clash Verge / mihomo / sing-box) relaying loopback traffic to Firefly because
 * `NO_PROXY` does not bypass `127.0.0.1` / `localhost`.
 */
export function isLocalProxyRelayClient(
  appOrTitle: string | null | undefined
): boolean {
  if (!appOrTitle) return false;
  const normalized = appOrTitle
    .trim()
    .toLowerCase()
    .replace(/\.exe$/i, "");
  if (!normalized) return false;
  return LOCAL_PROXY_RELAY_PATTERNS.some(
    (pat) =>
      normalized === pat ||
      normalized.startsWith(`${pat}-`) ||
      normalized.startsWith(`${pat}_`) ||
      normalized.startsWith(`${pat} `) ||
      normalized.endsWith(`-${pat}`)
  );
}

export async function copyToClipboard(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // fallback below
  }
  try {
    const el = document.createElement("textarea");
    el.value = text;
    el.style.position = "fixed";
    el.style.opacity = "0";
    document.body.appendChild(el);
    el.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(el);
    return ok;
  } catch {
    return false;
  }
}
