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

规则：只读 → Allow；写、删、执行、联网 → AskUser(Normal)；匹配危险规则 → AskUser(Dangerous)，逐条确认；白名单外或敏感路径 → Deny。

## 事件（events 表 payload，serde tag = "type"）
`session_started` · `user_message` · `assistant_delta` · `assistant_message` · `tool_proposed` · `permission_decided` · `tool_started` · `tool_finished` · `checkpoint_created` · `usage_recorded` · `compacted` · `limit_reached` · `task_finished` · `undo_applied` · `error`

公共字段：`id`（ULID）、`session_id`、`task_id`、`ts`（RFC3339）、`seq`（会话内单调递增）。
