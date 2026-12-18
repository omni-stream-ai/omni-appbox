# Android 模拟器与 KVM 虚拟机

平台命令在 Linux 上管理一次性会话。它使用已安装的 SDK、QEMU 和当前用户的设备权限。会话结束后丢弃运行数据。

```sh
appbox platform check
appbox platform check android
appbox platform check vm
appbox platform list
```

`check` 显示工具路径、可用 AVD、KVM API 和 GPU 渲染设备的访问情况。VM 检查还会列出 QEMU 是否提供 EGL 和 VirGL 相关功能。依赖缺失时，`check` 仍会输出诊断。启动命令会报告所缺的依赖。命令不会安装工具、下载镜像或更改设备权限。

## Android

准备 Android SDK Emulator、Platform-Tools、已安装的系统镜像和一个由 AVD Manager 创建的 AVD。SDK 工具从 `ANDROID_SDK_ROOT`、`ANDROID_HOME`、`~/Android/Sdk` 和 `PATH` 查找。AVD 可通过 `ANDROID_AVD_HOME`、`ANDROID_USER_HOME` 或默认的 Android 用户目录发现。

```sh
appbox platform android start Pixel_API_35 --gpu software
appbox platform android install "$ANDROID_SESSION_ID" ./app-debug.apk
appbox platform android launch "$ANDROID_SESSION_ID" org.example.app
appbox platform android screenshot "$ANDROID_SESSION_ID" ./screen.png
appbox platform android tap "$ANDROID_SESSION_ID" 120 340
appbox platform android record "$ANDROID_SESSION_ID" 30
appbox platform android finish "$ANDROID_SESSION_ID"
appbox platform android stop "$ANDROID_SESSION_ID"
```

将启动输出中的 `SESSION_ID` 用作 `ANDROID_SESSION_ID`。模拟器无窗口启动，并在 Android 完成引导后返回会话 ID。截图输出为 PNG。点击坐标为从屏幕左上角起算的非负像素坐标。

AppBox 将 AVD 配置复制到会话目录，从已安装的系统镜像冷启动，并使用 Emulator 的 `-read-only` 模式。启动时会使用全新的用户数据。配置中的外部可写磁盘路径、SD 卡和快照会被移除或禁用。会话使用独立的本机 ADB 服务及密钥，并按会话验证模拟器和 ADB 端口的归属。Android 客体可使用 Emulator 提供的网络。

`--gpu auto` 由 Emulator 选择渲染后端。需要可访问的 GPU 渲染节点和驱动时可用 `--gpu host`，软件渲染可用 `--gpu software`。需要固定端口时可追加 `--port PORT`，选择 5554 至 5584 的偶数，下一端口供 ADB 使用。

Agent 可以通过 [MCP](mcp.md) 安装 APK、启动应用、截图和点按。请为启动和安装调用配置至少 150 秒的 MCP 工具超时。如果默认状态分区空间不足，将 `XDG_STATE_HOME` 设置为有足够空间的绝对路径，APK 与模拟器 SDK 可保留在原处。

每段录屏最长 180 秒。录制使用模拟器内置编码器，`finish` 等待 MP4 发布后输出文件路径。正常停止会话或 MCP 异常退出时，AppBox 会尝试结束仍在进行的录屏，再回收模拟器。已发布的 MP4 保存在 AppBox 录屏目录，适用其正常保留期限和配额。

## QEMU/KVM

准备 x86-64 Linux、可访问的 `/dev/kvm`、`qemu-system-x86_64`、`qemu-img`，以及可信的、可由 BIOS 引导的 x86-64 客体磁盘。支持独立的 raw 或 qcow2 镜像。客体应支持 virtio 磁盘和显示设备。

```sh
appbox platform vm start ./guest.qcow2 --memory 4096 --cpus 2
appbox platform vm stop "$VM_SESSION_ID"
```

将启动输出中的 `SESSION_ID` 用作 `VM_SESSION_ID`。用本机 VNC 客户端打开启动输出中的 `VIEWER` 地址。VNC 仅监听 `127.0.0.1`，同一台机器上能访问该端口的进程也能连接。客体网卡默认禁用。

AppBox 将基础磁盘作为 qcow2 写时复制层的只读后端，所有客体写入均进入临时 overlay。VM 默认分配 4096 MiB 内存和 2 个 vCPU。可通过 `--memory MIB` 和 `--cpus N` 分别设为 512 至 65536 MiB 和 1 至 64 个 vCPU。追加 `--gpu` 可启用 virtio-gpu/VirGL，需要支持 EGL 的 QEMU、当前用户可访问的渲染节点和客体驱动。

## 停止与诊断

会话目录位于 `${XDG_STATE_HOME:-$HOME/.local/state}/appbox/platform/`。目录包含运行日志、会话记录和临时数据。启动失败时，CLI 会输出相关日志的末尾。停止时，AppBox 根据会话记录、系统启动 ID、进程启动时间和会话标识核验归属，使用 Linux pidfd 向受管进程发出停止信号，并在进程退出后删除会话目录。需要 Linux 5.3 或更新版本提供 pidfd。若进程归属无法确认，停止命令会返回错误并保留会话目录。
