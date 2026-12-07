# Provider 规格

## 能力表（ModelCapabilities）
字段：`context_window`、`max_output`、`tools`、`streaming`、`thinking`、`image_input`、`pdf_input`、`prompt_cache`、`price_step`（可空）。
来源优先级：用户手动覆盖 > 自检结果 > 内置配置 > 保守默认（128k / 4k / 全部 false 除 streaming / `price_step` 为空）。

2026-12-06 定的三条（M1 的 D27）：
- `context_window` 记该型号一次请求能输入的最大 token 数。models.dev 另外标了输入上限（`limit.input`）的型号记输入上限，没标的记 `limit.context`。例如 gpt-5 记 272k，不记 400k。
- `price_step` 是阶梯档位：上下文超过这么多 token 后输入价格变贵。取自 models.dev 的阶梯价格，只取价格变贵的档，多档取最先变贵的一档；没有阶梯为空。压缩阈值默认取它和"窗口 × 0.8"中较小的那个（见 [上下文规格"预算"](context.md)）。自检测不了价格，写回自检结果时保留原来的 `price_step`。
- 查内置数据：Anthropic、Gemini 的专用通道只查自己一家；OpenAI 兼容通道按型号名查整张内置表，因为中转站会用原厂的型号名转卖别家的模型（如 `grok-4.5`）。内置表因此覆盖 OpenAI、Anthropic、Google、xAI 四家；同一个型号名不能在两家各有一条。

## 连接测试
- `/v1/models` 超时 10s；列表按"主流模型优先"排序，最多显示 8 个，可搜索、可手填。
- 错误映射成下一步动作：地址错（DNS/404）、Key 无效（401/403）、余额不足（402/429 且含 quota 字样）、超时。界面不显示错误码，详情里才显示。

## 四项自检
| 项 | 方法 | 失败降级 |
|---|---|---|
| 工具调用 | 发一个 echo 工具，要求调用 | 只提供对话模式 |
| 流式 | stream=true，收到 ≥2 个 chunk | 非流式 + 进度提示 |
| 长上下文 | 发约 32k token 填充，问末尾标记 | 能力表 context_window 下调为 32k |
| 提示缓存 | 同前缀请求两次，看 cached_input | 关闭缓存断点，只记录不优化 |
自检结果按 `base_url + model` 缓存 7 天，用户可手动重测。

## 禁止
- 代码里写死任何第三方中转站。
- 按公开价估算金额。
- 把 Key 写进 SQLite、日志或错误信息（ADR 0006）。
