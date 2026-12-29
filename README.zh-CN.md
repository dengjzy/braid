![Braid — One IP. Many paths.](docs/assets/braid.svg)

[官网](https://dengjzy.github.io/braid/) · [English](README.md) · **简体中文** · [两台设备快速上手](docs/START.md) · [架构设计](docs/SINGLE_PROCESS.md) · [源码导览](docs/COMPONENTS.md)

# Braid

给每台设备一个固定的内网地址。Braid 持续测量可用线路，一条线路失效时可以换用另一条。访问家里的 NAS、SSH 登录电脑或使用远程桌面，都可以继续使用同一个地址。

## 构建 Braid

按[桌面构建指南](docs/BUILD.md)从源码构建 Windows、macOS 或 Linux 六通道完整版。Android 和 iOS 见[移动端构建指南](docs/MOBILE_RELEASES.md)。

Braid 自有代码采用 [MIT](LICENSE)。完整版链接了 LGPLv3 的 EasyTier。参阅[第三方许可](THIRD_PARTY_NOTICES.md)和[替换库后重新构建的步骤](docs/RELINKING.md)。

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

可选通道可能需要凭据或网络配置。只有一条可用路径时，无法提供线路冗余。分配到内网地址也不代表已经连通。

## 当前版本

完整版桌面端在一个进程内运行六个通道。仓库包含 Rust 核心、命令行工具、网页面板、Android 预览版和 iOS 源码。Android 可用一次性二维码加入电脑所在的网络。局域网配对可以离线完成，异地配对需要双方可达的 DERP 中继，同一中继可连接多台设备。

[桌面端构建](docs/BUILD.md) · [手机配对](docs/MOBILE_RELEASES.md) · [通道支持范围](docs/CLOUD.md)

[技术设计](docs/SINGLE_PROCESS.md) · [节点管理与同步范围](docs/MEMBERSHIP.md) · [通道按需运行](docs/LAZY_CHANNELS.md) · [日志与诊断](docs/DIAGNOSTICS.md) · [升级说明](docs/UPGRADING.md)

### 开发分支

Braid 使用同一套网络引擎。普通电脑可用[桌面面板](docs/DESKTOP.md)，服务器通过 `braid up --no-ui --config braid.yaml` 和[成员命令](docs/MEMBERSHIP_CLI.md)管理，应用可按需接入[只读 API v1 和 Rust SDK](docs/API_V1.md)。受管网络在「设置 → 节点管理」中创建或加入。请先阅读[迁移对现有连接的影响](docs/MEMBERSHIP.md)。[默认桌面构建](docs/SIZE.md)通过系统浏览器显示面板，也可单独构建 Rune 客户端。

虚拟地址可自定义。新节点可用 `braid init --cidr 172.29.73.0/24 --ip 172.29.73.10`，另一台选同网段不同地址。[两台电脑示例](docs/CLI_LAB.md)介绍选网段和配对。「网络 → 通道」可查看[三家服务的官方接入指引](docs/CLOUD.md)。

打开「设置 → 日志与诊断」，或运行 `braid doctor --live` 检查本机节点。`braid logs --level warn` 查看近期问题，`braid diagnose --export report.json` 在本机保存脱敏报告。在线检查需显式配置签名索引和可信发布公钥，安装前需确认。

## 局域网配对 · 开发预览

下图来自同一台 Linux 主机上的两个桌面测试实例和一个 Android 模拟器。测试进程禁止访问公网，三个节点均通过 Direct 连通另外两个节点。手机使用相册识别二维码。此结果仅反映本地组网，蜂窝测试见[验收记录](docs/R27.md)，实体相机尚未验收。

<p align="center">
  <img src="docs/assets/desktop.png" width="70%" alt="Braid desktop · 2/2 online">
  <img src="docs/assets/mobile.png" width="28%" alt="Braid Android · 2/2 online">
</p>

## 参与项目

[开发计划](docs/DEVELOPMENT_PLAN.md)和 [Braid Benchmark](docs/BENCHMARK.md) 以异地 Windows 与 Linux 双机验收为主。需要反复复现切换时，可在一台 Linux 电脑上运行 `python3 -B tests/agent.py bench --json`。

[测试用例和 Agent 修复流程](docs/TESTING.md)包含环境要求、预期结果和可直接使用的任务说明。运行 `python3 tests/agent.py quick` 快速检查，或用 `python3 tests/agent.py UB-ROAM --json` 在 Linux 隔离网络复现换网。

[报告问题](https://github.com/dengjzy/braid/issues/new?template=bug_report.md)时请附上操作系统、提交版本、使用的通道和最短复现步骤。请隐去邀请码、网络地址和设备标识，切勿上传私钥或服务凭据。

分发二进制文件前请阅读[第三方许可说明](THIRD_PARTY_NOTICES.md)，尤其是 EasyTier 的 LGPL 义务。
