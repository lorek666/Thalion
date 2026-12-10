# 泰然 Thalion

[English](README.en.md)

泰然是一个面向普通用户的开源桌面 Agent。它在你选定的文件夹里帮你整理文件、改文档、查资料、跑命令，动手改之前会先征得你的同意。

> 目前可从源码试用 macOS 命令行预览版。本指南不提供桌面安装包。请先用文件副本试验。

## 设计原则
- **先问再做**：工具写入、删除、执行命令或访问网络前都要你确认；危险操作每次单独确认。
- **只碰你给的文件夹**：工作区外的路径和 `.env`、密钥、`~/.ssh` 等敏感文件一律拒绝。
- **文件改动可撤销**。内置文件工具改动前会建立恢复点，即使文件夹没有使用 Git 也能撤销。执行命令、上传文件和调用外部服务可能产生无法撤销的结果，泰然会在请求确认时提醒你。
- **命令在沙箱里跑**：macOS 上用系统沙箱限制命令能访问的范围，沙箱不可用时直接拒绝。
- **凭据保存在系统钥匙串**：不要把 API Key 粘贴到终端命令或对话里。运行日志默认脱敏。

## macOS 命令行快速上手

**1. 构建并选好试验文件夹。** 在仓库根目录运行（Rust 版本见 [rust-toolchain.toml](rust-toolchain.toml)）：

```sh
cargo build --locked -p thalion-cli --bins
./target/debug/thalion --help
```

上面的命令会同时构建泰然 CLI 和用于在沙箱里运行命令的配套程序。下面的命令也在仓库根目录运行。先建好一个文件夹，放入几份不敏感文件的副本，把示例中的 `./trial` 换成该目录。若设置过 Cargo 输出目录，请使用对应的二进制路径。

**2. 测试模型连接。** 真实连接目前需要 macOS 钥匙串里已有可用的通用密码。CLI 只读取凭据，不提供保存密钥的命令。钥匙串服务名按连接区分：Anthropic 为 `thalion-anthropic`，Gemini 为 `thalion-gemini`，中转站为 `thalion`。默认账户名是 `default`；若使用其他账户，每条连接或聊天命令都加 `--keyring-account 账户名`。账户名不是密钥。

以下用 Anthropic 举例。把 `MODEL_ID` 换成你有权使用的模型 ID：

```sh
./target/debug/thalion test-connection --provider anthropic --model MODEL_ID
./target/debug/thalion chat --provider anthropic --model MODEL_ID --workspace "./trial"
```

连接测试会列出工具调用、流式输出、长上下文和提示缓存四项自检结果。要用 Gemini，把两条命令中的 `anthropic` 换为 `gemini`；要用自己信任的中转站，改为 `--provider relay` 并加 `--base-url` 和该站的 HTTPS 基础地址。官方服务不接受自定义地址。**模型连接和工具联网是两回事**：聊天内容和用于回答的工具结果会发给选定的模型服务；拒绝工具联网并不会让对话离线。

**3. 试一次整理，再撤销。** 在对话中输入“把当前文件夹里的文件按扩展名分类”。先核对确认提示中的路径。要批准，可在中文界面输入 `是`，或在英文界面输入 `yes`；不想执行时，输入 `否` 或 `no`。只有确认内置文件工具已落地可撤销改动时才会出现提示，包括任务只完成一部分的情况。只拒绝或已确认没有文件改动时不会出现提示。

在下一个消息提示符按 Ctrl-D 退出对话。把 `TASK_ID` 换成撤销提示里的任务编号，用原来的工作区和泰然数据目录运行：

```sh
./target/debug/thalion undo TASK_ID --workspace "./trial"
```

查看已恢复数和冲突数；有冲突的文件不会被覆盖，请自行核对。撤销只针对记录下来的内置文件操作，不会回滚外部命令或服务。

**继续上次对话。** 用相同的工作区、模型服务地址、钥匙串账户、模型和泰然数据目录重新启动：

```sh
./target/debug/thalion chat --resume --provider anthropic --model MODEL_ID --workspace "./trial"
```

看到提示后输入一条新消息。泰然只恢复能核实的近期已完成对话文本，不会重跑工具或沿用上次的批准。如果找不到匹配记录，去掉 `--resume` 可开始新对话。需要切换界面语言时，加 `--locale zh-CN` 或 `--locale en`。

## 从源码试用桌面模型设置

第一次打开时，泰然跟随系统语言，不支持或无法读取时显示英文。你可以选择中文或英文，下次打开时优先使用已保存的语言。保存失败时可以重试，也可以选“仅本次使用”，原设置不会被覆盖。

点“继续”接入模型。默认是自定义中转站，没有预填网址；也可选择官方服务商。输入地址（中转站需要）和 Key，点“测试连接”。中转站能看到发送给模型的全部内容，包括文件内容和命令结果。你可以搜索已获取的型号，或直接填入准确的型号。点“检查模型能力”会向服务商发送测试消息，可能产生 token 费用，但不会发送你的文件。

查看四项结果后点“保存此模型”。不支持工具调用时只能对话。Key 保存在系统凭据库，下次打开相同连接时可将 Key 留空。未点保存就返回，不会替换已有选择。

接着点“选择工作文件夹”，通过系统对话框选择目录。取消不会改变原选择。选择本身不会读取文件内容、发给模型或修改文件。此源码预览尚不包含桌面对话、整理结果页或安装包。

开发机需要仓库固定版本的 Rust、Node 和 pnpm。在仓库根目录运行：

```sh
pnpm install --frozen-lockfile --ignore-scripts --ignore-pnpmfile
pnpm -C apps/desktop build
cargo run --locked -p thalion-desktop
```

完整 Rust 工作区构建也需要先生成上述前端资源。只试用命令行时不需要这一步。

## 参与贡献
见 [CONTRIBUTING.md](CONTRIBUTING.md)。安全问题请按 [SECURITY.md](SECURITY.md) 私下报告。

## 许可证
[Apache-2.0](LICENSE)。借鉴的外部代码登记在 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
