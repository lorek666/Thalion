# 快速上手

泰然 Thalion 是开源桌面 Agent。当前桌面预览版支持对话、查看所选文件夹中的文件名，并在你批准后移动文件；编辑文档和运行命令请使用 macOS 命令行版。第一次试用请使用不含敏感信息的文件副本。

## 第一步：构建并准备试验文件夹

从仓库根目录构建 CLI 和命令沙箱启动器：

~~~sh
cargo build --locked -p thalion-cli --bins
./target/debug/thalion --help
~~~

再创建一个试验文件夹，放入几份不敏感文件的副本。下面示例中的 <code>./trial</code> 都指向这个文件夹。工作区是泰然可访问的文件范围；选择目录本身不会读取文件正文、发给模型或修改文件。

## 第二步：测试模型连接

CLI 目前支持 Anthropic、Gemini 和 OpenAI 兼容的中转站。实时连接需要 API Key 已存入 macOS 系统钥匙串；CLI 只读取已保存凭据，不提供保存密钥的命令。默认钥匙串账户名是 <code>default</code>，它不是密钥。

Anthropic 示例（把 <code>MODEL_ID</code> 换成账户可用的型号）：

~~~sh
./target/debug/thalion test-connection --provider anthropic --model MODEL_ID
./target/debug/thalion chat --provider anthropic --model MODEL_ID --workspace "./trial"
~~~

Gemini 把 <code>anthropic</code> 换成 <code>gemini</code>。使用中转站时，指定 <code>--provider relay --base-url "https://你的中转站地址"</code>。中转站会收到发给模型的对话内容和工具结果，包括模型读取的文件正文。不要把不信任的中转站用于私密文件。

## 第三步：整理并撤销

在聊天中输入“把当前文件夹里的文件按扩展名分类”。逐项核对确认提示中的源路径和目标路径，中文界面输入“是”批准或“否”拒绝，英文界面输入 <code>yes</code> 或 <code>no</code>。批准只对当前请求生效。

任务报告中的撤销提示包含任务编号。退出聊天后，在相同工作区运行：

~~~sh
./target/debug/thalion undo TASK_ID --workspace "./trial"
~~~

核对恢复数和冲突数。遇到同名文件时，撤销不会覆盖冲突项。撤销只回滚已记录的内置文件操作，不会撤销命令或外部服务造成的副作用。

## 桌面预览版

1. 选择你信任的中转站或官方服务商。中转站需要填写 HTTPS 地址。输入密钥，点“测试连接”，选好型号后点“检查模型能力”。测试会访问服务商，可能产生费用。确认支持工具调用后点“保存此模型”。
2. 点“选择工作文件夹”，再点“浏览文件夹…”，选中试验文件夹。点“按类型整理文件”。模型会看到消息和列出的文件名。这个流程不发送文件正文。
3. 核对每个文件的原位置和目标位置。点“批准这次移动”或“拒绝这次移动”。要恢复文件，在离开对话前点“撤销整理”。如果原位置出现同名文件，先核对并移开冲突文件，再点“重试撤销”。

开发构建命令见 [CLI 与开发指南](cli-guide.md)。权限范围见[安全与权限](security-and-permissions.md)。

## 后续阅读

- [CLI 与开发指南](cli-guide.md)
- [安全与权限](security-and-permissions.md)
- [记忆与后台任务](memory-and-jobs.md)
- [用量与诊断](usage-and-diagnostics.md)
