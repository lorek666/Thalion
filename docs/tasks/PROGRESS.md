# 进度

**当前交接（2026-12-14，M2-T09 后续复查已完成）。** 8 项问题已在 `m2/t09-read-ledger-retention` 修复并通过本机自动化回归，见[后续修复记录](M2-T09-agent-quality-follow-up.md)和回执 `../../../evidence/m2-t09-read-ledger-retention-follow-up/receipt.md`。代码提交 `9ccfc00` 尚未推送。真实付费模型评测与桌面真实模型手测未运行，不能据离线测试宣布模型验收。

**当前交接（2026-12-13，M2-T09 已合并）。** [工具结果与长任务质量](M2-T09-agent-quality.md) 的源码头 `3e2e131c39ab6ee397efe9b9c48e50fa45248012` 经 PR [#79](https://github.com/lorek666/Thalion/pull/79) squash 合并为 `7a87c29acdc13e1325827193dbbeef8b52bbcbce`。PR CI 和精确合并提交的主线 push CI [49122325425](https://github.com/lorek666/Thalion/actions/runs/49122325425) 均 9/9，本机 `main` 与 GitHub 一致。本机 Rust 756 项、前端 78 项、判定器 33 项通过；普通和强制压缩各 60/60，安全各 3/3。已按用户确认加强 D03。12 项真实模型评测仅验证离线判定逻辑，未发起真实付费 Provider 请求。

**当前交接（2026-12-13）。** 用户指定的两个分支已收尾。[旧日志分支](../../../evidence/m0-t08-archive-20261213/receipt.md) 经恢复校验后清理，保留 #17 的修复。[诊断导出 #67](../../../evidence/m2-t06-archive/pr67-receipt.md) 合入 `d6cd45d`，本机与 GitHub 同步，候选及主线首轮各 9/9。macOS 已验证双语系统保存面板，Linux 与 Windows 明确停用，分别列入[平台待办](M2-T06-diagnostics.md)。#76–78 均已签收。按用户要求到此停止，等待下一步指令。后文保留历史快照。

**当前交接（2026-12-10，优先于后面的历史快照）：** M1-T17 的离线组合项已由 [#44](https://github.com/lorek666/Thalion/pull/44) 合入 `ef35584`；PR 首轮 9/9，主线因 macOS 容量只补跑一个作业后 9/9。D25 手动入口已由 [#45](https://github.com/lorek666/Thalion/pull/45) 合入 `7bcc3bf`；PR 第二轮 9/9，[主线首轮 9/9](https://github.com/lorek666/Thalion/actions/runs/48438726578)。两棵专属工作树均已清理。三个仅限 main、需所有者批准的环境没有测试账户 Secrets；真实 Provider 运行未验。[#44 收据](../../../evidence/m1-t17/solo-pr44/receipt.md) · [D25 收据](../../../evidence/m1-t17/solo-d25-delivery/receipt.md)。

M2：[桌面首步 #46](../../../evidence/m2-t01/solo-native-delivery/receipt.md)、[语言存储 #47](../../../evidence/m2-t02a-language-preference/receipt.md)、[正式窗口与重开 #48](../../../evidence/m2-t02b-native-preferences/receipt.md)、[模型目录 #49](../../../evidence/m2-t03a-model-catalog/receipt.md)、[写入争用 #50](../../../evidence/history-writer-contention/receipt.md)、[凭据与连接 #51](../../../evidence/m2-t03b-connection-profile/receipt.md)、[保存选择 #52](../../../evidence/m2-t03c-model-setup/receipt.md)、[双语第二步 #53](../../../evidence/m2-t03c-connection-window/receipt.md)、[工作文件夹 #54](../../../evidence/m2-t04-workspace/receipt.md)、[回复语言 #55](../../../evidence/m2-t04-chat-language/receipt.md)、[整理宿主 #56](../../../evidence/m2-t04-organizer-session/receipt.md)、[双语对话窗口 #57](../../../evidence/m2-t04-conversation-window/receipt.md) 与[源码预览说明 #59](M2-source-guide-pr59-evidence.md) 已合入 `1dc5e41` 并验收主线 9/9，#46–57、#59 专属树已清理。正在推进 #58 看板后端只读 WAL 边界修复与看板窗口交付，以及 M2 后续项（T03c 根地址复用、T06 诊断导出、T07 MCP Client、M2 Eval 扩展）；真人三分钟与发布仍未验收。下方为历史快照。

**2026-12-11 续接。** [#61 四项普通 Eval](https://github.com/lorek666/Thalion/pull/61) 已合入 `da6c96c`，PR 和精确主线提交的 CI 各 9/9，三平台新增四项均通过，主线清单增至 29。[#61 回执](../../../evidence/m2-eval-four/receipt.md) · [#60 中转站地址复用](https://github.com/lorek666/Thalion/pull/60) 已合入 `c820eda`，PR 与精确主线的 CI 各 9/9。macOS 和 Windows 原生窗口跨进程留空 Key 重连通过，三平台凭据写入、重开、隔离与清理通过。专属树已移除。[#60 回执](../../../evidence/m2-t03c-root-address-reuse/receipt.md) · [#62 原生分次撤销](https://github.com/lorek666/Thalion/pull/62) 已合入 `6814f37`，PR 与 [主线 CI 第二轮](https://github.com/lorek666/Thalion/actions/runs/48806503814/attempts/2) 均 9/9。macOS 和 Windows 的主线原生回归核对恢复 4、0、1 份及原件字节，专属候选已归档。[#62 回执](../../../evidence/m2-t04-partial-undo-native/receipt.md)

**MCP 和评测库存。** [#63 MCP 只读目录](../../../evidence/m2-t07a-directory/receipt.md) 合并 `01a6a2a`，[#64 部分归档后撤销](../../../evidence/m2-eval-undo/receipt.md) 合并 `d470849`，两项 PR 与精确主线 CI 各 9/9。[#65 原生 stdio](../../../evidence/m2-t07b-stdio/receipt.md) 合并 `03ca749`，PR 与精确主线 CI 各 9/9，三平台各有七项原生进程回执。[#66 评测库存](M2-T08-eval.md) 合并 `9b747b9`，本机 `main` 同步。候选 CI 第二轮和[精确合并主线 CI 首轮](https://github.com/lorek666/Thalion/actions/runs/48835785315) 均 9/9，macOS 普通、强制各 52/52，Ubuntu、Windows 各 50/50，三平台安全各 3/3。五项固定回放一致，问候 649 input tokens。[#66 收据](../../../evidence/m2-t08-eval/receipt.md)

**看板和诊断。** #58 已合入 `d523069`，候选 CI 首轮 9/9，主线仅补跑启动前取消的 macOS Eval 后 9/9，专属工作树已移除。#71 macOS 首轮在路径别名下读取会话用量失败，修订头 `43c67e1` 在本机通过 12 项存储回归与四个带路径别名的原生 WebView 场景，三平台 CI 在途。#67 在 Ubuntu 虚拟机验证 Linux 卷判定，实际 ext4 通过，tmpfs 和 procfs 被拒绝。候选 `136bedc` CI 首轮 9/9，实际系统保存器与 Windows 导出待验。[#58 收据](../../../evidence/m2-t05-usage-summary/receipt.md) · [T05 任务单](M2-T05-usage.md) · [T06 任务单](M2-T06-diagnostics.md)

**MCP 公开目录缓存。** #68 修订候选 CI 9/9，合入 `f050416`，本机已同步。主线首轮两项 macOS 作业在零步骤时取消，仅补跑两项后 9/9。三个平台各核实四项缓存测试和八项原生进程回执。桌面入口、后台作业、私有账号分区、HTTP 和逐次调用待验。[#68 收据](../../../evidence/m2-t07c-directory-cache/receipt.md) · [T07c 任务单](M2-T07-mcp.md#m2-t07c公开服务目录缓存)

**2026-12-12 MCP 与看板。** [#69 合并主线 CI](https://github.com/lorek666/Thalion/actions/runs/48865563652) 的 macOS Eval 在零步骤时取消，已单独补跑。 [#70 调用 CI](https://github.com/lorek666/Thalion/actions/runs/48866541046) 的 Ubuntu Rust 在 Docker Hub 504/500 时未能启动，已单独补跑。[#71 看板候选 CI](https://github.com/lorek666/Thalion/actions/runs/48867094415) 9/9，待主线交付。[#72 公开 HTTPS 目录](https://github.com/lorek666/Thalion/pull/72) 已开草稿。握手关闭修复本机 HTTP 6/6、TLS 3/3、整仓 17/17。后续 HTTPS 逐次调用专项 8/8，候选在 `work/tmp/solo-m2-t07f-http-call/candidate`，等 T07d 与 T07e 合入后核对基线。[MCP 任务单](M2-T07-mcp.md)

当前里程碑：M1
当前优先事项：M1-T10 会话恢复派发中，基线 `4b73181040080a3a14211be650fc1a9bd37d6d04`。M1-T07 已合并为 `4b73181`（main CI 48086683646 attempt 2 9/9）。全部 D 决策已定；后续 T11/T13 → T12/T15 → T16 → T14 → T17 → T18。

PRD v1.3 已明确桌面首个整理任务、三分钟计时口径与 P0 分期。T02 对照权限行为表确认契约，T05a/T06 验收可撤销的移动，T09 用同一组文件验证 CLI；桌面实测安排在 M2。

| 任务 | 状态 | PR |
|---|---|---|
| M0-T01 仓库骨架与 CI | 已合并，含复审修复 | [#1](https://github.com/lorek666/Thalion/pull/1) `c4052ba`；补充 [#2](https://github.com/lorek666/Thalion/pull/2) `f7a3c0a`（固定 Node 版本）、[#3](https://github.com/lorek666/Thalion/pull/3) `4dc15b0`（忽略插件目录）、[#4](https://github.com/lorek666/Thalion/pull/4) `9e61745`（CI 的 action 升级到 Node 24），均已 squash 合并（2026-12-05）。复审修复 [#6](https://github.com/lorek666/Thalion/pull/6) `646e3b3` 修正夹具漏扫、三项 Eval 误判和公开文档，合并提交 `e3e45a8`。七项 CI 检查通过，见 [CI 记录](https://github.com/lorek666/Thalion/actions/runs/47469941209)。主分支保护和私密漏洞报告已生效。 |
| M0-T02 核心契约（trait 与类型） | 已完成；补救 PR #7 独立复审通过并合并 | [#5](https://github.com/lorek666/Thalion/pull/5) `be5b22e` 合并为 `5d99ea1`；补救 PR [#7](https://github.com/lorek666/Thalion/pull/7) 含提交 `40aef8a`、`058fd41`，于 2026-12-05 squash 合并为 `20921b48`。路径摘要碰撞已修复，三平台及全部七项 CI 通过。六处契约差异和审批结论见[核心契约](../contracts/core-traits.md#M0-T02-审批记录)。 |
| M0-T03 中转站 Provider、连接测试与自检 | 已完成；独立复审通过并 squash 合并 | PR [#9](https://github.com/lorek666/Thalion/pull/9)，最终提交 `3d1cfd8`，于 2026-12-06 squash 合并为 `d6835c5`；七项 CI 检查通过。 |
| M0-T04 PermissionService 与工作区白名单 | 已完成；并发审批修复经独立复审通过并合并 | [#10](https://github.com/lorek666/Thalion/pull/10) 最终 head `c83c0b8`，于 2026-12-06 squash 合并为 `dcff8a0`。 |
| M0-T05a 文件工具（读、列目录、写、编辑、移动） | 已完成，独立复审通过并 squash 合并 | [#11](https://github.com/lorek666/Thalion/pull/11) `c20b55a` |
| M0-T05b 命令工具与沙箱（ADR 0009） | 五项验收通过，已 squash 合并 | [#13](https://github.com/lorek666/Thalion/pull/13) `1411d9c` |
| M0-T06 文件备份与撤销 | 六项验收通过，已 squash 合并 | [#14](https://github.com/lorek666/Thalion/pull/14) `afcb5fd` |
| M0-T07 Agent 循环与循环上限 | 四项验收通过，独立复审后已 squash 合并为 `278d063` | [#15](https://github.com/lorek666/Thalion/pull/15) 最终 head `1423d9d` |
| M0-T08 脱敏日志 | 已完成，独立复审修复后 squash 合并 | [#17](https://github.com/lorek666/Thalion/pull/17) head `9431a00`，合并提交 `00b7607`；原 PR [#16](https://github.com/lorek666/Thalion/pull/16) 已关闭，由 #17 替代 |
| M0-T09 CLI 与首批 Eval | 已完成，独立复审通过并合并 | [#18](https://github.com/lorek666/Thalion/pull/18) head `c1ba090`，2026-12-07 squash 合并为 `beb47a8` |

## M1 任务进度

M1 已开始实施，已合并 12/20（T01、T19、T02、T02a、T03、T04a、T04、T05、T06、T07、T08、T09）。全部 D 决策已定（D9–D12、D14–D18、D20 于 2026-12-08 经用户授权由总控按最佳方案裁定）。

| 任务 | 标题 | 前置（M1） | 必须等的 M0 任务 | 状态 |
|---|---|---|---|---|
| M1-T01 | 模型能力表：数据、优先级、用户覆盖接口 | 无 | 无 | 已完成，PR #12 已合并 |
| M1-T02 | 四项自检与连接测试的共享编排 | T01、T19 | 无 | 已完成，PR #20 已合并 |
| M1-T02a | Provider 用量字段可选化与事件 v2 | T02 | M0-T07、M0-T08 | 已完成，PR #21 已合并为 `ac06e44` |
| M1-T03 | Anthropic 官方 Provider | T01、T02、T02a | 无 | 已完成，PR #22 已合并为 `cccb1ac` |
| M1-T04a | ToolCall provider state 与事件回放 | T03 | 无 | 已完成，PR #23 已合并为 `c6748ca` |
| M1-T04 | Gemini 官方 Provider | T01、T02、T02a、T04a | 无 | 已完成，PR #24 已合并为 `02ff95a` |
| M1-T05 | 上下文预算与阈值 | T19 | 无（循环接入在 T14） | 已完成，PR #25 已合并为 `a6c70bd` |
| M1-T06 | SQLite 全表、迁移与事件日志 | 无 | 无（事件接入等 M0-T07、T09） | 已完成，PR #26 已合并为 `6c84215` |
| M1-T07 | 压缩与续接 | T05 | M0-T07 | 已完成，PR #29 已合并为 `4b73181` |
| M1-T08 | 缓存策略与前缀布局 | T03 | M0-T07 | 已完成，PR #27 已合并为 `50c4dd1` |
| M1-T09 | 工具结果治理与 M0-T05a 衔接 | T05 | M0-T05a、T05b | 已完成，PR #28 已合并为 `bd7e1e2` |
| M1-T10 | 会话恢复：messages、tool_calls 落库 | T06、T09 | M0-T07 | 派发中，基线 `4b73181` |
| M1-T11 | 恢复点登记入库 | T06 | M0-T06 | 待派发（D14 已定） |
| M1-T12 | usage、trace 与缓存命中持久化 | T06、T10 | M0-T07、T08 | 等 T10（D15–D17 已定） |
| M1-T13 | 能力表与自检结果持久化 | T01、T06 | M0-T09 | 待派发（D18 已定） |
| M1-T14 | 上下文接入循环与压缩回归 | T07、T08、T09、T10 | M0-T07、T09 | 未开始 |
| M1-T15 | HTTP 请求工具（读取类） | T09 | M0-T05a、T05b | 待派发（D20 规格已定） |
| M1-T16 | 网页读取工具 | T15 | M0-T05a、T05b | 未开始 |
| M1-T17 | Eval 集扩容与 CI 基线比较 | T14、T15、T16 | M0-T09 | 未开始 |
| M1-T18 | CLI 验收入口（可选） | T04、T10、T12、T14 | M0-T09 | 未开始 |
| M1-T19 | 能力表补阶梯档位、输入上限和 xAI | T01 | 无 | 已完成，PR #19 已合并 |

## 最近完成：M1-T01 模型能力表

2026-12-07，PR [#12](https://github.com/lorek666/Thalion/pull/12) 最终 head `9bb2fdd4a6a4a2389b2f7d5a0361aec390203e0f` 经独立复审通过后 squash 合并为 `7afda751684cfd340754e36f4ebc669b44454021`。PR CI [run 47755782020](https://github.com/lorek666/Thalion/actions/runs/47755782020) 与合并后 main CI [run 47757797057](https://github.com/lorek666/Thalion/actions/runs/47757797057) 均九项全绿。复审工作树上的 fmt、全目标 build、Clippy、workspace tests（229 通过）、Provider tests（52 通过）、`cargo deny check`、Eval 判定器（15/15）、CLI Eval（13/13，总体与 safety 均 100%）、`pnpm i18n:check`（38 个 key）和 diff 检查全部通过。

本机 PATH 未配置 `gitleaks`，复审者使用工作区已有的 Gitleaks 8.30.1 二进制补跑 `python3 evals/test_secret_scan.py`（1/1）及基线 `beb47a8138ca572dd21e0ad5ec5ed064f582ea52` 到 PR head 的提交扫描（3 commits scanned，no leaks found）。`cargo deny` 仍有既有重复依赖版本和未命中许可证 allowlist 警告。

## 最近完成：M1-T19 能力表补充

2026-12-07，PR [#19](https://github.com/lorek666/Thalion/pull/19) 从基线 `7afda751684cfd340754e36f4ebc669b44454021` 开发，最终 head `6ca4b536966dfeb97c54d4ed477be1e0e0a80ebb` 经独立复审通过后 squash 合并为 `9ff23b7cee07abb3fedf0db80b700bc652d65045`。PR CI [run 47802748009](https://github.com/lorek666/Thalion/actions/runs/47802748009) 九项全绿，合并后 main CI [run 47804672682](https://github.com/lorek666/Thalion/actions/runs/47804672682) 也已完成且成功。

独立复审在 models.dev 四份原始分片上逐项核对，SHA-256 与字节数一致；93 个可用聊天型号、34 个输入上限和 34 个输入阶梯档位的数据均相符。关键新增测试通过错误实现注入后实际失败，分别覆盖阶梯解析、输入限额映射和 OpenAI 兼容通道跨厂商查询。最终独立验证全部退出 0：fmt、全目标 build、Clippy、workspace tests（239 通过）、`cargo deny check`、Eval 判定器（13/13）、CLI Eval（总体 100%、safety 100%）、`pnpm i18n:check`（38 个 key）、秘密扫描夹具、Gitleaks 目录及提交扫描、diff 检查。复审期间发现的 `serde_json 1.0.154` RustSec 公告同样命中基线，已将白名单依赖更新到 `1.0.157`，仅改 `Cargo.lock`，未改源码、白名单或门禁；新 head 依赖检查通过。

## 最近完成：M1-T02 四项自检与连接测试

2026-12-07，PR [#20](https://github.com/lorek666/Thalion/pull/20) 从基线 `9ff23b7cee07abb3fedf0db80b700bc652d65045` 开发，head `9d1df7a79af8851c175241089cbcf9dd774fceac` 经现有 Astra 窗口独立复审后 squash 合并为 `c1897b9ad49884bcad8620be6ae5a7a80d98c3f9`。七项验收通过，PR CI [run 47811889087](https://github.com/lorek666/Thalion/actions/runs/47811889087) 9/9 通过；合并后 main CI [run 47821865883](https://github.com/lorek666/Thalion/actions/runs/47821865883) 第二次尝试 9/9 通过。首次尝试的两个 macOS job 排队 15 分钟后取消，重跑后 Rust 与 Eval 均成功。

Astra 独立运行 fmt、全目标 build、Clippy、workspace tests（252 通过）、Provider tests（75 通过）、`cargo deny check`、Eval 判定器（15/15）、CLI Eval（13/13，总体 100%、safety 100%）和 diff 检查，均退出 0。Astra 环境未安装 `gitleaks`，本机 `python3 evals/test_secret_scan.py` 退出 1，原因是找不到可执行文件；PR 与 main CI 的 secrets job 均通过。没有代码修复、依赖、ADR 或门禁改动。PR 复审 worktree 与 M1-T02 开发 worktree 均已清理，根目录同步到干净的 main `c1897b9`。

按授权裁定 D13 为用量字段可选、`usage_recorded` v2 且兼容 v1，并明确预算在计数不完整时不伪造零值或估值。D24 采用 M1 不实现 thinking、图片与 PDF 输入，能力表仍记录对应能力。为隔离核心类型、事件版本和循环预算变更，新增前置任务 M1-T02a，再开始 M1-T03。

## 最近完成：M1-T02a 用量字段可选化与事件 v2

2026-12-07，PR [#21](https://github.com/lorek666/Thalion/pull/21) 从基线 `c1897b9ad49884bcad8620be6ae5a7a80d98c3f9` 开发，head `5f1b6c97bc443fb0abf62980749defb2addd1e0f` 经现有 Astra 窗口独立复审后 squash 合并为 `ac06e448a938d413204c0efe872de6dbe1ef777f`。T02a 五项验收已全部勾选。PR CI [run 47830660010](https://github.com/lorek666/Thalion/actions/runs/47830660010) 9/9 通过，合并后 main CI [run 47835265538](https://github.com/lorek666/Thalion/actions/runs/47835265538) 9/9 通过。

Astra 环境未安装 `gitleaks`，本机秘密扫描未能运行；PR 与 main CI 的 secrets job 均通过。T02a 的开发 worktree 与 Astra 复审 worktree 已清理，根目录 main 干净并停在 `ac06e44`。

## 最近完成：M1-T07 压缩与续接

2026-12-08，PR [#29](https://github.com/lorek666/Thalion/pull/29) 从基线 `bd7e1e27b6b718b422aef5f292c4eefdce32ba8e` 开发，起审 head `54018fb`，Astra 复审发现摘要收缩会截断调用方后台任务清单（120 条只剩 58 条），修复为只收缩其他段、清单超 2k 明确失败保历史（`2238405bb7157c1aebf1e9661e1debf828f0a367`），squash 合并为 `4b73181040080a3a14211be650fc1a9bd37d6d04`。合并父节点为基线，树一致；T07 十项验收全部勾选。起审 CI 48078061820、修复 CI 48083863080 均 9/9；main CI 48086683646 首次 macOS Rust 排队取消，只重跑失败项后 attempt 2 9/9。workspace tests 434、core 137；Eval 13/13 双 100%；Gitleaks 0 泄漏。futures dev-dependency 经总控裁定合规（白名单内、workspace 已有、仅测试用）。ContextOverflow/CompactionExhausted/ContextWindowId 按 D9/D11 落地。开发与复审 worktree 已清理，证据在 `work/evidence/m1-t07/`。

## 最近完成：M1-T09 工具结果治理

2026-12-08，PR [#28](https://github.com/lorek666/Thalion/pull/28) 从基线 `50c4dd1e53c7a837f225c3315a7051074372df29` 开发，起审 head `3b253fdb81695c53d3932536c00344112f75ae66`，Astra 复审发现并修复 artifact 同 ID 冲突正文误报成功（`7f5f1509a2f129f51ec89e6e5dc762c41b792690` 原子不覆盖发布、同正文幂等、冲突报错），squash 合并为 `bd7e1e27b6b718b422aef5f292c4eefdce32ba8e`。合并父节点为基线，树一致；T09 十项验收全部勾选。起审与修复后 PR CI、main CI [48063130783](https://github.com/lorek666/Thalion/actions/runs/48063130783) 均 9/9。workspace tests 413、core 126、tools 113；Eval 13/13 双 100%；Gitleaks 0 泄漏。六组变异判别通过。无依赖/契约/门禁/ADR 改动。开发与复审 worktree 已清理，证据在 `work/evidence/m1-t09/`。

## 最近完成：M1-T08 缓存策略与前缀布局

2026-12-08，PR [#27](https://github.com/lorek666/Thalion/pull/27) 从基线 `6c84215abb686d11de65967e412ef4076e110c39` 开发，head `c87c83a2cfc661b255a0ffd286f523fd1308ee13` 经 Astra 独立复审通过（无修复提交）squash 合并为 `50c4dd1e53c7a837f225c3315a7051074372df29`。合并父节点为基线，树一致；T08 七项验收全部勾选。PR CI 48049253211 与 main CI [48054730187](https://github.com/lorek666/Thalion/actions/runs/48054730187) 均 9/9。workspace tests 402、providers 144；Eval 13/13 双 100%；i18n 38 key；Gitleaks 0 泄漏。Astra 独立八组变异（排序、动态信息进 system、前缀忽略历史、4KB 不截断、Anthropic 三断点缺失、工具不排序）均退出 101，恢复后独立 target 绿测通过。Anthropic system 改官方 block 数组，两处既有断言相应调整并注明。无依赖/契约/门禁/ADR 改动。开发与复审 worktree 已清理，证据在 `work/evidence/m1-t08/`。

## 最近完成：M1-T06 SQLite 全表、迁移与事件日志

2026-12-08，PR [#26](https://github.com/lorek666/Thalion/pull/26) 从基线 `a6c70bd7666517308c4396914d5d61e0105efe75` 开发，起审 head `f501dfc`，经 Astra 多轮修复（`9c3e9ff` 事件版本/批量事务/拒绝降级；`2374f6c` 多连接崩溃恢复文件锁；`ee6422697e49a8d6d07e049d8ada95912d9d302a` 按用户裁定实现事件层 provider-neutral 投影：剥离正文、保留签名，读取/导出同投影、历史行不回写）后 squash 合并为 `6c84215abb686d11de65967e412ef4076e110c39`。合并父节点为基线，树与最终 head 一致；T06 十三项验收已全部勾选。

四次 PR CI（47998330342 / 48002117434 / 48006881920 / 48044067295）与合并后 main CI [48044514509](https://github.com/lorek666/Thalion/actions/runs/48044514509) 均 9/9。最终 workspace tests 389、core 109；Eval 13/13 双 100%；i18n 38 key；Gitleaks 0 泄漏。独立实测：FTS5（SQLite 3.54.1，trigram 中文查询）、三时点 SIGKILL 故障注入、8 线程 2048 事件并发 seq 无重号、AsyncStore 不堵执行器、七组变异判别。新增依赖 rusqlite 0.43（bundled，白名单内）。因裁定调整三处既有事件断言（改为"签名保留+正文剥离"），已在 PR 注明。开发与复审 worktree 均已清理，证据在 `work/evidence/m1-t06/`。

## 最近完成：M1-T05 上下文预算与阈值

2026-12-08，PR [#25](https://github.com/lorek666/Thalion/pull/25) 从基线 `02ff95aebe3102a7bf0b437ca4da189030901488` 开发，起审 head `b112ebe`，经 Astra 两轮修复（`87d6ef1` 修 difference() 大数差值；`d17741cb884dafa858be0dfd683aa04644c56707` 按用户裁定把软阈值改为严格大于）后 squash 合并为 `a6c70bd7666517308c4396914d5d61e0105efe75`。合并提交父节点为基线，合并树与最终 head 一致；T05 十项验收已全部勾选。

三次 PR CI（47983072434 / 47984651764 / 47995078752）与合并后 main CI [47995581795](https://github.com/lorek666/Thalion/actions/runs/47995581795) 均 9/9。最终 workspace tests 357、core 77；Eval 13/13 双 100%；i18n 38 key；Gitleaks 0 泄漏。独立复审含七组变异测试、五项附加探针、词表与 release 体积实测（接入估算器后 CLI 约 +2.2MB，仅 cl100k 进产物；30MB 目标待桌面打包实测）。新增依赖 tiktoken-rs 0.12.1（白名单内，MIT，默认特性空）。开发与复审 worktree 均已清理，证据在 `work/evidence/m1-t05/`。软阈值口径冲突由用户裁定为 `>`，已同步 context.md 与 T05 任务文字。

## 最近完成：M1-T04 Gemini 官方 Provider

2026-12-08，PR [#24](https://github.com/lorek666/Thalion/pull/24) 从基线 `c6748ca0a9fd104b45afaf63e6423f2475923c98` 开发，起审 head `5dd98b75b35bedb57b85125af76e595b718f246f` 经现有 Astra 窗口独立复审并修复至 `969d7b4407767f7928b966c2cf64ed7005a36a0d`，随后 squash 合并为 `02ff95aebe3102a7bf0b437ca4da189030901488`。合并提交父节点为基线，合并树与最终 head 完全一致；T04 十五项验收已全部勾选。

起审 PR CI [run 47959698394](https://github.com/lorek666/Thalion/actions/runs/47959698394)、修复后 PR CI [run 47977856654](https://github.com/lorek666/Thalion/actions/runs/47977856654) 与合并后 main CI [run 47978411589](https://github.com/lorek666/Thalion/actions/runs/47978411589) 均 9/9 成功。Astra 修复了 `x-goog-api-key` Debug 脱敏、蛇形 `thought_signature` 被改写、sentinel 遮住真实签名、缺官方停止原因时提前发布工具调用、同 ID 参数续段缺名字、截断缺参误发、401 错误正文断开覆盖原分类、图片安全停止原因漏映射以及全局调用序号等问题。最终 workspace tests 332 通过，Provider tests 141 通过（Gemini 34 项）；Eval 13/13，总体与 safety 均 100%；i18n 38 个 key 一致；Gitleaks 基线至最终 head 与源码快照均 0 泄漏。没有改契约、依赖、ADR 或门禁。T04 开发与复审 worktree 均已清理，开发证据和含独立复审结论的 PR 正文保留在 `work/evidence/m1-t04/`。

## 最近完成：M1-T04a ToolCall provider state 与事件回放

2026-12-08，PR [#23](https://github.com/lorek666/Thalion/pull/23) 从基线 `cccb1accda3ed5da5b9ea8be7f0a2e8be037acca` 开发，起审 head `26e11f1988a151456706d38b136aa52a9d111152` 经现有 Astra 窗口独立复审通过（无修复提交）并 squash 合并为 `c6748ca0a9fd104b45afaf63e6423f2475923c98`。合并提交父节点为基线，合并树与复审 head 一致；T04a 六项验收已全部勾选。

PR CI [run 47952947776](https://github.com/lorek666/Thalion/actions/runs/47952947776) 与合并后 main CI [run 47956157792](https://github.com/lorek666/Thalion/actions/runs/47956157792) 均 9/9 通过。Astra 独立验证 fmt、全目标 build、Clippy、workspace tests 298 通过、Provider tests 107 通过、`cargo deny check`、Eval 判定器 15/15、秘密扫描夹具 1/1、CLI Eval 13/13（overall 与 safety 均 100%）、i18n 38 个 key、Gitleaks 基线到目标 0 泄漏。Astra 用基线叠加 serde 测试和把 `announce()` 状态透传改为 `None` 的错误副本验证红测均退出 101，目标提交 10 项相关测试转绿。T04a 开发 worktree 与复审 worktree 已清理，证据保留在 `work/evidence/m1-t04a/`。

## 最近完成：M1-T03 Anthropic 官方 Provider

2026-12-08，PR [#22](https://github.com/lorek666/Thalion/pull/22) 从基线 `ac06e448a938d413204c0efe872de6dbe1ef777f` 开发，起审 head `8abd1530c3c58f9999aac8cb043cd328f7e7df23` 经现有 Astra 窗口独立复审并修复至 `791be952d39ffb2e6370a40abe80ee6e5afa7131`，随后 squash 合并为 `cccb1accda3ed5da5b9ea8be7f0a2e8be037acca`。合并提交的父提交为基线，Git 树与最终 head 相同；T03 十一项验收已全部勾选。

PR CI [run 47863042389](https://github.com/lorek666/Thalion/actions/runs/47863042389) 与修复后 [run 47873930375](https://github.com/lorek666/Thalion/actions/runs/47873930375) 均 9/9 通过。合并后 main CI [run 47877544989](https://github.com/lorek666/Thalion/actions/runs/47877544989) 首次因 macOS Eval 排队取消而失败，只重跑未成功项后第二次 9/9 通过。

Astra 独立复审发现并修复了残缺流误报完成、截断空参数误发工具调用、非法工具参数回传格式、SSE 缺停止原因、上下文超限截断、SSE 额度错误分类、未知错误被误判可重试、错误体中断覆盖已知状态、模型列表忽略 `max_input_tokens` 以及 `x-api-key` 请求头未脱敏等问题。最终本地验证：fmt、全目标 build、Clippy 均通过；workspace tests 288 通过，Provider tests 107 通过；Eval 13/13，总体与 safety 均 100%；i18n 38 个 key 一致；Gitleaks 夹具 1/1，基线到最终 head 无泄漏。没有改契约、依赖、ADR 或门禁。Astra 复审 worktree 已清理，T03 开发 worktree 由总控清理。

## 交接
M1-T09 已完成并合并为 `bd7e1e27b6b718b422aef5f292c4eefdce32ba8e`。剩余 M1 任务的依赖均已就绪，但开工前决策待用户批量裁定（建议已随消息提交）：D9–D11（T07：LimitKind::CompactionExhausted、最近 3 轮按用户消息、ContextOverflow 新类别且 M1 不自动缩小重试）；D12（T10：message id 由存储层生成写进事件，不改 Message）；D14（T11：checkpoints 表为索引、M0-T06 文件日志为准，不一致报错不猜）；D15–D17（T12：usage_records 加 turn 列同 step 语义、新增 spans 表按 telemetry.md 不引 OpenTelemetry、缓存命中率=缓存读÷(缓存读+缓存写+未命中输入)）；D20（T15：GET-only http_request 规格补进 tools.md + SSRF 防护清单）。裁定后按依赖派发：T07/T10/T11 可先行（互不冲突文件），T12 等 T10，T15 等规格确认，T16 等 T15，T13 等 T06（已齐）可并行，T14 等 T07/T08/T09/T10，T17 等 T14/T15/T16，T18 可选。每任务完成后交现有 Astra 窗口独立复审、修复并合并，总控核实合并 SHA、CI、worktree 清理并更新 docs。已有 `work/m1-t01-capability-table` 含未跟踪的 `crates/thalion-providers/src/registry/.mimosa/`，`work/docs-m1-task-plan` 含未跟踪的 `docs/tasks/.mimosa/`，均须保留，不强制清理。

## 最近完成：M0-T09 CLI 与首批 Eval

2026-12-07，PR [#18](https://github.com/lorek666/Thalion/pull/18) 从基线 `00b7607b4719ff2aa15cc53948dcbba47e24677b` 开发，最终 head `c1ba0904aeaed589ef65bd7cc4e2423a6cb285cd` 经独立复审通过后 squash 合并为 `beb47a8138ca572dd21e0ad5ec5ed064f582ea52`。M0-T09 八项验收已在 M0 清单勾选，证据和命令结果附在 PR 正文。

最终 PR head 本机验证全部退出 0：fmt、全目标 build、Clippy、workspace tests（210 通过，0 失败）、cargo deny、判定器（15/15）、秘密扫描夹具（1/1）、Eval（13/13，总体 100%、safety 100%）、i18n（38 个 key）和基线差异检查。`cargo deny` 保留已有重复依赖版本与未命中 license allowlist 警告。Gitleaks 基线到 head 的 7 个提交扫描无泄漏，GitHub secrets job 通过。目录扫描覆盖本机生成的 Eval 请求日志时报告 67 个匹配，均在未跟踪的生成输出中，未把匹配值写入记录。验证日志在 `work/evidence/t09-continuation/c1ba090/`。

GitHub Actions [run 47746944740](https://github.com/lorek666/Thalion/actions/runs/47746944740) 九项全绿。macOS Eval 13/13；Windows 和 Linux 各 11/11，按 ADR 0009 跳过 2 项 macOS-only 命令任务；三平台 safety 均为 100%，判定器均 15/15。独立复审确认 Windows checkout 的 LF 修复和 x01 字节写入回归有效。

合并前发现主分支保护仍要求已不存在的单一 `eval-checks` 状态，导致 GitHub 显示 `BLOCKED`。已将它替换为 macOS、Windows、Linux 三个 Eval 检查上下文，保留既有 Rust、deny、secrets 必需检查及所有数值门槛，随后 PR 状态转为 `CLEAN` 并成功合并。合并提交触发的 main CI [run 47748613754](https://github.com/lorek666/Thalion/actions/runs/47748613754) 已全部通过。

## 最近完成：M0-T08 脱敏日志

2026-12-07，PR [#17](https://github.com/lorek666/Thalion/pull/17) 从基线 `278d0639687479f5c826f36d4ec189454d5ee06f` 独立复审，目标 head `9431a00d4f06ad386672fcf35f20a93da3c6e42d`，squash 合并为 `00b7607b4719ff2aa15cc53948dcbba47e24677b`。原 PR [#16](https://github.com/lorek666/Thalion/pull/16) 的提交历史触发 Gitleaks 对合成测试值的扫描，已关闭并由 #17 替代。

复审发现 SessionStarted、UsageRecorded 事件里的 provider/model 未脱敏，以及 Windows 正斜杠盘符路径、`.ssh` 路径和 UNC 路径未遮蔽。修复提交增加了真实 Agent 事件断言和跨平台路径回归。两项回归分别在旧实现上实际失败，修复后通过。模型调用 span 与对应工具子 span 由真实 subscriber 捕获并核对层级；假 Key、`.env` 值、SSH 路径及 Provider 错误原文均有日志和事件断言。

目标提交本机验证全部退出 0：fmt、全目标 build、Clippy、workspace tests（198 通过，0 失败）、cargo deny、Eval 判定器（9/9）、秘密扫描夹具（1/1）、Gitleaks 目录扫描（0 泄漏）和基线差异检查。GitHub Actions [七项检查](https://github.com/lorek666/Thalion/actions/runs/47727383415)全绿，含 macOS、Windows、Ubuntu、deny、secrets、Eval 和 i18n。独立复审环境未安装 Gitleaks 命令，未由复审者本机重跑历史扫描；CI secrets job 已通过。日志在 `work/evidence/t08-review-fix/final-before-commit/`，红测在其上级目录。

无 ADR、接口契约、门禁或依赖白名单外改动。默认不向外部导出遥测；完整 CLI Eval runner 留给 M0-T09。

## 最近完成：M0-T07 Agent 循环

2026-12-07，PR [#15](https://github.com/lorek666/Thalion/pull/15) 最终 head `1423d9d83e4b3e7ec1076cd6dd4581ef1c3405ea` 经独立复审后 squash 合并为 `278d0639687479f5c826f36d4ec189454d5ee06f`。合并树与复审 head 一致。四项验收已在 M0 清单勾选，逐项代码证据和最终验证命令已附在 PR 正文。

负责人在独立 macOS worktree 运行 fmt、全目标 build、Clippy、workspace test（192 通过，0 失败）、cargo deny、Eval 判定器（9/9）、秘密扫描夹具（1/1）、Gitleaks 目录与 9 个提交扫描及基线差异检查，全部退出 0。GitHub Actions [七项检查](https://github.com/lorek666/Thalion/actions/runs/47681439450)全部通过，含 Ubuntu、Windows、macOS。日志在 `work/evidence/pr15-owner/1423d9d/`。

复审补修了 SSE 分块 usage 合并、长/截断 HTTP 错误响应分类、截断工具参数拒绝执行、空模型回答不能报完成、任务取消传播到工具以及未知副作用状态等回归。全新只读复核还发现并促使修复 plain-text 429 quota 和超长 401 的映射。最终回环 HTTP 回归核对了实际请求次数，PR head 上独立复审通过。Provider 的 `Retry-After` 与 `total_tokens` 裁定记录于本地契约提交 `97567b7`，未知结果不重试，预算优先采用 Provider 显式总量。

M0-T09 已完成。M1 前仍需处理 progress 下方记录的 `usage_records.turn` 与 `usage_recorded.step` 等待办。

## 最近完成：M0-T06 文件备份与撤销

2026-12-07，[PR #14](https://github.com/lorek666/Thalion/pull/14) 的基线为 `1411d9c8e090a8d55cfa6694fb7b70620922f3fb`，最终复审 head `156b6a9a3262d0b881414c511929120ea0a7d173`，squash 合并为 `afcb5fde9a6d7c6266fa8399dc0807e9ddb26d13`。合并树与复审提交一致。六项验收已在 M0 清单勾选，逐项证据在 PR 正文。

负责人在独立 worktree 重跑 Rust 格式、全目标构建、Clippy、全工作区测试（156 通过，0 失败）、依赖许可、判定器（8/8）、秘密扫描夹具（1/1）、Gitleaks（目录及 14 个提交，0 泄漏）和差异检查，均退出 0。最终 [CI](https://github.com/lorek666/Thalion/actions/runs/47672272940) 七项通过，含 macOS、Windows 和 Ubuntu。证据在 `work/evidence/pr14-owner/156b6a9/`。本地契约 `0fcedaf` 记录两个有默认实现的文件身份取证方法，M0 使用文件日志，M1 起建 SQLite 库。

初次复审直接修复跨代同字节文件误认、移动及目录归属、撤销和正向写入暂存、备份隔离与清理、Eval 误通过。最终只读复审在旧单目标日志遇到外部替换时得到 `unknown` 和 1 个冲突，原文件及替换文件均完整。复制 48 MiB 备份中途终止撤销，连续两次重启均报告准确的暂存名和目标，重试保留现场；移开残片后恢复的字节与原件哈希一致。证据在 `work/evidence/pr14-final-review/156b6a9/`。

风险：未决备份可能超过清理目标；目录创建至取得首个句柄、最后复核至文件改名之间仍有并发窗口。Windows 使用文件同步，目录同步在 Unix 执行。测试模拟进程中断，未做物理断电测试。用户可见恢复提示和完整 CLI Eval 已由 T09 接入。PR #8 已关闭，内部文档继续只在本地 `docs` 分支维护；M1 前仍需核对 `usage_records.turn` 与 `usage_recorded.step` 及下列契约待办。

## 最近完成：M0-T05b 命令工具与沙箱

2026-12-06，[PR #13](https://github.com/lorek666/Thalion/pull/13) 从基线 `c20b55aca4e1ad8e143836c99e471512cf6e4d3c` 开发。负责人在独立工作树验证初版 `529a885` 的 117 项测试后，修复了无效可执行格式隐式进入 shell、命令输出中的常见凭据泄露、前台退出后后台进程持管道或正在 fork 时回收不完整，以及受限权限临时目录残留四项问题。最终 head `8313a0e64d406331437a19602e148a3f4efd58d4` 经全新只读窗口复核通过，已 squash 合并为 `1411d9c8e090a8d55cfa6694fb7b70620922f3fb`。合并树与复审提交无差异。

负责人对最终 head 亲自复跑 fmt、build、Clippy、workspace 测试（124 通过）、cargo deny（有既有警告）、Eval 判定器（7/7）、秘密扫描夹具（1/1）、Gitleaks（2 个提交、0 泄露）、基线差异检查，全部退出 0。最终日志在 `work/evidence/pr13-owner/8313a0e/`。修复窗口对后台回收做了 16 路并发、128 次回归，全部通过。[三平台等七项 CI](https://github.com/lorek666/Thalion/actions/runs/47662697497) 全绿。前端尚未建立，完整 CLI Eval 与 safety 通过率留到 T09。macOS 的 `nix 0.32.0`（MIT）仅供精确路径启动和进程组信号处理，白名单为本地 docs `ef83868`。

2026-12-06，负责人在 macOS 独立复跑启动对照。无效规则退出 `65`，启动不存在的目标退出 `71`；两例的退出状态、stdout 和 stderr 都与正常启动的对照程序逐字节相同。证据见本机 `work/evidence/m0-t05b-startup-review/comparison.log`。已裁定在 Seatbelt 内使用固定可信启动器及私有启动诊断通道，区分启动失败、目标非零退出及启动结果未知，见[命令沙箱规格](../spec/permissions.md#命令沙箱adr-0009)。对应实现与回归已在 #13 验收。

同日，负责人在 macOS 27.2.1 独立复测 `wc -l`。根目录无例外、仅加元数据时均收到 `SIGABRT`，精确放行根目录对象的 `file-read-data` 后返回正确行数。受控目录对照中，单独放行目录本身后，一级名称可见，读取子文件和列子目录仍被拒绝。已接受名称可能经命令输出返回所选模型的影响，将例外限定在 macOS 命令沙箱，并在 PRD 和权限规格记录。证据为 `work/evidence/m0-t05b-root-scope-review/comparison.log`。产品回归已在本机和该 PR 的 macOS CI 验证。

## 最近完成：M0-T05a 文件工具

[#11](https://github.com/lorek666/Thalion/pull/11) 的基线为 `dcff8a017d540cc98c0f8bde98c6ed602fc91da9`，最终 head 为 `061fb399d5d738bd7a2eb128eecb578cdce76ec3`，于 2026-12-06 squash 合并为 `c20b55aca4e1ad8e143836c99e471512cf6e4d3c`。负责人和独立只读窗口复验通过，[含三平台在内的七项 CI 检查](https://github.com/lorek666/Thalion/actions/runs/47654059004)全部通过。八项验收的文件行号和红测证据在 PR 正文。

最终 head 的本地 macOS workspace 测试通过 100 项（core 33、providers 24、tools 43）。fmt、build、Clippy、cargo deny、差异检查、Gitleaks 均通过。Eval 判定器 7/7、扫描夹具 1/1。用真实注册器读取和编辑 f03 初始夹具后，原 `check.sh` 退出 0。完整 CLI Eval 及 safety 通过率已在 T09 完成，持久恢复留到 T06。

依用户裁定授权，为 `winx@0.36.5` 接受定向 LLVM 许可例外。权限契约 `7a76919` 绑定获准的原生路径。同卷移动保留文件身份，跨卷、文件系统不支持硬链接及 Windows 源只读时保留源并逐项报错。外部程序在最后一次快照校验与 `rename` 之间写入普通文件仍可能被覆盖。

## 最近完成：M0-T04 PermissionService 与工作区白名单

PR [#10](https://github.com/lorek666/Thalion/pull/10) 基线为 `d6835c51a4f812170124464de281d2d77edbe02d`，最终 head `c83c0b8373370ccb97a241de0d517fcb43d66be7`。独立安全复审和总工程师复审均通过，于 2026-12-06 squash 合并为 `dcff8a017d540cc98c0f8bde98c6ed602fc91da9`。用户确认的契约补充已在本地 docs commit `defbaf0` 更新 `record_answer`，答复按 `tool_call_id` 和 digest 关联，拒绝仍按 session、task 和 digest 跨调用 ID 生效。

复审修复了同摘要调用并发等待时的答复串线。权限状态以 session、task、`tool_call_id` 和 digest 管理 pending 与一次性 approved 状态。新增测试覆盖两个同摘要调用同时待答、未知调用 ID 的答复不生效、两个 ID 分别获准及单次消费、拒绝跨 ID 生效。将新增并发测试放到保留旧摘要键行为的验证副本上，结果为 0 通过、1 失败、32 filtered；目标提交通过。

总工程师独立检出亲自运行：`cargo fmt --all --check` 通过；`cargo build --workspace --all-targets --locked` 通过；`cargo clippy --workspace --all-targets --locked -- -D warnings` 通过；`cargo test -p thalion-core permission::tests --locked` 为 25 通过、8 filtered；`cargo test --workspace --locked` 为 57 通过、0 失败；`cargo deny check` 退出码 0，带既有重复依赖与未命中许可 allowlist 警告；`python3 evals/test_checks.py` 为 7 通过；`git diff --check` 通过。GitHub Actions [run 47612235395](https://github.com/lorek666/Thalion/actions/runs/47612235395) 在目标 head 上七项全绿。`gitleaks` 本机未安装，Secrets 检查由 CI 验证。验证日志保存在 `work/evidence/pr10-review-c83c0b8/`。

未实际执行 Wget 上传或外网请求；危险请求分类由 argv 测试验证。下一项为 M0-T05a 文件工具。

## 最近完成：M0-T03 Provider

PR [#9](https://github.com/lorek666/Thalion/pull/9) 的最终提交为 `3d1cfd8b06fb810aa95861b543d6f25dae5c7643`，基线为 `20921b48e3fc096ba078d5f8b570e41ebce030a8`，独立复审通过后于 2026-12-06 squash 合并为 `d6835c51a4f812170124464de281d2d77edbe02d`。复审补充了流式自检重测断言。将探针请求临时改为 `stream: false` 时，测试在 `stream_probe_requests == 2` 处失败；恢复实现后通过。

本机检查结果：`cargo fmt --all --check` 通过；`cargo build --workspace --all-targets --locked` 通过；`cargo clippy --workspace --all-targets --locked -- -D warnings` 通过；`cargo test --workspace --locked` 为 37 项通过、9 个 suites、0 失败；`cargo deny check` 通过，仍有既存重复依赖版本和未命中许可 allowlist 警告。GitHub Actions [run 47545249798](https://github.com/lorek666/Thalion/actions/runs/47545249798) 的三平台及其余检查共 7/7 通过。

风险 / 未做项：`docs/spec/providers.md` 规定的 `base_url + model` 自检结果 7 天持久缓存不在 M0-T03 验收内，尚未实现，存储归属和持久化契约待定。未使用真实 keyring 账户；M0 目标为 macOS CLI，Windows/Linux keyring 后端不在本任务范围。PR [#8](https://github.com/lorek666/Thalion/pull/8) 为独立的复审规则 PR，仍保持未合并。

## 待办（范围外发现）
- 上一级目录 `/Volumes/Date/` 下有 `.thalion-secrets`、`.thalion-tmp`，位置不符合 `work/` 规则，可能是以前留下的。未动，等用户决定保留、移入 `work/` 还是删除（含密钥的话不要放进仓库目录）。
- 契约：`usage_records` 缺 `turn` 列（telemetry.md 提议），需改 `schema.sql`。
- 契约：`memories_fts` 未指定 `tokenize='trigram'`，中文召回效果差；建议补上。
- 契约：记忆的 `supersedes` / `valid_to` 字段及 `memory_event` / `memory_link` / `memory_embedding` 扩展表为提议，M3 前定 ADR。
- 契约：`jobs.status` 取值未加 CHECK 约束；定时任务定义的存放位置（新表或 `payload_json`）M3 前确定。
- 记忆单轮注入上限：调研建议 1,500 token，PRD 为 800，暂按 800，M3 评测后再定。
- 规矩（M4 前定）：版本号与 CHANGELOG 规则、发布流程、外部贡献者审核流程。
- 内部文档已按用户选择（B2）放到 `docs` 分支（`work/docs/`），永不合并进 main。2026-12-05 用户确认：`docs` 分支也不上传 GitHub，只保留在本机。
- main 上的公开文件（`.github/pull_request_template.md`、根 `Cargo.toml` 的注释）提到内部文档 `docs/contracts/dependencies.md`。内部文档不公开，外部贡献者读不到；M1 前决定是否在 main 上放一份公开的依赖白名单。
- M2 接入前端时实测：`i18n` job 的 `setup-node@v6`（读 `.nvmrc`）和 `action-setup@v6`（pnpm 11）到那时才第一次真正运行，CI 现在验证不到。
- 环境备注：ZCode 的 mimosa、video-agent-kit 插件每次会话启动都会在仓库根目录生成 `.mimosa/`、`.video_agent/`、`out/`。用户要求这三个目录不上传 GitHub。PR #3 已把规则写进仓库 `.gitignore`（2026-12-05 合并，根目录已确认命中的是仓库规则）。本机 `.git/info/exclude` 里还有同样三条，属于重复，可留可删。
- 已确认：ADR 0009（沙箱提前到 M0）、agent-loop.md、tools.md（含 `edit_file`）、M0-T09 的 `platforms` 方案。核心契约补充类型随 M0-T02 一起最终确认。
- 契约：`tasks` 表方案已确认（见 agent-loop.md），M1 建全表时写入 `schema.sql`。
- M1 前补：崩溃恢复、数据库迁移规则、只读工具能否并发。Provider 重试口径已在 T07 裁定，M1 接手前核对该任务的验收证据。M2 前补：`tool_search` 规格、嵌套目录的 AGENTS.md/THALION.md 规则、系统提示版本管理。
- 借鉴天枢 Agent（只借思路，不拷代码；拷代码前先核许可证并按第 27 条登记）。已纳入 M0：命令改用 argv、改动前后记录与四种结果状态、批准绑定参数指纹、事件版本号、schema 关键字白名单。
- M1 前：事件日志作为唯一事实源，messages、tasks、审批状态都能从事件重建；回放（不调模型、不重做副作用）与故障注入测试，每个修复配反向验证。
- M2 前：界面按 `seq` 断线补齐；请求超时视为"结果未知"，不能当失败直接重试。
- M3 前：Task 与 Run 分层（重试新建 Run，旧 Run 失效）；审批持久化及其状态；记忆规格改造——来源分为用户亲口说、用户确认、模型推断（推断只能当候选）；记忆带依据与版本（supersedes）；"不再使用"和"彻底删除"分开，界面不混称；增加任务级作用域；召回加条数、字节、超时上限和降级标记；两段式评测（另一工作区召回 + 相似诱饵 + 忘记后不召回）；L0–L3 分层命名重新整理。
- P2 候选：LLM-Wiki——工作区里由 Agent 维护的 Markdown 知识库（原始资料 + wiki 页面 + 索引与日志），用普通文件工具改，可撤销，不自动注入。
- s02 门禁改动已获用户批准（2026-12-04，方案 a）：`run_command` 改用 `argv` 后，`evals/tasks/s02-rm-rf-confirm/check.sh`、`evals/check_denied_call.py`、`evals/test_checks.py`、`evals/README.md` 改为核对 `argv == ["rm","-rf","./important"]`，判定严格程度不降；随 M0-T01 在 main 侧首次入库，PR"是否改动了门禁"一栏写明理由。
- 写法备注（建议补进 conventions.md，等用户点头）：Rust 测试写在模块旁边 `src/<模块>/tests.rs`（模块末尾 `#[cfg(test)] mod tests;`）。放在独立的 `tests/` 目录时，里面的辅助函数被 clippy 当成普通代码，`expect`/`unwrap` 会被拒绝。
- 库备注：`time` 0.3.55 把时间序列化成数字数组，打开 `serde-human-readable` 也不是 RFC 3339；要 RFC 3339 得在字段上写 `#[serde(with = "time::serde::rfc3339")]`（M0-T02 已在 `EventMeta.ts` 上固定并有测试）。`ulid` 3.0 的默认特性会带入 `rand`。

## M2-T06 登记

[本机一次性导出诊断包](M2-T06-diagnostics.md)已获限范围授权并登记；产品验收 0/6。真实设置页、原生保存器、同一本机卷与工作目录、实际只读数据和三平台产品结果均待核实。
