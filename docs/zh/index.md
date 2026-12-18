# 文档目录

[产品总览](README.md) · [产品目标](product.md) · [整体架构](architecture.md) · [实施路线](roadmap.md)

**当前阶段：P0–P3 功能实现与验证。** 已实现范围见[试用说明](../../README.md)。各阶段的已实现范围、实测结果及未验证能力见[路线图](roadmap.md)。

## 阅读顺序

| 问题 | 从这里开始 |
| --- | --- |
| 如何启动 Web 控制台和配置 Bridge | [运行手册](operations.md) |
| 项目配置与浏览器偏好如何导入 | [项目与模板](projects.md) |
| 如何连接 Agent | [MCP](mcp.md) |
| 如何管理角色和远端 | [团队](team.md) · [SSH 节点](remote.md) |
| 如何运行 Android、KVM 和 GPU | [多平台运行](platform.md) |
| 产品解决什么问题 | [产品目标与范围](product.md) |
| 会话和运行如何组织 | [核心对象](domain.md) |
| 如何复用浏览器设置和应用数据 | [Profile 与应用数据复用](profiles.md) |
| Worker、显示和远程操作如何连接 | [整体架构](architecture.md) |
| 如何接入 Omni Code 和外部 Agent | [验收执行](architecture/acceptance.md) |
| 如何在手机接管和回看 | [远程会话](architecture/viewer.md) |
| 如何量化连续调试的开销 | [性能与容量基准](performance.md) |
| 怎么避免多次调试后占满磁盘 | [生命周期与清理](lifecycle.md) |
| 代码和远程会话如何保护 | [执行安全与访问控制](security.md) |
| 功能如何验证 | [验收场景](testing.md) |
| 实施优先级是什么 | [路线图](roadmap.md) |

## 全局约定

- “必须”表示进入实现和验收的产品要求；“建议”表示待验证方案；“目标值”不是已测性能。
- 新会话有清楚的所有者、创建时间、最后活动时间、到期时间和资源上限。
- 清理不得删除仍被运行、分享或保留策略引用的对象；执行删除前先记录对象状态和原因。
- 任何失败、超时和重启都不得让资源失去可追踪的所有者。
- 用户可见状态区分运行中、停止中、已停止、回收中、已回收和清理失败。

