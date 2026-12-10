import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { App } from '../App';
import { agent } from '../agent';
import { DRIVERS } from '../api';
import type { Component, Config, ExitNodeEdit, ExitNodeStatus, Status } from '../api';

const direct = 'direct/192.168.1.10:7733';
const tailscale = 'tailscale/100.64.0.10:7733';
const localTicket = 'braid1:current-ticket';
const remoteTicket = 'braid1:remote-ticket';

function fixture(exitConfig?: Partial<ExitNodeStatus>) {
  const config: Config = {
    node: 'laptop',
    note: '主力笔记本',
    tags: ['主力'],
    public_key: 'ed25519:laptop',
    direct_endpoints: ['192.168.1.20:7733'],
    managed: true,
    restart_required: false,
    overlay: { cidr: '10.173.0.0/16', ip: '10.173.0.20', mtu: 1200, hosts_sync: true, split_dns: false },
    mesh: { sync_metadata: true, sync_peers: true },
    drivers: DRIVERS.map(driver => ({
      driver,
      enabled: driver === 'direct' || driver === 'tailscale',
      listen: driver === 'direct' ? '[::]:7733' : null,
      listen_port: 7733,
      binary: driver === 'direct' ? 'built in' : `/var/lib/braid/bin/braid-${driver}`,
      credentials: driver === 'tailscale' ? [{ name: 'auth_key', present: false, source: 'not configured' }] : [],
      options: driver === 'easytier' ? { network_name: 'work', ip: '10.144.0.1', peers: [] } : {},
    })),
    peers: [{
      name: 'nas',
      ip: '10.173.0.10',
      note: '客厅小主机',
      tags: ['家用', 'NAS'],
      public_key: 'ed25519:nas',
      static_direct: ['192.168.1.10:7733'],
      underlay: [{ driver: 'tailscale', addresses: ['100.64.0.10:7733'] }],
    }],
    routing: {
      hysteresis: 0.15, dup_small_bytes: 512, dup_rate_limit_bytes_per_second: 131072,
      dup_max_rtt_diff_ms: 150, prefer: [{ peer: 'nas', drivers: ['direct', 'tailscale'] }],
    },
    paths: {
      config: '/tmp/braid.yaml', identity: '/tmp/identity.key', state: '/tmp/state', socks: '/tmp/agent.sock',
    },
  };
  const status: Status = {
    node: 'laptop',
    overlay_ip: '10.173.0.20',
    note: '主力笔记本',
    tags: ['主力'],
    peers: {
      nas: {
        ip: '10.173.0.10',
        note: '客厅小主机',
        tags: ['家用', 'NAS'],
        session_ids: [123, 456],
        links: [
          { id: direct, state: 'up', mode: 'active_probe', rtt_ms: 1.4, loss_rate: 0, jitter_ms: 0.2, cost: 1.4, primary: true },
          { id: tailscale, state: 'down', mode: 'idle_probe', rtt_ms: 8.3, loss_rate: .1, cost: 10, backup: true },
        ],
      },
    },
  };
  const components: Component[] = [
    { driver: 'direct', direct_addr: '[::]:7733' },
    {
      driver: 'tailscale', binary: '/var/lib/braid/bin/braid-tailscale',
      sidecar: { pid: 4242, start: { self_underlay_ip: '100.64.0.20' }, restart_count: 2, restart_delay_ms: 500 },
    },
  ];

  if (exitConfig) {
    status.exit_node = {
      advertise: false, mode: 'tun', allow_lan: true, exit_proxy_port: 7736,
      local_proxy_listen: '127.0.0.1:7736', os_route_active: false, proxy_active: false, ...exitConfig,
    };
    status.peers.nas.can_exit = true;
    config.exit_node = status.exit_node;
  }

  const fetcher = vi.fn(async (path: string, init?: RequestInit) => {
    const url = new URL(path, 'http://127.0.0.1');
    const json = (value: unknown) => new Response(JSON.stringify(value));
    if (url.pathname === '/api/config') return json(config);
    if (url.pathname === '/api/status') return json(status);
    if (url.pathname === '/api/components') return json(components);
    if (url.pathname === '/api/exit-node' && init?.method === 'POST' && status.exit_node) {
      const { clear_use_node, ...changes }: ExitNodeEdit = JSON.parse(String(init.body));
      const exit = { ...status.exit_node, ...changes };
      if (clear_use_node) exit.use_node = null;
      exit.os_route_active = Boolean(exit.use_node && exit.mode === 'tun');
      exit.proxy_active = Boolean(exit.use_node && exit.local_proxy_listen);
      status.exit_node = config.exit_node = exit;
      return json({ ok: true, restart_required: false, exit_node: exit });
    }
    if (url.pathname === '/api/events') return json([
      { peer: 'nas', timestamp: 1699999999000, old_link: tailscale, new_link: direct, reason: 'better_cost', detection_ms: 82 },
    ]);
    if (url.pathname === '/api/invite') return json({
      ticket: localTicket, node: 'laptop', overlay_ip: '10.173.0.20', public_key: 'ed25519:laptop', direct: config.direct_endpoints,
    });
    if (url.pathname === '/api/ticket/preview') return json({
      ticket: {
        version: 1, node: 'lab', overlay_ip: '10.173.0.30', public_key: 'ed25519:lab', direct: ['192.168.1.30:7733'],
      },
      already_exists: false, conflict: null,
    });
    if (url.pathname === '/api/join' && init?.method === 'POST') {
      config.peers.push({
        name: 'lab', ip: '10.173.0.30', public_key: 'ed25519:lab',
        static_direct: ['192.168.1.30:7733'], underlay: [],
      });
      return json({ ok: true, restart_required: false, hot_applied: true, synced: true, peer: 'lab' });
    }
    if (url.pathname.startsWith('/api/nodes/') && url.pathname.endsWith('/meta') && init?.method === 'PUT') {
      const target = decodeURIComponent(url.pathname.slice('/api/nodes/'.length, -'/meta'.length));
      const { note, tags } = JSON.parse(String(init.body));
      const now = Date.now();
      if (target === config.node) {
        config.note = note;
        config.tags = tags;
        config.meta_updated_ms = now;
        status.note = note;
        status.tags = tags;
        status.meta_updated_ms = now;
      } else {
        const peer = config.peers.find((p) => p.name === target);
        if (peer) { peer.note = note; peer.tags = tags; peer.meta_updated_ms = now; }
        if (status.peers[target]) { status.peers[target].note = note; status.peers[target].tags = tags; status.peers[target].meta_updated_ms = now; }
      }
      return json({ ok: true, restart_required: false, synced: true, node: target, note, tags, meta_updated_ms: now });
    }
    if (url.pathname === '/api/ping') {
      const { peer, count } = JSON.parse(String(init?.body));
      return json({ peer, rounds: Array.from({ length: count }, () => ({ links: { [direct]: 1.2, [tailscale]: null }, fused_ms: 1.3 })) });
    }
    if (url.pathname === '/api/overlay' && init?.method === 'POST') {
      const { node, ...overlay } = JSON.parse(String(init.body));
      config.node = node;
      Object.assign(config.overlay, overlay);
      config.restart_required = true;
      return json({ ok: true, restart_required: true });
    }
    if (url.pathname === '/api/restart' && init?.method === 'POST') return json({ ok: true });
    return new Response(JSON.stringify({ error: `Unexpected request ${path}` }), { status: 404 });
  });
  vi.stubGlobal('fetch', fetcher);
  return { config, status, fetcher };
}

function selectTab(name: string) {
  fireEvent.click(screen.getByRole('tab', { name }));
}

beforeEach(() => {
  window.history.replaceState(null, '', '/');
  localStorage.clear();
});

it('renders V2+V3 fusion overview, filters Links & Events, and displays all drivers in Settings accordion', async () => {
  fixture();
  render(<App />);
  expect(await screen.findByRole('region', { name: '网络拓扑' })).toBeVisible();
  expect(screen.getByRole('region', { name: '节点 nas' })).toBeVisible();
  expect(screen.getByRole('button', { name: '编辑 nas 备注与标签' })).toHaveTextContent('客厅小主机');

  // Expand inline endpoint matrix
  const nasCard = screen.getByRole('region', { name: '节点 nas' });
  fireEvent.click(within(nasCard).getByRole('button', { name: '展开 nas 明细' }));
  expect(within(nasCard).getByText('192.168.1.10:7733')).toBeVisible();

  selectTab('链路');
  expect(window.location.hash).toBe('#links');
  const table = within(screen.getByRole('region', { name: '全部链路表' }));
  expect(table.getAllByRole('row')).toHaveLength(3);
  fireEvent.input(screen.getByLabelText('搜索链路'), { target: { value: '192.168.1.10' } });
  expect(table.getAllByRole('row')).toHaveLength(2);
  expect(table.getByText('192.168.1.10:7733')).toBeVisible();

  fireEvent.click(screen.getByRole('radio', { name: '切换日志' }));
  const timeline = await screen.findByLabelText('路由切换日志');
  expect(timeline).toHaveTextContent('切至更优线路');
  expect(timeline).toHaveTextContent('192.168.1.10:7733');

  selectTab('设置');
  expect(screen.getByLabelText('本机名')).toHaveValue('laptop');
  selectTab('通道');
  for (const name of ['Direct', 'Tailscale', 'NetBird', 'EasyTier', 'VNT', 'ZeroTier']) {
    expect(screen.getByRole('button', { name: new RegExp(name) })).toBeVisible();
  }
  expect(screen.getByText('PID 4242', { exact: false })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: /Tailscale/ }));
  expect(screen.getByLabelText('Tailscale 密钥', { exact: true })).toBeInTheDocument();
  selectTab('路由');
  expect(screen.getByLabelText('切换迟滞')).toBeVisible();
  selectTab('系统与 Agent');
  expect(screen.getByRole('heading', { name: 'Agent Bridge 与 WebMCP' })).toBeVisible();
});

it('shows the bound proxy port in the overview and topology when the preferred port is busy', async () => {
  fixture({ use_node: 'nas', mode: 'proxy', proxy_active: true, local_proxy_bound: '127.0.0.1:50123' });
  render(<App />);
  const strip = within(await screen.findByRole('region', { name: '当前出口' }));
  expect(strip.getByText('代理 127.0.0.1:50123')).toBeVisible();
  const topology = within(screen.getByRole('region', { name: '网络拓扑' }));
  expect(topology.getByText('代理 50123')).toBeVisible();
});

it('selects an exit from its card, switches modes and disconnects from the overview', async () => {
  const { fetcher } = fixture({});
  render(<App />);
  const card = within(await screen.findByRole('region', { name: '节点 nas' }));
  const topology = await screen.findByRole('region', { name: '网络拓扑' });
  expect(card.getByText('EXIT')).toBeVisible();
  expect(screen.queryByRole('region', { name: '当前出口' })).toBeNull();
  const enable = card.getByRole('button', { name: '设为出口 nas' });
  expect(enable).toHaveAttribute('data-agent-confirm');
  fireEvent.click(enable);

  const strip = within(await screen.findByRole('region', { name: '当前出口' }));
  expect(fetcher).toHaveBeenCalledWith('/api/exit-node', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ use_node: 'nas' }),
  }));
  expect(strip.getByText('nas')).toBeVisible();
  expect(strip.getByText('(10.173.0.10)')).toBeVisible();
  expect(strip.getByText('L3 全局')).toBeVisible();
  expect(card.getByRole('button', { name: '取消出口 nas' })).toHaveAttribute('data-agent-confirm');
  expect(topology).toHaveTextContent('Internet');

  const proxy = strip.getByRole('button', { name: '切到代理' });
  await waitFor(() => expect(proxy).toBeEnabled());
  fireEvent.click(proxy);
  expect(await strip.findByText('代理 127.0.0.1:7736')).toBeVisible();
  expect(fetcher).toHaveBeenCalledWith('/api/exit-node', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ mode: 'proxy' }),
  }));
  const globalMode = strip.getByRole('button', { name: '切到 L3' });
  expect(globalMode).toHaveAttribute('data-agent-confirm');
  await waitFor(() => expect(globalMode).toBeEnabled());
  fireEvent.click(globalMode);
  expect(await strip.findByText('L3 全局')).toBeVisible();
  expect(fetcher).toHaveBeenCalledWith('/api/exit-node', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ mode: 'tun' }),
  }));
  const disconnect = strip.getByRole('button', { name: '断开出口' });
  expect(disconnect).toHaveAttribute('data-agent-confirm', '确定断开出口节点，恢复本机直连出网？');
  await waitFor(() => expect(disconnect).toBeEnabled());
  fireEvent.click(disconnect);
  await waitFor(() => expect(screen.queryByRole('region', { name: '当前出口' })).toBeNull());
  expect(fetcher).toHaveBeenCalledWith('/api/exit-node', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ clear_use_node: true }),
  }));
  expect(topology).not.toHaveTextContent('Internet');
  expect(card.getByRole('button', { name: '设为出口 nas' })).toBeVisible();
});

it('shows route and proxy warnings even when the chosen exit stops advertising', async () => {
  const { status, fetcher } = fixture({
    use_node: 'nas', os_route_error: '系统路由权限不足', proxy_error: '代理端口已占用',
  });
  status.peers.nas.can_exit = false;
  render(<App />);
  const strip = within(await screen.findByRole('region', { name: '当前出口' }));
  expect(strip.getByText('系统路由权限不足')).toBeVisible();
  expect(strip.getByText('代理端口已占用')).toBeVisible();
  const card = within(screen.getByRole('region', { name: '节点 nas' }));
  expect(card.queryByText('EXIT')).toBeNull();
  fireEvent.click(card.getByRole('button', { name: '取消出口 nas' }));
  await waitFor(() => expect(screen.queryByRole('region', { name: '当前出口' })).toBeNull());
  expect(fetcher).toHaveBeenCalledWith('/api/exit-node', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ clear_use_node: true }),
  }));
});

it('disables remote exit selection until local advertising has been stopped', async () => {
  const { fetcher } = fixture({ advertise: true, exit_proxy_port: 9898 });
  render(<App />);
  const strip = await screen.findByRole('region', { name: '当前出口' });
  expect(strip).toHaveTextContent('本机已开放为出口节点 · 代理端口 9898');
  expect(screen.getByRole('region', { name: '网络拓扑' })).toHaveTextContent('EXIT 出口中');
  const card = within(screen.getByRole('region', { name: '节点 nas' }));
  const enable = card.getByRole('button', { name: '设为出口 nas' });
  expect(enable).toBeDisabled();
  expect(enable).toHaveAttribute('title', '本机正开放为出口，请先关闭');
  const stop = within(strip).getByRole('button', { name: '关闭出口' });
  expect(stop).toHaveAttribute('data-agent-confirm');
  fireEvent.click(stop);
  await waitFor(() => expect(enable).toBeEnabled());
  expect(fetcher).toHaveBeenCalledWith('/api/exit-node', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ advertise: false }),
  }));
  expect(screen.queryByRole('region', { name: '当前出口' })).toBeNull();
});

it('keeps failed exit edits on the initiating card and allows retry', async () => {
  const { fetcher } = fixture({});
  render(<App />);
  const card = within(await screen.findByRole('region', { name: '节点 nas' }));
  const enable = card.getByRole('button', { name: '设为出口 nas' });
  let respond!: (response: Response) => void;
  fetcher.mockImplementationOnce(() => new Promise<Response>((resolve) => { respond = resolve; }));
  fireEvent.click(enable);
  expect(enable).toBeDisabled();
  expect(enable).toHaveTextContent('正在应用…');
  await act(async () => respond(new Response(JSON.stringify({ error: '节点已离线' }), { status: 400 })));
  expect(await card.findByRole('alert')).toHaveTextContent('节点已离线');
  expect(enable).toBeEnabled();
  expect(screen.queryByRole('region', { name: '当前出口' })).toBeNull();
  fireEvent.click(enable);
  expect(await screen.findByRole('region', { name: '当前出口' })).toBeVisible();
  expect(card.queryByRole('alert')).toBeNull();
});

it('requires Agent approval before setting a remote exit node', async () => {
  const { fetcher } = fixture({});
  render(<App />);
  await screen.findByRole('button', { name: '设为出口 nas' });
  let result!: ReturnType<typeof agent.act>;
  await act(async () => { result = agent.act({ steps: [{ ref: '设为出口 nas', action: 'press' }] }); });
  const approval = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
  expect(approval).toHaveTextContent('确定使用 nas 作为出口节点？');
  expect(fetcher.mock.calls.some(([url]) => url === '/api/exit-node')).toBe(false);
  fireEvent.click(within(approval).getByRole('button', { name: '允许执行' }));
  expect((await act(() => result)).ok).toBe(true);
  expect(await screen.findByRole('region', { name: '当前出口' })).toBeVisible();
  expect(fetcher).toHaveBeenCalledWith('/api/exit-node', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ use_node: 'nas' }),
  }));
});

it('keeps a live exit edit when an earlier status poll delivers fresh link measurements', async () => {
  const { status, fetcher } = fixture({});
  vi.useFakeTimers();
  await act(async () => { render(<App />); });
  const card = within(screen.getByRole('region', { name: '节点 nas' }));
  const beforeEdit = structuredClone(status);
  beforeEdit.peers.nas.links[0].rtt_ms = 7.8;
  let releasePoll!: (response: Response) => void;
  const readStatus = new Promise<Response>((resolve) => { releasePoll = resolve; });
  const serve = fetcher.getMockImplementation()!;
  let holdStatus = true;
  fetcher.mockImplementation((path, init) => {
    if (path === '/api/status' && holdStatus) {
      holdStatus = false;
      return readStatus;
    }
    return serve(path, init);
  });
  await act(() => vi.advanceTimersByTimeAsync(1_500));
  expect(holdStatus).toBe(false);
  await act(async () => { fireEvent.click(card.getByRole('button', { name: '设为出口 nas' })); });
  expect(screen.getByRole('region', { name: '当前出口' })).toHaveTextContent('nas');
  await act(async () => { releasePoll(Response.json(beforeEdit)); });
  expect(screen.getByRole('region', { name: '当前出口' })).toHaveTextContent('nas');
  expect(card.getByText('7.8', { exact: true })).toBeVisible();

  status.exit_node!.use_node = null;
  status.peers.nas.links[0].rtt_ms = 4.2;
  await act(() => vi.advanceTimersByTimeAsync(1_500));
  expect(screen.queryByRole('region', { name: '当前出口' })).toBeNull();
  expect(card.getByText('4.2', { exact: true })).toBeVisible();
});

it('edits node note & tags live and filters nodes by tag', async () => {
  const { fetcher } = fixture();
  render(<App />);
  fireEvent.click(await screen.findByRole('button', { name: '编辑 nas 标签' }));
  const dialog = await screen.findByRole('dialog', { name: /nas · 备注与标签/ });
  fireEvent.input(within(dialog).getByLabelText('节点备注'), { target: { value: '机房主力存储' } });
  fireEvent.input(within(dialog).getByLabelText('添加新标签'), { target: { value: '存储' } });
  fireEvent.click(within(dialog).getByRole('button', { name: '添加' }));
  fireEvent.click(within(dialog).getByRole('button', { name: '保存 nas 备注与标签' }));

  await waitFor(() => expect(fetcher).toHaveBeenCalledWith('/api/nodes/nas/meta', expect.objectContaining({
    method: 'PUT',
    body: JSON.stringify({ note: '机房主力存储', tags: ['家用', 'NAS', '存储'] }),
  })));
  await waitFor(() => expect(screen.getByRole('button', { name: '编辑 nas 备注与标签' })).toHaveTextContent('机房主力存储'));

  // Filter by newly added tag
  const filterGroup = screen.getByRole('group', { name: '按标签筛选节点' });
  fireEvent.click(within(filterGroup).getByRole('button', { name: /#存储/ }));
  expect(screen.getByRole('region', { name: '节点 nas' })).toBeVisible();
});

it('shows the node detail drawer and interactive per-round Ping results', async () => {
  const { fetcher } = fixture();
  render(<App />);
  fireEvent.click(await screen.findByRole('button', { name: '展开 nas 明细' }));
  fireEvent.click(screen.getByRole('button', { name: '详情 / 测速' }));
  const drawer = await screen.findByRole('dialog', { name: 'nas · 节点详情' });
  expect(within(drawer).getByRole('heading', { name: '全部链路' })).toBeVisible();
  fireEvent.click(within(drawer).getByRole('button', { name: '执行 nas 测速' }));
  const rounds = await within(drawer).findByRole('region', { name: '测速结果' });
  expect(within(rounds).getAllByRole('row')).toHaveLength(4);
  expect(fetcher).toHaveBeenCalledWith('/api/ping', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ peer: 'nas', count: 3 }),
  }));
});

it('previews a remote ticket and requires approval before an Agent joins it', async () => {
  const { fetcher } = fixture();
  window.history.replaceState(null, '', '#settings');
  render(<App />);
  await screen.findByLabelText('本机名');
  selectTab('节点管理');
  fireEvent.click(screen.getByRole('button', { name: /添加节点 \/ 邀请码/ }));
  const dialog = await screen.findByRole('dialog', { name: /添加节点 \/ 邀请码/ });
  await waitFor(() => expect(within(dialog).getByDisplayValue(localTicket)).toBeInTheDocument());
  fireEvent.click(within(dialog).getByRole('tab', { name: /导入节点邀请码/ }));
  fireEvent.input(within(dialog).getByRole('textbox', { name: '节点邀请码' }), { target: { value: remoteTicket } });
  fireEvent.click(within(dialog).getByRole('button', { name: '校验邀请码' }));
  expect(await within(dialog).findByText('10.173.0.30')).toBeVisible();
  expect(fetcher).toHaveBeenCalledWith('/api/ticket/preview', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ ticket: remoteTicket }),
  }));

  let result!: ReturnType<typeof agent.act>;
  await act(async () => {
    result = agent.act({ steps: [{ ref: '确认添加节点', action: 'press' }] });
  });
  const confirmation = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
  expect(confirmation).toHaveTextContent('lab');
  expect(fetcher.mock.calls.some(([url]) => url === '/api/join')).toBe(false);
  fireEvent.click(within(confirmation).getByRole('button', { name: '允许执行' }));
  expect((await act(() => result)).ok).toBe(true);
  expect(await screen.findByRole('rowheader', { name: /lab/ })).toBeVisible();
});

it('keeps an edited form, open ticket dialog and draft through 1.5-second config and status polling', async () => {
  const { config, status, fetcher } = fixture();
  window.history.replaceState(null, '', '#settings');
  vi.useFakeTimers();
  await act(async () => { render(<App />); });
  const node = screen.getByLabelText('本机名');
  fireEvent.input(node, { target: { value: 'operator-draft' } });
  config.node = 'remote-config-update';
  config.overlay.mtu = 1280;
  status.peers.nas.links[0].rtt_ms = 5.2;

  await act(() => vi.advanceTimersByTimeAsync(1499));
  expect(fetcher.mock.calls.filter(([url]) => url === '/api/status')).toHaveLength(1);
  await act(() => vi.advanceTimersByTimeAsync(1));
  expect(fetcher.mock.calls.filter(([url]) => url === '/api/status')).toHaveLength(2);
  expect(fetcher.mock.calls.filter(([url]) => url === '/api/config')).toHaveLength(2);
  expect(node).toHaveValue('operator-draft');
  selectTab('节点管理');
  fireEvent.click(screen.getByRole('button', { name: /添加节点 \/ 邀请码/ }));
  const dialog = screen.getByRole('dialog', { name: /添加节点 \/ 邀请码/ });
  fireEvent.click(within(dialog).getByRole('tab', { name: /导入节点邀请码/ }));
  const draft = within(dialog).getByRole('textbox', { name: '节点邀请码' });
  fireEvent.input(draft, { target: { value: remoteTicket } });

  await act(() => vi.advanceTimersByTimeAsync(3_000));
  expect(screen.getByRole('dialog', { name: /添加节点 \/ 邀请码/ })).toBe(dialog);
  expect(draft).toHaveValue(remoteTicket);
  expect(fetcher.mock.calls.filter(([url]) => url === '/api/status')).toHaveLength(4);
});

it('discovers closed views and navigates and filters through the mounted Agent Bridge', async () => {
  fixture();
  render(<App />);
  await screen.findByRole('region', { name: '节点 nas' });
  const snapshots = agent.snapshot();
  const navigation = snapshots.find(item => item.component === 'tabs' && item.items?.some(choice => choice.value === 'links'));
  expect(navigation?.items?.map(choice => choice.label)).toEqual(['总览', '链路', '设置']);
  const found = await waitFor(() => agent.query({ closed: true }), { timeout: 15_000 });
  expect(found).toEqual(expect.arrayContaining([
    expect.objectContaining({ component: 'input', label: '搜索链路', offPage: true }),
    expect.objectContaining({ label: '本机名', offPage: true }),
  ]));
  expect(screen.getByRole('tab', { name: '总览' })).toHaveAttribute('aria-selected', 'true');

  const result = await waitFor(() => agent.act({
    steps: [
      { ref: navigation!.ref, action: 'setValue', args: ['links'] },
      { ref: '搜索链路', action: 'setValue', args: ['100.64.0.10'] },
    ],
  }), { timeout: 4_000 });
  expect(result).toMatchObject({ ok: true });
  expect(screen.getByLabelText('搜索链路')).toHaveValue('100.64.0.10');
  const matrix = within(screen.getByRole('region', { name: '全部链路表' }));
  expect(matrix.getAllByRole('row')).toHaveLength(2);
  expect(matrix.getByText('100.64.0.10:7733')).toBeVisible();
}, 20_000);

it('requires Agent approval for an overlay save and the subsequent supervised restart', async () => {
  const { fetcher } = fixture();
  window.history.replaceState(null, '', '#settings');
  render(<App />);
  const node = await screen.findByLabelText('本机名');
  fireEvent.input(node, { target: { value: 'new-node' } });
  const save = agent.snapshot().find(item => item.label === '保存网络设置' && !item.offPage);
  expect(save?.confirm).toMatch(/braid\.yaml/);
  let result!: ReturnType<typeof agent.act>;
  await act(async () => { result = agent.act({ steps: [{ ref: save!.ref, action: 'press' }] }); });
  const confirmation = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
  expect(fetcher.mock.calls.some(([url]) => url === '/api/overlay')).toBe(false);
  fireEvent.click(within(confirmation).getByRole('button', { name: '允许执行' }));
  expect((await act(() => result)).ok).toBe(true);
  await waitFor(() => expect(fetcher).toHaveBeenCalledWith('/api/overlay', expect.objectContaining({
    method: 'POST', body: expect.stringContaining('"node":"new-node"'),
  })));
  fireEvent.click(await screen.findByRole('button', { name: /立即重启/ }));
  const restartDialog = await screen.findByRole('alertdialog', { name: '重启 Braid 服务？' });
  expect(within(restartDialog).getByRole('button', { name: '确认重启' })).toBeVisible();
  await act(async () => { result = agent.act({ steps: [{ ref: '确认重启', action: 'press' }] }); });
  const restartApproval = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
  expect(restartApproval).toHaveTextContent('隧道连接将短暂中断');
  expect(fetcher.mock.calls.some(([url]) => url === '/api/restart')).toBe(false);
  fireEvent.click(within(restartApproval).getByRole('button', { name: '拒绝' }));
  expect((await act(() => result)).ok).toBe(false);
  expect(fetcher.mock.calls.some(([url]) => url === '/api/restart')).toBe(false);
  expect(restartDialog).toBeVisible();
});
