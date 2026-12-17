import {
  killProcessTree,
  runStep,
  spawnProcess,
} from "./lib/run.mjs";

const UI_DEV_URL = "http://localhost:1420";
const WAIT_TIMEOUT_MS = 30_000;
const POLL_INTERVAL_MS = 250;

function printHelp() {
  console.log(`Usage: pnpm dev [options]

Starts the Vite UI dev server (http://localhost:1420) and launches the
Tauri desktop shell connected to it with live HMR. Pressing Ctrl+C or
quitting the tray app stops both processes cleanly.

Options:
  --skip-plugins   Skip rebuilding built-in QuickJS plugins before startup
  -h, --help       Show this help message
`);
}

function parseArgs(argv) {
  let skipPlugins = false;
  for (const arg of argv) {
    if (arg === "--") {
      continue;
    } else if (arg === "--skip-plugins") {
      skipPlugins = true;
    } else if (arg === "-h" || arg === "--help") {
      printHelp();
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg} (use --help for usage)`);
    }
  }
  return { skipPlugins };
}

async function waitForUrl(url, viteChild, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (viteChild.exitCode !== null) {
      throw new Error(`Vite dev server exited early with code ${viteChild.exitCode}`);
    }
    try {
      const res = await fetch(url);
      if (res.ok) return;
    } catch {
      // Server not listening yet.
    }
    await new Promise((r) => setTimeout(r, POLL_INTERVAL_MS));
  }
  throw new Error(`Timed out waiting for Vite dev server at ${url}`);
}

async function main() {
  const { skipPlugins } = parseArgs(process.argv.slice(2));

  const totalSteps = skipPlugins ? 1 : 2;
  let step = 1;

  if (!skipPlugins) {
    await runStep(step++, totalSteps, "Build built-in QuickJS plugins", "pnpm", ["build:plugins"]);
  }

  console.log(`\n[${step}/${totalSteps}] Start Vite UI dev server (${UI_DEV_URL}) & Tauri desktop shell`);
  const vite = spawnProcess("pnpm", ["--dir", "ui", "dev"]);
  let tauri = null;

  const cleanup = () => {
    killProcessTree(tauri);
    killProcessTree(vite);
  };

  process.on("SIGINT", () => {
    cleanup();
    process.exit(130);
  });
  process.on("SIGTERM", () => {
    cleanup();
    process.exit(143);
  });

  try {
    await waitForUrl(UI_DEV_URL, vite, WAIT_TIMEOUT_MS);
    console.log("Vite dev server is ready. Launching Tauri desktop shell...\n");

    tauri = spawnProcess("cargo", [
      "run",
      "--manifest-path",
      "src-tauri/Cargo.toml",
    ]);

    const exitCode = await new Promise((resolve, reject) => {
      tauri.on("error", reject);
      tauri.on("close", (code) => resolve(code ?? 0));
    });

    cleanup();
    process.exit(exitCode);
  } catch (err) {
    cleanup();
    throw err;
  }
}

main().catch((err) => {
  console.error(`\nDev launch failed: ${err.message}`);
  process.exit(1);
});
