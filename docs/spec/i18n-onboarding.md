# 双语与首次引导规格

对应 PRD §3、§4。

## 语言检测
用户设置 → 系统 locale（`zh*` → `zh-CN`，其余 → `en`）→ `en` 兜底。

## 资源组织
- 前端 `i18next`，Rust 侧 `rust-i18n`；zh-CN 与 en 同时补全（CLAUDE.md 硬性规则 1）。
- 命名空间：`common / onboarding / settings / errors / tools`。
- key 写成 `namespace.section.item`；禁止拼接句子，插值和复数用库自带语法。
- en 同步加载作为兜底，其他语言懒加载；加载失败回退 en。
- 可选：用户自定义语言包目录（放在"高级"里）。

## CI
- `pnpm i18n:check`：zh-CN 与 en 的 key 集合必须一致，缺失即失败。
- lint 规则禁止在组件和 Rust 用户可见字符串里写死文案。

## 模型侧语言
- System Prompt 固定英文，保持静态。
- "Reply in the user's UI language: <locale>" 放在动态环境尾段，不改 system，不破坏缓存。

## 三步引导
1. **选语言**：默认选中检测结果。
2. **接入模型**：服务商下拉（默认"自定义中转站"）→ 地址 + Key → 测试连接 → 从模型列表选一个（规则见 providers.md）。这一步用一句话提示"中转站能看到发给模型的全部内容"。
3. **选工作文件夹**：选完直接进入对话，给出 3 个示例任务。

要求：
- 每步都能返回上一步；Key 输入框遮蔽显示，保存进 keyring。
- 失败提示是下一步动作，不显示错误码。
- 模型列表交互可参考 `QwenLM/qwen-code`（Apache-2.0，借鉴时保留声明）。

## 验收
- 新用户从安装到完成第一个任务 ≤ 3 分钟，不需要看文档。
- 切换界面语言后，所有页面无英文/中文残留（i18n 检查 + 截图抽查）。
