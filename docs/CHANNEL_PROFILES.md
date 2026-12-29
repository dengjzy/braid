# 按通道构建 Braid

所有桌面版本都只有一个网络主进程，保留本地网页、设备身份、邀请码和路由管理。使用同一套配置格式。程序启动时会校验所有已启用的通道是否包含在构建中。请先用选定的程序运行 `braid check-config --config 路径`。首次体验请使用独立的 `desktop --profile 新目录 --mode panel`。

| BRAID_CHANNELS | 通道 | 用途 |
| --- | --- | --- |
| minimal | Direct | 两端 UDP 可达，包最小 |
| vnt | Direct、VNT | 需要一条额外通道，已有 VNT 网络 |
| rust-only | Direct、VNT、EasyTier | 需要多通道选路 |
| easytier、tailscale、netbird、zerotier 任选其一 | Direct 加指定通道 | 对接单个已有网络 |
| compact | Direct、NetBird、ZeroTier | 不使用 Tailscale |
| cloud | Direct、Tailscale、NetBird、ZeroTier | 三种云通道 |
| embedded（默认） | 全部六条 | 桌面完整版 |

Direct 无法保证跨 NAT 直连。额外通道需要配置对应网络。Windows 启用虚拟网卡另需 x64 wintun.dll 和管理员权限。Linux 需要 TUN 和相应权限。管理模式只用于配置和测试。

## 许可与发行选择

首选发行版本为六通道 `embedded`。Braid 自有代码采用 MIT，静态链接的 EasyTier 保留 LGPLv3。根工作区只启用 EasyTier 的 `wireguard` 和 `websocket` 功能，Windows 也不引入 WinDivert。系统隧道使用独立的 Wintun 驱动。

`embedded`、`easytier`、`rust-only` 和移动库包含 EasyTier。按[重新链接指南](RELINKING.md)提供同一修订的源码、构建脚本、所需外部依赖及修改后重建和安装说明。每个目标都要验证替换后可以运行。签名和发布前按[第三方许可说明](../THIRD_PARTY_NOTICES.md)逐项核对。

只需 Direct 和三家云通道时可用 `cloud`，只需 Direct 时可用 `minimal`。两者均不包含 EasyTier，仍需保留适用的第三方声明并提供 MPL 覆盖的源文件。完整源码包中的 `vendor/` 保留各上游许可。

## 构建

在 x86_64 GNU/Linux 的仓库根目录运行。交叉编译 Windows 需要 MinGW-w64 POSIX 和对应 Rust target。EasyTier 需要 protoc。完整构建依赖见[开发者构建](BUILD.md)。

```sh
cargo fetch --locked
BRAID_CHANNELS=embedded bash bundle/build.sh
BRAID_CHANNELS=embedded bash bundle/build.sh --target x86_64-pc-windows-gnu
BRAID_CHANNELS=cloud bash bundle/build.sh
BRAID_CHANNELS=minimal bash bundle/build.sh
BRAID_CHANNELS=vnt bash bundle/build.sh --target x86_64-pc-windows-gnu
BRAID_CHANNELS=rust-only bash bundle/build.sh
cargo build --locked -p braid-direct --lib
cargo build --locked --manifest-path crates/braid-vnt/Cargo.toml --lib --no-default-features --features embed
cargo build --locked --manifest-path crates/braid-et/Cargo.toml --lib --no-default-features --features embed
cargo test --locked -p braid-udp4
cargo test --locked -p braid-cli --features minimal --test channel_profiles
cargo test --locked -p braid-cli --features embedded --test embedded
```

输出在 dist 的独立版本目录。minimal 和 vnt 默认使用 z、fat LTO 和单代码生成单元。Linux 测试包开启 BRAID_PACK_RELR=1，适用于现代 glibc 系统。发布前请核对目标 glibc 版本。

## 实现边界

braid-direct 提供双栈 UDP。braid-udp4 供 VNT 和 EasyTier 共用 IPv4/UDP 编解码与校验。braid-native 在进程内调度已选引擎。rust-only 组合包含 Direct、VNT 和 EasyTier，构建时可能链接 ring 等原生依赖。Web UI 保留 TypeScript，在编译时由 Rust 压缩，首次打开时解压并缓存。

Tailscale、NetBird 和 ZeroTier 使用进程内 Rust 库。详见 [Cloud](CLOUD.md)。

### Linux 六通道紧凑构建

从仓库根目录运行。需要支持 RELR 的 glibc 和 lld。此构建使用 panic=abort，未捕获的 panic 将结束整个进程，回溯信息有限。

```sh
BRAID_CHANNELS=embedded BRAID_TINY=1 bash bundle/build.sh
UPX=upx-ucl bash bundle/pack-full.sh dist/braid-0.1.0-linux-amd64
```

第二行可选，另生成带 -upx 后缀的目录。UPX 只减小磁盘占用，启动时需要解压。脚本检查压缩文件，并将解压结果与原始 ELF 逐字节比较。保留原生包用于调试或在限制执行压缩程序的环境使用。

测试需要 Linux、Python 3、PyYAML 和允许创建用户及网络命名空间。vnts 参数指向可信的上游 VNT 测试服务端程序。测试会启动临时服务端，服务端不随 Braid 发布。

```sh
python3 bundle/test-full.py dist/braid-0.1.0-linux-amd64/bin/braid /path/to/vnts
unshare -Urn bash -c 'ip link set lo up; python3 bundle/test-cloud.py dist/braid-0.1.0-linux-amd64'
```

公网双节点测试脚本 test-provider.py 需要四个参数，依次为 Braid 可执行文件、可注册两个设备的测试密钥文件、专用私有状态目录和提供商名称（tailscale 或 netbird）。每个提供商使用不同的新目录，重测可复用原测试目录。脚本会注册设备并在重启后双向发包。结束时停止进程，保留测试身份，不自动删除控制台记录。

### 六通道原生精简版

Linux 的 BRAID_TINY=1 会启用 LLVM 机器码提取、函数合并和 small-logs。发布构建保留 warn 和 error，排查连接问题时可关闭 BRAID_TINY 重新构建以获取更多日志。此路径不需要 UPX。

Braid 的 EasyTier 通道直接组装 IPv4 用户态收发所需的组件，包括 ACL、OSPF、监听、手动重连、直连和 UDP/TCP 打洞。未启动独立 EasyTier 的主机 IP 代理、代理网段监控、公共 IPv6 管理和 Peer Center 路径成本服务。跨网段、多跳选路和复杂 NAT 拓扑仍需单独验证。保持锁文件构建，升级前重新核对 EasyTier 和 VNT 使用的 http_req 接口。
