# 实施路线与门槛

阶段代码已落地并完成下表标明的验证。未通过的目标保留为具体待办，文档状态不表示全面生产就绪。

## P0 · 隔离运行与清理 · 本机模式已完成定向验证，Docker 部分受限

- 可信 Web 测试优先使用现有服务 URL，启动本机已安装的 Chrome 或 Chromium，以无头模式和专用 Profile 运行。默认不启用 Docker、Xvfb 或录制。
- 按需接管时在独立 Xvfb 显示中启动新的有头会话，以干净的 Profile 打开同一起始目标，不迁移原会话状态。
- Docker 静态目录模式显式启用，验证会话启动、停止和销毁。
- 验证[专用 Profile](profiles.md) 的隔离和清理。
- 项目运行配置、资源限制、心跳和清理对账。
- 清理预览、过期会话回收、缓存 LRU、磁盘水位保护和占用报表。

**进入下一阶段的条件：** [隔离与清理验收](testing.md)通过，连续多项目调试后无孤儿进程、容器或未归属卷，空间预算可以查询。

## P1 · 远程体验和证据 · 单机 Viewer 已实现，公网媒体待验证

- 浏览器 Viewer，实时观看和远程输入。
- 控制权仲裁、接管、交还、断线重连。
- Worker 录屏、分段 Artifact、截图和日志时间线。
- 移动端触控、键盘和视口适配。

**进入下一阶段的条件：** [远程操作和证据验收](testing.md)通过，网络中断或磁盘写满时状态清晰且可恢复。

## P2 · Agent 集成和产品化 · 基础路径已实现并联调，原生桌面刚接入

- REST API、事件流、CLI、MCP 工具和独立控制台。
- Omni Code Bridge 集成与嵌入 Viewer。
- 项目配置识别、环境模板、健康检查、原生 Linux 桌面和并发队列。
- 个人与模板 Profile 管理、浏览器选择性导入导出和兼容性提示。
- 配额管理、身份角色、分享授权和审计界面。

**进入下一阶段的条件：** 独立部署和 Omni Code 接入都能完成一轮验收，报告与 AppBox 实际运行事实一致。

## P3 · 本机 Linux 原生桌面、Android 与 KVM 已实现，现场及整机验证待做

原生 Linux GUI 应用可保存为可信项目 argv，并在专用 Xvfb、HOME 和 XDG 目录中运行。截图、控制权、录屏和独立体验复用 AppBox 会话。Omni Code 自动验收已接入原生 Linux 和 Android 目标。Android Emulator、KVM/QEMU 虚拟机、GPU 选项、SSH 管理和团队令牌已有 CLI。Android 可经 CLI 和 MCP 按项目安装、启动 APK，执行截图、点按、录屏和停止。独立 Viewer 提供 Android 会话启动、远程观看和控制。受管验收会话只读，用户可另开独立交互会话。Android 项目配置可通过 CLI、AppBox 独立控制台或 Omni Code 项目页面保存，页面提供 AVD 选择、APK 主机路径和包名填写。QEMU 已验证 KVM 启动、回环 VNC 握手、GPU 参数和退出清理，测试磁盘为空镜像，尚未验证完整操作系统安装和桌面应用验收。公网 SSH Worker 未连接实机。Windows、macOS Worker、团队共享副本未实现。

## 架构决策待验证

| 决策 | 初始建议 | 验证方式 |
| --- | --- | --- |
| Worker Runtime | 本机浏览器为默认，静态目录可选 Docker | 对比启动时间、清理完整性与资源成本 |
| 远程视频 | 同源 HTTP 轮询 PNG，网页后台暂停轮询 | Viewer 工作流已实测。WebRTC、TURN、音频和公网吞吐留待后续 |
| 桌面输入 | 会话内显示适配器 | 验证焦点、输入法、拖动和宿主机零影响 |
| 元数据存储 | 单机 SQLite，分布式时 PostgreSQL | 目前仅本机 CLI 与 JSON 文件，无集中式多用户数据库 |
| Artifact 存储 | Worker 本地分段写入，Server 管理索引 | 验证磁盘满、断电、清理和后端扩展 |
| 水位阈值 | 70% / 85% / 95% 初始建议 | 在小磁盘及高录像负载下测告警和恢复效果 |


## 本轮验证记录

- 2026-12-21 Firefox WebDriver BiDi 后端已接入。真实 Firefox 160 已通过启动、截图、点击、文字输入、等待文本、桌面会话、下载交换区和停止清理回归。Firefox 的 Profile 解包扩展当前返回兼容提示并跳过加载。

- 2026-12-18 Profile 扩展与项目文件交换：时区、字体/字号、解包扩展导入，浏览器下载定向到项目交换区，交换区 CLI 和 owner API，项目级 12 GiB 配额与项目范围清理。Rust 52 项单测、严格 Clippy、`tests/api.py` 和真实 Chrome 下载测试通过。品牌版 Chrome 158 忽略命令行解包扩展，已改为返回会话警告；Chromium 和 Chrome for Testing 可通过 `APPBOX_CHROME` 指定。控制台项目文件面板经 `tests/console_exchange.cjs` 在无头 Chrome 中完成上传、刷新、下载、删除和清空回归。

- 2026-12-18 最终回归通过：Rust 47 项单元测试、`cargo fmt --check` 和严格 Clippy；`tests/api.py` 覆盖 Viewer、授权、控制权和证据保留；`tests/remote_viewer.cjs` 在 Chrome 中验证 HTTPS 移动端 Viewer、证据保留和独立控制台的 Android 配置；`tests/smoke.sh`、`tests/mcp.py`、`tests/mcp_crash.py`、`tests/project_runner.py`、`tests/profile_import.py`、`tests/profile_cache.py`、`tests/recording_failure.py`、`tests/crash_recording.py`、`tests/native_desktop.py`、`tests/disk_full.py` 和 `tests/stress.py` 全部通过，压测 30 轮后状态目录净增 4 KiB；Bridge AppBox 测试 9 项通过、3 项忽略（含需要现场环境的真实浏览器用例），Omni Code 页面与 BridgeClient 共 78 项 Flutter 测试通过。已停止且证据仍保留的会话重复 `stop` 返回 200，证据清理后仍返回错误。

- 2026-12-18 真实 Xvfb 中运行 xterm 原生 Linux 应用。AppBox MCP 和 REST API 均完成截图、点击、键盘输入、录屏、停止和回收。独立远程体验使用新 HOME 与另一 Xvfb。受控桌面操作后，独立模拟宿主桌面的窗口焦点和鼠标坐标保持不变。Omni Code 原生目标的真实生产路由测试已实现，执行结果记录在验收文档。

- 2026-12-17 顺序回归通过：Rust 39 项单元测试、Clippy 严格检查、格式检查、`tests/smoke.sh`、`tests/mcp.py`、`tests/api.py`、`tests/recording_failure.py`、`tests/crash_recording.py`、`tests/project_runner.py`、`tests/profile_import.py` 和 `tests/stress.py`。正常 API 录屏测试显式使用系统 FFmpeg 路径。
- 录屏失败恢复通过单元及端到端模拟：编码器在启动时或录制中退出时，错误都会进入会话状态和结束报告，会话仍正常关闭。录制中退出会保留已封存片段并删除未完成片段。此用例不等同于真实文件系统写满注入。
- 真实文件系统写满注入通过：在隔离 mount namespace 创建独立 64 MiB 录像 tmpfs，填满至 ENOSPC。完整 MP4 分段通过 ffprobe，结束报告使用会话预先分配的 512 KiB 元数据空间写入，清理预览、健康查询和会话关闭均可继续。独立录像挂载现计入使用量、过期回收和空间预检。
- 本机 Chrome 验证无头操作、独立 Xvfb 会话、Profile 持久化和清理。
- 30 次并发浏览器运行分三轮完成。两路会话上限生效。会话目录清空后运行态新增约 4 KiB。人工把 30 个报告移至过期后清理释放约 360 KiB，保留少量目录元数据。
- Viewer API 测试通过角色限制、会话分享、控制权、撤销、SSE、截图和可回放 MP4。
- Viewer API 增加原生 touchStart、touchMove、touchEnd 和 touchCancel 输入，API 回归覆盖 Controller 控制权下的触控序列。
- Agent 可通过 CLI、MCP 和 Web API 读取受大小限制的 Chrome 可访问性树，用于识别表单、按钮和状态文本。
- Agent 可读取浏览器 Console error/warn 缓存，项目 Runner 真实页面已验证 Console 错误能通过 API 读取。
- Agent 可通过 `appbox_wait_text` 等待异步页面状态出现，最长 30 秒，并自动生成检查截图和报告记录。
- API 回归已通过真实浏览器调用 `POST /api/{session_id}/wait`，验证等待结果、截图和报告链路。
- Profile 增加 Chrome/Chromium `Bookmarks` 文件的一次性只读导入，按 URL 去重且不读取 Cookie、密码、历史记录或站点存储。
- Android Pixel_8_API_35 模拟器启动、截图、点按与回收通过。KVM/QEMU 空白盘 Viewer 握手、GPU 模式启动与回收通过。
- Android MCP 项目测试覆盖 APK 安装启动、前台 Activity 检查、截图、点按、拖动、文字与按键输入、MP4 解码和会话关闭回收。Pixel 8 API 35 上的 Viewer API 测试也通过项目发现、交互会话启动、截图读取、申请/释放控制权、远程点击和关闭回收。Omni Code 验收目标选择器已加入 Android 项目，录屏选项会随验收请求提交。
- Omni Code Bridge 的四项 AppBox 测试（含真实 Chrome 集成）和项目运行页面 10 项 Flutter 测试通过。
- 本轮再次运行 Omni Code Bridge AppBox 契约测试，3 项离线测试和 1 项真实 Chrome/Xvfb 集成测试均通过。测试结束后没有残留 AppBox 会话、受管 Docker 资源或 Worker 进程。
- Omni Code 项目运行页可选择「使用已保存配置」。Bridge 的真实集成测试通过 `target: "configured"` 启动已配置的本机 HTTP 服务，在 Chrome 中检查正文，按需创建 Xvfb 体验桌面，并验证停止后服务端口关闭。静态 `dist` 与 `build/web` 仍可选择。
- 已保存项目可以配置不经过 Shell 的本机启动 argv。CLI、Web API 和 MCP 在省略目标时均能读取项目配置，等待 localhost 服务就绪，提供受限项目日志，并在停止会话或 Worker 被杀死后回收开发服务。`tests/project_runner.py` 已覆盖这些路径。
- 启动前检查回环端口未被占用，避免误认外部服务为刚启动的项目。若项目服务运行期间自行退出，浏览器会话自动关闭，结束报告记录退出状态。
- Worker 和浏览器子进程都设置 Linux 父进程死亡信号。项目 Runner 集成测试验证 Worker 被强制结束后项目服务和 Chrome 一并退出。
- AppBox 服务启动时会执行一次孤儿会话清理。即使会话 lease 仍然很新，只要 IPC 端点已无监听器，就会被识别为失联会话并回收，重启清理路径已有单测和项目 Runner 验证。
- 录屏恢复增加了 FFmpeg 父进程死亡信号和启动清理。未完成 `.part` 分段会在失联会话恢复时删除，已发布 MP4 与报告保留，新增 38 项 Rust 单测覆盖这一规则。
- `tests/crash_recording.py` 已完成真实端到端验证：录制中强制杀死 Worker，重启 AppBox 后已发布 MP4 保留、未完成 `.part` 删除，健康查询和清理入口继续可用。
- 自动启动清理改为静默执行，服务地址首行输出保持稳定，CLI、API 和 Bridge 启动器无需解析清理摘要。
- 本轮结束时 AppBox 状态目录为 4 KiB、活动会话为 0，清理预览没有待回收项。没有发现 AppBox、QEMU 或 Android Emulator 残留进程。
- 连续调试子集已完成：在 16 vCPU 和 Google Chrome 158.0.8127.36 上运行 10 个静态 Web 项目、每个 3 轮，共 30 次运行。两路并发上限生效，过期清理后净增约 4 KiB。Linux 桌面、数据库项目、真实录像负载和公网网络仍未纳入这次子集。
- Web 公网 TURN、多节点现场部署和完整客户机镜像仍待专门环境验证。Docker 镜像已经安装并验证 `chrome-sandbox`。当前主机的默认 Docker seccomp 会拒绝 Chromium 创建命名空间，设置 `APPBOX_DOCKER_SECCOMP=unconfined` 后显式 Docker 会话可以启动并清理。AppBox 也支持通过 `APPBOX_DOCKER_SECCOMP_PROFILE` 传入审查后的绝对路径 JSON，放宽策略不会默认启用。现有浏览器运行时以本机 Chrome/Chromium 为默认路径。
