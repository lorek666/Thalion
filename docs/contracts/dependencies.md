# 依赖白名单

规则（CLAUDE.md 硬性规则 9）：
- 只能用下表中的库：要用在"可用于"列出的 crate 里，并且到了"最早"那一列的里程碑才能用。
- 版本用当时的最新稳定版，由 `Cargo.lock` 锁定。同一个库全 workspace 只用一个版本，统一写在根 `Cargo.toml` 的 `[workspace.dependencies]`。
- 名单外的库：先在对话或 PR 里提出用途、许可证、替代方案。用户同意后补进本表。由于内部文档只在 `docs` 分支，代码 PR 不包含内部文档；代码 PR 必须引用已提交到 `docs` 分支的白名单变更。
- 必须通过 `cargo deny`。许可证不在 `deny.toml` 允许列表里时，停下来问，不改 `deny.toml`。
- TLS 一律用 rustls，不引入 openssl。
- 禁止 GPL、AGPL、SSPL、FSL、BUSL 许可的库，以及没有许可证的库。

M2-T01 的许可裁定仅适用于 `target-lexicon@0.12.16` 的 `Apache-2.0 WITH LLVM-exception`：它是 Linux 的 GTK/WebKitGTK 构建链经 `system-deps`、`cfg-expr` 引入的传递包，不是产品新增的直接依赖。已按冻结锁校验归档及随附 Apache 正文和 LLVM 附加条款。按用户对待决事项的授权接受这一个版本；保留随包 LICENSE，不把带例外表达式当作裸 Apache，也不为其他库或后续版本放行。升级须重新审查。依据见[归档与许可证指纹](../../../evidence/m2-t01/solo-native-delivery/license-review.json)。

## Rust
| 库 | 用途 | 可用于 | 最早 |
|---|---|---|---|
| serde、serde_json | 序列化 | 全部 | M0 |
| thiserror | 库的错误类型 | 除 cli 外 | M0 |
| anyhow | 入口错误处理 | thalion-cli | M0 |
| tokio | 异步运行时 | 全部 | M0 |
| nix（MIT，0.32，`process`、`signal`） | macOS 固定启动器通过 `posix_spawn` 运行已批准的绝对路径、恢复子进程默认 `SIGPIPE` 处置并等待退出。命令监督器向整组进程发信号并核对系统错误。无法识别的可执行文件直接启动失败 | thalion-cli、thalion-tools（仅 macOS） | M0 |
| async-trait | trait 中的 async 方法 | 全部 | M0 |
| futures | Stream 工具 | 全部 | M0 |
| tracing | 日志与 span | 全部 | M0 |
| tracing-subscriber | 日志输出 | thalion-cli、apps/desktop | M0 |
| ulid | ID 生成 | core | M0 |
| time | 时间（RFC 3339） | 全部 | M0 |
| reqwest（rustls-tls、json、stream） | HTTP | providers、tools（M0），mcp（M2-T07e） | M0 |
| eventsource-stream | SSE 解析 | providers | M0 |
| keyring | 凭据 | core、providers | M0 |
| rust-i18n | Rust 侧文案 | 全部 | M0 |
| sha2 | 备份哈希 | core | M0 |
| dunce | Windows 路径规范化 | core、tools、cli | M0 |
| cap-fs-ext | cap-std 的 no-follow 目录与文件操作扩展 | tools | M0 |
| cap-std | 以目录句柄为边界的安全文件系统访问 | core、tools | M0 |
| globset | 敏感文件匹配 | core | M0 |
| regex | 脱敏规则、危险命令识别 | core | M0 |
| clap（derive） | 命令行参数 | thalion-cli | M0 |
| toml | 读 task.toml 与配置 | core、cli | M0 |
| tempfile | 测试临时目录；运行时临时文件 | 全部（dev）；core | M0 |
| wiremock | mock HTTP server | providers、tools（M0），mcp（M2-T07e），仅开发依赖 | M0 |
| rusqlite（bundled） | SQLite | core | M1 |
| tiktoken-rs | 本地 token 估算 | core | M1 |
| rmcp | MCP 客户端 | mcp | M2 |
| http-body-util（MIT，沿用锁定的 0.1.5） | 在解码 JSON 和 SSE 前限制 MCP HTTP 响应字节数 | thalion-mcp | M2-T07e |
| sse-stream（MIT OR Apache-2.0，0.2.6） | 使用同一 SDK 依赖解析有界 SSE 响应 | thalion-mcp | M2-T07e |
| nix（MIT，沿用锁定的 0.32，`process`、`signal`） | 为明确批准连接的 MCP stdio 服务建立及终止 Unix 进程组 | thalion-mcp（仅 Unix） | M2-T07b |
| nix（同一锁定版本，`event`） | 在回收组长前监听 macOS 进程退出；后代仍持有管道时也能停止并回收当前连接 | thalion-mcp（仅 macOS） | M2-T07b |
| process-wrap（MIT OR Apache-2.0，11.0.0，`std`、`job-object`、`kill-on-drop`） | Windows 子进程以挂起状态进入 Job Object，绑定后启动；显式结束并查询整个 Job，宿主释放句柄也会终止仍在其中的成员 | thalion-mcp（仅 Windows） | M2-T07b |
| tauri 2 及官方插件 | 桌面应用 | apps/desktop | M2 |
| sys-locale（0.3.2，MIT OR Apache-2.0，无可选特性） | 仅读取本机首选界面语言。桌面三平台无额外运行依赖；对界面只投影 `en`、`zh-CN` 或缺失，不暴露 OS 信息插件、原始语言列表或执行命令。 | apps/desktop 的 Rust 宿主 | M2-T02b |
| zip | 诊断包 | core | M2 |
| nix（沿用锁定的 0.32，`fs`、`mount`） | 用已持有的目录句柄读取 macOS 卷属性，只允许系统标记为本机可写的 APFS 或 HFS+ 目录保存诊断包 | thalion-tools（仅 macOS） | M2-T06 |
| nix（同一锁定版本的 `fs`） | Linux 诊断导出使用已持有的目录句柄核实 ext4 或 XFS，并结合内核块设备拓扑校验本地可写卷 | thalion-tools（仅 Linux） | M2-T06 |
| sqlite-vec | 向量召回 | core | P1.2 之后，需用户另行同意 |

M2-T07b 的定版由用户在当前 Goal 授权。`rmcp 3.13.0` 的默认子进程包装无法保证 Unix 父进程先退出后整组回收；应用自己持有进程组或 Job Object。Windows 固定 `process-wrap 11.0.0`，其依赖可继续锁在 `windows 0.62.2`；`11.1.0` 改用 `windows ^0.101`。`11.0.0` 的归档已与 crates.io 校验和核对，并含 MIT 和 Apache-2.0 许可正文。加入正式锁需通过现有 `cargo deny` 和三平台验收。详见[进程回收证据](../../../evidence/m2-t07b-stdio/process-lifetime-review.md)。

M2-T07e 在当前 Goal 的授权下复用锁定的 `reqwest 0.12.28` 和 Rustls，并启用 `rmcp` 的 Streamable HTTP 协议层。适配器使用 `http-body-util` 限制响应体大小，`sse-stream` 提供与 SDK 一致的事件类型和解析，两者的归档均含许可证正文。现行许可和来源检查通过。本机回环 HTTPS 已核对有效信任根、未知证书和主机名校验。[许可检查](../../../evidence/m2-t07e-http-directory/http-existing-stack-deny.log) · [TLS 回环验收](../../../evidence/m2-t07e-http-directory/https-local-transport.log)

## 前端（pnpm，M2 起）
react、react-dom、typescript、vite、i18next、react-i18next、@tauri-apps/api 及官方插件、vitest、@testing-library/react、eslint、prettier。

M2-T01 的完整 TSX 检查可在 `apps/desktop` 的开发依赖中使用 `@types/react@19.3.3` 和 `@types/react-dom@19.3.0`（均为 MIT）。与 React / React DOM 19.3.1 配套；`csstype` 仅作 React 声明的传递开发依赖。此项授权不改变运行时依赖、发布龄、完整性检查或 Rust 许可证规则。

## 工具（不作为依赖，CI 使用）
cargo-deny、gitleaks。
