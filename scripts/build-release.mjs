import { copyFile, mkdir, stat } from "node:fs/promises";
import path from "node:path";
import {
  EXE_EXT,
  ROOT,
  formatBytes,
  formatDuration,
  runStep,
} from "./lib/run.mjs";

function printHelp() {
  console.log(`Usage: pnpm build:release [options]

Builds release artifacts for Firefly in the correct dependency order
and copies final executables into dist/release/.

Options:
  --desktop-only   Build only plugins, UI, and Tauri desktop executable
  --cli-only       Build only plugins and headless CLI executable
  -h, --help       Show this help message
`);
}

function parseArgs(argv) {
  let desktopOnly = false;
  let cliOnly = false;

  for (const arg of argv) {
    if (arg === "--") {
      continue;
    } else if (arg === "--desktop-only") {
      desktopOnly = true;
    } else if (arg === "--cli-only") {
      cliOnly = true;
    } else if (arg === "-h" || arg === "--help") {
      printHelp();
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg} (use --help for usage)`);
    }
  }

  if (desktopOnly && cliOnly) {
    throw new Error("--desktop-only and --cli-only cannot be used together");
  }

  return {
    buildCli: !desktopOnly,
    buildDesktop: !cliOnly,
  };
}

async function main() {
  const { buildCli, buildDesktop } = parseArgs(process.argv.slice(2));
  const startedAt = Date.now();

  const steps = [
    {
      label: "Build built-in QuickJS plugins",
      command: "pnpm",
      args: ["build:plugins"],
    },
  ];

  if (buildDesktop) {
    steps.push({
      label: "Build production React desktop UI",
      command: "pnpm",
      args: ["build:ui"],
    });
  }

  if (buildCli) {
    steps.push({
      label: "Build release Rust CLI & headless daemon (firefly)",
      command: "cargo",
      args: ["build", "--release", "--bin", "firefly"],
    });
  }

  if (buildDesktop) {
    steps.push({
      label: "Build release Tauri 2 desktop shell (embedded UI via custom-protocol)",
      command: "cargo",
      args: [
        "build",
        "--release",
        "--manifest-path",
        "src-tauri/Cargo.toml",
        "--features",
        "custom-protocol",
      ],
    });
  }

  for (let i = 0; i < steps.length; i++) {
    const s = steps[i];
    await runStep(i + 1, steps.length, s.label, s.command, s.args);
  }

  // Collect release executables into dist/release/
  const releaseDir = path.join(ROOT, "dist", "release");
  await mkdir(releaseDir, { recursive: true });

  const outputs = [];
  if (buildCli) {
    const binName = `firefly${EXE_EXT}`;
    const src = path.join(ROOT, "target", "release", binName);
    const dst = path.join(releaseDir, binName);
    await copyFile(src, dst);
    const info = await stat(dst);
    outputs.push({ name: binName, path: dst, size: info.size });
  }
  if (buildDesktop) {
    const binName = `firefly-desktop${EXE_EXT}`;
    const src = path.join(ROOT, "src-tauri", "target", "release", binName);
    const dst = path.join(releaseDir, binName);
    await copyFile(src, dst);
    const info = await stat(dst);
    outputs.push({ name: binName, path: dst, size: info.size });
  }

  console.log(`\nRelease build completed in ${formatDuration(Date.now() - startedAt)}:`);
  for (const out of outputs) {
    console.log(`  - ${out.name} (${formatBytes(out.size)}) -> ${path.relative(ROOT, out.path)}`);
  }
}

main().catch((err) => {
  console.error(`\nRelease build failed: ${err.message}`);
  process.exit(1);
});
