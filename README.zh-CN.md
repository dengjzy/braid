![Braid — One IP. Many paths.](docs/assets/braid.svg)

[官网](https://dengjzy.github.io/braid/) · [English](README.md) · **简体中文** · [两台设备快速上手](docs/START.md) · [架构设计](docs/SINGLE_PROCESS.md) · [源码导览](docs/COMPONENTS.md)

# Braid

给每台设备一个固定的内网地址。Braid 持续测量可用线路，一条线路失效时可以换用另一条。访问家里的 NAS、SSH 登录电脑或使用远程桌面，都可以继续使用同一个地址。

## 下载 [v0.1.0](https://github.com/dengjzy/braid/releases/tag/v0.1.0) · 开发预览版

| 平台 | 下载 | 如何打开 |
| --- | --- | --- |
| Windows x64 | [ZIP](https://github.com/dengjzy/braid/releases/download/v0.1.0/Braid-0.1.0-windows-x64.zip) | 解压后打开 Start.cmd，已含 Wintun |
| macOS · Apple Silicon | [ZIP](https://github.com/dengjzy/braid/releases/download/v0.1.0/Braid-0.1.0-macos-arm64.zip) | 解压后打开 Start.command，未公证 |
| Linux x64 | [TAR.XZ](https://github.com/dengjzy/braid/releases/download/v0.1.0/Braid-0.1.0-linux-x64.tar.xz) | 解压后运行 bash start.sh，需 glibc 2.39+ |
| Android ARM64 | [APK](https://github.com/dengjzy/braid/releases/download/v0.1.0/Braid-0.1.0-android-arm64.apk) | 大多数安卓手机，测试签名 |

[SHA-256](https://github.com/dengjzy/braid/releases/download/v0.1.0/SHA256SUMS) · [MIT](LICENSE) · [第三方许可](THIRD_PARTY_NOTICES.md) · [开发者构建指南](docs/BUILD.md)

桌面启动后，选 1 启用虚拟网络（需要系统网络权限），选 2 仅配对和管理。请保留终端窗口。

## 用 AI 助手一键安装与排查

把下面这句话直接粘贴到 Claude Code、Codex、OpenCode、Cursor 等具备终端能力的 AI 编程助手中：

```text
阅读 https://dengjzy.github.io/braid/SKILL.md，在本机安装、配置并验证 Braid（提权和核对 6 位配对码前请先向我确认）。
```

也可以直接让助手读取仓库里的 [SKILL.md](SKILL.md)（包含平台检测、SHA-256 校验、后台服务安装、配对引导以及 `journalctl` / 面板日志排查步骤）。

## 先连接同一个局域网里的两台电脑

首次试用只需 Direct，无需注册第三方账号或准备公网服务器。一端生成邀请码，另一端扫码加入，再用内置探测查看链路和延迟。

[跟着示例完成第一次连接 →](docs/START.md)

| 想做什么 | 从这里开始 |
| --- | --- |
| 两台设备本来就能互访 | 用 Direct 通过局域网或可达的 IPv6 地址直连 |
| 使用现有组网服务 | 按需配置 Tailscale、NetBird、EasyTier、VNT 或 ZeroTier |
| 查明连接慢在哪里 | 用 `braid status` 查看路径，`braid ping <设备名>` 测量延迟 |
| 一条线路中断后继续通信 | 先配置两条独立可用的路径，再测试故障切换 |

桌面包已内置六个通道，可选通道可能需要凭据或网络配置。只有一条可用路径时，无法提供线路冗余。分配到内网地址也不代表已经连通。

## 当前版本

完整版桌面端在一个进程内运行六个通道。仓库包含 Rust 核心、命令行工具、网页面板、Android 预览版和 iOS 源码。Android 可用一次性二维码加入电脑所在的网络。局域网配对可以离线完成，异地配对需要双方可达的 DERP 中继，同一中继可连接多台设备。

[桌面端构建](docs/BUILD.md) · [手机配对](docs/MOBILE_RELEASES.md) · [通道支持范围](docs/CLOUD.md)

[技术设计](docs/SINGLE_PROCESS.md) · [通道按需运行](docs/LAZY_CHANNELS.md) · [升级说明](docs/UPGRADING.md)

## 局域网配对 · 开发预览

下图来自同一台 Dell 上的两个桌面测试实例和一个 Android 模拟器。测试进程禁止访问公网，三个节点均通过 Direct 连通另外两个节点。手机使用相册识别二维码。此结果仅反映本地组网，蜂窝测试见[验收记录](docs/R27.md)，实体相机尚未验收。

<p align="center">
  <img src="docs/assets/desktop.png" width="70%" alt="Braid desktop · 2/2 online">
  <img src="docs/assets/mobile.png" width="28%" alt="Braid Android · 2/2 online">
</p>

## 参与项目

[报告问题](https://github.com/dengjzy/braid/issues/new)时请附上操作系统、提交版本、使用的通道和最短复现步骤。请隐去邀请码、网络地址和设备标识，切勿上传私钥或服务凭据。

分发二进制文件前请阅读[第三方许可说明](THIRD_PARTY_NOTICES.md)，尤其是 EasyTier 的 LGPL 义务。
