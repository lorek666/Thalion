# ADR 0009 命令从 M0 起在 macOS 沙箱中执行

状态：已接受

## 背景
`docs/spec/permissions.md` 要求命令工具约束实际访问范围，在当前平台无法落实就拒绝；PRD 原计划 M3 才接 Seatbelt。M0 只有路径检查和确认，命令一旦启动，就能通过子进程、绝对路径、shell 展开访问工作区外，"零越权"承诺在 M0 做不到，规格和计划互相矛盾。

## 决定
- M0 起，`run_command` 一律在 macOS Seatbelt（系统自带的 `/usr/bin/sandbox-exec`）中执行，规则见 permissions.md"命令沙箱"。
- 平台没有沙箱或沙箱无法启动时拒绝执行，不退回无限制执行。
- Linux、Windows 的沙箱在 M4 前另立 ADR；在那之前这两个平台上 `run_command` 一律拒绝。
- 用户确认和危险命令识别保留；沙箱是额外一层，不替代确认。

## 理由
- M0 只做 macOS；Seatbelt 随系统提供，不需要新依赖。`openai/codex`（Apache-2.0）用同样的方式限制命令。
- 以后再加需要回头改命令工具和测试，现在做总成本更低。

## 后果
- T05 工作量增加，拆为 T05a（文件工具）和 T05b（命令工具与沙箱）。
- 苹果已把 `sandbox-exec` 标为不推荐使用，但仍随系统提供。哪天被移除，命令会被拒绝而不是越权，届时另立 ADR。
- 装在用户主目录下的工具（如 `~/.cargo`、`~/.nvm`）在沙箱里用不了。M0 接受这个限制，以后在"高级"里提供额外只读目录。
- Linux/Windows CI 上命令类 Eval 无法通过，按 M0-T09 验收说明处理。
- 参考 codex 的沙箱规则时按 CLAUDE.md 第 27 条登记。
