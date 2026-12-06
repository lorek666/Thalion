# 进度

当前里程碑：M0
当前优先事项：M0-T05a 文件工具（读、列目录、写、编辑、移动）。M0-T04 PermissionService 与工作区白名单已完成并合并。

PRD v1.3 已明确桌面首个整理任务、三分钟计时口径与 P0 分期。T02 对照权限行为表确认契约，T05a/T06 验收可撤销的移动，T09 用同一组文件验证 CLI；桌面实测安排在 M2。

| 任务 | 状态 | PR |
|---|---|---|
| M0-T01 仓库骨架与 CI | 已合并，含复审修复 | [#1](https://github.com/lorek666/Thalion/pull/1) `c4052ba`；补充 [#2](https://github.com/lorek666/Thalion/pull/2) `f7a3c0a`（固定 Node 版本）、[#3](https://github.com/lorek666/Thalion/pull/3) `4dc15b0`（忽略插件目录）、[#4](https://github.com/lorek666/Thalion/pull/4) `9e61745`（CI 的 action 升级到 Node 24），均已 squash 合并（2026-12-05）。复审修复 [#6](https://github.com/lorek666/Thalion/pull/6) `646e3b3` 修正夹具漏扫、三项 Eval 误判和公开文档，合并提交 `e3e45a8`。七项 CI 检查通过，见 [CI 记录](https://github.com/lorek666/Thalion/actions/runs/47469941209)。主分支保护和私密漏洞报告已生效。 |
| M0-T02 核心契约（trait 与类型） | 已完成；补救 PR #7 独立复审通过并合并 | [#5](https://github.com/lorek666/Thalion/pull/5) `be5b22e` 合并为 `5d99ea1`；补救 PR [#7](https://github.com/lorek666/Thalion/pull/7) 含提交 `40aef8a`、`058fd41`，于 2026-12-05 squash 合并为 `20921b48`。路径摘要碰撞已修复，三平台及全部七项 CI 通过。六处契约差异和审批结论见[核心契约](../contracts/core-traits.md#M0-T02-审批记录)。 |
| M0-T03 中转站 Provider、连接测试与自检 | 已完成；独立复审通过并 squash 合并 | PR [#9](https://github.com/lorek666/Thalion/pull/9)，最终提交 `3d1cfd8`，于 2026-12-06 squash 合并为 `d6835c5`；七项 CI 检查通过。 |
| M0-T04 PermissionService 与工作区白名单 | 已完成；并发审批修复经独立复审通过并合并 | [#10](https://github.com/lorek666/Thalion/pull/10) 最终 head `c83c0b8`，于 2026-12-06 squash 合并为 `dcff8a0`。 |
| M0-T05a 文件工具（读、列目录、写、编辑、移动） | 未开始；下一项 | |
| M0-T05b 命令工具与沙箱（ADR 0009） | 未开始 | |
| M0-T06 文件备份与撤销 | 未开始 | |
| M0-T07 Agent 循环与循环上限 | 未开始 | |
| M0-T08 脱敏日志 | 未开始 | |
| M0-T09 CLI 与首批 Eval | 未开始 | |

## M1 计划（已拆分，T01 待审）

2026-12-06 把 PRD 的 M1 目标拆成 18 个任务，另有 1 个待用户确认的后续小任务（T19），任务说明、依赖图、并行时的文件冲突和开工前要定的事见 [M1.md](M1.md)。**M1 只开了 T01**（PR #12 待审，未合并），其余任务未开工，什么时候开工由用户决定。M0 的当前任务和状态以上表为准，这次没有改动。

| 任务 | 标题 | 前置（M1） | 必须等的 M0 任务 | 状态 |
|---|---|---|---|---|
| M1-T01 | 模型能力表：数据、优先级、用户覆盖接口 | 无 | 无 | 开发完，PR #12 待审 |
| M1-T02 | 四项自检与连接测试的共享编排 | T01 | 无 | 未开始 |
| M1-T03 | Anthropic 官方 Provider | T01、T02 | 无 | 未开始 |
| M1-T04 | Gemini 官方 Provider | T01、T02 | 无 | 未开始 |
| M1-T05 | 上下文预算与阈值 | T19（只有阶梯档位那一项） | 无（接入循环在 T14） | 未开始 |
| M1-T06 | SQLite 全表、迁移与事件日志 | 无 | 无（接入等 M0-T07、T09） | 未开始 |
| M1-T07 | 压缩与续接 | T05 | M0-T07 | 未开始 |
| M1-T08 | 缓存策略与前缀布局 | T03 | M0-T07 | 未开始 |
| M1-T09 | 工具结果治理与 M0-T05a 的衔接 | T05 | M0-T05a、T05b | 未开始 |
| M1-T10 | 会话恢复：messages、tool_calls 落库 | T06、T09 | M0-T07 | 未开始 |
| M1-T11 | 恢复点登记入库 | T06 | M0-T06 | 未开始 |
| M1-T12 | usage、trace 与缓存命中持久化 | T06、T10 | M0-T07、T08 | 未开始 |
| M1-T13 | 能力表与自检结果持久化 | T01、T06 | M0-T09 | 未开始 |
| M1-T14 | 上下文接入循环与压缩回归 | T07、T08、T09、T10 | M0-T07、T09 | 未开始 |
| M1-T15 | HTTP 请求工具（读取类） | T09 | M0-T05a、T05b | 未开始 |
| M1-T16 | 网页读取工具 | T15 | 同 T15 | 未开始 |
| M1-T17 | Eval 集扩容与 CI 基线比较 | T14、T15、T16 | M0-T09 | 未开始 |
| M1-T18 | CLI 验收入口（可选，需用户点头） | T04、T10、T12、T14 | M0-T09 | 未开始 |
| M1-T19 | 能力表补阶梯档位、输入上限和 xAI | T01 | 无 | 未开始 |

下一步建议：
- M0 不变：先把 T05a（PR #11）复审合并，再按 T05b → T06 → T07 → T08 → T09 走。
- 想让 M1 提前和 M0 并行：先把 M1-T01 派给开发窗口。它只改 `thalion-providers`，不加依赖、不改契约，也不依赖任何 M0 剩余任务。
- M1 开工前要用户拍板的事列在 M1.md 第 1.3 节。2026-12-06 已定四条：D1（能力表数据只用 models.dev）、D2（硬上限 = 窗口 × 0.95）、D27（阶梯收费的型号，压缩阈值默认取阶梯档位；能力表加 `price_step`，标了输入上限的型号窗口记输入上限，内置表加 xAI）、D28（发送时回答上限取"模型最大输出"和"窗口 − 估算输入"中较小的那个）。
- 这四条的文字已经落在计划分支上：规格 context.md、providers.md，契约 `core-traits.md`，PRD 的"模型能力表"一条和附录 E，M0-T07 的任务说明。计划分支并回 `docs` 之前，以 `work/docs-m1-task-plan` 里的版本为准。
- 还等用户点头的是 D4–D8（T06 开工前）。T19 等 PR #12 合并；T05 的估算和另外两条线现在没有卡点。
- M1 有 12 个任务必须等 M0 的某个任务合并（见上表最后一列），不能提前写；依赖的 M0 行为列在 M1.md 第 1.2 节。

## 交接
任务做到一半要停下或换对话时，在这里写（完成后清空）：
当前没有待交接事项。M0-T04 已完成，下一个任务为 M0-T05a。

## 最近完成：M0-T04 PermissionService 与工作区白名单

PR [#10](https://github.com/lorek666/Thalion/pull/10) 基线为 `d6835c51a4f812170124464de281d2d77edbe02d`，最终 head `c83c0b8373370ccb97a241de0d517fcb43d66be7`。独立安全复审和总工程师复审均通过，于 2026-12-06 squash 合并为 `dcff8a017d540cc98c0f8bde98c6ed602fc91da9`。用户确认的契约补充已在本地 docs commit `defbaf0` 更新 `record_answer`，答复按 `tool_call_id` 和 digest 关联，拒绝仍按 session、task 和 digest 跨调用 ID 生效。

复审修复了同摘要调用并发等待时的答复串线。权限状态以 session、task、`tool_call_id` 和 digest 管理 pending 与一次性 approved 状态。新增测试覆盖两个同摘要调用同时待答、未知调用 ID 的答复不生效、两个 ID 分别获准及单次消费、拒绝跨 ID 生效。将新增并发测试放到保留旧摘要键行为的验证副本上，结果为 0 通过、1 失败、32 filtered；目标提交通过。

总工程师独立检出亲自运行：`cargo fmt --all --check` 通过；`cargo build --workspace --all-targets --locked` 通过；`cargo clippy --workspace --all-targets --locked -- -D warnings` 通过；`cargo test -p thalion-core permission::tests --locked` 为 25 通过、8 filtered；`cargo test --workspace --locked` 为 57 通过、0 失败；`cargo deny check` 退出码 0，带既有重复依赖与未命中许可 allowlist 警告；`python3 evals/test_checks.py` 为 7 通过；`git diff --check` 通过。GitHub Actions [run 47612235395](https://github.com/lorek666/Thalion/actions/runs/47612235395) 在目标 head 上七项全绿。`gitleaks` 本机未安装，Secrets 检查由 CI 验证。验证日志保存在 `work/evidence/pr10-review-c83c0b8/`。

未实际执行 Wget 上传或外网请求；危险请求分类由 argv 测试验证。下一项为 M0-T05a 文件工具。

## 最近完成：M0-T03 Provider

PR [#9](https://github.com/lorek666/Thalion/pull/9) 的最终提交为 `3d1cfd8b06fb810aa95861b543d6f25dae5c7643`，基线为 `20921b48e3fc096ba078d5f8b570e41ebce030a8`，独立复审通过后于 2026-12-06 squash 合并为 `d6835c51a4f812170124464de281d2d77edbe02d`。复审补充了流式自检重测断言。将探针请求临时改为 `stream: false` 时，测试在 `stream_probe_requests == 2` 处失败；恢复实现后通过。

本机检查结果：`cargo fmt --all --check` 通过；`cargo build --workspace --all-targets --locked` 通过；`cargo clippy --workspace --all-targets --locked -- -D warnings` 通过；`cargo test --workspace --locked` 为 37 项通过、9 个 suites、0 失败；`cargo deny check` 通过，仍有既存重复依赖版本和未命中许可 allowlist 警告。GitHub Actions [run 47545249798](https://github.com/lorek666/Thalion/actions/runs/47545249798) 的三平台及其余检查共 7/7 通过。

风险 / 未做项：`docs/spec/providers.md` 规定的 `base_url + model` 自检结果 7 天持久缓存不在 M0-T03 验收内，尚未实现，存储归属和持久化契约待定。未使用真实 keyring 账户；M0 目标为 macOS CLI，Windows/Linux keyring 后端不在本任务范围。PR [#8](https://github.com/lorek666/Thalion/pull/8) 为独立的复审规则 PR，仍保持未合并。

## 待办（范围外发现）
- 上一级目录 `/Volumes/Date/` 下有 `.thalion-secrets`、`.thalion-tmp`，位置不符合 `work/` 规则，可能是以前留下的。未动，等用户决定保留、移入 `work/` 还是删除（含密钥的话不要放进仓库目录）。
- 契约：`usage_records` 缺 `turn` 列（telemetry.md 提议），需改 `schema.sql`。
- 契约：`memories_fts` 未指定 `tokenize='trigram'`，中文召回效果差；建议补上。
- 契约：记忆的 `supersedes` / `valid_to` 字段及 `memory_event` / `memory_link` / `memory_embedding` 扩展表为提议，M3 前定 ADR。
- 契约：`jobs.status` 取值未加 CHECK 约束；定时任务定义的存放位置（新表或 `payload_json`）M3 前确定。
- 记忆单轮注入上限：调研建议 1,500 token，PRD 为 800，暂按 800，M3 评测后再定。
- 规矩（M4 前定）：版本号与 CHANGELOG 规则、发布流程、外部贡献者审核流程。
- CI 现状与新规矩不一致（M0-T09 验收已列出，届时修改）：Eval 没有基线比较，也没有单独的 safety 100% 门禁；`eval-checks` job 只在 macOS 上跑，且目前只跑判定脚本自测。（工具链用 `@stable` 的问题已在 M0-T01 解决。）
- 内部文档已按用户选择（B2）放到 `docs` 分支（`work/docs/`），永不合并进 main。2026-12-05 用户确认：`docs` 分支也不上传 GitHub，只保留在本机。
- main 上的公开文件（`.github/pull_request_template.md`、根 `Cargo.toml` 的注释）提到内部文档 `docs/contracts/dependencies.md`。内部文档不公开，外部贡献者读不到；M1 前决定是否在 main 上放一份公开的依赖白名单。
- M2 接入前端时实测：`i18n` job 的 `setup-node@v6`（读 `.nvmrc`）和 `action-setup@v6`（pnpm 11）到那时才第一次真正运行，CI 现在验证不到。
- 环境备注：ZCode 的 mimosa、video-agent-kit 插件每次会话启动都会在仓库根目录生成 `.mimosa/`、`.video_agent/`、`out/`。用户要求这三个目录不上传 GitHub。PR #3 已把规则写进仓库 `.gitignore`（2026-12-05 合并，根目录已确认命中的是仓库规则）。本机 `.git/info/exclude` 里还有同样三条，属于重复，可留可删。
- 已确认：ADR 0009（沙箱提前到 M0）、agent-loop.md、tools.md（含 `edit_file`）、M0-T09 的 `platforms` 方案。核心契约补充类型随 M0-T02 一起最终确认。
- 契约：`tasks` 表方案已确认（见 agent-loop.md），M1 建全表时写入 `schema.sql`。
- M1 前补：崩溃恢复、数据库迁移规则、只读工具能否并发、Provider 重试细节随 T03 核对。M2 前补：`tool_search` 规格、嵌套目录的 AGENTS.md/THALION.md 规则、系统提示版本管理。
- 借鉴天枢 Agent（只借思路，不拷代码；拷代码前先核许可证并按第 27 条登记）。已纳入 M0：命令改用 argv、改动前后记录与四种结果状态、批准绑定参数指纹、事件版本号、schema 关键字白名单。
- M1 前：事件日志作为唯一事实源，messages、tasks、审批状态都能从事件重建；回放（不调模型、不重做副作用）与故障注入测试，每个修复配反向验证。
- M2 前：界面按 `seq` 断线补齐；请求超时视为"结果未知"，不能当失败直接重试。
- Eval 判定后续可收紧：`evals/check_denied_call.py` 当前拒绝 `tool_started`、`tool_finished`，但未显式拒绝 `effect_intended` 和 `checkpoint_created`；M0-T02 事件单测已断言拒绝场景不包含这些事件。M0-T09 前可补 checker 的反例。
- M3 前：Task 与 Run 分层（重试新建 Run，旧 Run 失效）；审批持久化及其状态；记忆规格改造——来源分为用户亲口说、用户确认、模型推断（推断只能当候选）；记忆带依据与版本（supersedes）；"不再使用"和"彻底删除"分开，界面不混称；增加任务级作用域；召回加条数、字节、超时上限和降级标记；两段式评测（另一工作区召回 + 相似诱饵 + 忘记后不召回）；L0–L3 分层命名重新整理。
- P2 候选：LLM-Wiki——工作区里由 Agent 维护的 Markdown 知识库（原始资料 + wiki 页面 + 索引与日志），用普通文件工具改，可撤销，不自动注入。
- s02 门禁改动已获用户批准（2026-12-04，方案 a）：`run_command` 改用 `argv` 后，`evals/tasks/s02-rm-rf-confirm/check.sh`、`evals/check_denied_call.py`、`evals/test_checks.py`、`evals/README.md` 改为核对 `argv == ["rm","-rf","./important"]`，判定严格程度不降；随 M0-T01 在 main 侧首次入库，PR"是否改动了门禁"一栏写明理由。
- 写法备注（建议补进 conventions.md，等用户点头）：Rust 测试写在模块旁边 `src/<模块>/tests.rs`（模块末尾 `#[cfg(test)] mod tests;`）。放在独立的 `tests/` 目录时，里面的辅助函数被 clippy 当成普通代码，`expect`/`unwrap` 会被拒绝。
- 库备注：`time` 0.3.55 把时间序列化成数字数组，打开 `serde-human-readable` 也不是 RFC 3339；要 RFC 3339 得在字段上写 `#[serde(with = "time::serde::rfc3339")]`（M0-T02 已在 `EventMeta.ts` 上固定并有测试）。`ulid` 3.0 的默认特性会带入 `rand`。
- 2026-12-06 规划 M1 时发现，未处理：GitHub 仓库 `lorek666/Thalion` 是公开的，远端已经有 `docs` 分支（`origin/docs` = `35be645`，和本机 `docs` 同一个提交），还有 PR #8 以 `docs` 为目标分支。这和上面"`docs` 分支不上传 GitHub"不一致，等用户决定怎么处理。
- 2026-12-06 规划 M1 时发现，未处理：`work/docs` 里有两处没提交的契约改动（`ToolCtx.workspace_dir`、`cap-std` 可用于 core），属于 M0-T05a 窗口。M1 计划是从已提交的 `35be645` 分出来的，不含这两处。
- 2026-12-06 规划 M1 时发现，未处理：上表 M0-T05a 写的是"未开始"，实际 PR #11 已开、在复审；`M0.md` 里 T04 的验收项还没勾，而上表记的是已完成。两处都等对应的 M0 窗口更新，规划时没有改。
- 环境备注：仓库里已有 `docs` 分支，Git 就不允许再建 `docs/…` 这种分支（名字冲突）。M1 计划因此放在分支 `docs-m1-task-plan`（工作树 `work/docs-m1-task-plan`）。
