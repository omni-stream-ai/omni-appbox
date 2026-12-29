# 整体技术架构

首版建议采用单体 Server 加一个或多个 Worker。组件边界先稳定，部署可以从同一台机器开始。运行会话不能访问宿主机桌面。

```mermaid
flowchart LR
    Clients[Omni Code / Web / MCP Agent] --> API[AppBox Server]
    API --> DB[(元数据数据库)]
    API --> Store[(Artifact 存储)]
    API <-->|受认证控制通道| W[Worker]
    W --> Headless[本机无头浏览器]
    Headless --> App[现有 Web 服务]
    W -->|显式选择| Docker[Docker 静态目录]
    W -->|按需接管| Display[Xvfb 有头浏览器]
    Display --> App
```

## Server

负责身份验证、项目配置、任务编排、配额、租约、控制权、Artifact 元数据、清理计划、审计和客户端 API。它不在 HTTP 请求处理中直接运行任意项目命令。

## Worker

Worker 主动建立认证控制通道，接收分配任务，在本机执行运行时操作。每个操作关联 Session、租约和超时。Worker 周期上报资源和心跳；失联后 Server 标为状态未知并进入对账，而不是马上重新创建副本。

## Runtime Adapter

定义创建、启动、查询、停止、强制终止、资源统计和销毁接口。Docker 作为静态目录的显式运行方式。未来可增加 VM Adapter，提升不可信项目隔离。

## Web 测试与接管

可信 Web 测试优先使用现有服务 URL，由 Worker 启动本机已安装的 Chrome、Chromium 或 Firefox，以无头模式运行并使用专用 Profile。Chrome/Chromium 使用私有 CDP 管道，Firefox 使用本机 WebDriver BiDi Remote Agent。默认不启用 Docker、Xvfb 或录制。

按需接管时，Worker 在独立 Xvfb 显示中启动新的有头浏览器会话，以干净的 Profile 打开测试的起始目标。原会话状态不迁移。实时模式可以直接为浏览器、原生桌面和 Android 会话提供持续画面帧，远程 Viewer、HTTPS 移动端触控、分段录屏和证据回放已实现并通过本机与回环代理验证，公网吞吐和 WebRTC 留待后续。

## Agent 接口与集成

- REST API 管理项目、环境、Run、Session 和 Artifact。
- SSE 或 WebSocket 发送状态、事件和控制权变化。
- MCP 提供观察、操作、日志和证据工具，并将授权绑定到当前项目与 Session。
- CLI 用于本机部署、项目导入、诊断和清理。
- Omni Code Bridge 对接 API，后续可嵌入 Viewer。项目配置、验收计划和人工结论由调用方传递或维护，避免重复成为各自的事实来源。

## 故障处理

所有创建与销毁操作采用幂等请求 ID。Worker 重连后报告本机现有资源清单，Server 对照数据库进行核对。孤儿进程、孤儿容器、已丢失容器和未完成删除的 Artifact 进入可审计的回收流程。

## 首轮技术验证

建议以 Rust、Axum 和 SQLite 构建单机服务。先验证本机无头浏览器、按需启动的 Xvfb 会话和显式 Docker 静态目录的启动与回收。

[项目与 Agent 验收](architecture/acceptance.md) · [按需接管与远程 Viewer](architecture/viewer.md) · [资源回收](lifecycle.md)
