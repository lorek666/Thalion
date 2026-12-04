# 模块规格（spec）

PRD 只写"做什么、验收什么"；本目录写"具体参数、边界、禁止事项"。冲突时以 `docs/adr/` 为准，其次 PRD，其次本目录。

| 文件 | 模块 | 对应 PRD | 调研章节（按任务选读） |
|---|---|---|---|
| [agent-loop.md](agent-loop.md) | 消息模型、任务状态机、停止原因、重试、取消、事件字段 | §5.7 §7 | [主循环 §3.1](../agent-modules-research.md#31-agent-主循环与编排) |
| [tools.md](tools.md) | 内置工具参数、错误码、冲突检测、原子写入 | §5.1 | [工具系统 §3.5](../agent-modules-research.md#35-工具系统)、[撤销 §3.9](../agent-modules-research.md#39-文件编辑与撤销) |
| [providers.md](providers.md) | 中转站接入、能力表、四项自检 | §2 | [模型适配 §3.3](../agent-modules-research.md#33-模型适配与优化重点) |
| [context.md](context.md) | 预算、压缩、工具结果治理、缓存 | §5.1 §5.2 | [上下文 §3.2](../agent-modules-research.md#32-上下文管理重点)、[缓存 §3.4](../agent-modules-research.md#34-prompt-缓存与成本重点) |
| [permissions.md](permissions.md) | PermissionService、白名单、撤销 | §3 | [权限 §3.6](../agent-modules-research.md#36-权限安全与沙箱)、[撤销 §3.9](../agent-modules-research.md#39-文件编辑与撤销) |
| [telemetry.md](telemetry.md) | usage、trace、脱敏、诊断包 | §5.5 | [可观测性 §3.12](../agent-modules-research.md#312-可观测性与成本) |
| [memory.md](memory.md) | 记忆 P1.1 / P1.2 | §5.3 | 记忆专项的[写入 §5.4](../memory-research.md#54-写入流程)、[读取 §5.5](../memory-research.md#55-读取流程)、[评测 §5.10](../memory-research.md#510-评测) |
| [mcp.md](mcp.md) | MCP Client 与工具商店 | §5.4 | [MCP §3.13](../agent-modules-research.md#313-mcp-与扩展) |
| [jobs.md](jobs.md) | 后台任务、托盘、定时 | §5.6 | [后台任务 §3.14](../agent-modules-research.md#314-后台任务托盘与定时任务p1简要) |
| [i18n-onboarding.md](i18n-onboarding.md) | 双语与三步引导 | §3 §4 | [首次引导 §3.15](../agent-modules-research.md#315-i18n-与首次引导p0简要) |
| [evals.md](evals.md) | 评测集与通过标准 | §9 | [评测与质量 §3.11](../agent-modules-research.md#311-评测与质量) |

选参考项目时，从[热门项目地图 §17](../agent-modules-hot-projects.md#17-给-thalion-的阅读顺序按模块)找到对应模块。借鉴代码前查[许可提醒 §18](../agent-modules-hot-projects.md#18-许可证与归档提醒)、PRD 附录 A 和所用版本的实际许可证。
