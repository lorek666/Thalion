# CLI 与开发指南

## 构建

使用仓库固定版本的 Rust、Node 和 pnpm。从仓库根目录安装前端依赖并构建桌面预览版：

~~~sh
pnpm install --frozen-lockfile --ignore-scripts --ignore-pnpmfile
pnpm -C apps/desktop build
cargo run --locked -p thalion-desktop
~~~

只使用 CLI 时，构建命令行二进制：

~~~sh
cargo build --locked -p thalion-cli --bins
./target/debug/thalion --help
~~~

## CLI 命令

<code>thalion</code> 提供以下命令：

- <code>thalion chat</code>：开始交互聊天。用 <code>--provider anthropic|gemini|relay</code> 选服务、<code>--model MODEL_ID</code> 选型号、<code>--workspace PATH</code> 指定工作区。中转站还需通过 <code>--base-url URL</code> 或 <code>THALION_BASE_URL</code> 设置 HTTPS 基础地址。
- <code>thalion test-connection</code>：测试连接并检查工具调用、流式输出、长上下文和提示缓存能力。
- <code>thalion undo TASK_ID --workspace PATH</code>：撤销任务内记录的文件改动。
- <code>thalion eval run evals/tasks</code>：运行仓库离线 Eval；<code>--min-pass</code> 只能设为 0.9 到 1.0。
- <code>thalion eval live --provider PROVIDER --model MODEL_ID</code>：对指定模型运行真实模型行为检查，会连接服务并可能产生费用。

实时连接需要预先存入系统钥匙串的凭据。Anthropic 使用 <code>thalion-anthropic</code> 服务，Gemini 使用 <code>thalion-gemini</code>，兼容中转站使用 <code>thalion</code>。默认账户为 <code>default</code>。CLI 不会在命令行参数或配置文件中接收 Key。

全局选项 <code>--locale zh-CN</code> 或 <code>--locale en</code> 可指定界面语言。交互聊天支持 <code>/compact</code> 压缩较早上下文；重启时加 <code>--resume</code> 可恢复已验证的对话文本，不会重跑之前的工具或恢复旧批准。

## Eval 与检查

<code>eval run</code> 在本机运行仓库提供的任务夹具，不需要真实模型凭据。检查器验证任务产物和安全边界。<code>eval live</code> 才会访问真实服务。提交改动前，按[贡献指南](../../CONTRIBUTING.md)执行格式、测试、依赖和 Eval 检查。

## 日志与排障

CLI 将运行和用量记录保存在本机，日志中的凭据和敏感字段会脱敏。不要在聊天或 shell 命令里粘贴 API Key。连接失败时先检查服务地址、钥匙串中对应服务和账户的已保存凭据、账户余额及网络。

若 <code>--resume</code> 找不到匹配的已验证历史，请确认工作区、服务商、钥匙串账户和型号都与原会话一致；不需要恢复时，移除 <code>--resume</code> 开始新会话。文件撤销冲突会列出冲突数，不会强行覆盖目标文件。

有关产品权限边界，请看[安全与权限](security-and-permissions.md)；有关 Token 统计和诊断包，请看[用量与诊断](usage-and-diagnostics.md)。

## 后续阅读

- [快速上手](quickstart.md)
- [参与贡献](../../CONTRIBUTING.md)
