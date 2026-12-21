# MCP 配置与 Agent 提示词

### 本机 HTTP

在桌面窗口点「MCP 设置」→「＋ 新建」，输入易于识别的名称，例如 Codex、Pi。勾选允许使用的主机并点「创建令牌」。在列表中选中这个 Agent，选择「通用 MCP」或「pi agent」，点「复制配置」，合并到客户端已有的 `mcpServers` 并重新加载。Pi 用户可写入 `~/.pi/agent/mcp.json`，在 Pi 中执行 `/reload`。配置含访问令牌，请仅保存在自己的客户端。

### 给不同 Agent 分配主机

- 分别创建和复制配置。共用同一令牌的客户端显示同一个名字。右侧执行记录保留命令开始时的名称。
- 选定主机后，客户端只能通过 MCP 列出、连接和操作获准的主机。改地址、端口或账号后需重新勾选。仅改名称或备注不影响授权。「全部主机」还包括临时会话和将来新增的主机。
- 旧版令牌对应「默认 Agent」，升级时保留全部主机权限。各客户端迁移完毕后，可在「管理授权」里收紧范围或撤销。重置或撤销后旧令牌无法继续调用，已发往远端的命令可能仍在运行。
- 限制作用于 MCP 接口。拥有同一本机系统账户的程序仍可能访问该账户的配置文件或打开本机网页。不要把此功能当作不同用户之间的系统级隔离。多个 Agent 获准使用同一主机时，仍共用同一个 shell 和工作目录。

### 配置示例

下面是通用配置的格式。实际端口和令牌以桌面窗口显示的为准。

```json
{
  "mcpServers": {
    "baoleiji-pty": {
      "type": "http",
      "url": "http://127.0.0.1:8767/mcp",
      "headers": { "Authorization": "Bearer <MCP_TOKEN>" }
    }
  }
}
```

首次启动从 8767–8799 中选一个空闲端口，并将端口和令牌保存在用户数据目录的 `mcp-http.json`。移动 .app 或 EXE 后，重新打开即可继续使用原配置。端口被占用时，释放该端口后重试。数据目录独立的实例各有自己的端口与令牌。

执行期间请打开桌面窗口或本机终端网页，桌面可最小化。`--ensure` 只启动本机 HTTP 服务。未打开窗口时，Agent 可查询状态与旧结果，无法派发新的远端任务。多个客户端共用已有 SSH 会话，控制权和任务状态按主机独立。

从旧版迁移时，用桌面窗口复制的服务项替换原来的 `command` 和 `args` 配置，然后重新加载客户端。自 0.2.49 起，MCP 统一使用本机 HTTP。各客户端请保留自己的超时和工具授权设置。

### 可直接交给 Agent 的提示词

> 使用 baoleiji-pty。只在我指定主机的可见终端中执行命令和文件操作，不另开 SSH、SFTP、后台任务或分离进程。先用 ssh_list_sessions 检查会话，或从 ssh_list_profiles 选对应 profile_id 调 ssh_connect。发给我 web_url。每次都传明确的 session_id。先通过 ssh_connect 或 ssh_status 核对 connection_id，在接受此字段的后续工具中一并传入。连接变化时停止旧操作，先核对结果。若提示 window_required，调用 ssh_start_web 并提醒我打开窗口。
>
> 先读 ssh_status 的 owner、waiting_for、handoff 和 cwd。人工接管或暂停时等待。优先给 ssh_execute 传绝对路径 cwd。同一标签共享目录和环境。queued 或 running 表示已受理，保留 id，命令用 ssh_poll 和上次 offset，文件用 ssh_file_poll，不要重复提交。需要确认或验证时请我在本机操作。sudo 弹框由我填写，切勿在聊天、附言或命令中索要或提交凭据。
>
> 交还后核对 handoff.note、cwd 和原任务结果，勿重复处理。按需用 ssh_output 查保留的输出。修改前用 ssh_file_read 取得当前版本，传给 ssh_file_write。遇到冲突、断线或超时，先核对实际状态，再决定下一步。只在我要求时取消自己的任务或断开指定主机。

在「工具」→「连接与 MCP」核对本机地址、服务版本、窗口数和最近请求对应的标签。标签拖动、改短名称和固定不改变 `session_id`。同一标签重连后 `connection_id` 会变化。为兼容旧客户端，这个字段可选，建议新客户端在所有包含该参数的工具中传入它。

### 17 个工具

| 用途 | 工具 | 用法 |
| --- | --- | --- |
| 连接 | ssh_start_web、ssh_list_profiles、ssh_connect、ssh_list_sessions、ssh_status、ssh_disconnect | 会话独立，重连后检查 connection_id |
| 命令 | ssh_execute、ssh_poll、ssh_cancel | 单条命令最多 128000 个 UTF-8 字节。offset 按 Unicode 字符计数 |
| 输出 | ssh_output | 传 session_id、id。tail 读末尾，line 从 0 起算，limit 最多 500 行。query 与 context 查上下文 |
| 文件 | ssh_file_list、ssh_file_read、ssh_file_write | 远端使用绝对路径。读取可传 mode、offset 和 length。已有文件写入需传原 sha256，编辑器支持 1 MiB 以内的 UTF-8 文本 |
| 传输 | ssh_file_upload、ssh_file_download | 传 path 和 local_name。只接受交换目录里的单个文件名 |
| 文件任务 | ssh_file_poll、ssh_file_cancel | 传 session_id 和文件任务 id，仅处理自己的任务 |

在桌面「MCP 设置」选中对应 Agent，按需点「启用并打开上传目录」或「启用并打开下载目录」。目录为数据目录下的 `exchange/<agent_id>/upload` 和 `exchange/<agent_id>/download`，默认 Agent 的编号为 `default`。上传仅放入允许该 Agent 发送的文件。下载遇到本机同名文件会停止。移走内容并删除对应空目录可停用该方向。

当前标签保留最近 20 条命令，每条命令和终端缓冲各保留最近 200 万字符。`truncated` 表示更早部分已经淘汰，`clipped` 表示单次响应内有裁剪。错误中的 `guidance` 给出原因、能否重试和建议动作。读取已收到的输出不占用远端终端。
