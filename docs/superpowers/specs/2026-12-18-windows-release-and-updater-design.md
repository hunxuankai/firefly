# Firefly Windows NSIS 自动发版与应用内自动更新设计

- **日期**：2026-12-18
- **目标仓库**：`hunxuankai/firefly`
- **范围**：GitHub Actions Windows NSIS + CLI 自动发版流水线、版本号同步工具、Tauri 2 `tauri-plugin-updater` 签名与 Rust 更新引擎、桌面端设置页/侧边栏/托盘更新交互。

---

## 1. 背景与目标

当前仓库仅有本地构建脚本 `scripts/build-release.mjs`（编译裸二进制到 `dist/release/`），缺少：
1. 推送版本 tag 时自动打包 Windows NSIS 安装包与独立 CLI 并发布到 GitHub Releases 的 CI 流水线；
2. 基于 GitHub Releases `latest.json` 的软件本体检查更新与应用内一键下载安装能力。

本设计达成以下目标：
- **推送 `v*` tag 即自动正式发版**：产出签名后的 Windows x64 NSIS 安装包、`.sig` 签名、`latest.json` 以及独立 CLI (`firefly.exe`) 压缩包，并自动生成 GitHub Release Notes。
- **桌面端应用内自动更新**：基于 Tauri 2 官方 `tauri-plugin-updater` + Minisign 签名校验，读取 `https://github.com/hunxuankai/firefly/releases/latest/download/latest.json`。
- **贴合 Firefly 架构**：由 Rust 侧统一驱动更新器，自动复用 `default_proxy_url` 上游代理、兼容轻量托盘模式（关窗销毁 WebView2 不丢状态）、安装前通过 `on_before_exit` 优雅关闭代理内核与释放端口，前端保持零 `@tauri-apps/*` 依赖。

---

## 2. 打包配置与版本同步

### 2.1 `src-tauri/tauri.conf.json`

更新以下配置段：
- `build.beforeBuildCommand`：改为 `"pnpm build:plugins && pnpm build:ui"`，确保 `tauri build` 独立执行时内置 QuickJS 插件（`firefly-plugins` 编译期 `include_str!`）与 React UI 产物始终同步。
- `bundle`：
  - `"active": true`
  - `"targets": ["nsis"]`
  - `"createUpdaterArtifacts": true`
  - `"windows": { "nsis": { "installMode": "currentUser", "languages": ["SimpChinese", "English"] } }`
    - `currentUser` 安装到 `%LOCALAPPDATA%`，后续应用内静默/被动更新无需 UAC 提权。
    - `languages` 包含简体中文与英文，按 Windows 系统语言自动匹配。
- `plugins.updater`：
  - `"pubkey"`：写入 Tauri 签名公钥字符串（来自本机 `~/.tauri/firefly.key.pub`）。
  - `"endpoints"`: `["https://github.com/hunxuankai/firefly/releases/latest/download/latest.json"]`
  - `"windows": { "installMode": "passive" }`（NSIS 以 `/P /UPDATE /R` 展示简洁进度条并自动重启新版本）。

### 2.2 版本同步脚本 (`scripts/bump-version.mjs`)

仓库中存在 4 处版本号，必须保持严格一致，否则会导致 `latest.json` 与安装后客户端版本号不一致而循环提示更新：
1. `Cargo.toml`（`[workspace.package].version`）
2. `src-tauri/Cargo.toml`（`[package].version`）
3. `src-tauri/tauri.conf.json`（`version`）
4. `ui/package.json`（`version`）

提供 `scripts/bump-version.mjs` 并在根 `package.json` 注册 `"version:bump": "node scripts/bump-version.mjs"`：
- `pnpm version:bump 0.2.0`：校验 SemVer 并同步写入上述 4 个文件。
- `pnpm version:bump --check [expected-version]`：校验 4 个文件版本是否一致（以及是否匹配可选的期望版本），供 CI 门禁使用。

---

## 3. GitHub Actions 自动发版流水线

新增 `.github/workflows/release.yml`：

- **触发方式**：
  - `push.tags: ["v*"]`
  - `workflow_dispatch`（允许手动补发当前分支对应的版本）
- **权限与环境**：`permissions: { contents: write }`，`runs-on: windows-latest`。
- **执行步骤**：
  1. `actions/checkout@v4`
  2. 安装 pnpm（`pnpm/action-setup@v4`）与 Node 22（`actions/setup-node@v4`，启用 pnpm 缓存）
  3. 安装 Rust stable（`dtolnay/rust-toolchain@stable`）与编译缓存（`swatinem/rust-cache@v2`，覆盖根 workspace 与 `src-tauri`）
  4. **版本一致性检查**：
     - 若由 `refs/tags/v*` 触发，提取 `TAG_VERSION=${GITHUB_REF_NAME#v}` 并运行 `node scripts/bump-version.mjs --check "$TAG_VERSION"`；
     - 否则运行 `node scripts/bump-version.mjs --check` 并从 `src-tauri/tauri.conf.json` 读取 `RELEASE_VERSION`。
  5. 安装前端与插件依赖：`pnpm install --frozen-lockfile`
  6. 构建并发布 Windows NSIS 安装包 + `.sig` + `latest.json`：使用 `tauri-apps/tauri-action@v1`：
     - `env`:
       - `GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}`
       - `TAURI_SIGNING_PRIVATE_KEY: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}`
       - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY_PASSWORD }}`
     - `with`:
       - `tagName: 'v__VERSION__'`
       - `releaseName: 'Firefly v__VERSION__'`
       - `releaseDraft: false`
       - `prerelease: false`
       - `generateReleaseNotes: true`
       - `uploadUpdaterJson: true`
       - `updaterJsonPreferNsis: true`
       - `uploadUpdaterSignatures: true`
  7. 构建独立 CLI 并追加上传到同一个 Release：
     - `cargo build --release --bin firefly`
     - 将 `target/release/firefly.exe` 打包为 `firefly-cli-v<version>-windows-x86_64.zip` 并生成对应的 `.sha256` 校验文件
     - 使用 `gh release upload "v<version>" ... --clobber` 上传到刚创建的 Release。

---

## 4. Rust 更新引擎设计 (`src-tauri/src/updater.rs`)

### 4.1 依赖与注册

- `src-tauri/Cargo.toml` 新增：`tauri-plugin-updater = "2"`、`url = "2"`、`chrono = { version = "0.4", features = ["serde"] }`。
- `src-tauri/src/lib.rs` 注册 `.plugin(tauri_plugin_updater::Builder::new().build())`，托管 `AppUpdaterState`，并暴露三个 Tauri 命令：
  - `get_app_update_state() -> AppUpdateSnapshot`
  - `check_app_update() -> AppUpdateSnapshot`
  - `install_app_update() -> AppUpdateSnapshot`

### 4.2 状态模型 (`AppUpdateSnapshot`)

状态保存在 Rust `AppUpdaterState` 内，窗口销毁重建（轻量托盘模式）不丢失：

```rust
pub enum AppUpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Installing,
    Error,
}

pub struct AppUpdateSnapshot {
    pub status: AppUpdateStatus,       // snake_case: "idle" | "checking" | "up_to_date" | "available" | "downloading" | "installing" | "error"
    pub current_version: String,       // env!("CARGO_PKG_VERSION")
    pub latest_version: Option<String>,
    pub release_notes: Option<String>,
    pub release_date: Option<String>,
    pub checked_at: Option<String>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub error: Option<String>,
    pub tray_check_seq: u64,           // 托盘点击“检查更新”递增，用于无竞态引导前端切换到设置页
}
```

### 4.3 代理与优雅停服钩子

构建 `Updater` 时动态读取 `DesktopState.config`：
- **上游代理**：若 `config.default_proxy_url` 非空且能解析为合法 `url::Url`，调用 `.proxy(url)`；若配置格式非法则记录 `tracing::warn!` 并回退直连，不阻塞更新检查。
- **超时**：`.timeout(Duration::from_secs(30))`。
- **退出前清理 (`on_before_exit`)**：
  - `tauri-plugin-updater` 在 Windows 上通过 `ShellExecuteW` 启动 NSIS 安装包后会直接调用 `std::process::exit(0)`，不会触发 `RunEvent::Exit`。
  - 在 `.on_before_exit` 回调中设置 `DesktopState.quitting = true` 并调用 `DesktopState::shutdown_servers()`，确保在 NSIS 覆盖可执行文件前干净关闭代理与 Control API 服务、释放端口、刷盘 `live-status.json` 并删除 `runtime.json`。

### 4.4 并发控制与启动静默检查

- `AppUpdaterState` 内部使用 `tokio::sync::Mutex<()>` 保护检查/安装操作，避免重复并发检查或下载；当正在 `Checking` / `Downloading` / `Installing` 时，重复调用直接返回当前快照。
- `install_app_update`：优先使用已缓存的 `pending_update`；若为空则先执行一次检查再下载；在后台 `tauri::async_runtime::spawn` 中执行 `download_and_install`，通过 `on_chunk` 实时更新 `downloaded_bytes`/`total_bytes`，下载校验完成后将状态切为 `Installing`（随后 Windows 自动退出并启动 NSIS 安装重启）。若下载或签名校验失败，恢复为 `Error` 并保留错误信息。
- **启动静默检查**：`setup()` 中启动后台任务，等待 5 秒（支持 `shutdown_token` 取消）后静默执行一次检查；网络异常仅写入状态，不弹窗打扰用户。

### 4.5 系统托盘集成 (`src-tauri/src/lib.rs`)

- 托盘右键菜单新增「检查更新」（ID: `"check_update"`）。
- 点击后：
  1. 递增 `tray_check_seq`；
  2. 调用 `open_or_focus_main_window(app)` 打开或聚焦主窗口；
  3. 异步触发一次更新检查。
- 前端在挂载或窗口 `focus` 时读取 `get_app_update_state`，发现 `trayCheckSeq` 变化即自动切换到「系统设置」页并展示实时检查结果，完全避免轻量模式重建 WebView 时的事件丢失竞态。

---

## 5. 前端交互设计 (`ui/`)

### 5.1 IPC 桥接 (`ui/src/api/updater.ts`)

沿用项目现有的 `window.__TAURI_INTERNALS__?.invoke` 方式，零新增 `@tauri-apps/*` npm 依赖：
- `isDesktopUpdaterAvailable(): boolean`
- `getAppUpdateState(): Promise<AppUpdateSnapshot | null>`
- `checkAppUpdate(): Promise<AppUpdateSnapshot | null>`
- `installAppUpdate(): Promise<AppUpdateSnapshot | null>`
- 非 Tauri 环境（浏览器开发或单测）优雅返回 `null`。

### 5.2 全局状态与侧边栏徽章 (`App.tsx` / `Layout.tsx`)

- `App.tsx` 在桌面环境下挂载时读取 `getAppUpdateState()`，并在以下时机按需刷新：
  - `window` `focus` 事件触发时拉取一次（响应托盘「检查更新」与后台静默检查结果）；
  - 当状态为 `idle` 或 `checking` 时每 2 秒轮询一次直到静默检查落定（最多轮询 15 秒后停止，空闲零开销）；
  - 当状态为 `downloading` 或 `installing` 时每 250ms 轮询一次刷新进度条。
- 当 `trayCheckSeq` 大于上次记录值时，自动 `setActiveTab("settings")`。
- `Layout.tsx` 侧边栏「系统设置」菜单项接收 `hasAppUpdate?: boolean` 与 `latestAppVersion?: string`：当有新版本时展示醒目但不打扰的琥珀色小徽章（例如 `v0.2.0`）。

### 5.3 设置页「关于与软件更新」卡片 (`SettingsPage.tsx`)

在系统设置页顶部（Header 下方）展示独立卡片：
- 显示当前版本（`v0.1.0`）、检查状态标签、上次检查时间及 GitHub Releases 外链。
- 发现新版本时展示目标版本号、发布时间与可滚动的更新日志，并提供「下载并安装」主按钮（附提示：下载校验完成后将自动关闭萤火并运行安装程序重启）。
- 下载中展示进度条与已下载字节/百分比。
- 随时提供「检查更新」按钮；检查失败时以柔和错误条展示原因（例如网络超时提示可检查上游代理配置）并允许重试。
- 非桌面环境展示当前版本号、GitHub Releases 链接及“应用内更新仅在桌面端可用”的说明。

---

## 6. 签名密钥配置与发版流程

1. **密钥生成（一次性）**：
   - 使用 `pnpm dlx @tauri-apps/cli signer generate -w ~/.tauri/firefly.key --ci` 在本机用户目录生成 Ed25519 密钥对（私钥绝不入库）。
   - 将 `~/.tauri/firefly.key.pub` 内容写入 `src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`。
   - 通过 `gh secret set TAURI_SIGNING_PRIVATE_KEY --repo hunxuankai/firefly` 将私钥写入 GitHub Actions Secrets。
2. **日常发版步骤**：
   ```bash
   pnpm version:bump 0.2.0
   git add -A && git commit -m "chore(release): bump version to v0.2.0"
   git tag v0.2.0
   git push origin main --tags
   ```
   推送 tag 后 GitHub Actions 自动构建、签名并发布正式 Release 与 `latest.json`。

---

## 7. 测试与验证策略

- **Rust 单元测试**（`src-tauri/src/updater.rs`）：
  - `AppUpdateSnapshot` JSON 序列化（camelCase 字段契约）；
  - `parse_proxy_url` 对空值、合法 HTTP/SOCKS5 URL、非法 URL 的处理；
  - 状态机流转、进度计算与 `tray_check_seq` 递增逻辑。
- **脚本测试**（`scripts/bump-version.mjs`）：
  - 校验 `--check` 模式能通过一致版本并拒绝不一致或非法 SemVer 版本。
- **前端单元测试**（Vitest）：
  - `SettingsPage` 更新卡片覆盖：发现新版本（含更新日志与触发安装）、下载进度条渲染、已是最新、错误状态、非桌面端降级；
  - `Layout` 侧边栏在 `hasAppUpdate=true` 时渲染新版本徽章。
- **全量构建与检查**：
  - `cargo test --manifest-path src-tauri/Cargo.toml`
  - `pnpm test:ui`、`pnpm build:ui`、`pnpm version:bump --check`
  - `git status` 检查确保私钥未进入仓库。
