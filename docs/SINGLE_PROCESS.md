# Braid 桌面版单进程指南

每个节点只运行一个常驻的 Braid 网络进程。Direct、Tailscale、NetBird、EasyTier、VNT 和 ZeroTier 都在这个进程内工作，各自维护连接、队列和运行状态。Braid 不会为通道启动其他程序，也不会再次启动自己来承载通道。启动失败时，通道会报告错误。

例如，Tailscale 休眠时，Direct 可以继续运行。能否继续传输取决于对端是否还有可用链路。原生库崩溃、进程内存耗尽或重启 Braid 都可能影响所有通道。

## 从旧版迁移

1. **保留可回退的副本。** 一起备份原程序、配置、身份文件和各通道的状态目录。保持原有文件权限和相对路径。旧版和新版不要同时使用同一份身份或状态目录。
2. **核对整个程序。** 按可信发布来源提供的摘要或签名验证 `braid` 或 `braid.exe`。旧的 `drivers.<通道名>.sha256` 只对应旧通道程序，无法验证已链接的代码。确认新版本后，在迁移用的配置副本中移除这些固定值。已启用的通道保留该字段会使配置校验失败，停用的通道也应在下次启用前处理。不要把主程序的哈希填回通道字段。
3. **保留网络配置。** 沿用 `braid.yaml`、原来的驱动名、端口、授权配置、节点地址和选路策略。原 `binary` 路径不再使用，可以移除。Tailscale 与 NetBird 共用一份 Go 运行时，原 `lazy.go_mem_diet`、`lazy.go_gc` 和 `lazy.go_mem_limit_mb` 不再分别控制它们的内存。
4. **先做离线检查。** 用新程序运行 `braid doctor --config braid.yaml --json`，查看 `embedded`、错误和警告。此检查不会登录第三方网络，也无法确认真实连接或动态库的 ABI。安排好可中断的时间再切换程序。切换后用下面的命令核对节点和各通道。

## 查看进程和通道

在本机管理页面的 **设置 → 通道** 查看 Braid 的 PID 和常驻内存。系统没有报告内存时，页面会省略这一项。展开通道可查看实际监听地址、端口、重试、密钥到期时间和本机收发统计。配置端口为 `0` 时，请以运行信息中报告的实际端口为准。

```sh
braid status --json
braid components --json
```

使用自定义管理端点时，给两个命令都加上 `--admin-sock PATH`。命令行工具和浏览器可单独运行。它们通过本机管理接口查询节点，通道和核心之间无需控制套接字或本机 UDP 转发。

| 想确认的事 | 查看位置 |
| --- | --- |
| 整个节点的资源占用 | `status` 或 `/api/status` 中的 `pid` 和可选的 `rss_bytes`，包含核心与各通道共享的内存。 |
| 某条通道是否启动 | `components` 或 `/api/components` 中的 `state`。启动中、运行中、停止中和按需休眠分别显示。`generation` 是通道实例序号。 |
| 通道是否报告在线 | `online`、`peer_count` 和 `last_error`。兼容字段 `sidecar.start` 保留非 Direct 通道的 IP 与端口。没有独立的通道 PID 或程序哈希。 |
| 数据包是否进入发送队列 | `stats.tx_enqueued` 统计入队量，`tx_packets` 统计本机写入量。检查队列占用、丢弃数和错误数。两项计数都不能证明对端收到。 |
| 指定节点是否可达 | 查看「链路」中的会话与探测结果，必要时用 `braid ping <节点名>` 实测。`braid explain <节点名>` 只预测选路。出口是否可用还要单独检查。 |

`braid sleep <通道名>` 和 `braid wake <通道名>` 请求休眠和唤醒已启用的通道，仍受常驻策略约束。这些命令不改写配置，休眠可能切断当前路径。修改通道配置后需重启 Braid。若通道报告 `restart_required: true`，说明未能确认它已停止。请先重启 Braid 进程再使用这条通道。

## 构建和分发

在 x86-64 GNU/Linux 上，从项目根目录执行。当前构建使用 Rust、支持 cgo 的 Go（版本要求见 [go.mod](../crates/braid-go/go/go.mod)）、C 工具链、GNU patch 和 `protoc`。打包另需 Bash、Python 3、binutils 和 SHA-256 工具。Windows 交叉编译还需要 Rust 的 `x86_64-pc-windows-gnu` 目标和 MinGW-w64 POSIX 编译器及配套工具。

```sh
cargo build -p braid-cli --features embedded
bundle/build.sh
bundle/build.sh --target x86_64-pc-windows-gnu
```

第一条命令构建开发用的单进程可执行文件。后两条分别构建 Linux 和 Windows 发布目录，都启用 `embedded` 并使用锁定的 Cargo 依赖。脚本遵循 `CARGO_TARGET_DIR`，未设置时使用 `target/bundle`。Windows 默认使用 `x86_64-w64-mingw32-gcc-posix`，可通过 `CC_x86_64_pc_windows_gnu` 和 `CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER` 指定交叉编译器与链接器。

每个 `dist/braid-<版本>-<系统>-amd64/` 目录只有一个可执行文件和一份 `manifest.lock`。清单中的版本来自 Cargo，路径、字节数和 SHA-256 对应打包的文件。脚本静态检查目标格式，不运行目标程序，不安装服务。重新打包会替换同名构建目录，请把配置和运行数据单独保存。清单本身没有签名。

| 平台 | 可执行文件 | 另外需要的文件和限制 |
| --- | --- | --- |
| Linux x86-64 GNU | `bin/braid` | 需核对目标系统的 glibc 兼容性。系统组网需可用的 TUN 和相应权限。真实 ZeroTier 需在程序旁提供 `libzt.so`。 |
| Windows x64 GNU | `bin/braid.exe` | 系统 TUN 需匹配架构的 `wintun.dll` 和相应权限。真实 ZeroTier 需在程序旁提供 GNU ABI 匹配的 `libzt.dll`。EasyTier 的备用网卡枚举路径可能需要 `Packet.dll`。交叉编译不能验证真机联网和退出清理。 |

脚本不附带上述原生库。请单独核对它们的来源、版本和完整性。缺少必要库时，相关功能不可用。两个桌面目标中，只有 Linux 支持全局 IPv4 出口路由和共享本机出口。Windows 上安装 Wintun 也不会增加这两项功能。Windows MSVC、macOS、Linux musl、ARM 和手机平台不在本次桌面构建范围内。

**ZeroTier 需要带补丁的库。** 一个进程只能使用一个真实 libzt 节点。快速停止并重启通道时，原版 libzt 曾导致整个进程崩溃，Braid 会拒绝加载它。请使用针对目标平台构建、基于 `a707ea6` 且应用了 [Braid 停止补丁](../crates/braid-zt/scripts/joined-stop.patch) 的库。加载时会检查 `zts_braid_node_join` 和 `zts_braid_ssize_size` 两个导出函数及长度类型的大小。没有匹配的库时，请停用 ZeroTier。

## 更新和开发

- 「设置 → 组件更新」只安装 `core`。通道代码和 Web 界面随 Braid 一起更新。托管运行时会请求重启服务，前台运行时需手动重启。**重启期间所有通道的连接都可能短暂中断。** 重启后重新核对状态、链路和出口。额外的 DLL 或共享库需单独维护。
- 发布者使用 `braid release pack`，用 `--key` 指定发布签名密钥，`--component core` 指定主程序，`--binary` 指向已核对的单进程文件。跨平台分发时要明确指定 `--target linux-x86_64` 或 `--target windows-x86_64`，与清单的 `target` 一致。若打包工具与程序版本不同，用 `--semver` 指定程序版本。请勿混入旧的独立通道包或仅供测试的构建。分发前核对[第三方组件说明](../THIRD_PARTY_NOTICES.md)及所需材料。
- 两个库通过本地函数调用接入核心。[braid-go](../crates/braid-go/build.rs) 将 Tailscale 和 NetBird 编译为同一个 Go 静态库，[braid-native](../crates/braid-native/Cargo.toml) 接入 EasyTier、VNT 和 ZeroTier。省略 `embedded` 的源码构建仅用于开发和对照测试。桌面版没有进程模式开关。
- 修改界面后在 `webui/` 下用 Node 22 和 pnpm 10 运行 `pnpm typecheck`、`pnpm test`、`pnpm build`，然后重新构建 Braid。普通 Rust 构建直接嵌入 [webui_page.html](../crates/braid-core/src/webui_page.html)，无需启动前端服务。
- 除 Direct 外，其他五条通道仅在显式设置 `drivers.<通道名>.driver_config.mock_loopback: true` 时才启用模拟收发。`mock_bind_addr: "127.0.0.1:0"` 放在同一层。Direct 始终使用真实 UDP。`--no-tun` 只关闭系统 TUN，无法隔离网络。请在隔离环境中使用临时测试配置。模拟收发无法验证第三方登录、真实中继、系统 TUN 或公网连通性。
