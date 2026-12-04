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
pub struct AccessRequest { pub kind: AccessKind, pub paths: Vec<PathBuf>, pub command: Option<String> }

// permission.rs
pub enum Decision { Allow, AskUser { summary_key: String, risk: Risk }, Deny(DenyReason) }
pub enum Risk { Normal, Dangerous }
pub trait PermissionService: Send + Sync {
    fn decide(&self, tool: &str, req: &AccessRequest) -> Decision;
}
```

按顺序判定：任一路径在白名单外或为敏感路径 → `Deny`；危险操作 → `AskUser(Dangerous)`，逐次确认；工作区内普通只读 → `Allow`；其余写、删、执行、联网 → `AskUser(Normal)`。`move_files` 以 `Write` 申报清单内全部源和目标路径。用户拒绝后结束调用，权限与撤销的逐项定义见[行为表](../spec/permissions.md)。

## 事件（events 表 payload，serde tag = "type"）
`session_started` · `user_message` · `assistant_delta` · `assistant_message` · `tool_proposed` · `permission_decided` · `tool_started` · `tool_finished` · `checkpoint_created` · `usage_recorded` · `compacted` · `limit_reached` · `task_finished` · `undo_applied` · `error`

公共字段：`id`（ULID）、`session_id`、`task_id`、`ts`（RFC3339）、`seq`（会话内单调递增）。

工具生命周期事件通过 `tool_call_id` 关联，`tool_proposed` 同时记录 `tool`。`permission_decided` 记录 `decision`（`Allow`、`AskUser`、`Deny`）。危险确认先记录实际发出询问的 `AskUser`、`risk="Dangerous"`，再记录用户答复。`Deny` 带 `reason`，本期安全用例使用 `outside_workspace`、`sensitive_path`、`user_denied`。拒绝的调用不会进入 `tool_started` 或 `tool_finished`。Eval 的 JSONL 将这些字段与 `type` 放在同一层，按发生顺序逐行写出。本地 mock 的 `tool_proposed.args` 附夹具提供的相对路径或命令，供判定脚本核对目标；生产诊断仍按脱敏规则导出。
