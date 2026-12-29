# AppBox

Linux 本机应用验收原型。可信 Web 项目默认复用已安装的 Chrome 或 Chromium 程序，独立启动无头实例。已有服务直接访问 URL。静态目录由同一 Worker 在 127.0.0.1 临时提供服务。默认无需 Docker、虚拟显示或录制。

## Web 控制台

```sh
cargo build
target/debug/appbox serve
```

打开 http://127.0.0.1:8790，使用终端显示的令牌登录。录屏需 FFmpeg，按需桌面需 Xvfb 和 xauth。

浏览器、原生桌面和 Android 会话都支持 `realtime` 模式。REST/MCP 启动时传 `mode: "realtime"`，或在控制台选择对应模式。实时会话保留现有截图、输入和录制接口，并额外提供持续 multipart 画面流。画面流会跳过连续相同的帧。

[运行手册与 API](docs/zh/operations.md) · [项目和模板](docs/zh/projects.md) · [Agent MCP](docs/zh/mcp.md) · [Android 与虚拟机](docs/zh/platform.md) · [团队](docs/zh/team.md) · [远程节点](docs/zh/remote.md)

## 本机试用

需要 Rust 工具链及 PATH 中的 google-chrome、google-chrome-stable、chromium、chromium-browser 或 firefox。默认使用 Chrome/Chromium，可通过 APPBOX_BROWSER=firefox 选择 Firefox，也可用 APPBOX_FIREFOX=/absolute/path/to/firefox 指定可执行文件。Firefox 使用 WebDriver BiDi，Chrome 保留自身沙箱。仅使用可信站点或专门的静态输出目录，运行期间本机其他进程也可能访问该目录的 HTTP 服务。命令行参数不要包含密码或访问凭证。

```sh
cargo build
appbox="$PWD/target/debug/appbox"
id=$("$appbox" start demo "$PWD/examples/counter")
"$appbox" list
"$appbox" click "$id" 100 80
"$appbox" click "$id" 100 180
"$appbox" type "$id" hello
"$appbox" wait "$id" "Clicks: 0" 10000
"$appbox" report "$id"
"$appbox" accessibility "$id"
"$appbox" screenshot "$id" after.png
"$appbox" wait "$id" "Clicks: 0" 10000
"$appbox" accessibility "$id"
"$appbox" stop "$id"
```

已有服务可将目录替换成 http://127.0.0.1:3000 等地址。停止浏览器不会停止外部服务。截图、点击和输入使用初始标签页，通过私有管道发送，坐标相对网页视口。

## 按需启动桌面

只有需要单独体验时才运行 takeover，需要 Xvfb 和 xauth。在原会话结束前执行以下命令。

```sh
desk=$("$appbox" takeover "$id")
"$appbox" list
"$appbox" screenshot "$desk" desktop.png
"$appbox" stop "$desk"
```

新桌面以全新临时 Profile 打开相同起始地址或目录，原任务继续运行。表单、登录和页面位置不复制，外部服务的数据仍可能共享。list 显示独立的显示器编号。可在 Web 控制台申请控制权。

## 存储和退出

本机会话空闲 15 分钟后退出，list 不续期。默认退出移除临时目录。start 末尾加 Profile 名称可在同一项目内复用浏览器数据，限单个写入实例。静态目录固定复用首次分配的端口，占用时启动失败。状态位于 XDG_STATE_HOME/appbox，默认 ~/.local/state/appbox。只为同一可信站点复用同一项目和 Profile。本机配额与崩溃清理见运行手册。

项目 Profile 可导入语言、主题、时区、字体和解包扩展。品牌版 Google Chrome 137 及以后会忽略命令行加载的解包扩展，需要时用 APPBOX_CHROME 指向 Chromium 或 Chrome for Testing。Firefox 支持验收会话、输入、截图、录屏和下载，当前会对 Profile 解包扩展返回兼容提示并跳过加载。

Firefox 会话默认使用隔离 Profile。需要复用用户登录状态时，可先用 appbox profile import-firefox personal PROJECT NAME DIR 导入一份受管副本，再用 APPBOX_BROWSER=firefox appbox project start PROJECT --profile NAME 启动。一次性直接共享原 Profile 时，使用 --firefox-profile /absolute/path 或 API 的 firefox_profile 字段。Profile 空闲时直接使用，Firefox 正在运行时自动创建快照，不要求关闭用户浏览器，快照在会话结束时清理。

浏览器下载和 Agent 上传共用 `<状态目录>/exchange/<项目>/`，单文件 512 MiB、单项目 2 GiB、全局 4 GiB，默认保留 24 小时。每个项目的 Profile、会话、录像和交换文件合计限制 12 GiB。用 `appbox exchange list|put|get|clear PROJECT` 管理，或使用 Web 控制台的「项目文件」面板。

## 可选 Docker 模式

```sh
docker build -t appbox-browser:dev docker
id=$("$appbox" docker start demo "$PWD/examples/counter")
"$appbox" docker list
"$appbox" stop "$id"
```

Docker 只接受静态目录，使用只读挂载和禁用外网的容器。具名 Profile 保存在独立 Docker 卷中。镜像包含 root-owned、4755 权限的 `chrome-sandbox`。Chromium 仍需要 Docker 运行时允许它创建自己的命名空间。宿主机默认 seccomp 可能拒绝命名空间操作，因此这类环境会报 `Failed to move to new namespace` 并在启动阶段失败。不要把 `--no-sandbox` 作为常规修复。

在允许 Chromium 沙箱的 Docker 主机上，可先用下面的命令验证镜像。`seccomp=unconfined` 只用于确认宿主机策略是否是阻断原因，实际部署应改用经过审查的最小 seccomp 配置。

```sh
docker run --rm --user 1000:1000 \
  --security-opt no-new-privileges=false \
  --security-opt seccomp=unconfined \
  --entrypoint chromium appbox-browser:dev \
  --headless --no-first-run --no-default-browser-check --dump-dom about:blank
```

如果启动失败日志包含 `Failed to move to new namespace` 或 `No usable sandbox`，AppBox 会直接提示检查 Docker seccomp、user namespaces 和 `chrome-sandbox`，并清理失败容器。

在当前宿主机上，如确认这是 Docker 默认 seccomp 造成的阻断，可显式设置 `APPBOX_DOCKER_SECCOMP=unconfined` 后重试 `appbox docker start`。这只影响显式 Docker 会话，并会打印警告。生产环境应替换为经过审查的最小 seccomp 配置。

生产环境可以把审查后的 seccomp JSON 通过绝对路径交给 Docker：

```sh
APPBOX_DOCKER_SECCOMP_PROFILE=/etc/appbox/chromium-seccomp.json \
  appbox docker start demo "$PWD/examples/counter"
```

该变量必须指向普通文件，不能和 `APPBOX_DOCKER_SECCOMP=unconfined` 同时设置。

旧版 `APPBOX_TRUSTED_STATIC=1` 会禁用容器浏览器沙箱，仅限可信离线示例。本机模式忽略该变量。

## 验证与文档

运行 `appbox doctor` 实际检查无头浏览器启动与清理。使用 `appbox doctor --experience --recording` 一并检查独立桌面和录屏。

cargo test 运行单元测试。cargo build 后运行 bash tests/smoke.sh，需 ImageMagick 7、Xvfb、xauth 和本机浏览器。脚本验证两种会话、单写互斥、状态恢复和停止清理。

运行 `node tests/remote_viewer.cjs` 可用移动端触控仿真验证 HTTPS Viewer。需要 Node.js 22 或更高版本、Playwright、Chrome、OpenSSL、Xvfb 和 xauth。Playwright 安装在其他目录时，通过 `APPBOX_PLAYWRIGHT` 指定模块路径。代理和 AppBox 均监听回环地址。

设置 `APPBOX_BROWSER=firefox` 后运行 `python3 tests/firefox.py`，可验证 Firefox 的 WebDriver BiDi 启动、截图、点击、文字输入、等待文本和清理。Firefox 也可通过 `APPBOX_FIREFOX` 指定可执行文件。

运行 `node tests/console_exchange.cjs` 用无头 Chrome 登录控制台，实际操作「项目文件」面板的上传、刷新、下载、删除和清空。依赖与上一条相同。

设置 FFmpeg 路径后运行 `APPBOX_FFMPEG=/absolute/path/to/ffmpeg python3 tests/mcp_crash.py`，验证 MCP 进程被强制终止时 Worker 会封存录像并清理会话。

[产品总览](docs/zh/README.md) · [中文目录](docs/zh/index.md) · [应用 Profile](docs/zh/profiles.md) · [资源清理](docs/zh/lifecycle.md) · [验收场景](docs/zh/testing.md) · [路线图](docs/zh/roadmap.md)

## 许可

本项目采用 GNU GPL 第 3 版，仅此版本。详见 [LICENSE](LICENSE)。
