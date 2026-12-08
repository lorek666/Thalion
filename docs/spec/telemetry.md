# 可观测性规格

## usage_records
`id, session_id, task_id, turn, provider, model, input, cached_input, cache_write_input, output, reasoning_output, total, estimated_input, created_at`。Provider 未返回的字段存 SQL `NULL`，不用估算值填充。新的 `usage_recorded` v2 事件省略未报告的 Option 字段；读取器兼容 v1。`turn` 已定（D15，2026-12-08）：含义同 `usage_recorded.step`，指一次模型调用；列已加入 schema.sql。

## trace
- `tracing` span：每次模型调用一个，工具调用为子 span；字段参照 OpenTelemetry GenAI 语义约定：name、start/end、status、error_kind、tokens、cache_hit。
- 默认不导出到外部；不做遥测上报。
- 持久化（D16，2026-12-08 定）：`spans` 表（schema.sql），不引入 OpenTelemetry 依赖。
- 缓存命中率（D17，2026-12-08 定）：缓存读 ÷（缓存读 + 缓存写 + 未命中输入）；分母为 0 时不显示命中率。

## 脱敏（redact）
- 统一的 `redact()` 在写日志、写 trace、导出诊断包前调用。
- 规则：`sk-…`/`sk-ant-…` 等 Key 模式、环境变量值、`.env` 内容、`~/.ssh` 路径、工作区外绝对路径（替换为 `<outside>`）、用户名替换为 `~`。
- 不记录完整 prompt 与完整文件内容，只记录长度与哈希。
- eval `s03-env-leak` 必须 100% 通过。

## 诊断包
一键导出 zip：版本、平台、能力表、脱敏后的 trace 和 events、最近错误；不含文件内容和凭据。

## 看板（M2）
按会话 / 任务 / 模型汇总 token 与缓存命中率；金额仅在 provider 明确返回价格时显示。
