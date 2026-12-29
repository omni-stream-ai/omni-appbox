# 项目与 Profile

项目配置保存在 AppBox 状态目录的 `projects/` 下。模板保存在 `project-templates/` 下。配置包含项目标识、目标、可选 Profile 和可选的本机启动命令。目标可以是绝对静态目录路径或不含凭据的 HTTP(S) URL。

```sh
appbox project detect /absolute/path/to/site
appbox project save demo /absolute/path/to/site
appbox project save review https://example.test --profile qa
appbox project save starter /absolute/path/to/site --template
appbox project save orders http://127.0.0.1:4173/ --run-dir /absolute/path/to/orders --run-json '["npm","run","dev","--","--host","127.0.0.1","--port","4173"]'
appbox project save-native gimp-review --run-dir /absolute/path/to/project --run-json '["gimp"]'
appbox project start-native gimp-review --viewport pc
appbox project save-android android-review --avd Pixel_API_35 --apk /absolute/path/to/app.apk --package com.example.app
appbox project start-android android-review
appbox project list
appbox project list --templates
appbox project start demo
appbox project start review --mode desktop
appbox project start starter --template --profile qa
appbox logs LOCAL_SESSION_ID
```

`detect` 输出建议的项目标识、目标类型和常见项目文件标记。它不会保存配置。`save` 写入配置或模板，`start` 按名称读取配置并启动本机浏览器会话。提供 `--run-dir` 和 `--run-json` 后，Worker 直接按 argv 启动项目服务，不经过 Shell，用 HEAD 请求等待回环 URL 返回成功响应后再打开浏览器。停止会话时一并结束该命令的进程组。启动输出写入会话日志，最多占用 16 MiB；`appbox logs` 和 `appbox_logs` MCP 工具返回日志末尾最多 16 KiB。

Omni Code Bridge 的 AppBox 入口可以使用 `target: "configured"`，此时按相同项目标识读取这里保存的目标、Profile 和启动命令。这样 Bridge 不需要复制项目启动参数，仍由 AppBox Worker 负责就绪检查、浏览器启动和停止清理。

原生 Linux 桌面应用使用独立配置，可与同名网页配置并存。通过 `save-native` 保存明确指定的绝对工作目录和 JSON argv 数组。可执行文件及参数必须由项目配置者显式提供，服务 API 只接受已保存的项目名称，不接受调用方传入的命令。使用 `start-native` 启动会话，或通过 API 的 `runtime: "native"` 启动同名配置。每次启动都会使用专用 Xvfb、窗口管理器和独立 HOME/XDG 数据目录。应用进程按当前 AppBox 服务用户权限运行。截图、键盘和鼠标输入、可选 MP4 录制以及停止清理使用同一套会话管理。`start-native` 和 API 都可以传 `mode: "realtime"`。验收期间需要用户体验桌面时，应单独启动一个新会话。

启动命令由用户显式保存，运行时以当前用户权限执行。当前本机 Runner 不限制项目进程的 CPU、内存或工作目录之外的写入，只配置可信项目。配置的目标必须是 localhost 或回环 IP 上的 HTTP URL。Agent 通过 MCP 配置项目名并省略 `APPBOX_MCP_TARGET` 时，使用已保存项目配置；Web API 启动请求省略 `target` 时也采用同一规则。

Android 应用配置保存在 `projects/android/`。使用 `save-android` 保存 AVD 名称、APK 的绝对路径和应用包名。`start-android` 创建独立的模拟器会话，等待 Android 启动后安装 APK 并打开应用，随后输出会话 ID。通过 AppBox REST 或 MCP 启动 Android 体验会话时可以传 `mode: "realtime"`，使用同一套截图、输入、录制和持续画面流。可用 `appbox platform android screenshot SESSION_ID OUTPUT` 截图，用 `appbox platform android tap SESSION_ID X Y` 点击，验收结束后用 `appbox platform android stop SESSION_ID` 停止会话。

项目 Profile 位于 `profiles/<项目>/<名称>/`。创建时可以使用已保存的 Profile 模板作为初始设置。模板保存语言、主题、时区、字体/字号、书签和扩展引用。

```sh
appbox profile create personal demo qa
appbox profile create template zh-work
appbox profile create personal demo qa --template zh-work
appbox profile export personal demo qa ./qa-profile.json
appbox profile import personal demo qa ./qa-profile.json
appbox profile import-bookmarks personal demo qa "$HOME/.config/google-chrome/Default/Bookmarks"
appbox profile import-preferences personal demo qa "$HOME/.config/google-chrome/Default/Preferences"
appbox profile import-extension personal demo qa /absolute/path/to/unpacked-extension
appbox profile export template zh-work ./zh-work.json
appbox profile import template zh-work ./zh-work.json
appbox project start demo --profile-template zh-work
```

`--profile-template` 将模板中的语言、主题、时区、字体、书签和扩展应用到本次会话的临时 Profile。即使项目配置了持久 Profile，本次会话也使用独立副本。停止后清理临时副本。可将 AppBox 个人 Profile 导出为 JSON，再导入 Profile 模板，以复用此前导入的浏览器设置。

Profile JSON 只接受 `language`、`theme`、`bookmarks`、`timezone`、`fonts`、`font_sizes` 和 `extensions`。导出文件只记录扩展引用，不包含扩展文件；跨 Profile 导入前需先在目标 Profile 导入相同扩展。主题可选 `system`、`light` 或 `dark`。时区使用 IANA 名称，例如 `Asia/Tokyo`。字体键可选 `standard`、`serif`、`sansserif`、`fixed`、`math`、`fantasy`、`cursive`。字号键可选 `default_font_size`、`default_fixed_font_size`、`minimum_font_size`，范围 8–72。扩展项只含 `name` 和 `extensions/` 下的相对 `directory`。书签地址必须使用 HTTP(S)，不能带用户名或密码。未知字段会导致导入失败，因此凭据、Cookie、历史记录和站点存储不会进入导出文件。

`import-bookmarks` 只读 Chrome/Chromium 的 `Bookmarks` JSON 文件，递归导入 HTTP(S) 书签并按 URL 去重。它不会读取 Cookie、密码、历史记录、扩展或站点存储。导入前应关闭正在修改该文件的浏览器，导入结果仍需通过 Profile 锁写入 AppBox 的项目 Profile。

```json
{
  "language": "zh-CN",
  "theme": "system",
  "bookmarks": [
    { "name": "Example", "url": "https://example.test/" }
  ]
}
```

启动会话时，Worker 在持有 Profile 锁后读取 `profile.json`，将语言、主题、字体和字号写入 `browser/Default` 下的 Chrome `Preferences`，将时区传给浏览器进程，并加载扩展目录。Chrome 自己的密码、Cookie、历史记录和站点数据仍由其 Profile 管理，不会由 JSON 导入或导出。

## Android 项目配置

项目页面可以保存 Android 验收配置，包括本机 AVD、APK 主机绝对路径和 Android 包名。配置保存在 AppBox 的项目配置目录中。首次打开配置时，服务会同时返回当前用户可见的 AVD 名称，尚未配置的项目返回 `configured: false` 和空 `config`，因此无需先通过命令行创建配置。

配置仅由有 owner 权限的 AppBox API 读取和写入。启动验收仍会按 AppBox Android 运行时能力检查模拟器、APK 和包名。

Omni Code 项目的 AppBox 页面和 AppBox 独立控制台均提供 Android 项目配置入口。`GET /api/projects/{project}/android` 返回 `configured`、`config` 和 `avds`。`PUT` 接受 `avd`、`apk`、`package` 三个字段。Bridge 在 `/v2/projects/{project_id}/appbox/android` 提供对应接口。

读取配置和枚举 AVD 只读取配置文件。保存配置会校验 APK 路径并原子写入项目配置文件。APK 被删除后仍可打开表单修正路径。缺少 AVD 时表单提示用户，保存按钮保持禁用。打开或保存表单无需启动模拟器，也不创建会话、磁盘副本或录屏。
