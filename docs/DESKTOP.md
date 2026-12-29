# 桌面入口和托盘

运行 `braid desktop` 进入交互向导。选择虚拟网络模式需要系统网络权限。仅打开管理页时，节点仍会联网，但不会创建虚拟网卡。首次启动会在用户配置目录创建本机配置。

```bash
braid desktop --mode panel
braid desktop --mode network
braid desktop --mode panel --no-open
```

管理页默认使用 `http://127.0.0.1:7735/`。如果端口已被占用，桌面模式会选用另一个可用端口。以终端打印的 `Braid panel` 地址为准。托盘只打开当前实例实际绑定的地址，不接收外部网址或控制命令。

| 平台 | 图形会话行为 |
| --- | --- |
| Windows | 打开系统默认浏览器，在通知区域添加 Braid 图标。单击图标可重新打开管理页。图标可能收在隐藏区域。 |
| Linux | 使用默认浏览器。已安装 `/usr/bin/yad` 和 `/usr/bin/xdg-open` 时尝试添加图标，单击打开管理页。部分桌面不显示传统通知区域。可用中键关闭图标，详见 [YAD 通知区选项](https://manpages.debian.org/bookworm/yad/yad.1.en.html#Notification_options)。 |
| macOS | 使用系统默认浏览器。没有菜单栏图标，可从终端复制管理页地址重新打开。 |

关闭浏览器或隐藏托盘图标不会停止网络。请保留终端窗口，在终端按 Ctrl+C 正常退出并清理托盘。若图标不可用或桌面外壳重启后图标消失，使用终端中的地址。程序不会安装托盘助手或修改登录启动项。

`--no-open` 跳过自动打开浏览器和托盘，管理页仍可访问。Linux 缺少 DISPLAY 和 WAYLAND_DISPLAY 时跳过桌面入口。普通 `braid up` 不创建托盘，`braid desktop --mode check` 仅执行检查。桌面模式不会启用[只读 API](API_V1.md)。
