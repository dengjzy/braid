import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { createToaster } from '@ui-sdk/react/toast';
import { expect, it, vi } from 'vitest';
import type { ExitNodeEdit, ExitNodeStatus, Peer, Status } from '../api';
import { ExitPanel } from '../ExitPanel';
import { ExitCheckContext, useExitCheck } from '../ExitHealth';

const baseExit: ExitNodeStatus = {
  advertise: false,
  mode: 'tun',
  allow_lan: true,
  exit_proxy_port: 7736,
  tun_name: 'braid0',
  local_proxy_listen: '127.0.0.1:7736',
  local_proxy_bound: null,
  os_route_active: false,
  proxy_active: false,
};

function peer(overrides: Partial<Peer> = {}): Peer {
  return {
    ip: '10.173.0.10',
    can_exit: true,
    session_ids: [1],
    exit_proxy_port: 7736,
    links: [{ id: 'direct/10.173.0.10:7733', state: 'up', primary: true }],
    ...overrides,
  };
}

function Harness({ exit, peers, onEdit }: {
  exit: ExitNodeStatus;
  peers: Record<string, Peer>;
  onEdit: (edit: ExitNodeEdit) => Promise<void>;
}) {
  const status: Status = { node: 'laptop', overlay_ip: '10.173.0.20', exit_node: exit, peers };
  const inspection = useExitCheck(status, false, false);
  return <ExitCheckContext.Provider value={inspection}>
    <ExitPanel exit={exit} peers={peers} busy={false} onEdit={onEdit} toaster={createToaster()} />
  </ExitCheckContext.Provider>;
}

it('makes local vs remote scope explicit and keeps manual apply preview', async () => {
  const edits: ExitNodeEdit[] = [];
  const onEdit = vi.fn(async (edit: ExitNodeEdit) => { edits.push(edit); });
  render(<Harness exit={baseExit} peers={{ nas: peer() }} onEdit={onEdit} />);
  const panel = within(screen.getByRole('region', { name: '出网方式' }));

  expect(panel.getByRole('radio', { name: '本机出网' })).toBeChecked();
  expect(panel.getByText('本机网络')).toBeVisible();
  expect(panel.getByText(/不经过远端出口/)).toBeVisible();
  expect(panel.queryByRole('combobox', { name: '出口节点' })).toBeNull();

  fireEvent.click(panel.getByRole('radio', { name: '指定应用' }));
  expect(panel.getByRole('radio', { name: '指定应用' })).toBeChecked();
  expect(panel.getByText('远程出口')).toBeVisible();
  expect(panel.getByText(/仅让使用下方本地代理的应用/)).toHaveTextContent('nas');
  expect(panel.getByRole('combobox', { name: '出口节点' })).toHaveValue('nas');
  expect(panel.getByText('在线且已开放出口')).toBeVisible();
  expect(panel.getByText('10.173.0.10')).toBeVisible();
  expect(panel.getByText('应用后需手动检测')).toBeVisible();
  expect(screen.getByRole('region', { name: '出网方式' })).not.toHaveTextContent(/Internet|公网可达|IP 已切换/);
  expect(onEdit).not.toHaveBeenCalled();

  const apply = panel.getByRole('button', { name: '应用更改' });
  expect(apply).toHaveAttribute('data-agent-confirm', expect.stringContaining('nas'));
  fireEvent.click(apply);
  await waitFor(() => expect(edits).toEqual([{ use_node: 'nas', mode: 'proxy' }]));
  expect(onEdit).toHaveBeenCalledTimes(1);
});

it('requires manual proxy verification and states the limited scope of the result', async () => {
  const exit: ExitNodeStatus = {
    ...baseExit,
    use_node: 'nas',
    mode: 'proxy',
    proxy_active: true,
    local_proxy_bound: '127.0.0.1:7737',
  };
  const fetcher = vi.fn(async (path: string, init?: RequestInit) => {
    expect(path).toBe('/api/exit-node/check');
    expect(init?.method).toBe('POST');
    expect(JSON.parse(String(init?.body))).toEqual({ peer: 'nas', mode: 'proxy' });
    return Response.json({
      mode: 'proxy',
      outcome: 'connected',
      system: {
        http: 'disabled', https: 'disabled', socks: 'disabled',
        http_port: null, https_port: null, socks_port: null, automatic: false,
      },
    });
  });
  vi.stubGlobal('fetch', fetcher);
  render(<Harness exit={exit} peers={{ nas: peer() }} onEdit={vi.fn(async () => {})} />);
  const panel = within(screen.getByRole('region', { name: '出网方式' }));

  expect(fetcher).not.toHaveBeenCalled();
  expect(panel.getByText('尚未手动检测')).toBeVisible();
  const check = panel.getByRole('button', { name: '检测代理出网' });
  expect(check).toHaveAttribute('data-agent-confirm', expect.stringContaining('example.com:443'));
  expect(panel.getByText('手动触发 · 仅按需检测')).toBeVisible();

  fireEvent.click(check);
  const result = (await panel.findByText(/已通过该代理连到 example.com:443/)).closest('[role="status"]')!;
  expect(result).toHaveTextContent('代理路径检测通过');
  expect(result).toHaveTextContent('验证范围：仅本次从本机代理到 example.com:443 的路径');
  expect(result).toHaveTextContent('不代表其他应用或全部流量可用');
  expect(result).toHaveTextContent('也不代表公网出口 IP 已改变');
  expect(result).not.toHaveTextContent(/公网已可达|出口 IP 已切换|已更改 IP/);
  expect(fetcher).toHaveBeenCalledTimes(1);
  expect(panel.getByText('仅代理路径通过')).toBeVisible();
});

it('keeps IPv4 route verification scoped and does not claim reachability or changed IP', async () => {
  const exit: ExitNodeStatus = { ...baseExit, use_node: 'nas', mode: 'tun', os_route_active: true };
  const fetcher = vi.fn(async () => Response.json({ mode: 'tun', route_matches: true }));
  vi.stubGlobal('fetch', fetcher);
  render(<Harness exit={exit} peers={{ nas: peer() }} onEdit={vi.fn(async () => {})} />);
  const panel = within(screen.getByRole('region', { name: '出网方式' }));

  expect(fetcher).not.toHaveBeenCalled();
  fireEvent.click(panel.getByRole('button', { name: '检查系统路由' }));
  const result = (await panel.findByText(/路由经过 Braid/)).closest('[role="status"]')!;
  expect(result).toHaveTextContent('IPv4 路由匹配');
  expect(result).toHaveTextContent('未测试公网连通性');
  expect(result).toHaveTextContent('验证范围：仅本机前往 1.1.1.1 的 IPv4 路由');
  expect(result).toHaveTextContent('不代表公网可达');
  expect(result).toHaveTextContent('也不代表公网出口 IP 已改变');
  expect(result).not.toHaveTextContent(/公网已连通|出口 IP 已切换|已更改 IP/);
  expect(fetcher).toHaveBeenCalledTimes(1);
  expect(panel.getByText('仅 IPv4 路由匹配')).toBeVisible();
});

it('explains a failed proxy verification and gives a concrete next action', async () => {
  const exit: ExitNodeStatus = {
    ...baseExit,
    use_node: 'nas',
    mode: 'proxy',
    proxy_active: true,
    local_proxy_bound: '127.0.0.1:7737',
  };
  const fetcher = vi.fn(async () => Response.json({ mode: 'proxy', outcome: 'timeout', system: null }));
  vi.stubGlobal('fetch', fetcher);
  render(<Harness exit={exit} peers={{ nas: peer() }} onEdit={vi.fn(async () => {})} />);
  const panel = within(screen.getByRole('region', { name: '出网方式' }));

  fireEvent.click(panel.getByRole('button', { name: '检测代理出网' }));
  const result = (await panel.findByText(/代理连接测试超时/)).closest('[role="status"]')!;
  expect(result).toHaveTextContent('代理路径检测未通过');
  expect(result).toHaveTextContent('下一步：确认节点在线后重试');
  expect(result).toHaveTextContent('检查对端网络、防火墙和 DNS');
  expect(panel.getByText(/代理出网测试失败/)).toBeVisible();
  expect(panel.getByText('手动检测未通过')).toBeVisible();
});

it('shows a recovery next step when the manual verification request fails', async () => {
  const exit: ExitNodeStatus = {
    ...baseExit,
    use_node: 'nas',
    mode: 'proxy',
    proxy_active: true,
    local_proxy_bound: '127.0.0.1:7737',
  };
  const fetcher = vi.fn(async () => new Response(JSON.stringify({ error: '节点暂时不可达' }), { status: 503 }));
  vi.stubGlobal('fetch', fetcher);
  render(<Harness exit={exit} peers={{ nas: peer() }} onEdit={vi.fn(async () => {})} />);
  const panel = within(screen.getByRole('region', { name: '出网方式' }));

  fireEvent.click(panel.getByRole('button', { name: '检测代理出网' }));
  const alert = await panel.findByRole('alert');
  expect(alert).toHaveTextContent('检测失败，节点暂时不可达');
  expect(panel.getByText(/下一步：确认本机 Braid 服务与出口节点在线/)).toBeVisible();
  expect(panel.getByRole('button', { name: '检测代理出网' })).toBeEnabled();
  expect(fetcher).toHaveBeenCalledTimes(1);
});
