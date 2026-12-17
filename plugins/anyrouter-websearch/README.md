# AnyRouter 搜索复活（anyrouter-websearch）

Firefly 内置 Anthropic → Gemini 联网搜索桥接插件，解决 AnyRouter 等中转站在将 Claude Code 的 Anthropic 请求通过 `anthropic-genai-bridge` 桥接至 Gemini 模型时，因不支持 Anthropic 原生服务端工具 `web_search_20250305` 而返回 HTTP 500 报错的问题。

## 工作原理

1. **零干扰快速预检（`onRequest`）**：仅匹配 `POST /v1/messages` 与 `POST /messages`；若请求体 `tools` 数组中不包含 `web_search_*`（如 `web_search_20250305`），立即返回 `pass`，对普通 Claude Code 对话零开销、零干扰。
2. **复用同站点凭据调用 Gemini 原生 `google_search`**：
   - 自动提取最后一条用户消息中的搜索词（自动剥离 Claude Code 前缀 `Perform a web search for the query: `），并将工具声明中的 `allowed_domains` / `blocked_domains` 约束融合进检索提示。
   - 通过 `ctx.http.fetch` 同源委托站点认证（兼容 `UseSiteKey` 与 `Passthrough` 两种鉴权模式，API Key 绝不暴露给 JS 沙箱）请求 `/v1beta/models/<geminiModel>:generateContent`，启用 `{ "google_search": {} }` 并默认关闭思考预算（`thinkingBudget: 0`）以降低延迟。
   - 内置针对 `429` / `502` / `503` / `504` 及瞬时网络错误的子请求自动重试（遵循 `Retry-After`），并实时上报 Firefly 实时状态面板。
3. **安全解析 Google 重定向与域名过滤**：
   - 并发解析 `vertexaisearch.cloud.google.com/grounding-api-redirect/...` 的 `302 Location` 为真实网页地址；解析请求严格设置 `useSiteAuth: false` 与 `followRedirects: false`，站点凭据绝不外泄。
   - 解析超时或失败时自动回退保留原始链接，按 URL 去重并执行 `allowed_domains` / `blocked_domains` 过滤（支持精确域名与子域名匹配）。
4. **封装标准 Anthropic 响应**：
   - 流式请求（`stream !== false`）：合成标准 Anthropic SSE 序列（`message_start` → `server_tool_use` → `input_json_delta` → `web_search_tool_result` → `text_delta` → `message_delta` → `message_stop`）。
   - 非流式请求（`stream === false`）：合成等价标准 Anthropic `message` JSON 响应。

## 权限说明

- `upstream_fetch`：允许发起 Gemini 搜索子请求及 Google 跳转链接解析请求。
- `site_auth_delegate`：允许向同源站点委托注入站点 API Key，JS 沙箱无法读取原始密钥。

## 配置项说明

| 字段 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `geminiModel` | `string` | `"gemini-4-neon"` | 执行原生 `google_search` 的同站点 Gemini 模型 ID |
| `disableThinking` | `boolean` | `true` | 是否注入 `thinkingConfig.thinkingBudget = 0` 以降低搜索延迟 |
| `resolveRedirects` | `boolean` | `true` | 是否解析 Google Grounding 302 跳转链接为真实网址 |
| `redirectTimeoutMs` | `number` | `3000` | 单条跳转解析超时时间（500–15000 毫秒） |
| `maxRedirectConcurrency` | `number` | `6` | 跳转解析最大并发数（1–16） |
| `maxSearchRetries` | `number` | `3` | 搜索子请求遇到 429/502/503/504 或网络异常时的最大重试次数（0–10） |
| `retryDelayMs` | `number` | `2000` | 未返回 `Retry-After` 时的默认重试等待间隔（0–30000 毫秒） |
| `searchTimeoutMs` | `number` | `60000` | 单次 Gemini 搜索子请求超时上限（5000–120000 毫秒） |
