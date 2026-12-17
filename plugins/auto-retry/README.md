# 智能自动重试（auto-retry）

Firefly 内置可靠性插件，针对不同 AI 中转站常见的 **HTTP 429 限流**、**渠道高并发拥堵**、**5xx 服务波动**、**SSE 流内嵌错误** 以及 **预连接瞬断** 提供透明原样重试能力，并在实时状态面板展示重试次数、等待倒计时与限流归类，同时配合协议感知的 SSE 心跳保活避免 Agent 客户端超时断流。

## 核心能力

- **全协议兼容**：适用于 OpenAI、Anthropic、Gemini 及自定义中转站（`protocols: ["*"]`）。
- **多维度错误识别**：
  - HTTP 状态码匹配（默认 `[429, 502, 503, 504, 529]`）
  - 结构化错误码识别（`rate_limit_exceeded`、`rate_limit_error`、`session_concurrency_limit`、`overloaded_error`、`service_unavailable`、`resource_exhausted` 等）
  - 内置中转站限流/过载文案识别（如 `Channel concurrent session limit`、`currently experiencing high demand`、`Too many requests` 等）
  - 用户自定义正则表达式匹配（`customErrorPatterns`，自动容错非法正则）
  - 预连接瞬时网络错误重试（`ECONNRESET`、`ECONNREFUSED`、`ETIMEDOUT`、`EAI_AGAIN`、`ENETUNREACH`、`EHOSTUNREACH` 等）
- **安全不重放边界**：仅在模型尚未向客户端提交有效输出前触发重试；一旦输出提交（`outputCommitted` / `hasResponseOutput`），立即停止重试，避免重复输出或重复扣费。
- **灵活退避策略**：支持固定间隔（`fixed`）、指数退避（`exponential` + `maxDelayMs` 上限）、±20% 随机抖动（`jitter`）以及上游 `Retry-After` 响应头优先遵循。
- **实时遥测与 SSE 心跳保活**：每次重试通过 `ctx.state.report` 实时上报阶段、重试次数、等待倒计时、限流类型（并发 / Token / 请求 / 配额）与可读中文提示，并自动透传心跳保活与上游空闲超时参数。

## 配置项说明

| 字段 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `retryStatuses` | `number[]` | `[429, 502, 503, 504, 529]` | 触发重试的 HTTP 状态码列表 |
| `customErrorPatterns` | `string[]` | `[]` | 自定义错误正文 / SSE 数据正则列表（忽略大小写） |
| `backoffMode` | `"fixed" \| "exponential"` | `"fixed"` | 退避模式：固定等待或指数退避 |
| `baseDelayMs` | `number` | `3000` | 基础等待时长（毫秒） |
| `backoffMultiplier` | `number` | `2` | 指数退避倍数（`>= 1`） |
| `maxDelayMs` | `number` | `30000` | 指数退避最大等待上限（毫秒） |
| `jitter` | `boolean` | `false` | 是否叠加 ±20% 随机抖动 |
| `respectRetryAfter` | `boolean` | `true` | 是否优先遵循上游正数 `Retry-After` 响应头 |
| `maxRetries` | `number \| null` | `null` | 最大总重试次数；`null` 表示无限重试直至成功或取消，`0` 表示禁用 |
| `maxConnectionRetries` | `number` | `2` | 预连接瞬断最大重试次数 |
| `heartbeatIntervalMs` | `number` | `15000` | SSE 心跳保活间隔（毫秒） |
| `upstreamIdleTimeoutMs` | `number` | `300000` | 上游空闲超时（毫秒） |

## 配置示例

### 指数退避 + 自定义中转站错误匹配

```json
{
  "backoffMode": "exponential",
  "baseDelayMs": 2000,
  "backoffMultiplier": 2,
  "maxDelayMs": 30000,
  "jitter": true,
  "maxRetries": 8,
  "customErrorPatterns": [
    "custom_relay_busy",
    "upstream_channel_saturated"
  ]
}
```
