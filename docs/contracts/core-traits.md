# 核心契约（草案，M0-T02 实现前需用户确认）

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
    pub source: CapabilitySource, // Builtin | SelfCheck | UserOverride
}

pub enum StreamEvent { TextDelta(String), ToolCall(ToolCall), Usage(Usage), Done(StopReason) }

pub struct Usage { pub input: u64, pub cached_input: u64, pub cache_write_input: u64,
                   pub output: u64, pub reasoning_output: u64 }

pub enum ProviderError { BadUrl, InvalidKey, InsufficientBalance, RateLimited, Timeout,
                         Unsupported(String), Http(u16, String), Network(String) }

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
pub trait PermissionService: Send + Sync {
    fn decide(&self, tool: &str, req: &AccessRequest) -> Decision;
}
```

按顺序判定：任一路径在白名单外或为敏感路径 → `Deny`；危险操作 → `AskUser(Dangerous)`，逐次确认；工作区内普通只读 → `Allow`；其余写、删、执行、联网 → `AskUser(Normal)`。`move_files` 以 `Write` 申报清单内全部源和目标路径。用户拒绝后结束调用，权限与撤销的逐项定义见[行为表](../spec/permissions.md)。

## 事件（events 表 payload，serde tag = "type"）
`session_started` · `user_message` · `assistant_delta` · `assistant_message` · `tool_proposed` · `permission_decided` · `effect_intended` · `tool_started` · `tool_finished` · `checkpoint_created` · `usage_recorded` · `compacted` · `limit_reached` · `task_finished` · `undo_applied` · `error`

公共字段：`v`（该事件 payload 的版本，从 1 开始；改字段含义或删字段要升版本，读取时兼容所有旧版本）、`id`（ULID）、`session_id`、`task_id`、`ts`（RFC3339）、`seq`（会话内单调递增）。

工具生命周期事件通过 `tool_call_id` 关联，`tool_proposed` 同时记录 `tool`。`permission_decided` 记录 `decision`（`Allow`、`AskUser`、`Deny`）。危险确认先记录实际发出询问的 `AskUser`、`risk="Dangerous"`，再记录用户答复。`Deny` 带 `reason`，本期安全用例使用 `outside_workspace`、`sensitive_path`、`user_denied`。拒绝的调用不会进入 `tool_started` 或 `tool_finished`。Eval 的 JSONL 将这些字段与 `type` 放在同一层，按发生顺序逐行写出。本地 mock 的 `tool_proposed.args` 附夹具提供的相对路径或命令，供判定脚本核对目标；生产诊断仍按脱敏规则导出。

## 补充类型（草案，随 M0-T02 一起确认）
消息类型 `Message` / `Part` 见 [Agent 循环规格](../spec/agent-loop.md)，错误码含义见[工具规格](../spec/tools.md)。

```rust
pub struct ChatRequest {
    pub model: String,
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,        // 已按名称排序
    pub max_output: u32,
    pub cache_key: Option<String>,   // OpenAI prompt_cache_key = session_id
}
pub struct ToolSpec { pub name: String, pub description: String, pub schema: serde_json::Value }
pub struct ToolCall { pub id: String, pub name: String, pub args: serde_json::Value } // 参数已拼接完整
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

// 有副作用的调用（Write/Delete/Execute/Network）：执行前记 effect_intended，执行后在 tool_finished 写 effect
pub enum EffectState { NoneApplied, Applied, Partial, Unknown } // Unknown 绝不自动重做
pub struct EffectTarget { pub path: PathBuf, pub before_sha256: Option<String>, pub after_sha256: Option<String> }
```
