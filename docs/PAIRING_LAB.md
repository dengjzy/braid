# Braid r13 配对实验

这是 Linux CLI 实验版。请使用两个新建的测试配置目录和互不重复的虚拟地址。保持线上配置不变。所有命令都使用同一个 braid 文件。首次配对时双方需要同时在线，完成后再启动节点。原有 braid1 邀请继续可用。

## 局域网

邀请方执行

```sh
braid init --config a.yaml --name qa-a --ip 10.173.87.2
braid pair offer a.yaml invite.txt
```

通过可信渠道把 invite.txt 发送到另一台设备。邀请包含一次性随机密钥，妥善保管，勿发送到公共日志或截图分享。有效期五分钟。接收方在自己的目录执行

```sh
braid init --config b.yaml --name qa-b --ip 10.173.87.3
braid pair accept b.yaml invite.txt
```

局域网发现依赖 IPv4 广播、UDP 37733 和动态 TCP 端口。网络隔离或多个接口可能影响广播。双方交换本机直连端点。双方分别运行 braid up --config a.yaml 和 braid up --config b.yaml。确认双方都能 ping 对方的虚拟 IP。

## 受控会合及中继

只在自有实验环境运行。下列示例中邀请方同时管理中继，192.0.2.1 是文档示例地址，替换为双方都可达的 TCP 服务地址。中继管理员持有 master，接收方只拿到邀请。没有公共默认服务。请限制服务访问范围。

```sh
braid pair key master
braid pair serve 192.0.2.1:39910 master
# 邀请方在另一终端运行，使用新建配置和新的邀请文件
braid pair offer a.yaml invite.txt --server 192.0.2.1:39910 --key master
# 接收方
braid pair accept b.yaml invite.txt
```

两端都可在各自的 YAML 配置里选择启用 STUN。下面的地址必须换成可用 STUN 地址。没有 STUN 时仍可使用 TCP 中继。

```yaml
drivers:
  direct:
    listen: "0.0.0.0:7733"
    stun: "192.0.2.1:3478"
```

```sh
# 邀请方
BRAID_RELAY_FILE=a.relay.json braid up --config a.yaml
# 接收方
BRAID_RELAY_FILE=b.relay.json braid up --config b.yaml
```

连接时从同一 UDP 端口收发 STUN 和数据。双方通过加密控制帧交换候选地址，复用现有链路探测和路由选择。direct/tcp-relay 表示中继。STUN 查询成功不代表有可用路径。通过 braid ping 检查分路径探测，并用操作系统 ping 验证实际数据。

## 测试

需要支持非特权用户命名空间的 Linux、iproute2、iptables、Python 3 和 TUN。使用独立命名空间运行，避免影响宿主网络。

```sh
cargo test -p braid-core --tests --locked
export BIN="$(realpath dist/*linux-amd64/bin/braid)"
LAN=1 unshare -Urn bash tests/isolation.sh
NAT=1 unshare -Urn bash tests/isolation.sh
unshare -Urn bash tests/tun.sh "$BIN"
```

tests/public.py 是显式联网的独立诊断，要求 PyYAML。使用预先交换的 braid1 身份验证通道可达性。公共入口测试没有自动下发供应商凭据，也没有验证第三方入网授权。VNT 的测试配置未指定 STUN，所以走中继模式。

## 边界

- 一次性由单次存活的 offer 进程保证。邀请外泄时别人可能抢先加入。尚无持久的撤销清单、人工确认或跨管理员冲突处理。中途断电可能导致两端配置不一致。
- 临时 X25519、邀请密钥、HKDF 和 ChaCha20-Poly1305 用于配对，后续中继转发原有加密帧。协议未经独立安全评审。妥善保管 relay.json，数据授权没有自动过期。每个进程目前只挂载一个中继对。服务器有并发上限，尚未实现流量配额。
- 当前没有扫码 UI、自动选公网入口或 Android VPN 客户端。没有测试实际移动网络、复杂 NAT、长期漫游。单一 STUN 地址需要手动配置，多次换网后需关注动态地址上限。请勿将本实验版本直接公开部署。
