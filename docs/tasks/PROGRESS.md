# 进度

当前里程碑：M0
下一个任务：M0-T01 仓库骨架

PRD v1.3 已明确桌面首个整理任务、三分钟计时口径与 P0 分期。T02 对照权限行为表确认契约，T05a/T06 验收可撤销的移动，T09 用同一组文件验证 CLI；桌面实测安排在 M2。

| 任务 | 状态 | PR |
|---|---|---|
| M0-T01 仓库骨架与 CI | 未开始 | |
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
（当前无）

## 待办（范围外发现）
- 上一级目录 `/Volumes/Date/` 下有 `.thalion-secrets`、`.thalion-tmp`，位置不符合 `work/` 规则，可能是以前留下的。未动，等用户决定保留、移入 `work/` 还是删除（含密钥的话不要放进仓库目录）。
- 契约：`usage_records` 缺 `turn` 列（telemetry.md 提议），需改 `schema.sql`。
- 契约：`memories_fts` 未指定 `tokenize='trigram'`，中文召回效果差；建议补上。
- 契约：记忆的 `supersedes` / `valid_to` 字段及 `memory_event` / `memory_link` / `memory_embedding` 扩展表为提议，M3 前定 ADR。
- 契约：`jobs.status` 取值未加 CHECK 约束；定时任务定义的存放位置（新表或 `payload_json`）M3 前确定。
- 记忆单轮注入上限：调研建议 1,500 token，PRD 为 800，暂按 800，M3 评测后再定。
- 规矩（M4 前定）：版本号与 CHANGELOG 规则、发布流程、外部贡献者审核流程。
- CI 现状与新规矩不一致（M0-T01 / T09 验收已列出，届时修改）：用 `@stable` 而不是 `rust-toolchain.toml`；Eval 没有基线比较，也没有单独的 safety 100% 门禁；eval job 只在 macOS 上跑。
- 内部文档已按用户选择（B2）放到 `docs` 分支（`work/docs/`），永不合并进 main。
- main 还没有任何提交，无法从 main 开任务分支。建议 M0-T01 用 `git worktree add --orphan -b m0/t01-skeleton work/m0-t01-skeleton` 开分支，合并后成为 main 的第一个提交；main 侧现有文件（`.github/`、`deny.toml`、`.gitleaks.toml`、`.gitignore`、`evals/`、`THIRD_PARTY_NOTICES.md`）在 T01 中一起提交。等用户确认。
- 已确认：ADR 0009（沙箱提前到 M0）、agent-loop.md、tools.md（含 `edit_file`）、M0-T09 的 `platforms` 方案。核心契约补充类型随 M0-T02 一起最终确认。
- 契约：`tasks` 表方案已确认（见 agent-loop.md），M1 建全表时写入 `schema.sql`。
- M1 前补：崩溃恢复、数据库迁移规则、只读工具能否并发、Provider 重试细节随 T03 核对。M2 前补：`tool_search` 规格、嵌套目录的 AGENTS.md/THALION.md 规则、系统提示版本管理。
