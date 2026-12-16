# RelayDeck（灵桥代理）架构与功能设计规格

- **日期**：2026-12-17
- **英文名 / 仓库名**：`RelayDeck` / `relaydeck`
- **中文名**：灵桥代理
- **CLI 命令**：`relaydeck`
- **项目路径**：`D:\Kai\Project\Rust\relaydeck`
- **本地数据目录**：`~/.relaydeck/`（Windows：`%USERPROFILE%\.relaydeck\`）

---

## 1. 产品定位与设计目标

RelayDeck（灵桥代理）是一款面向 AI 编程客户端与通用 LLM 客户端的**可编程多站点本地代理基座**，采用常驻系统托盘的桌面软件形态。

### 核心目标
1. **多站点三协议基座**：原生感知并代理 OpenAI（Chat Completions & Responses）、Anthropic Messages、Google Gemini 三家协议，默认同协议转发，并为插件提供跨协议子请求与流式事件构造能力。
2. **同构可分发插件体系**：内置插件与外部插件遵循完全相同的插件包规范（TypeScript 开发，打包为单文件 JS，由 Rust 内嵌 QuickJS 执行），支持中文名与功能简介、按站点绑定/排序/独立配置、本地 ZIP 导入导出、以及基于纯 HTTPS 的 GitHub 安装与后台异步更新检查。
3. **7×24 长期运行稳定与极致轻量**：关闭主窗口即彻底销毁 WebView2 进程释放内存（后台常驻目标 ~15–30 MB），核心数据流与内存结构全部严格有界，支持取消传播与插件故障隔离。
4. **重试过程透明可见（「防卡死」体验）**：将 `codex-api-compat` 沉淀的流式可靠性底座下沉到 Rust 内核，通过协议保活、托盘动态徽标、实时状态文件（可联动终端状态栏）和桌面实时在途卡片，彻底消除 Agent Harness 重试时「无声转圈像卡死」的痛点。
5. **面向 Agent Harness 的自服务调试与开发面**：提供版本化、可扩展的本地 Control API、全功能 `--json` CLI 以及配套 `SKILL.md`，让 Claude Code / Codex 等 Agent 可以直接读取最新 SDK 类型定义与脱敏流量样本，自主完成排障、编写插件、热重载和回放验证。

### 非目标（首期明确不做）
- 不自动改写 Claude Code / Codex / Gemini CLI 等客户端的原生配置文件或同步 MCP/Skills（由用户手动将客户端 Base URL 指向本地代理）。
- 不内置全量三家协议双向任意互转（仅提供协议感知 + 插件跨协议辅助库）。
- 首期不单独提供 MCP Server（仅提供 CLI + `SKILL.md`；Control API 架构天然支持未来薄封装扩展）。
- 插件拉取与更新仅使用 HTTPS，不依赖 `gh` CLI。

---

## 2. 总体架构与工作区划分

### 2.1 分层架构

```text
  Claude Code / Codex / Gemini CLI / 任意客户端
          │  http://127.0.0.1:<port>[/s/<site-id>]/...
          ▼
┌───────────────────────────────────────────────────────────────────┐
│  Rust 核心引擎 (relaydeck-core, Tokio + Axum + Hyper + SQLite)    │
│  ├─ 1. 路由与协议感知层                                            │
│  │     · /s/<site-id>/* 显式路由 + /* 默认激活站点路由             │
│  │     · OpenAI / Anthropic / Gemini 协议与端点识别                │
│  │     · 按站点独立上游 HTTP/HTTPS/SOCKS 代理与连接池              │
│  ├─ 2. 流式可靠性引擎 (源自 codex-api-compat 最佳实践)             │
│  │     · 原始字节保留与重放（不破坏压缩/密文）                     │
│  │     · 64 KiB 输出前 SSE 探测窗（输出后严禁重放）                │
│  │     · 建连前 TCP/TLS 瞬断有界重试                               │
│  │     · 上游空闲超时（排除重试等待与客户端背压）                  │
│  │     · 自动解压 gzip/deflate/br + HTML-on-200 校验               │
│  │     · 帧间 SSE ping 保活 + 客户端断开即时取消传播               │
│  ├─ 3. 插件运行时 (relaydeck-plugins, 内嵌 QuickJS 池)             │
│  │     · 静态路径预过滤（未命中零拷贝透传，不进 JS）               │
│  │     · 6 钩子调度 + 版本化 ctx 宿主能力桥 + 超时/异常隔离        │
│  │     · ZIP 打包导入 + GitHub HTTPS 安装/异步更新/原子回滚        │
│  ├─ 4. 存储与实时状态层                                            │
│  │     · 内存 LiveState（在途请求表 + SSE 实时广播）               │
│  │     · SQLite WAL（脱敏请求日志、尝试记录、插件 KV、自动滚动清理）│
│  │     · live-status.json 原子快照（终端状态栏联动）               │
│  └─ 5. 本地 Control API (/api/v1/*, 127.0.0.1 + 随机 Token)        │
└────────────────┬────────────────────────────────┬─────────────────┘
                 │                                │
     ┌───────────▼───────────┐        ┌───────────▼───────────┐
     │  Tauri 2 桌面控制台    │        │  relaydeck CLI        │
     │  (React + Tailwind)   │        │  (--json + 表格输出)   │
     │  关闭窗口即 destroy()  │        │  + 配套 SKILL.md       │
     │  释放全部 WebView2 内存│        └───────────────────────┘
     └───────────────────────┘
```

### 2.2 代码仓库目录规划

```text
D:\Kai\Project\Rust\relaydeck\
├── Cargo.toml                         # Rust Workspace
├── package.json / pnpm-workspace.yaml # 前端与插件 SDK / 内置插件构建
├── crates/
│   ├── relaydeck-core/                # 代理网关、流式可靠性引擎、SQLite、LiveState、Control API
│   ├── relaydeck-plugins/             # QuickJS 池、宿主能力桥、包管理器、GitHub HTTPS 更新器
│   └── relaydeck-cli/                 # 独立 CLI 工具（面向人类与 Agent Harness）
├── src-tauri/                         # Tauri 2 壳：系统托盘、窗口按需创建与 destroy、拉起 core
├── ui/                                # React 19 + TypeScript + Tailwind CSS 桌面控制台
├── packages/
│   └── plugin-sdk/                    # TypeScript 类型定义 (.d.ts)、辅助工具、打包校验脚本
├── plugins/                           # 内置插件源码（编译后随主程序内嵌，与外部插件 100% 同构）
│   ├── auto-retry/                    # 智能自动重试
│   ├── codex-compat/                  # Codex 协议兼容
│   └── anyrouter-websearch/           # AnyRouter 搜索复活
├── skill/
│   └── relaydeck/SKILL.md             # 供 Agent Harness 使用的官方 Skill
└── docs/superpowers/specs/            # 设计规格文档
```

---

## 3. 路由、协议感知与长期运行稳定性

### 3.1 多站点路由规范
- **显式站点路由**：`http://127.0.0.1:<port>/s/<site-id>/<upstream-path>`
  - 代理剥离 `/s/<site-id>` 前缀后，将 `<upstream-path>` 与原 query 拼接至目标站点的 `baseUrl`。
- **默认激活站点路由**：`http://127.0.0.1:<proxyPort>/<upstream-path>`
  - 当路径不以 `/s/` 和 `/__relaydeck/health`（轻量健康探针）开头时，自动路由到当前设为「默认激活」的站点，允许用户在控制台或托盘一键切换默认站点而不修改客户端配置。
- **独立 Control API 监听**：Control API 监听独立回环端口（默认代理端口 `17890`，Control API 端口 `17891`），与代理流量彻底隔离、绝不与上游 `/api/v1/*` 路径冲突；启动时将实际端口与令牌写入 `~/.relaydeck/runtime.json` 供 UI 与 CLI 自动发现。
- **鉴权头策略**：每个站点可配置「使用站点保存的 API Key（覆盖或补齐客户端凭据）」或「透传客户端自带的 `Authorization` / `x-api-key` / `x-goog-api-key` 头」。
- **协议自动识别**：按路径与请求结构标记请求协议类型（供插件 `protocols` 过滤与日志统计）：
  - `anthropic`：`/v1/messages`、`/v1/messages/count_tokens` 等
  - `openai`：`/v1/responses`、`/responses`、`/v1/chat/completions`、`/v1/models` 等
  - `gemini`：`/v1beta/models/*`、`/v1/models/*` 等
  - `unknown`：其他路径按原始 HTTP 透传

### 3.2 流式可靠性底座（Rust 内核）
将 `codex-api-compat` 经实战验证的边界规则下沉到 Rust 内核，所有站点与插件统一复用：
1. **原始字节保留与重放**：请求体按原始字节缓冲（支持配置单请求上限，默认 32 MiB；超过上限时自动降级为流式直传且禁止内部重试），包括客户端发来的压缩请求体，首发与所有重试均不重新序列化请求。
2. **输出前 64 KiB SSE 探测窗**：
   - 上游返回 SSE 后，在真正收到模型正文、推理内容、工具调用或缓冲区超过 64 KiB 前，事件停留在探测窗内检查。
   - 一旦确认进入有效输出并刷给客户端，或上游失败响应本身已包含 `output` 项，内核锁死 `output_committed = true`，**严禁再重放请求**，避免重复生成或重复执行工具。
3. **建连前瞬断重试边界**：区分 TCP `connect` / TLS `handshake` 阶段与连接已建立/复用阶段。仅在建连完成前发生瞬时网络错误（`ECONNRESET` / `ECONNREFUSED` / `ETIMEDOUT` / DNS 瞬时错误 / 不可达）时允许进入建连重试桶；TLS 证书校验永不放宽；成功建连后重置连续建连失败计数，累计次数仍计入总预算。
4. **上游空闲超时**：单次上游尝试记录有效进展（收到响应头、完整非保活 SSE 数据帧、或非 SSE 响应体字节）；本地发送的保活心跳和上游 `ping`/注释不刷新空闲计时；客户端背压期间暂停计时；重试等待不计入单次空闲超时。
5. **自动解压与协议守护**：自动透明解压上游 `gzip`/`deflate`/`br`（SSE 边解压边逐帧解析）并修正 `content-encoding`/`content-length`；若 API 路由返回 HTTP 200 但 `Content-Type` 为 `text/html` 等非 API 内容，明确报错 `upstream_protocol_error`。
6. **协议级保活心跳**：重试等待超过阈值或流间隔过长时，在完整 SSE 帧边界发送合规心跳（Anthropic / OpenAI Responses：`event: ping\ndata: {"type":"ping"}\n\n`；OpenAI Chat：`: ping\n\n`），不破坏 UTF-8 或 JSON 分块。
7. **取消传播**：通过 Tokio `CancellationToken` 将客户端断连信号（如按下 `ESC`）实时传播到所有上游 HTTP 请求、重试 sleep 定时器与 QuickJS 宿主 `ctx.http.fetch` 调用，零僵尸任务残留。

### 3.3 7×24 长期运行内存与稳定性约束
- **WebView2 彻底销毁模式（默认开启）**：关闭主窗口仅触发 `window.destroy()` 释放整个 WebView2 渲染进程，Rust 内核与系统托盘保持运行；再次点击托盘图标时按需新建窗口并拉取实时状态。无窗口打开时停止前端 SSE 推送，仅保留托盘低频摘要。
- **QuickJS 运行时池防膨胀**：采用有界 Worker 池（默认 2–4 个隔离 Runtime），设置单次钩子调用超时（普通钩子 5s，接管型 `onRequest` 含网络请求可按插件声明放宽至 120s）、单 Runtime 堆内存上限（32 MiB），并按调用次数周期性执行 GC 与平滑轮换重建 Runtime，防止第三方插件闭包慢性泄漏。
- **有界日志与 SQLite 维护**：SQLite 开启 `WAL` + `synchronous=NORMAL`；后台定时任务按配置（默认保留 7 天或最多 20,000 条）清理过期日志并定期 `PRAGMA wal_checkpoint(TRUNCATE)` / 增量 `vacuum`。
- **上游连接池防死连**：每个站点独立 `reqwest::Client`（按站点代理与配置隔离，变更站点配置时原子替换），设置合理 `pool_idle_timeout`（60s）与 TCP Keepalive，规避系统休眠唤醒后的半开死连接。
- **配置原子写入与故障隔离**：配置文件先写 `.tmp` 再 `fsync` + 原子重命名并保留最近 5 份备份；任意插件抛异常或超时默认记录插件错误诊断并降级透传，不影响其他插件或主进程稳定性。

---

## 4. 插件体系、宿主能力 API 与分发更新

### 4.1 插件包规范（内置与外部 100% 同构）

每个插件（无论内置或外部安装）都是标准目录或 `.zip` 包：

```text
<plugin-id>/
├── manifest.json   # 插件清单（含中文名、中文介绍、钩子、权限、配置 Schema、GitHub 源）
├── index.js        # TypeScript 打包后的单文件 JS（ES2022，零外部运行时依赖）
└── README.md       # 可选中文/双语详细说明，UI 插件详情页渲染
```

`manifest.json` 规范：
```json
{
  "manifestVersion": 1,
  "id": "anyrouter-websearch",
  "version": "1.0.0",
  "minHostVersion": "1.0.0",
  "name": "AnyRouter WebSearch",
  "displayName": "AnyRouter 搜索复活",
  "description": "拦截 Anthropic 原生 web_search_20250305 请求，复用同站点凭据调用 Gemini google_search 并封装为标准 Anthropic SSE 流返回。",
  "author": "RelayDeck",
  "tags": ["anthropic", "gemini", "anyrouter", "websearch"],
  "protocols": ["anthropic"],
  "match": {
    "methods": ["POST"],
    "pathPrefixes": ["/v1/messages"]
  },
  "hooks": ["onRequest"],
  "permissions": ["site_auth_delegate", "upstream_fetch"],
  "repository": {
    "type": "github",
    "repo": "owner/repo",
    "subdir": "plugins/anyrouter-websearch"
  },
  "configSchema": {
    "type": "object",
    "properties": {
      "geminiModel": { "type": "string", "title": "Gemini 搜索模型", "default": "gemini-4-neon" },
      "resolveRedirects": { "type": "boolean", "title": "还原真实目标链接", "default": true }
    }
  },
  "defaultConfig": { "geminiModel": "gemini-4-neon", "resolveRedirects": true }
}
```

- **性能硬约束**：Rust 网关先依据站点绑定关系 + `protocols` + `match`（方法/路径前缀）进行纯内存静态匹配。未命中任何插件的请求**完全不进入 QuickJS**，保持原生透传性能。

### 4.2 插件生命周期钩子（6 个声明式钩子）

插件通过 `export default definePlugin({ ... })` 注册所需钩子：

1. **`onRequest(req, ctx)`**：发送上游前触发。
   - 返回 `{ action: "pass" }`（不修改）；
   - 或 `{ action: "rewrite", path?, query?, headers?, body? }`（如补齐 `/v1/responses`）；
   - 或 `{ action: "respond", status, headers, body | sseEvents }`（如 `anyrouter-websearch` 直接接管并输出 SSE 流）。
2. **`classifyAttempt(attempt, ctx)`**：单次上游尝试出现建连失败、非 2xx、或探测窗内 SSE 错误时触发（且 `output_committed == false`）。
   - 返回 `{ action: "retry", bucket, delayMs, maxBucketRetries, reason, rateLimitKind?, message? }`；
   - 或 `{ action: "fail", stopReason?, rateLimitKind? }`。
   - 当同一站点挂了多个插件（如 `codex-compat` + `auto-retry`）时，按插件链顺序执行，首个返回明确决定的插件生效（因此 `codex-compat` 排在 `auto-retry` 之前时，可将 `invalid_encrypted_content` 精准归入有限重试桶，防止落入通用 429 无限重试）。
3. **`onResponseHeaders(res, ctx)`**：收到上游响应头时触发，可改写头或返回协议错误（如 200 HTML）。
4. **`onSseEvent(event, ctx)`**：探测/转发每个完整 SSE 帧时触发，可透传、替换帧、注入帧或将 JSON 终态转为 SSE 帧。
5. **`onResponseBody(body, ctx)`**：非流式响应体返回客户端前触发，用于归一化错误体等。
6. **`onEnrichDiagnostics(diag, ctx)`**：记录日志与实时状态时触发，补充会话标题、上下文密文项统计等安全脱敏元数据（不记录正文和密钥）。

### 4.3 可扩展的宿主能力桥（`ctx` Capability Bridge）

`ctx` 按命名空间组织并暴露 `ctx.apiVersion` 与 `ctx.hasCapability(name)`，便于后续平滑新增宿主能力而保持旧插件兼容：

| 命名空间 | 提供的能力 | 权限要求 |
| :--- | :--- | :--- |
| `ctx.apiVersion` / `ctx.hasCapability` | 当前宿主 API 版本与能力探测 | 无 |
| `ctx.config` | 合并后的插件配置（全局默认 + 当前站点覆盖） | 无 |
| `ctx.site` | 站点 id、名称、协议、`baseUrl`、是否配置代理（**默认不暴露明文 API Key**） | 无 |
| `ctx.request` | `requestId`、协议、路径、脱敏摘要、当前尝试序号 `attempt`、各桶已重试次数、累计耗时 | 无 |
| `ctx.http.fetch(opts)` | 由 Rust 发起 HTTP 请求；支持 `useSiteBaseUrl`、`useSiteAuth`（宿主代注认证头）、`useSiteProxy`、`followRedirects`、`timeoutMs`，自动绑定客户端取消信号 | `upstream_fetch`（代注鉴权需 `site_auth_delegate`） |
| `ctx.protocols` | 三家协议辅助库：`anthropic.sse`（构造 `message_start` / `server_tool_use` / `web_search_tool_result` / `text` / `message_stop`）、`openai.responses`（构造 `response.failed` / `response.completed` 与错误封套解析）、`gemini.generateContent`、`parseRetryAfter`、`classifyRateLimitKind` | 无 |
| `ctx.state.report(patch)` | 更新当前在途请求状态（阶段、重试次数、倒计时、原因、标签），实时同步至 UI/托盘/状态文件/CLI | 无 |
| `ctx.storage` | 插件专属持久化 KV（`get`/`set`/`delete`，存于 SQLite） | `storage` |
| `ctx.fs.readText(path, opts)` | 受限只读本地文件（仅限白名单目录如 `~/.codex`、硬超时 250ms、大小上限 8 MiB） | `fs_read_whitelist` |
| `ctx.log` | 写入结构化插件日志（自动绑定 `requestId` 与 `pluginId`，禁止输出密钥） | 无 |
| `ctx.metrics` | 上报轻量计数指标（如 `websearch_revived_total`） | 无 |
| `ctx.utils` | 安全 UUID、时间单调钟、正则/文本清理、UTF-8/Base64 辅助 | 无 |

### 4.4 插件打包、导入与 GitHub HTTPS 在线更新

- **本地导出与导入**：
  - UI 与 CLI 支持一键将任意插件（包括内置插件）打包为 `<id>-<version>.zip`，内含 `manifest.json`、`index.js`、可选 `README.md` 与 `checksums.json`（SHA-256）。
  - 导入时自动校验 ZIP 结构、SHA-256、`manifestVersion`、`minHostVersion`，并在 UI 弹出权限审查卡片，用户确认后原子安装并热加载。
- **纯 HTTPS GitHub 安装与更新（不依赖 `gh`）**：
  - 支持输入 `owner/repo`、Release URL 或带子目录路径（适配单插件仓库与插件合集仓库）。
  - 优先查询 GitHub Releases API（`https://api.github.com/repos/<owner>/<repo>/releases/latest`）拉取插件 ZIP 资产；若无 Release 资产则回退拉取默认分支对应路径的 `manifest.json` 与 `index.js`（走 `raw.githubusercontent.com`）。
  - 自动复用系统设置的代理；用户在设置中可选填写 GitHub PAT（仅用于私有仓库或避免匿名 60 次/小时限频）。
  - **异步非阻塞更新检查**：用户进入「插件中心」页面时，前端仅立即渲染本地已安装列表，同时触发后台接口 `POST /api/v1/plugins/check-updates`（带 10 分钟内存缓存防抖、最多 4 路并发、单源 8 秒超时）；结果通过 SSE 或异步轮询逐个回传，在对应插件卡片上静默亮起「发现新版本」徽标，绝不阻塞页面或造成卡顿。
  - **原子更新与一键回滚**：更新前将旧版本备份至 `~/.relaydeck/plugin-backups/<id>/<old-version>/`，替换后热重载；若异常可一键回滚。

---

## 5. 首批 3 个内置插件规格

### 插件 1：`auto-retry`（中文名：**智能自动重试**）
- **功能介绍**：针对不同中转站的 HTTP 429 限流、高并发拥堵、5xx 波动及 SSE 流内嵌错误自动原样重试，实时展示重试次数、等待倒计时与限流原因，配合 SSE 心跳保活防止 Agent 客户端超时断流。
- **适用协议**：`openai`、`anthropic`、`gemini`（全协议通用）。
- **核心逻辑**：
  - 支持按站点独立配置：
    - 可重试 HTTP 状态码（默认 `[429, 502, 503, 504, 529]`）
    - 可重试错误正文/SSE 匹配规则（内置 `rate_limit` / `high_demand` / `overloaded` / `session_concurrency_limit` + 用户自定义正则列表）
    - 退避策略：`fixed`（固定间隔，默认 3000ms）或 `exponential`（初始间隔、倍率、上限如 30000ms、抖动），均默认优先遵守上游 `Retry-After`
    - 总重试上限（`null` 表示不限，直到成功或客户端取消；`0` 表示关闭）
    - 建连前瞬断连续重试上限（默认 2 次）
    - SSE 心跳间隔（默认 15000ms）与单次上游空闲超时（默认 300000ms）
  - 调用 `ctx.protocols.classifyRateLimitKind` 细分 `tokens` / `requests` / `concurrency` / `quota` / `unknown`，通过 `ctx.state.report` 实时推送重试次数、倒计时、累计耗时与分类原因。

### 插件 2：`codex-compat`（中文名：**Codex 协议兼容**）
- **功能介绍**：完整迁移 `codex-api-compat` 能力——原样保留上下文与加密推理项、`/responses` 路径自动补全、`invalid_encrypted_content` 独立有界重试、错误体与 SSE 终态帧归一化、自动关联本机 Codex 会话窗口标题与密文诊断。
- **适用协议**：`openai`（重点面向 `/responses`、`/v1/responses`）。
- **核心逻辑**（与 `auto-retry` 无缝协作、零重复实现底层传输）：
  1. `onRequest`：将 `/responses` 及其子路径自动补全为 `/v1/responses`；不修改请求体中的 `encrypted_content`、`id`、`previous_response_id`、`item_reference` 与 `include`。
  2. `classifyAttempt`：仅对 `POST /v1/responses`（排除 `/compact`）识别结构化 `invalid_encrypted_content` 或密文校验/解密失败，分配独立重试桶 `encrypted_content`（默认最多 2 次，**即便伴随 HTTP 429 或限流字样也不升级为无限重试**）。
  3. `onResponseHeaders`：检测 API 路由返回 HTTP 200 的非 JSON/非 SSE 网页，标记为 `upstream_protocol_error`。
  4. `onResponseBody`：将 JSON 错误体中的数字 `error.code` 归一化为字符串。
  5. `onSseEvent`：
     - 将上游普通 SSE `error` 事件及心跳打开后的错误转换为 Codex 识别的 `event: response.failed`；
     - 将心跳打开后收到的非流式 JSON 终态 Response 转为 `response.completed` / `response.incomplete` / `response.failed` 事件，完整保留已有 `output`。
  6. `onEnrichDiagnostics`：按 `thread-id` → `session-id` → `session_id` 提取合法 UUID，通过 `ctx.fs.readText` 查本机 `CODEX_HOME/session_index.jsonl`（1s 指纹缓存、250ms 超时、8 MiB 上限）关联窗口标题，并记录顶层 `inputItems` / `encryptedReasoningItems` / `compactionItems` 数量及 `upstreamRequestId` / `errorParam`（绝不记录正文或密文）。

### 插件 3：`anyrouter-websearch`（中文名：**AnyRouter 搜索复活**）
- **功能介绍**：解决 AnyRouter 等中转站将 Anthropic 请求桥接至 Gemini 时因不支持原生工具 `web_search_20250305` 导致的 500 报错；自动复用同站点凭据调用 Gemini 原生 `google_search` 并返回标准 Anthropic SSE 流，无缝恢复 Claude Code 及其子代理的联网搜索能力。
- **适用协议**：`anthropic`（匹配 `POST /v1/messages`）。
- **核心逻辑**：
  1. `onRequest` 快速预检请求体 JSON：仅当 `tools` 数组包含 `type: "web_search_20250305"`（或前缀 `web_search_`）时接管；普通请求立即返回 `pass`，零干扰。
  2. 提取搜索词 `query`（来自用户消息）、`allowed_domains`、`blocked_domains`，构造带域名过滤约束的搜索提示词。
  3. 通过 `ctx.state.report` 上报状态 `正在通过 Gemini 执行联网搜索…`。
  4. 调用 `ctx.http.fetch` 请求同站点 `POST /v1beta/models/<geminiModel>:generateContent`（`useSiteBaseUrl: true`、`useSiteAuth: true`、`useSiteProxy: true`），携带 `tools: [{ google_search: {} }]` 与可配置的 `thinkingConfig`（默认关闭 thinking 以降低耗时）；若子请求遇 429/503 瞬时错误，支持有界重试（默认最多 3 次）并实时上报重试状态。
  5. 从返回的 `candidates[0].groundingMetadata.groundingChunks` 提取标题与链接；若开启「还原真实 URL」（默认开启），并发对 `vertexaisearch.cloud.google.com/grounding-api-redirect/...` 发起短超时（3s）不跟随重定向请求获取 `Location` 真实链接（失败时优雅回退原链接，并按 `allowed_domains`/`blocked_domains` 过滤）。
  6. 使用 `ctx.protocols.anthropic.sse` 组装标准 Anthropic SSE 事件流（`message_start` → `server_tool_use` + `input_json_delta` → `web_search_tool_result` → `text` 摘要 → `message_delta` → `message_stop`）返回给客户端（若原请求 `stream: false` 则返回标准 JSON `message`）。

---

## 6. 可扩展 Control API、Agent Harness CLI 与「防卡死」状态反馈

### 6.1 版本化本地 Control API（`/api/v1/*`）
仅监听 `127.0.0.1:<controlPort>`（默认 `17891`），所有请求需携带 `~/.relaydeck/runtime.json` 中的 Bearer Token（Tauri UI 与本地 CLI 自动发现端口与令牌）：

| 分组 | 端点 | 用途 |
| :--- | :--- | :--- |
| 系统 | `GET /api/v1/system/info`、`GET /api/v1/system/metrics`、`POST /api/v1/system/reload` | 版本、`capabilities` 列表、内存/连接池/QuickJS 池指标、热重载 |
| 站点 | `GET/POST /api/v1/sites`、`GET/PUT/DELETE /api/v1/sites/:id`、`POST /api/v1/sites/:id/activate`、`POST /api/v1/sites/:id/probe` | 站点 CRUD、切换默认站点、连通性探测、绑定与排序插件链 |
| 插件 | `GET /api/v1/plugins`、`GET /api/v1/plugins/:id`、`POST /api/v1/plugins/install/zip`、`POST /api/v1/plugins/install/github`、`POST /api/v1/plugins/:id/reload`、`GET /api/v1/plugins/:id/export`、`POST /api/v1/plugins/check-updates`、`POST /api/v1/plugins/:id/update`、`POST /api/v1/plugins/:id/rollback`、`PUT /api/v1/plugins/:id/config` | 完整插件生命周期管理、异步更新检查、打包导出、一键回滚 |
| SDK 自文档 | `GET /api/v1/sdk/overview`、`GET /api/v1/sdk/types`、`GET /api/v1/sdk/manifest-schema`、`GET /api/v1/sdk/examples`、`GET /api/v1/sdk/examples/:id` | **直接面向 Agent Harness 导出最新 `.d.ts`、钩子契约、Schema 与内置插件参考源码** |
| 实时状态 | `GET /api/v1/live`、`GET /api/v1/live/stream`（SSE） | 在途请求实时快照与事件推送、`POST /api/v1/live/:reqId/retry-now`、`POST /api/v1/live/:reqId/cancel` |
| 日志诊断 | `GET /api/v1/logs`、`GET /api/v1/logs/:reqId`、`DELETE /api/v1/logs` | 多维度检索历史请求、单条请求完整插件轨迹与每次尝试诊断（全自动脱敏） |
| 调试回放 | `POST /api/v1/debug/validate-plugin`、`POST /api/v1/debug/replay`、`POST /api/v1/debug/test-pipeline` | 校验本地插件目录/ZIP、重放历史脱敏请求或构造测试请求跑目标站点插件链 |

### 6.2 Agent Harness CLI（`relaydeck`）与配套 Skill

所有命令支持人类可读表格和 `--json` 结构化输出，退出码规范（`0` 成功、非 `0` 附结构化错误 JSON）：

- **排障命令**：
  - `relaydeck status [--json]`：内核状态、内存、活跃请求与默认站点
  - `relaydeck live [--watch] [--json]`：查看/持续订阅当前在途请求与重试进度
  - `relaydeck logs [--site X] [--status 429] [--plugin Y] [--session ID] [--limit 50] [--json]`
  - `relaydeck trace <request-id> [--json]`：查看单条请求的完整插件执行链、每次尝试连接阶段/耗时/上游状态/错误分类
- **站点与插件管理**：
  - `relaydeck site list|show|probe|activate ...`
  - `relaydeck plugin list|show|reload|enable|disable|install|pack|check-updates|update|rollback ...`
- **插件开发与自服务闭环**：
  - `relaydeck sdk overview|types|schema|examples [id] [--json]`：Agent 无需猜 API，直接拿到当前版本准确类型与范例
  - `relaydeck plugin scaffold <dir> --id <id> --protocol <p>`：生成完整 TS 插件工程与构建配置
  - `relaydeck plugin validate <path> [--json]`：静态校验 `manifest.json`、权限、JS 语法并在 QuickJS 沙箱试加载
  - `relaydeck debug test --site <id> --request <file.json> [--json]` / `relaydeck debug replay <request-id> [--site <id>] [--json]`
- **Skill 安装**：
  - `relaydeck skill install [--target claude|agents]`：将 `skill/relaydeck/SKILL.md` 安装到用户技能目录，教导 Claude Code / Codex 何时以及如何使用上述命令查错与写插件。

### 6.3 「防卡死」四层实时状态反馈
1. **SSE 协议保活**：等待重试期间定时向客户端发送合规 `ping` 帧，避免空闲断连，**绝不伪造模型正文**。
2. **托盘动态状态**：有在途重试时托盘图标切换动态徽标，悬停显示站点、重试序号 `#N`、倒计时、累计耗时与限流分类。
3. **终端状态栏联动文件**：有在途活动时原子更新 `~/.relaydeck/live-status.json`（空闲时写入空活动状态），供 Claude Code 的 `statusLine` 等终端工具以零开销读取并直接显示 `⟳ anyrouter 重试 #3 (18s · 429)`。
4. **桌面实时在途面板**：主窗口顶部固定展示在途请求进度条与倒计时，支持一键「立即重试」或「中止」。

---

## 7. 精美桌面 UI 与本地存储布局

### 7.1 UI 视觉与视图结构
采用现代极简桌面控制台风格（React 19 + Tailwind CSS，支持浅色/深色随系统切换、精简图标、等宽数据排版、虚拟滚动日志表），左侧 5 个主导航项：

1. **概览 & 实时（Live）**：顶部在途请求实时动态卡片、快捷接入地址复制（默认入口 + `/s/<id>`）、今日统计卡片（请求数/成功率/重试挽回）、内核内存与连接池健康态。
2. **站点管理（Sites）**：站点列表与协议徽章、一键切换「默认激活站点」、连通性测试；右侧抽屉编辑上游地址/Key/代理，以及**拖拽排序与开关绑定插件 + 自动渲染的站点级插件配置表单**。
3. **插件中心（Plugins）**：展示所有插件的**中文名称、中文功能介绍**、版本、来源、适用协议与权限徽章；**进入页面时后台异步并发检查远程更新（不阻塞渲染）**；支持 ZIP 拖拽导入、GitHub HTTPS 安装、导出 ZIP 分享、详情说明预览、热重载与一键更新/回滚。
4. **日志 & 诊断（Logs）**：虚拟滚动列表 + 多维筛选；点击展开全链路时间线抽屉（插件耗时/决策 + 每次尝试的 `connectionPhase`、`reusedSocket`、`upstreamStatus`、`lastUpstreamEvent`、`rateLimitKind`、会话窗口标题）+ 一键回放。
5. **系统设置（Settings）**：代理端口、默认上游代理、**关闭窗口销毁 WebView2 轻量模式开关（默认开启）**、开机自启、可选 GitHub Token、日志保留策略、一键安装 Agent Skill。

### 7.2 本地存储布局（`~/.relaydeck/`）
- `config.json`：全局设置、站点列表、默认激活站点、各站点插件链与配置（原子写入 + `backups/` 保留最近 5 份）
- `plugins/<plugin-id>/`：用户安装的外部插件或覆盖更新后的插件
- `plugin-backups/<plugin-id>/<version>/`：更新前自动备份，支持一键回滚
- `data.db`：SQLite WAL 数据库（`request_logs`、`attempt_logs`、`plugin_executions`、`plugin_kv`、`update_cache`）
- `live-status.json`：在途请求精简状态快照
- `runtime.json`：运行期实际监听端口（`proxyPort`、`controlPort`）、PID 与 64 字符随机本地 Control API 令牌（仅本机用户可读权限）

---

## 8. 测试与验证策略

1. **Rust 核心引擎集成测试**（内置本地 HTTP/HTTPS Mock 上游）：
   - `/s/<id>` 与默认站点路由切换、上游代理转发、OpenAI/Anthropic/Gemini 协议透传；
   - 原始字节保真（含 gzip 压缩请求体）、64 KiB 输出前探测窗重试与输出后严禁重放；
   - 建连前 TCP 瞬断连续计数与重置、上游空闲超时（验证保活不重置超时）、客户端取消立即终止重试；
   - 长时间压力循环验证内存与 SQLite 滚动清理稳定有界。
2. **插件运行时与首批 3 插件测试**：
   - QuickJS 超时中断、异常降级透传、权限拒绝校验（未声明权限禁止读文件/代注鉴权）；
   - `auto-retry`：429 / 503 / SSE 内嵌限流 / `Retry-After` / 固定与指数退避 / 限流细分；
   - `codex-compat`：完整迁移 `D:\Kai\Project\JavaScript\codex-api-compat` 的核心边界测试（`/responses` 补全、`invalid_encrypted_content` 独立有界重试、数字错误码归一化、SSE `error` 与心跳后 JSON 终态转换、`session_index.jsonl` 250ms 超时与标题清理）；
   - `anyrouter-websearch`：普通请求零干扰透传、`web_search_20250305` 转调 Mock Gemini `google_search`、重定向还原与超时降级、标准 Anthropic SSE 事件流格式验证。
3. **分发、CLI 与前端测试**：
   - ZIP 打包/SHA-256 校验/导入与 Mock GitHub HTTPS 异步更新检查 + 回滚；
   - `relaydeck` CLI `--json` 契约测试与 `sdk` 自文档输出校验；
   - UI 核心组件与 `configSchema` 动态表单渲染单元测试、Tauri 构建与窗口销毁后后台内存验证。
