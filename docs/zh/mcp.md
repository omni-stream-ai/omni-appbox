# AppBox MCP

`appbox mcp` 通过标准输入和标准输出提供 MCP 工具，供 Omni Code 的 Codex 会话或其他支持 stdio 的 MCP 客户端使用。标准输出每行承载一条 JSON-RPC 消息。AppBox 在启动时读取以下环境变量。

| 环境变量 | 用途 |
| --- | --- |
| `APPBOX_MCP_PROJECT` | 必填，AppBox 项目标识，例如 `demo` |
| `APPBOX_MCP_TARGET` | 可选。设置时使用指定静态目录或 URL。省略时读取项目名对应的本机已保存配置，包括启动命令 |
| `APPBOX_MCP_PROFILE` | 可选，项目内的持久浏览器配置名。省略或留空时，每个会话使用临时配置 |
| `APPBOX_MCP_RUNTIME` | 可选，`browser`、`native` 或 `android`。缺省为 `browser`。后两者使用已保存的项目配置，省略 `APPBOX_MCP_TARGET` 和 `APPBOX_MCP_PROFILE` |

每个 MCP 进程只能操作它通过 `appbox_start` 或 `appbox_android_start` 创建的会话。客户端可以选择浏览器模式，项目、启动目标和浏览器配置由服务器环境决定。若启动目标是网页，网页自身仍可重定向、加载网络资源或通过链接导航。MCP 进程在 stdio 连接正常结束时会尝试停止仍由它管理的会话。

如果 MCP 进程被强制终止，浏览器和原生桌面的 Worker 会结束正在启动或运行的专属会话。已经启动的会话会封存录屏，保留已有证据，并在报告中记录 `stop_reason: mcp_owner_exited`。正在执行的单次调用有自己的超时，回收可能等该调用返回后完成。

## 在 Omni Code Bridge 中配置

将以下内容加到对应 Codex 配置文件。默认配置位于 `$CODEX_HOME/config.toml`，未设置 `CODEX_HOME` 时位于 `~/.codex/config.toml`。命名配置使用同一目录下的 `<profile_id>.config.toml`。请将示例中的可执行文件路径和静态目录换成 Bridge 所在机器上的实际绝对路径。可以省略 `APPBOX_MCP_TARGET`，使用该机器已保存的项目配置；若要打开已运行的受信任测试站点，可将它设为完整 URL。

```toml
[mcp_servers.appbox]
command = "/opt/appbox/bin/appbox"
args = ["mcp"]
tool_timeout_sec = 60

[mcp_servers.appbox.env]
APPBOX_MCP_PROJECT = "demo"
APPBOX_MCP_TARGET = "/srv/demo/dist"
```

也可通过 Bridge 的受认证配置 API 保存同一条目。先请求 `GET /v2/mcp/config?profile_id=default`，从响应的 `data.revision` 取得当前版本，再向 `PUT /v2/mcp/servers/appbox?profile_id=default` 提交以下 JSON，将 `expected_revision` 换成该值。返回冲突时重新读取配置再保存。

```json
{
  "expected_revision": "<data.revision>",
  "config": {
    "command": "/opt/appbox/bin/appbox",
    "args": ["mcp"],
    "env": {
      "APPBOX_MCP_PROJECT": "demo",
      "APPBOX_MCP_TARGET": "/srv/demo/dist"
    },
    "tool_timeout_sec": 60
  }
}
```

加载配置后，可使用 Bridge 的 `GET /v2/mcp/inventory?profile_id=default` 检查 `appbox` 及其工具是否已注册。开始验收时先调用 `appbox_start`，随后把返回的 `session_id` 传给其他工具。浏览器模式需要 Chrome 或 Chromium，桌面会话需要 Xvfb 和 xauth。原生模式还需要 Openbox、xdotool、ImageMagick 及 dbus-run-session。录屏需要 FFmpeg。

## 工具

| 工具 | 参数 | 结果 |
| --- | --- | --- |
| `appbox_start` | 浏览器可选 `mode`，支持 `headless`、`desktop` 和 `realtime`。原生桌面与 Android 支持 `desktop` 和 `realtime` | 返回含 `session_id` 的 JSON 对象 |
| `appbox_info` | `session_id` | 返回项目、浏览器模式、配置及控制和录像状态，省略启动目标 |
| `appbox_logs` | `session_id` | 返回项目启动进程日志末尾，日志文件上限为 16 MiB，单次读取末尾最多 16 KiB |
| `appbox_screenshot` | `session_id` | 返回 `image/png` 图像内容，数据为 base64 |
| `appbox_click` | `session_id`、`x`、`y` | 在指定视口坐标点击。坐标从左上角起算，使用非负整数 |
| `appbox_drag` | `session_id`、`x`、`y`、`to_x`、`to_y` | 从起点拖动到终点，坐标从左上角起算，使用非负整数 |
| `appbox_key` | `session_id`、`key` | 向聚焦页面或窗口发送受支持的键盘键 |
| `appbox_touch` | `session_id`、`x`、`y`、`phase` | 发送 touchStart、touchMove、touchEnd 或 touchCancel，坐标为 0 到 1 |
| `appbox_type` | `session_id`、`text` | 将文本插入当前聚焦元素 |
| `appbox_wait_text` | `session_id`、`text`、可选 `timeout_ms` | 最多等待 30 秒直到页面出现文字，并保存检查截图 |
| `appbox_events` | `session_id` | 返回近期事件的 JSON 数组 |
| `appbox_report` | `session_id` | 返回当前 JSON 验收报告 |
| `appbox_console` | `session_id` | 返回最近的浏览器 Console error/warn，单项最多 2000 字符 |
| `appbox_accessibility` | `session_id` | 返回最多 512 个节点、总大小不超过 256 KiB 的 Chrome 可访问性树，仅浏览器会话支持 |
| `appbox_record` | `session_id` | 开始记录视口画面 |
| `appbox_finish` | `session_id` | 结束并保存当前录像 |
| `appbox_snapshot` | `session_id` | 保存视口截图作为证据并返回含文件名的 `name` 字段 |
| `appbox_stop` | `session_id` | 停止会话并结束仍在进行的录像 |

原生桌面验收时查看截图，使用坐标点击和键盘输入，再查看新截图。网页文字检查、等待、Console 和无障碍树仅适用于浏览器会话。

Android 工具使用 MCP 进程环境中的 Android SDK 和 AVD。每次启动会复制 AVD 描述并使用独立的临时可写数据、ADB 服务和端口。模拟器启动需要本机 Android Emulator、Platform-Tools、对应的系统镜像和可用的硬件加速或软件渲染。`apk_path` 是运行 MCP 的主机上的 APK 路径。启动模拟器后，Agent 可安装 APK、启动包名对应的 Launcher Activity、截图、点按、拖动、输入文字和发送系统按键。点击和拖动使用屏幕像素坐标。每个 Android 项目会话由 MCP 所有的 AppBox Worker 启动和监控。MCP 异常退出后 Worker 会结束模拟器；启动过程中留下的未完成会话由 Android 启动看护进程或下次平台启动清理。

除截图外，工具将 JSON 结果放在 MCP 文本内容块中。无额外数据的成功操作返回 `{"ok":true}`。截图证据和录像保存在 `${XDG_STATE_HOME}/appbox/recordings/<session_id>/`。未设置 `XDG_STATE_HOME` 时使用 `~/.local/state/appbox/recordings/<session_id>/`。

## 按项目验收 Android

先用 [项目 CLI](projects.md) 保存 AVD、APK 和包名，再将 `APPBOX_MCP_PROJECT` 设为项目名并设置 `APPBOX_MCP_RUNTIME=android`。为模拟器冷启动、安装和应用启动预留时间，将 `tool_timeout_sec` 设为 300。

`appbox_start` 无需参数。它会冷启动隔离模拟器、安装保存的 APK、解析并启动 Launcher Activity。之后使用 `appbox_screenshot`、`appbox_click`、`appbox_drag`、`appbox_key`、`appbox_type`、`appbox_record`、`appbox_finish` 和 `appbox_stop`。录屏会持续到 `finish` 或 `stop`，返回的路径位于 MCP 主机上。已发布的 MP4 纳入 AppBox 录屏目录的保留和配额策略。

## 文本验收

`appbox_wait_text` 可以在同一流程中最多等待 30 秒直到文字出现，再保存截图和结果。

调用 `appbox_check`，参数为 session_id 和 text。检查当前页面正文是否包含指定文字，返回 found、时间与截图名，并追加到会话目录中的 JSON 报告。适用于能读取网页正文的检查。Canvas、自绘控件和复杂业务语义请结合截图另行判断。不要把敏感信息作为预期文本，报告会保留该字段。
