# API 团队成员

团队成员使用各自的令牌访问 AppBox API。每个成员绑定一个项目 ID 和一个角色。服务所有者继续使用原有的所有者令牌，在运行 AppBox API 服务的主机上用同一个系统用户管理成员。

```sh
appbox team add alice demo viewer
appbox team add bob demo controller
appbox team add chen staging operator
appbox team list
appbox team revoke alice
```

`add` 成功后只在标准输出中显示一次新生成的令牌。通过私密渠道将令牌交给对应成员。API 客户端使用 `Authorization: Bearer <TOKEN>` 请求头。成员名必须唯一，`list` 显示成员名、项目 ID 和角色。令牌丢失或泄露时，先撤销该成员，再重新添加以生成新令牌。

- `viewer` 可以查看所属项目的会话。
- `controller` 可以查看所属项目的会话并在获得控制权后发送交互输入。
- `operator` 可以查看及操作所属项目的会话，并执行该角色允许的会话管理操作。

成员配置保存在 `${XDG_STATE_HOME:-$HOME/.local/state}/appbox/team/members.json`。目录权限为 `0700`，配置文件权限为 `0600`。CLI 和服务应使用相同的状态目录。成员令牌在服务重启后仍有效，撤销后后续请求将无法使用旧令牌认证。
