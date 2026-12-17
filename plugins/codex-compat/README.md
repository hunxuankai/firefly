# Codex 协议兼容（codex-compat）

Firefly 内置 OpenAI Responses / Codex 兼容插件，完整迁移 `codex-api-compat` 的协议兼容与诊断能力：原样保留加密推理上下文、自动补齐 `/v1/responses` 路径、`invalid_encrypted_content` 独立有界重试、错误体与 SSE 终态帧归一化、拦截 HTTP 200 HTML 假成功响应，以及自动关联本机 Codex 会话窗口标题与密文计数诊断。

## 核心能力

- **路径补齐与上下文完整保留（`onRequest`）**：
  - 自动将 `/responses` 与 `/responses/...` 重写为 `/v1/responses...`。
  - 绝不修改请求体字节，完整保留 `encrypted_content`、`id`、`previous_response_id`、`item_reference`、`include` 以及压缩请求体。
- **`invalid_encrypted_content` 独立有界重试（`classifyAttempt`）**：
  - 仅识别结构化错误信封（JSON 错误体或 SSE `error` / `response.failed` / `response.incomplete` 帧），绝不误匹配普通模型文本输出。
  - 仅对 `POST /v1/responses` 与 `POST /responses` 执行独立桶（`encrypted_content`）有界重试，显式排除 `/responses/compact` 与 `/v1/responses/compact`。
  - 达到加密内容重试上限、禁用重试、路由不支持或已输出后明确返回 `fail`，防止后续 `auto-retry` 插件将携带 `invalid_encrypted_content` 的 HTTP 429 升级为无限重试。
- **HTML 假成功拦截（`onResponseHeaders`）**：
  - 在 Responses 路由上拦截 HTTP `2xx` 且 `Content-Type` 为 `text/html` 或 `application/xhtml+xml` 的网关错误页，统一转为 `502 upstream_protocol_error`。
- **SSE 终态帧与错误体归一化（`onSseEvent` / `onResponseBody`）**：
  - 将上游 SSE `event: error` 帧规范化转换为 Responses API 标准的 `event: response.failed`。
  - 将 JSON 错误体与 SSE 终态错误帧中的数字型 `error.code` 转为字符串。
  - 当等待重试期间已开启 SSE 心跳保活、随后上游返回非 SSE 终态 JSON（如 `{"object":"response","status":"completed","output":[...]}` 或 4xx/5xx 错误体）时，自动转换为标准 `event: response.<status>` / `event: response.failed` SSE 帧。
- **本机 Codex 会话标题与安全密文诊断（`onEnrichDiagnostics`）**：
  - 按 `thread-id` → `session-id` → `session_id` 顺序提取合法 UUID 会话 ID。
  - 基于白名单只读文件权限（`fs_read_whitelist`）与 1 秒 TTL 缓存读取 `~/.codex/session_index.jsonl`，遵循最后一次重命名并清洗 ANSI/VT/控制字符与双向隔离字符（最多 200 Unicode 字符）。
  - 仅记录 `inputItems`、`encryptedReasoningItems`、`compactionItems`、`otherEncryptedItems`、`hasPreviousResponseId` 等结构计数及安全 `upstreamRequestId` / `errorParam`，绝不落盘用户 Prompt 或密文内容。

## 推荐插件编排顺序

当与 `auto-retry` 配合使用时，建议在站点配置中将 `codex-compat` 排在 `auto-retry` **之前**：

1. `codex-compat` 优先接管 `invalid_encrypted_content` 的有界重试与上限熔断；
2. 其余普通 429 限流、5xx 波动与预连接瞬断自动透传给 `auto-retry` 处理。

## 配置项说明

| 字段 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `rewriteResponsesPath` | `boolean` | `true` | 是否自动将 `/responses` 与 `/responses/...` 重写为 `/v1/responses...` |
| `maxEncryptedContentRetries` | `number` | `2` | `invalid_encrypted_content` 最大原样重试次数（`0` 表示禁用） |
| `retryDelayMs` | `number` | `3000` | 上游未提供有效正数 `Retry-After` 时的重试等待时长（毫秒） |
| `maxRetries` | `number \| null` | `null` | 可选的跨桶总重试上限（`null` 表示不设总上限，`0` 表示禁止重试） |
| `heartbeatIntervalMs` | `number` | `15000` | SSE 心跳保活间隔（毫秒） |
| `upstreamIdleTimeoutMs` | `number` | `300000` | 上游空闲超时（毫秒） |
| `rejectHtmlOn200` | `boolean` | `true` | 是否拦截 Responses 路由上的 HTTP 2xx HTML 响应 |
| `normalizeNumericErrorCode` | `boolean` | `true` | 是否将数字型 `error.code` 归一化为字符串 |
| `convertSseErrorsToResponseFailed` | `boolean` | `true` | 是否将 SSE `event: error` 转换为 `event: response.failed` |
| `resolveSessionTitles` | `boolean` | `true` | 是否从本机 `session_index.jsonl` 解析 Codex 会话标题 |
| `sessionIndexPath` | `string` | `"~/.codex/session_index.jsonl"` | 本机 Codex 会话索引 JSONL 路径 |
