# 你需要亲自处理的事项（非代码）

- [ ] 查重名：GitHub 搜 “thalion”、域名（thalion.app / .dev）、商标检索
- [ ] 申请 Apple Developer Program（约 99 美元/年，审核需要几天，越早越好）
- [ ] Windows 代码签名证书（M4 前；可先评估 Azure Trusted Signing）
- [ ] 准备测试用的中转站 Key，设置用量上限，**不要提交到仓库**
- [ ] 在 GitHub 建 `thalion` 仓库，开启 main 分支保护：要求 PR、要求 CI 通过、禁止强推
- [ ] 开启 GitHub secret scanning 和 Dependabot
- [ ] 在 GitHub Secrets 中添加 CI 所需的 Key（用于 M1 的真实 provider 冒烟测试）
- [ ] 确认 `docs/contracts/` 和 `docs/adr/` 的内容（M0-T02 前）
