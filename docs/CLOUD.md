# Braid 按凭据启动通道（实验版）

在 Linux x86-64 上解压整个目录。测试包使用 glibc 2.39。建议创建独立配置，避免覆盖已运行节点的身份。

```sh
./start.sh --profile "$HOME/.braid-cloud-test" --mode panel
```

在「设置 → 通道」中选择提供商。Tailscale 使用设备 Auth Key，NetBird 使用 Setup Key。保存并确认启用，重启 Braid。不要填写 API 管理令牌。ZeroTier 填写 16 位十六进制 Network ID，保存后重启，私有网络还需要管理员批准设备。只需配置要用的提供商。应用流量通过虚拟网卡时，还需要 network 模式及相应权限。

也可以在已有的 braid.yaml 中合并以下配置。删除不用的项，把文件路径换成本机私有文件。路径相对配置目录。示例 ID 是占位符。
```yaml
drivers:
  tailscale:
    auth_key_file: secrets/tailscale.key
  netbird:
    setup_key_file: secrets/netbird.key
  zerotier:
    network_id: "替换为你的网络ID"
```
省略 enabled 时，根据上述三项推断是否启动。写 enabled: false 可保留凭据并关闭通道。界面确认保存并启用会重新打开对应开关。不要把密钥写入源码、命令行、日志或发到聊天中。密钥文件是本机明文文件，Linux 上界面新建的文件权限为 0600。

## NetBird 实验范围

compact 版包含 Direct、NetBird 和 ZeroTier。cloud 版再加 Tailscale。embedded 完整版还包含 EasyTier 和 VNT。NetBird 由进程内 Rust 库实现，构建和运行无需 Go。首次使用请用独立配置和有效 Setup Key 注册新节点，确认管理员审批与策略。身份保存在 netbird 状态目录的 rust-v1.key。保留密钥文件和状态目录。旧 Go 节点身份不会自动迁移。

支持登录、注册、策略同步、Signal、WebSocket Relay、IPv4 ICE 和 WireGuard。双方仍需能登录中继服务。已验证同一台 Dell 上两台独立设备身份的官方云注册、直连和双向通信。尚未验证跨运营商通信及官方客户端互通。对称 NAT 可能只能使用中继。没有 QUIC 或多中继切换。

## Linux 构建

在仓库根目录执行以下任一命令。

```sh
BRAID_CHANNELS=netbird bash bundle/build.sh
BRAID_CHANNELS=cloud bash bundle/build.sh
```

## 路径和验证

在 drivers.netbird.driver_config 中设置 ice_mode。auto 默认先允许中继，协商成功后切换直连。direct 禁止中继传输业务数据，但仍需中继服务完成初始化。relay 只通过中继传输数据。仅在独立配置中试用。

公网测试使用独立的 ~/.config/braid-test 目录。public_pair 会注册两台设备，需专用 Setup Key 文件 netbird.key（权限 600）和两设备之间 UDP 7733 策略。测试保留身份，便于复测。不要复用系统客户端身份。两个测试客户端运行在同一台主机，跨运营商网络仍需另行验收。

```sh
cargo test --locked --release --manifest-path crates/braid-netbird/Cargo.toml -- --include-ignored --skip public_pair
cargo test --locked --release --manifest-path crates/braid-netbird/Cargo.toml --test public public_pair -- --ignored
cargo test --locked --release --manifest-path crates/braid-zt-wire/Cargo.toml
```

Linux 双 NAT 测试另需独立的参考服务。将参考包里的 r9fixture 在独立目录中用 go build -buildvcs=false -o server . 构建。仅在隔离环境运行测试服务。测试脚本需要 sudo、iproute2、iptables、socat、Python 和 PyYAML。

```sh
bash bundle/test-nat.sh dist/braid-*-netbird /path/to/r9fixture/server
bash bundle/test-nat.sh dist/braid-*-netbird /path/to/r9fixture/server fallback
```

## ZeroTier 实验范围

Linux x86-64 版集成 Rust 通道。使用独立身份，直连 Planet、验证控制器签名和成员及地址证书、查询目标 IPv4 的节点身份并收发加密 UDP。应用无需安装 ZeroTier One 或加载 libzt。只在专用测试配置中试用，勿让两个进程同时使用同一个 identity.secret。

本版针对两个 Braid 节点。使用内置公开 Planet 快照、协议版本 11、单段网络配置、受管 IPv4 和控制器签发的地址归属证书。只接受全部放行或标准 IPv4、ARP、IPv6 以太类型过滤规则。遇到不支持的配置拒绝启动。单个 UDP 载荷上限为 1380 字节。未实现任意自定义流规则、分片重组、IPv6 业务流量、完整以太网桥、动态 Planet 更新。没有验证私有网络、官方客户端互通或异地跨运营商直连。

```yaml
drivers:
  zerotier:
    network_id: "替换为16位网络ID"
    driver_config:
      relay_only: false
```

### 体积优先的构建

```sh
BRAID_TINY=1 BRAID_CHANNELS=cloud bash bundle/build.sh
BRAID_TINY=1 BRAID_CHANNELS=compact bash bundle/build.sh
BRAID_TINY=1 BRAID_CHANNELS=zerotier bash bundle/build.sh
```

仅限支持 RELR 的现代 Linux x86-64 和 lld。体积优先版本启用 panic=abort，移除栈展开信息，发生 panic 时整个进程退出，回溯信息受限。需要调试时取消 BRAID_TINY。cloud 包含三个云通道，compact 去掉 Tailscale，zerotier 仅含 Direct 和 ZeroTier。

### 真实网络测试

只使用获准的测试网络和空的私有目录。先将 ZT_TEST_DIR 指向绝对路径，将 ZT_TEST_NET 设置为网络 ID。以下命令会注册两台独立设备。保存身份以便复测，勿与运行中的节点共用。私网需管理员单独批准，控制器可能保留成员记录。

```sh
cargo test --release --manifest-path crates/braid-zt/Cargo.toml --lib live_gather -- --ignored --nocapture
ZT_FORCE_RELAY=1 cargo test --release --manifest-path crates/braid-zt/Cargo.toml --lib live_data -- --ignored --nocapture
python3 bundle/test-zerotier.py dist/braid-*-cloud "$IP_A" "$IP_B"
```

IP_A 和 IP_B 使用第一条命令返回的两个受管 IPv4。最后一条命令要求 Python、PyYAML 和 Linux /proc。脚本在临时配置中仅启用 ZeroTier，验证两个方向各三次应答并检查进程映射。
