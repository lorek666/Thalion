# 上下文与缓存规格

## 预算
- 估算 = system + tools + 历史 + 本轮 + 输出预留（`min(max_output, 8k)`）。
- 硬上限 = 窗口 × 0.95（2026-12-06 定，所有型号统一）。窗口取能力表的 `context_window`。
- 软阈值 = min(窗口 × 0.8, 阶梯档位) → 超过软阈值自动压缩（严格大于；恰好等于不触发，2026-12-08 用户裁定，与 PRD §5.1 一致）。阶梯档位是能力表的 `price_step`（可空）：上下文超过这么多 token 后输入价格变贵，多档取最先变贵的一档。没有阶梯的型号只按窗口 × 0.8。
- 距硬上限 ≤ 60k → 后台预压缩；超硬上限 → 阻塞压缩。
- 发送时回答上限 = min(`max_output`, 窗口 − 估算输入)（2026-12-06 定）。窗口里剩多少，回答最多写多少，保证请求不超出窗口。拼请求的一侧负责填这个值（M0-T07、M1-T14）；没有估算器之前（M0-T07）先填 `max_output`。
- 本地估算与 provider usage 同时记录（见 telemetry.md）。
- 验收：最简问答输入 ≤ 8k token；工具 schema 超 4k 时改为只下发 `tool_search` + 常用工具。

## 压缩
- 摘要模板固定五段：目标 / 已完成 / 改过的文件 / 未完成事项 / 关键决定；外加运行中的后台任务。
- 保留最近 3 轮原文；摘要 ≤ 2k token。
- 压缩后生成新 `ContextWindowId`，记录 `prefill_input_tokens`，不重复计算旧 token。
- 连续压缩 3 次仍超限 → 停止任务并告知用户。
- 回归门槛：压缩后 eval 成功率 ≥ 未压缩的 90%。

## 工具结果
| 大小 | 处理 |
|---|---|
| < 2KB | 原样 |
| 2–64KB | 保留首 1KB + 尾 1KB，中间标注省略字节数 |
| > 64KB | 存 artifact，给模型摘要 + `read_artifact(id, offset)` |

## 缓存（ADR 0005）
- 前缀顺序：system → tools（按名称排序，MCP 加 server 前缀）→ THALION.md/AGENTS.md（≤4KB）→ 历史 → 本轮 → 动态环境。
- Anthropic：断点放在 system 末、tools 末、历史倒数第二条，最多 4 个；OpenAI：`prompt_cache_key = session_id`；Gemini：不打标。
- 禁止：在历史中间插入/改写消息；把时间等动态信息放进 system。
