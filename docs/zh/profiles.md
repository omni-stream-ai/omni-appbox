# Profile 与应用数据复用

[核心对象](domain.md) · [清理策略](lifecycle.md) · [访问权限](security.md) · [验收场景](testing.md)

Profile 记录某个应用下次打开时需要延续的用户环境。Environment 决定安装和启动什么，Profile 决定从哪些设置与数据开始。两者可以独立更换。

## 从日常浏览器到项目调试

例如，开发者选择日常浏览器导出的测试站点书签，在 AppBox 预览后导入「订单项目 · Chromium」，设置中文、深色主题。第一次运行时本人在[私密接管](architecture/viewer.md)中正常登录专用测试账号。结束调试后释放桌面和容器。次日从平板打开同一个项目 Profile，浏览器继续使用保存的偏好。网站要求重新登录时由本人处理。

同一项目提交正式验收时默认打开空白 Profile。若要在特定语言、主题或书签配置下验收，可在 Omni Code 的自动验收表单中选择已保存的模板，也可使用 `appbox project start --profile-template`。每次启动都会将设置应用于新的临时 Profile，停止后回收。Bridge 保存模板名称，重试时读取该名称对应的当前设置。

## 四种模式

| 模式 | 谁可以选择 | 保存与并发 |
| --- | --- | --- |
| 临时 | 正式验收默认使用，手动体验也可选 | 每次新建，结束时释放，多个会话互不影响 |
| 项目 | 在该项目内获授权的用户或测试任务 | 保存专用调试数据，跨会话延续，同一时刻仅一个写入实例 |
| 个人 | 所有者本人手动选择 | 由本人跨项目管理，默认关闭分享、录制和 Agent 访问，不交给项目构建进程。AppBox 用个人 Profile 标记拒绝 MCP 使用 |
| 模板 | AppBox 所有者或接入同一 AppBox 实例的 Omni Code 自动验收 | 只读配置，按名称派生独立的临时或项目环境，修改不回写模板 |

新建会话时按应用显示可用模式、所有者、最近使用、大小、兼容性和占用状态。遇到占用可等待、打开已有会话的授权入口或改用临时环境。多人观看同一会话只产生一个应用实例。独立体验副本默认从干净模板创建。

## 与本机浏览器交换数据

首版采用用户发起的单次导入与导出。Chrome/Chromium `Bookmarks` 文件可以只读导入书签，选择来源和目标后预览新增、冲突、跳过和不支持的项。冲突默认保留目标值，失败保持原配置。再次导入相同内容不重复添加。以后可按类别重复同步，默认不向本机写回。

要复用 Chrome 或 Chromium 的语言和主题，先创建 AppBox 个人 Profile，再指定浏览器的 `Preferences` 文件。导入使用首选语言以及浅色、深色或跟随系统的主题设置，已导入的书签会保留。

```sh
appbox profile create personal orders chrome
appbox profile import-preferences personal orders chrome /path/to/Preferences
appbox start orders http://127.0.0.1:3000 chrome
```

导入时需关闭正在使用目标 Profile 的 AppBox 会话。之后使用该 Profile 的手动会话会读取导入值。自动验收默认使用独立临时 Profile。

| 类别 | 交换范围 |
| --- | --- |
| 书签 | 选择文件夹或条目，预览标题与地址，排除含私密参数的链接。导出只包含勾选项 |
| 偏好 | 已实现语言、主题、时区和字体族/字号导入。字体名称必须为 1–128 个可打印字符，字号限制 8–72 px |
| 扩展 | 已实现从本机解包目录复制扩展。每个 Profile 最多 8 个，单个扩展最多 2000 个文件、32 MiB，拒绝符号链接、特殊文件及 `.git`/`.svn` |
| 下载文件 | 已实现按项目隔离的文件交换区。Agent 可上传、列出和下载，浏览器下载也写入同一目录。单文件 512 MiB，项目 2 GiB，全局 4 GiB，默认保留 24 小时 |
| 登录和支付 | 默认不交换登录状态、密码、支付信息或完整浏览器目录。明确选择 Firefox 共享模式时会复用该 Profile 的 Cookie、站点存储和登录状态 |

当前版本已实现书签导入导出、语言/主题/时区/字体偏好导入、解包扩展导入和项目文件交换区。默认导入仍只读取白名单字段，不读取历史记录、Cookie、密码和站点存储。

Firefox 另外支持两种明确的共享方式。默认会话仍使用隔离 Profile。

复制到 AppBox 管理目录，适合长期复用登录状态，同时不占用用户正在运行的 Firefox。

~~~sh
appbox profile create personal orders firefox
appbox profile import-firefox personal orders firefox /home/user/.mozilla/firefox/abcd.default-release
APPBOX_BROWSER=firefox appbox project start orders --profile firefox
~~~

直接使用现有 Profile，适合一次性人工体验或查看当前站点状态。路径必须是绝对路径。Firefox 未占用 Profile 时，AppBox 会为该路径建立独占锁。Firefox 正在运行时，AppBox 自动创建一致性快照并使用快照启动，原 Firefox 不会被关闭，会话结束后快照会清理。

~~~sh
APPBOX_BROWSER=firefox appbox project start orders --firefox-profile /home/user/.mozilla/firefox/abcd.default-release
~~~

HTTP API 使用 firefox_profile 传绝对路径。它与 profile、profile_template 和 temporary_profile 互斥，并且只允许 Firefox 后端。共享 Profile 可能包含敏感 Cookie，不会写入日志、报告或会话信息。

扩展复制到 `<profile>/extensions/`，`profile.json` 只记录名称和相对目录。模板扩展在派生 Profile 时重新复制，不直接共享模板目录。Chromium 浏览器启动时通过 `--load-extension` 加载这些目录。Firefox 会话当前保留扩展引用但跳过加载，并在会话信息中返回兼容提示。

命令行加载解包扩展依赖 Chromium 的 `--load-extension`。品牌版 Google Chrome 137 及以后会忽略该开关。遇到这种组合时，会话信息返回 `warnings`，控制台在会话徽标中显示「兼容提示」。把 `APPBOX_CHROME` 指向 Chromium 或 Chrome for Testing 的可执行文件即可加载扩展，品牌 Chrome 仍可用于其他 Profile 设置。

Profile JSON 导出只包含扩展的名称和相对目录，不包含扩展文件。跨 Profile 导入前，先在目标 Profile 对相同解包目录运行 `appbox profile import-extension`，再导入 JSON。缺少目标目录时导入会明确报错。

```sh
appbox profile import-extension personal orders chrome /path/to/unpacked-extension
appbox exchange put orders ./report.pdf
appbox exchange list orders
appbox exchange get orders report.pdf ./downloads/report.pdf
appbox exchange clear orders
```

不读取或挂载宿主机正在使用的浏览器目录。模板由允许的配置项生成，排除历史记录、站点数据和扩展私有数据。浏览器厂商、版本和操作系统之间逐项声明支持范围。

## 存储与单写

1. Server 校验所有者、项目范围、应用标识、版本和节点可用性。Worker 取得独占写入租约后，只向指定应用开放受管数据目录。无法与项目脚本隔离时禁用个人模式。
2. 同一会话可绑定多个应用的 Profile。Agent 与用户交接输入时沿用原实例，输入权限不授予导出、重置或删除权限。
3. 结束时先让应用退出并完成落盘，再卸载持久目录、释放租约、回收会话。异常退出标记待检查。Worker 失联后先核对原写入者已停止，单凭租约超时不能放行第二个写入者。
4. 应用升级涉及数据迁移时，先检查空间并保留可恢复版本。失败时保留原数据，提示选择兼容版本。恢复副本计入配额，确认迁移成功后按策略回收。

## 其他应用

优先验证 Chromium 与 Firefox 各自的独立环境。Flutter 和 Electron 可按应用声明保留设置、本地测试数据库。开发工具可复用主题、设置与扩展清单。Android 应用数据随模拟器支持另行验证。每种适配器明确列出持久目录、可再生成缓存和临时文件，未识别的数据不能自动判为缓存。
