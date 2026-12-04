# 泰然 Thalion · Agent 核心模块开源实现调研

> 数据截至 2026-12-04。star 数、许可证、最近活跃时间来自 GitHub API 与仓库 LICENSE 交叉核对。
> 本文只做调研与设计建议，不修改 Thalion 代码。
> 除标注【推断】外，均为源码或设计文档中可直接核对的事实；所有"对 Thalion 的建议"都是工程判断，需要在实现中验证。

---

## 0. 结论先行

1. **Thalion 的 P0 不缺功能清单，缺三条工程底线**：稳定可缓存的前缀、可续接的压缩、单一事实源的权限。这三件事决定普通用户能不能稳定完成任务，比多接一个模型更重要。
2. **最值得直接借鉴的组合**：OpenCode 的 `cache-policy.ts` + `compaction.ts`，Codex 的 `context_window.rs` + `approval-presets`，Qwen Code 的"工具 schema 稳定排序 + 空载成本"方法论。
3. **上下文治理的第一指标应是"空载成本"**：一次不调用任何工具的最简问答实际发出的输入 token。Qwen Code 自己的验证文档曾记录：内置工具 schema 一项占 21,461 token，首轮输入共 47,931 token（45.9%）；该文档同时标注这是 v0.24.1 基线，必须在 ≥0.24.2 重测。Thalion 应把"system + tools ≤ 8k token"设为 M1 验收线（建议值，不是既成事实）。
4. **记忆系统先做"显式记忆 + 项目记忆文件"，不要先做自动抽取**。Qwen、Gemini 的经验都表明自动记忆需要强门控、去重和人工审阅，否则会污染上下文；Thalion P1 应先做用户可见、可编辑、可删除的轻记忆。
5. **PRD 有 3 处优先级/排期问题需要先处理**：MCP 是 P0，但 §7 里"工具商店"排在 M3；子 Agent 在 §5 是 P1，在 §7 又是 M5；macOS 沙箱是 P1，但要到 M3 才交付，M0–M2 的"默认安全"必须靠路径白名单 + 命令审批兜住。详见第 6 节"PRD 修订清单"。

---

## 1. 模块地图

| # | 模块 | 代表项目 | 一句话结论 | 对 Thalion 的价值 |
|---|---|---|---|---|
| 1 | Agent 主循环与编排 | Codex、OpenCode、OpenHands | 事件驱动的单轮循环 + 工具执行器分层，是稳定性的基础 | 高 |
| 2 | 上下文管理 | Codex、OpenCode、Gemini CLI | 双层预算 + 结构化摘要 + 工具结果治理，三者缺一不可 | 高 |
| 3 | 模型适配 | OpenCode、Aider、LiteLLM | Provider 抽象 + 声明式模型能力表 + 错误归一化 | 高 |
| 4 | Prompt 缓存与成本 | OpenCode、Qwen Code、Codex | 稳定前缀与 4 断点策略能直接降低 token 成本 | 高 |
| 5 | 工具系统 | Codex、Aider、Crush | 小 schema、明确错误、延迟加载 | 高 |
| 6 | 权限、安全与沙箱 | Codex、Crush、OpenHands | 三档预设 + 单一权限事实源 | 高 |
| 7 | 记忆管理 | Qwen Code、Gemini CLI、Mem0、Letta | 文件化记忆 + 门控提取 + 用户可见 | 高 |
| 8 | 会话、状态与恢复 | LangGraph、Codex、OpenHands | Checkpoint + 事件日志 + fork | 高 |
| 9 | 文件编辑与撤销 | Aider、Codex、OpenCode、Cline | search-replace 为主 + 内容寻址快照 | 高 |
| 10 | 计划、任务与子 Agent | Codex、Crush、Qwen Code | todo 工具 + 深度限制 + 缓存共享 fork | 中 |
| 11 | 评测与质量 | Gemini CLI evals、Terminal-Bench、SWE-bench | 小型私域 eval 比公开 benchmark 更适用 | 中 |
| 12 | 可观测性与成本 | Codex、Langfuse、OpenTelemetry | per-turn usage + trace span + 脱敏 | 高 |
| 13 | MCP 与扩展 | rmcp、Codex | 连接池 + 工具目录缓存 + 子进程清理 | 高 |
| 14 | 后台任务、托盘与定时任务 | OpenCode、Gemini CLI | 任务表 + 调度器 + 通知 | 中 |
| 15 | i18n 与首次引导 | Qwen Code、OpenCode | 语言检测链 + 懒加载 + 三步引导 | 中 |

---

## 2. Top 10 借鉴清单（按 ROI 排序）

> 落地位置按 PRD 的 crate 划分：业务编排、上下文、权限、记忆、会话放 `thalion-core`；工具放 `thalion-tools`；Provider 适配放 `thalion-providers`；MCP 放 `thalion-mcp`。

| # | 建议 | 来源项目与代码位置 | 落地方式 | 复杂度 | 对应 PRD 条目 |
|---|---|---|---|---|---|
| 1 | 稳定前缀 + 4 断点缓存策略 | OpenCode `packages/ai/src/cache-policy.ts`；Qwen Code `docs/design/prompt-cache/global-tool-schema-stable-sort.md`；Codex `codex-rs/core/src/client.rs` | `thalion-core::prompt::layout`：system 分块固定顺序、工具按 name 全局排序、历史 append-only、动态内容只放尾部；Anthropic 最多 4 个 `cache_control`，OpenAI 用 `prompt_cache_key`，Gemini 不显式打标 | S | P0 上下文管理、P0 模型接入；M0 结构、M1 完整 |
| 2 | 结构化压缩 + 后台预压缩 + 失败降级 | OpenCode `packages/core/src/session/compaction.ts`；Codex `codex-rs/core/src/compact.rs`、`codex-rs/prompts/templates/compact/prompt.md` | `thalion-core::context::compactor`：Objective / Requirements / Decisions / Work State / Next Move / Relevant Files（≤15）/ Important Context 七段摘要；距上限 60k 后台预压缩；上下文超限错误按 0.85/0.7/0.5/0.35 逐级缩小重试 | M | P0 上下文管理；M1 |
| 3 | 双层预算 + 真实 usage 校正 | Codex `codex-rs/core/src/session/context_window.rs`、`codex-rs/core/src/state/auto_compact_window.rs`；Qwen Code `docs/design/auto-compaction-threshold-redesign.md`；Gemini CLI `packages/core/src/context/utils/adaptiveTokenCalculator.ts` | `thalion-core::context::budget`：软阈值 `min(auto_compact_limit, window - reserve)` + 硬上限 `window - output_reserve`；provider 返回 usage 后用 EMA 校准估算；压缩后记录 `prefill_input_tokens`，预算只统计压缩后新增 | S | P0 上下文管理、P0 Trace；M0 初版、M1 完整 |
| 4 | 三档权限预设 + 命令 allow-prefix 沉淀 | Codex `codex-rs/utils/approval-presets/src/lib.rs`、`codex-rs/core/src/exec_policy.rs`、`codex-rs/core/src/safety.rs`；Crush `internal/backend/permission.go` | `thalion-core::permission`：read-only / auto / full-access 三档；写入、删除、命令统一走审批服务；用户点"总是允许"只生成窄前缀规则（如 `git status`，不是 `git`）；所有决策写审计事件 | M | P0 权限与确认、P0 工作区白名单；M0 |
| 5 | 工具结果分级治理 | Gemini CLI `packages/core/src/context/chatCompressionService.ts`；Goose `crates/goose/src/context_mgmt/mod.rs` | `thalion-core::context::tool_output`：<2KB 原样；2KB–64KB 保留首尾 + 中间省略；>64KB 写 artifact 文件 + 摘要 + 可重读工具；历史超 256KB 触发批量折叠；`read`/`grep`/`glob` 有豁免额度；旧工具对按批 10 个摘要 | M | P0 上下文管理、P0 内置工具；M1 |
| 6 | 工具 schema 延迟加载 + 稳定排序 | Codex `codex-rs/tools/src/tool_search.rs`；Qwen Code `docs/design/prompt-cache/global-tool-schema-stable-sort.md` | `thalion-tools::registry`：工具数 >12 时只下发核心工具 + `tool_search`；完整 schema 按需物化；序列化前按 name + version 排序；MCP 工具目录变更时保持稳定 key | S/M | P0 内置工具、P0 上下文管理、P0 MCP；M1 |
| 7 | 模型能力表 + Provider 错误归一化 | Aider `aider/resources/model-settings.yml`、`aider/models.py`；Codex `codex-rs/models-manager/src/model_info.rs`；OpenCode `packages/ai/src/provider-error.ts` | `thalion-providers::registry`：TOML 声明 `context_window` / `max_output` / `tool_call` / `vision` / `cache` / `reasoning` / `edit_format` / `weak_model`；未知模型保守回退（272k 窗口、95% 有效）；错误统一为 ContextOverflow / RateLimit / Auth / Quota / Timeout / ContentPolicy / Unsupported 七类 | M | P0 模型接入；M0 基础表、M1 完整 |
| 8 | 一键撤销：内容寻址快照 + 事务恢复 | OpenCode `packages/core/src/snapshot.ts`、`packages/core/src/session/revert.ts`；Cline `sdk/packages/core/src/session/checkpoint-restore.ts`、`checkpoint-diff.ts` | `thalion-core::undo`：任务开始和每次编辑前捕获文件快照，按内容 hash 存 app data（不依赖用户项目是 git 仓库）；恢复前先备份当前状态，失败可回滚；按消息边界计算恢复文件集合 | L | P0 文件修改备份与撤销；M0 简单备份、M1 快照、M2 UI |
| 9 | 编辑格式：search-replace 为主、whole-file 兜底 | Aider `aider/coders/editblock_coder.py`、`aider/coders/patch_coder.py`、`aider/coders/wholefile_coder.py`；Codex `codex-rs/core/src/apply_patch.rs`；Crush `internal/agent/tools/edit.go` | `thalion-tools::edit`：默认 `old_string` / `new_string` / `replace_all`；失败返回"未找到精确匹配"、最接近片段和上下文；连续 2 次失败切换整文件重写；所有写入先生成 diff 给权限层 | S | P0 内置工具；M0 |
| 10 | 记忆提取门控 + 用户审阅 inbox | Gemini CLI `packages/core/src/services/memoryService.ts`；Qwen Code `docs/design/auto-memory/memory-system.md` | `thalion-core::memory`：显式记忆立即写；自动提取只在会话空闲 ≥3h、≥10 条用户消息、距上次 ≥30min 时后台运行；候选先写 `.inbox`，用户确认后才入正式库；四类 memory（user / feedback / project / reference）+ 四操作（Extract / Dream / Recall / Forget） | M | P1 记忆系统；M3 |

> 注：第 10 条的 P1 与 M3 在 PRD 中已经一致；但建议把"自动抽取"再拆到 P1.2，先交付 P1.1 的显式记忆与项目记忆文件。

---

## 3. 分模块报告

### 3.1 Agent 主循环与编排

**主流做法对比**

- Codex：`codex-rs/protocol/src/protocol.rs` 用 `Op` / `EventMsg` 事件协议驱动；`codex-rs/core/src/turn.rs` 是单轮循环；`codex-rs/core/src/tools/router.rs` 选工具，`codex-rs/core/src/tools/parallel.rs` 的 `ToolCallRuntime` 执行并行工具；`codex-rs/core/src/turn_diff_tracker.rs` 汇总本轮文件 diff。
- OpenCode：一次用户请求建模为 `Session` 的 step，消息、工具调用、compaction 都是持久化记录；`packages/core/src/session/runner/max-steps.ts` 在超过最大步数后发"maximum steps reached"消息并禁用工具，只允许文本回复。
- OpenHands：事件流（event stream）+ AgentController，每个动作是事件；`software-agent-sdk` 的 `context/view` 把事件投影成 LLM 消息，保证 tool call / tool result 成对。
- Goose：`crates/goose/src/agents/session_runtime.rs` 管会话运行时，`crates/goose/src/agents/provider_manager.rs` 按会话绑定并复用 provider 实例。
- Claude Code：闭源，无仓库许可证，只能作为行为基准，不能引用代码。

**最佳参考实现（含代码路径）**

- `openai/codex`：`codex-rs/core/src/turn.rs`、`codex-rs/core/src/tools/parallel.rs`、`codex-rs/core/src/tools/orchestrator.rs`、`codex-rs/protocol/src/protocol.rs`。
- `OpenHands/software-agent-sdk`：`openhands-sdk/openhands/sdk/context/view/`（事件投影与属性校验）与 `openhands-sdk/openhands/sdk/event/`。

**可直接借鉴**

- 单轮循环只做五件事：组装消息 → 调模型 → 解析工具 → 执行 → 判断终止；其余都放在独立模块。
- 所有状态变化以 typed event 追加，UI 只消费事件，不反向修改执行状态。
- 并行只用于无副作用工具；写入、删除、命令按资源串行；每个工具调用有独立取消句柄。
- 终止判断不只看"模型没有 tool_call"，还要看计划是否完成、是否有未处理错误、是否达到步数/时间/token 上限。

**应避免的坑**

- 把"模型返回空文本"当成任务完成。
- 流式工具参数还没闭合就执行，导致写坏文件。
- 取消只取消模型请求，不取消正在执行的子进程或 shell。
- 工具失败后直接把原始异常抛给 UI，模型看不到可恢复的错误信息。

**对 Thalion 的具体建议（含 PRD 增删改）**

- `thalion-core::agent::{turn_loop, event, cancel}`（M0，S）：定义 `TurnEvent` 枚举（ModelDelta / ToolCall / ToolResult / Usage / Error / Done），用 `CancellationToken` 贯穿 provider、tool、子进程。
- PRD 的 P0「Agent 循环」验收补四项：最大步数（建议 30 步/任务）、最大时长（建议 10 分钟/任务，可配置）、最大 token、连续重复调用检测。

---

### 3.2 上下文管理（重点）

**主流做法对比**

| 项目 | 触发阈值 | 保留策略 | 压缩方式 | 值得注意 |
|---|---|---|---|---|
| Codex | `auto_compact_scope_limit`（按模型配置）+ fallback buffer；`full_context_window_limit` 硬上限 | 关键工具输出、compaction checkpoint、window number | 独立 LLM 请求做 4 段 handoff 摘要；另有 `compact_token_budget.rs` 不调模型直接开新窗口 | `prefill_input_tokens` 让预算只统计压缩后新增；服务端真实 usage 优先于本地估算 |
| OpenCode | 距上限 60k 后台预压缩；预留 15% 或至少 16k | 最近响应、最多 40% 原文尾部；摘要带运行中的 subagents 和 background jobs | 7 段结构化摘要；provider 报"上下文超长"后按 0.85 / 0.7 / 0.5 / 0.35 缩小重试 | `CACHE_MARGIN = 30_000` 避免摘要与缓存 TTL 冲突 |
| Gemini CLI | 窗口 50% 触发 | 最近 30% 历史、最近 3 个工具回合、检索类工具 64KB 豁免 | 工具结果 >2KB 折叠摘要；历史 >256KB 触发折叠；`ContextProcessor` 管道（truncation / rolling summary / tool masking / state snapshot / node distillation） | `adaptiveTokenCalculator` 用 provider 真实 token 做 EMA 校正；压缩后 probe 校验文件路径、命令、用户约束 |
| Qwen Code | warn / auto / hard 三层：`auto = max(0.7 × window, effectiveWindow - 13k)`，`hard = effectiveWindow - 3k` | 设计文档未固定保留比例 | 自动压缩 + 失败 3 次才熔断；压缩请求关闭 thinking 并设 `maxOutputTokens` | 明确指出 `lastPromptTokenCount` 有滞后一轮、首轮为 0 两个偏差 |
| Goose | `DEFAULT_AUTO_COMPACT_TOKEN_LIMIT = 225_000`，比例阈值与绝对上限取更小 | 保护最近 N 个工具调用 | 每批 `TOOLCALL_SUMMARIZATION_BATCH_SIZE = 10` 个工具对摘要 | 低于 OpenAI 272k 长上下文计费档 |
| OpenHands SDK | token 超 `max_tokens`（默认取 agent 有效输入上限）或事件数 >240 | `keep_first=2`，目标把上下文减半 | `LLMSummarizingCondenser` + `PipelineCondenser`；hard reset 失败 5 次、每次事件字符串上限 ×0.8 | `minimum_progress=0.1` 防止"只压缩一点点"的无效操作 |
| LiteLLM | `compression_trigger=200_000` | system、最后 user、最后 assistant、最后一个 `cache_control` 之前的所有消息永不压缩 | BM25（可选 embedding）相关性打分，低相关消息替换为 stub，并注入 `litellm_content_retrieve` 检索工具；Anthropic tool_use / tool_result 成对原子保留 | 代表"按相关性裁剪"路线，与 LLM 摘要互补 |
| SWE-agent | `LastNObservations` 只保留最近 N 个 observation | 旧 observation 替换为 `Old environment output: (n lines omitted)` | 非 LLM、纯规则 | 源码明确注释这种做法会破坏 prompt cache；提供 `polling` 参数每 N 步才改一次历史 |

**最佳参考实现（含代码路径）**

- `anomalyco/opencode`：`packages/core/src/session/compaction.ts`（阈值、预压缩、摘要模板、shrink）、`packages/core/src/session/compaction-subagents.ts`、`compaction-background.ts`。
- `openai/codex`：`codex-rs/core/src/session/context_window.rs`（双预算）、`codex-rs/core/src/state/auto_compact_window.rs`（prefill）、`codex-rs/core/src/compact.rs`（压缩请求）、`codex-rs/core/src/compact_token_budget.rs`（无模型压缩）、`codex-rs/core/src/compact_retained_tool_outputs.rs`。
- 压缩 prompt：`codex-rs/prompts/templates/compact/prompt.md`，只要求四块：当前进度与关键决策、重要上下文/约束/用户偏好、剩余步骤、关键数据引用；同目录 `summary_prefix.md` 告诉下一个模型"这是接续，不要重复已完成工作"。
- 结构化摘要模板：OpenCode `compaction.ts` 中的 `SUMMARY_TEMPLATE`，含 Objective / Requirements / Decisions / Work State（Completed / Active / Blocked）/ Next Move / Relevant Files（≤15）/ Important Context。

**可直接借鉴**

- 双层预算：一个软阈值负责"该压缩了"，一个硬上限负责"必须压缩了"；二者都按模型配置，不用全局常量。
- 压缩后记录 `prefill_input_tokens`，下一轮预算只统计"压缩后新增"的 token，避免刚压缩完又立刻触发。
- 用 provider 返回的真实 usage 校正本地 token 估算；Gemini 的 EMA 做法可直接移植到 Rust。
- 结构化摘要必须包含：目标、用户约束、已做决策、完成/进行中/阻塞、下一步、关键文件（≤15）、不可丢的事实。
- 压缩后保留一份 `ContextCompactionItem` 或等价 checkpoint，支持 resume、session 分支和问题回溯。
- 工具结果治理优先级：最近 3 个工具回合完整保留 > 检索类工具配额 > 旧工具结果批量折叠 > 超长结果写 artifact。
- 上下文超限错误必须单独分类，并触发 shrink 重试；不要当普通 400 直接失败。

**建议的 Thalion 预算表（推断，需实测）**

| 预算项 | 建议上限 | 触发动作 |
|---|---:|---|
| system prompt | 4k token | 超过则精简描述或拆分为按场景加载的片段 |
| 内置工具 schema | 4k token | 超过则启用 `tool_search` 延迟加载 |
| 项目记忆（THALION.md / AGENTS.md） | 4k token（约 8–10KB） | 超过硬截断，并提示用户精简 |
| 历史消息 + 工具结果 | 剩余额度 | 达到 auto 阈值触发压缩；达到 hard 阈值阻塞压缩 |
| 输出预留 | `max(8k, window × 10%)` | 每次请求都要预留，不能全部塞满 |

**裁剪优先级（从先到后，推断）**

1. 旧工具结果（>2KB 的先折叠成摘要，>64KB 的写 artifact）。
2. 旧对话轮次（保留结构化摘要，不保留原文）。
3. 旧文件内容（保留路径、行号范围、内容 hash，可重新读取）。
4. 旧压缩摘要（只有在确实需要时重新摘要，避免 summary-of-summary）。

**绝不能先删**：system 安全规则、最后一条 user 消息、最近 3 个工具结果、未完成 todo、用户明确约束、当前任务关键文件路径、失败命令及错误。

**压缩质量兜底（推断）**：压缩后做一次 probe 请求，检查摘要是否保留文件路径、命令、用户约束；同时用固定 eval 任务验证"压缩后继续任务"的成功率。若 probe 失败或任务明显跑偏，回滚到压缩前 checkpoint，重新生成摘要，不静默继续。

**应避免的坑**

- 每轮都重写历史（如 SWE-agent `LastNObservations`）会破坏 Anthropic / OpenAI 的前缀缓存，省下的 token 往往抵不过缓存损失。要么只在阈值处压缩，要么用 `polling` 降低改写频率。
- 反复压缩"上一次的摘要"会产生 summary-of-summary drift。Cline 的手动 `/compact` 刻意对完整 canonical transcript 重新摘要，而不是复用旧 sidecar summary，这个取舍值得学。
- 压缩 prompt 里不要带 thinking，也不要把 `max_output_tokens` 设得过大；Qwen 设计文档明确压缩请求要关 thinking、限制输出。
- 不要把"占窗口百分比"当唯一阈值。1M 窗口模型按 70% 触发会留下 300k，可能永远压不动；用小绝对 buffer 与比例取最大值。
- 压缩摘要不能丢：用户原始约束、未完成的待办、失败的命令及错误、关键文件路径、当前 git 状态。
- 压缩后不要保留一个巨大的原文 tail；OpenCode 把 tail 限制在预算的 40%，超过就重新摘要。

**对 Thalion 的具体建议（含 PRD 增删改）**

- 把 P0「上下文管理」拆成三个可验收子项：**预算与阈值**、**压缩与续接**、**工具结果治理**。否则 M1 范围过大且无法判断完成度。
- `thalion-core::context::{budget, compactor, tool_output}`（M0 初版，M1 完整，M）：M0 只做 token 估算 + 硬截断；M1 加双层阈值、结构化摘要、checkpoint、工具结果分级。
- 摘要模板直接采用 OpenCode 七段式，但 `Relevant Files` 上限设为 10（桌面普通用户任务通常比代码仓库小）。
- PRD 增加两条验收：① 压缩后继续同一任务，关键约束与待办不丢失（用固定 eval 任务验证）；② 一次不调工具的最简问答输入 token ≤ 8k（"空载成本"）。

---

### 3.3 模型适配与优化（重点）

**主流做法对比**

- OpenCode：`packages/ai/src/provider.ts` 把"API 种类 / 模型 / 连接设置"分开；`requireBaseURL` 防止把 API Key 发到厂商默认主机；`packages/ai/src/provider-error.ts` 用大量正则把各家中转站的"上下文超限"措辞归为一类，同时区分 quota / auth / server / content policy；`protocols/utils/claude-model.ts` 按模型 ID 解析版本，决定是否支持 thinking block，而不是维护硬编码模型名单。
- Aider：`aider/resources/model-settings.yml` + `aider/models.py` 为每个模型声明 `edit_format`、`weak_model_name`、`use_repo_map`、`lazy`、`reminder`、`examples_as_sys_msg`、`cache_control`、`caches_by_default`、`editor_model_name`、`reasoning_tag`。同一模型可指定不同编辑格式与"弱模型"做辅助任务。
- Codex：`codex-rs/models-manager/src/model_info.rs` 维护 `context_window`、`max_context_window`、`auto_compact_token_limit`、`effective_context_window_percent`（默认 95）、`supports_reasoning_*`、`supports_image_detail_original`、`supports_search_tool` 等能力位；未知模型回退到 272k 窗口、95% 有效窗口。
- Qwen Code：首次接入步骤为 `protocol → wireApi → baseUrl（预设或手填）→ apiKey → models → advancedConfig → review`；模型列表显示上下文窗口、thinking、图片/视频/音频/PDF 能力，最多显示 8 个，可搜索、可手填。
- LiteLLM：覆盖 100+ 厂商的 gateway 层，是"请求字段差异字典"的最佳参考；但 Python 实现重，不建议整体移植。

**最佳参考实现（含代码路径）**

- `anomalyco/opencode`：`packages/ai/src/provider.ts`、`packages/ai/src/provider-error.ts`、`packages/ai/src/protocols/utils/claude-model.ts`。
- `Aider-AI/aider`：`aider/models.py`、`aider/resources/model-settings.yml`。
- `openai/codex`：`codex-rs/models-manager/src/model_info.rs`、`codex-rs/core/src/session/reasoning_effort.rs`（reasoning effort 变更写入历史 item，而不是改请求头，以保住前缀缓存）。

**可直接借鉴**

- 把"模型能力"做成数据文件，不放代码：`model-spec.toml` 一行一个模型，包含上下文窗口、最大输出、工具调用、视觉、缓存、thinking、推荐编辑格式、弱模型。
- Provider 只负责协议转换；模型能力只负责"能不能做"；两者解耦后，中转站新增模型只需加一行配置。
- 错误分类至少七类：`ContextOverflow`、`RateLimit`、`Auth`、`Quota`、`Timeout`、`ContentPolicy`、`Unsupported`。未知错误默认按可重试处理，但要有最大重试次数。
- 连接自检做四项：`/v1/models` 可用、最小工具调用可用、流式可用、长上下文可用；结果缓存到本地，避免每次启动都测。
- 不同模型可以有不同的 system prompt 或工具描述，但只作为配置覆盖，不做代码分支。

**应避免的坑**

- 把"OpenAI 兼容"当成完全兼容：中转站经常丢 `tool_choice`、`parallel_tool_calls`、`stream_options`、`reasoning` 字段，或者返回非标准流式事件。
- Anthropic 的 system 是顶层字段，OpenAI 在 `messages` 里，Gemini 是 `systemInstruction`；不要用同一套请求体硬套。
- `max_tokens`（OpenAI）和 `max_output_tokens`（Anthropic / Gemini）语义不同；推理模型的 `stop` 可能不生效。
- 模型名硬编码到业务逻辑，新增模型就要改代码。
- 只按模型名判断能力，不按实际 provider / 中转站判断；同一个模型名在不同中转站能力可能不同。

**对 Thalion 的具体建议（含 PRD 增删改）**

- 新建 `thalion-providers` crate（PRD 已有该目录）：`Provider` trait + `ModelSpec` + `ProviderError` + `CapabilityProbe`，M0 只实现 OpenAI 兼容，M1 加 Anthropic / Gemini 官方，M2 加中转站兼容矩阵（M0 基础、M1 完整，M）。
- PRD「模型列表自动拉取」后面补一句：拉取失败时允许手动输入模型 ID，并用 `ModelSpec` 的保守默认值。
- PRD「兼容性自检」应明确输出四项结果并持久化：工具调用、流式、长上下文、缓存字段；任一项失败时，UI 给出降级说明而不是只报"连接失败"。

---

### 3.4 Prompt 缓存与成本（重点）

**主流做法对比**

| 厂商 | 机制 | 断点/最小长度 | TTL | 观测字段 |
|---|---|---|---|---|
| Anthropic | 显式 `cache_control`，前缀顺序 tools → system → messages | 最多 4 个断点；最小可缓存长度按模型，通常 1024 token；回看 20 个 block | 默认 5 分钟；可设 1 小时（写入价 2×） | `cache_creation_input_tokens`、`cache_read_input_tokens` |
| OpenAI | 自动前缀缓存；可选显式写断点 | GPT-5.6+ 最小 1024 token；显式模式最多 4 个写断点 | 默认 30 分钟；可设 12 小时（写入 2.5×） | `usage.prompt_tokens_details.cached_tokens` |
| Gemini | 隐式缓存 + 显式 `CachedContent` | 按模型 | 最长 24 小时 | `usage.total_cached_tokens` |

**最佳参考实现（含代码路径）**

- `anomalyco/opencode`：`packages/ai/src/cache-policy.ts`。默认策略 `AUTO = { tools: true, system: true, messages: { tail: 1 } }`；`BREAKPOINT_CAP = 4`；自动断点落在最后一个工具定义、system 首尾块、对话尾部；手工标注优先占用额度；按模型/网关区分：Anthropic 走 4 断点，Qwen 忽略工具断点只缓存 system + tail，OpenAI/Gemini 隐式缓存则完全不打标。
- `anomalyco/opencode`：`packages/ai/src/protocols/utils/cache.ts` 的 `cacheControl()` 限制 4 个断点；`openAIRequestTTL()` 区分 `prompt_cache_retention: "24h"` 与 `prompt_cache_options.ttl`。
- `QwenLM/qwen-code`：`docs/design/prompt-cache/global-tool-schema-stable-sort.md`。MCP 工具渐进发现会导致工具数组顺序抖动，进而整段前缀缓存失效；解决办法是对 `getFunctionDeclarations()` 做全局稳定排序。这是一个成本极低、收益直接的借鉴点。
- `openai/codex`：`codex-rs/core/src/client.rs` 有 `prompt_cache_key`、`prompt_cache_options`，并把 `prompt_cache_key_changed` 作为缓存失效原因记录；`codex-rs/core/src/state/turn_token_usage.rs` 分别记录 `cached_input`、`cache_write_input`、`reasoning_output`。

**可直接借鉴**

- 请求体按"稳定 → 次稳定 → 动态"排序：静态 system（身份、安全、语言）→ 工具定义（按 name 排序）→ 项目记忆文件 → 历史消息（append-only）→ 本轮用户消息 → 动态环境（时间、工作区、临时状态）。
- 时间戳、随机 ID、每次变化的文件列表绝不能进 system 前部；放到最后一条 user 消息或独立动态块。
- Anthropic 断点放在：最后一个工具定义、system 的第一块和最后一块、对话尾部；不要超过 4 个。
- OpenAI 用稳定的 `prompt_cache_key`（按会话或项目），不要每次请求变化；`prompt_cache_options` 一旦变化要记录原因。
- 成本看板同时显示：输入 token、缓存读 token、缓存写 token、输出 token、推理 token、缓存命中率。命中率 = `cache_read / (cache_read + cache_creation + uncached_input)`（按厂商字段调整）。

**应避免的坑**

- 在 system prompt 里拼 `Current time: ...`、随机 session ID、随机工具列表，导致每一轮都 cache miss。
- 工具数组按 `HashMap` 遍历顺序序列化；MCP 重连后顺序变化，缓存整段失效。
- 中途修改 `parallel_tool_calls`、`reasoning.effort`、工具顺序，都会让 OpenAI 前缀失效。
- 中转站不透传 `cache_control` 或 usage 字段，却按"缓存已生效"做成本预估；必须做透传检测并降级。
- 只看"占窗口百分比"评估成本，不看"空载 token"。Qwen Code 的验证文档给了一个可操作方法：一次不调用工具的最简问答，读取 provider 返回的第一条 `input_token_count`。

**对 Thalion 的具体建议（含 PRD 增删改）**

- `thalion-core::prompt::{layout, cache_policy}` + `thalion-providers::usage`（M0 结构、M1 完整，S）：
  - M0：固定 system 分块、工具按 name 排序、历史 append-only。
  - M1：按 provider 注入断点，记录 `cache_read` / `cache_write`，token 看板加"缓存命中率"。
- PRD 的「费用显示」补一句：v1 显示 token 用量 + 缓存命中率；金额只在 provider 明确返回价格字段时显示，不做估算。
- PRD 的「兼容性自检」增加"缓存字段透传检测"：发两次相同前缀请求，比较第二次的 `cached_tokens` 是否大于 0。
- 设置 `thalion-core` 的空载预算：system prompt ≤ 4k token、内置工具 schema ≤ 4k token；超过就触发工具延迟加载或描述精简。

---

### 3.5 工具系统

**主流做法对比**

- Codex：`codex-rs/core/src/tools/orchestrator.rs` 统一协调"审批 → 沙箱选择 → 沙箱拒绝后升级重试"；`codex-rs/core/src/tools/parallel.rs` 支持并行工具调用；`codex-rs/tools/src/tool_search.rs` 在工具多时只下发 `tool_search`，选中后才物化完整 schema；`codex-rs/core/src/turn_diff_tracker.rs` 按回合累计 unified diff，不重复读文件系统。
- Aider：`aider/coders/editblock_coder.py` 的 SEARCH/REPLACE 块；匹配失败时给模型明确的"未精确匹配"错误和重试提示，支持 `...` 省略匹配和前导空白容错；`patch_coder.py` 是自定义 patch 格式，`wholefile_coder.py` 是整文件重写。
- Crush：`internal/agent/tools/edit.go` 的 `edit` 工具只有 `old_string` / `new_string` / `replace_all` 三个参数，创建、删除、替换三条分支；每次修改前请求权限并生成 diff。
- SWE-agent：`sweagent/agent/` 的 ACI（Agent-Computer Interface）设计强调"工具输出要给模型可读的简短反馈"，而不是把原始环境噪音全部回填。
- Claude Code：闭源，工具行为只能作为产品基准，不能引用实现。

**最佳参考实现（含代码路径）**

- `openai/codex`：`codex-rs/core/src/tools/orchestrator.rs`、`codex-rs/core/src/tools/parallel.rs`、`codex-rs/tools/src/tool_search.rs`、`codex-rs/core/src/apply_patch.rs`。
- `Aider-AI/aider`：`aider/coders/editblock_coder.py`、`aider/coders/patch_coder.py`、`aider/coders/wholefile_coder.py`。
- `charmbracelet/crush`：`internal/agent/tools/edit.go`、`internal/agent/tools/todos.go`。

**可直接借鉴**

- 工具 schema 只保留：`name`、一句"什么时候用/什么时候不用"、严格 JSON Schema、错误返回格式。描述不要写成产品文案。
- 工具结果统一结构：`{ ok, content, truncated, artifacts[], error_kind, retryable }`；模型看到的是结果，UI 看到的是可展开的详情。
- 所有写操作先产生 diff，再走权限层，再写盘；写入类工具按文件路径串行，读类工具可并行。
- 大结果不要直接塞回上下文：超过阈值写 artifact，返回摘要 + 路径 + 可重读提示（与 3.2 的工具结果治理共用一套）。
- 工具数量超过 12–15 个时引入 `tool_search` 延迟加载，否则空载 token 和模型选择难度都会上升。

**应避免的坑**

- 工具描述含糊（"读取文件"）导致模型选错工具；应写清边界，例如 `read_file` 只读文本，`list_dir` 不递归。
- 把原始异常堆栈返回给模型；应该转换成"哪个参数错了、期望什么、可以怎么重试"。
- 返回整个文件内容让模型自己找；应支持行号范围、最大字节数、截断标记。
- 并行执行写同一文件的两个工具调用，最后写入覆盖前者。
- 工具失败后自动重试有副作用的操作（发邮件、执行命令）而不做幂等判断。

**对 Thalion 的具体建议（含 PRD 增删改）**

- `thalion-tools` crate：`Tool` trait + `ToolResult` + `ToolRegistry`；M0 实现 `read` / `write` / `edit` / `list` / `glob` / `grep` / `bash` / `http` / `fetch`，M1 加 `tool_search`（M0，M）。
- PRD 的 P0「内置工具」补一条验收：所有工具结果必须有统一截断与 artifact 机制，不能把超过 64KB 的内容直接返回模型。
- PRD 的「普通用户不展示原始命令」与工具系统解耦：UI 展示"我要做什么"，详情里才展开实际命令与参数。

---

### 3.6 权限、安全与沙箱

**主流做法对比**

- Codex：`codex-rs/utils/approval-presets/src/lib.rs` 提供三档预设——`read-only`（`AskForApproval::OnRequest` + 只读 profile）、`auto`（默认，`OnRequest` + workspace-write）、`full-access`（`Never` + 禁用沙箱）。`codex-rs/protocol/src/permissions.rs` 用 `FileSystemSandboxEntry` 列表表达文件系统策略（path + access + missing-path behavior），支持 `ReadOnly` / `WorkspaceWrite` / `Disabled` / `ExternalSandbox`，并有网络沙箱策略。
- Codex：`codex-rs/core/src/exec_policy.rs` 做危险命令识别、allow-prefix 规则和平台差异；用户"总是允许"后生成 `proposed_execpolicy_amendment`，只沉淀窄规则。`codex-rs/core/src/safety.rs` 的 `assess_patch_safety` 返回 `AutoApprove / AskUser / Reject`，补丁写入也走同一套审批。
- Codex：`codex-rs/linux-sandbox/`（bubblewrap）、`windows-sandbox-rs/`、macOS Seatbelt 相关模块；`sandboxing` crate 负责平台抽象。
- Crush：`internal/backend/permission.go` 的权限动作只有 `PermissionAllow`、`PermissionAllowForSession`、`PermissionDeny`，并支持 `AutoApproveSession` 与 `SetPermissionMode`；代码注释强调"权限服务是唯一可写事实源，避免界面显示与执行策略漂移"。
- OpenHands：runtime 用容器隔离执行环境，适合参考"执行环境与 Agent 进程分离"的边界。

**最佳参考实现（含代码路径）**

- `openai/codex`：`codex-rs/utils/approval-presets/src/lib.rs`、`codex-rs/protocol/src/permissions.rs`、`codex-rs/core/src/exec_policy.rs`、`codex-rs/core/src/safety.rs`。
- `charmbracelet/crush`：`internal/backend/permission.go`。

**可直接借鉴**

- 权限模式取舍：默认 `ask`（写入/删除/命令必问）；`plan` 只读；`auto` 只对工作区内读操作和低风险命令；`bypass` 只放在高级设置并强警告。Codex 的 read-only / auto / full-access 三档可以直接作为默认值，不必向普通用户暴露四套模式。
- 默认策略：工作区外一律拒绝；工作区内读自动放行；写、删除、执行命令必须确认；确认文案用"泰然想删除 3 个文件，是否允许？"这种结果语言。
- "总是允许"只生成窄前缀规则，例如允许 `git status`、`git diff`，不生成 `git` 全放行；规则要可查看、可撤销。
- 权限决策只有一个服务持有，UI 和执行器都读同一个状态；每次决策写审计事件（时间、会话、工具、参数摘要、用户选择）。
- 路径校验必须 `canonicalize` 后判断是否在工作区内，并处理符号链接、`..`、大小写不敏感文件系统。
- 命令分级：只读命令 / 可写工作区命令 / 危险命令（`rm -rf`、`sudo`、`curl | sh`、修改系统路径等）三档，危险档永远逐条确认。

**应避免的坑**

- UI 显示"已允许"，执行器却因为另一份策略拒绝；两份状态必然漂移。
- allowlist 写成前缀匹配但没有词边界，`git` 规则顺带放行 `git push --force`。
- 只检查路径字符串，不检查符号链接；工作区内一个 symlink 可以指向 `~/.ssh`。
- 子进程继承全部环境变量，把 API Key 或代理凭证泄露给命令。
- 用户频繁确认导致"确认疲劳"，最后无脑点允许；应提供会话级、窄范围的"总是允许"。

**对 Thalion 的具体建议（含 PRD 增删改）**

- `thalion-core::permission::{policy, rules, audit}`（M0，M）：三档 `ReadOnly` / `WorkspaceWrite` / `FullAccess`，默认 `WorkspaceWrite`；写、删、命令全部走同一 `PermissionService`。
- PRD 的"默认安全，不让用户做安全决定"应改成更可执行的表述：**只读自动放行；写入、删除、命令三类操作必须用结果语言确认；危险命令永远逐条确认**。这既保留产品原则，也给工程明确验收标准。
- PRD 的「工作区白名单」补验收：路径逃逸测试、符号链接测试、大小写测试各一组；M0 先做路径校验，M3 再接 macOS Seatbelt。

---

### 3.7 记忆管理（重点）

> 说明：更完整的记忆产品调研见 `docs/memory-research.md`（2026-12-04）。本节只聚焦"Agent 运行时如何把记忆接进上下文"，不重复该文档的项目清单。

**主流做法对比**

| 项目 | 记忆分层 | 写入策略 | 检索/注入 | 防污染设计 |
|---|---|---|---|---|
| Qwen Code | `user` / `feedback` / `project` / `reference` 四类；`MEMORY.md` 索引 + 每类 Markdown 文件 | Extract（每轮后台）、Dream（≥24h 且 ≥5 个新会话才整合）、Forget（`/forget` 手动删）；YAML frontmatter | 有模型配置时用 side query 从最多 200 篇候选选；否则关键词打分（title +4 / description +3 / body +1 / 类型加成最多 +2），取 Top 5，每篇截断 1200 字符 | 摘要 <12 字符丢弃、疑问句丢弃、含 today/now/temporarily 等临时词丢弃、相同 topic:summary 去重；CJK 按 bigram 分词 |
| Gemini CLI | 全局、扩展、项目记忆；`.inbox` 暂存候选 | 后台提取门控：距上次 <30 分钟跳过；≥10 条用户消息；空闲 ≥3 小时；PID 锁 + 35 分钟过期；每次最多 10 个新会话、索引最多 50 个 | `/memory inbox` 人工审阅；记忆通过上下文组装注入 | 候选 patch 先入 inbox，人工确认后才写正式记忆 |
| Mem0 | 用户 / 会话 / Agent 多级 scope | 抽取 prompt 严格区分 user / assistant 消息来源；更新用 ADD / UPDATE / DELETE / NONE 四操作 | 语义 + BM25 + 实体混合检索 | `_is_sensitive_field` 过滤、过期时间字段 |
| Letta Code | `persona` / `human` 记忆块；`.letta/agents/<id>/memory/` 文件系统 | 文件化、Git 版本化；`memory-constants.ts` 定义只读块 | 启动时加载记忆块；子 Agent 启动上下文硬上限 16k token、父记忆快照最多 40k 字符 | 只读块防止 Agent 自改身份；Git 历史可回溯 |
| Codex | 项目记忆 `AGENTS.md` 层级发现，从项目根向下到 cwd，不越过项目根；`AGENTS.override.md` 优先 | 用户或工具直接写文件 | 启动时注入；有 `project_doc_max_bytes` 字节预算 | `codex-rs/core/src/context/memory.rs` 对记忆上下文硬截断 8,900 字节 |
| Cline | Memory Bank：`projectbrief.md`、`activeContext.md`、`systemPatterns.md` 等 Markdown | 用户说"update memory bank"时全量审阅更新 | 启动时读取 | 文件是普通 Markdown，用户可读可改 |

**最佳参考实现（含代码路径）**

- `QwenLM/qwen-code`：`docs/design/auto-memory/memory-system.md`（四类记忆、Extract/Dream/Recall/Forget、召回打分、CJK 分词）。
- `google-gemini/gemini-cli`：`packages/core/src/services/memoryService.ts`（后台提取门控、PID 锁、`.inbox` 审阅）。
- `letta-ai/letta-code`：`src/agent/memory.ts`、`src/agent/memory-filesystem.ts`（persona / human 块、`.letta` 文件系统、Git 版本化）。

**可直接借鉴**

- 记忆的真相源用 Markdown 文件，SQLite 只做索引与元数据；用户可以直接打开、编辑、删除，这比纯数据库更符合"普通用户可见"。
- 每条记忆带 `type` / `scope` / `source` / `confidence` / `valid_from` / `expires_at` / `sensitivity`；冲突时新增并标记 `supersedes`，不物理覆盖。
- 注入预算硬限制：profile ≤300 token、project ≤500 token、episode ≤1,500 token/轮；超过就按相关性截断。
- 自动提取必须有门控和审阅；没有审阅的自动记忆，最终一定会在某次任务里把错误事实带进上下文。
- 检索先关键词/FTS5，再考虑 sqlite-vec；中文用 bigram 或 trigram，不要假设有英文空格分词。

**应避免的坑**

- 从 assistant 消息里抽"用户事实"；Mem0 的 prompt 明确要求 user 与 assistant 分开抽取，这是底线。
- 把临时任务状态、代码模式、Git 历史当长期记忆；Qwen 文档明确列了"不应存"的清单。
- 自动摘要式记忆每轮都写，导致记忆库膨胀、检索变慢、注入变多。
- 没有 `source` 字段，用户问"你为什么记得这个"时答不出来。
- 把 API Key、`.env`、SSH 路径写入记忆；敏感字段必须在抽取层就过滤。

**对 Thalion 的具体建议（含 PRD 增删改）**

- P1 记忆拆成两期：**P1.1 显式记忆 + 项目记忆文件**（用户说"记住"才写；项目根 `THALION.md` 或 `AGENTS.md` 兼容；用户可在设置里查看/删除）；**P1.2 自动抽取**（加门控 + inbox 审阅后才启用）。
- `thalion-core::memory::{store, extract, recall, inject}`（P1，M）：SQLite `memory_item` + `memory_event` + FTS5；sqlite-vec 作为可选加速，不作为 v1 依赖。
- PRD 的 P1「记忆系统」补三条验收：记忆可见可编辑可删除、注入有 token 上限、自动记忆必须经过用户确认（P1.2）。

---

### 3.8 会话、状态与恢复

**主流做法对比**

- LangGraph：`libs/checkpoint-sqlite/langgraph/checkpoint/sqlite/__init__.py` 定义 `checkpoints` 与 `writes` 两张核心表；`checkpoints(thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, type, checkpoint BLOB, metadata BLOB, PRIMARY KEY(...))`，`writes(thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, value BLOB, ...)`；`PRAGMA journal_mode=WAL`。`Checkpoint` 含 `v`（格式版本）、单调递增 `id`、`ts`、`channel_values`、`channel_versions`、`versions_seen`、`updated_channels`；支持按 `thread_id` 取最新、按 `checkpoint_id` 取指定版本、`parent_config` 分支。
- Codex：`codex-rs/core/src/rollout.rs` 重导出 `RolloutRecorder`、`SessionMeta`、`ThreadItem`、`ThreadsPage`；会话以 rollout 文件 + SQLite 索引存储；`codex-rs/core/src/thread_manager.rs` 支持 resume、fork（`ForkPersistence`）、归档、按名称查找。
- OpenHands：事件流是唯一真相源，`View` 把事件投影为 LLM 消息，并校验 tool call / tool result 配对；恢复时从事件日志重建视图。
- OpenCode：Session Message 持久化每一步；`packages/core/src/session/revert.ts` 按消息边界恢复文件，支持只回滚文件不回滚对话。

**最佳参考实现（含代码路径）**

- `langchain-ai/langgraph`：`libs/checkpoint-sqlite/langgraph/checkpoint/sqlite/__init__.py`、`libs/checkpoint/langgraph/checkpoint/base/__init__.py`。
- `openai/codex`：`codex-rs/core/src/rollout.rs`、`codex-rs/core/src/thread_manager.rs`、`codex-rs/history/src/compaction_checkpoint.rs`。
- `OpenHands/software-agent-sdk`：`openhands-sdk/openhands/sdk/context/view/`、`openhands-sdk/openhands/sdk/event/`。

**可直接借鉴**

- 事件日志 + checkpoint 双轨：每个 turn/tool call 追加事件，定期（每轮结束或每个工具后）写 checkpoint；恢复时从最近完整 checkpoint + 后续事件重建。
- checkpoint 必须带 `schema_version`、`parent_checkpoint_id`、`created_at`、`token_usage`；支持 fork 时复制 checkpoint 并分配新 thread_id。
- 工具调用与结果必须成对存储；如果崩溃在两者之间，恢复时要么补一个"执行结果未知"事件，要么把该 tool call 标记为失败，不能留下悬挂调用。
- SQLite 用 WAL；写事务批量提交，不要在流式 token 级别写盘。

**应避免的坑**

- 只存最终消息，不存工具调用参数和结果；恢复后模型不知道上次做了什么。
- 每个 token 都写 checkpoint，磁盘和 IO 爆炸；应按 turn / tool 边界。
- 没有 schema 版本，升级后旧会话读不出来。
- fork 时共享原 thread 的后续写入，导致两个会话互相污染。
- 恢复时重放有副作用的工具调用（重复发邮件、重复写文件）。

**对 Thalion 的具体建议（含 PRD 增删改）**

- M1 建六张表：`sessions`、`messages`、`events`、`tool_calls`、`file_snapshots`、`usage_records`；事件 payload 用 JSON，核心字段列化；`PRAGMA journal_mode=WAL`。
- `thalion-core::session::{store, checkpoint, resume}`（M1，M）：先做 resume，后做 fork；fork 只在 P2 或 M5 提供。
- PRD 的 P0「Trace 与日志」补一句：Trace 默认可脱敏、可在任务详情里展开；不要默认记录完整 prompt 和文件内容。

---

### 3.9 文件编辑与撤销

**主流做法对比**

- Aider：`editblock_coder.py` 的 SEARCH/REPLACE 是最成熟的 search-replace 实现；失败时返回明确错误并提示模型重试；`patch_coder.py` 用自定义 patch 格式；`wholefile_coder.py` 整文件重写。`models.py` 的 `edit_format` 让不同模型用不同格式。
- Codex：`codex-rs/core/src/apply_patch.rs` 把补丁解析为 `ApplyPatchAction`，产出 `Add / Delete / Update`（含 `unified_diff`、`move_path`），审批通过后才写盘。
- Crush：`internal/agent/tools/edit.go` 的 `old_string` / `new_string` / `replace_all`，每次修改前请求权限并生成 diff。
- OpenCode：`packages/core/src/snapshot.ts` 用独立 Git 仓库（`global.data/snapshot/<project>/<hash>`）做内容寻址快照，提供 `capture / files / diff / restore`；`packages/core/src/session/revert.ts` 按消息边界恢复文件。
- Cline：`sdk/packages/core/src/session/checkpoint-restore.ts` 恢复前用 `git stash push --include-untracked` 建事务，私有 ref `refs/cline/restore-transactions/<id>` 失败可回滚；`checkpoint-diff.ts` 用 `git cat-file --batch` 批量读 blob，单文件超过 50MB 跳过。

**最佳参考实现（含代码路径）**

- `Aider-AI/aider`：`aider/coders/editblock_coder.py`、`aider/coders/patch_coder.py`、`aider/coders/wholefile_coder.py`。
- `openai/codex`：`codex-rs/core/src/apply_patch.rs`。
- `anomalyco/opencode`：`packages/core/src/snapshot.ts`、`packages/core/src/session/revert.ts`。
- `cline/cline`：`sdk/packages/core/src/session/checkpoint-restore.ts`、`checkpoint-diff.ts`。

**可直接借鉴**

- 默认编辑格式用 search-replace（`old_string` / `new_string`），失败返回"未找到精确匹配"+ 最接近的片段与行号；连续 2 次失败切换整文件重写。
- 每次编辑前生成 unified diff，先走权限层再写盘；写盘用临时文件 + 原子 rename。
- 快照按内容 hash 存储，去重；任务级恢复需要记录"任务开始时快照"和"每个编辑前快照"两层。
- 恢复前先备份当前状态（事务），恢复失败可回滚；不要假设用户项目是 Git 仓库。
- 写前记录目标文件的 `mtime + hash`，写时再次比对；不一致就中止并让用户确认，不强制覆盖。

**应避免的坑**

- 模糊匹配太宽松，改错位置；Aider 的 `...` 省略匹配必须配合明确边界。
- 整文件重写覆盖用户未保存的修改。
- 依赖用户项目是 Git 仓库；普通用户的文件夹未必有 `.git`。
- 每个 keystroke 建快照，磁盘暴涨；按工具调用或任务边界即可。
- 多窗口/多 Agent 同时编辑同一文件，没有冲突检测。

**对 Thalion 的具体建议（含 PRD 增删改）**

- `thalion-tools::edit` + `thalion-core::undo`（M0 简单备份、M1 快照、M2 UI，M/L）：M0 用"编辑前复制到 app data/backups/<task-id>/"实现一键撤销；M1 换成内容寻址快照；M2 在任务详情里按文件展示 diff 与"恢复到任务开始前"。
- PRD 的「一键撤销」补验收：不依赖用户项目是 Git 仓库；能恢复单个文件、整个任务；恢复前自动备份当前状态。
- PRD 的 P0「文件修改备份与撤销」可以提前到 M0 的简单备份，但完整快照 UI 放 M2。

---

### 3.10 计划、任务与子 Agent

**主流做法对比**

- Codex：`codex-rs/core/src/tools/handlers/plan.rs` 的 `update_plan` 是普通工具，接收 `UpdatePlanArgs` 并发送 `EventMsg::PlanUpdate`；在 `ModeKind::Plan` 下禁用，避免计划模式里改 TODO。`codex-rs/core/src/agent/registry.rs` 限制每用户会话的子 Agent 总数和嵌套深度（`exceeds_thread_spawn_depth_limit`），并做昵称分配与回收。
- Crush：`internal/agent/tools/todos.go` 的 `todos` 工具接收完整列表，状态只允许 `pending / in_progress / completed`；返回"N pending / N in progress / N completed"摘要，并要求模型继续用 TODO 跟踪进度。
- Gemini CLI：`packages/core/src/agents/agent-scheduler.ts` 让子 Agent 工具调用走统一 `Scheduler`，支持并发调度和用户确认；`agent-tool.ts` 支持 session 模式和后台执行。
- Qwen Code：`docs/design/fork-subagent/fork-subagent-design.md` 的隐式 fork 子 Agent 继承父会话完整上下文，用 `CacheSafeParams` 保证与父请求共享同一前缀，从而命中 DashScope 缓存；失败回退独立 system prompt；用 `<fork-boilerplate>` 标记防止递归 fork。

**最佳参考实现（含代码路径）**

- `openai/codex`：`codex-rs/core/src/tools/handlers/plan.rs`、`codex-rs/core/src/agent/registry.rs`。
- `charmbracelet/crush`：`internal/agent/tools/todos.go`。
- `QwenLM/qwen-code`：`docs/design/fork-subagent/fork-subagent-design.md`。

**可直接借鉴**

- todo 工具用"完整列表替换"而不是增量 patch，状态枚举固定三种；每次更新返回统计，模型不容易丢任务。
- 计划预览是 UI 层的确认，不一定要单独做一个"plan model"；把计划作为结构化数据存进 session，UI 渲染后让用户确认。
- 子 Agent 必须有：独立上下文、明确任务契约、最大步数/ token 预算、结果摘要格式、失败上报。
- 子 Agent 的 fork 若要共享缓存，必须复用父请求的 system / tools / 前缀；否则缓存收益会被新 prompt 抵消。

**应避免的坑**

- TODO 列表频繁变动导致上下文抖动；只在任务状态真正变化时更新。
- 子 Agent 递归 fork 自己没有终止条件；必须有 `<fork-boilerplate>` 之类的递归防护。
- 子 Agent 与父 Agent 同时写同一文件，没有锁或冲突检测。
- 成本失控：每个子 Agent 都带完整工具定义和完整历史。

**对 Thalion 的具体建议（含 PRD 增删改）**

- P1 先做 `todowrite` 工具 + 计划预览 UI（S）：`thalion-core::plan` 存 `Plan { steps[], status, updated_at }`；M3 或 M5 再做子 Agent。
- PRD 的 §5 把「子 Agent」放在 P1，但 §7 放在 M5，二者矛盾；建议统一为 **P2 / M5**，P1 只保留「计划预览」。
- PRD 若坚持 P1 子 Agent，则必须补「嵌套深度 ≤2、每任务子 Agent ≤4、每个子 Agent 独立 token 预算」三条限制。

---

### 3.11 评测与质量

**主流做法对比**

- Gemini CLI：`evals/` 有 `auto_memory_contract`、`auto_memory_modes`、`hierarchical_memory`、`memory_persistence`、`plan_mode`、`subagents`、`sandbox_recovery`、`prompt_injection_mcp`、`edit-locations`、`frugalReads`、`frugalSearch`、`concurrency-safety` 等任务；`llm-judge.ts` 做模型判定。
- Terminal-Bench：`harbor-framework/terminal-bench-1` 每个任务包含英文指令、验证脚本、oracle 解；harness 把模型接到 Docker 沙箱，适合终端任务回归集。
- SWE-bench：以 GitHub issue 为输入、以补丁是否通过测试为判定；适合评测代码修复能力，不适合普通用户日常任务。
- OpenHands：`OpenHands/OpenHands` 与 `software-agent-sdk` 有集成测试任务，可作为事件流/恢复类回归参考。

**最佳参考实现（含代码路径）**

- `google-gemini/gemini-cli`：`evals/`（任务定义、`llm-judge.ts`）。
- `harbor-framework/terminal-bench-1`：任务目录格式与 Docker harness。
- `SWE-bench/SWE-bench`：issue → patch → test 的判定范式。

**可直接借鉴**

- 评测分四层：**smoke**（5–10 个最小任务，M0 每次 CI 跑）、**tool-use**（读写/编辑/命令/HTTP，M1）、**compaction regression**（压缩后继续任务，关键约束不丢）、**relay compatibility**（同一任务在 3 个中转站上跑）。
- 每个任务固定：初始工作区、用户指令、允许工具、判定脚本、最大步数/ token 预算；不允许人工干预。
- 压缩和缓存改动的效果必须用 eval 验证，不能只看 token 下降；至少测"压缩后任务成功率"和"缓存命中率"两个指标。
- 对普通用户任务加入"结果语言"检查：任务完成后是否给出做了什么、改了哪些文件、怎么撤销。

**应避免的坑**

- 直接拿 SWE-bench 当 Thalion 主评测；它偏代码修复，和桌面普通用户任务差异大。
- 评测任务依赖外网、随机模型输出或人工判定，导致不可复现。
- 只在发布前跑一次，不进入 CI；上下文/缓存改动很容易悄悄回归。
- 只看成功率，不看 token 成本和延迟。

**对 Thalion 的具体建议（含 PRD 增删改）**

- M1 建 `evals/`，先做 20–30 个任务：10 个文件/命令任务、5 个网页/HTTP 任务、5 个压缩回归、5 个中转站兼容；M2 扩到 50+（M1，M）。
- PRD 的 "Eval 集成功率 v1 ≥ 90%" 补定义：按任务类别分别统计，并设"压缩后成功率不低于压缩前 90%"的回归门槛。

---

### 3.12 可观测性与成本

**主流做法对比**

- Codex：`codex-rs/core/src/state/turn_token_usage.rs` 按 turn 记录 `input`、`cached_input`、`cache_write_input`、`output`、`reasoning_output`、`total`，通过 telemetry 发出；`codex-rs/core/src/otel_init.rs`、`codex-rs/core/src/config/otel.rs` 初始化 OpenTelemetry。
- Langfuse：`langfuse/langfuse` 是 OpenTelemetry 原生的 LLM 可观测平台；核心目录 MIT，`ee/` 等目录单独许可。
- OpenTelemetry GenAI：语义约定覆盖 model、token、tool、agent span；适合作为 trace 字段标准。
- Qwen Code：`docs/verification/context-token-governance/README.md` 给出"空载成本"度量方法，可作为成本看板设计依据。

**最佳参考实现（含代码路径）**

- `openai/codex`：`codex-rs/core/src/state/turn_token_usage.rs`、`codex-rs/core/src/otel_init.rs`、`codex-rs/core/src/config/otel.rs`。
- `langfuse/langfuse`：`web/`、`packages/shared/` 的 tracing/usage 模型（只借鉴字段设计，不复制 ee 代码）。

**可直接借鉴**

- 每个 turn 一条 usage 记录：input、cached_input、cache_write_input、output、reasoning_output、total、currency（可选）、model、provider、session_id。
- 每个模型调用一个 span，每个工具调用一个子 span：name、start/end、status、error_kind、token 数、是否缓存命中。
- 日志默认脱敏：API Key、环境变量、`.env`、SSH 路径、用户主目录外路径；用户可在"高级 → Trace"里查看脱敏后的执行摘要。
- 面向普通用户的摘要只显示："做了什么、改了哪些文件、用了多少 token、怎么撤销"，不显示原始 JSON。

**应避免的坑**

- 把完整 prompt、完整文件内容写进日志；既贵又泄露隐私。
- 用本地估算代替 provider 真实 usage；两者要同时记录并标注差异。
- 只记录总 token，不记录缓存读写，无法判断缓存优化是否有效。
- 成本估算按公开价硬编码；中转站价格不同，v1 只显示 token 和命中率。

**对 Thalion 的具体建议（含 PRD 增删改）**

- `thalion-core::telemetry::{usage, trace, redact}`（M1，S/M）：SQLite `usage_records` + `tracing` span；M2 做 token 看板（按会话/任务/模型聚合）。
- PRD 的「Trace 与日志」补一句：默认脱敏，用户可一键导出诊断包（不含文件内容），便于普通用户反馈问题。
- PRD 的「费用显示」明确：v1 只显示 token 用量与缓存命中率；金额仅当 provider 返回明确价格时显示。

---

### 3.13 MCP 与扩展

**主流做法对比**

- rmcp（`modelcontextprotocol/rust-sdk`）：`crates/rmcp/src/handler/client.rs` 处理 server 发来的 `CreateMessage`、`ElicitRequest`（默认拒绝）、资源/工具/提示列表变更通知；`transport/child_process.rs` 的 `TokioChildProcess` 用 `process_wrap` 管理子进程，`ChildWithCleanup` 在 Drop 时 `kill()` 避免僵尸进程；`service/client/cache.rs` 内置客户端响应缓存，支持 `default_ttl`、`max_ttl`（上限 24h）、`private_partition`（鉴权上下文变化时清私有缓存）、`max_entries=512`、`serve_stale_on_error`。
- Codex：`codex-rs/core/src/mcp.rs` 的 `McpManager` 持有 `McpConnectionPool`、`tool_catalog_cache`；支持按环境/线程隔离 MCP 配置、OAuth 登录、`McpServerElicitationRequest`、`mcp_tool_approval_templates.rs` 的工具审批模板。
- Claude Code：MCP 连接与工具商店体验是产品基准，但闭源。
- Goose：extensions 体系可参考"扩展即工具包"的产品形态。

**最佳参考实现（含代码路径）**

- `modelcontextprotocol/rust-sdk`：`crates/rmcp/src/handler/client.rs`、`crates/rmcp/src/transport/child_process.rs`、`crates/rmcp/src/service/client/cache.rs`。
- `openai/codex`：`codex-rs/core/src/mcp.rs`、`codex-rs/core/src/mcp_tool_approval_templates.rs`。

**可直接借鉴**

- 每个 MCP server 一个连接池条目；工具目录缓存按 server + version 缓存，启动时先读缓存再后台刷新。
- 子进程 MCP server 必须有 Drop kill、超时、重启退避；否则一次异常就留下僵尸进程。
- OAuth token 存 `keyring`，不写 SQLite 明文；`private_partition` 在账号切换时清缓存。
- 工具商店 UI 只显示"启用邮件 / 启用日历"这种能力名，配置 JSON 放高级页；每个 server 的权限在启用时一次性确认。
- MCP 工具 schema 参与全局稳定排序，且工具名加 server 前缀，避免冲突和缓存抖动。

**应避免的坑**

- MCP server 工具列表每次连接顺序不同，导致 prompt 前缀缓存全失效。
- 连接断开后不清理子进程，托盘退出后仍残留。
- OAuth token 写日志或 SQLite 明文。
- MCP server 返回恶意工具描述，诱导模型执行危险操作；工具权限仍要走 Thalion 的权限层，不能信任 server 自带声明。

**对 Thalion 的具体建议（含 PRD 增删改）**

- `thalion-mcp` crate 基于 rmcp 封装：`McpManager`（连接池 + 工具目录缓存 + OAuth + 子进程生命周期）；M2 做基础 MCP Client（最晚 M2），M3 做"工具商店"（M2 基础、M3 完整，M）。
- PRD 的 P0 把 MCP 列为 P0，但 §7 的 M3 才交付"一键启用"——建议拆成：**P0 MCP Client（连接/工具发现/调用）M2 交付；P0 工具商店 UI M3 交付**。否则 P0 的定义失真。
- PRD 的 MCP 部分补三条工程验收：子进程无僵尸、工具目录冷启动可缓存、OAuth 凭据存 keyring。

---

### 3.14 后台任务、托盘与定时任务（P1，简要）

- OpenCode 的 compaction 元数据会带上运行中的 background jobs（`compaction-background.ts`），保证压缩后不丢后台任务。
- Gemini CLI 的 `agent-scheduler.ts` 支持后台子 Agent 调度；可作为任务队列参考。
- Tauri 2 自带 tray API；建议 `jobs` 表（id、kind、status、progress、payload、result、error、created_at）+ 单进程调度器。
- 对 Thalion：`thalion-core::jobs`（P1，M）建 `jobs` 表与单进程调度器；后台任务必须可取消、可查看、可通知；定时任务只在应用运行时触发，不承诺系统级定时（macOS 用 LaunchAgent 属于 M4+）。PRD 的 P1 已列「后台任务与托盘」「定时任务」「通知」，只需补 jobs 表与"应用退出后任务暂停"的语义。

### 3.15 i18n 与首次引导（P0，简要）

- Qwen Code：`packages/cli/src/i18n/index.ts` 语言检测顺序为 `QWEN_CODE_LANG` → `LANG` → `Intl.DateTimeFormat().resolvedOptions().locale` → `en`；翻译按需动态 import，缓存已加载语言；支持用户自定义语言包目录 `~/.qwen/locales`；`docs/design/web-shell-lazy-locales.md` 要求英文同步加载作为兜底、其他语言懒加载、并发请求共享 Promise、加载失败回退英文。
- OpenCode：`packages/app/src/runtime/i18n/` 按语言文件拆分，适合参考"语言包按文件组织"。
- Qwen Code 的首次接入步骤（`packages/cli/src/ui/auth/`）：`protocol → wireApi → baseUrl → apiKey → models → advancedConfig → review`，模型列表显示上下文窗口、thinking、图片/视频/音频/PDF 能力，最多显示 8 个，可搜索、可手填。
- 对 Thalion：前端 `i18next`、Rust 侧 `rust-i18n`（M2，S/M）；key 按 `common/onboarding/settings/errors/tools` 命名空间；CI 加"zh-CN / en key 集合一致"检查；首次引导严格三步（选语言 → 填地址和 Key → 选工作文件夹），连接测试结果用下一步动作语言，不显示错误码。PRD §4 的双语要求基本完整，建议只补"CI 缺 key 检查"和"允许用户自定义语言包目录（可选）"。

---

## 4. 请求生命周期串联

```
用户输入
  │
  ▼
[1] 会话恢复 / 事件追加            sessions + messages + events (SQLite WAL)
  │
  ▼
[2] 记忆召回（P1）                 关键词/FTS5 或向量 Top-K，≤800 token
  │
  ▼
[3] 上下文组装
      system（静态：身份 / 安全 / 语言 / 工具使用规范）
      + tools（按 name 全局稳定排序，必要时只下发 tool_search）
      + 项目记忆文件（THALION.md / AGENTS.md，≤4KB）
      + 历史消息（append-only）
      + 本轮 user 消息
      + 动态环境（时间 / 工作区 / 临时状态）← 只放尾部
  │
  ▼
[4] 预算检查
      估算 = system + tools + history + user + output_reserve
      if 距硬上限 ≤60k → 后台预压缩
      if 超软阈值 → 自动压缩
      if 超硬上限 → 阻塞压缩后再发
  │
  ▼
[5] 缓存策略
      Anthropic：最多 4 个 cache_control 断点
      OpenAI：稳定 prompt_cache_key
      Gemini：隐式缓存，不显式打标
  │
  ▼
[6] Provider 请求 → 流式响应 → usage
      记录 input / cached_input / cache_write_input / output / reasoning_output
  │
  ├── 纯文本 → 完成 → [10]
  │
  └── tool_call → [7]
          │
          ▼
[7] 工具审批（PermissionService 唯一事实源）
      read → 自动放行
      write / delete / command → 用结果语言确认
      危险命令 → 逐条确认 + 详情展开
          │
          ▼
[8] 工具执行
      只读工具可并行；写入/命令按资源串行
      结果分级：<2KB 原样 / 2–64KB 首尾保留 / >64KB artifact + 摘要
      写 tool_calls 表 + events 表
          │
          ▼
[9] 回到 [3] 重新组装
      每轮检查：最大步数 / 最大时长 / 最大 token / 连续重复调用
      超限 → 停止并把原因返回给模型和用户
  │
  ▼
[10] 任务完成
      生成用户摘要（做了什么 / 改了哪些文件 / 怎么撤销）
      → 异步记忆提取候选（P1，先进 .inbox）
      → 写 checkpoint + usage_records + trace
      → UI 展示撤销入口与任务详情
```

关键点：

- **缓存命中的前提是前缀稳定**：system → tools → 项目记忆 → 历史 的顺序不能变；工具结果进入历史时保持 append-only，不要在中间插入或重写。
- **压缩会主动失效一次缓存**：压缩后产生新的 `ContextWindowId`，从新窗口重新建立缓存；记录 `prefill_input_tokens`，避免把压缩前的 token 再算一遍。
- **权限发生在工具执行前，不在模型调用前**：模型可以"提议"任何工具，但执行前必须经过 `PermissionService`。
- **记忆写入发生在任务结束后**，不阻塞主循环；自动提取候选先入 `.inbox`，用户确认后才可注入。

---

## 5. 参考仓库清单

> star、语言、许可证、最近活跃均为 2026-12-04 GitHub API 数据。许可证兼容性以 Apache-2.0 为基准：Apache-2.0 / MIT 可直接借鉴代码；FSL、AGPL、无许可证、NOASSERTION 需谨慎，只能读设计或需进一步核对。

| 名称 | 链接 | Stars | 语言 | 许可证 | 最近活跃 | 一句话定位 |
|---|---|---:|---|---|---|---|
| openai/codex | https://github.com/openai/codex | 137,310 | Rust | Apache-2.0 | 2026-12-04 | 终端 coding agent，Rust 核心，事件协议、沙箱、压缩、权限的完整参考 |
| anomalyco/opencode | https://github.com/anomalyco/opencode | 230,992 | TypeScript | MIT | 2026-12-04 | 开源 coding agent，缓存策略、压缩模板、provider 层最值得读 |
| google-gemini/gemini-cli | https://github.com/google-gemini/gemini-cli | 109,592 | TypeScript | Apache-2.0 | 2026-12-04 | Gemini 终端 agent，上下文处理器管道、记忆提取门控、evals 齐全 |
| Aider-AI/aider | https://github.com/Aider-AI/aider | 50,365 | Python | Apache-2.0 | 2026-05-22 | AI pair programming，编辑格式与按模型配置的教科书 |
| cline/cline | https://github.com/cline/cline | 72,057 | TypeScript | Apache-2.0 | 2026-12-03 | IDE / SDK / CLI 三形态 agent，checkpoint 恢复与 Memory Bank 参考 |
| aaif-goose/goose | https://github.com/aaif-goose/goose | 57,299 | Rust | Apache-2.0 | 2026-12-03 | 可扩展 Rust agent，工具对批量摘要、provider 管理参考 |
| OpenHands/OpenHands | https://github.com/OpenHands/OpenHands | 94,872 | TypeScript | MIT | 2026-12-04 | AI 驱动开发平台，事件流与 runtime 隔离参考 |
| OpenHands/software-agent-sdk | https://github.com/OpenHands/software-agent-sdk | 1,445 | Python | MIT | 2026-12-04 | OpenHands 的 SDK，condenser 管道与 View 事件投影最完整 |
| continuedev/continue | https://github.com/continuedev/continue | 36,620 | TypeScript | Apache-2.0 | 2026-12-03 | 开源 coding agent，repo map 与上下文 provider 参考 |
| langchain-ai/langgraph | https://github.com/langchain-ai/langgraph | 45,817 | Python | MIT | 2026-12-04 | 有状态 agent 编排，SQLite checkpoint schema 可直接借鉴 |
| letta-ai/letta-code | https://github.com/letta-ai/letta-code | 3,967 | TypeScript | Apache-2.0 | 2026-12-04 | Letta 的代码 agent，persona/human 记忆块与文件系统记忆参考 |
| mem0ai/mem0 | https://github.com/mem0ai/mem0 | 70,050 | Python | Apache-2.0 | 2026-11-27 | 通用 Agent 记忆层，ADD/UPDATE/DELETE/NONE 与敏感字段过滤参考 |
| SWE-agent/SWE-agent | https://github.com/SWE-agent/SWE-agent | 20,921 | Python | MIT | 2026-11-23 | 代码修复 agent，ACI 工具设计与 history processor 反面教材 |
| BerriAI/litellm | https://github.com/BerriAI/litellm | 64,486 | Python | MIT（核心）/ enterprise 单独许可 | 2026-12-04 | 100+ 厂商 gateway，请求差异字典与相关性压缩参考 |
| modelcontextprotocol/rust-sdk | https://github.com/modelcontextprotocol/rust-sdk | 4,192 | Rust | Apache-2.0 / MIT（双许可过渡） | 2026-12-03 | 官方 Rust MCP SDK，rmcp 的客户端、子进程、响应缓存参考 |
| charmbracelet/crush | https://github.com/charmbracelet/crush | 29,272 | Go | FSL-1.1-MIT（非 OSI） | 2026-12-04 | 终端 agent，权限服务单一事实源与 edit/todos 参考；不可直接抄代码 |
| QwenLM/qwen-code | https://github.com/QwenLM/qwen-code | 31,117 | TypeScript | Apache-2.0 | 2026-12-04 | Qwen 终端 agent，工具 schema 稳定排序、压缩阈值设计、i18n 参考 |
| opencode-ai/opencode | https://github.com/opencode-ai/opencode | 13,955 | Go | MIT | 已归档（2025-09-18） | 旧版 Go OpenCode，仅作历史参考 |
| SWE-bench/SWE-bench | https://github.com/SWE-bench/SWE-bench | 6,290 | Python | MIT | 2026-09-18 | issue→patch 评测基准，代码修复能力参考 |
| harbor-framework/terminal-bench-1 | https://github.com/harbor-framework/terminal-bench-1 | 2,632 | Python | Apache-2.0 | 2026-07-11 | 终端任务评测，Docker harness 与 oracle 任务格式参考 |
| langfuse/langfuse | https://github.com/langfuse/langfuse | 38,213 | TypeScript | MIT（核心）/ ee 单独许可 | 2026-12-04 | LLM 可观测平台，usage/trace 字段设计参考 |
| anthropics/claude-code | https://github.com/anthropics/claude-code | 158,077 | TypeScript | 无仓库许可证（闭源） | 2026-12-04 | Claude Code，仅作行为与产品基准，不能引用代码 |
| RooCodeInc/Roo-Code | https://github.com/RooCodeInc/Roo-Code | 24,231 | TypeScript | Apache-2.0 | 已归档（2026-05-15） | 多模式 IDE agent，仅作历史参考 |
| open-telemetry/opentelemetry-python | https://github.com/open-telemetry/opentelemetry-python | 2,732 | Python | Apache-2.0 | 2026-12-04 | OpenTelemetry Python SDK，GenAI 语义约定参考 |

**许可证提醒**

- `charmbracelet/crush` 的 FSL-1.1-MIT 不是 OSI 开源许可，不能把代码复制进 Apache-2.0 的 Thalion；只能读设计、重写实现。
- `anthropics/claude-code` 仓库没有许可证，默认保留所有权利；只能参考公开行为与文档。
- `langfuse/langfuse` 与 `BerriAI/litellm` 的核心目录是 MIT，但 `ee/` / enterprise 目录单独许可；借鉴时只读核心目录。
- `modelcontextprotocol/rust-sdk` 的 GitHub API 返回 NOASSERTION，但仓库处于 Apache-2.0 / MIT 双许可过渡；使用前再核对具体版本 LICENSE。

**仓库迁移提醒**

- `sst/opencode` 已迁移到 `anomalyco/opencode`；旧链接会重定向，但 star / issue 以新仓库为准。
- `block/goose` 已迁移到 `aaif-goose/goose`。
- `letta-ai/letta` 主仓库目前主要是文档与平台入口，实际 CLI 代码在 `letta-ai/letta-code`。

---

## 6. PRD 修订清单（汇总）

| # | 位置 | 现状 | 建议 | 理由 |
|---|---|---|---|---|
| 1 | §5 功能优先级 vs §7 里程碑 | MCP 是 P0，但"工具商店"在 M3 | 拆成 P0 MCP Client（M2）+ P0 工具商店 UI（M3） | 否则 P0 范围与实际交付不一致 |
| 2 | §5 vs §7 | 子 Agent 是 P1，但排在 M5 | 统一为 P2 / M5；P1 只保留计划预览 | 避免范围与排期矛盾 |
| 3 | §5 vs §7 | macOS 沙箱是 P1，M3 交付 | M0 先做路径白名单 + 命令确认；M3 再接 Seatbelt | 默认安全不能等到第 10 周 |
| 4 | §5 P0 上下文管理 | 一个笼统条目 | 拆为预算与阈值、压缩与续接、工具结果治理三个子项 | 可验收、可分工、可测试 |
| 5 | §5 P0 上下文管理 | 无空载成本指标 | 增加"最简问答输入 token ≤ 8k"验收 | 工具 schema 是最大固定开销，直接决定成本 |
| 6 | §5 P0 模型接入 | 只有连接测试 | 增加模型能力表 + 兼容性自检四项（工具/流式/长上下文/缓存） | 中转站差异大，必须显式降级 |
| 7 | §5 P0 权限与确认 | "不让用户做安全决定" | 改为"只读自动放行；写入/删除/命令必须确认；危险命令逐条确认" | 可执行、可验收 |
| 8 | §5 P0 文件修改备份与撤销 | 未说明是否依赖 Git | 明确"不依赖用户项目是 Git 仓库；按任务/文件恢复" | 普通用户目录不一定有 .git |
| 9 | §5 P1 记忆系统 | 自动记忆未分阶段 | 拆为 P1.1 显式记忆 + 项目记忆文件，P1.2 自动抽取 | 防止自动记忆污染上下文 |
| 10 | §8 成功指标 | Eval ≥90% 无定义 | 按任务类别定义通过标准；压缩后成功率不低于压缩前 90% | 否则指标不可验证 |

---

## 7. 调研方法与局限

- **数据来源**：GitHub API（star、license、pushed_at，2026-12-04）+ 仓库源码/设计文档原文。未使用任何二手博客结论作为事实依据。
- **阅读范围**：每个重点模块 3–5 个代表项目，重点读核心文件而非 README；代码路径已在各节标注。
- **未覆盖**：Windows / Linux 沙箱的完整实现、所有中转站的真实兼容性矩阵、Claude Code 闭源内部实现；这些需要在 Thalion 的 M0–M2 中通过自检和 eval 补齐。
- **star 数只代表热度，不代表质量**；本项目建议优先看代码结构、许可证和维护活跃度，不按 star 排序决策。

