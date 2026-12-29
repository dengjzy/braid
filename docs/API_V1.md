# Braid 本机只读 API v1

外部应用可查询本机节点和对端路径。该监听器默认关闭，和管理面板分别启停。下例单独启动只读 API，端口 7747 仅为示例。

```bash
braid up --config braid.yaml --no-ui --read-api 127.0.0.1:7747
```

在另一个终端查询。若启用管理面板，请为两个监听器分配不同端口。只读监听器绑定失败会导致本次启动失败。

```bash
curl --noproxy '*' -fsS http://127.0.0.1:7747/api/v1/status
curl --noproxy '*' -fsS http://127.0.0.1:7747/api/v1/devices
curl --noproxy '*' -fsS http://127.0.0.1:7747/api/v1/channels
curl --noproxy '*' -fsS 'http://127.0.0.1:7747/api/v1/events?limit=20'
```

## 安全边界

只允许环回地址。**同机其他用户和进程也能读取虚拟网地址及连通状态**，无需管理面板令牌。仅在信任本机用户时开启，禁止反向代理或转发该端口。服务检查环回 Host，若携带 Origin 则必须为同一 HTTP 源，Sec-Fetch-Site 仅允许缺省、same-origin 或 none。无 CORS 授权。并发上限 64，读取及查询合计超时 15 秒，写入超时 15 秒。每个连接处理一次请求。

只提供下列无请求体的 GET，不提供配置、管理命令、主动探测或文件访问。响应仅含明确列出的字段，不包含设备名、备注、标签、公钥、会话 ID、凭据、底层端点、原始日志或通道错误详情。

## JSON 契约

| 路径 | 成功响应 |
| --- | --- |
| `/api/v1/status` | 对象，`overlay_ip` 是本机虚拟网 IPv4，`devices` 是对端总数，`reachable` 是当前至少一条路径为 up 的对端数 |
| `/api/v1/devices` | 对端数组，每项含 `overlay_ip` 和路径数组 `paths`，不含本机 |
| `/api/v1/channels` | 引擎通道数组，每项含 `driver`、生命周期 `state` 和布尔值 `online`。通道在线不保证目标应用可用 |
| `/api/v1/events?limit=50` | 最近的选路变化数组，最新在前。可省略查询参数，默认 50，范围 1 至 256。内存环形记录，重启后清空 |

设备响应示例

```json
[{"overlay_ip":"10.173.0.2","paths":[{"channel":"direct","state":"up","primary":true,"backup":false,"rtt_ms":4.2,"loss_rate":0.0}]}]
```

路径状态包括 idle、handshaking、up、suspect、down 和 sleeping。`rtt_ms` 未知时为 null，`loss_rate` 为 0 至 1 的比例。通道名包括 direct、tailscale、netbird、zerotier、easytier 和 vnt。多条路径可使用相同通道。通道生命周期包括 disabled、sleeping、starting、running 和 stopping。

事件响应示例

```json
[{"timestamp_ms":1735689600000,"overlay_ip":"10.173.0.2","from":null,"to":"direct","reason":"link_available","route_gap_ms":null}]
```

时间为 Unix 毫秒。事件按当前设备快照关联 IP，已移除的设备可能为 null，改址后可能显示新地址。`from` 和 `to` 为切换前后的通道名，路径不存在或无法识别时为 null。首次连接的中断时间 `route_gap_ms` 为 null。原因包括 link_available、better_cost、probe_timeout、sidecar_offline 和 sidecar_sleeping。各接口独立采样，轮询会读到重复事件。调用方应容忍新增字段和未知状态。

错误返回 JSON 对象 `{"error":"..."}`。400 表示请求格式或来源不允许，404 表示未知路径，405 表示方法不允许，500 表示引擎不可用。不要依赖具体错误文本。

## 外部应用接入

将独立 Rust 包作为路径依赖加入应用，可直接使用现有 Tokio 运行时。仅需本仓库的 `sdk/` 目录。

```toml
[dependencies]
unibraid-sdk = { path = "../Braid/sdk" }
```

[完整示例](../sdk/examples/discovery.rs) 查询节点和设备，挑选主路径已就绪的虚拟网地址。外部应用可把这些地址作为连接候选，仍需独立校验目标服务身份及用户授权。虚拟网地址可变，不能充当持久身份。

```bash
cargo run --locked --offline --manifest-path sdk/Cargo.toml --example discovery -- 127.0.0.1:7747
```

客户端 `unibraid_sdk::Client` 提供异步 `status()`、`devices()`、`channels()`、`events(limit)`。禁用代理和重定向，超时 15 秒，响应上限 8 MiB。仓库内也可用 `braid_core::api_v1::Client`。未启动或关闭接口时应用应保留手动输入虚拟网 IP 的能力。
