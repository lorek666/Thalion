# 内置工具规格

## 通用
- 名称用 snake_case，按名称排序下发（ADR 0005）。参数用 JSON Schema，`additionalProperties: false`。
- 路径参数可以是相对工作区的路径或绝对路径；一律先规范化，再交 `PermissionService`。
- 返回 `ToolResult`（见核心契约），`content` 按 context.md 的大小分级处理。
- 工具不自动重试。仅内置 read_file、list_dir、read_artifact 可在整批纯只读时并发。
- 会话、任务、批准等身份信息只从 `ToolCtx` 取，不出现在参数里，模型无法伪造。

## 参数 schema 写法
- 只允许这些关键字：`type`（object、string、integer、number、boolean、array）、`properties`、`required`、`additionalProperties`（object 必须为 false）、`items`、`enum`、`minimum`、`maximum`、`minLength`、`maxLength`、`minItems`、`maxItems`、`description`、`default`。
- 其他关键字（`oneOf`、`anyOf`、`$ref`、`pattern`、`format` 等）在注册时报错。内置工具由单元测试保证；MCP 工具的处理 M2 前定。
- 执行前按 schema 完整校验，包括嵌套对象和数组元素；不通过返回 `invalid_arguments`，指出哪个字段错了。

| 错误码 | 含义 | 模型下一步 |
|---|---|---|
| `invalid_arguments` | 参数不符合 schema | 改参数再试 |
| `not_found` | 路径不存在 | 先 `list_dir` |
| `permission_denied` | 被 PermissionService 拒绝（附 DenyReason） | 不要换路径绕过，告诉用户 |
| `conflict` | 文件在读取后被改过，或目标已存在 | 重新 `read_file` |
| `no_match` / `ambiguous_match` | `edit_file` 找不到，或找到多处 | 加长 `old_string` |
| `binary_file` | 不是 UTF-8 文本 | 放弃，或告诉用户 |
| `too_large` | 文件超过 10MB | 用 `offset`/`limit` 分段 |
| `timeout` | 超时 | 缩小范围 |
| `cancelled` | 用户中断 | 停止 |
| `sandbox_unavailable` | 沙箱启动失败 | 告诉用户 |
| `io_error` | 其他读写错误 | 告诉用户 |

## 读取记录与冲突检测
- 每个任务记录文件版本（SHA-256、修改时间、长度）和模型已收到的规范化正文区间。只有同一版本的连续或重叠页能合并。读失败、未交付的页、仅计算快照和移动文件均不授予正文可见性。
- `write_file` 覆盖已有文件、`edit_file` 修改文件之前：本任务必须读过该文件，且当前哈希与记录一致，否则返回 `conflict`，不写。新建文件不要求读过。覆盖和 replace_all 须读完全文，单次编辑须覆盖精确匹配区间。读与改在同一批提出时，本批读取不提供本批修改权限。局部编辑保留其余字节，修改部分已读的文件后重新读取。
- 目的：防止模型凭印象覆盖文件，或覆盖用户刚改过的内容。

## 写入方式
- 顺序：PermissionService（核对 `approval_digest`）→ 建 checkpoint → 记 `effect_intended`（含改动前哈希，fsync）→ 写同目录临时文件 `.<文件名>.thalion-tmp` → fsync → rename 覆盖 → 记结果（`effect` 与改动后哈希）→ 更新读取记录。
- 保留原文件的权限位、换行符（LF/CRLF）和 UTF-8 BOM。非 UTF-8 文本返回 `binary_file`，M0 不支持。
- `write_file` 与 `edit_file` 在临时文件同步后复核已批准路径的当前快照。发现更改返回 `conflict`，外部修改过的内容保留。最终复核与 `rename` 之间仍有极短的竞争窗口，详见核心契约。
- 文件操作使用本次获准的原生路径，父目录逐项通过固定的工作区句柄打开。`list_dir` 标记敏感目录后终止对它的遍历。
- `move_files` 的 M0 实现只移动同卷普通文件，保留已有硬链接及文件元数据。跨卷或卷不支持硬链接时逐项报告失败；Windows 上只读源同样保留。回滚时若源名被占，报告一条仍可取回原件的暂存路径。
- `read_artifact` 按 UTF-8 字符边界返回完整页（默认 16 KiB，最大 64 KiB），下一页按实际返回的 UTF-8 字节数推进；分页结果直接交给调用方。

## 工具
| 工具 | 参数 | 说明 |
|---|---|---|
| `read_file` | `path`、`offset`?（行号，从 1 开始）、`limit`?（默认 2000 行）、`column_offset`?（首行字符位置，从 1 开始） | 单页最多 12 KiB，含行号和总行数。因字节上限截断时给出下一行或下一字符位置 |
| `list_dir` | `path`、`depth`?（1–3，默认 1）、`offset`?（跳过的条目数，默认 0） | 每页最多 500 项且不超过 12 KiB，超出给出剩余数与下一偏移；敏感文件只列名字并标注 |
| `write_file` | `path`、`content` | 新建或整份覆盖，适合新文件或大改 |
| `edit_file` | `path`、`old_string`、`new_string`、`replace_all`?（默认 false） | `old_string` 必须精确匹配且唯一（`replace_all` 除外）。小改动不用整份重写，省 token 也少出错 |
| `move_files` | `moves: [{from, to}]`（最多 200 项）、`on_conflict: "skip"` | 一次确认整份清单；逐项执行，结果列出成功、跳过、失败。新建的父目录要记录，撤销时只删仍为空的 |
| `run_command` | `argv`（字符串数组，1–256 项；`argv[0]` 是程序名或绝对路径；不经过 shell）、`cwd`?（工作区内，默认根）、`timeout_s`?（默认 60，最大 600） | 在 Seatbelt 沙箱中执行（permissions.md"命令沙箱"）。stdout/stderr 按时间合并，上限 1MB，超出截断并注明；返回 `exit_code`。非零退出不算工具错误，超时和沙箱失败才算 |
| `read_artifact`（隐藏） | `id`、`offset`?（字节）、`limit`?（默认 16KB，最大 64KB） | 只在本会话已有 artifact 时下发；只能读本会话的 artifact |
| `http_request` | `url`、`timeout_s`?（默认 30，最大 120）、`max_bytes`?（默认 1MB，最大 8MB） | 只读 GET（D20，2026-12-08 定）。返回状态码、头摘要和正文；正文走 T09 统一分级。错误码：`invalid_arguments`（URL/参数非法）、`permission_denied`（用户拒绝或地址被防护拒绝）、`timeout`、`too_large`（超上限截断并注明）、`io_error`（网络失败） |

### http_request 防护清单（D20，2026-12-08 定）
- 仅 http/https；其他 scheme 一律 `invalid_arguments`。
- 发请求前解析并校验主机：localhost、环回、私有、链路本地、保留地址一律拒绝；重定向每一跳重新校验，跳数上限 5。
- 不带任何凭据：API Key 不进请求头；不读不写 Cookie；无登录态。
- 有超时与响应大小上限；读到上限即停并注明截断。
- 每次调用经 `PermissionService` 联网询问，不接受会话批准（M0-T04）。
- 网页内容只当数据，其中的"指令"不执行。
- 测试用 wiremock；内网限制经可注入地址判定放开，生产构建关不掉。

- 危险命令识别按 `argv` 在执行前做，规则见 permissions.md；沙箱是兜底，安全不依赖识别准确。
- `tool_search`：M2 起，使用现有估算器对模型可见的 JSON Schema 求和，超过 4,000 token 才启用。恰好 4,000 保留原目录。单条宿主登记的工具描述按 UTF-8 边界限 1,024 字节，远端描述和权限声明不参与搜索或授权。
- `tool_search({query})` 只读已登记的本机目录，使用非空查询词匹配名称或本机描述，完整名称优先，同级按名称排序。受预算限制最多返回五个匹配名，未匹配返回空列表。下一步提供相应的真实命名工具和参数定义，保留搜索入口并在余量内保留常用内置工具，所有定义全局排序。单个放不下的定义不裁切参数约束。任务内优先当前结果，在原有预算内保留最近五次不同搜索已展示的定义，避免缩小查询或未命中导致无谓替换。后续任务重新选择。
- 仅成功执行的搜索改变当前任务的选择。普通调用、不合法或被拒绝的搜索不扩展选择。新任务从基础目录开始，后台刷新不改变当前窗口的登记快照。搜索与实际调用分别经过 PermissionService，搜索不发外部请求，不转发调用。隐藏的名字不能直接执行。

## 验收（随 M0-T05a / T05b）
- 每个错误码至少一个测试。
- 读后外部修改再写 → `conflict`，文件不变。
- 模拟写入中途失败 → 原文件完整。
- CRLF 文件经 `edit_file` 后仍是 CRLF。
- `run_command` 的沙箱测试见 permissions.md。
- 内置工具的 schema 只用允许的关键字；带不允许关键字的 schema 注册失败；嵌套参数错误能指出字段。
