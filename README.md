# BastionTerm · 垒桥终端

**让 AI Agent 在只开放交互式 SSH 的堡垒机上工作，你可以看着它执行，也可以随时接手。**

BastionTerm gives your agent and your terminal the same SSH shell. It works with bastions that allow an interactive PTY but disable SSH exec channels. Open a host tab, follow the output, and take over when a command needs your input. Agents connect over MCP.

普通 Agent 常用 `ssh host command`。有的堡垒机允许用户登录，却拒绝这种远程执行请求。垒桥终端沿用你的账号和访问权限，在已登录的交互式 shell 中发送命令并读取结果。同一台主机保留工作目录和环境，不同主机独立接管、交还。

**和 Warp 比，哪里更顺手？** 在我们日常使用的交互式堡垒机上，最省事的是交接。Agent 执行到一半需要人工处理时，你在同一标签里接手，处理完再交还，双方都能看到刚才发生了什么。

[下载 macOS 或 Windows 版本](https://github.com/jichengwei001/bastionterm/releases) · [MCP 配置与 Agent 提示词](MCP配置与Agent提示词.md)

## 三步开始

1. 解压对应平台的发布包，打开 BastionTerm，点「连接配置」添加你有权访问的 SSH 主机。
2. 点「MCP 设置」为每个 Agent 新建令牌，勾选允许访问的主机，分别复制 HTTP 配置到对应客户端并重新加载。请保持垒桥窗口打开，可最小化。移动应用后地址仍有效。
3. 告诉 Agent「在刚配置的主机运行 `pwd`」。你会看到实时输出，点「接管终端」即可操作同一个 shell。

[![浅色主题下的 BastionTerm 桌面截图：左侧是 SSH 命令和输出，右侧是 Agent 执行记录](docs/terminal-light.png)](docs/terminal-light.png)

## 使用桌面终端

- **登录**　支持密码和本机 SSH 私钥。使用密钥时在「连接配置」选择私钥文件，有口令再填写。主机可以填域名、IPv4 或 IPv6 地址。
- **sudo 密码**　在当前 Bash 里直接运行 `sudo 命令`。当服务器要求密码时，打开对应标签，在弹窗中核对目标和命令后输入。Agent 的任务会原地等待，无需接管。垒桥不保存 sudo 密码。详情见[使用说明](docs/desktop.md#sudo-密码)。
- **查找输出**　点终端工具栏的「查找」，用 Enter 和 Shift+Enter 切换匹配项。粘贴包含换行或控制字符的内容时会先请你确认。

- **找主机**　点左上角主机图标，按分组、收藏或最近连接选择，也可以搜地址、账号和备注。支持导入和导出 JSON、CSV 主机清单。
- **文件**　点左侧文件夹打开目录树，终端切换目录后会自动定位。可按名称、大小或时间排序，双击编辑，右键预览和修改权限、压缩或解压。支持拖放和批量传输。复用当前 SSH 会话，远端无需 Python 和 SFTP。
- **Agent 授权**　每个客户端可以单独限定主机，终端和右侧记录显示执行者。老配置继续使用「默认 Agent」，默认保留全部主机权限，可在「MCP 设置」中调整。
- **终端工具**　点「工具」管理快捷命令、参数预览、标签、字体和连接状态。右栏可检索 Agent 记录。选中报错后点「交给 Agent」，检查内容后复制。
- **切换主机**　每个标签对应一条独立的 SSH 会话。点当前标签查看等待原因和任务。展开右栏，点命令定位输出。
- **接管与交还**　接管后前台程序继续运行，你可以直接回答提示。回到空闲提示符后，可附言交还。仅需阻止后续任务时，点「暂停派发」。
- **重连与退出**　标签上的 ↻ 重新登录并打开新 shell。关闭桌面窗口会最小化。要断开所有 SSH，请在 Windows 点右侧「退出」，在 Mac 按 ⌘Q。

[快捷键、全屏、复制粘贴及故障排查](docs/desktop.md)

## 本机文件

- macOS 使用 `~/Library/Application Support/BastionBridgeGPUI/`。
- Windows 使用 `%LOCALAPPDATA%\BastionBridgeGPUI\`。
- `profiles.json` 保存配置元数据，`credentials.json` 保存选择记住的明文密码或私钥口令，`known_hosts` 保存首次接受的主机密钥。Unix 配置文件权限为 0600。早期 GPUI 格式的密码会在首次读取配置时迁移。使用 `BASTION_GPUI_HOME` 可指定独立目录。
- `mcp-http.json` 保存端口和 Agent 令牌，`places-*.json` 保存目录偏好、收藏和备份位置。`layout.json` 保存桌面布局，`workspace.json` 保存标签设置和主动收藏的明文快捷命令。请勿分发个人数据目录。
- `sessions.json` 只保存标签和目标，后台重启后显示为断开。分享时请分发发布包。

## 源码构建

桌面界面使用原生 GPUI。SSH、存储、HTTP 服务和 MCP（Streamable HTTP）使用 Rust。浏览器入口内嵌原版页面与 xterm.js，运行桌面程序不需要 Node、Python 或 WebView。

macOS 需要 Rust 和 Xcode Command Line Tools，执行 `cargo build --release --locked` 后运行 `sh scripts/package-macos.sh`。打包脚本另需 Python 3 生成依赖声明。Windows 需要 Rust MSVC、Visual Studio C++ Build Tools 和 Windows SDK（含 fxc.exe），在源码目录的 PowerShell 中执行 `.\scripts\package-windows.ps1`。使用 release 构建以将 Windows 图形着色器编入程序。测试命令为 `cargo test --locked`。

## 许可

原创代码采用 [MIT](LICENSE)。字体、终端组件和第三方源码的许可见 [第三方声明](THIRD-PARTY.md)。
