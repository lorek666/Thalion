# Agent 循环规格

对应 PRD §5.7、§7。类型签名见[核心契约](../contracts/core-traits.md)。

## 概念
| 名称 | 含义 | ID |
|---|---|---|
| 会话 session | 一个工作区里的一串对话 | `session_id` |
| 任务 task | 处理一条用户消息，直到停止 | `task_id`（ULID） |
| 步 step | 一次模型调用，加上它提出的工具调用 | 任务内序号 `step`，从 1 开始 |
| 工具调用 | 模型提出的一次调用 | `tool_call_id`，沿用 provider 给的 id，没有就生成 |

撤销、usage、事件都按 `task_id` 归组。

## 消息模型
```rust
pub enum Role { User, Assistant, Tool }
pub struct Message { pub role: Role, pub parts: Vec<Part>, pub interrupted: bool }
pub enum Part {
    Text(String),
    ToolCall(ToolCall),
    ToolResult { tool_call_id: String, content: String, is_error: bool },
}
```
- 只追加（ADR 0005）。被取消的半截回答也保存，`interrupted = true`。
- 每个 `ToolCall` 都必须有对应的 `ToolResult`，被拒绝、取消、出错也一样；否则下一次请求会被 provider 拒绝。
- 工具调用回放时，Provider 必须沿用该调用保存的 `provider_state` 与原始 Part 表示，不得用 `ToolCall` 的 id/name/args 重新序列化后发送；核心循环不解释 `provider_state` 的内容。

## 状态机
```
Start → Requesting → Streaming ─┬→ 没有工具调用 → Finished(completed)
                                └→ 有工具调用 → 逐个：Deciding → [AskingUser] → Running
                                                全部处理完 → 检查上限 → Requesting
任意状态 ── Ctrl-C ──────────→ Finished(cancelled)
任意状态 ── 不可重试的错误 ──→ Finished(error)
```
- 前台循环检查步数、时长、任务预算和重复调用。以规范化工具参数为依据，长度 1 到 4 的调用序列连续出现三次即停止，后续调用不执行。上限事件保留，下一任务在动态环境携带通知，不写入虚构的助手消息。
- 任务默认上限为 40 步、200,000 新增等效 token。优先使用服务商总计，否则按已知分量与本地缺项估算相加。口径明确时，缓存读取不计入新增预算，缓存写和输出正常计入。口径未知时不扣缓存。预算加法采用饱和计算。此口径只用于限制任务，不用于估价、用量事件或账单。后台摘要也计入预算。
- 只有一批全部为宿主明确识别的本地只读调用时才能并发，最多 4 路。逐项经过 PermissionService，按模型调用顺序回填，真实执行事件可交错。其余批次按序，MCP 自报只读不作为依据。
- 系统提示要求分步计划、先读后改、尊重拒绝、处理冲突和核实结果。工具回执在动态环境按消息位置标为不可信。MCP 和附件以数据字段传递，MCP 正文及其后续回答不进入下一任务、摘要或可恢复文本。同一任务成功读取 MCP 结果后，后续写入、删除和命令逐次经 `PermissionService` 确认。公开网页仍只用于无工具的当轮总结。
- 用户拒绝某个调用不结束任务：拒绝作为 `ToolResult`（`is_error = true`）交回模型，由模型决定下一步。

## 停止原因（task_finished.outcome）
| 值 | 何时 | 告诉用户 |
|---|---|---|
| `completed` | 模型结束且没有工具调用 | 最终回答 |
| `limit_reached` | 四种上限之一，附 `kind` | 哪个上限、已完成什么、可以撤销 |
| `cancelled` | 用户中断 | 已中断，已做的改动可以撤销 |
| `truncated` | 输出达到 `max_output`，即使参数完整也丢弃本次工具提议，保留已有文字并标记截断 | 回答被截断 |
| `error` | 不可重试或重试用尽，附 `kind` | 按 providers.md 的错误映射给出下一步 |

## Provider 流
- 工具调用参数的流式片段由各 Provider 内部拼接，拼完整后才发出 `StreamEvent::ToolCall`；循环不处理片段。
- 参数不是合法 JSON 或不符合 schema：不执行，回 `ToolResult`，错误码 `invalid_arguments`，计入步数。
- provider 原始停止值到 `StopReason` 的映射在各 Provider 里做。

## 重试
- 服务商在首个流事件前明确拒绝过长上下文时按 [上下文规格](context.md) 缩小后最多重发一次，不重放任何工具。
- 收到任一流事件后断流，保存已收到的部分（`interrupted`），按断流规则结束任务。取消和任务时限在等候退避期间同样有效。
- 首个事件之前，普通限流（429）和仍映射为 `Http` 的 5xx 可重试。`BadUrl`、`InvalidKey`、`InsufficientBalance`（含额度耗尽的 429）、`Unsupported` 和其他永久错误直接结束。HTTP 状态以 Provider 的错误映射为准。
- `Timeout`、`Network` 单独出现时按结果未知结束。仅当 Provider 能确认请求尚未发出，或服务端明确拒绝处理（例如 HTTP 408）时，才标记相应错误为 `Retryable`。发送后等候响应超时、网关超时（504/524）、成功响应体读取或解析异常均保留原错误类别并结束请求。`Retry-After` 本身不能使这些错误变为可重试。
- 同一步首次请求后最多重试 3 次。缺少或无法解析 `Retry-After` 时，依次等待 1、2、4 秒。有效提示覆盖本次退避：解析非负整数秒或 HTTP 日期，用响应接收时刻计算日期差，过去的日期取 0。0 到 30 秒（含两端）按提示等待，超过 30 秒直接以原错误结束。大到超出整数表示的有效秒数也超过上限。等待时长和尝试次数由循环统一控制。
- 工具失败不自动重试，结果交回模型。

## 取消
- 每个任务一个 `CancelToken`，基于 `tokio::sync::watch` 自己实现，不新增依赖。
- 第一次 Ctrl-C：中止当前请求；正在运行的命令按 permissions.md 结束整组进程；正在写的文件靠原子写入保证要么是旧内容、要么是新内容。尚未执行的工具调用回 `ToolResult`"cancelled"。记录 `task_finished(cancelled)`。
- 1s 内第二次 Ctrl-C：立即退出进程。崩溃恢复在 M1 定。

## 事件字段
公共字段见核心契约（`id`、`session_id`、`task_id`、`ts`、`seq`）。事件不记录完整 prompt 和完整文件内容（硬性规则 4）。

| type | 额外字段 |
|---|---|
| `session_started` | `workspace`、`provider`、`model` |
| `user_message` | `message_id`、`chars` |
| `assistant_delta` | 只推给界面做流式显示，不落库 |
| `assistant_message` | `message_id`、`step`、`chars`、`has_tool_calls`、`interrupted` |
| `tool_proposed` | `tool_call_id`、`tool`、`step`、`args`（落库按脱敏规则；Eval mock 见核心契约）、`provider_state`?（落库/导出剥离正文、只留签名等小元数据，D4/D29 修订；完整 raw Part 以消息为准；缺失省略） |
| `permission_decided` | `tool_call_id`、`decision`、`risk`?、`reason`?、`approval_digest`? |
| `effect_intended` | `tool_call_id`、`approval_digest`、`targets`（路径与改动前哈希）；同时写入 checkpoints 的 journal 并 fsync |
| `tool_started` | `tool_call_id` |
| `tool_finished` | `tool_call_id`、`is_error`、`error_code`?、`effect`?（四种状态）、`targets`?（改动后哈希）、`result_kind`（`inline`/`trimmed`/`artifact`）、`bytes`、`duration_ms` |
| `checkpoint_created` | `tool_call_id`、`checkpoint_id`、`op` |
| `usage_recorded` | `step`，其余同 `usage_records` |
| `compacted` | `context_window_id`、`before_tokens`、`after_tokens`（M1） |
| `limit_reached` | `kind`、`value`、`limit` |
| `task_finished` | `outcome`、`kind`?、`steps`、`duration_ms` |
| `undo_applied` | `target_task_id`、`files_restored`、`conflicts` |
| `memory_superseded` | `previous_id`、`replacement_id`（用户明确替换记忆，v1，无任务 ID 和记忆正文） |
| `error` | `kind`、`message_key`（不带原始错误里的敏感内容） |

## tasks 表（已确认，M1 建全表时写入 schema.sql）
```sql
CREATE TABLE tasks (id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
  user_message_id TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN
    ('running','completed','limit_reached','cancelled','truncated','error')),
  outcome_detail TEXT, steps INTEGER NOT NULL DEFAULT 0,
  started_at TEXT NOT NULL, finished_at TEXT);
```
- 和 `jobs` 的关系：job 是后台运行单位（M3），一个 job 包含一个或多个任务，`jobs.payload_json` 引用 `task_id`。
- M0 不建库（只用 checkpoints），任务信息先写 events；M1 建全表时一起加。
- 启动时发现 `status = 'running'` 的任务，标为 `error`（`interrupted_by_crash`），不自动续跑。

## 验收（随 M0-T07）
- 用 mock provider 覆盖：正常完成、四种上限、取消、开始输出后断流不重试、开始输出前限流重试成功、参数非法、用户拒绝后模型继续。
- 测试保证每个 `ToolCall` 都有对应的 `ToolResult`。
