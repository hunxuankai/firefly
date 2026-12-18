# Firefly Windows NSIS Release & In-App Updater Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add an automated Windows NSIS + CLI GitHub Actions release pipeline (`latest.json` + signed installer) and Tauri 2 in-app auto-updater (`tauri-plugin-updater`) with silent startup check, tray integration, and Settings UI.

**Architecture:** Rust (`src-tauri/src/updater.rs`) owns all `tauri-plugin-updater` state and operations so updates respect `config.default_proxy_url`, survive lightweight-tray WebView destruction, and shut down embedded proxy/Control API servers via `on_before_exit` before NSIS launches. React UI (`ui/src/api/updater.ts`, `AppUpdateCard.tsx`, `Layout.tsx`, `App.tsx`) communicates through `window.__TAURI_INTERNALS__?.invoke` with zero `@tauri-apps/*` npm dependencies. GitHub Actions uses `tauri-apps/tauri-action@v1` to build/sign the NSIS installer, generate `latest.json`, and publish directly alongside a standalone `firefly.exe` CLI archive.

**Tech Stack:** Tauri 2 (`tauri-plugin-updater`), Rust (`url`, `chrono`, `tokio`), GitHub Actions (`tauri-apps/tauri-action@v1`, `gh`), React 19 + TypeScript + Tailwind CSS + Vitest, Node.js ESM (`scripts/bump-version.mjs`).

---

## File Map

- Create: `scripts/bump-version.mjs` — Synchronize and validate versions across `Cargo.toml`, `src-tauri/Cargo.toml`, `src-tauri/tauri.conf.json`, and `ui/package.json`.
- Modify: `package.json` — Register `"version:bump"` script.
- Create: `.github/workflows/release.yml` — Windows NSIS release + `latest.json` + standalone CLI zip workflow.
- Modify: `src-tauri/tauri.conf.json` — Configure NSIS target, `createUpdaterArtifacts`, `beforeBuildCommand`, and `plugins.updater`.
- Modify: `src-tauri/Cargo.toml` — Add `tauri-plugin-updater`, `url`, and `chrono`.
- Create: `src-tauri/src/updater.rs` — Updater state machine, proxy helper, `on_before_exit` shutdown wiring, startup silent check, Tauri commands, and unit tests.
- Modify: `src-tauri/src/lib.rs` — Register updater plugin/state/commands, add tray `"check_update"` item, spawn startup silent check.
- Modify: `ui/src/types.ts` — Add `AppUpdateStatus` and `AppUpdateSnapshot`.
- Create: `ui/src/api/updater.ts` — Tauri invoke bridge with graceful browser fallback.
- Create: `ui/src/components/AppUpdateCard.tsx` — Settings page update card (status, release notes, download progress bar, check/install buttons).
- Modify: `ui/src/components/Layout.tsx` — Optional amber update badge on `"settings"` nav item.
- Modify: `ui/src/pages/SettingsPage.tsx` — Render `AppUpdateCard`.
- Modify: `ui/src/App.tsx` — Load/poll updater state, handle `trayCheckSeq` tab switch, pass props to `Layout` and `SettingsPage`.
- Create: `ui/src/__tests__/AppUpdateCard.test.tsx` — Vitest unit tests for `AppUpdateCard` and `Layout` update badge.

---

### Task 1: Generate Signing Keypair, Configure GitHub Secret & Update `src-tauri/tauri.conf.json`

**Files:**
- Modify: `src-tauri/tauri.conf.json`

- [ ] **Step 1: Generate Ed25519 Tauri signing keypair outside repo**

Run:
```bash
mkdir -p "$HOME/.tauri"
pnpm dlx @tauri-apps/cli signer generate -w "$HOME/.tauri/firefly.key" --ci --force
```
Expected: Creates `~/.tauri/firefly.key` (private key, never committed) and `~/.tauri/firefly.key.pub` (public key).

- [ ] **Step 2: Configure GitHub repository secret `TAURI_SIGNING_PRIVATE_KEY`**

Run:
```bash
gh secret set TAURI_SIGNING_PRIVATE_KEY --repo hunxuankai/firefly < "$HOME/.tauri/firefly.key"
gh secret list --repo hunxuankai/firefly
```
Expected: `TAURI_SIGNING_PRIVATE_KEY` appears in secret list.

- [ ] **Step 3: Update `src-tauri/tauri.conf.json` with NSIS + updater config and generated pubkey**

Update `src-tauri/tauri.conf.json` to:
- set `build.beforeBuildCommand` to `"pnpm build:plugins && pnpm build:ui"`
- set `bundle.targets` to `["nsis"]`
- set `bundle.createUpdaterArtifacts` to `true`
- add `bundle.windows.nsis` (`installMode: "currentUser"`, `languages: ["SimpChinese", "English"]`)
- add `plugins.updater` with the generated public key content from `~/.tauri/firefly.key.pub`, `endpoints: ["https://github.com/hunxuankai/firefly/releases/latest/download/latest.json"]`, and `windows: { "installMode": "passive" }`.

- [ ] **Step 4: Verify `tauri.conf.json` is valid JSON**

Run: `node -e "JSON.parse(require('fs').readFileSync('src-tauri/tauri.conf.json','utf8')); console.log('OK')"`
Expected: `OK`

---

### Task 2: Create Version Sync Script (`scripts/bump-version.mjs`)

**Files:**
- Create: `scripts/bump-version.mjs`
- Modify: `package.json`

- [ ] **Step 1: Write `scripts/bump-version.mjs`**

Implement CLI supporting:
- `node scripts/bump-version.mjs <x.y.z>` — validates SemVer (`^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$`), updates `Cargo.toml` (`[workspace.package]` section `version = "..."`), `src-tauri/Cargo.toml` (`[package]` section `version = "..."`), `src-tauri/tauri.conf.json` (`version`), and `ui/package.json` (`version`).
- `node scripts/bump-version.mjs --check [expected]` — reads all 4 versions, verifies they match each other and optional `expected` (strips leading `v` if provided), exits non-zero with clear diagnostics on mismatch.

- [ ] **Step 2: Add `"version:bump"` script to root `package.json`**

Add `"version:bump": "node scripts/bump-version.mjs"` in `package.json` `scripts`.

- [ ] **Step 3: Verify `--check` mode passes on valid version and fails on mismatch**

Run:
```bash
pnpm version:bump --check 0.1.0
node scripts/bump-version.mjs --check 9.9.9 && exit 1 || echo "Mismatch correctly rejected"
```
Expected: First command succeeds (`0.1.0` consistent across 4 files), second fails and prints `"Mismatch correctly rejected"`.

---

### Task 3: Add GitHub Actions Windows Release Workflow

**Files:**
- Create: `.github/workflows/release.yml`

- [ ] **Step 1: Create `.github/workflows/release.yml`**

Workflow details:
- Triggers: `push.tags: ["v*"]` and `workflow_dispatch`
- `permissions: { contents: write }`
- Job `release-windows` on `windows-latest` (`shell: bash` where appropriate or `pwsh`):
  1. `actions/checkout@v4`
  2. `pnpm/action-setup@v4` (version 10/11 or auto-detect) + `actions/setup-node@v4` (`node-version: 22`, `cache: pnpm`)
  3. `dtolnay/rust-toolchain@stable`
  4. `swatinem/rust-cache@v2` with `workspaces: | . -> target \n src-tauri -> target`
  5. Resolve & verify release version:
     - If triggered by tag `v*`, run `node scripts/bump-version.mjs --check "${GITHUB_REF_NAME#v}"`
     - Else run `node scripts/bump-version.mjs --check`
     - Export `RELEASE_VERSION` to `$GITHUB_OUTPUT`
  6. `pnpm install --frozen-lockfile`
  7. `pnpm build:plugins`
  8. `tauri-apps/tauri-action@v1` with `GITHUB_TOKEN`, `TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, `tagName: v__VERSION__`, `releaseName: Firefly v__VERSION__`, `releaseDraft: false`, `prerelease: false`, `generateReleaseNotes: true`, `uploadUpdaterJson: true`, `updaterJsonPreferNsis: true`, `uploadUpdaterSignatures: true`
  9. Build standalone CLI (`cargo build --release --bin firefly`), compress `target/release/firefly.exe` into `firefly-cli-v<version>-windows-x86_64.zip`, write `.sha256`, and upload both to Release `v<version>` via `gh release upload --clobber`.

- [ ] **Step 2: Validate YAML syntax**

Run: `node -e "const fs=require('fs'); const s=fs.readFileSync('.github/workflows/release.yml','utf8'); if(!s.includes('tauri-apps/tauri-action@v1')) throw new Error('missing action'); console.log('Workflow file present:', s.split('\n').length, 'lines')"`
Expected: Prints line count without error.

---

### Task 4: Implement Rust Updater Engine & Tray Integration

**Files:**
- Modify: `src-tauri/Cargo.toml`
- Create: `src-tauri/src/updater.rs`
- Modify: `src-tauri/src/lib.rs`

- [ ] **Step 1: Add Rust dependencies to `src-tauri/Cargo.toml`**

Add:
- `chrono = { version = "0.4", features = ["serde"] }`
- `tauri-plugin-updater = "2"`
- `url = "2"`

- [ ] **Step 2: Create `src-tauri/src/updater.rs` with state model, commands, startup check, and unit tests**

Include:
- `AppUpdateStatus` (`#[serde(rename_all = "snake_case")]`)
- `AppUpdateSnapshot` (`#[serde(rename_all = "camelCase")]`)
- `AppUpdaterState` holding `RwLock<AppUpdateSnapshot>`, `Mutex<Option<tauri_plugin_updater::Update>>`, and `tokio::sync::Mutex<()>` operation lock
- `parse_proxy_url(raw: Option<&str>) -> Option<Url>` (logs warning on invalid URL and falls back to `None`)
- `check_for_update_inner(app: &AppHandle, from_tray: bool) -> AppUpdateSnapshot`
- `install_pending_update_inner(app: &AppHandle) -> AppUpdateSnapshot` (spawns background download & install, updates progress bytes on each chunk, hooks `.on_before_exit` to set `quitting = true` and call `DesktopState::shutdown_servers()`)
- `spawn_startup_update_check(app_handle: AppHandle, shutdown: CancellationToken)` (5s cancellable delay)
- Tauri commands: `get_app_update_state`, `check_app_update`, `install_app_update`
- Unit tests for serialization, `parse_proxy_url`, state transitions, download progress tracking, and `tray_check_seq`

- [ ] **Step 3: Wire updater into `src-tauri/src/lib.rs`**

- Add `mod updater;`
- Register `.plugin(tauri_plugin_updater::Builder::new().build())`
- Register commands `updater::get_app_update_state`, `updater::check_app_update`, `updater::install_app_update`
- Manage `AppUpdaterState::new()` in `setup()`
- Add `"check_update"` (`"检查更新"`) tray menu item: increments `tray_check_seq`, opens/focuses main window, spawns `check_for_update_inner`
- Call `updater::spawn_startup_update_check(app.handle().clone(), shutdown_token.clone())`

- [ ] **Step 4: Run Rust tests for `src-tauri`**

Run: `cargo test --manifest-path src-tauri/Cargo.toml`
Expected: All existing and new updater unit tests compile and pass.

---

### Task 5: Implement Frontend Updater Bridge, Sidebar Badge & Settings Update Card

**Files:**
- Modify: `ui/src/types.ts`
- Create: `ui/src/api/updater.ts`
- Create: `ui/src/components/AppUpdateCard.tsx`
- Modify: `ui/src/components/Layout.tsx`
- Modify: `ui/src/pages/SettingsPage.tsx`
- Modify: `ui/src/App.tsx`
- Create: `ui/src/__tests__/AppUpdateCard.test.tsx`

- [ ] **Step 1: Add `AppUpdateStatus` & `AppUpdateSnapshot` to `ui/src/types.ts`**

Add matching TypeScript interfaces (`camelCase` fields, `snake_case` status union).

- [ ] **Step 2: Create `ui/src/api/updater.ts`**

Expose `RELEASES_PAGE_URL`, `isDesktopUpdaterAvailable()`, `getAppUpdateState()`, `checkAppUpdate()`, and `installAppUpdate()` using `window.__TAURI_INTERNALS__?.invoke`.

- [ ] **Step 3: Create `ui/src/components/AppUpdateCard.tsx`**

Render:
- Current version, status pill, last checked timestamp, Releases link
- Available update panel with version, date, scrollable release notes, and primary `"下载并安装"` button + restart hint
- Downloading progress bar (`downloadedBytes / totalBytes`, percentage)
- Error banner when `status === "error"`
- `"检查更新"` button
- Friendly browser-mode fallback when desktop updater is unavailable

- [ ] **Step 4: Update `ui/src/components/Layout.tsx`**

Add optional `hasAppUpdate?: boolean` and `latestAppVersion?: string | null` props; render amber badge on `"settings"` nav item when `hasAppUpdate` is true.

- [ ] **Step 5: Wire `AppUpdateCard` into `ui/src/pages/SettingsPage.tsx` and updater lifecycle into `ui/src/App.tsx`**

- Pass `appUpdate`, `desktopUpdaterAvailable`, `onCheckAppUpdate`, `onInstallAppUpdate`, `appVersion` from `App.tsx` to `SettingsPage`.
- In `App.tsx`: fetch initial updater state, refresh on window `focus`, poll during startup check (`idle`/`checking`, capped) and during active download (`downloading`/`installing`, 250ms), switch `activeTab` to `"settings"` when `trayCheckSeq` increases, pass `hasAppUpdate` / `latestAppVersion` to `Layout`.

- [ ] **Step 6: Write and run Vitest unit tests (`ui/src/__tests__/AppUpdateCard.test.tsx`)**

Cover:
- Available state renders version, release notes, triggers `onInstallUpdate`
- Downloading state renders progress bar and percentage
- Up-to-date and error states render expected text and allow re-checking
- Browser fallback renders non-desktop hint
- `Layout` renders update badge on `"系统设置"` when `hasAppUpdate` is true

Run: `pnpm test:ui`
Expected: All Vitest suites pass.

---

### Task 6: Full Verification & Security Check

- [ ] **Step 1: Run full verification suite**

Run:
```bash
pnpm version:bump --check
pnpm test:ui
pnpm build:ui
cargo test --manifest-path src-tauri/Cargo.toml
cargo check --manifest-path src-tauri/Cargo.toml --features custom-protocol
```
Expected: All checks and builds exit 0 with zero failures.

- [ ] **Step 2: Verify no private keys exist inside git working tree**

Run: `git status --short` and `gh secret list --repo hunxuankai/firefly`
Expected: Only intended source/config/workflow/doc files modified; no `.key` files in repo; `TAURI_SIGNING_PRIVATE_KEY` set in GitHub Secrets.
