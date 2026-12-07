# Third-Party Notices

本项目借鉴的外部代码在此登记（CLAUDE.md 第 27 条）。同时在对应源文件头部注明来源。

格式：

| 本项目文件 | 来源仓库 | commit / 版本 | 许可证 | 说明 |
|---|---|---|---|---|
| `crates/thalion-providers/src/registry/builtin_models.json` | https://github.com/anomalyco/models.dev | 2026-12-06T11:49:46Z 取的 experimental v2.0 数据分片（anthropic、openai、google），当时仓库 HEAD 为 `a65123c`；各分片的 SHA-256 写在文件里 | MIT | 内置模型能力表的数据快照，不是代码。取三家的聊天型号（共 86 个）：上下文窗口、最大输出、工具调用、思考、提示缓存、图片输入、PDF 输入。models.dev 没有流式这一项，由代码按默认开启处理；没记录的能力位一律按不支持。 |
