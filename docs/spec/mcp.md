# MCP 规格

对应 PRD §5.4。代码放 `crates/thalion-mcp`，基于 `rmcp`（使用前核对该版本 LICENSE）。

## 交付
- **MCP Client（M2）**：连接、工具发现、调用、子进程生命周期、目录缓存、OAuth。
- **工具商店 UI（M3）**：开关式启用，不展示配置 JSON。

## 传输
- stdio 子进程（首选）、Streamable HTTP。
- 每个 server 一个连接池条目；懒连接，首次用到其工具时才启动。

## 子进程生命周期
- `Drop` 时 kill 整个进程树：Unix 用进程组，Windows 用 Job Object；应用退出时统一清理。
- 超时：握手 10s、`list_tools` 10s、单次调用默认 60s（可按 server 配置）。
- 重启退避：1s → 2s → 4s …，上限 60s；5 分钟内崩溃 5 次则标记不可用，并提示用户下一步动作。
- 验收：集成测试启动、调用、退出后检查进程表，**零残留**。

## 工具目录
- 按 `server_id + serverInfo.version` 缓存到磁盘；冷启动先读缓存，后台刷新（job `kind='mcp_refresh'`）。
- 刷新结果在下一个上下文窗口才生效，不在会话中途改动 tools 前缀。
- 工具名为 `<server>__<tool>`，与内置工具一起按名称全局排序（ADR 0005）。
- 单个工具描述 > 1KB 时截断；全部工具 schema 超 4k 时改为 `tool_search`（见 context.md）。

## 权限
- 每次调用都走 `PermissionService`（ADR 0003）。server 的 annotations（如 `readOnlyHint`）只用于展示，不作判定依据。
- 默认按“写入/命令”级处理，调用前询问。高级设置可预先授权单个工具的普通调用。越界和敏感路径始终拒绝，危险操作仍逐次确认，见[权限行为表](permissions.md)。
- 商店里的"启用"只表示允许连接，不代表放行每次调用。
- 工具返回内容视为不可信数据，按 context.md 分级处理。

## 凭据与缓存
- OAuth token 和 API Key 只存 keyring，条目名 `thalion/mcp/<server_id>`（ADR 0006）；不进 SQLite、日志和诊断包。
- private_partition：工具目录缓存和响应缓存按账号分区；切换或注销账号时清理该分区。

## 工具商店 UI（M3）
- 列表来自内置配置文件（如"邮件""日历"），以开关形式启用；需要登录时走 OAuth 流程。
- 手动添加 server 放在"高级"里。

## 禁止
- 信任 server 自带的权限声明。
- 让凭据出现在日志或错误信息中。
- 会话中途改写 tools 前缀。
