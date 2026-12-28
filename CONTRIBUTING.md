# 参与贡献 / Contributing

用户使用说明见[中文快速上手](docs/zh/quickstart.md)和[English quickstart](docs/en/quickstart.md)。公开文档只描述已核验的产品行为。

下列要点摘自项目内部的 `docs/conventions.md`，供贡献者在公开仓库中查阅。

## 提交前请跑
```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
python3 evals/test_checks.py
pnpm i18n:check
```

## 要点
- 代码标识符、注释、commit message 用英文；用户可见文案一律走 i18n，中英同时补全。
- 不用 `unsafe`；库代码不用 `unwrap`/`expect`/`panic!`/`println!`，日志用 `tracing`。
- 依赖只能从白名单里选，并写在根 `Cargo.toml` 的 `[workspace.dependencies]`；新依赖必须通过 `cargo deny`。
- 测试不联网，只用假 Key（`sk-test-…`、`sk-FAKE…`）。
- 不要为了通过检查而删测试、放宽断言、加 `#[ignore]` 或 `#[allow(...)]`。
- 提交格式 `type(scope): summary`，如 `feat(core): add PermissionService path whitelist`；PR 按模板填写，贴真实的检查结果。
- 不复制 `charmbracelet/crush`、`anthropics/claude-code` 的代码；借鉴其他许可证允许的代码时，在文件头注明来源并登记到 `THIRD_PARTY_NOTICES.md`。

## In English

See the [English quickstart](docs/en/quickstart.md) and [Chinese quickstart](docs/zh/quickstart.md) for user documentation.
These guidelines summarize the project's internal `docs/conventions.md` for contributors.

In short: run the commands above before submitting; English identifiers, comments and commit messages; all user-facing text through i18n (zh-CN and en); no `unsafe`, `unwrap`, `expect`, `panic!` or `println!` in library code; dependencies only from the allowlist, declared in `[workspace.dependencies]`; tests never touch the network and use only fake keys; never weaken a check to make it pass; commit format `type(scope): summary`; do not copy code from `charmbracelet/crush` or `anthropics/claude-code`, and register any other borrowed code in `THIRD_PARTY_NOTICES.md`.
