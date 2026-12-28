# 安全策略 / Security Policy

## 报告漏洞
请不要在公开 Issue 里报告安全问题。请使用 GitHub 仓库 **Security → Report a vulnerability** 私下提交，写明影响版本、复现步骤和可能的影响。我们会尽快确认收到，并在修复发布后公开致谢（如你愿意）。

特别欢迎以下方面的报告：越过工作区边界读写文件、读取 `.env` 或密钥等敏感文件、绕过用户确认、逃出命令沙箱、API Key 或文件内容出现在日志里。

## 支持的版本
项目处于早期开发阶段，只修复最新代码。

## 产品安全说明
泰然通过权限服务检查工具请求；工作区外路径和敏感路径会被拒绝。macOS 命令在 Seatbelt 沙箱中运行。选择模型服务后，对话、项目记忆和模型读取的工具结果会发送给该服务。诊断包由用户主动导出并保存在本机，当前包不含对话原文或文件正文。完整边界见[中英文安全说明](docs/zh/security-and-permissions.md)。

## Reporting a vulnerability
Please do not report security issues in public issues. Use **Security → Report a vulnerability** on the GitHub repository to submit a private report, including the affected version, steps to reproduce and the likely impact. We will acknowledge it as soon as we can and credit you after the fix is released, if you wish.

Reports in these areas are especially welcome: reading or writing outside the workspace, reading sensitive files such as `.env` or keys, bypassing user approval, escaping the command sandbox, and API keys or file contents appearing in logs.

## Supported versions
The project is in early development; only the latest code receives fixes.

## Product security notes
Thalion checks tool requests through its permission service and refuses paths outside the workspace and protected paths. macOS commands run in a Seatbelt sandbox. After you select a model service, chat, project memory, and tool results read by the model are sent to that service. Users export diagnostic archives locally; the current archive excludes raw chat text and file contents. See the [English security guide](docs/en/security-and-permissions.md) for the full boundaries.
