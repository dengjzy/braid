# Braid 按凭据启动通道（实验版）

在 Linux x86-64 上解压整个目录。测试包使用 glibc 2.39。建议创建独立配置，避免覆盖已运行节点的身份。

```sh
./start.sh --profile "$HOME/.braid-cloud-test" --mode panel
```

## 从官方获取接入信息

在新版面板打开「网络 → 通道」，展开想使用的通道。只需要 Direct 时可以跳过此步。先运行 `braid components` 查看本机通道。精简构建可能缺少所选通道。

| 通道 | 在哪里获取 | 两台设备怎么填 | 保存并重启后 |
| --- | --- | --- | --- |
| NetBird | [控制台 → Settings → Setup Keys](https://app.netbird.io/settings?tab=setup-keys) 选择 Create Setup Key。[官方说明](https://docs.netbird.io/manage/peers/register-machines-using-setup-keys) | 在同一账户为两台设备各建一把一次性 Setup Key，按需要分组。分别填入「NetBird 密钥」 | 在 Peers 核对设备，按组织规则审批，检查设备之间的访问策略 |
| Tailscale | [管理台 → Keys](https://console.tailscale.com/admin/settings/keys) 选择 Generate auth key。[官方说明](https://tailscale.com/docs/features/access-control/auth-keys) | 在同一 tailnet 关闭 Reusable，分两次生成。每台设备填自己的 Auth Key | 在 Machines 核对设备，检查审批、标签和访问策略 |
| ZeroTier | 在 [Central](https://central.zerotier.com/) 新建或打开网络，复制顶部的 Network ID。[官方说明](https://docs.zerotier.com/start/) | 两台设备填写**相同**的 16 位十六进制 Network ID。10 位 Node ID 标识单台设备 | 私有网络在 Member Devices 核对每个预期成员，选择 Actions → Authorize，确认已分配 IPv4 地址 |

在对应设备上手动填写。NetBird 和 Tailscale 用「保存密钥」并确认启用，ZeroTier 用「保存 ZeroTier 配置」。请勿粘贴管理 API Token、账号密码、私钥或其他客户端的身份文件。一次性密钥用过即失效，保留已注册设备的状态目录。控制台打不开或无权限时，请管理员协助分配。工具不会自动登录或替用户批准设备。

**区分两层地址。** 第三方通道分配自己的地址，应用使用 Braid 的固定虚拟 IP。两台设备还需[完成 Braid 配对](CLI_LAB.md)，并让它们能够通过相应通道互访。两端可以在不同的 Wi-Fi 上，选取虚拟网段时避开双方已有路由和所有通道地址。验证应用流量还需 network 模式及相应权限。

### 同一通道能同时加入多个网络吗

Braid 当前每类驱动只运行一个通道实例。ZeroTier 只接受一个 `network_id`。同一个虚拟网络可以使用多个根节点，换根节点不会改变网络或成员身份。

| 官方客户端 | 同时在线的范围 |
| --- | --- |
| [ZeroTier One](https://docs.zerotier.com/recreate-network/) | 桌面版允许同一节点同时加入多个网络，分别分配地址。iOS 和 Android 官方应用一次连接一个网络。 |
| [NetBird](https://docs.netbird.io/client/profiles) | 可以保留多个配置，客户端一次激活一个。 |
| [Tailscale](https://tailscale.com/docs/concepts/tailscale-identity) | 一个逻辑节点一次连接一个 tailnet。一台机器可以用独立的用户态节点连接不同的 tailnet，每个节点有自己的身份。 |

### 给已有设备补配通道

1. 在每台设备的本机面板核对通道状态和官方后台的设备记录。已经能收发的通道保留原配置。按需休眠时未探测到通道，不能据此判断密钥缺失。
2. 只补缺失项。NetBird 和 Tailscale 支持一次性和可复用两种注册密钥。已有密钥能否再注册一台设备，取决于签发类型、有效期和使用限制。优先为新设备分别签发短期一次性密钥。ZeroTier 可使用同一个 Network ID，各设备仍须有独立身份。
3. 保留每台设备的 `identity.key`、虚拟 IP、对端记录和通道状态目录。切勿整份复制其他设备的配置或身份。自动发现只交换[允许同步的信息](MEMBERSHIP.md)。每次只改一台，保留另外的管理通道，重启后按下文逐条验证。

### ZeroTier 需要额外开端口吗

通常无需配置额外的公网端口映射。内嵌 Rust 通道有两层 UDP 地址。

- 网络内的地址由 ZeroTier 分配，`drivers.zerotier.listen_port` 是 Braid 在这个地址上收包的端口，范围为 1–65535。默认 7733，已有配置如 7734 可以继续用。多个通道使用不同的虚拟地址，可以填写相同端口号。若有成员间访问策略，请允许相应的网络内 UDP 流量。
- 首次启动由系统选择外层 UDP 端口。通道成功启动后，Braid 尝试在本机通道状态目录的 `udp.port` 记录该端口。它只含格式标记和端口号，不含身份、凭据或网络配置。进程重启时会优先尝试这个端口，以便沿用现有的回程。休眠仍会释放套接字。提示文件损坏、端口已占用时，系统会重新分配。根节点握手、身份查询或配置申请整轮超时后，同一进程的下一次启动也会尝试新端口。底层网络需要允许 UDP 出站和相应回包，严格的网络策略可能影响直连。[官方客户端的端口说明](https://docs.zerotier.com/routertips/)中提到的 9993 不用填到这里。见实现中的[外层绑定](../crates/braid-zt/src/lib.rs)和[网络内地址](../crates/braid-zt/src/transport.rs)。

### 验证具体通道

1. 两端确认设备在官方控制台在线且获准通信。查看「网络 → 通道」中的实际状态、分配的通道 IP 和重启提示。
2. 以已配对的 `nas` 为例，运行 `braid ping nas --count 3`，查看目标通道一行的实际回包。在「网络 → 连接质量」核对路径。只有 `fused` 成功时，只能判断至少有一条可用路径。
3. 对自己已知在监听的服务，例如 HTTPS，运行 `braid doctor --live --peer nas --port 443`。先确认对端有这个服务。应用端口失败时分开排查 TUN、应用监听和访问策略。
4. 需要提交问题时使用脱敏报告，详见[日志与诊断](DIAGNOSTICS.md)。请勿在 issue、聊天或 Agent 提示中附密钥、邀请码或完整配置。

## 文件配置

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

compact 版包含 Direct、NetBird 和 ZeroTier。cloud 版再加 Tailscale。embedded 完整版还包含 EasyTier 和 VNT。NetBird 由进程内 Rust 库实现。首次使用请用独立配置和有效 Setup Key 注册新节点，确认管理员审批与策略。身份保存在 netbird 状态目录的 rust-v1.key。保留密钥文件和状态目录。

支持登录、注册、策略同步、Signal、WebSocket Relay、IPv4 ICE 和 WireGuard。双方仍需能登录中继服务。已验证同一台 Linux 主机上两台独立设备身份的官方云注册、直连和双向通信。尚未验证跨运营商通信及官方客户端互通。对称 NAT 可能只能使用中继。没有 QUIC 或多中继切换。

## Linux 构建

在仓库根目录执行以下任一命令。

```sh
BRAID_CHANNELS=netbird bash bundle/build.sh
BRAID_CHANNELS=cloud bash bundle/build.sh
```

## 路径和验证

本地维护先用 `python3 tests/agent.py UB-PROVIDERS --json` 检查 NetBird 与 ZeroTier 库的离线行为。用 `UB-CORE` 验证三家接入表单对应的本机接口及密钥保存。详见[用例和前置条件](TESTING.md)。以下公网和注册测试需单独安排。

在 drivers.netbird.driver_config 中设置 ice_mode。auto 默认先允许中继，协商成功后切换直连。direct 禁止中继传输业务数据，但仍需中继服务完成初始化。relay 只通过中继传输数据。仅在独立配置中试用。

公网测试使用独立的 `~/.config/braid-test` 目录。`public_pair` 会注册两台设备，共用同一份 `netbird.key` 文件（权限 600）。在空目录首次运行时，需要专用测试网络、允许两次注册的短期 Setup Key 和两台测试设备之间的 UDP 7733 策略。测试保留身份，便于复测。获得授权后单独运行，结束后撤销测试密钥并清理不用的设备。两个测试客户端运行在同一台主机，跨运营商网络仍需另行验收。

```sh
cargo test --locked --release --manifest-path crates/braid-netbird/Cargo.toml -- --include-ignored --skip public_pair
cargo test --locked --release --manifest-path crates/braid-netbird/Cargo.toml --test public public_pair -- --ignored
cargo test --locked --release --manifest-path crates/braid-zt-wire/Cargo.toml
```

Linux 双 NAT 测试另需独立的参考服务。当前仓库不提供该服务及可复现的固定版本，未取得参考包时将此项标为 blocked。异地双机实测可直接使用 [UB-WAN](BENCHMARK.md)，它覆盖真实环境下的业务通信。将参考包里的 r9fixture 在独立目录中用 go build -buildvcs=false -o server . 构建。仅在隔离环境运行测试服务。测试脚本需要 sudo、iproute2、iptables、socat、Python 和 PyYAML。

```sh
bash bundle/test-nat.sh dist/braid-*-netbird /path/to/r9fixture/server
bash bundle/test-nat.sh dist/braid-*-netbird /path/to/r9fixture/server fallback
```

## ZeroTier 实验范围

Linux x86-64 版集成 Rust 通道。使用独立身份，直连 Planet、验证控制器签名和成员及地址证书、查询目标 IPv4 的节点身份并收发加密 UDP。只在专用测试配置中试用，勿让两个进程同时使用同一个 identity.secret。

本版使用内置公开 Planet 快照、协议版本 11、单段网络配置、受管 IPv4 和控制器签发的地址归属证书。只接受全部放行或标准 IPv4、ARP、IPv6 以太类型过滤规则。遇到不支持的配置拒绝启动。单个 UDP 载荷上限为 1380 字节。未实现任意自定义流规则、多段签名配置、IPv6 业务流量、完整以太网桥、动态 Planet 更新。

接收端支持 [ZeroTier 传输层分片](https://github.com/zerotier/ZeroTierOne/blob/1.16.2/node/Packet.hpp#L344-L368)。启动配置、续期和业务包共用相同的重组逻辑。同一来源地址、端口和报文编号的分片组装完成后才进行整包认证。每个接收器最多缓存 64 个未完成报文，每个报文最多 7 片、8192 字节，3 秒后过期。此功能不处理内层 IP 分片。

在 Linux 隔离环境验证了两个 Rust 通道间的收发，以及 Rust 通道与 ZeroTier One 1.16.2 虚拟网卡之间的双向 IPv4 UDP。运行 Braid 不需要安装官方程序。适配器只处理本机受管 IPv4 的地址解析，收到 ARP 也必须核验对端的地址证书。它不提供系统 ICMP 回显服务。跨运营商、私有网络和其他版本的适用性需要另验。

### 分辨启动超时和数据不通

1. 先在两台机器上执行 `braid components --json`。清单中缺少 `zerotier` 时，检查正在运行的进程实际加载的配置、构建包含的通道和 `drivers.zerotier`。只设置 `peers.<节点名>.underlay.zerotier` 不会启用本机通道。若设备另装了官方客户端，可用 `zerotier-cli info`、`listnetworks`、`listpeers` 检查同一网络。[官方状态说明](https://docs.zerotier.com/cli/)中的 `ONLINE` 反映根节点可达性。再核对网络为 `OK`、有受管 IPv4、实际流量走对应网卡。两套客户端各自使用独立身份。
2. `request 4 timed out` 表示等待根节点返回控制器身份超时。`request 11 timed out` 表示在时限内没有取得可用的网络配置。收到无法通过报文校验的回复也会超时，不能据此判定成员未获授权。启动时会回答根节点的认证握手，也会经已认证的根节点回答控制器的反向握手。快速换端口时，旧路径可能暂时有效，详见 [ZeroTier One 的路径选择](https://github.com/zerotier/ZeroTierOne/blob/1.16.2/node/Peer.cpp#L114-L155)。

   首选根节点的身份查询等候 1 秒仍未成功时，会同时向已握手的备用根节点查询。取得控制器身份后，Braid 在首次申请配置前就向控制器发送 HELLO，并在等待配置时并行核验备用根节点。只有返回相同控制器公钥的备用根节点才可接手配置请求。首轮等待 1 秒，整轮配置阶段在同一 UDP 套接字上最多发送 8 次请求，总等待约 27 秒。有效的延迟回复仍可被接受，明确拒绝会终止本轮申请。每次启动都重新验证签名配置和地址归属，不会用端口记录代替授权。

3. 若双方均已取得受管 IPv4，但 `braid status` 里没有对应的 ZeroTier 路径，检查对端地址。没有其他可用路径交换地址时，可以在已有配对记录的 `underlay.zerotier` 中填写对端内嵌通道的受管 IPv4 和监听端口。系统版客户端通常会分配到另一个地址。两端均运行后再测 `braid ping`，单看 ZeroTier 的结果，排除已跳过的休眠路径。官方以太网客户端需要通过 [ARP 多播组](https://github.com/zerotier/ZeroTierOne/blob/1.16.2/node/Switch.cpp#L354-L366)解析地址，验证时要覆盖两端分别先发起的情形。Braid 会向控制器和已认证的各根节点查询地址，再向根节点查询候选节点身份。不同根节点可能认识不同的对端，因此各对端可以使用不同的中继。每个查询回复都需要匹配请求来源和序号，拿到候选节点身份后仍须验证成员资格和地址归属。同一待解析地址的查询间隔至少 3 秒。在仅中继模式下，通道也会忽略对端的直连握手，避免对端选用无法收包的路径。
4. 若通道已上线但空闲后延迟升高，分别在两端检查 `braid status --json` 的 ZeroTier 路径。集成驱动的 `relay` 反映近期已认证入站数据的中继标记，两端可能不同。状态里的 RTT 是平滑值，可能暂时保留上次中继的高延迟。用 `braid ping` 的 `zerotier/` 行复核本轮往返延迟，单独记录回复数。

   默认模式下，已验证的直连约 2 秒没有收到有效直连数据时会用同一 UDP 套接字发送 ECHO。没有收到有效入站数据或匹配的直连应答，旧路径在 5 秒后失效，业务回退中继。驱动会间隔重试上次验证过的地址，在最后一次确认后的第 20 秒停止这组重试。后续仍可通过正常发现重新打洞。仅中继模式不发送直连探测。
5. 若通道启动后又重试，记录代次、间隔和最近一次错误。Rust 通道自上次接受签名配置约 90 秒后开始申请续期，每 10 秒重试，接受本轮内先前请求的延迟响应。150 秒内仍未取得有效续期就会关闭该通道并报告 `ZeroTier controller refresh timed out`。控制器明确拒绝、配置校验失败、受管地址变化各有单独的错误信息。单凭重试间隔无法确认原因。
5. 在隔离环境运行[官方客户端互通、配置续期和到期测试](TESTING.md#zerotier-官方实现对照)，无需访问 Central。分享结果时只提供版本、状态、时间和计数。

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
cargo test --locked --release --manifest-path crates/braid-zt/Cargo.toml --lib live_gather -- --ignored --nocapture
ZT_FORCE_RELAY=1 cargo test --locked --release --manifest-path crates/braid-zt/Cargo.toml --lib live_data -- --ignored --nocapture
python3 bundle/test-zerotier.py dist/braid-*-cloud "$IP_A" "$IP_B"
```

IP_A 和 IP_B 使用第一条命令返回的两个受管 IPv4。最后一条命令要求 Python、PyYAML 和 Linux /proc。脚本在临时配置中仅启用 ZeroTier，验证两个方向各三次应答并检查进程映射。
