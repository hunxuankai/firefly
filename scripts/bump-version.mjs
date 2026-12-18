import { readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { ROOT } from "./lib/run.mjs";

const SEMVER_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;

const TARGETS = [
  {
    label: "Cargo.toml ([workspace.package])",
    relPath: "Cargo.toml",
    kind: "toml",
    section: "[workspace.package]",
  },
  {
    label: "src-tauri/Cargo.toml ([package])",
    relPath: "src-tauri/Cargo.toml",
    kind: "toml",
    section: "[package]",
  },
  {
    label: "src-tauri/tauri.conf.json",
    relPath: "src-tauri/tauri.conf.json",
    kind: "json",
  },
  {
    label: "ui/package.json",
    relPath: "ui/package.json",
    kind: "json",
  },
];

function printHelp() {
  console.log(`Usage:
  pnpm version:bump <version>          Bump all 4 Firefly manifests to <version> (e.g. 0.2.0)
  pnpm version:bump --check [expected] Verify all 4 manifests share the same version (and optionally match [expected])
`);
}

function normalizeVersion(raw) {
  return String(raw ?? "").trim().replace(/^v/i, "");
}

function assertValidSemver(version) {
  if (!SEMVER_RE.test(version)) {
    throw new Error(
      `Invalid SemVer version "${version}". Expected format like 0.2.0 or 0.2.0-beta.1`
    );
  }
}

function readTomlSectionVersion(content, sectionHeader, relPath) {
  const lines = content.split(/\r?\n/);
  let inSection = false;
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed.startsWith("[")) {
      inSection = trimmed === sectionHeader;
      continue;
    }
    if (inSection) {
      const m = trimmed.match(/^version\s*=\s*"([^"]+)"/);
      if (m) return m[1];
    }
  }
  throw new Error(`Could not find version field under ${sectionHeader} in ${relPath}`);
}

function replaceTomlSectionVersion(content, sectionHeader, nextVersion, relPath) {
  const eol = content.includes("\r\n") ? "\r\n" : "\n";
  const lines = content.split(/\r?\n/);
  let inSection = false;
  let replaced = false;

  const updated = lines.map((line) => {
    const trimmed = line.trim();
    if (trimmed.startsWith("[")) {
      inSection = trimmed === sectionHeader;
      return line;
    }
    if (inSection && !replaced && /^version\s*=\s*"[^"]+"/.test(trimmed)) {
      replaced = true;
      return line.replace(/(version\s*=\s*")[^"]+(")/, `$1${nextVersion}$2`);
    }
    return line;
  });

  if (!replaced) {
    throw new Error(`Could not update version field under ${sectionHeader} in ${relPath}`);
  }
  return updated.join(eol);
}

function readJsonVersion(content, relPath) {
  const parsed = JSON.parse(content);
  if (typeof parsed.version !== "string" || !parsed.version.trim()) {
    throw new Error(`Missing string "version" field in ${relPath}`);
  }
  return parsed.version;
}

function replaceJsonVersion(content, nextVersion, relPath) {
  const updated = content.replace(
    /("version"\s*:\s*")([^"]+)(")/,
    `$1${nextVersion}$3`
  );
  if (readJsonVersion(updated, relPath) !== nextVersion) {
    throw new Error(`Failed to update "version" field in ${relPath}`);
  }
  return updated;
}

async function readAllVersions() {
  const results = [];
  for (const target of TARGETS) {
    const absPath = path.join(ROOT, target.relPath);
    const content = await readFile(absPath, "utf8");
    const version =
      target.kind === "toml"
        ? readTomlSectionVersion(content, target.section, target.relPath)
        : readJsonVersion(content, target.relPath);
    results.push({ ...target, absPath, content, version });
  }
  return results;
}

async function runCheck(expectedRaw) {
  const items = await readAllVersions();
  const unique = new Set(items.map((item) => item.version));

  for (const item of items) {
    assertValidSemver(item.version);
  }

  if (unique.size > 1) {
    console.error("Version mismatch across Firefly manifests:");
    for (const item of items) {
      console.error(`  - ${item.label}: ${item.version}`);
    }
    console.error("\nRun `pnpm version:bump <version>` to synchronize all manifests.");
    process.exit(1);
  }

  const actual = items[0].version;
  if (expectedRaw) {
    const expected = normalizeVersion(expectedRaw);
    assertValidSemver(expected);
    if (actual !== expected) {
      console.error(
        `Manifest version (${actual}) does not match expected version (${expected}).`
      );
      console.error(`Run \`pnpm version:bump ${expected}\` before tagging v${expected}.`);
      process.exit(1);
    }
  }

  console.log(`All ${items.length} Firefly manifests are synchronized at v${actual}.`);
}

async function runBump(versionRaw) {
  const nextVersion = normalizeVersion(versionRaw);
  assertValidSemver(nextVersion);

  const items = await readAllVersions();
  for (const item of items) {
    const nextContent =
      item.kind === "toml"
        ? replaceTomlSectionVersion(item.content, item.section, nextVersion, item.relPath)
        : replaceJsonVersion(item.content, nextVersion, item.relPath);
    await writeFile(item.absPath, nextContent, "utf8");
    console.log(`  updated ${item.relPath}: ${item.version} -> ${nextVersion}`);
  }

  console.log(`\nBumped Firefly version to ${nextVersion}.`);
  console.log("Next steps:");
  console.log(`  git add -A && git commit -m "chore(release): bump version to v${nextVersion}"`);
  console.log(`  git tag v${nextVersion} && git push origin main --tags`);
}

async function main() {
  const args = process.argv.slice(2).filter((arg) => arg !== "--");
  if (args.length === 0 || args.includes("-h") || args.includes("--help")) {
    printHelp();
    process.exit(args.length === 0 ? 1 : 0);
  }

  if (args[0] === "--check") {
    await runCheck(args[1]);
    return;
  }

  await runBump(args[0]);
}

main().catch((err) => {
  console.error(`Error: ${err.message}`);
  process.exit(1);
});
