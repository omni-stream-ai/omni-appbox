# AppBox 运行手册

## 部署前检查

在运行 AppBox 的主机上，以将要运行服务的系统用户执行 `appbox doctor`。它用临时项目和独立 Profile 实际启动本机浏览器，并检查会话能否回收。需要远程体验和录屏时执行 `appbox doctor --experience --recording`。命令输出 JSON，所请求的检查有失败时退出码为 1。

对接 Omni Code 时，在 Bridge 中选择一个带 `dist` 或 `build/web` 的可信测试项目，启动一轮 AppBox 验收。确认验收能打开页面并在停止后下载报告，以验证两端访问同一绝对路径。再从目标设备打开体验链接和已停止会话的证据链接，检验公开域名、代理和设备浏览器。

## 启动控制台

在 Linux 上运行 `cargo build` 后执行 `target/debug/appbox serve`。默认地址为 http://127.0.0.1:8790。服务启动前会静默回收孤儿会话和未完成录像分段。未配置所有者令牌时，服务在本机终端打印本次登录令牌，重启后需重新登录。持续运行或对接 Bridge 时，通过环境变量 APPBOX_OWNER_TOKEN 提供至少 24 字符的随机令牌。

控制台使用浏览器 URL 片段接收短期分享链接。访问后清除片段，把凭证留在当前标签页的会话存储中。跨设备访问可将独立 HTTPS 域名反向代理到本机服务的根路径，页面和 /api 使用同一个源。服务直接监听其他地址时提供明文 HTTP。所有者可以启动浏览器、读取受管产物、分享和停止会话。邀请他人体验时使用限时分享或[团队角色](team.md)。查看分享链接中的单会话画面时，也可以回看该会话的截图与录像。

HTTPS 反向代理终止 TLS 后，将根路径和 `/api/` 原样转发到回环地址上的 AppBox。保留 `Authorization`、`X-AppBox-Client` 和 `If-None-Match` 请求头，以及响应中的 `ETag` 和 `Cache-Control`。访问日志不记录 `Authorization`。对接 Omni Code 时，将可从用户设备访问的 HTTPS 域名配置为 `OMNI_CODE_APPBOX_PUBLIC_URL`。

1. 输入由字母或数字开头的项目 ID 和服务地址或静态目录。已运行服务直接打开，静态目录由本机临时提供。也可以留空目标，使用项目配置里保存的本机启动命令和回环地址。需要等待资源时勾选加入启动队列。队列保留在当前服务进程中，最多保留 64 条。
2. 选择会话观看页面。需要操作时选择「开启交互桌面」，再申请控制权。新会话使用干净的 Profile，原任务继续。桌面与原任务各占一个本机槽位。
   只想手动体验时，可在创建会话的「运行方式」中直接选择「浏览器体验桌面」，只占一个槽位。未指定 Profile 时使用临时 Profile。
3. 桌面可点按、拖拽、滚动或通过输入栏提交中文。页面坐标按视口换算。支持点击和滚动网页内容，浏览器地址栏和系统弹窗处于捕获范围外。
4. 通过「分享」生成一小时内有效的查看或控制链接，控制链接仅限交互桌面。同一时刻一个控制者，持续查看时自动续期。控制者断线约 30 秒后释放控制权。可在分享窗口撤销该会话的所有分享。
5. 按需截图或录制。录像需要 PATH 上的 FFmpeg 和 libx264，也可指定 APPBOX_FFMPEG 绝对路径。采集网页画面，目标 5 fps，无音频，约每 10 秒生成一个 MP4 片段。控制台可预览截图、回放和下载。当前 Viewer 通过 HTTP 轮询 PNG 帧，后台标签页暂停取帧。
6. 使用完毕点「停止」。由项目配置启动的开发服务随会话一起停止，外部 URL 或未配置启动命令的服务由原调用方管理。CLI 进程、MCP 和控制台在同一系统用户及状态目录下共用会话。

所有者可在「产物」中点击「按项目查看验收历史」。输入项目 ID 后可找回已停止会话的截图、录屏和 JSON 报告。记录随证据保留策略清理。

在验收历史中选中一条记录，即可生成该会话的只读证据链接。收件人打开链接后可以预览截图、回放录像和下载报告，会话停止后也能使用。链接有效期为一小时，证据清理或控制台服务重启会让链接提前失效。所有者可从该记录撤销该会话的所有分享。实时查看和控制链接在会话停止时失效。

## 资源策略

本机浏览器默认同时最多 2 个，启动按每个 512 MiB 预留校验，要求状态盘另留 1 GiB，状态目录预算 30 GiB。独立录像盘另留总量 10% 空间，最低 1 MiB，最高 1 GiB。运行 `appbox storage` 查看各卷余量。启动预检不能限制运行中所有进程的实时内存、CPU 与状态目录外写入。Android、VM、远端及 Docker 独立计量，需分别停止。

运行 `appbox storage` 查看本机占用，`appbox clean` 预览，`appbox clean --apply` 重新核对后回收。控制台服务启动时及每 5 分钟自动核对。本机会话启动遇到磁盘水位、节点配额或项目配额限制时，无论从 CLI、MCP 还是控制台发起，都会先按同一保留策略清理，再重试一次。活跃租约、持久 Profile 和未知目录受保护。证据默认 24 小时，池上限 6 GiB，超限可能提前清理。要长期保存的文件请及时下载。带受管标志的缓存按 7 天和 10 GiB 预算淘汰。

每个项目的 Profile、会话、录像和交换文件合计限制为 12 GiB，启动时另算 512 MiB 会话预留。项目超限时先清该项目过期的交换文件，再清该项目可回收的录像，不会修改其他项目的资源。`appbox storage` 和 `GET /api/storage` 列出各项目占用，`GET /api/projects/{project}/storage` 返回单个项目的明细。

## 项目文件交换

浏览器下载和 Agent 上传共用 `<状态目录>/exchange/<项目>/`。Chrome 通过 CDP 将下载定向到该目录，目录不存在时创建。单文件上限 512 MiB，单项目上限 2 GiB、最多 200 个文件，全局上限 4 GiB。文件默认保留 24 小时，`appbox clean` 和服务启动清理会删除过期项。

```sh
appbox exchange put orders ./report.pdf
appbox exchange put orders ./fixture.zip fixtures.zip --force
appbox exchange list orders
appbox exchange get orders report.pdf ./downloads/report.pdf
appbox exchange remove orders fixtures.zip
appbox exchange clear orders
appbox exchange path orders
```

控制台的「项目文件」面板提供同一套上传、刷新、下载和删除操作。文件名不能包含路径、控制字符或前置点，写入使用临时文件和原子改名，拒绝符号链接。

## REST 与事件

所有请求使用 Authorization Bearer，交互客户端另带稳定的 X-AppBox-Client 标签页标识。JSON 请求和响应使用 UTF-8。表中路径相对 /api。

| 请求 | 行为 |
| --- | --- |
| GET me、health、sessions | 身份、进程健康和有权查看的会话 |
| GET profile-templates | 所有者查询可用模板名称，返回 `{"templates":["NAME"]}` |
| POST start、queue | JSON 字段 project、可选 target、可选 profile。省略 target 时读取已保存项目配置。返回会话或队列任务 ID |
| POST start 的 mode 字段 | Web 项目支持 `headless`、`desktop` 和 `realtime`。原生桌面与 Android 支持 `desktop` 和 `realtime`。实时模式持续提供画面帧，省略时按运行时使用默认模式。直接启动桌面时，省略 Profile 会使用临时 Profile |
| POST start 的 viewport 字段 | 可选 `mobile`、`tablet`、`laptop`、`pc`，对应 390×844、834×1112、1366×768、1440×900 的 CSS 视口。另开的体验桌面继承所选尺寸 |
| POST start 的 profile_template 字段 | 所有者可指定 Profile 模板名称。AppBox 将模板设置应用到本次会话的临时 Profile。与 profile、firefox_profile 互斥 |
| POST start 的 firefox_profile 字段 | 所有者可传 Firefox Profile 的绝对路径，显式复用 Cookie 和站点存储。只允许 Firefox，与 profile、profile_template、temporary_profile 互斥。Profile 空闲时直接复用，Profile 被占用时自动创建快照。原目录不会被删除，快照随会话清理 |
| POST start 的 managed_lease_seconds 字段、POST {id}/lease | 所有者可设置 1 至 600 秒的会话续租时限。另开的体验桌面继承时限并独立续租。成功续租返回 204。超时按正常停止流程保存证据并清理资源 |
| GET queue、POST queue/{job}/cancel | 查看队列和取消等待任务 |
| GET {id}/health、{id}/frame、{id}/realtime | 文档加载状态、单张 PNG 画面和 multipart 持续画面流。实时流的 Content-Type 是 `multipart/x-mixed-replace`，连续相同的画面会被跳过 |
| GET {id}/presence | 所有者查询该会话的 Worker 目录是否还存在。停止或崩溃清理完成后返回 `present: false`，即使证据已过期也可查询 |
| GET {id}/frame 带 `If-None-Match` | 带上该会话上一张画面的 `ETag` 时，内容相同会返回无正文的 304。实时 Viewer 会自动复用当前画面 |
| POST {id}/takeover、claim、release | 创建体验副本，申请或释放交互桌面的控制权 |
| POST {id}/click、drag、scroll、touch、type、key | 坐标 x、y 和终点 toX、toY 为 0 至 1，滚动量 dy 为像素，触摸字段 phase 为 touchStart、touchMove、touchEnd 或 touchCancel，文字字段 text，按键字段 key |
| POST {id}/automation | Agent 自动操作。请求体加入 `verify: true` 时，返回动作前后画面是否变化的 `changed` 字段，并写入事件日志 |
| POST {id}/share、revoke | 实时分享传 role 为 viewer 或 controller。证据分享传 `{"scope":"evidence"}`，支持已停止但证据仍保留的会话。撤销作用于该会话的所有分享 |
| POST {id}/check、wait、snapshot、record、finish、stop | 给定 text 检查或等待网页正文，截图，开始与结束录制，停止会话 |
| POST {id}/wait | 最多等待 30 秒直到页面正文包含 text，并保存结果截图 |
| CLI `appbox accessibility SESSION_ID` | 读取最多 512 个节点的 Chrome 可访问性树 |
| GET {id}/events、{id}/stream | JSON 时间线，或有限 SSE 批次。下一次请求带 Last-Event-ID 续读 |
| GET {id}/accessibility | 返回受权限保护的 Chrome 可访问性树，最多 512 个节点、256 KiB |
| GET {id}/report | 返回当前 JSON 验收报告 |
| GET project-evidence/{project} | 所有者查询该项目最新的 100 条保留记录，含已停止会话 |
| GET project-evidence/{project}/{id} | 所有者按项目读取报告、事件、长期保留状态和产物元数据。停止会话后可查询，直到证据被清理 |
| GET project-evidence/{project}/{id}/artifacts/{name} | 所有者按项目读取清单中的截图、MP4 分段或 JSON 报告 |
| PUT project-evidence/{project}/{id}/retention | 所有者以 `{"pinned":true}` 长期保留已停止的证据，或用 `false` 取消。项目 ID、会话 ID 和已结束报告必须匹配 |
| GET {id}/console | 返回受权限保护的浏览器 Console error/warn 缓存 |
| GET {id}/logs | 读取项目启动进程日志末尾。日志文件单次会话上限 16 MiB，接口返回末尾最多 16 KiB |
| GET artifacts、artifacts/{name} | 查看及下载截图、录像分段和报告。证据分享令牌仅能访问本会话的文件及 GET me |
| GET storage、GET clean、POST clean | 存储统计（含受保护证据占用和项目占用）、预览和执行当前清理策略 |
| GET projects/{project}/storage | 所有者读取单个项目的 Profile、会话、录像、交换文件占用和 12 GiB 限额 |
| GET projects/{project}/exchange | 所有者列出项目交换区文件及其大小和修改时间 |
| PUT projects/{project}/exchange/{name} | 所有者以原始请求体上传文件，同名覆盖，单文件最多 512 MiB |
| GET projects/{project}/exchange/{name} | 所有者下载交换文件，文件名按 UTF-8 百分号编码 |
| DELETE projects/{project}/exchange/{name}、DELETE projects/{project}/exchange | 删除单个文件或清空该项目的交换区 |

对已经停止、证据仍在保留期的会话重复调用 POST {id}/stop 返回 200 和空对象，可以在超时重试或调用方补偿时安全重复执行。证据按策略清理后再停止同一会话仍返回错误，此时用 GET {id}/presence 判断 Worker 是否已回收。

## Omni Code 接入

Bridge 与 AppBox 需要能读取相同的项目绝对路径。配置 OMNI_CODE_APPBOX_URL、OMNI_CODE_APPBOX_PUBLIC_URL 和 OMNI_CODE_APPBOX_OWNER_TOKEN_FILE，重启对应 Bridge。文件中保存与服务一致的所有者凭证。详见 Bridge 仓库 docs/appbox.md。

在 Omni Code「项目运行环境」点 AppBox 图标，可以选择项目根目录下已构建的 dist 或 build/web，也可以选择 `configured` 使用 AppBox 中按同一项目 ID 保存的目标和本机启动命令。可以观看、另开体验桌面和停止。Linux 和 Web 使用浏览器，其余端复用嵌入式 Viewer。现有服务 URL 可从独立控制台或[项目限定 MCP](mcp.md)启动。

想直接体验 Web 项目时，先开启「直接打开浏览器体验桌面」，再选择项目目标。Bridge 会为这个独立桌面签发控制链接。关闭开关时仍默认使用无头浏览器。

如果项目保存了原生 Linux 启动命令，可在同一入口选择「体验原生 Linux 应用」。AppBox 会直接启动独立桌面并返回控制链接，自动验收结束后也可以通过项目入口重新体验。结束体验时在会话列表点「停止」。

在 Omni Code 的「应用验收」中选择 AppBox 启动方式。确认用例后，Agent 在使用临时 Profile 的无头浏览器内执行。静态构建会复制到本次验收目录，项目后续重新构建不会改变本次目标。使用保存的配置时，以 AppBox 实际启动的页面或服务为验收对象。启用录屏后可在验收记录播放分段 MP4。需要亲手操作时点击「打开体验桌面」，另一个浏览器会话按需启动。结束验收时两路会话和临时构建副本一并回收。

项目已保存原生 Linux 应用启动配置时，验收入口也可以选择「原生 Linux 应用」。Worker 在独立 Xvfb、用户数据目录和运行时目录内启动保存的应用命令，Agent 通过截图和坐标输入进行验收。不会连接宿主机显示器或输入设备。录屏和远程控制沿用会话证据与权限。独立体验会启动同一已保存命令的另一个隔离实例。

有可用模板时，可在自动验收表单的「浏览器配置」中选择模板，将已保存的语言、主题和书签应用到临时 Profile。默认使用干净的临时 Profile，体验桌面也单独使用干净的临时 Profile。验收记录保存模板名称。重试按该名称读取 AppBox 当前的模板设置，模板已删除或不可用时会提示失败。

Bridge 单独保留验收截图和录屏，结束后最多保留 24 小时。6 GiB 的媒体预算超限时优先回收最早结束的记录。报告和结论仍可查看。失败任务的冻结源码与构建副本另有 6 GiB 的总预算，最多保留 24 小时。超额时优先回收最早结束的失败任务输入。输入回收后，可重新创建验收任务。

Bridge 每 20 秒为运行中的自动验收和体验桌面续租。AppBox 在 120 秒收不到续租后停止对应会话，封存已录制的分段，并清理该会话启动的项目服务。实时画面和控制链接的访问不会延长续租时限。单个 AppBox 会话最长运行两小时。

在 AppBox 页打开「验收历史」，选择会话即可预览截图、播放 MP4 分段或下载证据，包括已停止会话仍在保留期内的文件。
