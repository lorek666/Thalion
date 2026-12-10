# 双语桌面源码指南：PR #59 合并证据

[PR #59](https://github.com/lorek666/Thalion/pull/59) 仅更新[中文 README](https://github.com/lorek666/Thalion/blob/1dc5e41250650565493630a72d458461d7777bab/README.md) 和[英文 README](https://github.com/lorek666/Thalion/blob/1dc5e41250650565493630a72d458461d7777bab/README.en.md)。两份指南区分源码桌面预览和 CLI 的能力，补明「浏览文件夹…」才打开系统选择器，说明当前批次的确认与拒绝、未核实的文件去向及可恢复移动的撤销。对应 [PRD §4 双语要求](../../PRD.md#4-双语要求)；不改变任务清单或验收条件。

| 版本 | 提交 | 托管 CI |
|---|---|---|
| 独立复审后的 PR 最终提交 | `6961e6d99134fb40e8c34fa6aa3f92f161197f7c` | [首次运行 9/9 成功](https://github.com/lorek666/Thalion/actions/runs/48662574336/attempts/1) |
| 受保护 main 的 squash 合并 | `1dc5e41250650565493630a72d458461d7777bab` | [合并后首次运行 9/9 成功](https://github.com/lorek666/Thalion/actions/runs/48666682939/attempts/1) |

两个提交的唯一父提交均为 `317509b44a772bd89f11c2039b78175c02212e00`，文件树均为 `ef73f6229b90b575c10d4c10f409ab572aae520f`。两次运行均覆盖全部 8 项受保护检查；macOS、Ubuntu 和 Windows 均实际执行 Rust 测试与 Eval，无取消或重跑。

本地回执：[独立复审](../../../review/dot-source-guide-indep.jnIKKVMi/independent-review.md)、[PR 提交与本机检查](../../../evidence/dot-source-guide-pr-317509b.Vor5YHbk/receipt.md)、[合并及主线验收](../../../evidence/dot-guide59-merge-eixi51hm/receipt.md)。合并回执 SHA-256：`5028ab9fbbbc937892424074ad5ed87d387fd985fab1b617996d4c515be29cbb`。这里只登记已取得的证据，不代表打包、签名、公证、真实 Provider、真人三分钟验收或整项 PRD 交付。
