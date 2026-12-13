# 泰然 Thalion PRD v1.3

## 第一次用泰然整理文件

一位经常收集活动材料的办公室用户，手里有一个可用的模型服务地址和 Key。照片、PDF 和文字说明都堆在同一个文件夹里。她想按类型归档，也想在归错时把文件恢复原位。

她安装桌面版、接入模型，选择这个文件夹，点“按类型整理文件”。泰然列出要移动的文件和目标目录，等她确认后再动手。她可以拒绝并保留原样。整理成功后，她能在文件夹中找到原来的每份材料，在结果页看到移动清单和“撤销整理”。点击撤销，原文件回到原位。

M0 用 CLI 验证整理和恢复，M2 邀请首次使用桌面版的用户完成同一任务。三分钟的起止点和测试材料见[首次引导验收](docs/spec/i18n-onboarding.md)。模块边界见[规格索引](docs/spec/README.md)。决策优先级为 ADR、PRD、模块规格。

## 1. 已确认的决策

| 项目 | 决定 |
|---|---|
| 项目名 | 泰然 / Thalion（英文仓库和包名用 `thalion`） |
| 许可证 | Apache-2.0 |
| 技术栈 | Rust + Tauri 2，界面用 React + TypeScript |
| 平台 | macOS、Windows、Linux；macOS 优先开发 |
| 默认接入 | 中转站（OpenAI 兼容协议，Base URL + Key） |
| 语言 | 中英双语，同等优先级 |
| 目标用户 | 普通用户，体验越简单越好 |
| 其他 | 通用定位、开源、v1 不支持本地模型 |

## 2. 默认中转站的设计

"中转站"指用户填一个 Base URL 和一个 Key，就能调用各种模型。它和 OpenAI 兼容 Provider 正好对应，技术上最省事。

- **默认接入方式**：首次启动只要求填两项：**中转站地址**和 **API Key**。
- **不在代码里写死某个第三方中转站。**
  - 开源项目内置推荐某一家，会有信任和商业纠纷风险。
  - 中转站倒闭或跑路会连累整个项目。
  - 做法是留一个"服务商"下拉框："自定义中转站"（默认）、Anthropic 官方、OpenAI 官方、Gemini 官方。以后加预设只改配置文件。
- **模型列表自动拉取**：填完后调用 `/v1/models`，让用户从列表里选。默认选第一个可用的主流模型。列表最多显示 8 个，可搜索，也可手填。
- **模型能力表**：每个模型记录上下文窗口、最大输出、是否支持工具调用、流式、thinking、图片/PDF 输入、提示缓存、阶梯收费的档位（附录 E）。来源依次为：内置配置 → 自检结果 → 用户手动覆盖。上下文管理、缓存策略和降级都读这张表。
- **连接测试**：点一次"测试连接"，成功显示绿色对勾，失败用中文或英文说清原因（地址错、Key 无效、余额不足、超时），并给出下一步动作。
- **兼容性自检（四项）**：连接时发小测试，检查 **工具调用、流式输出、长上下文、提示缓存**。不支持的项在界面上降级并提示，例如不支持工具调用时只提供对话模式。
- **安全提示（P0）**：中转站能看到发给模型的全部内容，包括普通文件内容和命令结果。设置页和首次引导用一句话说清楚。工具拒绝访问标记为敏感的路径（密钥文件、`.env`、SSH 目录）。
- **费用显示**：v1 只显示 **token 用量与缓存命中率**。金额只在 provider 返回明确价格时才显示，不按公开价估算，避免误导。

详细规格见 [docs/spec/providers.md](docs/spec/providers.md)。

## 3. "普通用户越简单越好"的产品原则

1. **三步上手**：选语言 → 填地址和 Key → 选一个工作文件夹。完成后直接进入对话。
2. **默认安全，规则明确**：
   - 文件工具只能访问用户选的工作文件夹（路径白名单）。
   - 工作区内普通文件可读，内容可按任务需要发给所选模型。访问工作区外用户文件和敏感文件的请求直接拒绝。写入、移动、删除、执行命令和工具联网需要确认，危险操作逐次确认。
   - macOS 命令有一项系统启动例外。获准的命令及其子进程可以看到磁盘根目录 `/` 的一级条目名，包括用户自定义的名称。名称可能随命令输出返回所选模型。读取条目内容仍须符合[命令沙箱白名单](docs/spec/permissions.md#命令沙箱adr-0009)。
   - 确认用大白话，例如"泰然想删除 3 个文件，是否允许？"。原始命令点"详情"才展开。
   - 权限只在工具执行前判定，由唯一的 `PermissionService` 负责；MCP server 自带的权限声明不被信任。
3. **高级功能默认隐藏**：MCP 配置、提示词编辑、沙箱策略、Trace 细节都放在"高级"里。
4. **用结果语言，不用技术语言**：任务完成后给一段"我做了什么、改了哪些文件、用了多少 token、怎么撤销"。
5. **一键撤销**：内置文件工具在改动前建立恢复点，普通文件夹也能按任务或按文件恢复。命令、上传和外部服务产生的副作用可能无法恢复，确认框和结果页都要标明。首次整理全程使用可撤销的文件移动。
6. **错误提示都是下一步动作**，例如"Key 无效，点此重新填写"，而不是错误码。
7. **紧急停止**始终在窗口和托盘里可见。

详细规格见 [docs/spec/permissions.md](docs/spec/permissions.md)（权限、白名单、撤销）和 [docs/spec/i18n-onboarding.md](docs/spec/i18n-onboarding.md)（三步引导）。

## 4. 双语要求

- 界面语言默认跟随系统，首次引导可手动选。检测顺序：用户设置 → 系统 locale → 英文兜底。
- 所有界面文本从第一天起走 i18n 资源文件（zh-CN、en），代码里不允许写死文案。前端用 `i18next`，Rust 侧用 `rust-i18n`。
- key 按命名空间组织：`common / onboarding / settings / errors / tools`。英文同步加载作为兜底，其他语言懒加载，加载失败回退英文。
- **CI 检查 zh-CN 与 en 的 key 集合一致**，缺失即失败。
- 可选：允许用户自定义语言包目录。
- 模型使用的 System Prompt 默认英文，并追加"用用户界面语言回复"的指令。
- 文档同步：README、使用指南、SECURITY.md 都有中英文版本。

详细规格见 [docs/spec/i18n-onboarding.md](docs/spec/i18n-onboarding.md)。

## 5. 功能优先级

| 优先级 | 功能 |
|---|---|
| P0 · M0 | Agent 循环、工作区白名单、权限与确认、文件读取/写入/移动与列目录、命令工具、文件备份与撤销。中转站连接及四项自检、脱敏日志与调用 span、CLI 中英确认。用 CLI 跑通首次整理。 |
| P0 · M1 | 完整模型能力表、官方 Provider（OpenAI 沿用兼容协议，新增 Anthropic 和 Gemini）、上下文预算与压缩、缓存、usage 与 Trace 持久化。工具结果分级在 M0 随内置工具交付，M1 接入上下文预算。内置 HTTP 与网页读取工具经联网确认后可用。 |
| P0 · M2 | 桌面首次引导、双语界面、确认弹窗、整理结果与撤销、token 看板、诊断包、MCP Client。首次验收桌面三分钟体验。 |
| P0 · M3 | MCP 工具商店 UI。用户通过开关连接服务，工具调用按权限规则审批。 |
| P1 | 记忆系统（P1.1 / P1.2，见 5.3）；后台任务与托盘；定时任务；通知；预算上限；计划预览 |
| P2 | 子 Agent、动态界面、计算机操控、Agent 自建工具 |

### 5.1 上下文管理（P0，拆为三个子项）

1. **预算与阈值**
   - 每次请求前估算：system + tools + 历史 + 本轮输入 + 输出预留。
   - 距硬上限 ≤ 60k token 时后台预压缩；超软阈值自动压缩；超硬上限阻塞，压缩后再发。
   - 验收：**最简问答（"你好"）的输入 token ≤ 8k**。工具 schema 是最大的固定开销，必要时只下发 `tool_search`。
2. **压缩与续接**
   - 压缩生成结构化摘要（目标、已完成、改过的文件、未完成事项、关键决定），保留最近几轮原文。
   - 压缩后产生新的上下文窗口 ID，从新窗口重建缓存，不重复计算压缩前的 token。
   - 运行中的后台任务信息必须带进压缩摘要。
3. **工具结果治理**
   - 普通工具结果在 16 KiB 内完整展示。超过 2 KiB 同时保存会话内脱敏附件，超过 16 KiB 展示读取入口。文件和目录按页读取，网页内容只在当前任务临时使用。
   - 工具结果进入历史后 append-only，不在中间插入或改写，保证前缀缓存命中。

### 5.2 缓存策略

- 前缀顺序固定：system（静态）→ tools（按名称全局稳定排序）→ 项目记忆文件 → 历史 → 本轮输入 → 动态环境（时间、工作区状态只放尾部）。
- Anthropic：最多 4 个 `cache_control` 断点；OpenAI：稳定的 `prompt_cache_key`；Gemini：隐式缓存，不显式打标。

5.1、5.2 的详细规格见 [docs/spec/context.md](docs/spec/context.md)。

### 5.3 记忆系统（P1，分两步）

- **P1.1 显式记忆 + 项目记忆文件**：用户说"记住…"时写入；项目根目录的 `THALION.md` / `AGENTS.md` 自动读取（≤ 4KB）。召回用关键词 / FTS5，注入 ≤ 800 token。
- **P1.2 自动抽取**：任务结束后异步抽取候选，先进 `.inbox`，**用户确认后才能注入**。抽取时过滤 Key、密码、令牌等敏感字段。
- 记忆可查看、编辑、删除；用户随时可关闭自动抽取。

详细规格见 [docs/spec/memory.md](docs/spec/memory.md)。

### 5.4 MCP（P0，拆为两条交付）

- **MCP Client（M2）**：基于 `rmcp`。连接、工具发现、调用；每个 server 一个连接池条目。
- **工具商店 UI（M3）**：用户通过“启用邮件”“启用日历”等开关批准连接服务。具体工具调用仍经权限判定。
- **工程验收**：
  - 子进程 MCP server 有 Drop 时 kill、超时和重启退避，**退出后无僵尸进程**。
  - 工具目录按 server + version 缓存，冷启动先读缓存再后台刷新。
  - **OAuth 凭据存 keyring**，不写 SQLite 明文、不进日志；切换账号时清理私有缓存。
  - 工具名加 server 前缀，并参与全局稳定排序，避免冲突和缓存抖动。

详细规格见 [docs/spec/mcp.md](docs/spec/mcp.md)。

### 5.5 可观测性与成本

- 每轮一条 usage 记录：input、cached_input、cache_write_input、output、reasoning_output、total、model、provider、session_id。同时记录本地估算和 provider 实际值，并标注差异。
- 每次模型调用一个 span，每次工具调用一个子 span（名称、起止时间、状态、错误类型、token、是否命中缓存）。
- **日志默认脱敏**：API Key、环境变量、`.env`、SSH 路径、工作区外路径；不记录完整 prompt 和完整文件内容。
- 用户可**一键导出诊断包**（不含文件内容），方便反馈问题。
- M2 起提供 token 看板，按会话、任务、模型汇总。

详细规格见 [docs/spec/telemetry.md](docs/spec/telemetry.md)。

### 5.6 后台任务、托盘与定时任务（P1）

- 新建 `jobs` 表（id、kind、status、progress、payload、result、error、created_at），单进程调度器。
- 后台任务可取消、可查看，完成时通知。
- **应用退出后任务暂停**，下次启动时提示是否继续；定时任务只在应用运行时触发，不承诺系统级定时（M4 以后再考虑）。

详细规格见 [docs/spec/jobs.md](docs/spec/jobs.md)。

### 5.7 循环上限

每轮检查步数、时长、任务等效 token 和重复调用。触限即停止并通知用户，下一任务通过动态环境告知模型。用量看板保留服务商上报的原始计数。

## 6. 技术架构

Rust + Tauri 2，`thalion-core` 作为独立 crate，不依赖 Tauri，可单独做成 CLI。存储用 SQLite（`rusqlite`，WAL 模式）加 `sqlite-vec`。密钥用 `keyring`。日志用 `tracing`，字段参考 OpenTelemetry GenAI 语义约定。工具协议用 `rmcp`。工程用 Cargo workspace + pnpm，GitHub Actions 跑三平台矩阵。

建议的仓库结构：

```
thalion/
├── crates/
│   ├── thalion-core/      # 循环、上下文、权限、记忆、jobs、telemetry
│   ├── thalion-providers/ # Anthropic / OpenAI 兼容 / Gemini，能力表与自检
│   ├── thalion-tools/     # 内置工具
│   ├── thalion-mcp/       # McpManager：连接池、工具目录缓存、OAuth、子进程生命周期
│   └── thalion-cli/       # M0 的命令行入口
├── apps/desktop/          # Tauri 2 + React
├── evals/                 # 评测任务集
├── docs/{zh,en}/
└── LICENSE  README.md  SECURITY.md  CONTRIBUTING.md
```

主要数据表：`sessions`、`messages`、`events`、`tool_calls`、`checkpoints`、`usage_records`、`jobs`、`memories`。字段以 [docs/contracts/schema.sql](docs/contracts/schema.sql) 为准；spec 中标"提议"的字段在改契约前不实现。

## 7. 请求生命周期

```
用户输入
  │
[1] 会话恢复 / 事件追加            sessions + messages + events（SQLite WAL）
[2] 记忆召回（P1）                 关键词/FTS5 或向量 Top-K，≤800 token
[3] 上下文组装                     system → tools（稳定排序）→ 项目记忆 → 历史 → 本轮 → 动态环境
[4] 预算检查                       预压缩 / 自动压缩 / 阻塞压缩
[5] 缓存策略                       按 provider 打断点或设置 cache key
[6] Provider 请求 → 流式 → usage   记录 input / cached / cache_write / output / reasoning
  ├── 纯文本 → [10]
  └── tool_call
[7] 工具审批（PermissionService）  越界或敏感路径拒绝 / 普通文件只读放行 / 文件改动、命令及联网确认 / 危险操作逐次确认
[8] 工具执行                       只读可并行；内置文件工具改动前建立恢复点；写入和命令按资源串行；结果分级入库
[9] 回到 [3]                       每轮检查步数、时长、token、重复调用
[10] 任务完成                      用户摘要 → 记忆候选进 .inbox（P1）→ usage + trace → 按已有恢复点提供撤销入口
```

关键点：

- 缓存命中的前提是前缀稳定，历史 append-only。
- 压缩会主动失效一次缓存，这是预期行为。
- 权限发生在工具执行前，不在模型调用前：模型可以提议任何工具，执行前必须过 `PermissionService`。
- 记忆写入发生在任务结束后，不阻塞主循环。

## 8. 里程碑

| 阶段 | 周期 | 交付 |
|---|---|---|
| M0 | 第 1~2 周 | macOS 上的 Rust CLI：循环、中转站接入（连接测试 + 四项兼容性自检）、文件和命令工具、路径白名单与审批、命令在 macOS Seatbelt 沙箱中执行（ADR 0009）、脱敏日志、可撤销的文件整理；开源骨架（Apache-2.0、CI、gitleaks、cargo-deny、双语 README） |
| M1 | 第 3~5 周 | 上下文管理三子项、缓存策略、SQLite 全表、usage 与 Trace、Eval 集、Anthropic 和 Gemini 官方接入、模型能力表、HTTP 与网页读取 |
| M2 | 第 6~9 周 | Tauri UI、三步引导、双语界面（含 CI key 检查）、确认弹窗、任务详情与撤销、token 看板、**MCP Client**、诊断包导出；CI 跑通三平台构建 |
| M3 | 第 10~14 周 | **MCP 工具商店 UI**、记忆 P1.1（P1.2 视进度）、后台任务与托盘、通知、计划预览 |
| M4 | 第 15~18 周 | Windows 和 Linux 手测、签名与公证、自动更新、文档站、公开内测 |
| M5 | 之后 | 子 Agent、动态界面、计算机操控、Agent 自建工具 |

v1 采用直接下载安装包的分发方式，不要求上架 App Store。macOS 仍需 Developer ID 签名与公证，Windows 仍需 Authenticode 签名，用于通过 Gatekeeper 和 SmartScreen 并保护安装包完整性。自动更新包单独签名。

## 9. 成功指标

- M2 起，已备好地址、Key 和安装包的新用户，从开始安装到正确整理 5 个样例文件并看到撤销入口 **≤ 3 分钟**。测试员现场记录，包含连接测试、模型等待和用户确认的用时。
- 首次引导完成率 ≥ 90%，分子为独立完成三步并进入对话的人数，分母为开始引导的人数。内测手工统计。
- **Eval 按任务类别定义通过标准**（文件整理、文档编辑、信息检索、命令执行、代码修复等），每类有明确的判定脚本或 oracle；v1 总体通过率 ≥ 90%。
- **压缩后任务成功率不低于未压缩时的 90%**。
- 最简问答输入 token ≤ 8k。
- 危险操作 100% 经用户确认，零越权访问。
- MCP 子进程零残留。
- 安装包 < 30 MB。

Eval 分层、规模（M0 10 个 → M1 20–30 个 → M2 50+ 个）和判定方式见 [docs/spec/evals.md](docs/spec/evals.md)。

## 10. 风险

| 风险 | 应对 |
|---|---|
| 中转站质量参差、可能偷换模型或泄露内容 | 隐私提示、官方 Provider 作为备选、敏感文件默认不外发 |
| 工具调用在中转站上不稳定 | 四项兼容性自检、能力表降级、Eval 覆盖中转站场景 |
| 工具 schema 和 MCP 工具过多，空载成本高 | 8k 空载验收、`tool_search` 按需下发、稳定排序保缓存 |
| 自动记忆污染上下文 | 分两步上线，候选先进 `.inbox`，用户确认才注入 |
| MCP server 返回恶意工具描述 | 一律走 Thalion 权限层，不信任 server 自带声明 |
| 借鉴代码的许可证问题 | 见附录 A 的许可证提醒 |
| 项目名重名 | 发布前查 GitHub、域名、商标 |
| macOS 的 Developer ID 与公证需要 Apple Developer Program，约 99 美元/年 | 早点申请，这项费用与 App Store 上架无关 |
| 你不写代码，PR 审查压力 | PR 必须通过 CI 和 Eval，并让 Claude 协助审查 |

## 附录 A：参考仓库与许可证

可直接借鉴代码（Apache-2.0 / MIT）：

| 模块 | 参考 |
|---|---|
| 事件协议、沙箱、压缩、usage | `openai/codex`（Rust，Apache-2.0） |
| 缓存策略、压缩模板、provider 层 | `anomalyco/opencode`（MIT） |
| 上下文处理管道、记忆门控、evals | `google-gemini/gemini-cli`（Apache-2.0） |
| 工具 schema 稳定排序、压缩阈值、i18n、首次接入 | `QwenLM/qwen-code`（Apache-2.0） |
| checkpoint 恢复、Memory Bank | `cline/cline`（Apache-2.0） |
| Rust agent、provider 管理 | `aaif-goose/goose`（Apache-2.0） |
| condenser 管道、事件投影 | `OpenHands/software-agent-sdk`（MIT） |
| SQLite checkpoint schema | `langchain-ai/langgraph`（MIT） |
| 记忆增删改、敏感字段过滤 | `mem0ai/mem0`（Apache-2.0）、`letta-ai/letta-code`（Apache-2.0） |
| MCP 客户端、子进程、响应缓存 | `modelcontextprotocol/rust-sdk`（Apache-2.0 / MIT 过渡中） |
| usage / trace 字段 | `langfuse/langfuse` 核心目录（MIT） |
| 评测 | `SWE-bench/SWE-bench`、`harbor-framework/terminal-bench-1` |

**许可证提醒**

- `charmbracelet/crush` 是 FSL-1.1-MIT（非 OSI），**不能复制代码**，只能读设计后重写。
- `anthropics/claude-code` 无仓库许可证，**不能引用代码**，只能参考公开行为与文档。
- `langfuse/langfuse`、`BerriAI/litellm` 的 `ee/` / enterprise 目录单独许可，只借鉴核心目录。
- `modelcontextprotocol/rust-sdk` 使用前核对具体版本的 LICENSE。

完整清单（star、活跃度、代码路径）见 `docs/agent-modules-hot-projects.md`。

## 附录 B：本版修订记录（相对 v1.0）

1. MCP 拆为 Client（M2）+ 工具商店 UI（M3），均为 P0。
2. 子 Agent 从 P1 调为 P2，与 M5 一致；P1 保留计划预览。
3. 安全前移：M0 路径白名单 + 命令确认，M3 接 Seatbelt。
4. 上下文管理拆为预算与阈值、压缩与续接、工具结果治理，并加 8k 空载验收。
5. 模型接入增加能力表，自检扩为四项（含缓存）。
6. 权限规则改为可执行表述。
7. 撤销明确不依赖 Git。
8. 记忆拆为 P1.1 / P1.2，自动抽取先进 `.inbox`。
9. 成功指标细化 Eval 分类标准与压缩后成功率。
10. 新增可观测性、后台任务、MCP 工程验收、i18n CI 检查、请求生命周期与参考仓库附录。

## 附录 C：v1.2 修订记录（相对 v1.1）

1. 新增 `docs/spec/` 目录：providers、context、permissions、telemetry、memory、mcp、jobs、i18n-onboarding、evals 九份模块规格，吸收三份调研报告里的具体参数、边界和禁止事项。
2. PRD 正文不变，各章末尾加"详细规格见…"链接。
3. 明确优先级：ADR > PRD > spec；数据表以 `docs/contracts/schema.sql` 为准。
4. Eval 规模写明：M0 10 个 → M1 20–30 个 → M2 50+ 个。
5. 契约与调研不一致处（`usage_records.turn`、记忆扩展表、FTS 分词、jobs 状态约束）记入 `docs/tasks/PROGRESS.md` 待办，不擅自改契约。

## 附录 D：ADR 0009 带来的修订（v1.3 补丁）
1. macOS Seatbelt 沙箱从 M3 提前到 M0：命令一律在沙箱中执行，沙箱无法启动就拒绝。P1 列表与 M3 中相应删去。
2. 附录 B 第 3 条（M3 接 Seatbelt）是 v1.1 时的记录，保留原文，以本条为准。

## 附录 E：上下文预算与阶梯收费带来的修订（v1.3 补丁，2026-12-06 用户确认）

1. 模型能力表增加"阶梯收费的档位"：上下文超过该档位后输入价格变贵的型号，压缩阈值默认取这个档位；没有阶梯的型号仍按窗口的 80%。
2. 硬上限定为窗口的 95%，所有型号统一。
3. 发送时回答的上限取"模型最大输出"和"窗口减去本次估算输入"中较小的那个，保证请求不超出窗口。
4. 细则见 `docs/spec/context.md`、`docs/spec/providers.md`，契约见 `docs/contracts/core-traits.md`。
