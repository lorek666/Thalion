# 后台任务、托盘与定时规格

对应 PRD §5.6。表结构见 `docs/contracts/schema.sql` 的 `jobs`。

## 状态与类型
- `status`：`queued` / `running` / `paused` / `succeeded` / `failed` / `cancelled`（schema 暂未加 CHECK 约束，见 PROGRESS 待办）。
- 初始 `kind`：`compact`（预压缩）、`memory_extract`、`mcp_refresh`、`checkpoint_gc`、`scheduled`。
- `progress` 取 0–1；`payload_json` / `result_json` 不存凭据和完整文件内容。

## 调度
- 调度器放在 `thalion-core`，单进程，基于 tokio 任务；并发上限默认 2，`compact` 优先。
- Apalis、tokio-cron-scheduler 只参考设计；引入新依赖须任务说明允许并通过 `cargo deny`。
- 每个 job 持有取消令牌；取消后状态为 `cancelled`。经内置文件工具完成的改动可按 checkpoint 撤销，命令和外部服务的副作用按[权限与撤销规格](permissions.md)展示。
- 会产生副作用的 job 同样经过 `PermissionService`。

## 退出与恢复
- 应用退出时 `running` → `paused`。
- 下次启动时提示"有 N 个任务未完成，是否继续？"；有副作用的任务不自动继续。

## 定时任务
- cron 表达式，按本地时区，只在应用运行时触发。
- 错过的不补跑，启动时显示"错过 N 次"。
- 不承诺系统级定时（M4 以后再考虑）。
- 定时任务定义的存放位置（新表或 `payload_json`）在 M3 前确定，见 PROGRESS 待办。

## 托盘与通知
- 托盘显示运行中任务数，以及"紧急停止"：停止所有 job 和当前任务。
- 完成或失败时发系统通知，文案走 i18n。

## 与上下文的关系
压缩摘要必须带上运行中的 job（id、kind、progress），见 context.md。

## 验收
- 取消在 1s 内生效。
- 退出后再启动，状态正确恢复为 `paused`，且有提示。
- 紧急停止后没有 job 仍在运行。
