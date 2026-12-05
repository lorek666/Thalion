# 泰然 Thalion

[English](README.en.md)

泰然是一个面向普通用户的开源桌面 Agent。它在你选定的文件夹里帮你整理文件、改文档、查资料、跑命令，动手改之前会先征得你的同意。

> 状态：早期开发中（M0：macOS 命令行版本）。还不能日常使用。

## 设计原则
- **先问再做**：写入、删除、执行命令、联网前都要你确认；危险操作每次单独确认。
- **只碰你给的文件夹**：工作区外的路径和 `.env`、密钥、`~/.ssh` 等敏感文件一律拒绝。
- **文件改动可撤销**。内置文件工具改动前会建立恢复点，即使文件夹没有使用 Git 也能撤销。执行命令、上传文件和调用外部服务可能产生无法撤销的结果，泰然会在请求确认时提醒你。
- **命令在沙箱里跑**：macOS 上用系统沙箱限制命令能访问的范围，沙箱不可用时直接拒绝。
- **凭据不落盘**：API Key 只存在系统钥匙串里，日志默认脱敏。

## 从源码构建
需要 Rust（版本见 `rust-toolchain.toml`，用 rustup 会自动安装）。

```
cargo build --workspace
cargo test --workspace
```

## 参与贡献
见 [CONTRIBUTING.md](CONTRIBUTING.md)。安全问题请按 [SECURITY.md](SECURITY.md) 私下报告。

## 许可证
[Apache-2.0](LICENSE)。借鉴的外部代码登记在 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
