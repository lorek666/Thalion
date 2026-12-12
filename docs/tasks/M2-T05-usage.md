# M2-T05：本机 Token 看板

依据 PRD §5.5、§8 与[可观测性规格](../spec/telemetry.md)。D15 的一步是一次模型调用；D17 用可核实分母的 token 加权，不能平均各次百分比。历史记录已含实际与估算字段，本项不改事件、表结构、价格或阈值。

1. **读模型**：按会话、会话内任务、供应商内型号查看持久化用量。一页只返回有限个汇总，不暴露原始事件、目录、对话、文件、凭据或可执行操作。明确无数据、缺字段、零和部分报告的差别。累计 token 不在 JavaScript 中损失整数精度；分别给出估算输入和真实字段的覆盖次数。没有兼容缓存口径或分母为零时不报命中率。
2. **窗口接线**：本机用户可主动打开看板，不需发消息或触发模型连接。三种分组可切换、翻页、刷新和返回；保留中文与英文，过期请求不改写新视图。不从价格表估算货币费用。诊断包导出另做，不能把文件访问权附在查询上。
3. **验收**：对照真实 SQLite 的既有 usage 和 span 投影，混用多种字段、缺失报告、显式零、同名异供应商和跨页组，逐项验证。原生窗口用合成任务的实际持久化数值验看板；离线夹具、托管 CI、真人体验和发布证据分开记录。

看板汇总已经持久化的记录，T04 回执继续呈现进行中的轮次。

## 2026-12-12 验收进展

- 用量读模型草稿 `a54e8ca` 已接入主线 `f050416` 并推送。已关闭的历史库原文件和字节保持一致。活动 WAL 可见已提交的 16 tokens，且隔离未提交的 99 tokens。辅助文件不完整或数据库正在打开和关闭时，窗口可以刷新重试。存储回归 94/94，冻结检查 17/17，Rust 664/664、前端 58/58，两模式 Eval 各 53/53、安全各 3/3。[修复回执](../../../evidence/m2-t05-usage-summary/passive-wal-followup.md) · [#58 草稿](https://github.com/lorek666/Thalion/pull/58) · [候选 CI](https://github.com/lorek666/Thalion/actions/runs/48852744461)
- 双语窗口本机候选 `291db54` 叠加在上述草稿上。冻结检查 17/17，Rust 664/664、前端 61/61。四个隔离的 macOS WebView 进程各从真实 Tauri 查询核对了空档与持久化的会话、任务、型号总量，覆盖英语、简体中文、仅对话及部分撤销。控制器回归验证分页、过期回执与刷新。[原生回执](../../../evidence/m2-t05-usage-window/wal-window-organizer.log)
- 后端最终头 `fcb67d5` 的三平台 CI 首轮 9/9，Windows 已通过历史 SQLite 锁和辅助文件复验。产品树以同样的内容合并为 `d5230696eeeebf661092128334e8c6ff5ce6ce47`，本机 `main` 已同步。[#58](https://github.com/lorek666/Thalion/pull/58) · [候选 CI](https://github.com/lorek666/Thalion/actions/runs/48855313097) · [主线 CI](https://github.com/lorek666/Thalion/actions/runs/48859016073)
- 窗口以 `d523069` 为基线，草稿头 `7f2df49` 在本机 17 项检查与四个原生 WebView 场景均通过。窗口与后端的托管验收目前分别核对。[#71](https://github.com/lorek666/Thalion/pull/71) · [候选 CI](https://github.com/lorek666/Thalion/actions/runs/48859959788) · [本机原生回执](../../../evidence/m2-t05-usage-window/merged-backend-native-usage.log)
- **T05a 主线验收完成。** `d523069` 的主线首轮为 8/9，macOS Eval 在零步骤时取消。仅补跑该作业后第二轮 9/9。候选与合并的 Git 树一致，专属工作树已移除。[主线复验](https://github.com/lorek666/Thalion/actions/runs/48859016073/attempts/2) · [#58 收据](../../../evidence/m2-t05-usage-summary/receipt.md)
- **T05b 窗口复验中。** macOS 托管首轮在会话汇总失败。本机通过路径别名复现，SQLite 回报 1550。修订头 `43c67e1` 解析宿主选定的资料目录，保留数据库文件和辅助文件的链接检查。本机 12 项看板存储回归及四个路径别名 WebView 场景通过，整仓 Rust 665/665、前端 61/61、两模式 Eval 各 53/53、安全各 3/3。[修订候选 CI](https://github.com/lorek666/Thalion/actions/runs/48864585062) · [原生回执](../../../evidence/m2-t05-usage-window/alias-fixed-native.log)
- **T05b 已合并。** 候选 `159aea8` 的 CI 首轮 9/9，macOS 与 Windows 各核对四个原生 WebView 场景。合入 `00633bbf95ae38f06b002e9f624df588dd95140a`，本机主线已快进，待主线 CI 签收。[候选 CI](https://github.com/lorek666/Thalion/actions/runs/48867094415) · [主线 CI](https://github.com/lorek666/Thalion/actions/runs/48871590636)
- **T05b 主线已验收。** macOS Rust 作业首轮在执行前取消，单独补跑后第二轮 9/9。两平台主线各四条原生窗口回执已核实，候选与合并树相同，专属工作树已移除。[#71 收据](../../../evidence/m2-t05-usage-window/receipt.md)
