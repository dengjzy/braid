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

function fixture(exitConfig?: Partial<ExitNodeStatus>, cleanupError?: string) {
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
    { driver: 'direct', state:'running', direct_addr: '[::]:7733' },
    {
      driver: 'tailscale', state:'running',
      sidecar: { start: { self_underlay_ip: '100.64.0.20' }, restart_count: 2, restart_delay_ms: 500 },
    },
  ];

  if (exitConfig) {
    status.exit_node = {
      advertise: false, mode: 'tun', allow_lan: true, exit_proxy_port: 7736, tun_name: 'braid0',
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
      exit.os_route_active = exit.advertise || Boolean(exit.use_node && exit.mode === 'tun');
      exit.local_proxy_bound = exit.use_node && exit.local_proxy_listen
        ? (changes.local_proxy_listen ?? exit.local_proxy_bound ?? exit.local_proxy_listen)
        : null;
      exit.proxy_active = exit.advertise || Boolean(exit.local_proxy_bound && exit.use_node && status.peers[exit.use_node]?.can_exit);
      exit.os_route_error = clear_use_node ? cleanupError ?? null : null;
      exit.proxy_error = null;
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
  return { config, status, components, fetcher };
}

function selectTab(name: string) {
  fireEvent.click(screen.getByRole('tab', { name }));
}

beforeEach(() => {
  window.history.replaceState(null, '', '/#overview');
  localStorage.clear();
});

it('renders V2+V3 fusion overview, filters Links & Events, and displays all drivers in Network accordion', async () => {
  const {status}=fixture();
  status.pid=4242;
  render(<App />);
  expect(screen.getByRole('button', { name: 'Braid 设备首页' })).toHaveTextContent(/^Braid$/);
  expect(await screen.findByRole('region', { name: '网络拓扑' })).toBeVisible();
  expect(screen.getByRole('region', { name: '节点 nas' })).toBeVisible();
  expect(screen.getByRole('button', { name: '编辑 nas 备注与标签' })).toHaveTextContent('客厅小主机');

  // Expand inline endpoint matrix
  const nasCard = screen.getByRole('region', { name: '节点 nas' });
  expect(within(nasCard).queryByText('NetBird')).toBeNull();
  expect(within(nasCard).getByText('Tailscale')).toBeVisible();
  expect(within(nasCard).getByText('断开')).toBeVisible();
  fireEvent.click(within(nasCard).getByRole('button', { name: '展开 nas 明细' }));
  expect(within(nasCard).getByText('192.168.1.10:7733')).toBeVisible();

  selectTab('连接质量');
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
  expect(screen.getByRole('switch', { name: '省电模式' })).not.toBeChecked();
  expect(screen.getByRole('switch', { name: 'Split DNS' })).toBeDisabled();
  expect(screen.getByText(/暂未实现分流解析/)).toBeVisible();
  selectTab('网络');
  selectTab('通道');
  for (const name of ['Direct', 'Tailscale', 'NetBird', 'EasyTier', 'VNT', 'ZeroTier']) {
    expect(screen.getByRole('button', { name: new RegExp(name) })).toBeVisible();
  }
  expect(screen.getByLabelText('通道列表')).not.toHaveTextContent('PID');
  fireEvent.click(screen.getByRole('button', { name: /Tailscale/ }));
  expect(screen.getByLabelText('Tailscale 密钥', { exact: true })).toBeInTheDocument();
  selectTab('设置');
  selectTab('高级设置');
  expect(screen.getByLabelText('切换迟滞')).toBeVisible();
  expect(screen.getByText(/评分相同时/)).toBeVisible();
  selectTab('进程信息');
  expect(screen.getByRole('region', {name:'运行详情'})).toHaveTextContent(/PID\s*4242/);
  selectTab('Agent');
  expect(screen.getByRole('heading', { name: 'Agent Bridge 与 WebMCP' })).toBeVisible();
});

it('treats a sleeping channel as normal in the overview, link filters, and settings', async () => {
  const { status, components } = fixture();
  status.peers.nas.links[1] = { id: tailscale, state: 'asleep' };
  status.peers.nas.links.push({ id: 'direct/192.168.1.99:7733', state: 'down' });
  components[1] = { driver: 'tailscale', state: 'sleeping', residency: [], sidecar: null };
  render(<App />);
  expect(await screen.findByRole('button', { name: /Tailscale.*按需休眠/ })).toBeVisible();
  expect(within(screen.getByRole('region', { name: '节点 nas' })).getByText('按需休眠')).toBeVisible();
  selectTab('连接质量');
  const matrix = within(screen.getByRole('region', { name: '全部链路表' }));
  fireEvent.click(screen.getByRole('radio', { name: '异常' }));
  expect(matrix.getByText('断开')).toBeVisible();
  expect(matrix.queryByText('按需休眠')).toBeNull();
  fireEvent.click(screen.getByRole('radio', { name: '休眠' }));
  expect(matrix.getByText('按需休眠')).toBeVisible();
  expect(matrix.queryByText('断开')).toBeNull();
  selectTab('设置');
  selectTab('网络');
  selectTab('通道');
  expect(screen.getByRole('button', { name: /Tailscale/ })).toHaveTextContent('按需休眠');
});

it('shows one process for linked channels and keeps their live details separate from saved settings', async () => {
  const { status, components } = fixture();
  Object.assign(status, { embedded: true, pid: 8123, rss_bytes: 123.5 * 1024 ** 2 });
  components[0] = { driver: 'direct', embedded: true, state: 'running', direct_addr: '[::]:7733' };
  components[1] = {
    driver: 'tailscale', embedded: true, state: 'running', online: true, binary: null, residency: ['nas'],
    sidecar: {
      pid: null, sha256: null, start: { self_underlay_ip: '127.0.0.1', listen_port: 49152 },
      restart_count: 2, key_expiry: '2040-05-01T00:00:00Z',
    },
  };
  // Even stale compatibility fields and saved binary paths must stay hidden.
  components.push({
    driver: 'netbird', state: 'starting', binary: '/old/bin/braid-nb',
    sidecar: { pid: 4242, sha256: 'a'.repeat(64), last_error: '本机端口被占用', restart_delay_ms: 500 },
  }, { driver: 'easytier', embedded: true, state: 'sleeping', sidecar: null },
  { driver: 'vnt', embedded: true, state: 'stopping' });
  render(<App />);
  fireEvent.click(await screen.findByRole('button', { name: /Tailscale.*127\.0\.0\.1/ }));
  expect(screen.queryByRole('region', { name: 'Braid 网络进程' })).toBeNull();
  const channels = screen.getByLabelText('通道列表');
  expect(channels).toHaveTextContent(/实际监听端口\s*49152/);
  expect(screen.getByLabelText('Tailscale 监听端口')).toHaveValue('7733');
  expect(channels).toHaveTextContent('密钥到期');
  expect(screen.getByRole('button', { name: /EasyTier/ })).toHaveTextContent('按需休眠');
  expect(screen.getByRole('button', { name: /VNT/ })).toHaveTextContent('停止中');
  for (const label of [/Direct/, /NetBird/, /EasyTier/, /ZeroTier/]) {
    fireEvent.click(screen.getByRole('button', { name: label }));
  }
  expect(within(channels).getByRole('alert')).toHaveTextContent('本机端口被占用');
  expect(channels).not.toHaveTextContent(/PID|4242|常驻内存|程序|SHA-256|\/bin\/|内置/);
  selectTab('设置');
  selectTab('高级设置');
  selectTab('进程信息');
  const summary = await screen.findByRole('region', { name: 'Braid 网络进程' });
  expect(summary).toHaveTextContent('所有通道共用一个进程，可独立启停');
  expect(summary).toHaveTextContent(/PID\s*8123/);
  expect(summary).toHaveTextContent(/常驻内存\s*123\.5 MiB/);
  const diagnostics = screen.getByRole('region', {name:'运行详情'});
  expect(diagnostics).not.toHaveTextContent(/4242|SHA-256|\/bin\//);
  expect(diagnostics).toHaveTextContent(/通道重启次数\s*2/);
  expect(diagnostics).toHaveTextContent(/常驻原因\s*nas/);
  expect(diagnostics).toHaveTextContent(/重试间隔\s*500 ms/);
  expect(screen.getAllByText('PID')).toHaveLength(1);
  expect(screen.getAllByText('常驻内存')).toHaveLength(1);
});

it('distinguishes an offline running channel and omits unavailable process memory', async () => {
  const { status, components } = fixture();
  Object.assign(status, { embedded: true, pid: 101 });
  components[1] = { driver: 'tailscale', embedded: true, state: 'running', online: false,
    sidecar: { start: { self_underlay_ip: '127.0.0.1', listen_port: 41540 } } };
  render(<App />);
  fireEvent.click(await screen.findByRole('button', { name: /Tailscale.*离线/ }));
  expect(screen.getByRole('button', { name: /^Tailscale/, expanded: true })).toHaveTextContent('运行中 · 离线');
  selectTab('设置');
  selectTab('高级设置');
  selectTab('进程信息');
  const summary = screen.getByRole('region', { name: 'Braid 网络进程' });
  expect(summary).toHaveTextContent(/PID\s*101/);
  expect(summary).not.toHaveTextContent(/内存|MiB/);
});

it('keeps obsolete config paths hidden while the first process and channel polls are pending', async () => {
  const { fetcher, status, config } = fixture();
  let deliver!: (response: Response) => void;
  const pending = new Promise<Response>(resolve => { deliver = resolve; });
  fetcher.mockImplementation(async path => {
    if (path === '/api/status') return pending;
    if (path === '/api/config') return Response.json(config);
    if (path === '/api/updates') return new Response(null, { status: 404 });
    return Response.json([]);
  });
  window.history.replaceState(null, '', '/#components');
  render(<App />);
  fireEvent.click(await screen.findByRole('button', { name: /^Tailscale/ }));
  const channels = screen.getByLabelText('通道列表');
  expect(channels).not.toHaveTextContent(/程序|PID|\/bin\//);
  await act(async () => deliver(Response.json({ ...status, embedded: true, pid: 2121 })));
  selectTab('设置');
  selectTab('高级设置');
  selectTab('进程信息');
  expect(screen.getByRole('region', { name: 'Braid 网络进程' })).toHaveTextContent('2121');
  expect(channels).not.toHaveTextContent(/程序|PID|\/bin\//);
});

it('shows local counters and an unconfirmed stop even without a compatibility snapshot', async () => {
  const { components } = fixture();
  components[0] = {
    driver: 'direct', embedded: true, generation: 3, state: 'stopping', online: false,
    restart_required: true, last_error: 'stop timed out', sidecar: null,
    stats: {
      tx_enqueued: 21, tx_packets: 17, tx_bytes: 1500, tx_queue: 3, tx_dropped: 5, tx_errors: 1,
      rx_packets: 12, rx_bytes: 890, rx_queue: 0, rx_dropped: 2, rx_errors: 0, poll_errors: 4, queue_capacity: 256,
    },
  };
  render(<App />);
  fireEvent.click(await screen.findByRole('button', { name: /Direct.*需重启 Braid/ }));
  const channels = within(screen.getByLabelText('通道列表'));
  expect(channels.getByRole('alert')).toHaveTextContent(/无法确认通道已停止.*重启 Braid.*stop timed out/);
  selectTab('设置');
  selectTab('高级设置');
  selectTab('进程信息');
  const diagnostics = within(screen.getByRole('region', { name: '运行详情' }));
  expect(diagnostics.getByText('实例序号').nextElementSibling).toHaveTextContent('3');
  fireEvent.click(diagnostics.getByText('Direct 本机收发统计'));
  const stats = within(diagnostics.getByRole('table', { name: 'Direct 本机收发统计' }));
  expect(stats.getByRole('row', { name: /数据包/ })).toHaveTextContent(/17\s*12/);
  expect(stats.getByRole('row', { name: /队列占用/ })).toHaveTextContent(/3 \/ 256\s*0 \/ 256/);
  expect(stats.getByRole('row', { name: /本机丢弃/ })).toHaveTextContent(/5\s*2/);
  expect(diagnostics.getByText(/21 个包进入发送队列/)).toHaveTextContent(/状态查询失败 4 次.*无法据此确认对端已收到/);
});

function egress() {
  return within(screen.getByRole('region', { name: '出网方式' }));
}

function exitEdits(fetcher: ReturnType<typeof fixture>['fetcher']) {
  return fetcher.mock.calls
    .filter(([path, init]) => path === '/api/exit-node' && init?.method === 'POST')
    .map(([, init]) => JSON.parse(String(init?.body)) as ExitNodeEdit);
}

function applyExit() {
  const apply = egress().getByRole('button', { name: '应用更改' });
  expect(apply).toBeEnabled();
  expect(apply).toHaveAttribute('data-agent-confirm');
  fireEvent.click(apply);
}

it('shows the bound proxy port in the overview and topology when the preferred port is busy', async () => {
  fixture({ use_node: 'nas', mode: 'proxy', proxy_active: true, local_proxy_bound: '127.0.0.1:50123' });
  render(<App />);
  const panel = await screen.findByRole('region', { name: '出网方式' });
  expect(egress().getByRole('radio', { name: '指定应用' })).toBeChecked();
  expect(panel).toHaveTextContent('127.0.0.1:50123');
  expect(panel).not.toHaveTextContent('127.0.0.1:7736');
  expect(egress().getByRole('button', { name: '复制本地代理地址' })).toBeEnabled();
  expect(egress().getByRole('button', { name: '复制命令' })).toBeEnabled();
  const topology = within(screen.getByRole('region', { name: '网络拓扑' }));
  expect(topology.getByText('应用代理')).toBeVisible();
  expect(topology.getByRole('button', { name: /编辑本机/ })).toHaveTextContent('代理 50123');
  expect(topology.queryByText(/Internet/)).toBeNull();
});

it('only checks on request and distinguishes the macOS proxy on 1082 from Braid on 7737', async () => {
  const { fetcher } = fixture({
    use_node: 'nas', mode: 'proxy', proxy_active: true, local_proxy_bound: '127.0.0.1:7737',
  });
  const serve = fetcher.getMockImplementation()!;
  fetcher.mockImplementation((path, init) => {
    if (path !== '/api/exit-node/check') return serve(path, init);
    return Promise.resolve(Response.json({
      mode: 'proxy', outcome: 'connected',
      system: {
        http: 'other', https: 'other', socks: 'other', automatic: false,
        http_port: 1082, https_port: 1082, socks_port: 1082,
      },
    }));
  });
  render(<App />);
  const panel = await screen.findByRole('region', { name: '出网方式' });
  expect(panel).toHaveTextContent('127.0.0.1:7737');
  expect(panel).not.toHaveTextContent('1082');
  expect(fetcher.mock.calls.some(([url]) => url === '/api/exit-node/check')).toBe(false);
  const check = egress().getByRole('button', { name: '检测代理出网' });
  expect(check).toHaveAttribute('data-agent-confirm', expect.stringContaining('example.com:443'));
  fireEvent.click(check);
  const result = (await egress().findByText(/已通过该代理连到 example.com:443/)).closest('[role="status"]');
  expect(fetcher).toHaveBeenCalledWith('/api/exit-node/check', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ peer: 'nas', mode: 'proxy' }),
  }));
  expect(result).toHaveTextContent('系统 HTTP 和 HTTPS 代理指向其他代理（端口 1082）');
  expect(result).toHaveTextContent('SOCKS 指向其他代理（端口 1082）');
  expect(result).toHaveTextContent('请在应用内指定 127.0.0.1:7737');
  expect(panel).toHaveTextContent('系统代理指向其他地址');
  expect(screen.getByRole('region', { name: '网络拓扑' })).toHaveTextContent('应用代理');
  expect(panel).toHaveTextContent('127.0.0.1:7737');
  fireEvent.click(egress().getByRole('radio', { name: '全局 IPv4' }));
  expect(exitEdits(fetcher)).toEqual([]);
  applyExit();
  await waitFor(() => expect(egress().getByRole('button', { name: '检查系统路由' })).toBeVisible());
  expect(egress().queryByText(/1082/)).toBeNull();
  expect(fetcher.mock.calls.filter(([url]) => url === '/api/exit-node/check')).toHaveLength(1);
});

it('previews card actions, cancels without writing, then submits one complete edit per mode', async () => {
  const { fetcher } = fixture({});
  render(<App />);
  const card = within(await screen.findByRole('region', { name: '节点 nas' }));
  const topology = screen.getByRole('region', { name: '网络拓扑' });
  expect(card.getByText('EXIT')).toBeVisible();
  expect(egress().getByRole('radio', { name: '本机出网' })).toBeChecked();
  fireEvent.click(card.getByRole('button', { name: '设为出口 nas' }));
  expect(egress().getByRole('radio', { name: '指定应用' })).toBeChecked();
  expect(egress().getByRole('combobox', { name: '出口节点' })).toHaveValue('nas');
  expect(egress().queryByRole('button', { name: '复制本地代理地址' })).toBeNull();
  expect(topology).not.toHaveTextContent(/Internet|系统路由|应用代理/);
  fireEvent.click(egress().getByRole('button', { name: '取消' }));
  expect(egress().getByRole('radio', { name: '本机出网' })).toBeChecked();
  expect(exitEdits(fetcher)).toEqual([]);

  fireEvent.click(card.getByRole('button', { name: '设为出口 nas' }));
  applyExit();
  await waitFor(() => expect(egress().getByRole('button', { name: '检测代理出网' })).toBeEnabled());
  expect(exitEdits(fetcher)).toEqual([{ use_node: 'nas', mode: 'proxy' }]);
  expect(screen.getByRole('region', { name: '出网方式' })).toHaveTextContent('127.0.0.1:7736');
  expect(topology).toHaveTextContent('代理 7736');
  expect(topology).not.toHaveTextContent('系统路由');

  fireEvent.click(egress().getByRole('radio', { name: '全局 IPv4' }));
  expect(egress().getByRole('checkbox', { name: '允许局域网直连' })).toBeChecked();
  expect(exitEdits(fetcher)).toHaveLength(1);
  expect(topology).toHaveTextContent('代理 7736');
  applyExit();
  await waitFor(() => expect(egress().getByRole('button', { name: '检查系统路由' })).toBeEnabled());
  expect(exitEdits(fetcher)[1]).toEqual({ use_node: 'nas', mode: 'tun', allow_lan: true });
  expect(topology).toHaveTextContent('系统路由');
  expect(topology).toHaveTextContent('IPv4 已安装');
  expect(topology).not.toHaveTextContent(/Internet|应用代理/);

  fireEvent.click(card.getByRole('button', { name: '取消出口 nas' }));
  expect(egress().getByRole('radio', { name: '本机出网' })).toBeChecked();
  expect(topology).toHaveTextContent('IPv4 已安装');
  expect(exitEdits(fetcher)).toHaveLength(2);
  applyExit();
  await waitFor(() => expect(card.getByRole('button', { name: '设为出口 nas' })).toBeEnabled());
  expect(exitEdits(fetcher)).toHaveLength(3);
  expect(exitEdits(fetcher)[2]).toEqual({ clear_use_node: true });
  expect(topology).not.toHaveTextContent(/Internet|系统路由|应用代理/);
  expect(egress().queryByRole('button', { name: '检查系统路由' })).toBeNull();
});

it('shows route and proxy warnings after withdrawal and clears them only on successful disconnect', async () => {
  const { status, fetcher } = fixture({
    use_node: 'nas', os_route_error: '系统路由权限不足', proxy_error: '代理端口已占用',
  });
  status.peers.nas.can_exit = false;
  render(<App />);
  const panel = await screen.findByRole('region', { name: '出网方式' });
  expect(panel).toHaveTextContent('系统路由权限不足');
  expect(panel).toHaveTextContent('本地代理：代理端口已占用');
  expect(panel).toHaveTextContent('未开放出口');
  expect(egress().queryByRole('button', { name: '检查系统路由' })).toBeNull();
  expect(screen.getByRole('region', { name: '网络拓扑' })).not.toHaveTextContent(/Internet|系统路由|应用代理/);
  const card = within(screen.getByRole('region', { name: '节点 nas' }));
  expect(card.queryByText('EXIT')).toBeNull();
  fireEvent.click(card.getByRole('button', { name: '取消出口 nas' }));
  expect(exitEdits(fetcher)).toEqual([]);
  applyExit();
  await waitFor(() => expect(screen.getByRole('region', { name: '出网方式' })).not.toHaveTextContent(/系统路由权限不足|代理端口已占用/));
  expect(exitEdits(fetcher)).toEqual([{ clear_use_node: true }]);
});

it('blocks selecting an advertised exit without a live session', async () => {
  const { status, fetcher } = fixture({});
  status.peers.nas.session_ids = null;
  render(<App />);
  const pick = await screen.findByRole('button', { name: '设为出口 nas' });
  expect(pick).toBeDisabled();
  fireEvent.click(pick);
  expect(exitEdits(fetcher)).toEqual([]);
});

it('warns about an offline exit even while system routes are installed and keeps disconnect available', async () => {
  const { status } = fixture({ use_node: 'nas', os_route_active: true });
  status.peers.nas.links[0].state = 'down';
  render(<App />);
  const panel = await screen.findByRole('region', { name: '出网方式' });
  expect(panel).toHaveTextContent(/出口节点离线.*系统仍装有出口路由/);
  expect(egress().queryByRole('button', { name: '检查系统路由' })).toBeNull();
  expect(egress().getByRole('radio', { name: '本机出网' })).toBeEnabled();
  expect(screen.getByRole('region', { name: '网络拓扑' })).not.toHaveTextContent(/Internet|系统路由|应用代理/);
});

it('keeps a withdrawn proxy out of topology and prevents copying a stale address', async () => {
  const { status } = fixture({
    use_node: 'nas', mode: 'proxy', proxy_active: true, local_proxy_bound: '127.0.0.1:7737',
  });
  status.peers.nas.can_exit = false;
  render(<App />);
  const panel = await screen.findByRole('region', { name: '出网方式' });
  expect(panel).toHaveTextContent('未开放出口');
  expect(egress().queryByRole('button', { name: '复制本地代理地址' })).toBeNull();
  expect(egress().queryByRole('button', { name: '复制命令' })).toBeNull();
  expect(egress().queryByRole('button', { name: '检测代理出网' })).toBeNull();
  expect(egress().getByRole('radio', { name: '本机出网' })).toBeEnabled();
  expect(screen.getByRole('region', { name: '网络拓扑' })).not.toHaveTextContent(/Internet|系统路由|应用代理/);
});

it('keeps cleanup failures visible after clearing an exit selection', async () => {
  const { status } = fixture({ use_node: 'nas', os_route_active: true }, '清理系统路由失败');
  render(<App />);
  await screen.findByRole('region', { name: '出网方式' });
  fireEvent.click(egress().getByRole('radio', { name: '本机出网' }));
  applyExit();
  await waitFor(() => expect(egress().getByText(/清理系统路由失败/)).toBeVisible());
  expect(status.exit_node?.use_node).toBeNull();
  expect(egress().getByRole('radio', { name: '本机出网' })).toBeChecked();
  expect(egress().getByRole('button', { name: '重试' })).toBeEnabled();
  expect(screen.getByRole('region', { name: '网络拓扑' })).not.toHaveTextContent(/Internet|系统路由|应用代理/);
});

it('disables remote exit selection until local advertising has been stopped in settings', async () => {
  const { fetcher } = fixture({ advertise: true, exit_proxy_port: 9898, os_route_active: true, proxy_active: true });
  render(<App />);
  await screen.findByRole('region', { name: '出网方式' });
  expect(egress().getByRole('radio', { name: '指定应用' })).toBeDisabled();
  expect(egress().getByRole('radio', { name: '全局 IPv4' })).toBeDisabled();
  expect(egress().queryByRole('button', { name: '复制本地代理地址' })).toBeNull();
  expect(screen.getByRole('region', { name: '网络拓扑' })).toHaveTextContent('提供出口');
  expect(screen.getByRole('button', { name: '设为出口 nas' })).toBeDisabled();
  selectTab('设置');
  const settings = await screen.findByRole('region', { name: '出口节点设置' });
  expect(settings).toHaveTextContent('9898');
  const stop = within(settings).getByRole('switch', { name: '开放本机作为出口节点' });
  expect(stop).toHaveAttribute('data-agent-confirm');
  fireEvent.click(stop);
  await waitFor(() => expect(stop).not.toBeChecked());
  expect(exitEdits(fetcher)).toEqual([{ advertise: false }]);
  selectTab('网络');
  await waitFor(() => expect(screen.getByRole('button', { name: '设为出口 nas' })).toBeEnabled());
  expect(egress().getByRole('radio', { name: '指定应用' })).toBeEnabled();
});

it('keeps a failed draft for retry and blocks duplicate submits while pending', async () => {
  const { fetcher } = fixture({});
  render(<App />);
  fireEvent.click(await screen.findByRole('button', { name: '设为出口 nas' }));
  let respond!: (response: Response) => void;
  fetcher.mockImplementationOnce(() => new Promise<Response>((resolve) => { respond = resolve; }));
  const submit = egress().getByRole('button', { name: '应用更改' });
  fireEvent.click(submit);
  expect(submit).toBeDisabled();
  fireEvent.click(submit);
  expect(exitEdits(fetcher)).toHaveLength(1);
  await act(async () => respond(new Response(JSON.stringify({ error: '节点已离线' }), { status: 400 })));
  expect(egress().getByText(/节点已离线/)).toBeVisible();
  expect(egress().getByRole('radio', { name: '指定应用' })).toBeChecked();
  expect(egress().getByRole('combobox', { name: '出口节点' })).toHaveValue('nas');
  expect(screen.getByRole('button', { name: '设为出口 nas' })).toBeEnabled();
  applyExit();
  await waitFor(() => expect(egress().getByRole('button', { name: '检测代理出网' })).toBeEnabled());
  expect(egress().queryByText(/节点已离线/)).toBeNull();
  expect(exitEdits(fetcher)).toHaveLength(2);
});

it('requires Agent approval for application of a previewed exit change', async () => {
  const { fetcher } = fixture({});
  render(<App />);
  fireEvent.click(await screen.findByRole('button', { name: '设为出口 nas' }));
  const apply = egress().getByRole('button', { name: '应用更改' });
  const warning = apply.getAttribute('data-agent-confirm');
  expect(warning).toBeTruthy();
  let result!: ReturnType<typeof agent.act>;
  await act(async () => { result = agent.act({ steps: [{ ref: '应用更改', action: 'press' }] }); });
  const approval = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
  expect(approval).toHaveTextContent(warning!);
  expect(exitEdits(fetcher)).toEqual([]);
  fireEvent.click(within(approval).getByRole('button', { name: '允许执行' }));
  expect((await act(() => result)).ok).toBe(true);
  await waitFor(() => expect(egress().getByRole('button', { name: '检测代理出网' })).toBeEnabled());
  expect(exitEdits(fetcher)).toEqual([{ use_node: 'nas', mode: 'proxy' }]);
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
  await act(async () => { applyExit(); });
  expect(egress().getByRole('button', { name: '检测代理出网' })).toBeVisible();
  await act(async () => { releasePoll(Response.json(beforeEdit)); });
  expect(egress().getByRole('button', { name: '检测代理出网' })).toBeVisible();
  expect(card.getByText('7.8', { exact: true })).toBeVisible();

  Object.assign(status.exit_node!, { use_node: null, proxy_active: false, local_proxy_bound: null });
  status.peers.nas.links[0].rtt_ms = 4.2;
  await act(() => vi.advanceTimersByTimeAsync(1_500));
  expect(egress().getByRole('radio', { name: '本机出网' })).toBeChecked();
  expect(egress().queryByRole('button', { name: '检测代理出网' })).toBeNull();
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
  expect(within(drawer).getByRole('region', { name: '连接概况' })).toHaveTextContent('可用链路');
  expect(within(drawer).getByRole('button', { name: /复制 nas IP/ })).toBeVisible();
  expect(within(drawer).getByRole('heading', { name: '全部链路' })).toBeVisible();
  fireEvent.click(within(drawer).getByRole('button', { name: '执行 nas 测速' }));
  const rounds = await within(drawer).findByRole('region', { name: '测速结果' });
  expect(within(rounds).getAllByRole('row')).toHaveLength(4);
  expect(within(rounds).getByRole('row', { name: /Direct/ })).toHaveTextContent('3/3');
  expect(within(rounds).getByRole('row', { name: /Tailscale/ })).toHaveTextContent('0/3');
  expect(within(rounds).getAllByText('超时')).toHaveLength(3);
  expect(fetcher).toHaveBeenCalledWith('/api/ping', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ peer: 'nas', count: 3 }),
  }));
});

it('opens one report per node from Links and excludes skipped probes from the denominator', async () => {
  const { fetcher } = fixture();
  const serve = fetcher.getMockImplementation()!;
  fetcher.mockImplementation((path, init) => path === '/api/ping'
    ? Promise.resolve(Response.json({ peer: 'nas', rounds: [
        { links: { [direct]: null, [tailscale]: null }, skipped: { [tailscale]: 'sleeping' }, fused_ms: null },
        { links: { [direct]: null, [tailscale]: null }, skipped: { [tailscale]: 'no_session', [direct]: 'send_failed', fused: 'no_route' } },
        { links: { [direct]: null, [tailscale]: null }, skipped: { [tailscale]: 'sleeping' }, fused_ms: null },
      ] }))
    : serve(path, init));
  window.history.replaceState(null, '', '#links');
  render(<App />);
  fireEvent.click(await screen.findByRole('button', { name: '测 nas 全部链路' }));
  const drawer = await screen.findByRole('dialog', { name: 'nas · 节点详情' });
  const report = within(await within(drawer).findByRole('region', { name: '测速结果' }));
  expect(report.getByText('本次探测均无响应。')).toBeVisible();
  const directRow = report.getByRole('row', { name: /Direct/ });
  expect(directRow).toHaveTextContent('0/2');
  expect(directRow).toHaveTextContent('本机发送失败');
  expect(report.getByRole('row', { name: /融合探测/ })).toHaveTextContent('无可用路径');
  expect(within(directRow).getAllByText('超时')).toHaveLength(2);
  const asleepRow = report.getByRole('row', { name: /Tailscale/ });
  expect(asleepRow).toHaveTextContent('未发送');
  expect(within(asleepRow).getAllByText('休眠跳过')).toHaveLength(2);
  expect(asleepRow).toHaveTextContent('无会话跳过');
  expect(asleepRow).not.toHaveTextContent('超时');
});

it('previews a remote ticket and requires approval before an Agent joins it', async () => {
  const { fetcher } = fixture();
  window.history.replaceState(null, '', '#settings');
  render(<App />);
  await screen.findByLabelText('本机名');
  selectTab('节点管理');
  fireEvent.click(screen.getByRole('button', { name: /添加节点 \/ 邀请码/ }));
  const dialog = await screen.findByRole('dialog', { name: /^添加设备$/ });
  expect(within(dialog).getByRole("tab",{name:"扫码配对"})).toHaveAttribute("aria-selected","true");
  fireEvent.click(within(dialog).getByRole("tab",{name:"本机邀请码"}));
  await waitFor(() => expect(within(dialog).getByDisplayValue(localTicket)).toBeInTheDocument());
  expect(dialog).toHaveTextContent('再把对方的邀请码带回这里导入');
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
  const dialog = screen.getByRole('dialog', { name: /^添加设备$/ });
  fireEvent.click(within(dialog).getByRole('tab', { name: /导入节点邀请码/ }));
  const draft = within(dialog).getByRole('textbox', { name: '节点邀请码' });
  fireEvent.input(draft, { target: { value: remoteTicket } });

  await act(() => vi.advanceTimersByTimeAsync(3_000));
  expect(screen.getByRole('dialog', { name: /^添加设备$/ })).toBe(dialog);
  expect(draft).toHaveValue(remoteTicket);
  expect(fetcher.mock.calls.filter(([url]) => url === '/api/status')).toHaveLength(4);
});

it('discovers closed views and navigates and filters through the mounted Agent Bridge', async () => {
  fixture();
  render(<App />);
  await screen.findByRole('region', { name: '节点 nas' });
  const snapshots = agent.snapshot();
  const navigation = snapshots.find(item => item.component === 'tabs' && item.items?.some(choice => choice.value === 'links'));
  const main = snapshots.find(item => item.component === 'tabs' && item.items?.some(choice => choice.value === 'home'));
  expect(main?.items?.map(choice => choice.label)).toEqual(['设备', '网络', '设置']);
  expect(navigation?.items?.map(choice => choice.label)).toEqual(['网络概览', '通道', '连接质量']);
  const found = await waitFor(() => agent.query({ closed: true }), { timeout: 15_000 });
  expect(found).toEqual(expect.arrayContaining([
    expect.objectContaining({ component: 'input', label: '搜索链路', offPage: true }),
    expect.objectContaining({ label: '本机名', offPage: true }),
  ]));
  expect(screen.getByRole('tab', { name: '网络' })).toHaveAttribute('aria-selected', 'true');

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

it('saves the power saving switch through network settings', async () => {
  const { fetcher } = fixture();
  window.history.replaceState(null, '', '#settings');
  render(<App />);
  const toggle = await screen.findByRole('switch', { name: '省电模式' });
  expect(toggle).not.toBeChecked();
  fireEvent.click(toggle);
  expect(toggle).toBeChecked();
  fireEvent.click(screen.getByRole('button', { name: '保存网络设置' }));
  await waitFor(() => expect(fetcher).toHaveBeenCalledWith('/api/overlay', expect.objectContaining({
    method: 'POST', body: expect.stringContaining('"power_saving":true'),
  })));
  expect(await screen.findByRole('button', { name: /立即重启/ })).toBeVisible();
});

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
  expect(restartDialog).not.toHaveTextContent(/systemd|1 秒/);
  await act(async () => { result = agent.act({ steps: [{ ref: '确认重启', action: 'press' }] }); });
  const restartApproval = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
  expect(restartApproval).toHaveTextContent('隧道连接将短暂中断');
  expect(fetcher.mock.calls.some(([url]) => url === '/api/restart')).toBe(false);
  fireEvent.click(within(restartApproval).getByRole('button', { name: '拒绝' }));
  expect((await act(() => result)).ok).toBe(false);
  expect(fetcher.mock.calls.some(([url]) => url === '/api/restart')).toBe(false);
  expect(restartDialog).toBeVisible();
});

it('shares a failed route lookup across panels, hides the path and accepts a fresh check', async () => {
  const { fetcher } = fixture({ use_node: 'nas', os_route_active: true });
  const serve = fetcher.getMockImplementation()!;
  let match = false;
  fetcher.mockImplementation((path, init) => path === '/api/exit-node/check'
    ? Promise.resolve(Response.json({ mode: 'tun', route_matches: match })) : serve(path, init));
  render(<App />);
  const topology = await screen.findByRole('region', { name: '网络拓扑' });
  expect(topology).toHaveTextContent('系统路由');
  fireEvent.click(egress().getByRole('button', { name: '检查系统路由' }));
  expect(await egress().findByText(/测试路由未走出口/)).toBeVisible();
  expect(topology).not.toHaveTextContent('系统路由');
  selectTab('设置');
  await screen.findByRole('region', { name: '出口节点设置' });
  expect(egress().getByText(/路由未经过 Braid/)).toBeVisible();
  match = true;
  fireEvent.click(egress().getByRole('button', { name: '检查系统路由' }));
  expect(await egress().findByText(/未测试公网连通性/)).toBeVisible();
  selectTab('网络');
  expect(egress().getByText(/路由经过 Braid/)).toBeVisible();
  expect(topology).toHaveTextContent('系统路由');
  expect(exitEdits(fetcher)).toHaveLength(0);
});

it('invalidates the proxy report and hides copy controls when the status poll fails', async () => {
  const { fetcher } = fixture({
    use_node: 'nas', mode: 'proxy', local_proxy_bound: '127.0.0.1:8321', proxy_active: true,
  });
  let stale = false;
  const serve = fetcher.getMockImplementation()!;
  fetcher.mockImplementation((path, init) => {
    if (path === '/api/status' && stale) return Promise.reject(new Error('daemon unavailable'));
    if (path === '/api/exit-node/check') return Promise.resolve(Response.json({
      mode: 'proxy', bound: '127.0.0.1:8321', outcome: 'timeout', system: null,
    }));
    return serve(path, init);
  });
  vi.useFakeTimers();
  await act(async () => { render(<App />); });
  const topology = screen.getByRole('region', { name: '网络拓扑' });
  await act(async () => { fireEvent.click(egress().getByRole('button', { name: '检测代理出网' })); });
  expect(egress().getByText(/代理出网测试失败/)).toBeVisible();
  expect(topology).not.toHaveTextContent('应用代理');
  stale = true;
  await act(() => vi.advanceTimersByTimeAsync(1_500));
  expect(egress().getByText(/节点状态已过期/)).toBeVisible();
  expect(egress().queryByRole('button', { name: '复制本地代理地址' })).toBeNull();
  expect(egress().queryByRole('button', { name: '复制命令' })).toBeNull();
  stale = false;
  await act(() => vi.advanceTimersByTimeAsync(1_500));
  expect(egress().queryByText(/代理连接测试超时/)).toBeNull();
  expect(egress().getByRole('button', { name: '检测代理出网' })).toBeEnabled();
  expect(topology).toHaveTextContent('代理 8321');
});

it('does not carry a slow proxy check across a disconnect', async () => {
  const { fetcher } = fixture({
    use_node: 'nas', mode: 'proxy', local_proxy_bound: '127.0.0.1:8321', proxy_active: true,
  });
  const serve = fetcher.getMockImplementation()!;
  let finish!: (response: Response) => void;
  fetcher.mockImplementation((path, init) => path === '/api/exit-node/check'
    ? new Promise<Response>(resolve => { finish = resolve; }) : serve(path, init));
  render(<App />);
  await screen.findByRole('region', { name: '出网方式' });
  fireEvent.click(egress().getByRole('button', { name: '检测代理出网' }));
  fireEvent.click(egress().getByRole('radio', { name: '本机出网' }));
  applyExit();
  await waitFor(() => expect(egress().getByRole('radio', { name: '本机出网' })).toBeEnabled());
  await act(async () => finish(Response.json({ mode: 'proxy', system: null, outcome: 'connected' })));
  expect(egress().queryByText(/已通过该代理/)).toBeNull();
  expect(egress().getByRole('radio', { name: '本机出网' })).toBeChecked();
  expect(exitEdits(fetcher)).toEqual([{ clear_use_node: true }]);
});

it('opens the device page at root and links to diagnostics', async () => {
  window.history.replaceState(null, '', '/');
  fixture({});
  render(<App />);
  expect(await screen.findByText('1 / 1 在线')).toBeVisible();
  expect(screen.getByRole('button', {name:'复制 nas IP 10.173.0.10'})).toBeVisible();
  fireEvent.click(screen.getByText('管理出口'));
  expect(await screen.findByRole('region', {name:'网络拓扑'})).toBeVisible();
});

it('requires an established session before showing a reachable device', async () => {
  window.history.replaceState(null, '', '/');
  const {status}=fixture();
  status.peers.nas.session_ids=[];
  render(<App />);
  expect(await screen.findByText('0 / 1 在线')).toBeVisible();
  expect(within(screen.getByRole('region',{name:'我的设备'})).getByText('未连通')).toBeVisible();
});

it('guides a new user to the real invitation dialog', async () => {
  window.history.replaceState(null, '', '/');
  const {status,config}=fixture();
  status.peers={};
  config.peers=[];
  render(<App />);
  fireEvent.click(await screen.findByRole('button',{name:'创建网络'}));
  expect(await screen.findByRole('dialog',{name:'添加设备'})).toBeVisible();
});

it('distinguishes management-only mode from an active TUN', async () => {
  window.history.replaceState(null, '', '/');
  const {status}=fixture({});
  status.embedded=true;
  delete status.exit_node!.tun_name;
  render(<App />);
  expect(await screen.findByText('管理模式')).toBeVisible();
  fireEvent.click(screen.getByText('如何启用'));
  expect(screen.getByText(/程序目录下的 x64 wintun/)).toBeVisible();
});

it('opens import directly and never submits a local ticket', async () => {
  window.history.replaceState(null, '', '/');
  const {status,config,fetcher}=fixture();
  status.peers={};
  config.peers=[];
  render(<App />);
  fireEvent.click(await screen.findByRole('button',{name:'扫码加入'}));
  const field=await screen.findByRole('textbox',{name:'节点邀请码'});
  await waitFor(() => expect(screen.getByDisplayValue(localTicket)).toBeInTheDocument());
  fireEvent.input(field,{target:{value:localTicket}});
  fireEvent.click(screen.getByRole('button',{name:'校验邀请码'}));
  expect(await screen.findByText(/这是本机邀请码/)).toBeVisible();
  expect(fetcher.mock.calls.some(([url])=>url==='/api/ticket/preview')).toBe(false);
  expect(screen.getByRole('button',{name:'确认添加节点'})).toBeDisabled();
});

it('tests connectivity from the device row on explicit click', async () => {
  window.history.replaceState(null, '', '/');
  const {fetcher}=fixture();
  render(<App />);
  const button=await screen.findByRole('button',{name:'测试 nas 连通性'});
  expect(fetcher.mock.calls.some(([url])=>url==='/api/ping')).toBe(false);
  fireEvent.click(button);
  await waitFor(()=>expect(fetcher).toHaveBeenCalledWith('/api/ping',expect.objectContaining({
    method:'POST',body:JSON.stringify({peer:'nas',count:3}),
  })));
});

it('keeps the activity shortcut on the event log and returns home via the wordmark', async () => {
  fixture();
  render(<App />);
  fireEvent.click(screen.getByRole('button', { name: '查看网络活动' }));
  expect(window.location.hash).toBe('#events');
  fireEvent(window, new HashChangeEvent('hashchange'));
  expect(await screen.findByLabelText('路由切换日志')).toBeVisible();
  fireEvent.click(screen.getByRole('radio', { name: '全部链路' }));
  expect(window.location.hash).toBe('#links');
  fireEvent.click(screen.getByRole('button', { name: 'Braid 设备首页' }));
  expect(window.location.hash).toBe('#home');
  expect(screen.getByRole('region', { name: '我的设备' })).toBeVisible();
});

it('keeps the three main destinations and takes the home exit action directly to network controls', async () => {
  fixture();
  window.history.replaceState(null, '', '/#home');
  render(<App />);
  const main = within(screen.getByRole('tablist', { name: 'Braid 视图' }));
  expect(main.getAllByRole('tab').map(tab => tab.getAttribute('aria-label'))).toEqual(['设备','网络','设置']);
  fireEvent.click(await screen.findByText('管理出口'));
  expect(main.getByRole('tab', { name: '网络' })).toHaveAttribute('aria-selected','true');
  expect(screen.getByRole('region', { name: '网络拓扑' })).toBeVisible();
  selectTab('通道');
  expect(window.location.hash).toBe('#components');
  expect(screen.getByLabelText('通道列表')).toBeVisible();
  selectTab('设置');
  expect(screen.queryByRole('tab', { name: '通道' })).toBeNull();
  selectTab('网络');
  expect(screen.getByRole('tab', { name: '网络概览' })).toHaveAttribute('aria-selected','true');
});

it('keeps advanced tools out of basic settings and opens the selected peer routing preferences', async () => {
  fixture();
  window.history.replaceState(null, '', '/#home');
  render(<App />);
  selectTab('设置');
  await screen.findByRole('tab', { name: '高级设置' });
  expect(screen.getByText('外观')).toBeVisible();
  for (const name of ['路由', '进程信息', 'Agent']) expect(screen.queryByRole('tab', { name })).toBeNull();
  selectTab('设备');
  fireEvent.click(screen.getByRole('button', { name: '查看 nas 详情' }));
  fireEvent.click(await screen.findByRole('button', {name: '查看 nas 路由'}));
  expect(screen.getByRole('tab', { name:'高级设置', selected:true })).toBeVisible();
  const draft = screen.getByLabelText('nas 通道优先顺序');
  expect(draft.closest('.settings-highlight')).toBeVisible();
  fireEvent.input(draft, {target:{value:'tailscale, direct'}});
  selectTab('Agent');
  expect(screen.getByRole('heading',{name:'Agent Bridge 与 WebMCP'})).toBeVisible();
  selectTab('设备');
  selectTab('设置');
  expect(screen.getByRole('tab', { name: '常规', selected: true })).toBeVisible();
  expect(screen.queryByRole('heading', { name: 'Agent Bridge 与 WebMCP' })).toBeNull();
  selectTab('高级设置');
  selectTab('路由');
  expect(screen.getByLabelText('nas 通道优先顺序')).toHaveValue('tailscale, direct');
});

it('guides a first join through confirmation and returning the local QR without claiming connectivity', async () => {
  const {status,config,fetcher}=fixture();
  status.peers={};
  config.peers=[];
  window.history.replaceState(null,'','/#home');
  render(<App/>);
  fireEvent.click(await screen.findByRole('button',{name:'扫码加入'}));
  fireEvent.input(screen.getByLabelText('节点邀请码'), {target:{value:remoteTicket}});
  fireEvent.click(screen.getByRole('button',{name:'校验邀请码'}));
  await screen.findByText('10.173.0.30');
  expect(fetcher.mock.calls.some(([url]) => url==='/api/join')).toBe(false);
  fireEvent.click(screen.getByRole('button',{name:'确认添加节点'}));
  expect(await screen.findByText(/已保存 lab。请让对方扫描/)).toBeVisible();
  expect(screen.getByRole('img',{name:'本机配对二维码'})).toBeVisible();
  fireEvent.click(screen.getByRole('button',{name:'关闭邀请码窗口'}));
  expect(await screen.findByText(/已保存 lab · 等待连接/)).toBeVisible();
});

it('separates LAN, public P2P and individual DERP paths in connection quality', async () => {
  const { status } = fixture();
  status.peers.nas.links = [
    { id: 'direct/192.168.1.99:7733', direct_kind: 'lan', state: 'up', primary: true },
    { id: 'direct/203.0.113.4:7733', direct_kind: 'p2p', state: 'down' },
    { id: 'direct/derp@a.example.org', direct_kind: 'derp', state: 'up', relay: true },
    { id: 'direct/derp@b.example.org', direct_kind: 'derp', state: 'down', relay: true },
  ];
  render(<App />);
  await screen.findByRole('region', { name: '节点 nas' });
  selectTab('连接质量');
  const matrix = within(screen.getByRole('region', { name: '全部链路表' }));
  expect(matrix.getByText('局域网直连')).toBeVisible();
  expect(matrix.getByText('公网 P2P')).toBeVisible();
  expect(matrix.getAllByText('DERP 中继')).toHaveLength(2);
  expect(matrix.getByText('a.example.org')).toBeVisible();
  expect(matrix.getByText('b.example.org')).toBeVisible();
});

it('clears a previous session’s test results when the same peer reconnects', async () => {
  window.history.replaceState(null, '', '/');
  const {status} = fixture();
  render(<App />);
  fireEvent.click(await screen.findByRole('button',{name:'测试连接'}));
  expect(await screen.findByRole('button',{name:'重新测试'})).toBeVisible();
  status.peers.nas.session_ids = [789, 234];
  expect(await screen.findByRole('button',{name:'测试连接'},{timeout:3600})).toBeVisible();
  expect(screen.queryByText(/融合回包/)).toBeNull();
});

it('shows the probe result when using the same device shortcut from the activity tab', async () => {
  window.history.replaceState(null, '', '/');
  fixture();
  render(<App />);
  fireEvent.click(await screen.findByRole('tab',{name:'活动记录'}));
  fireEvent.click(screen.getByRole('button',{name:'测试 nas 连通性'}));
  expect(await screen.findByText(/融合回包/)).toBeVisible();
  expect(screen.getByRole('tab',{name:'连接路径'})).toHaveAttribute('aria-selected','true');
});

it('shows local membership policy and links to the real sync control without changing it', async () => {
  window.history.replaceState(null, '', '/');
  const {fetcher} = fixture();
  render(<App />);
  const policy = await screen.findByRole('button',{name:/本机节点同步.*接纳可信设备介绍的新节点/});
  fireEvent.click(policy);
  expect(await screen.findByRole('switch',{name:'加密自动同步新节点'})).toBeChecked();
  expect(fetcher.mock.calls.some(([,init])=>init?.method && init.method!=='GET')).toBe(false);
});
