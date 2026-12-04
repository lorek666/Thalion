# 内置工具规格

## 通用
- 名称用 snake_case，按名称排序下发（ADR 0005）。参数用 JSON Schema，`additionalProperties: false`。
- 路径参数可以是相对工作区的路径或绝对路径；一律先规范化，再交 `PermissionService`。
- 返回 `ToolResult`（见核心契约），`content` 按 context.md 的大小分级处理。
- 工具不自动重试；M0 全部串行执行。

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
- 每个任务维护读取记录：路径 → (sha256、mtime、长度)，放在 core。`read_file` 时记录，本工具写入成功后更新。
- `write_file` 覆盖已有文件、`edit_file` 修改文件之前：本任务必须读过该文件，且当前哈希与记录一致，否则返回 `conflict`，不写。新建文件不要求读过。
- 目的：防止模型凭印象覆盖文件，或覆盖用户刚改过的内容。

## 写入方式
- 顺序：PermissionService → 建 checkpoint → 写同目录临时文件 `.<文件名>.thalion-tmp` → fsync → rename 覆盖 → 更新读取记录。
- 保留原文件的权限位、换行符（LF/CRLF）和 UTF-8 BOM。非 UTF-8 文本返回 `binary_file`，M0 不支持。
- 目标是符号链接时，按指向的真实路径判定权限并写入。

## 工具
| 工具 | 参数 | 说明 |
|---|---|---|
| `read_file` | `path`、`offset`?（行号，从 1 开始）、`limit`?（默认 2000 行） | 返回带行号的文本，末尾注明总行数 |
| `list_dir` | `path`、`depth`?（1–3，默认 1） | 最多 500 项，超出注明省略数；敏感文件只列名字并标注 |
| `write_file` | `path`、`content` | 新建或整份覆盖，适合新文件或大改 |
| `edit_file` | `path`、`old_string`、`new_string`、`replace_all`?（默认 false） | `old_string` 必须精确匹配且唯一（`replace_all` 除外）。小改动不用整份重写，省 token 也少出错 |
| `move_files` | `moves: [{from, to}]`（最多 200 项）、`on_conflict: "skip"` | 一次确认整份清单；逐项执行，结果列出成功、跳过、失败。新建的父目录要记录，撤销时只删仍为空的 |
| `run_command` | `command`（交给 `/bin/sh -c`）、`cwd`?（工作区内，默认根）、`timeout_s`?（默认 60，最大 600） | 在 Seatbelt 沙箱中执行（permissions.md"命令沙箱"）。stdout/stderr 按时间合并，上限 1MB，超出截断并注明；返回 `exit_code`。非零退出不算工具错误，超时和沙箱失败才算 |
| `read_artifact`（隐藏） | `id`、`offset`?（字节）、`limit`?（默认 16KB，最大 64KB） | 只在本会话已有 artifact 时下发；只能读本会话的 artifact |

- 危险命令识别基于命令字符串，在执行前做；沙箱是兜底，安全不依赖识别准确。
- `tool_search`：工具 schema 超过 4k 时才需要，M0 碰不到，M2 接 MCP 前补规格。

## 验收（随 M0-T05a / T05b）
- 每个错误码至少一个测试。
- 读后外部修改再写 → `conflict`，文件不变。
- 模拟写入中途失败 → 原文件完整。
- CRLF 文件经 `edit_file` 后仍是 CRLF。
- `run_command` 的沙箱测试见 permissions.md。
