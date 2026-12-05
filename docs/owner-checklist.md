# 你需要亲自处理的事项（非代码）

- [ ] 查重名：GitHub 搜 “thalion”、域名（thalion.app / .dev）、商标检索
- [ ] 申请 Apple Developer Program，用于 macOS Developer ID 签名与公证（约 99 美元/年，审核需要几天，越早越好；v1 不上架 App Store）
- [ ] Windows 代码签名证书，用于直接下载的安装包（M4 前；可先评估 Azure Trusted Signing）
- [ ] 准备测试用的中转站 Key，设置用量上限，**不要提交到仓库**
- [x] GitHub 的 `main` 要求 PR，三平台 Rust、`deny`、`secrets`、`eval-checks` 六项检查为必需，规则适用于管理员，禁止强推（2026-12-05 已核对）。
- [x] 已开启 GitHub 私密漏洞报告，公开 `SECURITY.md` 中的报告入口可用（2026-12-05）。
- [ ] 开启 GitHub secret scanning 和 Dependabot
- [ ] 在 GitHub Secrets 中添加 CI 所需的 Key（用于 M1 的真实 provider 冒烟测试）
- [ ] 确认 `docs/contracts/` 和 `docs/adr/` 的内容（M0-T02 前）
