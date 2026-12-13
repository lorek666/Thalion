# M2-T07a：MCP 客户端的只读目录与连接复用

**状态：只读目录已合入 `01a6a2a`。PR 与精确合并主线 CI 各 9/9。** 这是 [PRD §5.4](../../PRD.md) 中 M2 MCP Client 的第一个小项，不依赖 T05 看板或 T06 诊断导出。登记基线：产品 `317509b44a772bd89f11c2039b78175c02212e00`，本地 docs `288c6bbfe70dcc4621e301cca835a96486e66f32`。详见 [#63 收据](../../../evidence/m2-t07a-directory/receipt.md)。

## 目标与范围

客户端按**本地已知、允许的服务身份**区分连接：无需其目录时不启动；同一服务的多个目录观察者共用连接，不同服务互不阻塞。连接只提供元数据，不产生可执行工具引用。对端自报名称、版本或 annotations 不能充当本地身份或授权。这里的“按需”只指第一次索取目录；不证明完整产品首次使用工具时的连接或调用权限。

必读：[MCP 规格](../spec/mcp.md)、[调研 §3.13](../agent-modules-research.md#313-mcp-与扩展)、[ADR 0003/0005/0006](../adr/0001-0008.md)、[权限规格](../spec/permissions.md)、[依赖白名单](../contracts/dependencies.md)、[流程](../workflow.md) 与[验收约定](../conventions.md)。不改 ADR、权限或持久化契约。服务来源或版本策略未确认时不开放通用配置，不把夹具的编译期服务名单、协议版本或游标上限当作产品规范。

## 验收清单（T07a 只读目录）

- [x] **连接按需、互不串线。** 在常规客户端组件上用进程内合成服务验证：初始化、未使用或先关闭均不建连接；同服务并发请求一次握手；不同服务即使自报同名也不混目录。
- [x] **慢响应与关闭。** 扣住一个服务的发现响应，另一服务仍能独立完成。关闭或断连后目录失效；正常空目录与不可用分开。
- [x] **只读元数据。** 本机身份和精确版本控制投影，结果按既定顺序发布。模块只返回合格工具标签，不向会话注册可执行工具。合成对端的私有标记未进入外层日志。
- [x] **依赖及范围。** `rmcp` 从白名单纳入冻结 workspace；现行 `cargo deny` 门禁通过。
- [x] **落地证据。** 当前聊天完成代码与自审。候选和合并 SHA 的源码树一致、CI 各 9/9，命令日志和失败回执已归档。

## 现有证据（不计作产品通过）

- [只读目录前置收据](../../../evidence/dot-m2-mcp-catalog-317509b.Txnz4s3C/receipt.md)：冻结 QA 工程、进程内双向管道，13 项。现代协议的 `server/discover` 与 `tools/list` 仅见于此限定配置，非跨版本兼容承诺。
- [按服务连接池收据](../../../evidence/dot-m2-mcp-pool-317509b.gAqxzdzP/receipt.md)，SHA-256 `afe529137da6641caa48101699f039b95350611ea3fb0d90bca375a1763910ed`。同一 Mac，两个合成服务、12 个并发观察者：每服务握手一次。新增 7/7；在未用于负对照的全新构建目录，完整串行、四测试线程各 20/20（退出 0）；fmt/Clippy 各退出 0。共享构建目录曾为 19/20、退出 101，保留为失败。逐请求重复建连、全池互锁和关闭后仍交付的负对照均非零退出。这是实现方的 QA 回执，不代表复审已签字。

- **2026-12-11 常规库候选。** [草稿 PR #63](https://github.com/lorek666/Thalion/pull/63) 基线 `6814f37`，头 `5ad4b3ada2cff956ec20a62567bc88800f613db1`，树 `09d1e107a4ffd4ab6bbad66499fb118a75bd9c26`，[补丁](../../../evidence/m2-t07a-directory/labels-candidate.patch)。首次按本机身份索取目录才启动工作线程。并发观察者共享完整结果，关闭或观察到 EOF 立即失效，空目录可以成功，标签碰撞在连接前拒绝。慢响应、断连、重读和 SDK 日志隔离均用合成服务和真实进程内帧验证。本机 20 项检查通过，包括 MCP 14/14、全仓 Rust 645/645、前端 57/57、普通与强制压缩各 29/29、安全各 3/3。[本机检查](../../../evidence/m2-t07a-directory/labels-base-exits.txt) · [草稿 CI](https://github.com/lorek666/Thalion/actions/runs/48808436901)。尚未取得三平台合并验收或应用接线结果。

**后续单列。** 原生 stdio 进程、Streamable HTTP、工具调用审批、OAuth/keyring、账号分区与磁盘目录缓存/刷新、完整模型工具目录与预算、用户设置及 M3 商店分开验收。

## M2-T07b：原生 stdio 与进程回收

基线 `d470849`。仅经宿主明确批准的本机配置可建立 stdio 连接，每个服务一条惰性连接。复用 T07a 的版本、帧、目录和显示标签校验。

- [x] **所有权。** Unix 在回收组长前停止并检查进程组，Windows 先挂起并加入 Job Object 再启动。验证正常关闭、组长先退出但后代仍持有管道、释放所有者、全池关闭，分别核查进程表和文件锁。
- [x] **超时与重试。** 握手和目录各 10 秒。每次尝试独立发布目录，回收确认后按 1 秒、2 秒、4 秒退避，上限 60 秒。5 分钟内 5 次失败后停止该槽；关闭取消后续重试。
- [x] **跨平台验收。** 本机、候选与合并主线逐层取证。Linux 托管容器的夹具充当孤儿后代的回收者，必须观察到 SIGKILL 并实际回收；产品必须自行回收其直接子进程。Windows 交叉类型检查与真实 Job Object 执行分别登记。

[#65 验收回执](../../../evidence/m2-t07b-stdio/receipt.md) 记录合并 `03ca749`，PR 与精确主线的 CI 各 9/9。两次 CI 的三平台原生作业各提供七项进程回执。

合并前的早期回执见[进程回收对照](../../../evidence/m2-t07b-stdio/process-lifetime-review.md)。桌面退出接线及不可用时的双语恢复提示随宿主集成验收。工具调用和审批、HTTP、OAuth、目录持久缓存仍在后续阶段。

## M2-T07c：公开服务目录缓存

按 PRD §5.4 与 [MCP 规格](../spec/mcp.md) 继续。首次需要目录时，宿主只为已明确批准且无需登录的本地服务启用缓存。可重建的 `mcp-public-directory-v1.db` 包含本地服务标识、验证过的精确版本和排序后的已知工具名。现行会话库与事件不迁移。目录描述、参数、服务自报内容、帐户、凭据和工具结果都不进入这一文件。冷读重新用本地允许的名称过滤，缓存缺失、损坏或无法读取时回到实时目录；合法空结果保留。

- [x] 冷读命中先给该窗口一份不可变标签快照，既有 stdio worker 在后台刷新。新结果只供后续窗口读取。换版本、缩小名称范围、停用服务或读取失败不显示旧的不适用标签。
- [x] 同一隔离 profile 首次从真实原生 stdio 服务保存目录，重开后扣住服务回复证明先返回已存目录。释放后新窗口看到刷新结果，原快照保持，停用并清理后再次启用从实时服务取数，退出核对进程表。
- [x] 候选与精确合并树三平台验收。桌面宿主调用和后台 `mcp_refresh` 任务登记随宿主接线验收，账号分区和注销清理随 OAuth 接线验收。公开缓存只投影目录，调用权限仍由 `PermissionService` 判定。

**2026-12-12 候选。** [#68](https://github.com/lorek666/Thalion/pull/68) 基线 `9b747b9`、头 `9b7efce`。本机 17/17，Rust 653/653、前端 57/57，双模式 Eval 各 52/52、安全各 3/3。原生 stdio 夹具证实先返回旧目录、后台刷新后旧快照保持，进程关闭后不会收到目录。停用清档后再次启用从服务取数，退出后的进程表无残留。结果由当前聊天自审。[本机证据](../../../evidence/m2-t07c-directory-cache/candidate-rust.log) · [候选 CI](https://github.com/lorek666/Thalion/actions/runs/48841024837)

**macOS 夹具复验。** 首轮托管 8/9。四项核心测试向 SQLite 传入含 `/var` 别名的临时目录，`SQLITE_OPEN_NOFOLLOW` 返回 1550。头 `8ed825f5035ac8448e8d41156ede68b7bdc34b01` 统一解析四个自建夹具的物理目录。带合成目录别名时本机专项 4/4，冻结整仓 17/17。[首轮失败](../../../evidence/m2-t07c-directory-cache/ci-48841024837-macos-failures.log) · [本机复验](../../../evidence/m2-t07c-directory-cache/temp-alias-green2.log) · [新头 CI](https://github.com/lorek666/Thalion/actions/runs/48847160727)

**合并复验。** 修订候选 CI 9/9，已合入 `f05041663f450acafcf7c241d5677692cf92a4ed`，本机主线已快进。主线首轮 7/9，macOS Rust 和 Eval 在零步骤时取消。仅补跑这两项后第二轮 9/9。三平台各有四项缓存测试与八项原生进程回执。[主线第二轮](https://github.com/lorek666/Thalion/actions/runs/48849789175/attempts/2) · [#68 收据](../../../evidence/m2-t07c-directory-cache/receipt.md)

## M2-T07d：原生 stdio 逐次调用

按 [MCP 规格](../spec/mcp.md) 和 [ADR 0003 / 0005 / 0006](../adr/0001-0008.md)，已批准的本机服务经实时发现后，宿主可以为无路径、命令和任意 URL 入参的已知工具登记本地 schema。执行入口沿用现有工具注册表和 `PermissionService`。一次批准绑定原调用及其摘要，工具绑定发现它的那条连接。保留结果文本并沿用普通工具结果分级。

- [x] 核对本机合成服务实际收到的调用。对端即使标记 `readOnlyHint`，首次仍须批准，拒绝与无效参数均无调用。选择会话级批准时也仅消耗一次。
- [x] 确认输出含受控文本，协议 metadata 和结构化数据不经这一接口传入会话。
- [x] 本机原生进程超时和取消后都从进程表消失。旧窗口的注册无法把操作发到新进程。
- [x] 候选 `15dae13` 与精确主线 `505fef1` 首轮均 9/9。三平台各核实十条原生回执，已移除专属候选。[#70 收据](../../../evidence/m2-t07d-stdio-call/receipt.md)

桌面调用确认及副作用文案、可按需下发的模型工具目录、Streamable HTTP、OAuth 和私有缓存仍在后续小项。原生专项见[本机进程验收](../../../evidence/m2-t07d-stdio-call/cancel-timeout-green.log)。

**候选。** #70 头 `fde1e3f` 完成 17 项本机检查、653 项 Rust 测试、57 项前端测试和 10 项原生 stdio 回执。普通和强制压缩各 52/52，安全各 3/3。[草稿 PR](https://github.com/lorek666/Thalion/pull/70) · [候选 CI](https://github.com/lorek666/Thalion/actions/runs/48858565325)

**T07b 夹具复验。** #69 上一头三平台 Rust 均通过。macOS Eval 第一次在启动前被取消，单补后整套 9/9。已正常同步 #58 合并后的主线，当前草稿头 `ac9b51a` 的增量只涉及进程测试夹具。[草稿 PR](https://github.com/lorek666/Thalion/pull/69) · [最新候选 CI](https://github.com/lorek666/Thalion/actions/runs/48860696721)

**T07b 夹具已验收。** `ac9b51a` 的候选 CI 9/9，合入 `bcc2a96`。主线前两轮的 macOS Eval 均在零步骤时取消，单项补跑后第三轮 9/9。三个平台各取八条真实进程回执。[主线 CI](https://github.com/lorek666/Thalion/actions/runs/48865563652/attempts/3) · [收据](../../../evidence/m2-t07-stdio-fixture/receipt.md)

**T07d 基线复验。** #70 的 `f4e3514` 在 Ubuntu 初始化容器时遇到 Docker Hub 504 和 500，仅补跑该项后第二轮 9/9。看板合并后将主线 `00633bb` 正常并入候选，本机冻结验收 17/17，更新头 `15dae13`。[新候选 CI](https://github.com/lorek666/Thalion/actions/runs/48872772723)

## M2-T07e Streamable HTTP 公开目录

依据 [PRD §5.4](../../PRD.md)、[MCP 规格](../spec/mcp.md)与调研 §3.13。宿主登记固定的 HTTPS 服务地址，按首次索取目录惰性连接。同一服务共用握手和目录快照。对端版本必须等于宿主登记版本，工具名称沿用本地目录规则，合格结果只供展示。限制单个响应体、目录页数和游标。每次请求均绑定登记地址，关闭代理、重定向、自动重试和会话重建。

- [x] 本机回环覆盖连接复用、JSON 和 SSE 体积限制、版本不符、会话到期和重定向。可信证书可以完成握手和目录读取，未知证书及主机名不符时服务器收不到应用请求。[协议回归](../../../evidence/m2-t07e-http-directory/http-protocol.log) · [TLS 回环](../../../evidence/m2-t07e-http-directory/https-local-transport.log)
- [x] 冻结全仓检查、候选及合并后的三平台 CI 各 9/9；三平台各六项 HTTP 目录与两条 stdio 调用回执，专属副本已清理。[#72 收据](../../../evidence/m2-t07e-http-directory/receipt.md)

**候选。** [#72](https://github.com/lorek666/Thalion/pull/72) 头 `40d83be69627eb6b6dc2287c713041493de4aca9`。关闭握手的回归在修复前超时，释放 watch 读锁后约 0.10 秒通过。本机 HTTP 6/6、TLS 回环 3/3、冻结整仓 17/17。Rust 670/670，前端 58/58，普通与强制压缩 Eval 各 53/53，安全各 3/3。[关闭失败回执](../../../evidence/m2-t07e-http-directory/http-close-red.log) · [修复验收](../../../evidence/m2-t07e-http-directory/http-close-green.log) · [冻结整仓](../../../evidence/m2-t07e-http-directory/close-reviewed-exits.txt) · [候选 CI](https://github.com/lorek666/Thalion/actions/runs/48869444714)

初始候选 CI 首轮 9/9。正常并入主线 `00633bb` 后，本机冻结检查仍为 17/17，更新头 `5810e46`。[新候选 CI](https://github.com/lorek666/Thalion/actions/runs/48873519334)

并入 #70 后四个中间头缺失传输依赖或锁文件变更，CI 失败。最终头 `53ef623` 同时保留两种传输所需依赖，[本机冻结整仓](../../../evidence/m2-t07e-http-directory/merged-stdio-final-exits.txt) 17/17，Rust 671/671、前端 61/61，两模式 Eval 各 53/53、安全各 3/3。[候选 CI](https://github.com/lorek666/Thalion/actions/runs/48880107642) 9/9，已合入 `6cb9297`。[主线 CI](https://github.com/lorek666/Thalion/actions/runs/48920304584)

## M2-T07f Streamable HTTP 逐次调用

基于 T07d 和 T07e。宿主只能把本机登记、实时发现的 HTTPS 工具连到同一条服务连接。使用宿主维护的无文件路径、命令和任意 URL 的参数契约。`PermissionService` 逐次审批，工具输出沿用 stdio 的文本投影和通用结果管理。

- [x] 本机回环核对未批准、拒绝、无效参数、已关闭连接均没有发出工具请求。成功调用只发一次，响应只留下文本。
- [x] 本机回环核对超时和取消会关闭当前连接。回环服务各收到一次请求，目录随连接失效。[HTTP 专项 8/8](../../../evidence/m2-t07f-http-call/approval-and-interruption-final.log)
- [x] 本机候选 `f5618de` 冻结整仓 17/17，Rust 672/672，普通及强制压缩 Eval 各 53/53，安全各 3/3。[冻结检查](../../../evidence/m2-t07f-http-call/public-call-exits.txt)
- [x] 以 `6cb9297` 为基线，候选 `8a387c4` 与合并提交 `728ba1fc` 的代码树一致。macOS、Ubuntu 和 Windows 的[候选 CI 第二轮](https://github.com/lorek666/Thalion/actions/runs/48920921637/attempts/2)与[主线 CI 首轮](https://github.com/lorek666/Thalion/actions/runs/48964294305/attempts/1)均为 9/9。

[#74](https://github.com/lorek666/Thalion/pull/74) 头 `8a387c4` 只移植已验证的调用增量，唯一父提交为 `6cb9297`。任务补丁与 `f5618de` 一致。[冻结检查](../../../evidence/m2-t07f-http-call/public-merged-base-exits.txt) 17/17，Rust 673/673、前端 61/61，普通及强制压缩各 53/53、安全各 3/3。[候选首轮](https://github.com/lorek666/Thalion/actions/runs/48920921637/attempts/1)为 8/9，[Windows Rust 作业](https://github.com/lorek666/Thalion/actions/runs/48920921637/job/150459647106)在模型引导回环步骤失败。同一提交重跑通过，首轮失败根因未确认。回环验证不等于真实 Provider 或远端服务验收。

[主线专项回执](../../../evidence/m2-t07f-http-call/receipt.md) 覆盖三平台各八项 HTTP 测试及两条 stdio 调用。专属副本已移至本机 `work/tmp/solo-prd-archive-20261213/pr74-8a387c4`。桌面调用、后台目录刷新、OAuth 和账号分区单独验收。

## M2-T07g 工具目录预算与本地搜索

依据 [PRD §5.1、§5.4](../../PRD.md)、[上下文预算](../spec/context.md)、[工具规格](../spec/tools.md)、[MCP 规格](../spec/mcp.md)、调研 §3.13 和 ADR 0003/0005。用 Agent 已有的请求投影和工具注册表，复用 PermissionService，不改 Tool、ToolDispatcher、事件或持久化接口。调研中的一次性服务授权只用于连接，不能替代外部调用审批。

- [x] 4,000 恰好与超出边界、UTF-8 描述上限、稳定排序、预算内保留常用工具与真实参数约束。
- [x] 本地搜索无外部请求，依次验证按需提供工具、另一任务重置、未显示的工具不可执行、命中也须走原有审批。
- [x] 普通和强制压缩 Eval 检查真实请求中的工具集合、审批与结果。候选和主线分别按三平台证据签收。

2026-12-13 [#77](https://github.com/lorek666/Thalion/pull/77) 合入 `fcf0e1b`。候选、主线均为 9/9，三平台各核对五项专项。本机普通与强制压缩各 59/59，安全各 3/3。150 项回环目录在搜索及拒绝后没有发出调用。[验收记录](../../../evidence/m2-t07g-tool-search/receipt.md)
