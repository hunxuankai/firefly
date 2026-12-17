import { formatDuration, runStep } from "./lib/run.mjs";

function printHelp() {
  console.log(`Usage: pnpm check [options]

Runs the full Firefly verification suite (plugins, UI, Rust workspace,
Tauri desktop shell, and clippy).

Options:
  --quick      Skip cargo clippy lint passes (faster local feedback)
  -h, --help   Show this help message
`);
}

function parseArgs(argv) {
  let quick = false;
  for (const arg of argv) {
    if (arg === "--") {
      continue;
    } else if (arg === "--quick") {
      quick = true;
    } else if (arg === "-h" || arg === "--help") {
      printHelp();
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg} (use --help for usage)`);
    }
  }
  return { quick };
}

async function main() {
  const { quick } = parseArgs(process.argv.slice(2));
  const startedAt = Date.now();

  const steps = [
    {
      label: "Build built-in QuickJS plugins",
      command: "pnpm",
      args: ["build:plugins"],
    },
    {
      label: "Run plugin SDK & built-in plugin tests",
      command: "pnpm",
      args: ["test:plugins"],
    },
    {
      label: "Run React UI unit tests",
      command: "pnpm",
      args: ["test:ui"],
    },
    {
      label: "Typecheck and build React UI",
      command: "pnpm",
      args: ["build:ui"],
    },
    {
      label: "Run Rust workspace tests (core, plugins, cli)",
      command: "cargo",
      args: ["test", "--workspace"],
    },
    {
      label: "Run Tauri desktop shell unit tests",
      command: "cargo",
      args: ["test", "--manifest-path", "src-tauri/Cargo.toml"],
    },
    {
      label: "Check Tauri desktop shell with embedded custom-protocol",
      command: "cargo",
      args: [
        "check",
        "--manifest-path",
        "src-tauri/Cargo.toml",
        "--features",
        "custom-protocol",
      ],
    },
  ];

  if (!quick) {
    steps.push(
      {
        label: "Run cargo clippy on Rust workspace",
        command: "cargo",
        args: ["clippy", "--workspace", "--all-targets"],
      },
      {
        label: "Run cargo clippy on Tauri desktop shell",
        command: "cargo",
        args: [
          "clippy",
          "--manifest-path",
          "src-tauri/Cargo.toml",
          "--all-targets",
        ],
      },
    );
  }

  for (let i = 0; i < steps.length; i++) {
    const s = steps[i];
    await runStep(i + 1, steps.length, s.label, s.command, s.args);
  }

  console.log(`\nAll ${steps.length} checks passed in ${formatDuration(Date.now() - startedAt)}.`);
}

main().catch((err) => {
  console.error(`\nVerification failed: ${err.message}`);
  process.exit(1);
});
