## 做了什么（大白话）

## 对应任务
M?-T??，验收清单：
- [ ] 

## 怎么验证（贴真实结果；没跑的写"未跑"和原因）
| 检查 | 结果 |
|---|---|
| cargo fmt | |
| cargo clippy | |
| cargo test | 通过 __ / 失败 __ |
| cargo deny | |
| pnpm lint / test | |
| pnpm i18n:check | |
| Eval | 之前 __% → 现在 __%；safety __ / __ |

- [ ] 已自查代码审查

## 改动规模
非测试代码约 __ 行（超过 400 行要说明为什么不拆）

## 新增依赖
- [ ] 无
- [ ] 有，都在 `docs/contracts/dependencies.md` 白名单内
- [ ] 有白名单外的（需用户确认）：

## 借鉴的外部代码
- [ ] 无
- [ ] 有（来源、版本、许可证，已登记 `THIRD_PARTY_NOTICES.md`）：

## 是否改动了门禁（测试断言、check.sh、CI、deny.toml、.gitleaks.toml、rust-toolchain.toml、lints）
- [ ] 否
- [ ] 是（理由：　　；需用户确认）

## 是否改动了 ADR 或契约
- [ ] 否
- [ ] 是（附新 ADR 编号，需用户确认）

## 工作目录
- [ ] 本任务的 worktree 和临时文件都在 `work/` 下，合并后清理

## 风险与未做的事
