> 历史设计草案。当前运行方式和通道范围以 [CHANNEL_PROFILES.md](CHANNEL_PROFILES.md) 及 [CLOUD.md](CLOUD.md) 为准。

# Braid 设计文档 v3

> **Braid**：把多股绳编成一根，任何一股断了，绳子还在。
> 把 Tailscale / NetBird / EasyTier / VNT / ZeroTier 的免费网络（外加局域网 / 公网 IPv6 直连）当作可替换的底层通道，在端侧用 **Rust 核心 + 多语言用户态 Sidecar** 编成一张**统一单 IP、保留真实源地址、切换不掉线**的私有网络。不自建服务器，面向 Linux / macOS / Windows 电脑和服务器。

## 0. 已确定的决定

| 项 | 决定 |
| :--- | :--- |
| 项目名与仓库 | **Braid**，独立仓库 `~/code/braid` |
| 技术栈 | **Rust 核心**（`braid` 主程序 + `braid-et`/`braid-vnt`/`braid-zt`）+ **Go Sidecar**（`braid-ts`/`braid-nb`） |
| 统一网段 | `10.173.0.0/16`，每台机器唯一固定 IP；域名 `<节点>.braid.internal` |
| 支持通道 | **Direct（局域网 / IPv6）**、**Tailscale**、**NetBird**、**EasyTier**、**VNT**、**ZeroTier**（配置按需启停） |
| 数据面架构 | **L3 数据包级多路复用 + 小包/ICMP 双发位图去重**（主力走 UDP，支持 TCP 应急兜底） |
| 连续性目标 | **SSH 和 ping 切换不断线**，且对端服务直接看到真实 Braid IP（`10.173.0.x`） |
| 组件管理 | 全部引擎统一收归 Braid 目录管理、锁定版本与哈希，不在系统里另装各家客户端，一条命令卸载清干净 |

选 `10.173.0.0/16` 的原因：避开 Tailscale / NetBird 的 `100.64.0.0/10`、ZeroTier 常用的 `10.147`、Kubernetes kubespray 的 `10.233`、Podman 的 `10.88`/`10.89`、Parallels 的 `10.211`、Docker 的 `172.17–31`。启动时自动检测与本机已有路由网段的冲突，冲突则拒绝启动并提示修改。

---

## 1. 总体架构

```mermaid
flowchart TB
    subgraph Host["一台主机（以 laptop 为例）"]
        App["应用：ssh / ping / RDP / SMB / 数据库 / 浏览器"]
        Hosts["主机名解析：托管 hosts 区块 / 可选 Split DNS"]
        TUN["braid0（10.173.0.20/16，MTU 1200，系统唯一新增网卡）"]
        subgraph Core["braid daemon（Rust 系统服务）"]
            TunIO["TUN 收发与 TCP MSS Clamping"]
            Crypto["Noise 会话加密与 64-bit 包号 / 2048-bit 去重位图"]
            Router["多路选路：主力单发 + ICMP/小包 Top-2 双发"]
            Prober["自适应探测器（活跃高频 / 空闲低频）"]
            Mem["成员表、防冲突仲裁与地址簿"]
            Comp["组件仓管理器：校验、拉起、保活、热替换"]
            API["本地控制 API（CLI / Web UI）"]
        end
        subgraph GoSidecars["Go Sidecar（纯用户态，各自独立 go.mod）"]
            TS["braid-ts（tsnet UDP）"]
            NB["braid-nb（NetBird embed UDP）"]
        end
        subgraph RustSidecars["Rust Sidecar（纯用户态）"]
            ET["braid-et（内嵌 easytier-core）"]
            VNT["braid-vnt（内嵌 vnt / vn-link）"]
            ZT["braid-zt（官方 libzt Rust 绑定）"]
        end
        Direct["Direct（Rust 原生 UDP：局域网 / 公网 IPv6）"]
    end

    App --> Hosts
    App --> TUN --> TunIO --> Crypto --> Router
    Prober --> Router
    Router -->|"控制: Unix Socket/Named Pipe；数据: 127.0.0.1 UDP"| TS & NB & ET & VNT & ZT
    Router --> Direct
    Comp -.->|"统一目录与生命周期管理"| TS & NB & ET & VNT & ZT
    TS & NB & ET & VNT & ZT & Direct ==>|"六条独立通道"| Peer["对端 braid daemon"]
```

四个核心架构决定：

1. **为什么是 Rust 核心 + Go/Rust Sidecars**：
   - `braid` 核心用 **Rust**：数据包热路径零 GC 停顿、内存占用极低（~10MB 级）、`tun-rs` 跨三平台稳定。
   - **每个引擎用其原生语言封装**：Tailscale / NetBird 官方只有 Go 嵌入库，写 ~200 行薄 Go Sidecar，且独立 `go.mod` 避开 gVisor 依赖冲突；EasyTier / VNT 本身是 Rust，ZeroTier 的 `libzt` 有官方 Rust 绑定，用 Rust 写 Sidecar 零 awkward FFI，还能直接挂接 EasyTier 内部包通道。
   - 进程隔离保证单个引擎崩溃或内存泄漏不会拖垮 Braid 和其它通道。
2. **所有引擎跑在纯用户态，本机只多一张 `braid0`**：底层通道均不建系统网卡、不改路由表、不抢 DNS。Tailscale 和 NetBird 同用 `100.64.0.0/10` 也互不干扰。
3. **为什么从 v2 的 L4 netstack 续传改为 L3 数据包级多路复用**：
   - 不需要在用户态重造 TCP 协议栈和流续传协议，彻底避免 TCP 半关闭（`FIN`）、`RST`、队头阻塞和双层流控死锁。
   - 服务端直接看到真实源 IP（`10.173.0.20`），消除 v2 中所有入站流量变成 `127.0.0.1` 导致的回环提权风险和 Windows SMB 兼容问题。
   - 去掉外层 `quic-go`，消除 QUIC Initial 包（≥1200B）在 WireGuard 1280 MTU 下的临界握手失败风险，代码量减少约 60%。
4. **为什么组件仓不用 `go:embed` 单文件自解压**：未签名程序在运行时往系统目录释放多个 `.exe`/`.dll` 极易被 Windows Defender 误报为木马释放器；改用**自包含目录归档 + manifest 校验**，依然零系统散落、一键清干净，同时规避杀软拦截、加速构建、支持单组件独立更新。

---

## 2. 通道驱动与 Sidecar 协议

### 2.1 六条通道实现方式

| 通道 | 组件 | 语言 | 用户态无 TUN 实现 | 承载方式 | 账号与额度说明 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Direct** | 内置 | Rust | 原生 `tokio::net::UdpSocket`（局域网 / 公网 IPv6） | 原生 UDP | 零依赖，同内网或双端 IPv6 直连跑满带宽 |
| **Tailscale** | `braid-ts` | Go | `tailscale.com/tsnet`，`ListenPacket("udp", "<ts-ip>:<port>")` | UDP（底层自动兼容 DERP） | Auth Key 最长 90 天；需在后台关闭设备 180 天 Key Expiry |
| **NetBird** | `braid-nb` | Go | `netbird/client/embed`，`ListenUDP` / `DialContext("udp")` | UDP | Setup Key 支持自定义有效期 |
| **EasyTier** | `braid-et` | Rust | 直接内嵌 `easytier-core` 挂接内部包/UDP 管道（备选：受控单子网网卡） | UDP（备选 TCP 帧） | 免账号，网络名 + 密钥，配多个公共节点；国内打洞强 |
| **VNT** | `braid-vnt` | Rust | 内嵌 `vnt` 或封装 `vn-link` 免 TUN 模式 | UDP | 免账号（自定义组网 Token），国内打洞强 |
| **ZeroTier** | `braid-zt` | Rust | 官方 `libzt`（lwIP 用户态 `SOCK_DGRAM`） | UDP | 复用你的旧 ZeroTier 账号与 `network_id`（新设备需在 Central 网页点一次 Authorize） |

> [!TIP]
> 5 个引擎同时常驻在 512MB–1GB 小内存 VPS 上会占约 200–350MB 内存。Braid 支持按节点配置**启用子集**（例如小内存服务器只开 `direct + easytier + tailscale`），第 3 阶段还将支持**备用通道按需唤醒**。

### 2.2 Sidecar 双平面本地协议

为了兼顾控制清晰度和数据面低延迟，Sidecar 与 `braid` 核心之间拆成**控制面**和**数据面**：

- **控制面**：本地流式 socket（Linux/macOS：Unix Domain Socket；Windows：Named Pipe），放在仅服务账号可读的 `sock/` 目录（权限 `0700`）。运行 JSON-RPC：
  - `Start { config, data_addr, auth_token }`：通过控制面传凭据，绝不出现在命令行参数（防 `ps` 泄露）。
  - `Status -> { self_ip, online, version }`
  - `Peers -> [{ underlay_ip, hostname, path: "direct"|"relay", rtt_ms? }]`
  - `Events`：服务端主动推送上线、下线、直连/中继路径变化。
- **数据面（高吞吐、零分帧粘包）**：
  - `braid` 与 Sidecar 各在 `127.0.0.1` 绑定一个随机临时 UDP 端口，通过控制面交换端口和 128-bit 随机 `ipc_token`。
  - 每个本地 UDP 报文格式：`[ipc_token(16B) | flags(1B) | peer_underlay_ip(4B/16B) | peer_port(2B) | payload]`。
  - **为什么用回环 UDP 而不是 Unix Stream Socket 传包**：天然保留数据包边界、免去流式分帧和拷贝开销、三平台（含 Windows）代码完全一致。
- **TCP 应急承载（仅当某通道被防火墙封 UDP 或不支持 UDP 时启用）**：Sidecar 额外支持 `DialTCP` / `AcceptTCP` 控制流，将 Braid 帧做 `2-byte length prefix` 转发；选路打分时对其施加高额惩罚分，仅作为所有 UDP 通道全挂时的兜底。

---

## 3. 数据面：L3 多路复用、去重与不掉线机制

### 3.1 数据流与故障切换时序

```mermaid
sequenceDiagram
    participant App as laptop 内核 TCP / ping
    participant LA as laptop braid (10.173.0.20)
    participant U1 as Link 1: EasyTier (UDP)
    participant U2 as Link 2: Tailscale (UDP)
    participant LB as nas braid (10.173.0.10)
    participant Svc as nas sshd (真实看到 10.173.0.20)

    App->>LA: IP 包（SSH 敲键 / ICMP Echo），经 braid0
    LA->>LA: 分配 seq=1042，AEAD 加密；判定为小包/ICMP → Top-2 双发
    par 双发到最优两条 Link
        LA->>U1: Frame(seq=1042)
        LA->>U2: Frame(seq=1042)
    end
    U1->>LB: 先到达，seq=1042 通过滑动位图
    LB->>Svc: 写入 nas braid0（源 IP 10.173.0.20）
    U2->>LB: 后到达，位图检测 seq=1042 已收 → 静默丢弃

    Note over U1: EasyTier 公共节点突然抽风断连
    App->>LA: 下一个 SSH 敲键 / ping 包 (seq=1043)
    LA->>U1: Frame(seq=1043)（丢弃）
    LA->>U2: Frame(seq=1043)（正常到达）
    U2->>LB: 通过位图 → 写入 nas braid0，0 丢包、0 卡顿

    Note over LA: 心跳超时 (<500ms)，Link 1 标记 Suspect/Down
    LA->>LA: 切换主路到 Link 2，备路补位 Link 3（NetBird）
    App->>LA: scp 大包 (seq=1044) → 单发走 Link 2，SSH 与 scp 全程不断
```

### 3.2 极简帧格式与加密（类 WireGuard 设计）

所有通道上传输的 Braid 报文统一使用端到端认证加密（即使底层通道本身已加密，Braid 层依然做独立端到端加密，防止公共网络名撞车或中继窃听）：

- **密钥协商**：每节点一对长期 Ed25519 身份密钥（签名认证）+ 临时 X25519（Noise_IK 或简化 ECDH 握手）生成对称会话密钥，每 2 小时自动轮换。
- **数据帧头（共 32 字节开销）**：
  ```text
  [version+type (1B)]  0x01=Data, 0x02=ProbeReq, 0x03=ProbeResp, 0x04=Control(Gossip)
  [session_id   (4B)]  对端会话标识
  [link_epoch   (3B)]  发送端链路轮次（辅助诊断）
  [seq          (8B)]  单调递增 64-bit 包序号（同时作为 AEAD Nonce）
  [ciphertext   (NB)]  加密后的原始 IPv4 数据包
  [aead_tag    (16B)]  ChaCha20-Poly1305 认证标签
  ```
- **去重与防重放**：每个对端会话维护一个 **2048-bit 滑动位图窗口**（WireGuard 标准做法，约 256 字节内存）。任一 Link 收到有效帧后检查 `seq`：
  - 已在位图中出现（双发重复包或网络重放）→ 直接丢弃；
  - 新包 → 置位并立刻写入 `braid0` TUN。

### 3.3 SSH 与 ping 不掉线的具体策略

| 流量类型 | 识别规则（纯 L3/L4 包头判断，零状态机） | 发送策略 | 效果 |
| :--- | :--- | :--- | :--- |
| **ICMP（`ping`）** | `proto == 1` | Top-2 活跃 Link 同时双发 | 单通道秒断时 **0 丢包**，返回的是最快通道的真实端到端 RTT；对端真挂时如实超时 |
| **TCP 控制包** | `SYN` / `FIN` / `RST` / 纯 `ACK` | Top-2 Link 双发（带每秒令牌桶限流） | 建连、挥手与确认不受单通道抖动影响 |
| **交互小包（SSH 敲键等）** | 负载 `≤ 512 B` 且**该对端单方向**最近 1 秒速率 `< 128 KiB/s` | Top-2 Link 双发，**前提：备路 RTT 与主路差值 < 150ms 且备路非拥塞** | SSH 敲命令、小查询 **0 卡顿不断线**，且不会把慢速海外中继塞爆 |
| **大流量（`scp` / SMB / 视频）** | 大包或单方向速率 `≥ 128 KiB/s` | 主路单发；主路 Suspect 时立即切到下一条 Link | 内核 TCP 自动重传 1–2 个在途包，停顿 **< 1 秒**，连接不断 |

> [!NOTE]
> **与 v2 方案的诚实边界对比**：
> - 任意单通道或多通道故障，只要**至少剩 1 条通道可用**，SSH、ping、scp 全程不断。
> - 如果**所有通道同时全断**：空闲 SSH 不会断（直到 TCP Keepalive 超时）；正在疯狂传数据的活跃连接受 OS 内核 TCP 重传窗口限制（macOS/Windows 约 1–2 分钟，Linux 默认约 15 分钟），超过后断开。实际使用中 5–6 家独立服务同时全断超过 1 分钟的概率极低，换来的是简单可靠得多的核心架构。

### 3.4 MTU 与 TCP MSS Clamping

- 底层 WireGuard（Tailscale / NetBird）默认 MTU 1280，扣除 IP(20/40) + UDP(8) + Braid 帧头(32) 后，安全净荷约为 **1200 字节**。
- `braid0` 默认 MTU 设为 **1200**（纯 IPv4 完全合法，最小规范为 576）。
- `braid` 在写入/读出 `braid0` 时对 TCP `SYN` 包执行 **TCP MSS Clamping（钳位至 1160）**，避免跨运营商 PPPoE 或多层封装导致的黑洞分片。

---

## 4. 链路状态机、自适应探测与选路

### 4.1 并发建连防冲突（Glare 仲裁）

当 A 和 B 在某条通道同时发现对方并同时发起握手时：
- **确定性主从规则**：比较双方 Ed25519 公钥字典序，**公钥大的一方作为主动发起方（Initiator）**，小的一方作为被动响应方（Responder）。
- 若因网络状态不同步导致双边都发起了握手，较小公钥方收到较大公钥方的合法握手时无条件接受并丢弃自己未完成的出站尝试，避免重复会话或互相踢线。

### 4.2 Link 状态机与自适应探测

```mermaid
stateDiagram-v2
    [*] --> Idle: 发现对端地址
    Idle --> Handshaking: 有流量或首次探测
    Handshaking --> Up: Noise 握手成功
    Handshaking --> Down: 握手超时

    state Up {
        [*] --> ActiveProbe: 近 5 分钟有数据流量（每 400ms 探测）
        ActiveProbe --> IdleProbe: 连续 5 分钟无流量（降频至 20s 保活）
        IdleProbe --> ActiveProbe: 收到或发出任意数据包（立刻升频）
    }

    Up --> Suspect: 连续 2 次探测超时或超过 max(3×RTT, 500ms)
    Suspect --> Up: 连续 5 次探测恢复正常
    Suspect --> Down: 连续 5 次探测失败或 Sidecar 报告离线
    Down --> Handshaking: 指数退避重连（1s 起，上限 60s）
```

**为什么要做自适应探测**：避免 20 台机器 × 5 通道 = 100 条 Link 在空闲时产生 $O(N^2)$ 的高频心跳噪音，减少免费中继节点限流风险和笔记本耗电。

### 4.3 选路打分

每条 `Up` 状态的 Link 维护最近 30 次探测样本：

```text
cost = RTT_ewma × (1 + 5 × loss_rate) + relay_penalty + tcp_penalty + jitter_penalty
```

- `relay_penalty`：Sidecar 报告为中继路径（DERP / NetBird Relay / EasyTier 中转）时加 **+30ms**；Direct 通道为 **0ms**。
- `tcp_penalty`：仅走应急 TCP 承载的 Link 加 **+100ms**，确保有任意可用 UDP 通道时绝不走 TCP-over-TCP。
- **防抖（Hysteresis）**：主路正常时，只有新 Link 的 `cost` 比当前低 **15%** 以上且持续 **3 轮**才平滑切换；当前主路进入 `Suspect`/`Down` 时**立刻零等待切换**。
- 支持按节点配置优先通道列表或禁用通道（例如指定某节点优先 `direct > easytier > vnt > tailscale`）。

---

## 5. 地址、主机名解析与无服务器成员管理

### 5.1 地址与三平台主机名解析

```text
nas.braid.internal  →  10.173.0.10  →  direct    192.168.1.10:7733, [240e:...]:7733
                                       easytier  10.174.0.10:7733
                                       vnt       10.175.0.10:7733
                                       tailscale 100.101.2.3:7733
                                       netbird   100.92.7.1:7733
                                       zerotier  10.147.17.10:7733
```

针对国内服务器环境差异（大量 Linux 最小化安装没有 `systemd-resolved`），主机名解析采用**分层兜底**：

1. **默认通用方案（零侵入、全平台 100% 可用）**：`braid` 自动维护系统 hosts 文件中的专属区块（`# BEGIN BRAID MANAGED` … `# END BRAID MANAGED`），把当前所有成员的 `<name>.braid.internal` 与短名映射写入。对于个人/小团队（≤50 台固定 IP），不劫持任何外部 DNS，最稳。
2. **可选 Split DNS 模式**：需泛域名或动态解析时开启，Braid 在 `10.173.0.53` 启动内嵌 DNS：
   - Linux：自动检测 `systemd-resolved`（`resolvectl`）→ `NetworkManager` → 回退托管 `/etc/hosts`；
   - macOS：写 `/etc/resolver/braid.internal`；
   - Windows：NRPT 规则（`Add-DnsClientNrptRule -Namespace ".braid.internal"`）。

### 5.2 无服务器成员管理（第 2 阶段；MVP 先用静态节点表）

```mermaid
flowchart LR
    Admin["管理员离线密钥（首台机器生成）"] -->|"签名"| Ticket["短时一次性邀请票据（节点名、Overlay IP、节点公钥约束）"]
    Ticket --> Node["新节点：生成本地 Ed25519 密钥，向网络自证身份"]
    Node -->|"自签名地址记录（版本号递增）"| Book["地址簿（全通道最新 IP 映射）"]
    Admin -->|"签名"| Revoke["吊销列表与网络策略"]
    Book <-->|"经任意通畅通道做 Gossip"| Peers["其它在线节点"]
    Revoke <-->|"Gossip 广播"| Peers
```

- **凭据安全分离**：
  - 邀请票据默认设短有效期（如 24 小时），打包的入网凭据尽量使用**一次性/可回收密钥**；
  - 明确提醒各家控制面的长期运维项：Tailscale Auth Key 最长 90 天（已加入设备需在后台关闭 180 天 Key Expiry）；ZeroTier 私有网络新设备需在 Central 网页点一次 Authorize；
  - `braid revoke <节点>` 立即通过 Gossip 吊销该节点的 Braid 公钥（瞬间阻断一切 Braid 通信），同时在终端输出清单提示你顺手去各家后台删设备。
- **发现与同步**：每个 Sidecar 定时上报其可见的同网段对端 IP，Braid 尝试 Noise 握手，公钥不在成员表内直接静音丢弃；任一通道握手成功后即通过 `type=0x04` 控制帧做 Gossip 交换，全网同步所有通道的最新地址。支持将加密地址簿快照推至私有 Git / WebDAV 做全网冷启动兜底。

---

## 6. 组件仓：统一管理、不散落、不触发杀软

### 6.1 目标与发布形态

- **不在系统里安装任何第三方组网客户端**，所有引擎二进制、配置、身份状态、日志全部收归 Braid 根目录。
- **放弃 `go:embed` 单文件自解压**，改为**自包含发布包（`braid-<ver>-<os>-<arch>.tar.zst` / `.zip`）+ `manifest.yaml` 强哈希校验**：
  - 规避 Windows Defender 对自释放 `.exe`/`.dll` 的木马误报；
  - 升级主程序无需每次重打包 100MB+ 引擎，支持单独替换或热修某一个损坏的 Sidecar；
  - 依然保证**一键安装、单一目录收口、`braid uninstall --purge` 彻底清零**。

### 6.2 构建与打包流水线

```mermaid
flowchart LR
    M["bundle/manifest.yaml（锁定各组件版本与 SHA-256）"] --> C1["编译 Rust 核心 braid + braid-et/vnt/zt"]
    M --> C2["编译 Go Sidecar（独立 go.mod）：braid-ts、braid-nb"]
    M --> C3["拉取并校验平台运行依赖（Windows wintun.dll）"]
    C1 & C2 & C3 --> Pkg["组装自包含目录并生成签名校验清单"]
    Pkg --> Out["产物：braid-ver-os-arch.tar.zst / .zip"]
```

- 目标平台：`linux/amd64`、`linux/arm64`、`darwin/arm64`、`darwin/amd64`、`windows/amd64`。
- `braid-zt` 的 C/C++（`libzt`）交叉编译在 CI 里用各平台原生 runner（GitHub Actions Linux / macOS / Windows runner）完成，避免脆弱的本地交叉编译工具链。

### 6.3 运行期统一目录

| 平台 | 根目录 |
| :--- | :--- |
| Linux | `/var/lib/braid`（或便携模式下的 `./braid-data`） |
| macOS | `/Library/Application Support/Braid` |
| Windows | `%ProgramData%\Braid` |

```text
<根目录>/
  bin/                                   braid 主程序及所有受管 Sidecar（只读，启动必校验 SHA-256）
    braid
    braid-ts / braid-nb / braid-et / braid-vnt / braid-zt
    wintun.dll                           仅 Windows
  manifest.lock                          各组件版本、哈希与上一版本回滚记录
  state/<组件>/                          各引擎隔离的状态目录（tsnet、netbird、zerotier 身份文件等）
  sock/                                  控制面 socket（权限 0700）
  logs/<组件>.log                        按大小轮转日志
  braid.yaml  identity.key  peers/
```

### 6.4 安装、防火墙与卸载

`braid install` 统一处理系统集成（跨平台抽象层）：
- **系统服务**：Linux `systemd`、macOS `launchd`、Windows Service。
- **防火墙自动配置（关键）**：
  - **Windows**：自动将 `braid0` 网卡网络类别设为 `Private` 并放行 `10.173.0.0/16` 入站规则（否则 Windows 默认把新 TUN 当“公用网络”拦截所有入站包括 `ping`）。
  - **Linux / macOS**：检测 `ufw` / `firewalld` / `pf` 状态，提示或按配置添加 `braid0` 放行规则。
- **一键清理**：`braid uninstall` 停止服务、撤回 hosts 区块 / DNS 规则、删防火墙规则和 `braid0`；加 `--purge` 连同 `<根目录>` 一并清除。

---

## 7. 管理面与配置

### 7.1 CLI 命令

| 命令 | 作用 |
| :--- | :--- |
| `braid status` | 节点 × 通道矩阵：每格显示 RTT、丢包、直连/中继、当前是否主路/双发备路 |
| `braid ping <节点>` | 分别测每条通道 + 测走 Braid 融合链路的真实延迟与丢包 |
| `braid events` | 切换事件时间线（故障发现耗时、切换前后通道、触发原因） |
| `braid components` | 查看各 Sidecar 版本、SHA-256、PID、内存占用、启停状态 |
| `braid components logs <组件>` | 查看单个引擎的独立日志 |
| `braid components override <组件> --file <路径>` | 校验后临时替换单个引擎做热修，`--reset` 回滚 |
| `braid install` / `braid uninstall [--purge]` | 一键装卸系统服务、防火墙与解析规则 |
| `braid invite` / `braid join` / `braid revoke` | 第 2 阶段成员管理 |

### 7.2 配置示例（`braid.yaml`）

```yaml
node: laptop
overlay:
  cidr: 10.173.0.0/16
  ip: 10.173.0.20
  mtu: 1200
  hosts_sync: true        # 默认托管 hosts 区块
  split_dns: false        # 可选开启内嵌 DNS

drivers:
  direct:
    enabled: true
    listen: "[::]:7733"
  tailscale:
    enabled: true
    auth_key_file: secrets/ts.key
  netbird:
    enabled: true
    setup_key_file: secrets/nb.key
  easytier:
    enabled: true
    network_name: braid-home
    secret_file: secrets/et.key
    ip: 10.174.0.20
    peers: ["tcp://public.easytier.cn:11010"]
  vnt:
    enabled: true
    token_file: secrets/vnt.token
    ip: 10.175.0.20
  zerotier:
    enabled: true
    network_id: "8056c2e21c000001"

routing:
  hysteresis: 0.15
  dup_small_bytes: 512
  dup_rate_limit: 128KiB/s
  dup_max_rtt_diff: 150ms
  prefer:
    nas: [direct, easytier, vnt, tailscale, netbird, zerotier]

peers:
  nas:
    ip: 10.173.0.10
    pubkey: "ed25519:..."
    static_direct: ["192.168.1.10:7733"]
```

---

## 8. 仓库结构（Rust Workspace + 独立 Go Sidecar 模块）

```text
braid/
  Cargo.toml                     # Rust workspace
  crates/
    braid-proto/                 # Sidecar JSON-RPC 协议、本地 UDP 封包头、线协议帧定义
    braid-core/                  # TUN (tun-rs)、Noise 加密、去重位图、多路选路、自适应探测
    braid-cli/                   # 主二进制 braid（daemon + CLI + 组件仓管理 + 系统安装卸载）
    braid-et/                    # Rust Sidecar：内嵌 easytier-core
    braid-vnt/                   # Rust Sidecar：内嵌 vnt / vn-link
    braid-zt/                    # Rust Sidecar：官方 libzt Rust 绑定
  sidecars/
    braid-ts/                    # 独立 go.mod：tsnet UDP Sidecar
    braid-nb/                    # 独立 go.mod：netbird client/embed UDP Sidecar
  bundle/
    manifest.yaml                # 组件版本与 SHA-256 锁定清单
    build.sh / .github/workflows # 三平台原生构建打包流水线
  lab/                           # Linux netns + iptables + tc 故障注入测试场
```

---

## 9. 分阶段路线（拆小闭环，尽快用上）

| 阶段 | 内容 | 验收标准 |
| :--- | :--- | :--- |
| **0 能力验证（约 1 周）** | 逐一做出 5 个 Sidecar 的最小 UDP 收发原型，在你的真实国内宽带矩阵上实测 | 产出通道能力表：确认 `easytier-core` Rust 内嵌包通道、`vnt` 免 TUN 双向 UDP、`libzt` 三平台构建、`tsnet` 与 `netbird` UDP 稳定性与中继延迟 |
| **1a MVP-1：核心跑通（Linux / macOS）** | Rust 核心 `braid`（`braid0` TUN、Noise 加密、位图去重、小包/ICMP 双发、自适应探测、防冲突仲裁、托管 hosts）+ **Direct + `braid-ts` + `braid-nb`**；静态节点表 | 两台机器同时跑 `ping -i 0.2`、交互 SSH、`scp` 大文件，随机杀掉或防火墙封掉通道：**ping 0 丢包，SSH 不断，scp 停顿 < 1 秒，对端 `sshd` 日志显示真实 IP `10.173.0.x`** |
| **1b MVP-2：全通道 + Windows + 组件仓** | 接入 **`braid-et` + `braid-vnt` + `braid-zt`**；Windows `wintun` 与防火墙自动配置；三平台系统服务；自包含目录打包、`manifest.lock` 校验与 `braid install/uninstall/components` | Linux / macOS / Windows 任选两台互通，四/五条免费通道任意故障自动切走且全部文件收口在单一目录 |
| **2 成员管理与面板** | 管理员密钥、短时邀请票据、Gossip 地址簿与吊销广播、私有 Git/WebDAV 冷启动备份、可选 Split DNS、Web UI（`127.0.0.1:7734`） | 新机器执行 `braid join <票据>` 完成入网并自动发现所有通道地址 |
| **3 增强** | 借公共 STUN + 现有通道做信令的 Braid 自有直连打洞；备用通道懒启动/按需唤醒（省内存）；按标签的 L3/L4 防火墙 ACL | 闲置时低内存运行；满足条件的双端跳过第三方中继直连 |

**测试策略**：`lab/` 使用 Linux network namespace + iptables 模拟对称/锥形 NAT，`tc netem` 注入 10%–50% 丢包、高抖动和彻底断网，自动杀进程验证零丢包和切换耗时；加密帧解析、滑动位图和 MSS Clamping 配合单元测试与模糊测试。

---

## 10. 风险与第 0 阶段验证清单

| 项 | 风险 | 第 0 阶段验证目标与备选方案 |
| :--- | :--- | :--- |
| EasyTier Rust 内嵌 | 上游 crate 内部 API 随版本变动；是否能无 TUN 直接收发虚拟包需验证 | 锁定 Git commit 哈希验证 `NetworkInstance` 钩子；若变动太大，备选为受控单子网 TUN 模式（`10.174.0.0/24`） |
| VNT 免 TUN 双向 UDP | `vn-link` / `vnt` 库在双端无 TUN 下是否支持双向 UDP 收发需验证 | 不支持则按与 EasyTier 同样的隔离方式处理，或以 TCP 应急承载接入 |
| `libzt` 三平台构建 | 底层依赖 C/C++ 和 lwIP，Windows / macOS 静态编译可能踩环境坑 | 先在 CI 原生 runner 跑通构建；若维护成本过高，先作为可选组件，主力用 Direct + EasyTier + VNT + Tailscale + NetBird |
| NetBird `client/embed` UDP 稳定性 | API 较新，长时间高包频传输可能有边界 bug | 第 0 阶段做连续压测与断网重连测试 |
| Tailscale / ZeroTier 运营限制 | Tailscale Auth Key 90 天过期 + 设备 180 天过期；ZeroTier 需网页手工 Authorize | CLI 状态页主动告警即将过期密钥，文档给出一次性关闭 Key Expiry 指引 |
| 严苛公司网封 UDP | 直连及部分通道 UDP 不可用 | 自动退回通道内置 TCP 中继（如 DERP）或 Braid TCP 应急承载 |
| 许可证 | 各上游引擎许可证各异（MIT / BSD / Apache / BSL / AGPL 等） | 个人自用无妨；若将来公开发布打包产物，需先核对各上游许可证兼容性 |

---

## 11. 下一步

确认 v3 后，在 `~/code/braid` 初始化 Rust + Go 混合仓库，直接进入 **第 0 阶段**：先做 `braid-proto` 协议定义以及五个引擎的最小用户态 UDP 收发原型，逐个测出你的宽带环境下的真实通道能力表。
