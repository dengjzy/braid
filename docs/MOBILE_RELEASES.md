# Braid 移动开发预览

按下方步骤构建 Android ARM64 测试包。默认使用测试签名，授权 VPN 会占用系统 VPN 槽位。iOS 包未签名，真机需要用 Xcode 为 App 和 Tunnel 两个目标配置签名、独立的 Bundle ID 和 Network Extension 权限。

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

### Android ARM64 内存页

使用 NDK r27 时，`mobile/release.rs` 在链接最终 `cdylib` 时设置 `-Wl,-z,max-page-size=16384` 和 `-Wl,-z,common-page-size=16384`。打包脚本用 Build Tools 35 的 `zipalign -P 16` 对齐并验证 APK。检查原生库时，按 [Android 内存页指南](https://developer.android.com/guide/practices/page-sizes) 核对每个 ELF LOAD 段的对齐和 RELRO 边界。归档校验不能代替 4 KB 和 16 KB 设备上的实际安装、启动与 VPN 测试。

### Android 许可与签名

移动库使用 `braid-core/embedded`，其中的 EasyTier 按 LGPLv3 静态链接。从干净检出执行 `cargo fetch --locked` 准备构建机和目标平台的依赖。用 `python3 -B mobile/android/notices.py --check aarch64-linux-android` 严格检查 Android 运行时许可，再使用上面的 Rust 构建入口。脚本映射构建路径，拒绝仍带本机路径的原生库。APK 的 assets 包含许可、依赖清单、第三方材料和原生库摘要。

正式签名要求在干净的 Git 工作区构建。脚本会在签名 APK 同目录生成 `Braid-source-<完整提交号>.tar.gz` 和 `SHA256SUMS`。需要单独导出时，在同一提交运行 `python3 -B bundle/relink.py --output ../mobile-source`。与 APK 一起提供源码、校验值、外部依赖获取说明、实际工具链和[重新链接指南](RELINKING.md)。ZXing Core 3.5.3 的下载位置和校验值见 `mobile/android/build.sh`。替换兼容的 `vendor/easytier` 后重复移动端构建。直接解压的源码可使用本地测试签名，在独立测试设备上验证安装和通信。签名不同可能无法原位升级，保留原安装包和私有配置以便恢复。不要分发签名私钥。

iOS 预览需要另行核对许可材料、签名权限和设备安装条件。Android 许可检查不覆盖 iOS。

默认产物 `Braid-preview.apk` 只用于测试。已有正式签名配置时，在受控构建环境中设置 `BRAID_ANDROID_KEYSTORE`（仓外绝对路径）、`BRAID_ANDROID_KEY_ALIAS`、`BRAID_ANDROID_STORE_PASS` 和 `BRAID_ANDROID_KEY_PASS`，签名产物为 `Braid-signed.apk`。通过发布环境注入秘密，不写入仓库或构建日志。签名与许可检查分别验收。
