# Braid Benchmark · 异地双机验收与单机回归

[开发计划](DEVELOPMENT_PLAN.md) · [完整用例表](TESTING.md) · [构建依赖](BUILD.md) · [双机脚本](../tests/wan.py) · [单机入口](../tests/agent.py)

**实网验收用两台异地电脑。** Windows 发起业务连接，Linux 提供一次性回显服务。两台机器可以互换角色。两端走各自的上网出口，共用 Braid 虚拟网。测真实通道时无需第三台服务器，也无需在公网开放测试端口。要重现精确的断路时刻，另用下文的 Linux 隔离实验。

## 异地双机验收

### 准备两个测试节点

1. 在自有或获准测试的 Windows、Linux 机器上运行相同版本的 Braid 和 [wan.py](../tests/wan.py)。脚本只依赖 Python 3 标准库，可单独复制。按[接入指南](CLOUD.md)核对各平台构建和服务权限。先用 Direct 打通，再逐一测试已获授权的通道。未支持的平台或未注册的服务分别记录为待验。
2. 为两端准备独立的测试身份和已配对的配置。用有系统 TUN 权限的终端启动测试实例，在原有 `braid up --config <测试配置路径>` 命令上加 `--read-api 127.0.0.1:7747`。保留系统 TUN。不要让多个进程同时占用同一份配置、身份、端口或网段。`braid desktop` 不会启动[只读 API](API_V1.md)，只在信任本机用户的环境启用它，测试结束后关闭。
3. 在两端确认对方已在线，虚拟网段与现有网络不重叠，系统到对端的路由经 Braid 网卡。测试地址取自 Braid 设备页。脚本只接受 RFC 1918 私网 IPv4，拒绝公网地址、主机名、未配对设备及本机地址。服务端只在本机虚拟 IP 的 TCP 18273 接受一次连接，检查来源是否为指定对端。若系统防火墙阻止连接，仅在获准的测试策略内放行这对虚拟地址和该端口。无需公网端口转发。
4. 核实两地实际使用的出口没有被统一的上游 VPN 汇聚。只记录网络类型，运营商是否相同、是否共用出口无法确定时填“未知”。异地两台设备只代表一个网络组合。

### 跑一轮 UB-WAN

下面假设 Windows 虚拟 IP 为 `10.173.0.1`，Linux 为 `10.173.0.2`。每条命令最后的地址填写**对端**虚拟 IP。运行目录为源码根目录，若只复制了脚本请调整路径。

先在 Linux 上启动服务，看到 `Ready` 后再启动 Windows 端。

```bash
python3 -B tests/wan.py serve 10.173.0.1
```

在 Windows PowerShell 里运行客户端。未安装 Python 启动器时，可将 `py -3` 换成指向 Python 3 的 `python`。

```powershell
py -3 -B tests/wan.py measure 10.173.0.2
```

双方各输出一行脱敏 JSON，进度写入标准错误。两端都应为 `status=passed`、`samples=120`。一次连接依次传 120 帧，每帧 16 KiB，核对帧序号和全部字节，客户端帧间等待 250 ms。通常至少 30 秒。服务端等连接最多 120 秒，客户端建连限 15 秒，每帧交换限 15 秒，整段数据交换限 120 秒。收发结束后服务端再等待对方正常关闭发送端，最多 5 秒。任何提前断连都结束该轮，脚本不会重连。反向测试需在两端交换 `serve` 和 `measure` 后重跑。

| 字段或现象 | 解释 |
| --- | --- |
| `primary_before`、`primary_after` | 本端测试前后的主通道快照。两端分别采样，可能不同。瞬时切换可能落在快照之间 |
| `p50_echo_ms`、`p95_echo_ms` | 客户端发出一帧到完整回显的时间分布，包含 TCP 传输和应用开销 |
| `max_gap_ms` | 客户端相邻完整回显的最长间隔，包含 250 ms 的计划等待。未测量实际断路时间，不能由此推导故障恢复耗时 |
| `blocked`，退出码 2 | 预检或绑定未满足。检查 v1 接口、对端地址、主路径、TUN 和端口占用 |
| `failed`，退出码 1 | 依次查看 `phase`、`reason` 和 `samples`，区分连接、收发或结束时状态核对失败。保留双方结果 |
| `passed`，退出码 0 | 该端完成了这一轮。保留对应端的结果共同验收 |

### 分清通道与业务

| 场景 | 操作和记录 |
| --- | --- |
| 基线 | 先在稳定出口每个方向各做 3 轮。记录构建版本、平台、匿名网络类别、完成轮数和客户端时间分布 |
| Tailscale、NetBird、ZeroTier | 在两台测试机上分别核对目标通道双向回包。两条脚本命令都可追加 `--expect tailscale`、`--expect netbird` 或 `--expect zerotier`，要求起止主通道匹配。参数只设置断言，不参与选路。若有其他路径可用，结合两端路径事件核对，无法排除混用的轮次归为多路径结果 |
| 换网 | 保留一条独立管理手段。在确认有备路后开始一轮，不加 `--expect`。客户端显示 Connected 后等 10 秒，在本地可直接操作的一端切换接入网络。记录主备切换证据、两端完成帧数和最长停顿。若无路径变动证据，只记为长连接结果 |
| 结束 | 关闭测试进程和临时只读接口，恢复测试前的设置。按需撤销测试租户内的临时成员和密钥。仅分享脱敏统计，勿上传配置、凭据或原始输出 |

Braid 主通道与提供商内部的点对点或中继路径是两层信息。脚本无法判定提供商内部转发方式、丢包率或带宽上限。查看[实机验收边界](TESTING.md#真实服务与跨平台另验)。先用 `python3 -B tests/test_wan.py` 验证脚本逻辑，测试只用合成状态和本机套接字，实机结果需另记。

## 可选的 Linux 单机回归

已有本地构建依赖时，在仓库根目录执行下面一条命令。

```bash
python3 -B tests/agent.py bench --json
```

它会顺序运行两个场景。先读顶层 `status`，再看每一项的 `recovery_ms`、`max_gap_ms`。若只想验证一次，运行 `python3 -B tests/agent.py UB-CONTINUITY --json`。这两项使用相同的 UDP 直连和本地 TCP 中继，都是 Direct 下的路径。要验证完整的六通道构建或真实提供商，另看上文[异地双机验收](#异地双机验收)和[完整用例表](TESTING.md)。

## 1　单机环境准备

### 选择宿主机

| 手头资源 | 推荐做法 | 能解决的问题 |
| --- | --- | --- |
| 一台支持用户和网络命名空间的 Linux 电脑 | 直接用仓库 runner | 配对、换网、路由切换、业务停顿、更新与回滚 |
| Windows、macOS 或受限的 Linux 宿主 | 建一台可丢弃的 Linux 虚拟机，在虚拟机里面运行整个实验。可先试 4 vCPU、8 GiB 内存和 40 GiB 空闲空间，按编译负载调整 | 只需一台虚拟机就能承载多个网络栈。结果归类为 Linux |
| 另有一部手机 | 发布前用手机和电脑复验 Wi-Fi 与蜂窝切换 | 系统 VPN、后台保活、休眠、真实移动网络 |
| 已有异地 Windows 与 Linux 电脑 | 优先跑上文的双机验收，保留单机断路作为对照 | 跨运营商、真实网络地址转换和公网中继 |

虚拟机资源是起步预算，具体消耗取决于依赖缓存、架构和并行度。先跑一个用例再考虑扩容。单机模拟节点共用内核、时钟、CPU 和内存，不能推断异构硬件性能。

### 构建与网络前置条件

需要 Python 3、Rust 与 Cargo、C/C++ 工具链、GNU patch、protoc、Bash、util-linux、iproute2、GNU coreutils、iptables 和可创建 TUN 的内核。时延组还需要 `tc` 和内核 netem。跑完整套件还需 ping、IPv6、PyYAML、Node 和 pnpm 等，见[构建指南](BUILD.md)。

首次准备依赖可联网。只跑 `bench` 时先执行第一行即可，已有相应缓存可以跳过。其余命令用于完整套件。

```bash
cargo fetch --locked
cargo fetch --locked --manifest-path sdk/Cargo.toml
for adapter in braid-zt-wire braid-zt braid-netbird; do
  cargo fetch --locked --manifest-path "crates/$adapter/Cargo.toml"
done
pnpm --dir webui install --frozen-lockfile
```

测试时 runner 使用 `--locked --offline` 和独立构建目录，默认 `target/agent`。首次编译比后续运行慢。内存紧张可用 `CARGO_BUILD_JOBS=2 python3 -B tests/agent.py bench --json`。不要把构建输出指向正在提供服务的程序目录。

### 可选的快速环境检查

下列命令只在新建的网络命名空间内尝试创建资源，不启动 Braid。任何一步失败即退出。基础组不需要最后两条 `tc` 命令。

```bash
unshare -Urn -- bash -ec '
  test "$(ip -o link show | wc -l)" -eq 1
  ip link set lo up
  unshare -n true
  command -v nsenter
  ip link add va0 type veth peer name vb0
  ip tuntap add dev check0 mode tun
  iptables -S FORWARD >/dev/null
  echo "TUN and forwarding checks passed"
  tc qdisc add dev va0 root netem delay 25ms
  tc qdisc show dev va0
'
```

- 若 `unshare` 提示权限不足，换到允许创建用户与网络命名空间的 Linux 虚拟机。保留 runner 的隔离检查，不要直接在宿主网络运行底层故障脚本。
- 若 TUN 不可用，检查虚拟机的 `/dev/net/tun` 与内核支持。仍可先跑无需系统 TUN 的 `UB-ROAM` 或 `UB-DUAL`。
- 若只有 netem 不可用，先单跑 `UB-CONTINUITY`。时延组应标记为 `blocked`。
- 构建缺依赖时先补对应锁文件的缓存。`blocked` 表示环境不足，`failed` 表示需检查测试、构建或程序。`passed` 只对报告所列的场景有效。

## 2　单机实验真正运行了什么

```text
Linux 宿主机
└─ 临时路由器网络栈 R，只有测试链路，无外部上行
   ├─ 本地 STUN 应答器、Braid TCP 中继、故障规则
   ├─ v2 ─── e2 ─── A 的独立网络栈
   │                 TCP 客户端 → 系统 TUN → Braid A
   └─ v3 ─── e3 ─── B 的独立网络栈
                     Braid B → 系统 TUN → TCP 回显服务

故障前    A ── UDP 直连，经 R 转发 ── B
热备路    A ── TCP ── R 的中继 ── TCP ── B
故障时    R 停止转发 UDP，保留中继连接
```

[拓扑脚本](../tests/tun.sh)复用 `UB-SWITCH` 的真实 TUN 与临时配对流程。[应用测试](../tests/continuity.py)使用标准库 TCP 套接字。父进程检查路由器和两端处于三个不同的网络命名空间，且都与宿主网络隔离。虚拟地址只在临时网络中使用。已有节点、系统服务、管理面板和真实账号无需参与。

| 场景 | 时延设置 | 共同故障 | 通过条件 |
| --- | --- | --- | --- |
| `UB-CONTINUITY` | 不额外施加时延 | 前 10 帧完成后阻断转发 UDP | 原连接再传 20 帧，两端主路转到 TCP 中继 |
| `UB-CONTINUITY-DELAY` | 路由器向 A、B 的出方向各加 25 ms | 同上 | 同上，计时单列 |

时延设置同时影响两条路径。在直连上，一次往返会额外经过两次 25 ms 排队。它不规定应用恢复时间增加 50 ms。TCP 重传、探测周期、主路重选和主机负载都会影响实测结果。

### 每轮检查

1. 读取两端到对方虚拟地址的系统路由，要求出接口为 Braid TUN，源地址符合预期。两端对 UDP 直连和本地 TCP 中继都要收到 3/3 探测回复，并确认已建立会话、UDP 是主路、中继是备路。
2. A 从本机虚拟地址发起一次 TCP 连接。B 只监听自己的虚拟 IP，接受一次连接后关闭监听。测试不能靠重新建连通过。
3. 连续发送 30 个带有不同内容的 16 KiB 数据块，每个都要完整回显并逐字节比对。常规帧间等待 50 ms。第 10 帧完成后，再次确认两端仍以 UDP 为主路。R 阻断 UDP 转发，再立即通知 A 发送第 11 帧。较大的数据块同时覆盖批量分段，避免只测到小包双发。
4. 传输完毕后确认两端都选用中继为主路，要求路由器的 UDP 丢弃规则实际命中数据包，再次校验系统路由。连接重置、数据错误、路径不符、超时或缺少完整摘要都会失败。单次套接字操作有 15 秒超时，应用测试整体限时 60 秒。
5. 退出时清理临时进程、身份、路由器和网卡。runner 只返回通过校验的数字、状态和失败位置。请勿分享原始节点日志、邀请、配置或凭据。

### 怎样解释数字

| JSON 字段 | 含义 | 常见误读 |
| --- | --- | --- |
| `samples` / `payload_bytes` | 单条连接完成的回显次数和每次请求字节数 | 30 帧只经历 1 次断路，不能当作 30 轮故障样本 |
| `recovery_ms` | 从阻断命令成功返回，到第 11 帧全部回显。使用同机单调时钟，向上取整到毫秒 | 包含调度、重传和回显，无法单独推算选路器耗时 |
| `max_gap_ms` | 相邻两次完整回显间隔的最大值，覆盖整条连接 | 包括常规帧间等待、断路前主备复核或执行故障命令的时间 |
| `elapsed_ms` | 本次用例的总耗时，可能包含编译与启动 | 不能用作网络切换延迟 |

[诊断记录](DIAGNOSTICS.md)中的 `route_gap_ms` 只统计路由器没有可用主路的间隔。直接切到备路时可能没有这个字段，即使应用出现短暂停顿。此基准衡量一条 TCP 回显连接，没有运行 SSH、远程桌面或文件同步程序。

### 单机试跑记录

2026-12-29 在 Ubuntu 24.04 x86_64 上用本地工作树试跑。当时的工作树含未提交变更。使用默认调试构建、本地 TCP 中继和真实 TUN。每行独立运行 3 轮，数值按运行顺序排列，单位均为毫秒。

| 场景 | 原连接完成 | 故障后首帧恢复 | 全程最大回显间隔 |
| --- | --- | --- | --- |
| 无额外延迟 | 3/3 | 740、744、302 | 761、765、314 |
| 每个方向增加 25 ms | 3/3 | 791、724、701 | 818、738、714 |

这 6 次断路均完成了切换后的 20 帧校验。试跑期间同机还有其他构建和测试，结果用于确认测试可运行。样本不足以设定发布阈值或判断两种场景谁更快。

## 3　用最短路径开发和排错

| 这次改了什么 | 优先运行 | 可以验证的内容 |
| --- | --- | --- |
| 面板、初始化、测试报告 | `quick` | UI 构建一致性、表单、初始化与报告契约 |
| 成员、只读 API、SDK | `product` | 临时节点成员变更、接口与独立客户端 |
| 主备选路和转发 | `UB-SWITCH`，接着 `bench` | 断路后的系统 ping 和断路期间原 TCP 连接的表现 |
| 换网、地址与发现 | `UB-ROAM`、`UB-RENUMBER`、`UB-STUN` | 不同网络栈间重新发现、改址、模拟映射和中继恢复 |
| 其他通道 | `UB-DUAL`、`UB-PROVIDERS`，可选 `zt` | 真实 EasyTier 库与内存网卡、适配库离线测试、独立 ZeroTier 参考实现 |
| 升级与回退 | `UB-UPDATE`、`UB-ROLLBACK` | 两个临时构建和身份，健康确认与失败恢复 |
| 准备合并 | `full` 后单独跑 `bench` | 全套本地回归和独立计时。可选 `zt` 仍需单跑 |

把表中的任一编号或组名放在 `python3 -B tests/agent.py` 后。`--list` 列出所有组，`--json` 便于机器读取。报告里的 `rerun` 可直接复制。退出码 0 为通过，1 为失败，2 为阻塞或参数错误；同时存在阻塞与失败时优先返回 1。

### 保存多轮对比

修改选路前后各运行一次下面的代码。每次创建新的结果目录，连续做 3 轮。只比较相同机器、构建模式和场景，避免在计时期间并行编译。测试版本另记提交与本地修改情况。

```bash
python3 -B - <<'PY'
import json, pathlib, subprocess, sys, tempfile

base = pathlib.Path("target/bench")
base.mkdir(parents=True, exist_ok=True)
out = pathlib.Path(tempfile.mkdtemp(prefix="run-", dir=base))
print(out, flush=True)
codes = []
for i in range(1, 4):
    proc = subprocess.run([sys.executable, "-B", "tests/agent.py", "bench", "--json"],
                          capture_output=True, text=True)
    report = json.loads(proc.stdout)
    (out / f"{i}.json").write_text(proc.stdout, encoding="utf-8")
    codes.append(proc.returncode)
    for r in report["results"]:
        print(i, r["id"], r["status"], r.get("recovery_ms"), r.get("max_gap_ms"), flush=True)
sys.exit(1 if 1 in codes else max(codes))
PY
```

3 轮用于检查实验能否重复。正式对比时保留每轮数据、超时及失败原因。报告成功比例和成功样本的分布，样本很少时直接列原值。先比较同一机器上改动前后的差异。不要把调试构建的测量结果写作发布版承诺。

## 4　哪些网络还值得搭建

以下为扩展设计，尚未接入 `bench`。继续沿用临时网络栈和已有用例编号管理方式。

| 优先级 | 可复现的网络条件 | 怎样构造 | 最关键的对照 |
| --- | --- | --- | --- |
| 第一批 | 无故障、单路失效、热备、冷备 | 固定同一工作负载，分别取消故障、关闭中继、保持热备、让独立可选通道休眠 | 没有备路时业务应停止推进，恢复后能区分原连接与重连 |
| 第一批 | 突发丢包、抖动、限速 | 在隔离路由器的指定出方向加 netem，先做固定时间段丢包，再做统计性丢包。记录实际队列计数、参数和可用的随机种子 | 同时观察交互、小文件和持续大流，单向与双向分开 |
| 第二批 | Wi-Fi 与热点切换 | 给 A 加两个虚拟接口与两台独立路由器，改变默认出口、地址和可达性 | 区分换接口、换地址、共享出口同时失效 |
| 第二批 | NAT 与防火墙差异 | 在两端分别建网关，组合固定映射、映射过期和只剩中继可用 | 现有 [nat.py](../tests/nat.py) 模拟稳定映射与端点过滤。新增组合单独标注，保留原断言 |
| 第三批 | 多节点与长期运行 | 两台起步，按资源增加到十台以上，循环换网、睡眠、重开与升级 | 资源曲线、恢复次数、未清理进程与全网同步延迟 |

**异地双机与单机隔离实验分开报告。** Android 真机验证相机、VPN 权限、系统杀后台和蜂窝切换。Windows 与 macOS 验证权限、服务、驱动、签名和升级。真实云服务注册、跨运营商以及多地区联网使用单独获准的测试环境，按 [UB-WAN、UB-OS 与提供商验收](TESTING.md#真实服务与跨平台另验)登记。社区成员可提交操作系统、构建标识、匿名网络类型、场景、运行次数和成功率，无需共享账号或开放其设备。
