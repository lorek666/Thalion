# 编码、测试与提交约定

CLAUDE.md 的硬性规则优先；本文件是细则。

## 语言
| 内容 | 语言 |
|---|---|
| 代码标识符、代码注释、commit message | 英文 |
| 用户可见文案 | i18n 资源，zh-CN + en |
| PR 描述、CLAUDE.md、任务说明、PROGRESS | 中文 |
| 用户文档（README、使用指南、SECURITY） | 中英各一份 |

## Rust
- 根 `Cargo.toml` 用 `[workspace.lints]` 固化以下规则（M0-T01 配置），各 crate 写 `lints.workspace = true`：
  - `unsafe_code = "forbid"`。确实需要 `unsafe` 时先写 ADR。
  - clippy：`unwrap_used`、`expect_used`、`panic`、`todo`、`unimplemented`、`dbg_macro`、`print_stdout`、`print_stderr` 设为 deny。
  - 根目录 `clippy.toml` 写 `allow-unwrap-in-tests = true`、`allow-expect-in-tests = true`。
- 错误：库 crate 用 `thiserror` 定义具体错误类型；只有 `thalion-cli` 可以用 `anyhow`。
- 输出：库里不用 `println!`，一律用 `tracing`；CLI 的用户输出走 i18n。
- 路径：用 `Path`/`PathBuf`，不拼字符串；规范化统一走一个函数（Windows 上用 `dunce`）。
- 时间和随机数：通过参数或 trait 注入，方便测试。
- 公共 API 写文档注释（英文）。

## 测试
- 测试不访问外网：HTTP 用 `wiremock`，模型用共享的 mock provider（放在 `thalion-providers` 的 `mock` 模块，`#[cfg(any(test, feature = "mock"))]`），不要各写一套。
- 临时文件一律用 `tempfile`，它会落在 `TMPDIR`，也就是 `work/tmp/`。
- 不依赖当前时间、执行顺序、系统语言、用户主目录；需要主目录时用 `THALION_HOME`。
- 路径断言要能在 Windows 上通过：不写死 `/`，比较前先规范化。
- 修一个 bug 附一个回归测试；新功能附至少一个 Eval 任务（见 `docs/spec/evals.md`）。
- 测试名写清楚意图，例如 `deny_symlink_escape_outside_workspace`。

## 提交
- 格式：`type(scope): summary`
  - type：`feat` / `fix` / `docs` / `test` / `refactor` / `chore` / `ci`
  - scope：crate 名去掉 `thalion-`，例如 `core`、`providers`；文档用 `docs`。
  - 例：`feat(core): add PermissionService path whitelist`
- 一个提交做一件事；不提交 `work/`、`.env`、真实 Key、大文件。
- 合并方式：squash merge；PR 标题同样格式，末尾带任务号，如 `… (M0-T04)`。

## PR
- 粒度：非测试、非生成代码约 400 行以内。超过就拆，拆不开要在 PR 里说明原因。
- 一个 PR 只对应一个任务。
- 描述按 `.github/pull_request_template.md` 填写，命令结果贴真实输出摘要。

## 以后再定（M4 前）
版本号与 CHANGELOG 规则、发布流程、外部贡献者审核流程。
