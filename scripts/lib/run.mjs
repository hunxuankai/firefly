import { spawn, spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
export const ROOT = path.resolve(__dirname, "..", "..");
export const IS_WIN = process.platform === "win32";
export const EXE_EXT = IS_WIN ? ".exe" : "";

export function formatDuration(ms) {
  if (ms < 1000) return `${ms}ms`;
  const secs = ms / 1000;
  if (secs < 60) return `${secs.toFixed(1)}s`;
  const mins = Math.floor(secs / 60);
  const rem = (secs % 60).toFixed(1);
  return `${mins}m ${rem}s`;
}

export function formatBytes(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function shouldUseShell(command) {
  // On Windows, `pnpm` is a .cmd shim and Node 22+ rejects direct spawn without shell.
  return IS_WIN && (command === "pnpm" || command === "npm" || command === "npx");
}

/**
 * Spawns a child process and returns the ChildProcess handle.
 */
export function spawnProcess(command, args, options = {}) {
  return spawn(command, args, {
    cwd: ROOT,
    stdio: "inherit",
    shell: shouldUseShell(command),
    ...options,
  });
}

/**
 * Runs a command to completion, rejecting on non-zero exit code.
 */
export function runCommand(command, args, options = {}) {
  return new Promise((resolve, reject) => {
    const child = spawnProcess(command, args, options);
    child.on("error", reject);
    child.on("close", (code, signal) => {
      if (code === 0) {
        resolve();
      } else {
        const reason = signal ? `signal ${signal}` : `exit code ${code}`;
        reject(new Error(`Command failed (${reason}): ${command} ${args.join(" ")}`));
      }
    });
  });
}

/**
 * Runs a numbered pipeline step with clear progress and timing output.
 */
export async function runStep(index, total, label, command, args, options = {}) {
  console.log(`\n[${index}/${total}] ${label}`);
  console.log(`  $ ${command} ${args.join(" ")}`);
  const start = Date.now();
  await runCommand(command, args, options);
  console.log(`  ✓ Done in ${formatDuration(Date.now() - start)}`);
}

/**
 * Cleanly terminates a spawned child process and its descendants.
 */
export function killProcessTree(child) {
  if (!child || child.exitCode !== null || child.killed || !child.pid) {
    return;
  }
  if (IS_WIN) {
    spawnSync("taskkill", ["/pid", String(child.pid), "/t", "/f"], {
      stdio: "ignore",
    });
  } else {
    try {
      child.kill("SIGTERM");
    } catch {
      // Process may have already exited.
    }
  }
}
