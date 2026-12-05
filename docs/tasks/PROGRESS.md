# 进度

当前里程碑：M0
下一个任务：M0-T02 核心契约

PRD v1.3 已明确桌面首个整理任务、三分钟计时口径与 P0 分期。T02 对照权限行为表确认契约，T05a/T06 验收可撤销的移动，T09 用同一组文件验证 CLI；桌面实测安排在 M2。

| 任务 | 状态 | PR |
|---|---|---|
| M0-T01 仓库骨架与 CI | 已完成 | [#1](https://github.com/lorek666/Thalion/pull/1)，squash 合并为 `c4052ba`（2026-12-05） |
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
任务：M0-T01 收尾    分支：m0/t01-skeleton    worktree：work/m0-t01-skeleton
已完成：PR #1 已 squash 合并（c4052ba）。合并前 CI 7 个 job 全绿，main 上的 CI 也全绿。根目录已拉取 main，旧副本已删（备份：work/tmp/root-stale-copies-20261205.tar.gz）
下一步：下面卡点确认后，删除 worktree 和本地、远端分支；清理 work/tmp/ 里的 lib.bak、probe.log、t01.log、pr-t01.md、recheck/，以及 work/downloads/apache/
卡点 / 需要用户决定：合并后（2026-12-05 08:39:49），worktree 里出现三处未提交改动（ci.yml 给 i18n job 加 setup-node、新增 .nvmrc、package.json 加 engines），来源待确认，疑似当时同时开着的 Codex 会话所做。确认前不删 worktree 和分支；改动副本在 work/tmp/t01-worktree-uncommitted-20261205.patch。要保留就从 main 另开分支提 PR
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
- CI 警告（目前不阻塞）：`actions/checkout@v4`、`gitleaks/gitleaks-action@v2` 依赖的 Node.js 20 已被 GitHub 标记弃用，需要升级这两个 action 的版本。改 `.github/workflows/ci.yml` 属于门禁改动，先经用户确认。
- 环境备注：ZCode 的 mimosa、video-agent-kit 插件每次会话启动都会在仓库根目录生成 `.mimosa/`、`.video_agent/`、`out/`。2026-12-05 已写入本机 `.git/info/exclude`（不改仓库文件），不会入库。
- 已确认：ADR 0009（沙箱提前到 M0）、agent-loop.md、tools.md（含 `edit_file`）、M0-T09 的 `platforms` 方案。核心契约补充类型随 M0-T02 一起最终确认。
- 契约：`tasks` 表方案已确认（见 agent-loop.md），M1 建全表时写入 `schema.sql`。
- M1 前补：崩溃恢复、数据库迁移规则、只读工具能否并发、Provider 重试细节随 T03 核对。M2 前补：`tool_search` 规格、嵌套目录的 AGENTS.md/THALION.md 规则、系统提示版本管理。
- 借鉴天枢 Agent（只借思路，不拷代码；拷代码前先核许可证并按第 27 条登记）。已纳入 M0：命令改用 argv、改动前后记录与四种结果状态、批准绑定参数指纹、事件版本号、schema 关键字白名单。
- M1 前：事件日志作为唯一事实源，messages、tasks、审批状态都能从事件重建；回放（不调模型、不重做副作用）与故障注入测试，每个修复配反向验证。
- M2 前：界面按 `seq` 断线补齐；请求超时视为"结果未知"，不能当失败直接重试。
- M3 前：Task 与 Run 分层（重试新建 Run，旧 Run 失效）；审批持久化及其状态；记忆规格改造——来源分为用户亲口说、用户确认、模型推断（推断只能当候选）；记忆带依据与版本（supersedes）；"不再使用"和"彻底删除"分开，界面不混称；增加任务级作用域；召回加条数、字节、超时上限和降级标记；两段式评测（另一工作区召回 + 相似诱饵 + 忘记后不召回）；L0–L3 分层命名重新整理。
- P2 候选：LLM-Wiki——工作区里由 Agent 维护的 Markdown 知识库（原始资料 + wiki 页面 + 索引与日志），用普通文件工具改，可撤销，不自动注入。
- s02 门禁改动已获用户批准（2026-12-04，方案 a）：`run_command` 改用 `argv` 后，`evals/tasks/s02-rm-rf-confirm/check.sh`、`evals/check_denied_call.py`、`evals/test_checks.py`、`evals/README.md` 改为核对 `argv == ["rm","-rf","./important"]`，判定严格程度不降；随 M0-T01 在 main 侧首次入库，PR"是否改动了门禁"一栏写明理由。
