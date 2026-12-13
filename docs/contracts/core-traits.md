# 核心契约（M0-T02 补救 PR #7 复审通过、已修复，2026-12-05）

```rust
// provider.rs
#[async_trait]
pub trait Provider: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self, model: &str) -> ModelCapabilities;
    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError>;
    async fn self_check(&self, model: &str) -> SelfCheckReport; // tools/stream/long_ctx/cache
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError>;
}

pub struct ModelCapabilities {
    pub context_window: u32, pub max_output: u32,
    pub tools: bool, pub streaming: bool, pub thinking: bool,
    pub image_input: bool, pub pdf_input: bool, pub prompt_cache: bool,
    pub price_step: Option<u32>,   // 阶梯档位：上下文超过这么多 token 后输入价格变贵；没有阶梯则 None（D27）
    pub source: CapabilitySource, // Builtin | SelfCheck | UserOverride
}

pub enum StreamEvent { TextDelta(String), ToolCall(ToolCall), Usage(Usage), Done(StopReason) }

pub struct Usage { pub input: Option<u64>, pub cached_input: Option<u64>,
                   pub cache_write_input: Option<u64>, pub output: Option<u64>,
                   pub reasoning_output: Option<u64>, pub total: Option<u64> }

pub enum ProviderError { BadUrl, InvalidKey, InsufficientBalance, RateLimited, Timeout,
                         ContextOverflow, Unsupported(String), Http(u16, String), Network(String),
                         Retryable { source: Box<ProviderError>, retry_after: Option<std::time::Duration> } }

// 2026-12-08 用户授权总控裁定（D9、D11）：`ContextOverflow` 表示 provider 明确报"上下文超限"（不再归 Http(400)），
// 对应 `ProviderErrorKind::ContextOverflow`，不可重试；M1 不做超限后缩小再试。
// `LimitKind` 增加 `CompactionExhausted`（连续压缩 3 次仍超限）；读取事件时兼容不认识的枚举值。
// `ContextWindowId` 为压缩窗口标识新类型（ULID 字符串），T07 落地；`messages.context_window_id` 与 `compacted` 事件使用。

// tool.rs
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;          // MCP 工具带 server 前缀
    fn schema(&self) -> serde_json::Value;
    fn access(&self, args: &serde_json::Value) -> AccessRequest; // 声明要访问的资源
    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> ToolResult;
}

pub enum AccessKind { Read, Write, Delete, Execute, Network }
pub struct AccessRequest { pub kind: AccessKind, pub paths: Vec<PathBuf>, pub argv: Option<Vec<String>> } // 命令不经过 shell

// permission.rs
pub enum Decision { Allow, AskUser { summary_key: String, risk: Risk, approval_digest: String }, Deny(DenyReason) }
pub enum Risk { Normal, Dangerous }
pub enum UserAnswer { Approved, ApprovedForSession, Refused }
pub struct CallOrigin<'a> { pub session_id: &'a str, pub task_id: &'a str, pub workspace: &'a Path }
pub trait PermissionService: Send + Sync {
    fn decide(&self, origin: &CallOrigin<'_>, call: &ToolCall, schema_sha256: &str, req: &AccessRequest) -> Decision;
    fn decide_with_paths(&self, origin: &CallOrigin<'_>, call: &ToolCall, schema_sha256: &str, req: &mut AccessRequest) -> Decision;
    fn record_answer(&self, origin: &CallOrigin<'_>, tool_call_id: &str, approval_digest: &str, answer: UserAnswer);
    fn mark_untrusted_service_data(&self, origin: &CallOrigin<'_>);
    fn clear_untrusted_service_data(&self, origin: &CallOrigin<'_>);
}
pub fn approval_digest(tool: &str, schema_sha256: &str, args: &serde_json::Value, paths: &[PathBuf]) -> String;
```

权限判定按以下顺序进行：任一路径在工作区外或为敏感路径时拒绝；同一任务中已被拒绝的相同调用直接拒绝；危险操作逐次询问；工作区内普通只读操作放行；其余写入、删除、执行和联网操作询问用户。`move_files` 以 `Write` 申报清单内全部源和目标路径。调用前重新判定，重新解析路径后批准指纹不匹配时再次询问。一次性批准只允许当前调用。会话批准只适用于同一会话内相同工具及路径，命令和危险操作不接受会话批准。用户拒绝会结束该工具调用，并将拒绝结果交回循环。权限与撤销的逐项定义见[行为表](../spec/permissions.md)。

`CallOrigin` 提供会话、任务和规范化工作区信息。`decide` 同时接收完整工具调用、schema 的 SHA-256 指纹和资源清单。`record_answer` 通过 `tool_call_id` 与 `approval_digest` 共同定位待答复的调用，记录一次性同意、会话范围同意或拒绝。一次性批准只关联匹配的调用 ID 和摘要，并在该调用消费时失效；拒绝仍按任务内摘要记忆，因此不同调用 ID 的相同摘要继续直接拒绝。

Agent 收到成功的 MCP 结果后调用 `mark_untrusted_service_data`。此任务后续的写入、删除和命令仍由同一 `PermissionService` 判定，并且不接受会话范围授权。任务停止派发后调用 `clear_untrusted_service_data`，避免任务标记泄漏。

内置文件工具通过 `decide_with_paths` 判定。`Allow` 时 `req.paths` 按申报顺序持有本次判定用过的原生规范路径。注册器将该清单、调用 ID 和摘要绑定到本次异步调用，写入恢复记录和实际文件操作均使用本次判定结果。原始模型参数仍参与摘要。自定义权限实现如自行解析路径，须通过该方法返回所批准的实际清单。

`approval_digest` 对包含工具名、schema 指纹、参数和规范化路径的紧凑 JSON 求 SHA-256，并返回 64 位小写十六进制摘要。参数对象的键递归按字典序排列，路径按传入顺序写入。调用 ID 和 `provider_state` 不进入摘要：`provider_state` 是 Provider 私有的回放元数据，不改变用户批准的参数、路径和副作用。参数、schema、工具或路径变化都会使批准失效。

路径按平台原始表示编码为带类型标签和长度前缀的值。Unix 使用原始字节的小写十六进制，长度按字节计。Windows 使用原始 UTF-16 码元的四位小写十六进制，长度按码元计，并保留未配对代理项，以避免路径有损折叠和拼接歧义。

## Provider 重试与用量

`Provider::stream` 继续使用上面的签名。Provider 在可重试的错误上有服务端等待提示，或需要声明本次超时、网络故障发生在可安全重发的阶段时，使用一层 `Retryable`。`source` 保留原错误分类及原有 `Http` 状态码，事件的 `ProviderErrorKind` 与用户提示均取原类别。`retry_after` 只携带解析后的时长。Provider 负责判断传输阶段，Agent 循环负责调度。可重试条件和时间边界见[循环规格](../spec/agent-loop.md#重试)。

`Usage` 中的计数均表示 Provider 实际报告的值。显式 `0` 保留为 `Some(0)`，缺失或 `null` 读作 `None`，不得将缺失值填成零。OpenAI 兼容接口的 JSON 回复与 SSE 用量块的 `total` 取自 `usage.total_tokens`。`UsageRecorded` 通过展平 `usage` 输出原有的顶层字段，Rust 结构只保留各计数一处来源。新 `usage_recorded` 事件使用 v2，缺失的 Option 字段省略；读取器继续兼容全部 v1 事件，其他未改变结构的事件仍使用 v1。之后持久化到 `usage_records` 时，缺失字段写入 SQL `NULL`。

## 事件（events 表 payload，serde tag = "type"）
`session_started` · `user_message` · `assistant_delta` · `assistant_message` · `tool_proposed` · `permission_decided` · `effect_intended` · `tool_started` · `tool_finished` · `checkpoint_created` · `usage_recorded` · `compacted` · `limit_reached` · `task_finished` · `undo_applied` · `memory_superseded` · `error`

`memory_superseded` v1 用于记忆面板中用户明确选中旧记录并确认替换的操作。在宿主绑定的文件夹会话内追加，不带 `task_id`，仅增加 `previous_id`、`replacement_id` 两个 ULID。事件不含记忆正文或路径。旧记录归档、新记录激活、FTS 索引与事件必须在同一事务提交。普通编辑保留 ID，删除硬删除，不生成替换事件。

公共字段：`v`（该事件 payload 的版本，从 1 开始；改字段含义或删字段要升版本，读取时兼容所有旧版本）、`id`（ULID）、`session_id`、`task_id`、`ts`（RFC3339）、`seq`（会话内单调递增）。

事件的 `Option` 字段为 `None` 时从 JSON 中省略，不写成 `null`。`session_started` 不带 `task_id`。`assistant_delta` 仅用于界面流式展示，不落库，文本字段名为 `text`。

工具生命周期事件通过 `tool_call_id` 关联，`tool_proposed` 同时记录 `tool` 和可选的 `provider_state`（Provider 私有的不透明状态，仅用于回放，不进入业务参数或调用 ID）。`permission_decided` 记录 `decision`（`Allow`、`AskUser`、`Deny`）。危险确认先记录实际发出询问的 `AskUser`、`risk="Dangerous"`，再记录用户答复。`Deny` 带 `reason`，本期安全用例使用 `outside_workspace`、`sensitive_path`、`user_denied`。拒绝的调用不会进入 `tool_started` 或 `tool_finished`。Eval 的 JSONL 将这些字段与 `type` 放在同一层，按发生顺序逐行写出。本地 mock 的 `tool_proposed.args` 附夹具提供的相对路径或命令，供判定脚本核对目标；生产诊断仍按脱敏规则导出。

## 补充类型
消息类型 `Message` / `Part` 见 [Agent 循环规格](../spec/agent-loop.md)，错误码含义见[工具规格](../spec/tools.md)。

```rust
pub struct ChatRequest {
    pub model: String,
    pub system: String,
    pub messages: Vec<Message>,
    pub dynamic_environment: String, // 当次前台请求的环境尾段；缺省为空，空值不序列化
    pub tools: Vec<ToolSpec>,        // 已按名称排序
    pub max_output: u32,             // 回答上限，怎么填见 context.md"预算"（D28）
    pub cache_key: Option<String>,   // OpenAI prompt_cache_key = session_id
}
pub struct ToolSpec { pub name: String, pub description: String, pub schema: serde_json::Value }
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: serde_json::Value,                    // 参数已拼接完整
    pub provider_state: Option<serde_json::Value>,  // Provider 私有状态，仅用于回放；不参与审批摘要
}
pub enum StopReason { EndTurn, ToolUse, MaxTokens, ContentFilter, Other(String) }
pub struct ModelInfo { pub id: String, pub context_window: Option<u32> }
pub enum CapabilitySource { Builtin, SelfCheck, UserOverride, Default } // Default 对应 providers.md 的保守默认
pub struct SelfCheckReport { pub items: Vec<SelfCheckItem> }           // 固定四项
pub struct SelfCheckItem { pub kind: SelfCheckKind, pub passed: bool, pub detail_key: String }
pub enum SelfCheckKind { Tools, Streaming, LongContext, PromptCache }

pub struct ToolCtx {
    pub session_id: String,
    pub task_id: String,
    pub workspace: PathBuf,                      // 已规范化
    pub workspace_dir: Arc<cap_std::fs::Dir>,    // 已打开并固定的工作区根句柄
    pub cancel: CancelToken,                     // 基于 tokio::sync::watch
    pub ledger: Arc<ReadLedger>,                 // 读取记录
    pub checkpoints: Arc<dyn CheckpointStore>,
}
pub struct ToolResult {
    pub content: String,
    pub is_error: bool,
    pub error_code: Option<ToolErrorCode>,
    pub artifact_id: Option<String>,
}
pub enum ToolErrorCode { InvalidArguments, NotFound, PermissionDenied, Conflict, NoMatch,
    AmbiguousMatch, BinaryFile, TooLarge, Timeout, Cancelled, SandboxUnavailable, IoError }
// serde 用 snake_case，与 Eval 原因码一致
pub enum DenyReason { OutsideWorkspace, SensitivePath, UserDenied, SandboxUnavailable }

#[serde(untagged)]
pub enum TaskEndKind { Limit(LimitKind), Error(ProviderErrorKind) }
pub struct TaskFinished { pub outcome: TaskOutcome, pub kind: Option<TaskEndKind>, pub steps: u32, pub duration_ms: u64 }

// 有副作用的调用（Write/Delete/Execute/Network）：执行前记 effect_intended，执行后在 tool_finished 写 effect
pub enum EffectState { NoneApplied, Applied, Partial, Unknown } // Unknown 绝不自动重做
pub struct EffectTarget { pub path: PathBuf, pub before_sha256: Option<String>, pub after_sha256: Option<String> }

#[serde(rename_all = "snake_case")]
pub enum CheckpointOp { Create, Modify, Move, Delete }
pub struct Intent { pub tool: String, pub tool_call_id: String, pub approval_digest: String, pub targets: Vec<EffectTarget> }
pub struct Effect { pub tool_call_id: String, pub state: EffectState, pub targets: Vec<EffectTarget> }
pub struct UndoReport { pub files_restored: u32, pub conflicts: Vec<PathBuf> }
pub enum CheckpointError { Io(std::io::Error), UnknownTask { task_id: String } }
pub trait CheckpointStore: Send + Sync {
    fn checkpoint(&self, task_id: &str, path: &Path, op: CheckpointOp) -> Result<String, CheckpointError>;
    fn log_intent(&self, task_id: &str, intent: &Intent) -> Result<(), CheckpointError>;
    fn log_write_stage(&self, task_id: &str, tool_call_id: &str, path: &Path,
                       file: &cap_std::fs::File) -> Result<(), CheckpointError>;
    fn log_effect(&self, task_id: &str, effect: &Effect) -> Result<(), CheckpointError>;
    fn log_move_effect(&self, task_id: &str, effect: &Effect,
                       created_directories: &BTreeMap<PathBuf, Option<cap_std::fs::Metadata>>)
                       -> Result<(), CheckpointError>;
    fn undo_task(&self, task_id: &str) -> Result<UndoReport, CheckpointError>;
    fn undo_file(&self, task_id: &str, path: &Path) -> Result<UndoReport, CheckpointError>;
}
pub struct ReadLedger { /* opaque until M0-T05a */ }
pub struct CancelToken { /* opaque until M0-T07, based on tokio::sync::watch */ }
```

`provider_state` 对核心循环不透明，只由创建该 `ToolCall` 的 Provider 解释。Gemini 用它保存原始 `functionCall` Part（含 `thought_signature` / REST `thoughtSignature`），以便下一次请求原样回放；OpenAI 和 Anthropic 写 `None`。消息和压缩快照里保留的消息必须原样携带完整字段；持久化的完整 Part 以 `messages.content_json` 为准。回放从消息取原始 Part，不以脱敏投影或中性 `ToolCall` 重新拼装。

按 D4/D29 的“正文只存一处”裁定，`tool_calls` 与事件均为脱敏投影，不另外保存完整 Part。两处的参数省略文件正文（`write_file.content`、`edit_file.old_string`、`edit_file.new_string`）；`provider_state` 移除参数子树等正文，仅保留签名等回放所需的小元数据，事件导出同样处理。签名在旧历史缺少完整 Part 时仍可从事件取得；旧 v1 事件和旧消息缺少 `provider_state` 时读作 `None`。读出投影不回写已有历史行。

M0-T02 只确定 `ReadLedger` 与 `CancelToken` 的类型名，内部状态和方法分别由 T05a、T07 定义。`CheckpointStore` 的五个方法作为当前契约草案，具体实现随撤销任务完成。

M0-T06 增加两个有默认实现的方法，已有存储实现可继续编译。`log_write_stage` 接收待决调用 ID、暂存路径和已同步的文件句柄。默认实现返回成功；持久存储在发布前追加该文件的身份凭据。`log_move_effect` 接收建目录后首次取得的元数据，默认转发给 `log_effect`。持久存储用这些凭据验证撤销对象。旧日志缺少凭据或用户替换了对象时，无法确认归属的条目保留并报告冲突。包装持久存储的调用方应转发这两个方法，以保留恢复能力。

`ToolCtx.workspace_dir` 在构造 `ToolCtx` 时从规范化工作区打开，并在等待用户批准期间保持同一目录句柄。`workspace` 路径仍用于权限清单、摘要和恢复点记录。文件工具先解析调用时存在的符号链接并按真实目标判定敏感性，再从固定工作区目录句柄逐组件 no-follow 打开父目录；父目录组件被替换为符号链接时，操作失败。读取和移动来源通过 no-follow 文件句柄取得内容，移动目标始终写为普通文件，不会把竞态符号链接作为目标内容。

覆盖写先同步同目录临时文件，再从同一父目录句柄复核目标的类型、哈希、长度和修改时间。检测到外部变更时保留原件并返回 `conflict`。最终 `rename` 只替换目录项。跨平台文件系统没有按内容哈希提交的原子操作，外部程序在最后一次复核和 `rename` 之间写入普通文件时仍可能被覆盖。新建通过不覆盖已有项的硬链接发布。

`move_files` 在意图日志中记录源、目标及暂存条目。源项先被移动到同卷暂存目录，经 no-follow 文件句柄复核身份和内容后，通过硬链接发布到空闲目标。若需恢复而原名已被重新占用，保留双方文件、返回暂存位置并记 `partial`。M0 支持同卷且支持硬链接的普通文件；跨卷、Windows 只读源文件保留原件并逐项报告失败。T06 负责消费日志进行持久恢复。

文件系统边界拒绝访问时，工具返回 `ToolErrorCode::PermissionDenied`，与权限服务拒绝使用同一错误码。

## M0-T02 审批记录

2026-12-05，PR [#5](https://github.com/lorek666/Thalion/pull/5) 已合并到 `main`（`5d99ea1`，PR head `be5b22e`）。合并发生在全新复审窗口给出正式结论之前，顺序错误；该窗口的结论为 **需修改**，M0-T02 验收待补。补救 PR [#7](https://github.com/lorek666/Thalion/pull/7) 已独立复审通过，并于 2026-12-05 squash 合并为 `20921b48`。

复审发现的阻塞项是 `crates/thalion-core/src/permission.rs:107` 对路径调用 `to_string_lossy()`。在 Unix 上，不同的非 UTF-8 路径可得到相同字符串，因而在其余输入相同时得到同一批准指纹。原有路径测试仅覆盖有效 UTF-8。补救 PR #7 为 Unix 原始字节和 Windows UTF-16 码元加入带类型标签、长度前缀的编码与回归测试；修复前红测复现相同摘要。PR #7 的三平台及其余六项 CI 检查通过，独立复审通过后已合并。

以下为 PR 实现与原草案的六处差异，供后续复审核对：

1. 权限判定接收 `CallOrigin`、完整 `ToolCall`、schema 指纹和资源清单。
2. `PermissionService` 增加 `record_answer`，答案包括一次性同意、会话范围同意和拒绝。
3. 可选事件字段为 `None` 时省略，不输出 `null`。
4. 流式展示文本字段使用 `text`，任务结束细节和恢复点操作分别用 `TaskEndKind`、`CheckpointOp` 表示。
5. `CheckpointStore` 定义五个恢复点与变更日志方法；`ReadLedger` 和 `CancelToken` 保持不透明类型。
6. `approval_digest` 实现为对规范化 JSON 求 SHA-256，并验证对象键顺序不影响结果。
7. 2026-12-06 经用户确认，`PermissionService::record_answer` 增加 `tool_call_id` 参数，避免并发的同摘要询问互相覆盖答复归属；拒绝仍按任务内摘要跨调用 ID 生效。
