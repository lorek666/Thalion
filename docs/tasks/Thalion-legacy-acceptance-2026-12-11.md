# 泰然遗留项验收交接（2026-12-11）

这是本机证据索引，不是验收签字。范围以 [PRD v1.3](../../PRD.md) 和原任务单为准，不增删条款或调整勾选。受保护 main 本次只读确认仍为 `1dc5e41250650565493630a72d458461d7777bab`、树 `ef73f6229b90b575c10d4c10f409ab572aae520f`；Mac 根工作树仍为 `317509b44a772bd89f11c2039b78175c02212e00`。两者不能混作测试基线。[#59 主线 CI](https://github.com/lorek666/Thalion/actions/runs/48666682939/attempts/1) 的 9/9 只属于该已合并提交，不用于下面的本机候选。

## 本机已有证据，尚未交付

- **M2-T03c｜同一中转站地址误要求重输 Key。** 候选树 `9d6fda691ad3c3db56498de216fd096dfa6d5f14` 只改前端判断和回归测试。ASCII HTTPS 根地址只差末尾斜线、默认端口 443 或主机名大小写时，界面可把原始地址和空 Key 发给宿主核对；不同主机、端口、路径仍不复用，宿主凭据绑定未改。Mac 原生 WebView 使用模拟宿主和假凭据，中英文各从 19/30 到 30/30；桌面套件 57/57，独立对照 34/34。全工作区 `cargo clippy --workspace --all-targets --locked -- -D warnings` 退出 0（32 秒；不执行测试）；两项定向原生纯内存测试各 1/1。本机仍缺全仓 Rust 测试与完整普通／强制压缩 Eval；未开 PR、未推送，也没有该树的三平台托管 CI。[开发回执](../../../evidence/dot-t03c-root-1dc5e41.7qdJ1R4C/receipt.md) · [独立复审](../../../review/dot-t03c-indep-1dc5e41.XRtcFCQh/independent-review.md) · [预检回执](../../../evidence/dot-t03c-qa-9d6fda69.biq1DMCA/receipt.md)（SHA-256 `15cd916d678b302b897178654c15ceca43d604903e575406dcd2a6313cd406b7`）。
- **M2 Eval｜仅登记已批准的四个普通场景。** `d04-keep-document-format`、`d05-edit-only-afternoon`、`f07-skip-archive-collision`、`r05-find-moved-note`；修订后的候选树 `59f76ad9879976ab31fe12b09d37e91244bc9cb4`，只触及授权的 13 个路径，任务清单在候选由 25 增至 29。未改 30 项上限、原有安全用例、配对门槛、锁或 CI。Mac 实跑本批普通／强制各 4/4；两项新增判定修订后错误结果 26/26 被拒，判定器定向 3/3。同一候选的完整回归、原安全集、`z01` 及三平台仍待实跑。未开 PR、未推送；主线仍 25，不能把候选 29 记为合入或 M2 的 50+。[独立复审及补丁](../../../evidence/dot-m2-four-independent-1dc5e41.qOgGrt2L/receipt.md)（SHA-256 `966ab28926fa8a2108abeb80a3332bbce6ca6ff5699bb072af1b8f8bde0ebbcb`）。
- **M2-T07a｜只读 MCP 目录分页。** 独立复审只通过了隔离的分页拼装子项：基于依赖候选树 `4d64bce28034147f66a060fa9998f6dfa5108e72`，原矩阵 15/15、增补后串行和四线程各 23/23（同一组）；只有终页才发布目录，旧版本及撤回最后观察者后的迟到页不发布。没有真实连接、握手或后续请求可供取消；可信本地服务配置、实际宿主接线与普通正式候选待办。未开 PR、未推送；[任务单](M2-T07-mcp.md)仍为 **0/5**。不含工具执行、权限扩张或发布。[独立复审](../../../review/dot-t07a-pages-independent.TDskKqt8/independent-review.md)（SHA-256 `66b72e7b9373f2ba4551501a0291271f53d5aaa5e198eeed60ce7d42720679ee`）。
- **M2-T06｜仅本地一次性诊断保存。** 冻结选择器的父窗设置不返回可核验的绑定结果；无选择也不能一概写成用户明确取消。选择器源码检查 12/12、纯内存回执分类 6/6，未打开系统保存器。统计侧源码核对 24/24，隔离夹具 15/15；区分已提交、无写入和结果不可核实，不把未知补零。正式产品仍禁用；需真实同窗设置操作、可证明本机的已授权目录、原子不覆盖保存、当前范围真实取数及三平台证据。[任务单](M2-T06-diagnostics.md)仍为 **0/6**，本轮无产品 ZIP 或权限变更。[选择器回执](../../../evidence/dot-t06-chooser-contract-1dc5e41.uSrUEOjJ/receipt.md)（SHA-256 `3ccd994d47970b18be83fd5a4446db787a12c31e970f6c4d7fc1696a4de6f5e5`） · [统计回执](../../../evidence/dot-t06-committed-stats-1dc5e41.auADwX15/receipt.md)（SHA-256 `686cc05c055ab19635c96b0bb63c18a6f132e8684c21fe5c682eb9ccaefd51e2`）。

上述候选不能先推送以替代规定的提交前预检。当前 Mac 会话下部分普通夹具所需的本地回环与原生子沙箱不具备可用条件；局部通过或以往主线结果均不填补缺项。保留原门禁，待同一候选在合规验证环境执行所需检查，再按既有规则复审、归档最终 PR 和合并 main 的实际结果。

## #58 与看板分页不能互相替代

- **M2-T05a｜历史用量统计。** [PR #58](https://github.com/lorek666/Thalion/pull/58) 仍为开放草稿，头 `33a0ab7cdc9edf891ce83f15b5a5ccafa2460fb5`（base `317509b44a772bd89f11c2039b78175c02212e00`）。[既有 CI](https://github.com/lorek666/Thalion/actions/runs/48565187325/attempts/1) 7/9，macOS Rust 与 Eval 均取消、0 步，记未验证。相对上一 PR 提交仅修正测试夹具。功能复测仍为 5/7：关闭的普通历史库会新增 WAL/SHM；只读位置的旧库返回 SQLite 1544；活动库能看见尚未 checkpoint 的最新提交。现有活动连接或内存统计不能代替持久历史。保留草稿和两项失败，不重跑 CI 代替修复。只有冷库两种形态正确读出且不增改文件、活动库看见最新已提交而非未提交的数据，无法确认时明确标不可用，才有条件复审读边界。[产品独立复审](../../../review/dot-pr58-feature-audit.4ocGZzPJ/independent-review.md) · [两项失败回执](../../../evidence/dot-pr58-passive-wal-33a0ab7/receipt.md)（SHA-256 `37cda2318f419696d4ebe69e0f02bcf78a6ec9671f797a32fd306d784d90745b`）。
- **M2-T05b｜看板分页。** 现有 13 项未提交内容全部保留；仅在隔离合成基线（`1dc5e41` 的 README 更新加上 #58 `33a0ab7` 的草稿代码）重放。真正的 Mac WebView/Tauri 从临时合成 SQLite 查询，会话、任务、供应商内型号各 23 组，按 20+3 分页，四个窗口共 40 次查询；独立边界测试另覆盖 24 种组数情况，无虚假下一页、重复或遗漏。最新证据不是主线自带看板，也未解决 #58、未推送或取得 Linux/Windows 验收。待后端独立复审通过后，针对届时精确候选重新接线和验证。[重放回执](../../../evidence/dot-t05b-replay-1dc5e41.OaVIFVUA/receipt.md)（SHA-256 `e428c97b1a52b51d2832d26ee48b92ff886f5afb78c48813439e333507a84200`）。

## 只能用真实操作完成的验收

| 项目 | 已核实的缺口 | 下一份所需证据 |
| --- | --- | --- |
| M1-T17 D25 | [手动入口](https://github.com/lorek666/Thalion/actions/workflows/provider-smoke.yml)已部署；三受保护环境 Secret 数均为 0，真实运行 0 次。它是限额账户的普通冒烟，不是制造 429。 | 负责人配置三个限额专用账户并按原保护规则审核；每服务绑定受保护 main SHA、运行链接、作业结论及脱敏回执。离线测试不替代。 |
| M2 首次安装与整理 | 正式新人观察 0 次，不能报完成率。已备空观察表、两份独立的五文件合成夹具和字节校验。 | 以经核验的 Mac 安装件和适用测试模型观察新人。打开安装包至正确五文件去向及撤销入口 ≤180 秒；逐人记时，另验逐字节撤销和在新夹具上拒绝。独立完成三步／开始引导 ≥90%，不与计时分母混算。 |
| M4 安装与更新 | 当前主线版本为 0.0.0，打包开关关闭；GitHub Releases 为 0，无正式包或更新恢复回执。旧内部 QA 包和三平台 CI 不替代。 | 记录实际安装件的版本、平台、SHA 与字节数（<30 MB）；同件核验 Mac Developer ID 与公证、Windows Authenticode、Windows/Linux 实机。验单独签名更新包、正常更新及失败恢复。 |

[交给验收负责人的清单、观察表和合成夹具](../../../evidence/dot-manual-acceptance-1dc5e41.0ux7altp/交给验收负责人.md)已在本机保存（清单 SHA-256 `1f1b28a5f4ebbb5a0852cb18602127b551b74340a233d9b5efbad9958cd79a77`）。仅准备材料和做只读状态核验，未触发工作流、访问真实凭据、签名、安装、联络参与者或发布。原任务单和 PROGRESS 中的验收结论不变。
