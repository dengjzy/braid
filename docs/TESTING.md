# 双机验收、本地回归与 Agent 修复流程

**异地 Windows 和 Linux**　先按[异地双机验收](BENCHMARK.md#异地双机验收)运行 `UB-WAN`。在已配对的两台测试机上分别执行 [wan.py](../tests/wan.py) 的 `serve` 和 `measure`，再交换角色。只测单一指定对端。下方本地 runner 不启动实机用例，实机也无需安装下方的构建工具或 Linux 隔离环境。

本地用例编号用 `UB-` 开头。入口是仓库内的 Python 标准库脚本，调用现有 Rust、WebUI 和 Linux 网络测试。产品启动、转发或更新均不需要 Python。每次调用运行一轮，退出后清理临时节点。脚本负责给出可复现的证据，读代码和修复由维护 Agent 完成。

## 从一次失败开始

```sh
python3 tests/agent.py --list
python3 tests/agent.py quick
python3 tests/agent.py product --json
python3 tests/agent.py UB-ROAM --json
python3 -B tests/agent.py bench --json
python3 tests/agent.py UB-RENUMBER --json
python3 tests/agent.py full --json
```

在仓库根目录执行。准备 Python 3、[Rust 构建依赖](BUILD.md)、Node 和 pnpm。首次准备依赖需要联网，三个独立适配库各有锁文件。

```sh
cargo fetch --locked
cargo fetch --locked --manifest-path sdk/Cargo.toml
for adapter in braid-zt-wire braid-zt braid-netbird; do
  cargo fetch --locked --manifest-path "crates/$adapter/Cargo.toml"
done
pnpm --dir webui install --frozen-lockfile
```

- 测试时 Cargo 使用 `--locked --offline`。旧环境缺少编译器、protoc 或缓存时先处理环境。
- `quick` 检查报告契约、初始化和 WebUI。`lab` 从 UB-PROVIDERS 开始跑下表的 Linux 隔离用例。`product` 单测成员、API 和 SDK。`full` 包含快速检查、隔离用例、`UB-CORE`（含成员和 API）和 `UB-SDK`，冷编译与升级回退需要一定时间。各编号均可单跑。默认使用 `target/agent`，也可设置独立的 `CARGO_TARGET_DIR`。请勿把测试构建目录指向运行中的程序目录。
- 网络实验需要支持无特权 user/net namespace 的 Linux，以及 Bash、util-linux、iproute2、GNU coreutils。按用例还需要 IPv6、veth、`/dev/net/tun`、ping、iptables。脚本在临时命名空间内创建网卡、路由和测试节点，使用临时身份和签名密钥。若环境禁止隔离，在支持这些特性的 Linux 测试机上复跑。保留隔离检查，避免直接在宿主网络运行底层脚本。
- `--json` 输出一份报告。退出码 `0` 表示所选用例通过，`1` 表示构建、断言或超时失败，`2` 表示前置条件不足或参数错误。某项失败后继续运行独立用例。既有失败又有阻塞时返回 `1`。查看每项 `status`、`phase`、`rerun`、`reason` 以及可用的 `failed_tests` 和 `locations`。报告不转发原始进程输出。多组用例有重叠，勿累加为独立测试数。

需要精确控制断路时刻时，请看[可选的 Linux 单机回归](BENCHMARK.md#可选的-linux-单机回归)。`bench` 独立于 `lab`、`full` 和 `zt`。想确认业务在故障期间停顿多久，单跑 `UB-CONTINUITY` 即可。增加延迟的 `UB-CONTINUITY-DELAY` 还需要 `tc` 和内核 netem 支持。两个用例都需要嵌套网络命名空间、veth、TUN 和 iptables。

## 按行为选择用例

| 编号 | 初始条件与触发动作 | 必须观察到的结果 |
| --- | --- | --- |
| UB-RUNNER | 用合成子进程模拟空跑、超时、缺工具和私密输出 | 无测试时不能通过，超时可结束，报告只保留故障位置和状态，后续项继续执行 |
| UB-IP | 分别用默认网段、自定义 /24、最小 /30、错误前缀、网段外地址、已有身份初始化，再用两个临时配置交换回执 | 非法参数不创建文件，原身份不被覆盖。空配置加入自定义网段时有明确提示，初始化后双方地址映射一致 |
| UB-UI | 类型检查、面板交互测试、在临时目录重新构建 | 指引只提供官方链接，错误 Network ID 在提交前被拦截，日志与更新交互可用，单文件产物与内嵌页面逐字节一致 |
| UB-MEMBERSHIP | 环回 Direct、内存网卡和临时身份 | 核对首次信任、管理员提议、成员撤销、离线重连和重启。未导入、已撤销时双向数据都被阻止。网页变更即时生效，必须核对当前清单版本 |
| UB-API | 独立环回监听器与双节点 | v1 快照与选路事件仅返回允许的网络字段。拒绝跨源访问及管理命令 |
| UB-SDK | 独立构建 Rust SDK 和应用接入示例 | 读取 v1 响应，拒绝重定向 |
| UB-CORE | 以 embedded 特性运行整个 Rust 工作区 | 三节点改址和本机移除行为符合[同步范围](MEMBERSHIP.md)。启用 ZeroTier 时拒绝端口 0，允许复用其他通道的端口号。多网卡自动邀请有界，超量传入地址仍被拒绝。每个对端最多保留 16 条运行时路径，启动时为有可用地址的各通道分配名额。满额时，已认证的新地址可替换同一非 Direct 通道中多余的离线路径，保留磁盘配置。路由、通道生命周期、配对、诊断、WebUI 访问边界、签名升级等通过。单列 ignored 数量 |
| UB-PROVIDERS | 隔离网络后，分别运行 NetBird、ZeroTier 和 ZeroTier wire 三个独立库的本地测试 | 地址策略、协议帧、配置校验通过。覆盖根节点反向握手、收到无效配置回复后重试时向控制器发送 HELLO、唤醒端口复用与冲突回退、ARP 目标和归属校验、同一地址的重复查询、延迟续期响应及错误脱敏。按库返回结果，公网测试保持忽略。Tailscale 密钥保存和轮换在 UB-CORE 的 WebUI 接口测试中覆盖 |
| UB-DUAL | 在仅有环回网络的命名空间内启用 Direct 和真实 EasyTier 库 | 两条路径均能发现、交换数据并独立恢复 |
| UB-PAIR | IPv6 底层地址，两端从面板接口发起、预览、核对和批准邀请 | 只有批准后才完成配对，两端在 IPv6 Direct 路径各收到 3/3 回包 |
| UB-ROAM | 分离的网络栈，底层从 10.44.1.0/24 换到 10.44.2.0/24 | 换网前后双向均从当时正确的 Direct 地址收到 3/3 回包。本机和对端的 172.29.73.1、.2 映射不变 |
| [UB-RENUMBER](../tests/renumber.sh) | 两台临时节点启用 TUN。经面板接口将 B 的虚拟 IP 从 172.29.73.2 改为 .42 并重启，再更新 A 对 B 的记录并重启 A | 只改 B 时，Direct 探测仍有 3/3 回包，但 A 的配置和运行状态保留旧地址，系统 ping 新 IP 无回包。两端一致后，双向系统 ping 恢复 3/3，路由使用新地址，身份文件未变 |
| UB-STUN | 首个 STUN 不响应，第二个可用。阻断模拟 UDP 直连并重启测试中继 | 重复、过期邀请无法写入第三个配置。UDP 路径失效时中继仍有回包，中继重启后恢复 |
| UB-SWITCH | 在两端用 172.29.73.0/24 启动真实 TUN。先停中继，再恢复中继并阻断转发 UDP | 两阶段的系统路由均使用 Braid 网卡和本机虚拟源 IP，双向系统 ping 每次收齐 5/5 |
| UB-CONTINUITY | 两端通过真实 TUN 建立一条 TCP 连接。第 10 帧回显后切断转发 UDP | 直连和本地 TCP 中继起初均有回包。原连接再完成 20 帧，两端主路都切到中继。记录最长回显间隔和故障后首帧恢复耗时 |
| UB-CONTINUITY-DELAY | 同上，外层路由器向两个端点各加入 25 ms 出站延迟 | 使用与无附加延迟用例完全相同的连接、路由和数据校验要求。按独立场景报告耗时 |
| UB-UPDATE | 签名测试构建从 rank 500 更新到 501，验证对端和 TCP 服务后手工回滚 | 升级确认事件、脱敏诊断、TCP 连通、旧程序恢复、配置与身份文件校验全部通过 |
| UB-ROLLBACK | 用相同环境，在新进程健康检查时使原可达对端离线 | 健康检查超时后恢复旧程序，记录回退，保留身份、配置和已知最高发布序号 |

### 单独复现通道地址被挤出

两条用例均使用内存中的模拟通道，无需注册外部服务。

```bash
cargo test --locked --offline -p braid-core --features embedded --lib \
  engine::tests::crowded_peer_preserves_each_enabled_channel_at_the_path_limit -- --exact
cargo test --locked --offline -p braid-core --features embedded --lib \
  engine::tests::authenticated_probe_can_replace_a_redundant_down_address_at_capacity -- --exact
```

- 在同一对端下配置 6 条 Direct、6 条 Tailscale、3 条 NetBird、1 条 EasyTier 和 1 条 ZeroTier 有效地址。启动后应保留 16 条路径，覆盖全部五种通道。重复地址、零端口和未启用的通道不占名额。
- 将 NetBird 改为两个旧地址，正好占满 16 条。休眠时应保留原路径。把一条 NetBird 置为离线后，未通过认证的探测不得替换它。收到已配对设备从新地址发来的有效探测后，应只替换该运行时路径，保留唯一的 ZeroTier 路径和原配置。

排查真实设备时，先在本机对照 `braid components --json` 的当前地址、对端保存的地址和 `braid status --json` 的实际路径。诊断报告只摘要显示部分路径。待两端目标通道就绪后，双向运行 `braid ping <peer> --count 3`，分别记录该通道与融合路径的回包数。将休眠跳过、唤醒预热和持续丢包分开记录。自动同步后再次核对。仅分享计数和状态，勿附原始输出。

### 单独复现改址和移除

设备重启可能在两秒同步冷却期内建立新会话。下列用例让同一对端在 200 毫秒后换地址并重复请求同步，验证冷却期内不回复，冷却结束后向新地址回复一次，旧地址不再收到响应。测试使用模拟时间，不用等待真实设备重连。

```bash
cargo test --locked --offline -p braid-core --features embedded --lib \
  engine::tests::restarted_peer_gets_one_sync_on_its_new_path_after_cooldown -- --exact
```

下面的[同步测试](../crates/braid-core/tests/mesh_sync.rs)使用临时身份、环回 UDP 和内存网卡。第一条复现默认设置下的三节点改址与重新介绍。第二条验证关闭节点同步后，持有旧名单的设备可以同步备注，不能重新引入已移除的设备。将来实现全网改址或撤销时，应同时保留对现有本机操作的覆盖，并为新的授权操作添加独立断言。

```bash
cargo test --locked --offline -p braid-core --features embedded --test mesh_sync \
  peer_sync_keeps_known_ips_and_can_reintroduce_a_locally_removed_peer -- --exact
cargo test --locked --offline -p braid-core --features embedded --test mesh_sync \
  disabling_peer_sync_prevents_reintroduction_from_a_stale_hub -- --exact
```

### ZeroTier 官方实现对照

在 Linux 测试机预装 `zerotier-one`、`zerotier-cli` 和 `zerotier-idtool`，参考版本为 1.16.2。需要允许嵌套网络命名空间、网桥、veth 和 TAP。以下五项单独运行，默认的 `full` 不依赖官方程序。

```sh
python3 -B tests/agent.py UB-ZT-INTEROP --json
python3 -B tests/agent.py UB-ZT-ROOT --json
python3 -B tests/agent.py UB-ZT-P2P --json
python3 -B tests/agent.py UB-ZT-REFRESH --json
python3 -B tests/agent.py UB-ZT-EXPIRY --json
python3 -B tests/agent.py zt --json
```

最后一条依次运行前五项。[测试脚本](../tests/zt_interop.py)在只有环回接口的空命名空间里创建本地根节点、控制器和一条无外部上行的网桥。各进程使用临时目录和独立身份，不读取系统服务的状态。控制器对这条隔离网络自动授权。脚本结束时回收进程、身份和网络。不能将测试配置用于真实租户。

- **UB-ZT-INTEROP** 每个场景都从空状态开始。`wake` 验证快速重开时复用原 UDP 端口。`cold-port` 丢弃内存中的端口提示，仅读取磁盘保存的端口，重新握手并校验受管 IPv4。占用旧端口时，验证改用新端口、重新获得同一受管 IPv4 并经中继通信。官方客户端分别在常规模式和中继模式下先发起请求，确保无需 Rust 端提前发业务数据即可完成地址解析。前五项均在预热后逐字节核对 32、512、1380 字节的 UDP 载荷，并要求本地拒绝发送 1381 字节的载荷。第六项验证两个 Rust 通道使用不同身份双向各 3 次。
- **UB-ZT-ROOT** 两个 Rust 通道在取得签名配置、尚未互相发送数据时，停止隔离控制器并保持根节点运行。`root-only` 保留双方的初始根节点。`standby-only` 将第一端的主根指向隔离环境内不响应的 UDP 套接字，只保留已认证的备用根可用。两个场景都要求双方在配置有效期内发现对端，双向收发 32、512、1380 字节的 UDP 载荷并核对中继标记。到期行为由 UB-ZT-EXPIRY 单独验证。
- **UB-ZT-P2P** 两个 Rust 通道位于同一隔离网络命名空间，各用独立身份和 UDP 套接字。先双向预热，确认两端都收到无中继标记的数据。随后停止实验室根节点，排除新的打洞提示。业务空闲 20 秒后，在接收前先提交两个方向的首包，不重发。两端均须收到对端的 512 字节原始载荷，源地址须匹配，且不能带中继标记。此项验证直连保持，公网 NAT 穿透还需异地实测。
- **UB-ZT-REFRESH** 仅在临时控制器上将测试路径的 UDP 载荷上限设为 640 字节，要求实际观察到启动配置和续期回复发生分片。检查 Rust 完成整包认证和签名配置验证。保持同一个通道实例，预热和三次回显后每 10 秒再收发一次，共 25 次。覆盖超过 210 秒的通信，跨越配置不续期时的 150 秒上限。此项需约四分钟。
- **UB-ZT-EXPIRY** Rust 通道拿到签名配置后，只停止隔离环境中创建的控制器，保留根节点在线。检查通道在 150 至 165 秒内停止，并返回明确的续期超时原因。此项需约三分钟。

这些结果仅覆盖隔离的 IPv4 UDP 网络。真实 Central、私有网络审批和异地链路仍按下节单独验证。

### 真实服务与跨平台另验

`unverified` 明确列出未覆盖的环境。即使本地全绿，下面的结果也应单列。

- **UB-NB、UB-TS、UB-ZT** 分别在获准使用的专用租户、tailnet、私有网络中，用两台独立测试设备按[官方接入指引](CLOUD.md)完成注册和 Braid 配对。管理员按策略核对设备。记录目标通道实际回包、应用 TCP、重启后身份是否一致。先确认目标通道可用，再在测试环境单独停用它并验证其他路径接管。结束后撤销测试密钥，移除不用的测试成员。
- **UB-WAN** 先在异地 Windows 和 Linux 间做双向基线与换网试验。双方各完成 120 帧，按两端实际主通道和事件归类。记录成功轮数、失败阶段、客户端 P50/P95 回显耗时与最长回显间隔。独立核实是否跨运营商和是否走中继。脚本不推断提供商内部路径或精确断路时间。
- **UB-OS** 在目标 Windows、macOS 和移动设备上验证权限、启动、休眠唤醒和平台支持的升级流程。Linux 的模拟网络结果不能证明这些平台可用。

## 从问题报告补一条回归用例

1. 收集[问题模板](../.github/ISSUE_TEMPLATE/bug_report.md)里的最小信息。用 A、B、C 标识设备，用示例地址复现网络关系，记录可量化的失败判据。
2. 配置解析、地址冲突和凭据保存优先写 Rust 单元或接口测试。表单行为放在 `webui/src/test/`。先让新断言在有问题的版本上失败，修复后复跑。工作区和面板测试会被现有入口收集。
3. 只有确实依赖换网、路由或进程切换时，才创建新的隔离实验。为它分配稳定的 `UB-` 编号，在 `tests/agent.py` 的 `LAB` 中登记脚本、成功标记和最少检查次数，补充必要的环境检查和本表。脚本使用临时目录，设置清理钩子，并在验证业务结果后输出成功标记。
4. 用 `--list` 核对编号。用一次正常运行和一次可控的故障验证判据能区分成功与失败。修复后给出回归用例路径和复跑命令，方便下次直接定位。

## 交给维护 Agent

复制下面这段任务说明，把编号和现象换成当次问题。

> 按 AGENTS.md 和 docs/TESTING.md 处理 UB-ROAM。预期两端换网后仍能按原虚拟 IP 通信，现象为新地址没有回包。先在隔离环境复现并记录失败断言，区分程序、测试环境和用例本身。补能稳定复现的回归测试，做最小修复，重跑该用例和相关用例，最后跑 full --json。不能删除断言、把失败改成跳过或通过延长等待伪造成功。只用合成身份，不操作真实服务、账号和设备。回报根因、修改、前后对照、复跑命令、剩余阻塞和未验证范围。

1. 用 `git status --short` 确认已有工作，记录版本、用例编号、期望和实际结果。先复跑失败项。若状态为 `blocked`，检查依赖和隔离条件，避免把环境故障改进业务逻辑。
2. 先看报告中的阶段、测试名和源码位置。在同一隔离条件下缩小范围。每个新用例给出固定前置条件、故障动作、独立可观测的断言、最长等待和清理方式。禁止把真实密钥、邀请码或未脱敏日志放进测试、报告或聊天。
3. 保留失败证据，定位根因后再修改。以 UB-ROAM 为例，旧测试让两端共享同一个本地地址，程序会忽略来自本机的发现广播。拆成两个网络栈即可模拟真实换网，同时保留原有的本机过滤规则。只检查汇总连通会掩盖旧地址或备用路径。
4. 重跑原用例和相邻行为。网络问题建议连续重复三次并记录每次结果。最终运行 `python3 tests/agent.py full --json`，复核变更范围、`git diff --check` 和未验证项。真实云账号缺失时记录待验，不能用模拟成功代替。
