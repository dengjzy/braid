# Braid 0.1.0 · 快速上手 / Quick start

已有对应平台的 Braid 程序就可以直接使用。每台设备使用自己的身份，不要复制另一台设备的配置或私钥。目前可按[桌面构建指南](https://github.com/dengjzy/braid/blob/main/docs/BUILD.md)从源码构建。使用桌面包时，Windows 解压打开 Start.cmd，Mac 解压打开 Start.command，Linux 解压运行 `bash start.sh`。选 1 使用系统隧道，选 2 仅配对和管理。

1. **打开 Braid**。在电脑上打开 Braid 面板。另一台电脑打开自己的面板，Android 手机安装并打开 APK。
2. **邀请设备**。第一台电脑点击「创建网络」，已有网络则点击「添加设备」。在「扫码配对」中生成一次性二维码。仅在局域网使用时，可在「连接选项」关闭公网辅助。桌面开发版还需在「网络 → 通道 → Direct」关闭 STUN 并重启。
3. **扫码加入**。另一台设备点击「扫码加入」，扫描二维码或导入图片。也可以复制一次性邀请码，在另一台电脑的「导入节点邀请码」中粘贴、校验并确认。邀请三分钟内有效。
4. **核对并连接**。确认两端六位数字一致，在邀请端点击「允许加入」。Android 首次连接需要允许系统 VPN。回到设备列表，确认对方可达并测试延迟。

若没有回包，先确认两端都在运行、网络允许互访。异地连接需要可用的直连路径或双方可达的中继。管理模式下探测成功仅表示 Braid 通道可用，系统应用访问还需启用隧道。

## English

Use the Braid program for each platform. Keep device identities and private keys separate. Follow the [build guide](https://github.com/dengjzy/braid/blob/main/docs/BUILD.md). For a desktop package, extract and launch Start.cmd on Windows, Start.command on Apple Silicon, or `bash start.sh` on Linux. Choose 1 for a system tunnel or 2 for management only.

1. Open the desktop panel and launch Braid on the other computer or Android phone.
2. Choose Create network or Add device, then generate a one-time QR code. For local-only pairing, disable public assistance under connection options. In desktop development builds, also disable STUN in Network → Channels → Direct and restart.
3. On the second device, scan or import the image within three minutes. A second computer can also validate and accept a pasted invitation.
4. Compare all six digits before approving. Allow the Android VPN when prompted. Check reachability and latency in the device list.

Management-mode probes verify the Braid path. System applications also need a tunnel.
