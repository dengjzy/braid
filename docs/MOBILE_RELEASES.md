# Braid 移动开发预览

Android 真机请从 [v0.1.0](https://github.com/dengjzy/braid/releases/tag/v0.1.0) 下载 ARM64 APK 并安装。使用测试签名，授权 VPN 会占用系统 VPN 槽位。iOS 包未签名，真机需要用 Xcode 为 App 和 Tunnel 两个目标配置签名、独立的 Bundle ID 和 Network Extension 权限。

## Android 扫码加入

用 [embedded 桌面构建](BUILD.md)启动节点，打开「添加设备」或「创建网络」→「扫码配对」。

- 生成二维码，手机点击「扫码加入」，也可从「＋」识别图片或粘贴一次性邀请码。另一台电脑可以用「扫码加入」导入同一个格式。
- 默认查询 Tailcat 目录，浏览器尝试访问候选域名并选取先响应的节点，使用 Cloudflare STUN。可在「连接选项」中指定中继和 STUN，或关闭公网辅助，仅在本地生成邀请。已配置的其他网络连接不受此选项影响。桌面环境变量 `BRAID_DERP_MAP` 可指定其他目录。公网服务可见连接地址，请核对服务域名。
- 二维码有效期三分钟。两端显示的设备和数字一致时，在电脑上允许加入。首次连接需在 Android 上允许 VPN。
- 公共中继可以观察连接元数据。只扫描来自可信电脑的邀请。网络切换期间可能短暂丢包，检查实际探测回复和当前路径，不能仅凭 VPN 图标判断可达性。

## 手动交换名片

使用中继名片前，在双方设置相同的可信中继。桌面命令为 `braid pair relay lab.yaml https://relay.example.org`，请将示例地址换成自己的中继。

在桌面新建测试配置，保管好本地配置和私钥。

    braid init --config lab.yaml --name desktop --ip 10.173.88.6
    braid pair card lab.yaml > desktop.txt

通过可信渠道交换双方的 braid3 签名公开名片，先核实来源。手机复制本机名片，iOS 需要先连接才能从扩展读取。断开后输入桌面名片并保存。把手机名片存到 phone.txt，在桌面执行下列命令，再用更新后的配置启动节点并连接手机。

    braid pair card lab.yaml phone.txt

手动名片仍适用于单个中继对端。多设备请逐台创建一次性邀请。名片不携带第三方密钥，和 braid2 一次性邀请用途不同。Direct 可走 Rust DERP 中继，使用公共服务会暴露连接元数据，无法保证可用性。此实现只覆盖 Braid 所需的中继传输，不含 Tailcat 的 SSH、SFTP 等应用功能。验收请检查实际收发和重连，系统 VPN 图标只代表隧道已建立。

## 可选通道

断开后每次保存一条，替换示例值。输入 vnt:off 可停用 VNT，其余同理。现阶段密钥以明文存于应用私有配置，仅使用可撤销的测试凭据。

    tailscale:AuthKey
    netbird:SetupKey
    zerotier:0123456789abcdef
    easytier:{"network_name":"demo","network_secret":"replace","ip":"10.174.0.2","peers":["udp://192.0.2.1:11010"]}
    vnt:{"server":"192.0.2.1:29872","token":"replace","ip":"10.175.0.2","password":"replace"}

## 分平台构建

在项目根目录先编译 Rust 构建入口，再按宿主机选择目标。Linux 使用 bundle/build.sh 所需工具链，包括 Windows GNU 交叉编译环境。Android 使用 JDK、ANDROID_HOME、SDK 35、Build Tools 35、NDK 27.2.12479018、aarch64-linux-android 和 ~/.android/debug.keystore。Mac 使用 Xcode 和 aarch64-apple-ios，iOS 最低版本 16。

    rustc --edition 2021 mobile/release.rs -o /tmp/braid-release
    /tmp/braid-release linux windows
    /tmp/braid-release android
    /tmp/braid-release macos ios

Rust 核心由桌面和手机共享，Android 使用 Java VpnService，iOS 使用 Swift Network Extension。桌面保留 Web UI。vendor 目录提供移动端依赖兼容补丁，打包时保留相对符号链接。
