# Connect two computers · 两台电脑首次连接

[English](../README.md) · [简体中文](../README.zh-CN.md)

This Linux example runs two **Direct** nodes on the same LAN. It tests the encrypted Braid path without installing services, changing routes or writing to the hosts file. Use two machines that can reach each other over UDP port 7733. Pick another subnet if 10.173.0.0/16 is already in use.

这个 Linux 示例只验证 Braid 两端的加密通道。两台电脑需在同一局域网内，允许彼此访问 UDP 7733。若已有网络使用 10.173.0.0/16，请先换一个不冲突的网段。测试不会安装服务、修改路由或改写 hosts。

## 1. Build on both machines · 两端编译

Use a recent stable Rust toolchain, a C toolchain, GNU patch, protoc and a fresh checkout on each computer. Fetching source and build dependencies requires network access. Run the commands from the repository root in Bash.

两端准备 Rust 稳定版、C 编译环境、GNU patch、protoc 和一份新源码。在仓库根目录用 Bash 执行以下命令。下载代码和构建依赖需要联网。

```sh
cargo build --locked -p braid-cli --features embedded --bin braid
export PATH="$PWD/target/debug:$PATH"
umask 077
mkdir -m 700 braid-demo && cd braid-demo
```

## 2. Create an invitation on A · 电脑 A 创建邀请

Only run in a new directory. Keep identity.key private. Share only the printed ticket through a trusted channel. Tickets contain addressing and identity information.

仅在新目录操作。私钥 identity.key 留在本机。邀请码包含地址与身份信息，只通过可信渠道发送给对方。

```sh
braid keygen --out identity.key
cat > braid.yaml <<'YAML'
node: desk
overlay:
  cidr: 10.173.0.0/16
  ip: 10.173.0.10
  hosts_sync: false
YAML
braid check-config --config braid.yaml
braid invite --config braid.yaml
```

## 3. Exchange tickets · 互换邀请码

On B, paste A’s ticket at the prompt. Send the reply ticket back to A.
在 B 上粘贴 A 的邀请码，再把生成的回执发回 A。

```sh
read -r ticket
braid join "$ticket" --config braid.yaml --name laptop --ip 10.173.0.20
```

On A, paste B’s reply. 在 A 上粘贴 B 的回执。

```sh
read -r ticket
braid join "$ticket" --config braid.yaml
```

## 4. Verify · 验证

Run on both machines. Keep both processes running. 在两端分别运行，保持终端开启。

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
