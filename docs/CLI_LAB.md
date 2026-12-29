# Connect two computers · 两台电脑首次连接

[English](../README.md) · [简体中文](../README.zh-CN.md)

This Linux example runs two **Direct** nodes on the same LAN. It tests the encrypted Braid path without installing services, changing routes or writing to the hosts file. Use two machines that can reach each other over UDP port 7733. The examples use 172.29.73.0/24. Pick a subnet unused on both computers.

这个 Linux 示例只验证 Braid 两端的加密通道。两台电脑需在同一局域网内，允许彼此访问 UDP 7733。示例选择 172.29.73.0/24，使用前请先确认两端都没有占用该网段。测试不会安装服务、修改路由或改写 hosts。

## 1. Build on both machines · 两端编译

Use a recent stable Rust toolchain, a C toolchain, GNU patch, protoc and a fresh checkout on each computer. Fetching source and build dependencies requires network access. Run the commands from the repository root in Bash.

两端准备 Rust 稳定版、C 编译环境、GNU patch、protoc 和一份新源码。在仓库根目录用 Bash 执行以下命令。下载代码和构建依赖需要联网。

```sh
cargo build --locked -p braid-cli --features embedded --bin braid
export PATH="$PWD/target/debug:$PATH"
umask 077
mkdir -m 700 braid-demo && cd braid-demo
```

### Pick an overlay · 选择虚拟网段

Both nodes need the same dedicated IPv4 network and different host addresses. The default is `10.173.0.0/16`. Development builds with `braid init --cidr` allow another network. Initialize **both** ends before exchanging tickets. A ticket carries a host address only. A fresh `join` without a profile uses the default network.

- 推荐从 [RFC 1918](https://www.rfc-editor.org/rfc/rfc1918.html#section-3) 的 `10.0.0.0/8`、`172.16.0.0/12`、`192.168.0.0/16` 中选一段空闲的子网。检查两端局域网、VPN、容器和各通道已有路由。相同网段内每个节点 IP 唯一，避开网络地址与广播地址。
- 两端 Wi-Fi 和第三方通道地址可以不同。下面的 `172.29.73.10` 和 `172.29.73.20` 留给应用访问，底层换网时仍可沿用。省略 `--ip` 会随机选择本地地址，配对前检查有无重复。
- 开发版先在两端用相同 `--cidr` 初始化。旧版可在「设置 → 常规」修改网段和本机 IP，或编辑 `overlay.cidr`、`overlay.ip`。已有网络迁移前先备份配置和身份，统一更新所有节点的对端 IP、路由和应用引用，逐端验证配置并重启。邀请中只有节点 IP，无法自动同步新前缀。
- 以下步骤只用于新目录。已配置节点跳过 `init`，保留原有 `identity.key`。

## 2. Create an invitation on A · 电脑 A 创建邀请

Only run in a new directory. Keep identity.key private. Share only the printed ticket through a trusted channel. Tickets contain addressing and identity information.

仅在新目录操作。私钥 identity.key 留在本机。`braid invite` 生成的静态票据包含地址与公开身份信息，没有自动过期或二次审批，只通过可信渠道发送给对方。需要一次性邀请码和双方核对时，在面板选择「添加设备」。

多网卡电脑自动生成的邀请和回执优先选择工作中的网卡，在有 IPv4 和 IPv6 时兼顾两种地址。当前最多自动写入 10 个 Direct 地址，给其他通道和换网发现留出位置。若需指定对方确实能访问的局域网地址，可在 `braid invite` 后加 `--endpoint 192.168.1.20:7733`，请替换为本机的实际地址。

```sh
braid init --name desk --cidr 172.29.73.0/24 --ip 172.29.73.10
braid check-config --config braid.yaml
braid invite --config braid.yaml
```

## 3. Exchange tickets · 互换邀请码

On B, paste A’s ticket at the prompt. Send the reply ticket back to A.
在 B 上粘贴 A 的邀请码，再把生成的回执发回 A。

```sh
braid init --name laptop --cidr 172.29.73.0/24 --ip 172.29.73.20
read -r ticket
braid join "$ticket" --config braid.yaml
unset ticket
```

On A, paste B’s reply. 在 A 上粘贴 B 的回执。

```sh
read -r ticket
braid join "$ticket" --config braid.yaml
unset ticket
```

## 4. Verify · 验证

Run on both machines. Keep both processes running. 在两端分别运行，保持终端开启。

Direct may contact a public STUN server by default. For a local-only lab, disable STUN on both nodes before starting. 仅在局域网测试时，在两端启动前将 `drivers.direct.stun_enabled` 设为 `false`。[公网地址发现说明](SINGLE_PROCESS.md)列出了默认服务和影响。

```sh
braid up --config braid.yaml --no-tun --no-open
```

On A, open another terminal at the repository root. 在 A 的仓库根目录另开终端。

```sh
./target/debug/braid status
./target/debug/braid ping laptop --count 3
```

Look for a Direct path and actual replies. If none arrive, check Wi-Fi client isolation, the LAN addresses and local UDP firewall rules. Stop each node with Ctrl+C.

确认 Direct 路径有实际回包。超时时检查 Wi-Fi 设备隔离、局域网地址和 UDP 防火墙规则。两端按 Ctrl+C 停止。

**Scope** — With `--no-tun`, system ping and SSH do not use this test network. For application traffic, review the [network design](SINGLE_PROCESS.md) and configure a TUN interface with appropriate system permissions.

**适用范围** — `--no-tun` 模式只验证 Braid 自身通信。要让系统 ping 和 SSH 使用虚拟网络，请先阅读[网络设计](SINGLE_PROCESS.md)，再以适当权限启用 TUN。
