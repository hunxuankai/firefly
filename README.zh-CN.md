<div align="center">

<img src="assets/branding/firefly-app.svg" width="88" height="88" alt="Firefly Logo" />

# Firefly（萤火）

**轻量级、可编程的本地多站点 AI 代理与插件基座**

[![License: MIT](https://img.shields.io/badge/License-MIT-amber.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](Cargo.toml)
[![Tauri 2](https://img.shields.io/badge/Tauri-2.x-blue.svg)](src-tauri/tauri.conf.json)

[English](README.md) | 简体中文

</div>

---

**Firefly（萤火）** 是一款基于 **Rust + Tauri 2 + React + 内嵌 QuickJS** 构建的 7×24 常驻型本地多站点 AI 代理基座与桌面控制台。它位于你的 AI 编程客户端（Claude Code、Codex、Gemini CLI 或任意 HTTP 客户端）与各个中转站/官方站点之间，原生感知 **OpenAI（Chat & Responses）**、**Anthropic Messages** 与 **Google Gemini** 三家协议。

不同中转站的兼容性问题与增强能力全部以**同构插件**的形式解耦提供：无需重新编译主程序即可热加载、打包为 `.zip` 分享给他人，或直接通过纯 HTTPS 从 GitHub 安装与后台异步检查更新。

---

## 核心特性

- **真·轻量常驻后台模式（关闭窗口彻底销毁 WebView2）**
  - 关闭主窗口时调用 Tauri `window.destroy()` 彻底释放 WebView2 渲染进程（释放 ~150–300 MB 内存），后台仅保留极轻量的 Rust 代理核心与系统托盘（~15–30 MB）；点击托盘图标按需秒级重建界面。
- **多站点路由与三协议感知**
  - 支持显式站点路径（`http://127.0.0.1:17890/s/<site-id>/...`）让多个客户端同时绑定不同站点，也支持默认激活站点入口（`http://127.0.0.1:17890/...`）在控制台一键切换。
  - 原生识别 **OpenAI / Anthropic / Gemini** 三家协议，支持按站点独立配置上游 HTTP/HTTPS/SOCKS 代理，以及「透传客户端凭据」或「使用站点保存的 API Key」两种鉴权模式。
- **经实战验证的流式可靠性底座（Rust 内核）**
  - 原样保留请求字节（含压缩体与加密推理上下文 `encrypted_content`，绝不破坏字段）。
  - **64 KiB 输出前 SSE 探测窗**：模型未输出正文/工具调用前的流内限流可干净重试且不泄露失败帧；一旦提交输出即锁死状态，严禁重放。
  - 建连前 TCP/TLS 瞬断独立有界重试、上游空闲超时（客户端背压期间自动暂停计时、本地心跳与上游 `ping` 均不误重置）、透明流式解压 `gzip` / RFC 1950 `deflate` / `br`、协议合规 SSE `ping` 保活心跳，以及客户端断开（如按下 `ESC`）即时取消传播。
- **四层「防卡死」实时状态反馈**
  - 彻底告别 Agent 重试时无声转圈像卡死的焦虑：（1）协议级 SSE `ping` 保活防断流；（2）系统托盘悬停动态展示重试次数与原因；（3）原子更新 `~/.firefly/live-status.json` 供 Claude Code `statusLine` 等终端状态栏零开销联动；（4）桌面控制台顶部实时在途卡片（含倒计时、限流分类、一键「立即重试」与「中止」）。
- **同构 QuickJS 插件体系（零外部 Node/Bun 运行时依赖）**
  - 内置插件与外部插件 100% 同构（`manifest.json` + 单文件 ES2022 `index.js`），运行在有界内存（32 MiB）与超时中断保护的 QuickJS Worker 池中，插件间按独立 `AsyncContext` 隔离防原型链污染，支持周期性 GC 与平滑轮换。
  - Rust 层静态路径/协议预过滤确保未命中插件的普通流量零拷贝直通、完全不进入 JS。
  - 支持带 SHA-256 校验与 ZipSlip/炸弹防护的 `.zip` 导入导出；支持**纯 HTTPS 从 GitHub 安装与后台异步非阻塞检查更新**（无需安装 `gh` CLI），更新前自动备份并支持一键回滚。
- **面向 Agent Harness 的自服务调试与插件开发闭环**
  - 提供版本化本地 Control API（`127.0.0.1:17891/api/v1/*`，随机 Bearer 令牌鉴权）、全命令 `--json` 的 `firefly` CLI、自文档化 SDK 接口（`firefly sdk types/overview/schema/examples`）、插件脚手架、QuickJS 沙箱校验、脱敏诊断日志与请求回放，并配套官方 `SKILL.md`——让 Claude Code / Codex 可以直接查错、写插件并端到端自测。

---

## 总体架构

```text
  Claude Code / Codex / Gemini CLI / 任意客户端
          │  http://127.0.0.1:17890[/s/<site-id>]/...
          ▼
┌───────────────────────────────────────────────────────────────────┐
│  Rust 核心引擎 (firefly-core, Tokio + Axum + Reqwest + SQLite)    │
│  ├─ 多站点路由 (/s/<id> + 默认站点) 与三家协议识别                 │
│  ├─ 流式可靠性引擎 (64KiB 探测窗 / 心跳保活 / 空闲超时 / 取消传播)  │
│  ├─ 有界 QuickJS 插件池 (firefly-plugins, 独立 Context 沙箱隔离)  │
│  ├─ 实时状态总线 (SSE + ~/.firefly/live-status.json) + WAL 日志库 │
│  └─ 本地 Control API (127.0.0.1:17891/api/v1/*, Bearer Token)     │
└────────────────┬────────────────────────────────┬─────────────────┘
                 │                                │
     ┌───────────▼───────────┐        ┌───────────▼───────────┐
     │  Tauri 2 桌面控制台    │        │  firefly CLI (--json) │
     │  React 19 + Tailwind  │        │  + 官方 SKILL.md      │
     │  关闭窗口即 destroy()  │        └───────────────────────┘
     └───────────────────────┘
```

---

## 首批内置插件

| 插件 ID | 中文名称 | 适用协议 | 功能介绍 |
| :--- | :--- | :--- | :--- |
| `auto-retry` | 智能自动重试 | `*`（全协议） | 拦截 HTTP `429`/`5xx`、SSE 流内限流、高并发拥堵、自定义正则及建连前瞬断，支持固定/指数退避与 `Retry-After` 优先，细分限流类型（`tokens`/`requests`/`concurrency`/`quota`）并实时上报重试进度。 |
| `codex-compat` | Codex 协议兼容 | `openai` | 完整迁移 `codex-api-compat` 能力：原样保留请求字节与 `encrypted_content`、`/responses` 自动补齐 `/v1/responses`、`invalid_encrypted_content` 独立有界重试（不升级为无限限流重试）、拦截 HTTP 200 HTML 页面、数字 `error.code` 转字符串、SSE `error` 与心跳后 JSON 终态转为 `response.failed`/`response.completed`，并自动关联 `~/.codex/session_index.jsonl` 会话窗口标题。 |
| `anyrouter-websearch` | AnyRouter 搜索复活 | `anthropic` | 解决 AnyRouter 等中转站将 Anthropic 请求桥接至 Gemini 时因不支持原生工具 `web_search_20250305` 导致的 500 报错；复用同站点凭据调用 Gemini 原生 `google_search`，可选还原真实目标链接并按 `allowed_domains`/`blocked_domains` 过滤，封装为标准 Anthropic SSE 流无缝恢复 Claude Code 及其子代理的联网搜索能力。 |

---

## 快速开始

### 环境要求
- **Rust** 1.88+（Edition 2024）
- **Node.js** 20+ 与 **pnpm** 9+

### 从源码构建

```bash
# 1. 安装前端与插件构建依赖，编译 3 个内置 QuickJS 插件
pnpm install
pnpm build:plugins

# 2. 构建 React 桌面控制台
pnpm build:ui

# 3. 编译 Rust CLI 与无头守护进程
cargo build --release --bin firefly

# 4. 编译 Tauri 2 桌面托盘程序（启用 custom-protocol 内嵌前端构建产物）
cargo build --release --manifest-path src-tauri/Cargo.toml --features custom-protocol
```

### 命令行与无头模式使用

```bash
# 启动无头代理（127.0.0.1:17890）与 Control API（127.0.0.1:17891）
firefly serve

# 添加一个站点并启用「智能自动重试」与「AnyRouter 搜索复活」插件
firefly site add \
  --id anyrouter \
  --name "AnyRouter" \
  --base-url "https://anyrouter.top" \
  --protocols anthropic,openai,gemini \
  --auth-mode passthrough \
  --plugins auto-retry,anyrouter-websearch

# 设为默认激活站点
firefly site activate anyrouter

# 客户端接入地址：
#   指定站点：http://127.0.0.1:17890/s/anyrouter
#   默认站点：http://127.0.0.1:17890

# 实时观察在途请求与重试倒计时
firefly live --watch

# 查询脱敏请求日志与完整尝试/插件执行链路
firefly logs --status 429 --limit 20
firefly trace <request-id>
```

### 安装 Agent Harness 官方 Skill

```bash
# 安装到 Claude Code（~/.claude/skills/firefly/SKILL.md）
firefly skill install --target claude

# 或安装到通用 Agents 目录（~/.agents/skills/firefly/SKILL.md）
firefly skill install --target agents
```

---

## 开发与分享插件

插件使用 TypeScript 基于 `@firefly/plugin-sdk` 编写，打包为单文件 ES2022 JS 即可热加载或分享：

```bash
# 随时导出当前宿主最新 SDK 类型定义与内置参考插件源码
firefly sdk types
firefly sdk examples anyrouter-websearch --json

# 生成新插件工程（自带 manifest.json、src/index.ts、SDK .d.ts、tsconfig.json）
firefly plugin scaffold ./my-plugin \
  --id my-plugin \
  --display-name "自定义站点修复" \
  --description "为指定中转站提供自定义请求改写与错误处理" \
  --protocol anthropic

# 类型检查、打包并在 QuickJS 沙箱内校验
cd my-plugin && npm install && npm run typecheck && npm run build
firefly plugin validate . --json

# 导出带 SHA-256 校验的 .zip 分享包，或直接通过纯 HTTPS 从 GitHub 安装
firefly plugin pack my-plugin --out my-plugin-1.0.0.zip
firefly plugin install owner/repo/plugins/my-plugin
```

---

## 运行完整测试

```bash
pnpm build:plugins
pnpm test:plugins
pnpm test:ui
cargo test --workspace
cargo test --manifest-path src-tauri/Cargo.toml
```

---

## 开源协议

MIT © 2026 Firefly Contributors，详见 [LICENSE](LICENSE)。
