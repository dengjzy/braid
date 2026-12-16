import type { Config, Peer, PingState } from './api';
import { reachable } from './ExitHealth';

export function connectionAdvice(config: Config | null, peer?: Peer, ping?: PingState) {
  if (ping?.pending) return null;
  if (ping?.error) return '测试没有完成。请先确认本机 Braid 正在运行，再重新测试。';
  const rounds = ping?.result?.rounds;
  if (rounds?.length && rounds.every(r => r.fused_ms == null && !Object.values(r.links).some(ms => ms != null))) {
    return '上次测试没有收到回包。请让对方打开 Braid，确认双方都添加了对方，再重新测试。';
  }
  if (reachable(peer)) return null;
  if (config?.restart_required) return '设置已保存。请先重启 Braid 使配置生效，再检查连接。';
  if (config?.drivers.length && !config.drivers.some(d => d.enabled)) return '还没有启用通道。请在「网络 → 通道」中启用 Direct，保存后重启。';
  if (!peer) return '本机已保存设备，尚未加载。手机配对后请重启 Braid，并确认手机已允许 VPN。';
  if (peer.links.some(l => ['handshaking','pending'].includes(l.state))) return '正在和对方建立连接，请保持两端 Braid 运行。';
  if (!peer.links.length) return '没有发现可用路径。请核对双方是否已互相添加，并确认至少有一个共同启用的通道。';
  return '暂时无法连到对方。请确认两端都已打开 Braid、互相添加了设备。跨网不通时，可先在同一 Wi-Fi 下重试。';
}
