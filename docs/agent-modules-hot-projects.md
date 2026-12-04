# 泰然 Thalion · Agent 模块热门项目地图

> 数据截至 2026-12-04。star 数来自 GitHub API；许可证按仓库 GitHub 元数据核对；最近活跃按最近 push 时间判断。
> 这份文档回答的是"**每个模块在 GitHub 上真正热门、且专门做这件事的项目**"。
> 上一份 `docs/agent-modules-research.md` 偏向 Codex / OpenCode / Gemini CLI 等综合 Agent 的代码级深挖；本文补上按模块的垂直项目地图。两者配合看：先在这里选项目，再去上一份里看具体代码路径。

---

## 0. 先说结论

上次的问题不是项目不热门，而是选型集中在"大厂综合 Agent"。按模块重新扫后，真正值得优先读的垂直项目是：

| 模块 | 优先读 | 一句话理由 |
|---|---|---|
| 上下文管理/压缩 | **headroomlabs-ai/headroom**（81k）、microsoft/LLMLingua（6.9k） | Headroom 专门压缩 tool output / 日志 / 文件 / RAG chunk，和 Thalion 的场景几乎一一对应 |
| 记忆管理 | **thedotmack/claude-mem**（121k）、mem0（70k）、Graphiti（33k） | claude-mem 是跨会话上下文捕获+压缩+注入的完整产品；mem0/Graphiti 是记忆层与时间图谱 |
| 工具系统 | **ComposioHQ/composio**（31k）、Playwright MCP（40k）、MCP servers（92k） | Composio 解决工具目录、鉴权、tool search；Playwright MCP 是浏览器工具 schema 的现成范本 |
| 权限/人工确认 | **humanlayer/humanlayer**（13k）、microsandbox（9.3k）、nono（5.2k） | HumanLayer 做 human-in-the-loop 的确认与接管；microsandbox/nono 是 Rust 本地 agent 沙箱 |
| 模型适配 | **BerriAI/litellm**（64k）、Bifrost（10k）、Portkey Gateway（13k） | 三家都是 provider/gateway 层，LiteLLM 最全，Bifrost/Portkey 更轻 |
| Prompt 缓存/成本 | **GPTCache**（8.2k）、LMCache（12.6k）、Helicone（6.3k） | 语义缓存、KV cache、缓存命中统计三条线各有代表 |
| 评测 | **promptfoo**（28k）、deepeval（19.9k）、ragas（16.5k） | 从 prompt/agent 回归到 RAG 评测，都有成熟 CLI/CI 集成 |
| 可观测性 | **langfuse**（38k）、Opik（23.6k）、OpenLLMetry（7.6k） | trace、token、cost、eval 的字段设计可直接借 |
| MCP | **FastMCP**（28.9k）、mcp-use（11k）、MCP Inspector（11.4k） | 分别覆盖服务端开发、客户端集成、调试测试 |
| 后台任务 | **Apalis**（1.5k）、tokio-cron-scheduler（745） | Rust 生态里最贴近 Thalion 的后台任务/定时任务库 |

**高星 ≠ 适合**：

- Dify（162k）、n8n（213k）、Langflow（157k）是"可视化工作流平台"，不是可嵌入 Thalion 的 Agent loop；只能借产品交互与编排概念。
- Firecrawl（216k）是 AGPL-3.0，New API（53k）也是 AGPL-3.0；不能直接复制进 Apache-2.0 项目。
- Daytona（71k）已归档，AutoGen（62k）已归档（社区续作是 AG2，5.1k）；不能按"活跃项目"对待。
- vLLM（98k）、SGLang（39k）是自托管推理引擎，Thalion 走中转站，不能直接拿来用；只能借 prefix cache / KV cache 的设计思想。

---

## 1. Agent 主循环与编排

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [huggingface/smolagents](https://github.com/huggingface/smolagents) | 30,662 | Python | Apache-2.0 | 极简 code-thinking Agent；核心循环不到几个抽象 | **最适合看"最小 Agent loop"** |
| [pydantic/pydantic-ai](https://github.com/pydantic/pydantic-ai) | 21,542 | Python | MIT | 类型安全的 Agent 框架，结构化输出、依赖注入 | 借"工具参数类型化 + 可测试" |
| [langchain-ai/langgraph](https://github.com/langchain-ai/langgraph) | 45,817 | Python | MIT | 图式 Agent 编排 + checkpoint + human-in-the-loop | 最适合借"状态图/恢复"的语义 |
| [crewAIInc/crewAI](https://github.com/crewAIInc/crewAI) | 61,500 | Python | MIT | Role / Task / Crew 多 Agent 编排 | 借"角色+任务契约+结果汇总" |
| [agno-agi/agno](https://github.com/agno-agi/agno) | 43,391 | Python | Apache-2.0 | 自管理 Agent 平台，含 session / memory / tools | 看"单 Agent 平台化"的模块拆分 |
| [langgenius/dify](https://github.com/langgenius/dify) | 162,413 | Python | NOASSERTION（需核对） | 可视化 Agentic workflow / RAG 平台；借"节点+变量+工具"的产品编排模型 | 平台型，不适合嵌入 Thalion |
| [n8n-io/n8n](https://github.com/n8n-io/n8n) | 213,097 | TypeScript | NOASSERTION（fair-code） | 工作流自动化平台；借触发器、节点、错误重试的 UI 表达 | 不是 Agent loop，别照搬执行模型 |
| [langflow-ai/langflow](https://github.com/langflow-ai/langflow) | 157,101 | Python | MIT | 可视化构建/部署 Agent 与 workflow | 适合参考"普通用户如何看编排" |

**Thalion 怎么选**：先读 `smolagents` 的 loop（最小实现）、`langgraph` 的 checkpoint/state、`pydantic-ai` 的类型化工具。Dify/n8n/Langflow 只看 UI 和编排概念，不进入 `thalion-core`。

---

## 2. 上下文管理与压缩

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [headroomlabs-ai/headroom](https://github.com/headroomlabs-ai/headroom) | 81,484 | Python | Apache-2.0 | 压缩 tool output、日志、文件、RAG chunk，再送 LLM；有 library / proxy / MCP server 三种形态 | **本模块第一优先**，和 Thalion 的工具结果治理直接对应 |
| [microsoft/LLMLingua](https://github.com/microsoft/LLMLingua) | 6,944 | Python | MIT | Prompt / KV-Cache 压缩，最高 20x，有 LLMLingua-2 | 学术+工程最成熟的压缩基线 |
| [stanfordnlp/dspy](https://github.com/stanfordnlp/dspy) | 39,368 | Python | MIT | "编程 prompt"而不是手写 prompt；可做 prompt/上下文自动优化 | 不是压缩器，但适合做压缩 prompt 的自动优化 |
| [liyucheng09/Selective_Context](https://github.com/liyucheng09/Selective_Context) | 426 | Python | 无 | 选择性保留上下文，经典研究实现 | 项目老、非工程化，只读思路 |
| [JayPokale/Chisle](https://github.com/JayPokale/Chisle) | 1,313 | JavaScript | MIT | 从"简洁表达 / YAGNI / tool-output compression"三轴降 token | 小项目，但思路贴近 coding agent |
| [Context-Engine-AI/Context-Engine](https://github.com/Context-Engine-AI/Context-Engine) | 401 | Python | MIT | Agentic context compression suite（MCP） | 可看 MCP 化压缩接口 |

**Thalion 怎么选**：`headroom` 直接看它的"压缩前分级 + 压缩后质量检查"；`LLMLingua` 看压缩算法与预算控制；`DSPy` 只用于优化压缩 prompt，不引入主链路。这个模块的头部项目很少，Headroom 是唯一 80k 级的专门项目。

---

## 3. 模型适配与优化

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [BerriAI/litellm](https://github.com/BerriAI/litellm) | 64,488 | Python | MIT 核心 + enterprise 目录（GitHub 元数据 NOASSERTION） | 100+ 厂商统一为 OpenAI 格式，含 cost、guardrails、load balancing | **Provider 抽象第一参考** |
| [QuantumNous/new-api](https://github.com/QuantumNous/new-api) | 53,011 | Go | AGPL-3.0 | OpenAI / Claude / Gemini 兼容网关，模型路由、用量、成本 | 功能全，但 AGPL 不能抄代码 |
| [songquanpeng/one-api](https://github.com/songquanpeng/one-api) | 37,519 | JavaScript | MIT | 老牌 LLM API 管理与分发，单二进制 | 架构可读，活跃度下降（2026-01） |
| [Portkey-AI/gateway](https://github.com/Portkey-AI/gateway) | 13,482 | TypeScript | MIT | 1600+ LLM 路由、guardrails、fallback | 看 fallback 链与错误分类 |
| [maximhq/bifrost](https://github.com/maximhq/bifrost) | 10,211 | Go | Apache-2.0 | 高性能 AI gateway，支持 semantic caching、virtual keys、budgets、MCP | 看"网关 + 预算 + 缓存"一体设计 |
| [lm-sys/RouteLLM](https://github.com/lm-sys/RouteLLM) | 5,748 | Python | Apache-2.0 | 按成本/质量路由到不同模型 | 看路由评估方法 |
| [567-labs/instructor](https://github.com/567-labs/instructor) | 14,168 | Python | MIT | 结构化输出，重试 + schema 校验 | 工具参数校验可借 |
| [dottxt-ai/outlines](https://github.com/dottxt-ai/outlines) | 16,035 | Python | Apache-2.0 | 结构化/受限生成 | 与 instructor 二选一即可 |

**Thalion 怎么选**：`litellm` 的 provider 抽象 + 错误分类；`bifrost` 的 fallback/budget/semantic cache 组合；`instructor` 的 schema 校验与重试。New API 只读产品功能，不读代码（AGPL）。

---

## 4. Prompt 缓存与成本

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [vllm-project/vllm](https://github.com/vllm-project/vllm) | 98,192 | Python | Apache-2.0 | PagedAttention / prefix caching / 高吞吐推理 | 自托管引擎；Thalion 只借 prefix cache 设计 |
| [sgl-project/sglang](https://github.com/sgl-project/sglang) | 39,388 | Python | Apache-2.0 | RadixAttention，前缀复用是核心卖点 | 同上，不能直接接入中转站 |
| [LMCache/LMCache](https://github.com/LMCache/LMCache) | 12,569 | Python | Apache-2.0 | 独立 KV cache 层，跨请求复用 | 看 KV cache 生命周期与淘汰 |
| [zilliztech/GPTCache](https://github.com/zilliztech/GPTCache) | 8,234 | Python | MIT | 语义缓存：相似 query 复用答案 | **最接近"成本缓存"的独立项目** |
| [Helicone/helicone](https://github.com/Helicone/helicone) | 6,304 | TypeScript | Apache-2.0 | LLM 可观测 + 缓存 + 成本统计 | 看 cache hit / cost 指标定义 |
| [maximhq/bifrost](https://github.com/maximhq/bifrost) | 10,211 | Go | Apache-2.0 | gateway 内置 semantic caching、budgets | 可与模块 3 共用 |

**关键认知**：Thalion 走 OpenAI 兼容中转站，provider 侧的 prompt cache 无法自己控制；能控制的是**请求前缀稳定**和**缓存字段观测**。所以 vLLM/SGLang 只借思想；GPTCache 的语义缓存适合"工具结果/网页内容"缓存，不适合对话主链路（会破坏上下文一致性）。

---

## 5. 工具系统

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [modelcontextprotocol/servers](https://github.com/modelcontextprotocol/servers) | 92,529 | TypeScript | NOASSERTION | MCP 官方参考 server 集合（文件、Git、Fetch 等） | 看工具 schema 与错误返回 |
| [microsoft/playwright-mcp](https://github.com/microsoft/playwright-mcp) | 40,507 | TypeScript | Apache-2.0 | 浏览器自动化 MCP server | 看 browser 工具的命名/参数/结果 |
| [ComposioHQ/composio](https://github.com/ComposioHQ/composio) | 31,429 | TypeScript | MIT | 1000+ 工具包、tool search、鉴权、sandbox | **工具目录与鉴权的第一参考** |
| [browserbase/stagehand](https://github.com/browserbase/stagehand) | 26,248 | TypeScript | MIT | 网页交互 SDK（extract / act / observe） | 看网页工具的动作抽象 |
| [firecrawl/firecrawl](https://github.com/firecrawl/firecrawl) | 216,697 | TypeScript | AGPL-3.0 | 网页抓取/清洗为 LLM-ready 数据 | 产品强，但 AGPL 不能抄 |
| [e2b-dev/E2B](https://github.com/e2b-dev/E2B) | 15,129 | Python | Apache-2.0 | 安全代码执行沙箱 | 看"代码工具 + 沙箱"的边界 |
| [ArcadeAI/arcade-mcp](https://github.com/ArcadeAI/arcade-mcp) | 1,115 | Python | MIT | 自建 MCP 工具的开发框架 | 小但专注工具开发 |

**Thalion 怎么选**：工具目录看 `Composio`；浏览器工具看 `Playwright MCP` + `Stagehand`；文件/HTTP 工具的 schema 看 MCP servers。Firecrawl 只做产品参考，不能复制代码。

---

## 6. 权限、安全与沙箱

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [humanlayer/humanlayer](https://github.com/humanlayer/humanlayer) | 12,998 | TypeScript | Apache-2.0 | Human-in-the-loop：tasks / sessions / plans / reviews 的人工确认与接管 | **权限 UX 第一参考**；产品已扩展为编码 Agent 协作平台，审批只是其中一环 |
| [apache/casbin](https://github.com/apache/casbin) | 20,531 | Go | Apache-2.0 | ACL / RBAC / ABAC 授权库 | 适合做规则模型，不适合直接做 UI |
| [open-policy-agent/opa](https://github.com/open-policy-agent/opa) | 12,565 | Go | Apache-2.0 | 通用策略引擎（Rego） | 可做工作区/命令策略的形式化 |
| [superradcompany/microsandbox](https://github.com/superradcompany/microsandbox) | 9,310 | Rust | Apache-2.0 | 本地-first 微虚拟机运行时/库 | **和 Thalion Rust 技术栈最贴近的沙箱** |
| [nolabs-ai/nono](https://github.com/nolabs-ai/nono) | 5,218 | Rust | Apache-2.0 | 零信任、零配置 agent sandbox | 看本地 agent 的最小沙箱边界 |
| [deeplethe/sandstorm](https://github.com/deeplethe/sandstorm) | 6,067 | Rust | Apache-2.0 | 大规模 agent sandbox 调度 | 看 sandbox 池化/生命周期 |
| [guardrails-ai/guardrails](https://github.com/guardrails-ai/guardrails) | 7,666 | Python | Apache-2.0 | LLM 输入/输出 guardrails | 适合做内容安全，不是权限系统 |
| [NVIDIA-NeMo/Guardrails](https://github.com/NVIDIA-NeMo/Guardrails) | 7,636 | Python | NOASSERTION | 可编程安全/安全策略 | 规则 DSL 可参考 |
| [daytonaio/daytona](https://github.com/daytonaio/daytona) | 71,211 | — | 无 | 曾经最热的 AI 代码沙箱 | **已归档，不要按活跃项目选型** |
| [protectai/llm-guard](https://github.com/protectai/llm-guard) | 3,225 | Python | MIT | LLM 安全工具包 | **已归档** |

**Thalion 怎么选**：权限 UX 读 `HumanLayer`；策略模型读 `OPA`/`Casbin`；本地沙箱读 `microsandbox` + `nono`。Daytona 和 LLM Guard 只作历史参考。

---

## 7. 记忆管理

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [thedotmack/claude-mem](https://github.com/thedotmack/claude-mem) | 121,715 | TypeScript | Apache-2.0 | 跨会话持久上下文：捕获会话 → AI 压缩 → 注入下一次会话 | **最完整的"会话记忆"产品参考** |
| [mem0ai/mem0](https://github.com/mem0ai/mem0) | 70,051 | Python | Apache-2.0 | 通用 Agent 记忆层，多级 scope、ADD/UPDATE/DELETE/NONE | 记忆 API 设计第一参考 |
| [topoteretes/cognee](https://github.com/topoteretes/cognee) | 33,833 | Python | Apache-2.0 | 记忆流水线：remember / recall / improve / forget | 看"记忆生命周期" |
| [getzep/graphiti](https://github.com/getzep/graphiti) | 33,298 | Python | Apache-2.0 | 时序知识图谱，事实有有效期、可追溯 | 看"事实 + 时间 + 来源" |
| [supermemoryai/supermemory](https://github.com/supermemoryai/supermemory) | 32,057 | TypeScript | MIT | 记忆 + 上下文引擎，可本地运行 | 看 static/dynamic profile |
| [letta-ai/letta](https://github.com/letta-ai/letta) | 25,649 | — | Apache-2.0 | MemGPT 演进，memory blocks / persona / human | 看"可编辑记忆块" |
| [MemTensor/MemOS](https://github.com/MemTensor/MemOS) | 12,577 | TypeScript | Apache-2.0 | 记忆操作系统，混合检索、技能复用 | 看分层 + 检索 |
| [basicmachines-co/basic-memory](https://github.com/basicmachines-co/basic-memory) | 4,833 | Python | AGPL-3.0 | Markdown 知识图谱，本地优先 | 产品理念好，但 AGPL |
| [memodb-io/memobase](https://github.com/memodb-io/memobase) | 2,963 | Python | Apache-2.0 | 用户 profile + 时间事件 | 看用户画像 schema |
| [agiresearch/A-mem](https://github.com/agiresearch/A-mem) | 1,236 | Python | MIT | Zettelkasten 式记忆笔记 | 研究原型，工程复杂度高 |

**Thalion 怎么选**：先看 `claude-mem` 的"捕获-压缩-注入"闭环，再看 `mem0` 的记忆 API 与 `Graphiti` 的时间有效性。`basic-memory` 只借"Markdown 可读"理念，不复制代码。

---

## 8. 会话、状态与恢复

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [langchain-ai/langgraph](https://github.com/langchain-ai/langgraph) | 45,817 | Python | MIT | checkpoint + thread + 分支 + human-in-the-loop | **Agent checkpoint 第一参考** |
| [temporalio/temporal](https://github.com/temporalio/temporal) | 24,877 | Go | MIT | 持久化工作流 / 活动重试 / 恢复 | 看"durable execution"语义 |
| [triggerdotdev/trigger.dev](https://github.com/triggerdotdev/trigger.dev) | 16,872 | TypeScript | Apache-2.0 | 持久化 AI agent / 后台任务 | 看任务状态机与重试 |
| [hatchet-dev/hatchet](https://github.com/hatchet-dev/hatchet) | 8,392 | Go | MIT | 后台任务 / durable workflow 编排 | 看 worker + queue 模型 |
| [inngest/inngest](https://github.com/inngest/inngest) | 6,099 | Go | NOASSERTION | 事件驱动 workflow / step functions | 看事件溯源 |
| [restatedev/restate](https://github.com/restatedev/restate) | 4,781 | Rust | NOASSERTION | Rust 持久化执行 / 服务编排 | 与 Thalion Rust 技术栈接近 |
| [dbos-inc/dbos-transact-py](https://github.com/dbos-inc/dbos-transact-py) | 1,720 | Python | MIT | 数据库支撑的 durable workflow | 看"用 DB 做 checkpoint" |
| [apalis-dev/apalis](https://github.com/apalis-dev/apalis) | 1,525 | Rust | MIT | Rust 后台任务处理库 | 适合 Thalion 的 jobs 表/worker |

**Thalion 怎么选**：会话模型看 `LangGraph` 的 checkpoint schema；恢复语义看 `Temporal` / `Restate`；本地实现看 `Apalis`。不要引入 Temporal 这类服务端依赖，普通桌面应用不需要。

---

## 9. 文件编辑与撤销

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [cline/cline](https://github.com/cline/cline) | 72,057 | TypeScript | Apache-2.0 | IDE agent，checkpoint / restore / diff | **一键撤销第一参考** |
| [Aider-AI/aider](https://github.com/Aider-AI/aider) | 50,367 | Python | Apache-2.0 | SEARCH/REPLACE、patch、whole-file 三种编辑格式 | **编辑格式第一参考** |
| [continuedev/continue](https://github.com/continuedev/continue) | 36,620 | TypeScript | Apache-2.0 | IDE agent，diff / apply / context provider | 看编辑与上下文集成 |
| [RooCodeInc/Roo-Code](https://github.com/RooCodeInc/Roo-Code) | 24,231 | TypeScript | Apache-2.0 | 多模式 IDE agent | **已归档** |
| [ast-grep/ast-grep](https://github.com/ast-grep/ast-grep) | 16,876 | Rust | MIT | 结构化搜索/替换（AST），Rust | **适合 Thalion 的确定性编辑工具** |
| [biomejs/gritql](https://github.com/biomejs/gritql) | 4,632 | Rust | MIT | GritQL 代码查询/修改语言 | 看结构化 patch 表达 |
| [comby-tools/comby](https://github.com/comby-tools/comby) | 2,696 | OCaml | Apache-2.0 | 结构化 search & replace，支持多语言 | 看轻量结构匹配 |

**Thalion 怎么选**：Aider 的 `editblock` 作为主编辑格式；Cline 的 checkpoint 作为撤销模型；ast-grep 作为"确定性批量修改"工具。Roo-Code 只作历史参考。

---

## 10. 计划、任务与子 Agent

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [FoundationAgents/MetaGPT](https://github.com/FoundationAgents/MetaGPT) | 71,572 | Python | MIT | 角色化多 Agent（产品/架构/工程），任务分解 | 看角色与 SOP 拆解 |
| [crewAIInc/crewAI](https://github.com/crewAIInc/crewAI) | 61,500 | Python | MIT | Role / Task / Crew，任务委派与汇总 | 看任务契约 |
| [microsoft/autogen](https://github.com/microsoft/autogen) | 61,965 | Python | CC-BY-4.0 | 多 Agent 对话框架 | **已归档**；活跃续作为 AG2 |
| [ag2ai/ag2](https://github.com/ag2ai/ag2) | 5,106 | Python | Apache-2.0 | AutoGen 社区续作 | 看多 Agent 会话协议 |
| [agno-agi/agno](https://github.com/agno-agi/agno) | 43,391 | Python | Apache-2.0 | Agent 平台，含 team / workflow | 看团队协作抽象 |
| [mastra-ai/mastra](https://github.com/mastra-ai/mastra) | 30,007 | TypeScript | NOASSERTION | TypeScript Agent 框架，workflow / RAG / evals | 看 TS 生态的 API 设计 |
| [huggingface/smolagents](https://github.com/huggingface/smolagents) | 30,662 | Python | Apache-2.0 | 极简 Agent，可扩展 managed agents | 看"子 Agent 作为工具"的极简实现 |
| [camel-ai/camel](https://github.com/camel-ai/camel) | 18,086 | Python | Apache-2.0 | 多 Agent 通信 / 角色扮演 / 数据生成 | 看 agent 间消息协议 |

**Thalion 怎么选**：只看 `CrewAI` / `MetaGPT` 的任务拆解，`AG2` 的会话协议，`smolagents` 的"子 Agent 即工具"。Thalion 的 P1 只需要 todo + 计划预览，P2/M5 再做真正的子 Agent。

---

## 11. 评测与质量

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [promptfoo/promptfoo](https://github.com/promptfoo/promptfoo) | 27,998 | TypeScript | MIT | Prompt/Agent/RAG 测试、红队、CI 集成 | **Agent eval 第一参考** |
| [confident-ai/deepeval](https://github.com/confident-ai/deepeval) | 19,895 | Python | Apache-2.0 | LLM 评测框架，指标丰富 | 看指标与断言设计 |
| [vibrantlabsai/ragas](https://github.com/vibrantlabsai/ragas) | 16,539 | Python | Apache-2.0 | RAG 评测（ faithfulness / relevance 等） | RAG/检索质量参考 |
| [EleutherAI/lm-evaluation-harness](https://github.com/EleutherAI/lm-evaluation-harness) | 14,586 | Python | MIT | 模型 few-shot 评测标准框架 | 看任务适配器/可复现 |
| [THUDM/AgentBench](https://github.com/THUDM/AgentBench) | 3,842 | Python | Apache-2.0 | Agent 综合基准 | 看任务/环境/判定结构 |
| [xlang-ai/OSWorld](https://github.com/xlang-ai/OSWorld) | 3,286 | Python | Apache-2.0 | 真实电脑操作 Agent 基准 | 计算机操控评测参考 |
| [UKGovernmentBEIS/inspect_ai](https://github.com/UKGovernmentBEIS/inspect_ai) | 3,416 | Python | MIT | 轻量 eval 框架 | 适合做私域 eval |
| [huggingface/lighteval](https://github.com/huggingface/lighteval) | 2,596 | Python | MIT | 多后端 LLM 评测 | 小团队易上手 |

**Thalion 怎么选**：CI 回归用 `promptfoo` 或 `inspect_ai`；Agent 能力用 `AgentBench` / `OSWorld` 的任务格式；RAG 用 `ragas`。SWE-bench 不适合普通用户任务。

---

## 12. 可观测性与成本

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [langfuse/langfuse](https://github.com/langfuse/langfuse) | 38,212 | TypeScript | MIT 核心 + ee 目录（GitHub 元数据 NOASSERTION） | trace / eval / prompt 管理 / OTel 原生 | **字段模型第一参考** |
| [comet-ml/opik](https://github.com/comet-ml/opik) | 23,566 | Java | Apache-2.0 | LLM/Agent tracing、eval、dashboard | 看 trace + eval 一体设计 |
| [Arize-ai/phoenix](https://github.com/Arize-ai/phoenix) | 12,538 | Python | NOASSERTION | AI observability / evaluation | 看 span 与数据集 |
| [traceloop/openllmetry](https://github.com/traceloop/openllmetry) | 7,564 | Python | Apache-2.0 | OpenTelemetry GenAI 语义约定实现 | **Trace 字段最值得照抄** |
| [Helicone/helicone](https://github.com/Helicone/helicone) | 6,304 | TypeScript | Apache-2.0 | LLM 可观测 + 成本 + 缓存 | 看成本/缓存指标 |
| [AgentOps-AI/agentops](https://github.com/AgentOps-AI/agentops) | 5,985 | Python | MIT | Agent 监控、成本、benchmark | 看 Agent 级指标 |

**Thalion 怎么选**：Trace schema 看 `OpenLLMetry`；产品字段看 `Langfuse`；成本/缓存看 `Helicone`。不要引入完整平台，按字段模型自建 SQLite 即可。

---

## 13. MCP 与扩展

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [modelcontextprotocol/servers](https://github.com/modelcontextprotocol/servers) | 92,529 | TypeScript | NOASSERTION | MCP 官方参考 server | 看 server 能力/工具 schema |
| [PrefectHQ/fastmcp](https://github.com/PrefectHQ/fastmcp) | 28,873 | Python | Apache-2.0 | Pythonic MCP server/client 框架 | **MCP 开发第一参考** |
| [modelcontextprotocol/inspector](https://github.com/modelcontextprotocol/inspector) | 11,426 | TypeScript | NOASSERTION | MCP server 调试/测试工具 | 看协议握手与测试方式 |
| [mcp-use/mcp-use](https://github.com/mcp-use/mcp-use) | 11,051 | TypeScript | MIT | 全栈 MCP App / MCP client | 看客户端集成 |
| [open-webui/mcpo](https://github.com/open-webui/mcpo) | 4,436 | Python | MIT | MCP → OpenAPI 代理 | 看代理层设计 |
| [sparfenyuk/mcp-proxy](https://github.com/sparfenyuk/mcp-proxy) | 2,853 | Python | MIT | stdio ↔ Streamable HTTP 代理 | 看传输桥接 |
| [stacklok/toolhive](https://github.com/stacklok/toolhive) | 2,370 | Go | Apache-2.0 | 企业级 MCP server 运行/管理 | 看 server 生命周期 |
| [docker/mcp-gateway](https://github.com/docker/mcp-gateway) | 1,661 | Go | MIT | Docker MCP 网关 | 看容器化 MCP |

**Thalion 怎么选**：服务端开发看 `FastMCP`；测试看 `Inspector`；客户端/工具商店看 `mcp-use` 与 `ToolHive`。`rmcp` 仍作为 Rust 底层库。

---

## 14. 后台任务、托盘与定时任务

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [temporalio/temporal](https://github.com/temporalio/temporal) | 24,877 | Go | MIT | 持久化工作流 / 任务重试 | 服务端，重；只借语义 |
| [triggerdotdev/trigger.dev](https://github.com/triggerdotdev/trigger.dev) | 16,872 | TypeScript | Apache-2.0 | 持久化 AI agent / 后台任务 | 看任务状态机 |
| [hatchet-dev/hatchet](https://github.com/hatchet-dev/hatchet) | 8,392 | Go | MIT | 后台任务编排 | 看 queue/worker |
| [inngest/inngest](https://github.com/inngest/inngest) | 6,099 | Go | NOASSERTION | 事件驱动 step functions | 看事件重放 |
| [restatedev/restate](https://github.com/restatedev/restate) | 4,781 | Rust | NOASSERTION | Rust durable execution | 与 Rust 栈接近 |
| [apalis-dev/apalis](https://github.com/apalis-dev/apalis) | 1,525 | Rust | MIT | Rust 后台任务库 | **Thalion 最直接可用** |
| [mvniekerk/tokio-cron-scheduler](https://github.com/mvniekerk/tokio-cron-scheduler) | 745 | Rust | Apache-2.0 | Tokio cron 调度 | **定时任务最直接可用** |

**Thalion 怎么选**：`Apalis` + `tokio-cron-scheduler` 足够实现 P1 的 jobs/定时任务；Temporal/Trigger 只借状态机与重试语义。托盘用 Tauri 2 原生 tray，不需要第三方框架。

---

## 15. i18n 与首次引导

| 项目 | Stars | 语言 | 许可证 | 模块定位与可借鉴 | 备注 |
|---|---:|---|---|---|---|
| [nilbuild/driver.js](https://github.com/nilbuild/driver.js) | 27,337 | TypeScript | MIT | 轻量引导/聚焦库 | **首次引导最直接参考** |
| [usablica/intro.js](https://github.com/usablica/intro.js) | 23,466 | TypeScript | NOASSERTION | 用户引导 tour | 老牌，体积小 |
| [shipshapecode/shepherd](https://github.com/shipshapecode/shepherd) | 13,844 | JavaScript | NOASSERTION | 引导 tour 框架 | 功能全，需核许可 |
| [i18next/i18next](https://github.com/i18next/i18next) | 8,674 | JavaScript | MIT | JS i18n 标准库 | 前端 i18n 第一选择 |
| [gilbarbara/react-joyride](https://github.com/gilbarbara/react-joyride) | 7,903 | TypeScript | MIT | React 导览 | React UI 可用 |
| [lingui/js-lingui](https://github.com/lingui/js-lingui) | 5,942 | TypeScript | MIT | 可读、自动化的 JS i18n | 与 i18next 二选一 |
| [tolgee/tolgee-platform](https://github.com/tolgee/tolgee-platform) | 4,168 | TypeScript | NOASSERTION | 翻译管理平台 | 团队协作时再用 |
| [projectfluent/fluent-rs](https://github.com/projectfluent/fluent-rs) | 1,387 | Rust | Apache-2.0 | Rust Fluent 实现 | Rust 侧 i18n 可选 |
| [longbridge/rust-i18n](https://github.com/longbridge/rust-i18n) | 693 | Rust | MIT | Rust i18n crate | 轻量，适合 Thalion |

**Thalion 怎么选**：前端 `i18next` + Rust `rust-i18n`（或 Fluent）；首次引导 `driver.js` + 自定义步骤，不需要引入重型 tour 框架。PRD 的三步引导建议保持 3 步，不要被 tour 库带着加步骤。

---

## 16. 按星数分层的速查表

| 层级 | 代表项目 | 说明 |
|---|---|---|
| 100k+ | n8n、Firecrawl、Dify、Langflow、claude-mem | 平台/数据/记忆类热度最高，但很多不是库 |
| 30k–100k | Headroom、LangGraph、CrewAI、Agno、smolagents、mem0、Graphiti、Langfuse、MCP servers、Playwright MCP、Composio | 多数是"可直接读源码"的成熟项目 |
| 10k–30k | PydanticAI、LiteLLM、Portkey、Bifrost、Opik、promptfoo、deepeval、FastMCP、mcp-use、HumanLayer | 模块专用项目的主战场 |
| 1k–10k | microsandbox、nono、sandstorm、GPTCache、LMCache、Apalis、rust-i18n、ast-grep | 小而专，适合精读 |

> 热度只是入口。Thalion 的筛选标准应是：**是否解决同一个问题、许可证是否兼容、维护是否活跃、代码量是否能在 2 周内读懂**。

---

## 17. 给 Thalion 的阅读顺序（按模块）

如果只读 10 个项目，按这个顺序：

1. `headroomlabs-ai/headroom` — 上下文压缩/工具结果治理（模块 2）。
2. `langchain-ai/langgraph` — 单 Agent 编排与 checkpoint（模块 1/8）。
3. `smolagents` — 最小 Agent loop（模块 1）。
4. `thedotmack/claude-mem` — 会话记忆闭环（模块 7）。
5. `ComposioHQ/composio` — 工具目录/鉴权/tool search（模块 5）。
6. `humanlayer/humanlayer` — 人工审批（模块 6）。
7. `microsandbox` 或 `nono` — Rust 本地沙箱（模块 6）。
8. `BerriAI/litellm` — provider 抽象（模块 3）。
9. `promptfoo` — eval/CI（模块 11）。
10. `FastMCP` — MCP 服务端/客户端（模块 13）。

---

## 18. 许可证与归档提醒

| 项目 | 风险 |
|---|---|
| `QuantumNous/new-api` | AGPL-3.0，不能直接复制代码进 Apache-2.0 项目 |
| `firecrawl/firecrawl` | AGPL-3.0，只读产品与 API 设计 |
| `basicmachines-co/basic-memory` | AGPL-3.0，只借理念 |
| `microsoft/autogen` | 已归档；用 `ag2ai/ag2`（Apache-2.0）作为活跃参考 |
| `daytonaio/daytona` | 已归档，不能按活跃项目选型 |
| `protectai/llm-guard` | 已归档 |
| `RooCodeInc/Roo-Code` | 已归档 |
| `langgenius/dify`、`n8n-io/n8n`、`FlowiseAI/Flowise`、`mastra-ai/mastra`、`Arize-ai/phoenix`、`inngest/inngest`、`restatedev/restate`、`tolgee/tolgee-platform`、`usablica/intro.js`、`shipshapecode/shepherd`、`modelcontextprotocol/servers` | API 返回 NOASSERTION，使用前必须看实际 LICENSE |
| `langfuse/langfuse`、`BerriAI/litellm` | GitHub 元数据为 NOASSERTION；核心目录是 MIT，`ee/` / enterprise 目录单独许可，只借鉴核心目录 |

---

## 19. 与上一份报告的关系

- `docs/agent-modules-research.md`：回答"具体怎么实现"——Codex/OpenCode/Gemini 等旗舰项目的代码路径、关键函数、可落地的算法与参数。
- `docs/agent-modules-hot-projects.md`（本文）：回答"每个模块看哪个项目"——按模块的垂直热门项目、star、许可证、可借鉴点。
- 建议用法：先用本文锁定 2–3 个垂直项目，再回到上一份报告查对应模块的代码级实现；不要把两者混成一份"项目大全"。

