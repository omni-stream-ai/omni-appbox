# SSH 远程 Worker

远程命令通过 OpenSSH 连接到用户明确授权的主机别名。远端需要安装 AppBox，并确保非交互式 SSH 命令可以从 `PATH` 找到 `appbox`。SSH 密钥、主机密钥校验、跳板机和连接选项沿用本机 OpenSSH 配置。

在 `~/.ssh/config` 中配置 SSH 别名，并在 AppBox 配置目录中逐行列出允许管理的别名。空行和以 `#` 开头的注释行会被忽略。

```sshconfig
Host appbox-lab
    HostName worker.example.net
    User appbox
    IdentityFile ~/.ssh/appbox_lab
```

将下面内容保存到 `${XDG_CONFIG_HOME:-$HOME/.config}/appbox/remote-hosts`，文件应由当前用户拥有，且不能允许组或其他用户写入。建议使用 `chmod 600`。

```text
appbox-lab
```

`appbox remote hosts` 只显示本地授权清单，不会连接主机。每条远程命令都必须指定清单中的一个别名，因此不会枚举网络或探测其他主机。远端命令的每个参数都会使用 shell 引号保留参数边界。

## 命令

```sh
appbox remote check appbox-lab
appbox remote check appbox-lab android
appbox remote start appbox-lab demo https://example.test
appbox remote list appbox-lab
appbox remote takeover appbox-lab local-SESSION_ID
appbox remote screenshot appbox-lab local-SESSION_ID ./screen.png
appbox remote control appbox-lab local-SESSION_ID click 120 80
appbox remote control appbox-lab local-SESSION_ID type 'search text'
appbox remote stop appbox-lab local-SESSION_ID
```

`remote start` 的静态目录路径指远端 Worker 上的绝对路径。`takeover` 会在同一 Worker 启动独立桌面会话并输出新会话 ID。`list` 只查询指定 Worker。`screenshot` 通过 SSH 下载 PNG，远端临时文件在传输后删除。控制命令支持 `click`、`type`、`record`、`finish`、`snapshot` 和 `events`，其中点击坐标为非负像素。

`remote check` 运行远端的 `appbox platform check`，可选 `android` 或 `vm` 参数用于检查单个平台。所有调用使用批处理 SSH 模式，并为连接建立设置有限等待时间，不会提示输入 SSH 密码。
