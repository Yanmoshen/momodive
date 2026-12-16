# momodive

让 Codex 和 Claude Code 通过 MCP 看屏幕、在后台操作 Windows 软件。

> **状态：开发中，还不能用。** 代码没有完整编译和测试过，MCP 服务也还没写。接口随时会变。

momodive is an MCP server, in Rust, that will let Codex and Claude Code see and operate Windows apps. It is a work in progress: the code has not been fully built or tested, and the MCP server itself is not written yet.

## 目标

- 只支持 Windows。
- 第一阶段做 MCP 服务，只接 Codex 和 Claude Code，并支持 OpenAI 兼容格式的模型 API。
- 以后再做 Tauri 桌面应用，和 MCP 共用同一个核心。

## 目录

| 目录 | 内容 |
|---|---|
| `crates/core` | 核心：命令解析、坐标换算、隐私范围，不直接调用系统 |
| `crates/windows` | Windows 部分：截图、界面元素读取、后台输入 |
| `crates/mcp` | MCP 服务（未开始） |

## 安全

危险操作的拒绝判断还没有接上。请不要在有重要数据或已登录重要账号的电脑上运行开发中的版本。

## 来源和许可

momodive 由 [Freefall](https://github.com/walidboulanouar/freefall) 的 Rust 代码改造而来，是独立项目，和 Freefall 官方无关。两者都使用 MIT 许可，见 [LICENSE](LICENSE)。
