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

## 双机低内存配置

适用于双方均已验证 Direct 和 EasyTier 可用的网络。先验证备用路径，分别备份两端的配置和身份，再将下面的段落合并到各自的配置中，逐台重启。若已配置其他常驻通道，请按实际网络调整。此示例不改变未配置设备的默认行为。

```yaml
lazy:
  mode: symmetric
  always_on: [easytier]
  top_k: 1
  idle_peer_k: 1
  probe_strategy: staggered
  probe_interval: 2h
  sleep_grace: 15s
  panic_after: 5s
  rendezvous_interval: 5m
  rendezvous_window: 20s
```

每个对端只选一条额外线路，Direct 独立运行。启动时，若没有已测得的质量差异或用户指定的对端偏好，优先复用常驻通道。不同对端选中不同线路时，实际运行的通道可能超过两条。只有配置过凭据和入口的通道才能被唤醒。

发生断连、定时探测、双方约定的会合窗口或手动唤醒时，内存会增加。断线后的恢复需要等备用路径注册和探测成功。若业务无法接受冷启动等待，把需要随时接管的通道也放入 `always_on`。修改前记录原配置，恢复时还原并重启。

在测试服务的进程环境中设置 `TOKIO_WORKER_THREADS=2` 限制主运行时的工作线程，Linux glibc 还可设置 `MALLOC_ARENA_MAX=2`。这不会限制通道库自行创建的线程。高吞吐出口应单独检查吞吐量和延迟。

## 复测方式

使用同一份完整版、相同的系统隧道、面板和对端列表。对照组只启用 Direct，之后每轮只增加一个通道，重启进程。不可并发运行相同身份的两个实例。分别在第 8、12、16 秒记录状态和内存，另观察稳定运行、唤醒和回落。通过 `braid components --json` 检查实际状态，通过 `braid ping` 和应用访问确认回包。启动失败和成功联网的样本分开记录。

Linux 查看 `/proc/<PID>/smaps_rollup` 中的 Rss、Pss、Pss_File 和 Anonymous。macOS 用 `ps -p <PID> -o rss` 和 `top -l 1 -pid <PID> -stats pid,mem,cmprs`。RSS 包含驻留的代码和文件映射。Anonymous 与 macOS MEM 口径不同，均不能代替 RSS。
