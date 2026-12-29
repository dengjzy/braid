# 日志与诊断

适用于当前开发分支。已发布的 v0.1.0 没有这些新命令，可先用 `braid --help` 核对。正在运行的节点可以打开「设置 → 日志与诊断」。所有检查和导出都在本机完成。

## 从一次连接失败开始

1. 运行 `braid doctor --live`。它通过本地管理接口检查系统隧道、出口、通道隔离、对端可达性和日志写入。如果使用了自定义管理套接字，请在命令后加 `--admin-sock PATH`。
2. 若已配对的设备名为 `nas`，运行 `braid doctor --live --peer nas`。需要确认具体应用时，运行 `braid doctor --live --peer nas --port 443`。只有认证探测有回包后才会从本机虚拟地址发起 TCP 连接。端口连通不能验证 HTTP 或 TLS 的应用层行为。
3. 运行 `braid logs --level warn --limit 50` 检查警告和错误。查看全过程请用 `braid logs --limit 200`。路径变化会记录通道、原因和检测耗时。`route_gap_ms` 表示路由器从失去最后一条可用路径到重新选出主路径所用的时间。首次连接和直接切换备用路径不会生成该字段。
4. 问题间歇出现时，运行 `braid logs --debug-minutes 10`。每 10 秒按通道记录一次累计收发字节、丢弃和错误数。可设置 1 至 30 分钟，传 0 提前结束。重启后停止采样。采样不会修改 `RUST_LOG`。
5. 运行 `braid diagnose --export report.json`，在本地检查 JSON 后自行决定是否分享。不指定文件名时使用 `braid-diagnostics.json`，不会覆盖已有文件。省略 `--export` 将报告打印到标准输出。

若需要在报告里附上指定服务的检查结果，运行 `braid diagnose --peer nas --port 443 --export nas-check.json`。`probe.fused_ms` 是认证探测往返时间，`probe.tcp_connect_ms` 是新建 TCP 连接的耗时。检查失败时也能导出报告。`tcp_connected` 为 `null` 表示未尝试连接，为 `false` 表示已尝试但失败。报告不包含被测设备名和端口。是否恢复了原有长连接仍需通过应用本身确认。

`doctor` 支持 `--json`。仅有警告时退出码为 0，检查失败为 1，命令参数错误为 2。没有配置对端、部分对端不在线或处于 `--no-tun` 管理模式会产生警告。明确指定的对端或应用探测失败会产生错误。

节点停机时，运行 `braid doctor --config ./braid.yaml` 检查配置和身份，运行 `braid logs --config ./braid.yaml --limit 100 --json` 读取历史。离线命令不会启动节点。查看完整归档时可在本机读取轮转文件。

## 持久化和隐私

可选配置的默认值如下。更改后重启节点。

```yaml
logging:
  persist: true
  retention_days: 14
  file_kib: 1024
  files: 4
  metrics: false
```

- 有配置目录时，事件写入其下的 `state/logs/events.jsonl`。按文件大小轮转，最新归档为 `events.jsonl.1`。单文件范围 64 至 16384 KiB，文件总数含当前文件，范围 1 至 10。调低上限不会主动清理过去超出编号的归档。Unix 上新建的日志目录权限为 0700，日志文件为 0600。
- 日志按时间和总容量共同限制。保留时间可设为 1 至 365 天。已过期事件会立即从查询和报告中排除。开启持久化时，后台线程在启动及之后每小时清理过期记录。节点停机或磁盘写入失败时，旧文件可能仍保留在磁盘上。
- 每条新事件附带程序版本、构建序号和本次启动的随机编号 `run.id`。可用 `peer` 和 `path` 在同一启动编号内关联设备、路径和报告里的链路质量。重新启动后匿名编号会改变。
- 内存窗口保留最新 512 条，列表按从新到旧排列。CLI 的 `--level` 设最低级别，依次为 `debug`、`info`、`warn` 和 `error`。面板可在最近 200 条里筛选单个级别。关闭持久化只保留本次运行的内存窗口，已有文件不会被删除。
- 独立线程异步写入，队列满或磁盘不可用时保留内存窗口。检查 `write_error` 和 `dropped`，排查磁盘空间、权限和同一目录的重复实例。异常断电可能丢失最近尚未刷盘的记录。
- 诊断报告采用固定字段，包含版本、运行时间、资源占用、通道计数、链路质量、检查结果和最近 200 条事件。最多摘要列出 128 个对端，每个对端最多 12 条路径。设备代号仅在同一次运行内稳定。报告不采集配置文件、私钥、票据、节点名称、IP、端点、会话 ID 或第三方原始报错。时间、流量和设备数量仍可能反映使用习惯。
- 系统日志（例如 `journalctl -u braid.service`）保留详细运行信息，可能出现名称、地址和报错。它们与诊断报告分开保存。请勿直接公开系统日志、`status`、`events`、`components`、配置和备份。

## 本地接口

沿用面板的回环地址、来源和访问校验。仅在启用面板时可用。示例使用默认地址。

```bash
curl -fsS 'http://127.0.0.1:7735/api/logs?limit=50&level=warn'
curl -fsS http://127.0.0.1:7735/api/diagnostics
curl -fsS -H 'Content-Type: application/json' -d '{"minutes":10}' http://127.0.0.1:7735/api/logs/debug
# 仅在 logging.metrics 为 true 时提供
curl -fsS http://127.0.0.1:7735/api/metrics
```

指标采用 Prometheus 文本格式。可以按通道查看 `braid_channel_tx_bytes_total`、`braid_channel_rx_dropped_total`、队列和错误数。节点级指标包括 `braid_peers_reachable`、`braid_rss_bytes`、`braid_log_dropped_total` 等。没有逐设备标签。指标不会自行推送到外部服务。
