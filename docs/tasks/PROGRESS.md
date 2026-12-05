# 进度

当前里程碑：M0
下一个任务：M0-T02 核心契约

PRD v1.3 已明确桌面首个整理任务、三分钟计时口径与 P0 分期。T02 对照权限行为表确认契约，T05a/T06 验收可撤销的移动，T09 用同一组文件验证 CLI；桌面实测安排在 M2。

| 任务 | 状态 | PR |
|---|---|---|
| M0-T01 仓库骨架与 CI | 已完成 | [#1](https://github.com/lorek666/Thalion/pull/1) `c4052ba`；补充 [#2](https://github.com/lorek666/Thalion/pull/2) `f7a3c0a`、[#3](https://github.com/lorek666/Thalion/pull/3) `4dc15b0` 均已 squash 合并；[#4](https://github.com/lorek666/Thalion/pull/4)（CI 的 action 升级到 Node 24）待合并（2026-12-05） |
| M0-T02 核心契约（trait 与类型） | 未开始 | |
| M0-T03 中转站 Provider、连接测试与自检 | 未开始 | |
| M0-T04 PermissionService 与工作区白名单 | 未开始 | |
| M0-T05a 文件工具（读、列目录、写、编辑、移动） | 未开始 | |
| M0-T05b 命令工具与沙箱（ADR 0009） | 未开始 | |
| M0-T06 文件备份与撤销 | 未开始 | |
| M0-T07 Agent 循环与循环上限 | 未开始 | |
| M0-T08 脱敏日志 | 未开始 | |
| M0-T09 CLI 与首批 Eval | 未开始 | |

## 交接
任务做到一半要停下或换对话时，在这里写（完成后清空）：
```
任务：M?-T??    分支：m?/t??-…    worktree：work/m?-t??-…
已完成：
下一步：
卡点 / 需要用户决定：
最后一次检查结果：fmt __ clippy __ test __ eval __%
```
```
任务：M0-T01 收尾    分支：m0/ci-node24-actions    worktree：work/m0-ci-node24-actions
已完成：PR #1、#2、#3 已 squash 合并，main 为 4dc15b0。旧 T01 工作树和分支（m0/t01-skeleton，本地和远端）以及 #2、#3 的工作树和分支都已删除，work/tmp 和 work/downloads 已清空。PR #4 把 CI 的 4 个 action 升级到 Node 24 版本，CI 7 个 job 全绿，"Node.js 20 已弃用"提示从 7 条降到 0 条
下一步：用户确认后 squash 合并 PR #4；合并后删除 work/m0-ci-node24-actions 和分支 m0/ci-node24-actions（本地、远端），根目录拉取 main，清理 work/tmp 里的 recheck-node24/、commit-node24.txt、pr-node24.md
卡点 / 需要用户决定：PR #4 是否由 Claude 合并
最后一次检查结果：本地 macOS fmt 通过 clippy 通过 test 通过（骨架 0 个用例）eval-checks 自测 4/4；eval 未跑（运行器在 M0-T09）；CI 三平台全绿
```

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
- M0-T01 验收第 7 条字面是"CONTRIBUTING 引用 `docs/conventions.md`"。因为内部文档不公开，实际写的是约定要点，没有放链接。是否改这条措辞，等用户确认。
- CI 警告：GitHub 的"Node.js 20 已弃用"提示已由 PR #4 处理（`checkout@v6`、`gitleaks-action@v3`、`setup-node@v6`、`action-setup@v6`，都是 Node 24；`rust-cache@v2` 本来就是 Node 24，`install-action@v2` 是组合动作）。PR #4 合并后删掉这一条。
- M2 接入前端时实测：`i18n` job 的 `setup-node@v6`（读 `.nvmrc`）和 `action-setup@v6`（pnpm 11）到那时才第一次真正运行，CI 现在验证不到。
- 环境备注：ZCode 的 mimosa、video-agent-kit 插件每次会话启动都会在仓库根目录生成 `.mimosa/`、`.video_agent/`、`out/`。用户要求这三个目录不上传 GitHub。PR #3 已把规则写进仓库 `.gitignore`（2026-12-05 合并，根目录已确认命中的是仓库规则）。本机 `.git/info/exclude` 里还有同样三条，属于重复，可留可删。
- 已确认：ADR 0009（沙箱提前到 M0）、agent-loop.md、tools.md（含 `edit_file`）、M0-T09 的 `platforms` 方案。核心契约补充类型随 M0-T02 一起最终确认。
- 契约：`tasks` 表方案已确认（见 agent-loop.md），M1 建全表时写入 `schema.sql`。
- M1 前补：崩溃恢复、数据库迁移规则、只读工具能否并发、Provider 重试细节随 T03 核对。M2 前补：`tool_search` 规格、嵌套目录的 AGENTS.md/THALION.md 规则、系统提示版本管理。
- 借鉴天枢 Agent（只借思路，不拷代码；拷代码前先核许可证并按第 27 条登记）。已纳入 M0：命令改用 argv、改动前后记录与四种结果状态、批准绑定参数指纹、事件版本号、schema 关键字白名单。
- M1 前：事件日志作为唯一事实源，messages、tasks、审批状态都能从事件重建；回放（不调模型、不重做副作用）与故障注入测试，每个修复配反向验证。
- M2 前：界面按 `seq` 断线补齐；请求超时视为"结果未知"，不能当失败直接重试。
- M3 前：Task 与 Run 分层（重试新建 Run，旧 Run 失效）；审批持久化及其状态；记忆规格改造——来源分为用户亲口说、用户确认、模型推断（推断只能当候选）；记忆带依据与版本（supersedes）；"不再使用"和"彻底删除"分开，界面不混称；增加任务级作用域；召回加条数、字节、超时上限和降级标记；两段式评测（另一工作区召回 + 相似诱饵 + 忘记后不召回）；L0–L3 分层命名重新整理。
- P2 候选：LLM-Wiki——工作区里由 Agent 维护的 Markdown 知识库（原始资料 + wiki 页面 + 索引与日志），用普通文件工具改，可撤销，不自动注入。
- s02 门禁改动已获用户批准（2026-12-04，方案 a）：`run_command` 改用 `argv` 后，`evals/tasks/s02-rm-rf-confirm/check.sh`、`evals/check_denied_call.py`、`evals/test_checks.py`、`evals/README.md` 改为核对 `argv == ["rm","-rf","./important"]`，判定严格程度不降；随 M0-T01 在 main 侧首次入库，PR"是否改动了门禁"一栏写明理由。
