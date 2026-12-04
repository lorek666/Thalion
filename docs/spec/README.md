# 模块规格（spec）

PRD 只写"做什么、验收什么"；本目录写"具体参数、边界、禁止事项"。冲突时以 `docs/adr/` 为准，其次 PRD，其次本目录。

| 文件 | 模块 | 对应 PRD |
|---|---|---|
| [providers.md](providers.md) | 中转站接入、能力表、四项自检 | §2 |
| [context.md](context.md) | 预算、压缩、工具结果治理、缓存 | §5.1 §5.2 |
| [permissions.md](permissions.md) | PermissionService、白名单、撤销 | §3 |
| [telemetry.md](telemetry.md) | usage、trace、脱敏、诊断包 | §5.5 |
| [memory.md](memory.md) | 记忆 P1.1 / P1.2 | §5.3 |
| [mcp.md](mcp.md) | MCP Client 与工具商店 | §5.4 |
| [jobs.md](jobs.md) | 后台任务、托盘、定时 | §5.6 |
| [i18n-onboarding.md](i18n-onboarding.md) | 双语与三步引导 | §3 §4 |
| [evals.md](evals.md) | 评测集与通过标准 | §9 |

来源：`docs/agent-modules-research.md`、`docs/agent-modules-hot-projects.md`、`docs/memory-research.md`。借鉴代码前先查 PRD 附录 A 的许可证提醒。
