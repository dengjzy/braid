# Android 与桌面通道验收 R16

本轮使用同一份 Rust 引擎构建 Android arm64、Android x86_64、Linux amd64。APK 使用开发签名。Android 预览版仍将配置写入应用私有目录，使用可撤销的测试密钥。打包不包含任何测试凭据、设备私钥或预注册节点。

## 使用

先按 MOBILE_RELEASES.md 交换两端名片。两端启用对应服务，配置各自的授权。已配对的 DERP 联系人可通过加密会话交换已经启动的通道地址，不分发服务密钥。已有显式地址优先，错误或陈旧的静态地址需要更正。自动交换需要先建立一条可用路径。移动端每个配置仍只支持一位邮箱配对联系人。

- 指定 DERP 时，手机在通道配置框保存 `relay:https://relay.example.org`，桌面执行 `braid pair relay lab.yaml https://relay.example.org`。请替换为可访问、证书有效的自有或获准使用的 DERP 服务。两端需一致，重新连接后生效。更换地区不会自动部署服务器。
- EasyTier 可通过配置中的 peers 同时提供多个 TCP/UDP 入口。一个连接器创建失败时会尝试其他入口。只要本机初始化成功，仍需要对端探测回包才能证明路径可达。
- VNT 的 server 可使用 IP:端口或 tcp://IP:端口。桌面 driver_config 中服务器格式保持 IP:端口，另设 tcp 为 true。使用非公开的随机 token 和 password。
- 手机仅将已建立加密会话且有成功探测延迟的路径计入可达。每条通道显示主用、可用、等待回包或未就绪。桌面设备列表显示主路径和探测丢包率。探测成功不证明出口或互联网可用。

## 复测

两个隔离节点的配置各只包含一个对端，关闭出口发布与使用。分别在两侧启动 mobile_probe，逐次仅启用要验证的通道。确认 verified 为 12/12 并检查 probe 的对应路径。体验多通道时用 fail_probe，两端各发送 180 个带序号的 1024 字节 IPv4 测试包，间隔 500 毫秒，仅在一端添加 --switch 以在第 30 秒暂停、第 60 秒恢复 Tailscale。按收到的不同序号计数。通道探测不等于应用数据分通道计数。

    cargo build --locked --release -p braid-cli --features embedded --examples
    target/release/examples/mobile_probe lab.yaml
    target/release/examples/fail_probe lab.yaml --switch

Android 用对应 NDK 链接器和目标构建相同 examples。只对测试 APK 使用隔离配置，勿把原始日志、配置或身份目录放入产物。系统 VPN 测试在桌面运行 mobile_probe lab.yaml --echo，安卓端连接后用 ip route get 核对 tun，随后 ping 桌面虚拟地址。模拟器可用 10.0.2.2 访问宿主机回环服务。此场景不代表公网可达。

## 本轮范围

模拟器和 Dell 使用现有授权登录的 Tailscale、NetBird、ZeroTier，Direct 走 DERP，EasyTier 与 VNT 使用 Dell 本地入口。系统 VPN 测试用可导入隔离测试配置的调试包。交付 APK 未开启 debuggable。真机使用同一 Rust 引擎的测试程序，不切换系统 VPN。真实蜂窝网络的两轮数据详见 results.txt 中 test-cell 和 test-final。上一次路由不可用时最多缓存 8 秒、每个对端 24 包、全局 64 包，每次最多恢复 8 包，只缓存发往组网对端的本机数据。冷启动不丢包仍可能伴随数秒等待。

尚未在国内部署公共服务。公网 EasyTier 与 VNT 依赖有效的第三方入口。NetBird 的公网管理连接和 ZeroTier 的长时稳定性仍需继续验证。手机测试程序不会替代系统 VPN 的整机验收。

## 验收记录索引

- test-direct、test-easytier、test-netbird、test-retry-nb、test-tailscale、test-vnt 和 test-zerotier 使用模拟器。NetBird 首轮 Dell 11/12，复测双方 12/12。探测统计按通道合并，包含自动发现的同名旧路径。ping3 是不预填对端通道地址的系统 VPN 复测，50/50。对端为 Dell 上的隔离 ICMP 响应器。
- test-cell 和 test-final 是两轮真机流量测试，中间调整了 ZeroTier 直连有效期、通道选择及 NetBird 超时等参数，同时网络状况可能变化，不能将轮间差异归因于单一改动。test-final 的手机和 Dell 分别收到 175、179 个不同序号，分母各为 180。sleep 和 wake 以本端动作分段，按发送序号统计见文末。test-root 是独立强制中继验证，ZeroTier 两侧探测各 0/90，数据各 0/180。
- test-usb 是 USB 反向端口转发对照，VNT 首次转发中断，恢复映射后 test-usb2-vnt 双向 12/12。EasyTier 双向 12/12。此组不计入蜂窝网络结果。
- 系统 VPN 仅在模拟器中测试。调试包已替换为不开放调试的 x86_64 预览包。真机保留原先安装的预览版，未覆盖。控制台可能保留 qa-a、qa-b 测试设备注册。
