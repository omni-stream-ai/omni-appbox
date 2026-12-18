# 核心对象与数据关系

对象有独立身份和生命周期。删除项目不应含糊地删除用户希望保留的报告或录像，清理规则见[生命周期与清理](lifecycle.md)。

```text
Project
 ├── Environment（可有多个配置版本）
 ├── Snapshot（代码树与配置的不可变输入）
 └── Run
      ├── Session（承载真实应用的一次环境实例）
      ├── Plan 与 CheckResult
      ├── EventTimeline
      └── Artifact（录像、截图、日志、报告）
```

| 对象 | 含义 | 关键属性 |
| --- | --- | --- |
| Project | 用户管理的项目身份 | 所有者、来源、工作目录、默认环境、保留策略 |
| Environment | 启动和运行应用的定义 | OS/镜像、依赖、命令、端口、健康检查、资源请求 |
| Snapshot | 本次执行固定的输入 | 源代码摘要、配置版本、构建参数、创建来源 |
| Run | 一次验收任务及结果 | 计划版本、状态、发起者、开始/结束时间、结论状态 |
| [Profile](profiles.md) | 应用用户环境，可独立于 Session 保留 | 所有者、范围、模式、应用与版本、存储位置、占用、写入租约 |
| Session | 实际应用与虚拟设备所在环境 | Worker、租约、分辨率、进程、资源、控制权 |
| Artifact | 运行产生且可独立管理的文件 | 类型、大小、校验和、引用、保留级别、过期时间 |
| ShareGrant | 远程查看或操作授权 | 角色、范围、到期、撤销时间、审计身份 |

## 状态边界

- Run 是验收过程。Session 是运行应用的资源，两者状态不混为一个“成功/失败”。
- Run 可以结束而 Session 继续开放给用户体验，Session 也可以因崩溃结束而 Run 保留失败证据。
- 删除 Session 释放执行资源，但按策略保留已保存的 Artifact。
- 缓存按内容摘要共享，不归属某个 Session。回收 Session 不应误删仍被其他环境使用的缓存。
- Artifact 引用可以来自多个报告。只有无活动引用且超出保留策略的对象才可回收。

## 运行状态

Run 的建议状态为 `queued`、`preparing`、`running`、`blocked`、`stopping`、`completed`、`failed`、`cancelled` 和 `unknown`。Session 使用 `allocating`、`ready`、`busy`、`idle`、`stopping`、`stopped`、`reclaiming`、`reclaimed`、`failed`。状态变化附带时间、原因和操作者，以便服务恢复时对账。

