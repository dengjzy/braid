import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { DiagnosticsPanel } from '../DiagnosticsPanel';

it('renders the redacted timeline, filters severity, starts sampling and downloads locally', async () => {
  const report = {
    schema: 1, generated_ms: 1234, version: '0.1.0', build_rank: 3, uptime_secs: 67, peer_count: 2, reachable: 1,
    checks: [{ level: 'warn', code: 'single_path' }],
    log: {
      persistent: true, dropped: 0, write_error: false, debug_remaining_secs: 0,
      entries: [
        { event: 'route_switched', level: 'info', timestamp_ms: 1234, driver: 'tailscale', previous_driver: 'direct',
          peer: 123, reason: 'probe_timeout', detection_ms: 310 },
        { event: 'route_switched', level: 'info', timestamp_ms: 1150, driver: 'direct', route_gap_ms: 751 },
        { event: 'route_switched', level: 'info', timestamp_ms: 1100, driver: 'direct', previous_driver: 'direct',
          previous_path: 10, path: 12 },
        { event: 'engine_started', level: 'info', timestamp_ms: 810, run: { id: 5, version: [0,1,0], rank: 23 } },
        { event: 'channel_isolated', level: 'error', timestamp_ms: 1000, driver: 'vnt' },
      ],
    },
  };
  const fetcher = vi.fn(async (url: string, init?: RequestInit) => {
    if (url === '/api/logs/debug') {
      report.log.debug_remaining_secs = 60 * JSON.parse(String(init?.body)).minutes;
      return Response.json({ ok: true });
    }
    return Response.json(report);
  });
  vi.stubGlobal('fetch', fetcher);
  render(<DiagnosticsPanel />);
  expect(await screen.findByText(/Direct → Tailscale/)).toHaveTextContent('310 ms');
  expect(screen.getByText(/只剩一条可用路径/)).toBeVisible();
  expect(screen.getByText(/无可用路径 751 ms/)).toBeVisible();
  expect(screen.getByText(/Direct #a → Direct #c/)).toBeVisible();
  expect(screen.getByText(/v0.1.0 · 构建 23/)).toHaveTextContent('启动编号 00000005');
  fireEvent.change(screen.getByRole('combobox', { name: '日志级别' }), { target: { value: 'error' } });
  expect(screen.queryByText('路径切换')).toBeNull();
  expect(screen.getByText('通道已隔离')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: '采样 10 分钟' }));
  fireEvent.click(await screen.findByRole('button', { name: '停止采样' }));
  await waitFor(() => expect(report.log.debug_remaining_secs).toBe(0));
  const create = vi.fn(() => 'blob:local');
  const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});
  const original = URL.createObjectURL;
  try {
    URL.createObjectURL = create;
    fireEvent.click(screen.getByRole('button', { name: '导出脱敏报告' }));
    expect(create).toHaveBeenCalledWith(expect.any(Blob));
    expect(click).toHaveBeenCalledTimes(1);
    expect(fetcher.mock.calls.every(([url]) => url.startsWith('/api/'))).toBe(true);
  } finally {
    URL.createObjectURL = original;
    click.mockRestore();
  }
});

it('offers a retry when the local diagnostics endpoint is unavailable', async () => {
  vi.stubGlobal('fetch', vi.fn(async () => new Response('unsupported', { status: 404 })));
  render(<DiagnosticsPanel />);
  expect(await screen.findByRole('alert')).toHaveTextContent('请检查服务后重试');
  expect(screen.getByRole('button', { name: '刷新' })).toBeEnabled();
  expect(screen.getByRole('button', { name: '导出脱敏报告' })).toBeDisabled();
});
