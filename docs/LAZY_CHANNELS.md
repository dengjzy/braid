# 通道按需运行

`lazy.mode` 控制已启用的可选通道何时运行。Direct 使用自己的 UDP 监听。通道休眠会释放对应实例，唤醒后重新初始化，监听端口和连接状态可能变化。

| 模式 | 行为 |
| --- | --- |
| `off` | 默认值。保持已启用通道运行。 |
| `asymmetric` | 本机根据对端活跃度和路径质量决定保留哪些通道。 |
| `symmetric` | 双方通过加密控制消息协调唤醒和保活。 |

首次使用建议保留默认模式。需要控制资源时，先确定一条可靠的常驻路径，再调整 `always_on`、活跃对端的 `top_k` 和空闲对端的 `idle_peer_k`。常驻策略对所有对端生效。

`probe_strategy` 可选 `staggered`、`parallel` 或 `off`。探测会消耗流量和资源。通过 `probe_interval`、`warmup`、`measure` 和 `sleep_grace` 调整探测与休眠时间。配置字段和默认值见 [LazyConfig](../crates/braid-core/src/config.rs)。

在本机运行 `braid components --json` 查看通道状态。可以用 `braid sleep <通道名>` 和 `braid wake <通道名>` 做临时测试，常驻策略仍然生效。测试前确认另一条路径可达，避免中断远程管理。操作后用 `braid ping <节点名>` 检查回包。

实现见[驻留决策](../crates/braid-core/src/lazy.rs)、[通道生命周期](../crates/braid-core/src/engine/channel.rs)和[控制消息](../crates/braid-proto/src/control.rs)。
