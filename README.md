# AppBox

AppBox 是一个在 Linux 上运行的应用验收工具。给它一个可信的网页地址或静态目录，就能启动独立浏览器，模拟点击和输入，检查页面文本，并保存截图、录像和报告。可以从命令行跑回归测试、在 Web 控制台手动体验，也可以让支持 MCP 的 Agent 操作会话。

默认使用本机无头浏览器，无需 Docker 或图形桌面。项目目前处于原型阶段，适合在可信环境试用。原生 Linux 应用和 Android 模拟器需要[额外配置](docs/zh/platform.md)。

[安装](#安装) · [第一次验收](#第一次验收) · [Web 控制台](#web-控制台) · [运行手册与 API](docs/zh/operations.md) · [项目和模板](docs/zh/projects.md) · [Agent MCP](docs/zh/mcp.md) · [团队](docs/zh/team.md) · [远程节点](docs/zh/remote.md)

## 安装

运行时依赖 Linux 的进程管理接口和 `/proc`。Windows 和 macOS 脚本把程序装在 Linux 环境内。浏览器、被测服务和 AppBox 建议放在同一个 Linux 环境中，宿主机浏览器可用于访问控制台。

### 下载预编译包

登录 GitHub，打开 [Package 工作流](https://github.com/omni-stream-ai/omni-appbox/actions/workflows/package.yml)，选择成功的运行记录，在页面底部的 Artifacts 下载并解压对应的 ZIP。每次推送到 `main`、推送 `v*` 标签或手动运行工作流都会打包。包内含可执行文件、SHA256SUMS、许可证、文档和示例。

| 宿主系统 | Intel / AMD 64 位 | ARM64 | 执行环境 |
| --- | --- | --- | --- |
| Linux | appbox-linux-x64 | appbox-linux-arm64 | 本机 Linux |
| macOS | appbox-macos-x64 | appbox-macos-arm64 | Lima 的 appbox 实例 |
| Windows | appbox-windows-x64 | appbox-windows-arm64 | WSL 2，默认 Debian |

预编译包不需要 Rust。Windows 和 macOS 包内是原生 CLI 启动器，内嵌同架构 Linux 运行时。先按下方第 1 步准备对应的 Linux 环境，跳过 Git 克隆。在 Linux 内安装浏览器（Debian 可执行 `sudo apt-get update && sudo apt-get install -y chromium`），再回到宿主机解压目录。Linux 运行时需要 glibc，建议使用 Debian 13 或 Ubuntu 24.04 及以上。

**Linux 和 macOS**

```sh
shasum -a 256 -c SHA256SUMS  # Linux 也可用 sha256sum -c SHA256SUMS
chmod +x ./appbox
if [ "$(uname -s)" = Darwin ]; then ./appbox --install-runtime; fi
./appbox doctor
./appbox serve
```

**Windows PowerShell**

```powershell
if ((Get-FileHash .\appbox.exe).Hash -ne (Get-Content .\SHA256SUMS).Split(' ')[0]) { throw 'SHA256 mismatch' }
.\appbox.exe --install-runtime
.\appbox.exe doctor
.\appbox.exe serve
```

Windows 可提前设置 `$env:APPBOX_WSL_DISTRO = 'Ubuntu'` 选择发行版。首次使用和更新 Windows / macOS 包时执行一次 `--install-runtime`，将内置程序安装到 Linux 的 `~/.local/lib/appbox/appbox`。后续通过宿主机启动器调用，目录、截图路径和 localhost 均按 Linux 环境解释，请使用 Linux 绝对路径。启动器未做平台代码签名或公证。

### 从源码安装

### 1. 获取源码，准备 Linux 环境

在宿主机安装 Git，用普通用户在个人目录下执行。macOS 请放在 Lima 默认共享的用户目录内，Windows 请使用 WSL 可访问的本地磁盘。

```sh
git clone https://github.com/omni-stream-ai/omni-appbox.git
cd omni-appbox
```

- **Linux** 直接进入下一步。
- **Windows** 在管理员 PowerShell 中运行 `wsl --install -d Debian`，按提示重启并完成 Linux 用户初始化。用 `wsl -l -v` 确认 Debian 使用 WSL 2，再从仓库目录运行 `wsl -d Debian`。
- **macOS** 使用 Homebrew 安装 Lima，创建名为 `appbox` 的 Debian 虚拟机并进入。已有该实例时直接运行 `limactl start appbox` 和 `limactl shell appbox`。

```sh
brew install lima
limactl start --name=appbox template:debian
limactl shell appbox
```

### 2. 在 Linux 内准备依赖

需要 Bash、C 链接工具、支持 Rust 2024 的稳定版 Rust 和 Cargo，以及 Linux 版 Chrome、Chromium 或 Firefox。以下以 Debian 为例，已有工具可跳过对应命令。

```sh
sudo apt-get update
sudo apt-get install -y build-essential ca-certificates curl chromium
# 缺少 Rust 时使用 rustup 安装，按提示选择默认稳定版
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
```

### 3. 在宿主机仓库目录运行安装脚本

Windows 和 macOS 先输入 `exit` 返回宿主机终端。脚本使用 `Cargo.lock` 从本地源码编译 release 版本，默认安装到 Linux 的 `~/.cargo/bin/appbox`，编译缓存放在 `~/.cache/appbox/target`。脚本不安装系统依赖，也不修改 shell 配置。

**Linux / macOS**

```sh
bash ./install.sh
# 仅 macOS 需要再进入虚拟机
# limactl shell appbox
```

**Windows PowerShell**

```powershell
.\install.ps1
wsl -d Debian
```

使用其他 WSL 2 发行版时，传入实际名称，例如 `.\install.ps1 -Distribution Ubuntu`，然后用 `wsl -d Ubuntu` 进入。如果 PowerShell 限制脚本执行，也可以直接在 WSL 的仓库目录执行 `bash ./install.sh`。

### 4. 检查安装

以下命令都在 **Linux 终端**执行。若自定义了 `CARGO_HOME`，请使用安装脚本打印的路径。

```sh
export PATH="$HOME/.cargo/bin:$PATH"
appbox --help
appbox doctor
```

看到 `"ok":true` 表示无头浏览器启动与清理通过。找不到浏览器时，设置 `export APPBOX_CHROME=/absolute/path/to/chromium`，或用 `export APPBOX_BROWSER=firefox` 选择 Firefox，必要时再设置 `APPBOX_FIREFOX` 指向可执行文件。桌面和录屏检查默认跳过，按需安装 Xvfb、xauth 和带 libx264 的 FFmpeg，再执行 `appbox doctor --experience --recording`。

更新时在宿主机仓库执行 `git pull --ff-only` 后重新运行安装脚本。卸载时在 Linux 中运行 `cargo uninstall appbox`，项目数据会保留。

## 第一次验收

在 Linux 中进入源码根目录，确认能看到 `examples/counter/index.html`。以下 Bash 示例启动临时会话，点击按钮，等待计数变为 1，输入文字，并把截图保存到 Linux 用户目录。即使某一步失败，退出子 Shell 时也会尝试停止会话。

```bash
(
  set -e
  id=$(appbox start demo "$PWD/examples/counter")
  trap 'appbox stop "$id"' EXIT
  appbox click "$id" 100 80
  appbox wait "$id" 'Clicks: 1' 10000
  appbox click "$id" 100 180
  appbox type "$id" hello
  appbox screenshot "$id" "$HOME/appbox-demo.png"
  appbox report "$id"
)
```

检查等待结果中的 `"found":true` 和截图里的 `Clicks: 1`、`hello`。坐标相对初始标签页的网页视口。测试已有服务时，可将目录换成 Linux 内可访问的 URL，例如 `http://127.0.0.1:3000`。停止会话不会停止外部服务。

## Web 控制台

```sh
appbox serve
```

保持终端打开，在浏览器访问 http://127.0.0.1:8790，使用终端显示的令牌登录。填写项目名和 Linux 内的绝对目录或 URL，选择运行方式并启动。若宿主机无法连接，先检查 WSL 或 Lima 的 localhost 端口转发。请保管好所有者令牌，跨设备访问见[安全说明](docs/zh/security.md)。

**只运行可信项目**。静态目录会临时通过 Linux 回环地址提供 HTTP 服务，本机其他进程也能访问。请选择专门的构建输出目录，避免暴露源码、密钥和配置。命令行参数中不要包含凭证。

## CLI 与实时会话

`appbox start` 默认启动无头浏览器。要重复运行同一项目或切换模式，可以先保存配置。在仓库根目录执行以下命令。

```sh
appbox project save demo "$PWD/examples/counter"
id=$(appbox project start demo --mode realtime)
appbox list
appbox accessibility "$id"
appbox stop "$id"
```

浏览器支持 `headless`、`desktop`、`realtime`。已配置的原生应用可用 `appbox project start-native NAME --mode realtime`。Android 使用 `appbox project start-android NAME`，指定实时模式需通过 REST 或 MCP 传入 `mode: "realtime"`。

实时会话保留截图、输入和录制接口。需要持续读取画面时，通过 [REST API](docs/zh/operations.md) 访问 `GET /api/SESSION_ID/realtime`，返回 multipart PNG 流，连续相同的帧会跳过。

## 按需启动桌面

只有需要单独体验时才运行 takeover，需要 Xvfb 和 xauth。在仓库根目录执行以下命令。

```sh
id=$(appbox start demo "$PWD/examples/counter")
desk=$(appbox takeover "$id")
appbox list
appbox screenshot "$desk" desktop.png
appbox stop "$desk"
appbox stop "$id"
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
id=$(appbox docker start demo "$PWD/examples/counter")
appbox docker list
appbox stop "$id"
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
