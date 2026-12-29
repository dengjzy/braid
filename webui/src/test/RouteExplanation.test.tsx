import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it } from 'vitest';
import { RouteExplanation, type RouteExplanationData, type RouteReason } from '../RouteExplanation';

const primary = 'direct/192.0.2.1:7733';
const backup = 'tailscale/100.64.0.1:7733';
const route: RouteExplanationData = {
  online_paths: 3, primary, backup, packet_bytes: 96, duplicate: true, reason: 'duplicate',
  primary_rtt_ms: 30, backup_rtt_ms: 20, rtt_diff_ms: -10, max_rtt_diff_ms: 150,
  backup_loss_rate: 0.05, max_backup_loss_rate: 0.2,
  projected_egress_bytes: 200, rate_limit_bytes_per_sec: 1024,
};

it('renders nothing when the daemon supplies no explanation', () => {
  const { container, rerender } = render(<RouteExplanation />);
  expect(container).toBeEmptyDOMElement();
  rerender(<RouteExplanation explanation={null} />);
  expect(container).toBeEmptyDOMElement();
});

it('labels a simulated next packet and keeps the signed RTT difference and limits collapsed initially', () => {
  const { container } = render(<RouteExplanation explanation={route} />);
  expect(screen.getByText('交互小包模拟')).toBeVisible();
  expect(screen.getByText('主路和备路各发一份')).toBeVisible();
  expect(container).not.toHaveTextContent('仅走主路');

  const summary = screen.getByText('选路依据');
  const details = summary.closest('details');
  expect(details).not.toHaveAttribute('open');
  expect(screen.getByText(primary)).not.toBeVisible();
  fireEvent.click(summary);
  expect(details).toHaveAttribute('open');
  expect(details).toHaveTextContent(/在线路径\s*3 条/);
  expect(details).toHaveTextContent(/模拟下一包.*96 字节 IPv4 交互小包.*非 SSH 实测/);
  for (const value of [primary, backup, '-10 ms', '需 < 150 ms', '5%', '需 < 20%', '200 B', '需 < 1024 B']) {
    expect(details).toHaveTextContent(value);
  }
  expect(details).toHaveTextContent('近 1 秒发往此节点的总量（含模拟包）');
  fireEvent.click(summary);
  expect(details).not.toHaveAttribute('open');
});

it('distinguishes a missing backup from an unreachable peer', () => {
  const single: RouteExplanationData = {
    ...route, online_paths: 1, duplicate: false, reason: 'no_backup',
    backup: null, backup_rtt_ms: null, rtt_diff_ms: null, backup_loss_rate: null,
  };
  const { container, rerender } = render(<RouteExplanation explanation={single} />);
  expect(container).toHaveTextContent('仅走主路，没有可用备路');
  expect(screen.getByText('没有可用备路')).toBeVisible();
  expect(container).not.toHaveTextContent(backup);

  rerender(<RouteExplanation explanation={{
    ...single, online_paths: 0, reason: 'no_path', primary: null, primary_rtt_ms: null, projected_egress_bytes: null,
  }} />);
  expect(container).not.toHaveTextContent('仅走主路');
  expect(screen.getByText('没有可用路径')).toBeVisible();
  expect(container).not.toHaveTextContent(primary);
  expect(container).not.toHaveTextContent('≥ 1024 B');
});

it('identifies two different Direct addresses in the expanded prediction', () => {
  const second = 'direct/[2001:db8:1234:5678:9abc:def0:1234:5678]:7733';
  render(<RouteExplanation explanation={{ ...route, online_paths: 2, backup: second }} />);
  fireEvent.click(screen.getByText('选路依据'));
  expect(screen.getByText(primary)).toBeVisible();
  expect(screen.getByText(second)).toBeVisible();
  expect(screen.getByText('备路').parentElement).toHaveTextContent(second);
});

const blocked: [RouteReason, Partial<RouteExplanationData>, string, string][] = [
  ['missing_rtt', { backup_rtt_ms: null, rtt_diff_ms: null, backup_loss_rate: null }, '等待主备路径的延迟数据', '未获取'],
  ['rtt_diff_too_high', { backup_rtt_ms: 180, rtt_diff_ms: 150 }, '主备延迟差达到上限', '180 ms'],
  ['backup_loss_too_high', { backup_loss_rate: 0.25 }, '备路丢包率达到上限', '25%'],
  ['rate_limit_reached', { projected_egress_bytes: null }, '近 1 秒的发送量达到双发上限', '≥ 1024 B'],
];

it.each(blocked)('shows the unused backup and the evidence for %s', (reason, changes, message, evidence) => {
  render(<RouteExplanation explanation={{ ...route, ...changes, duplicate: false, reason }} />);
  expect(screen.getByRole('region', { name: '交互包选路' })).toHaveTextContent('仅走主路');
  expect(screen.getByText(message)).toBeVisible();
  const summary = screen.getByText('选路依据');
  fireEvent.click(summary);
  const details = summary.closest('details');
  expect(details).toHaveTextContent('候选备路');
  expect(details).toHaveTextContent(backup);
  expect(details).toHaveTextContent(evidence);
});
