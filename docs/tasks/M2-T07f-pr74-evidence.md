# M2-T07f：Streamable HTTP 逐次调用，PR #74 三平台验收

[PR #74](https://github.com/lorek666/Thalion/pull/74) 于 2026-12-12 合入 main。候选第 2 次运行和合并后主线首次运行均为 9/9。三平台日志均证明：只有获批调用抵达回环服务；超时或取消后连接失效，客户端不重发请求。**已经发出的请求不能据此视为已撤回。**

## 测试的是哪份代码

- PR 头 `8a387c428fa2ba23eee485cbacad555a6a20ff8c` 和 squash 合并提交 `728ba1fc176955f59da2207802f62d1bfd561de0` 的唯一父提交均为 `6cb92978f27d0e6fd8ae8218268df346974e6783`。
- PR 作业实际检出 GitHub 合成合并提交 `96b6c3ad15faecd5448d9ad6a39f4e3cb1b684eb`，其父提交依次为上述基线和 PR 头。主线作业直接检出合入提交。
- 逐一核对 Git 提交对象，PR 头、合成合并提交和主线提交的根树均为 `3e351699baa5732ce5685c2200530959706b4326`。下表两轮共 18 个作业的检出日志与各自提交一致。

## 托管结果

候选 [CI #216 首轮](https://github.com/lorek666/Thalion/actions/runs/48920921637/attempts/1) 为 8/9。[Windows Rust 作业](https://github.com/lorek666/Thalion/actions/runs/48920921637/job/150459647106) 的 HTTP 专项已通过，随后在模型引导回环步骤的 `organizer-advice` 场景退出失败。同一提交完整重跑通过；这不证明首轮失败的根因已修复。

| 作业 | [候选 CI #216 · 第 2 次，9/9](https://github.com/lorek666/Thalion/actions/runs/48920921637/attempts/2) | [main CI #218 · 第 1 次，9/9](https://github.com/lorek666/Thalion/actions/runs/48964294305/attempts/1) |
|---|---|---|
| Ubuntu | [Rust](https://github.com/lorek666/Thalion/actions/runs/48920921637/job/150463974122)、[Eval 检查器](https://github.com/lorek666/Thalion/actions/runs/48920921637/job/150464022423) | [Rust](https://github.com/lorek666/Thalion/actions/runs/48964294305/job/150600434171)、[Eval 检查器](https://github.com/lorek666/Thalion/actions/runs/48964294305/job/150600434342) |
| macOS | [Rust](https://github.com/lorek666/Thalion/actions/runs/48920921637/job/150464013341)、[Eval 检查器](https://github.com/lorek666/Thalion/actions/runs/48920921637/job/150464010265) | [Rust](https://github.com/lorek666/Thalion/actions/runs/48964294305/job/150600434292)、[Eval 检查器](https://github.com/lorek666/Thalion/actions/runs/48964294305/job/150600434189) |
| Windows | [Rust](https://github.com/lorek666/Thalion/actions/runs/48920921637/job/150463971775)、[Eval 检查器](https://github.com/lorek666/Thalion/actions/runs/48920921637/job/150464020121) | [Rust](https://github.com/lorek666/Thalion/actions/runs/48964294305/job/150600434348)、[Eval 检查器](https://github.com/lorek666/Thalion/actions/runs/48964294305/job/150600434230) |
| 其他检查 | [deny](https://github.com/lorek666/Thalion/actions/runs/48920921637/job/150464016915)、[secrets](https://github.com/lorek666/Thalion/actions/runs/48920921637/job/150464005056)、[i18n](https://github.com/lorek666/Thalion/actions/runs/48920921637/job/150463973004) | [deny](https://github.com/lorek666/Thalion/actions/runs/48964294305/job/150600434238)、[secrets](https://github.com/lorek666/Thalion/actions/runs/48964294305/job/150600434155)、[i18n](https://github.com/lorek666/Thalion/actions/runs/48964294305/job/150600433925) |

- 6 个 Rust 作业各有 `thalion_mcp` HTTP 单元测试 8 项通过、0 失败、0 忽略。每份日志另有 10 条 stdio 原生回归记录，其中两条分别确认取消和超时不重发。记录条数不算新增测试数。
- 6 个 `eval-checks` 作业各有 26 项检查器测试通过，不能把它们计作真实模型任务。

## 逐次调用的验收边界

[逐次授权断言](https://github.com/lorek666/Thalion/blob/728ba1fc176955f59da2207802f62d1bfd561de0/crates/thalion-mcp/src/http/tests.rs#L271-L416)：参数无效、拒绝及等待批准时，回环服务收到 0 次 `tools/call`。批准后返回预期文本，再次调用仍需审批；关闭连接后即使批准也不再发送，全程共 1 次。

[超时与取消断言](https://github.com/lorek666/Thalion/blob/728ba1fc176955f59da2207802f62d1bfd561de0/crates/thalion-mcp/src/http/tests.rs#L419-L512)：两种场景均使目录失效，回环服务各收到 1 次初始化和 1 次工具请求。

本记录复核既有托管结果和测试断言，未重跑产品，也未连接真实 MCP 服务。仅覆盖 #74 的候选与精确主线三平台证据，不验收桌面端 MCP 调用、后台目录刷新、真实 Provider 或远端服务、OAuth、账号隔离及发布条件。
