# momodive

让 Codex 和 Claude Code 通过 MCP 看屏幕、在后台操作 Windows 软件。

> **状态：开发中，代码写完但还没有运行过。** 目前只保证能编译，没有跑过测试，也没有连过真实的窗口、Codex、Claude Code 或模型。接口随时会变。
>
> **危险操作会被拦截，规则来自 Freefall。** 见[安全](#安全)。
>
> 前台模式默认关闭，打开后会接管鼠标和键盘；没有测试过。

momodive is an MCP server, in Rust, that lets Codex and Claude Code see and operate Windows apps in the background. It is a work in progress: everything below compiles, but nothing has been run or tested yet. Dangerous actions are blocked by Freefall's safety rules. Build it with `cargo build --release`, then add it with `claude mcp add` or `codex mcp add` as shown below.

## 功能

有两种用法，底层是同一套代码：

- **一步一步操作**：Codex 或 Claude Code 自己看截图、自己规划，每次发几条命令。不需要另外配置模型。
- **交出整个任务**：momodive 用你配置的模型自己看、自己操作，直到完成。

| 工具 | 作用 |
|---|---|
| `list_windows` | 列出打开的窗口 |
| `observe` | 看一个窗口：截图和界面元素列表，窗口被挡住也可以 |
| `act` | 在刚看过的窗口里执行命令，例如 `press #3`、`set #5 "文字"`、`click 400 300`，然后返回新的截图 |
| `zoom` | 用原始分辨率看窗口的一部分 |
| `restore_window` | 显示最小化的窗口，但不放到最前面 |
| `run_task` | 把整个任务交给内置规划，马上返回任务编号 |
| `task_status` | 等一个任务结束并看结果 |
| `tasks` | 列出最近的任务 |
| `decide` | 就当前画面向模型提问：是不是、选哪个、打几分，不操作 |
| `stop` | 停止所有正在做的事，松开按住的键 |
| `set_mode` | 切换后台、前台（真实鼠标键盘）和演练模式 |
| `resume` | 你连按两次 Esc 停止后，同意继续时用 |

默认在后台操作，不动你的鼠标和键盘。后台模式用不了 Ctrl、Alt、Shift、Win 组合键。前台模式要先在设置里打开 `real_input` 才能用，打开后会接管鼠标和键盘，你一动鼠标或键盘它就暂停。操作过程中连按两次 Esc 会停止；Esc 监听启动不了时什么都不会执行。

## 安装

目前只能自己编译。需要 Windows 10 或 11（x64）、Rust 1.89 以上和 Visual Studio 的 C++ 生成工具。

```powershell
git clone https://github.com/Yanmoshen/momodive
cd momodive
cargo build --release
```

编译出来的程序是 `target\release\momodive.exe`。在 momodive 目录里运行下面的命令，把它接到客户端：

```powershell
claude mcp add --scope user momodive -- "$PWD\target\release\momodive.exe"
codex mcp add momodive -- "$PWD\target\release\momodive.exe"
```

## 设置

只有 `run_task` 和 `decide` 需要设置模型。把 [config.example.json](config.example.json) 复制到 `%APPDATA%\momodive\config.json`，再改成你的模型。设置在下一次调用时生效，不用重启。

| 名称 | 含义 |
|---|---|
| `models.planner` | 看截图、决定下一步的模型，要能看图 |
| `models.decider` | 判断任务有没有完成的模型，可以不设，不设时用规划模型 |
| `base_url`、`model` | OpenAI 兼容接口的地址和模型名 |
| `api_key_env` | 存放 key 的环境变量名 |
| `api_key` | 直接写 key，只能写在你自己的设置文件里 |
| `real_input` | 是否允许前台模式（真实的鼠标和键盘），默认不允许 |

也可以用环境变量，它们比设置文件优先：`MOMODIVE_PLANNER_BASE_URL`、`MOMODIVE_PLANNER_MODEL`、`MOMODIVE_PLANNER_API_KEY`，以及把 `PLANNER` 换成 `DECIDER` 的三个。

Codex 不会把你的环境变量都传给 MCP 服务。用 `api_key_env` 时，要在 `~/.codex/config.toml` 已有的 `[mcp_servers.momodive]` 下面加一行 `env_vars`：

```toml
[mcp_servers.momodive]
command = '...'
env_vars = ["OPENROUTER_API_KEY"]
```

## 目标

- 只支持 Windows。
- 第一阶段做 MCP 服务，只接 Codex 和 Claude Code，并支持 OpenAI 兼容格式的模型 API。
- 以后再做 Tauri 桌面应用，和 MCP 共用同一个核心。

## 目录

| 目录 | 内容 |
|---|---|
| `crates/core` | 核心：执行、规划循环、模型接口，不直接调用系统。`service.rs` 是给 MCP 和桌面应用共用的入口 |
| `crates/lines` | Freefall 的命令行解析器，规划模型写的每一行都由它解析 |
| `crates/pycompat` | Freefall 用来让 Rust 和 Python 结果一致的辅助代码 |
| `crates/windows` | Windows 部分：截图、界面元素读取、后台和真实输入、网络请求 |
| `crates/mcp` | MCP 服务，程序名 `momodive` |

## 安全

- **危险操作会被拦截，规则来自 Freefall 的安全闸门。** 每一行命令执行前都会检查：危险的终端命令（如 `rm -rf`、`format C:`）一律拒绝；删除、关闭窗口或退出程序、发送、打开“运行”或锁屏的快捷键，带换行的文字，点按钮名或对话框写着发送、删除、付款、登录的东西，操作密码框和付款信息框，都要先问你。现在 MCP 里没有人能回答，所以这些一律拒绝；桌面程序以后会弹窗问你。规则不能保证拦下所有危险操作，请不要在有重要数据或已登录重要账号的电脑上运行。
- 截图和窗口里的文字会交给 Codex 或 Claude Code。用 `run_task` 时，还会发给你设置的模型服务。
- 密码框的内容不会被读取，但截图里看得见的内容都会发出去。

## 还没有验证的部分

以下都写好了，但没有在真实环境里运行过：

- 和 Codex、Claude Code 的连接。
- 截图、读取界面元素、后台点击和输入，以及真实鼠标键盘。
- 连接模型和 `run_task` 的整个过程。
- 连按两次 Esc 停止。

还没有做：危险操作的确认、用 Codex 或 Claude 的订阅登录做规划、可以直接下载的程序、桌面应用。

## 来源和许可

momodive 由 [Freefall](https://github.com/walidboulanouar/freefall) 的 Rust 代码改造而来，是独立项目，和 Freefall 官方无关。`crates/lines` 和 `crates/pycompat` 基本是 Freefall 的原样代码，规划循环、提示词和完成判断是照它的 Python 代码翻译的。两者都使用 MIT 许可，见 [LICENSE](LICENSE)。
