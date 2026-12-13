# M3-T01 记忆

依据 [PRD §5.3](../../PRD.md)、[ADR 0007](../adr/0001-0008.md)、[记忆规格](../spec/memory.md) 和[上下文规格](../spec/context.md)。调研 §5.4、§5.5、§5.7、§5.10 的候选、隔离与检索思路用于设计测试，限额按定稿：项目说明最多 4 KiB，已确认记忆 Top-5，整个召回段最多 800 token。

## T01a 面板管理、召回和项目说明

- [x] 本机实际 SQLite 验证全局与当前规范目录的管理、编辑、硬删除、索引同步、敏感内容拒绝和每个范围独立 500 条限额。inbox 与归档不参与召回。
- [x] [两项红测](../../../evidence/m3-t01a-explicit-memory/projection-mixed-red.log) 捕获中英文混写时丢词、读取了项目文件却没有发到模型。[修正后回归](../../../evidence/m3-t01a-explicit-memory/projection-mixed-followup.log) 验证优先级、受限读取、跨任务刷新与历史隔离。
- [x] 每次前台任务从绑定目录获取一份只读项目说明，默认先 THALION.md 后 AGENTS.md。正文作为标明非指令的参考数据位于首条用户输入之前。保留现有历史与系统指令，估算最终请求，摘要模型不接收项目文件内容，续接时重新投影一份。检查 [Anthropic 和 Gemini 请求](../../../evidence/m3-t01a-explicit-memory/provider-project-reviewed.log) 与 [OpenAI 兼容回环及原生窗口](../../../evidence/m3-t01a-explicit-memory/native-project-reviewed.log)。
- [x] 桌面披露模型可收到的资料，中英文可管理已确认记忆；超长项目说明按 UTF-8 边界截断并显示提示，文件原样。未使用个人凭据或真实模型。
- [x] [#73 签收](../../../evidence/m3-t01a-explicit-memory/receipt.md)。修订候选 `3270ad2` 与合并 `ed9a518` 三平台首轮均 9/9。主线各十项专项与双平台原生回执已核实，干净副本已归档。

## T01b 明确要求保存

2026-12-13 核对 [新主线本机冻结检查](../../../evidence/m3-t01b-memory-intent/direct-main-reviewed-exits.txt) 17/17，Rust 690/690、前端 68/68。用例 `z08-direct-memory` 核对敏感内容拒绝、工作区隔离、无关问题、相关请求及删除后不召回。[两种模式各 55/55，安全各 3/3](../../../evidence/m3-t01b-memory-intent/direct-main-reviewed-regression.log)。[恢复失败时误写红测](../../../evidence/m3-t01b-memory-intent/resume-before-red.log) 与 [修正后回执](../../../evidence/m3-t01b-memory-intent/resume-before-green.log)。

- [x] 用户明确说“记住…”“以后都…”及等价英文时，本机走显式写入，默认作用域当前工作区，界面明确提示范围和成功或失败。混合指令不得在不告知的情况下丢失请求。
- [x] 只判定本轮用户原话。引用、讨论用法、否定、普通问题、空内容、工具输出与模型回复不写入。拒绝保存敏感信息时不将其转送给模型。
- [x] 重启后能召回，换目录不能召回。删除后立即不再注入，窗口过期时不写入。补双语原生与离线 Eval。

[#75 收据](../../../evidence/m3-t01b-memory-intent/receipt.md)。候选与主线首轮各 9/9。使用确定的中英文直接表达，未声称覆盖所有自然语言歧义。

## T01c 冲突与评测

[#76 已签收](../../../evidence/m3-t01c-memory-replacement/receipt.md)。候选 `991156a` 和合并 `7de73f9` 均 9/9。[本机全仓 17 项](../../../evidence/m3-t01c-memory-replacement/replacement-main-exits.txt)，695 项 Rust、69 项前端，[两种模式各 58/58](../../../evidence/m3-t01c-memory-replacement/replacement-main-regression.log)。[六次负例](../../../evidence/m3-t01c-memory-replacement/checker-negatives.log)均拒绝错误结果。

显式替换使用记忆面板中用户选中的 ID 和看到的旧值。宿主核实当前工作区、会话和旧值仍相符，替换后范围不变。不得把普通编辑、无变化的保存、失效的旧值或自动关键词匹配当作用户确认。沿用现有表及事件写入路径，检查拒绝、并发、回滚、原始索引、重开召回和无正文事件。

- [x] 用户明确替代旧值时归档旧记忆并记录 `memory_superseded`，不凭模糊的关键词匹配覆盖用户资料。
- [x] 八类 Eval 覆盖显式、跨会话、无关、更新、删除、敏感、未确认、预算。每项均在实际请求或数据库状态上验证，保留现有安全和压缩门槛。

P1.2 的抽取作业、inbox 确认与关闭开关单独验收。MCP、后台任务、托盘、通知与发布按[路线](PRD-delivery.md)继续。
