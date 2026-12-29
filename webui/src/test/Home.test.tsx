import { fireEvent, render, screen, within } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import type { Config, Peer, PeerConfig, Status } from '../api';
import { Home } from '../Home';

function makePeer(ip: string, up: boolean, note?: string): Peer {
  return {
    ip,
    note,
    session_ids: up ? [1] : [],
    links: [{ id: 'direct/1', state: up ? 'up' : 'down', primary: true, rtt_ms: up ? 14.4 : null }],
  };
}

function makeConfig(peers: PeerConfig[]): Config {
  return {
    node: 'macbook',
    note: '主力机',
    managed: true,
    overlay: { cidr: '10.173.0.0/16', ip: '10.173.0.1', mtu: 1280, hosts_sync: false },
    drivers: [],
    peers,
    routing: {
      hysteresis: 0.1,
      dup_small_bytes: 0,
      dup_rate_limit_bytes_per_second: 0,
      dup_max_rtt_diff_ms: 0,
      prefer: [],
    },
    paths: {},
  };
}

function makeStatus(peers: Record<string, Peer>): Status {
  return {
    node: 'macbook',
    overlay_ip: '10.173.0.1',
    note: '主力机',
    exit_node: {
      advertise: false,
      use_node: null,
      mode: 'proxy',
      allow_lan: false,
      exit_proxy_port: 8321,
      os_route_active: false,
      proxy_active: false,
    },
    peers,
  };
}

function makePeerConfig(name: string, ip: string, note?: string): PeerConfig {
  return { name, ip, note, static_direct: [], underlay: [] };
}

function renderHome(overrides: Partial<Parameters<typeof Home>[0]> = {}) {
  const callbacks = {
    onPeer: vi.fn(),
    onCopy: vi.fn(),
    onOverview: vi.fn(),
    onMeta: vi.fn(),
    onInvite: vi.fn(),
  };
  const props: Parameters<typeof Home>[0] = {
    config: makeConfig([
      makePeerConfig('nas', '10.173.0.10', '家庭存储'),
      makePeerConfig('office', '10.173.0.11', '办公室'),
      makePeerConfig('pending-box', '10.173.0.12', '刚导入'),
    ]),
    status: makeStatus({
      nas: makePeer('10.173.0.10', true, '家庭存储'),
      office: makePeer('10.173.0.11', false, '办公室'),
    }),
    stale: false,
    ...callbacks,
    ...overrides,
  };
  return { ...render(<Home {...props} />), ...callbacks, props };
}

it('filters devices by all, online, and unreachable while keeping pending out of online/unreachable', () => {
  renderHome();
  const group = screen.getByRole('group', { name: '按状态筛选设备' });
  const allBtn = within(group).getByRole('button', { name: /全部/ });
  const onlineBtn = within(group).getByRole('button', { name: /^在线/ });
  const unreachableBtn = within(group).getByRole('button', { name: /^未连通/ });

  expect(screen.getByText('1 / 3 在线')).toBeVisible();
  expect(allBtn).toHaveAttribute('aria-pressed', 'true');
  expect(onlineBtn).toHaveTextContent('在线 1');
  expect(unreachableBtn).toHaveTextContent('未连通 1');

  const list = screen.getByRole('region', { name: '我的设备' });
  expect(within(list).getByText('nas')).toBeVisible();
  expect(within(list).getByText('office')).toBeVisible();
  expect(within(list).getByText('pending-box')).toBeVisible();
  expect(within(list).getByText('待加载')).toBeVisible();

  const pendingRow = within(list).getByText('pending-box').closest('.desk-row')!;
  expect(pendingRow.querySelector('i')).not.toHaveClass('lit');
  expect(pendingRow.querySelector('i')).not.toHaveClass('off');

  fireEvent.click(unreachableBtn);
  expect(unreachableBtn).toHaveAttribute('aria-pressed', 'true');
  expect(allBtn).toHaveAttribute('aria-pressed', 'false');
  expect(within(list).getByText('office')).toBeVisible();
  expect(within(list).queryByText('nas')).toBeNull();
  expect(within(list).queryByText('pending-box')).toBeNull();

  fireEvent.click(onlineBtn);
  expect(onlineBtn).toHaveAttribute('aria-pressed', 'true');
  expect(within(list).getByText('nas')).toBeVisible();
  expect(within(list).queryByText('office')).toBeNull();
  expect(within(list).queryByText('pending-box')).toBeNull();

  fireEvent.click(allBtn);
  expect(allBtn).toHaveAttribute('aria-pressed', 'true');
  expect(within(list).getByText('nas')).toBeVisible();
  expect(within(list).getByText('office')).toBeVisible();
  expect(within(list).getByText('pending-box')).toBeVisible();
});

it('never marks stale or loading peers as online or offline and disables state filtering when stale', () => {
  const { rerender, props } = renderHome();
  fireEvent.click(screen.getByRole('button', { name: /^未连通/ }));
  const list = screen.getByRole('region', { name: '我的设备' });
  expect(within(list).queryByText('nas')).toBeNull();

  rerender(<Home {...props} stale={true} />);
  expect(screen.queryByRole('group', { name: '按状态筛选设备' })).toBeNull();
  expect(screen.getByText('状态待确认')).toBeVisible();
  expect(within(list).getByText('nas')).toBeVisible();
  expect(within(list).getByText('office')).toBeVisible();
  expect(within(list).getByText('pending-box')).toBeVisible();
  expect(within(list).getAllByText('待确认')).toHaveLength(3);
  expect(within(list).queryByText('在线')).toBeNull();
  expect(within(list).queryByText('未连通')).toBeNull();
  for (const dot of list.querySelectorAll('.desk-state i')) {
    expect(dot).not.toHaveClass('lit');
    expect(dot).not.toHaveClass('off');
  }

  rerender(<Home {...props} status={null} stale={false} />);
  expect(screen.getByText('状态待确认')).toBeVisible();
  expect(within(list).getAllByText('待确认')).toHaveLength(3);
  expect(within(list).queryByText('在线')).toBeNull();
  expect(within(list).queryByText('未连通')).toBeNull();
});

it('gives clear empty search feedback and cross-filter guidance with recovery actions', () => {
  const peerConfigs = Array.from({ length: 6 }, (_, i) =>
    makePeerConfig(`node-${i + 1}`, `10.173.0.${20 + i}`, i === 0 ? '香港机房' : undefined),
  );
  const livePeers: Record<string, Peer> = {};
  peerConfigs.forEach((p, i) => {
    livePeers[p.name] = makePeer(p.ip, i < 4, p.note ?? undefined);
  });

  renderHome({ config: makeConfig(peerConfigs), status: makeStatus(livePeers) });
  const search = screen.getByRole('searchbox', { name: '搜索设备' });

  fireEvent.change(search, { target: { value: 'does-not-exist' } });
  const empty = screen.getByRole('status');
  expect(empty).toHaveTextContent('没有匹配的设备');
  expect(empty).toHaveTextContent('未找到与「does-not-exist」匹配的名称、备注或 IP。');
  fireEvent.click(within(empty).getByRole('button', { name: '清除搜索' }));
  expect(search).toHaveValue('');
  expect(within(screen.getByRole('region',{ name: '我的设备' })).getByText('node-1')).toBeVisible();

  fireEvent.change(search, { target: { value: '香港机房' } });
  expect(within(screen.getByRole('region',{ name: '我的设备' })).getByText('node-1')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: /^未连通/ }));
  const crossEmpty = screen.getByRole('status');
  expect(crossEmpty).toHaveTextContent('在未连通设备中未找到匹配项');
  expect(crossEmpty).toHaveTextContent('全部设备中有 1 台匹配');

  fireEvent.click(within(crossEmpty).getByRole('button', { name: '查看全部设备' }));
  expect(within(screen.getByRole('region',{ name: '我的设备' })).getByText('node-1')).toBeVisible();
  expect(search).toHaveValue('香港机房');
});

it('explains empty unreachable filter when all peers are online or pending', () => {
  const { rerender, props } = renderHome({
    config: makeConfig([makePeerConfig('nas', '10.173.0.10')]),
    status: makeStatus({ nas: makePeer('10.173.0.10', true) }),
  });

  fireEvent.click(screen.getByRole('button', { name: /^未连通/ }));
  const empty = screen.getByRole('status');
  expect(empty).toHaveTextContent('当前没有未连通的设备');
  expect(empty).toHaveTextContent('全部 1 台设备当前均已连通。');

  rerender(
    <Home
      {...props}
      config={makeConfig([makePeerConfig('nas', '10.173.0.10'), makePeerConfig('new-peer', '10.173.0.15')])}
      status={makeStatus({ nas: makePeer('10.173.0.10', true) })}
    />,
  );
  expect(screen.getByRole('status')).toHaveTextContent('另有 1 台设备状态待加载');

  fireEvent.click(screen.getByRole('button', { name: '查看全部设备' }));
  expect(within(screen.getByRole('region',{ name: '我的设备' })).getByText('nas')).toBeVisible();
  expect(within(screen.getByRole('region',{ name: '我的设备' })).getByText('new-peer')).toBeVisible();
});

it('preserves device, copy, meta, exit, and invite callbacks', () => {
  const { onPeer, onCopy, onOverview, onMeta, onInvite, rerender, props } = renderHome();
  fireEvent.click(screen.getByRole('button', { name: '复制本机 IP 10.173.0.1' }));
  expect(onCopy).toHaveBeenCalledWith('10.173.0.1');

  fireEvent.click(screen.getByRole('button', { name: '编辑本机备注与标签' }));
  expect(onMeta).toHaveBeenCalledTimes(1);

  fireEvent.click(screen.getByRole('button', { name: '复制 nas IP 10.173.0.10' }));
  expect(onCopy).toHaveBeenCalledWith('10.173.0.10');

  fireEvent.click(screen.getByRole('button', { name: '查看 nas 详情' }));
  expect(onPeer).toHaveBeenCalledWith('nas');

  fireEvent.click(screen.getByText('管理出口'));
  expect(onOverview).toHaveBeenCalledTimes(1);

  rerender(<Home {...props} config={makeConfig([])} status={makeStatus({})} />);
  fireEvent.click(screen.getByRole('button', { name: '创建网络' }));
  expect(onInvite).toHaveBeenCalledTimes(1);
});

it('explains the initialized network on first run and wires both real invite callbacks', () => {
  const onInvite = vi.fn();
  const onImport = vi.fn();
  renderHome({
    config: makeConfig([]),
    status: makeStatus({}),
    onInvite,
    onImport,
  });

  expect(screen.getByText('本机网络已初始化')).toBeVisible();
  expect(screen.getByRole('heading', { name: '邀请设备加入你的私有网络' })).toBeVisible();
  expect(screen.getByText('这是第一台设备')).toBeVisible();
  expect(screen.getByText('我收到了邀请')).toBeVisible();
  expect(screen.queryByText('1 / 0 在线')).toBeNull();

  fireEvent.click(screen.getByRole('button', { name: '创建网络' }));
  fireEvent.click(screen.getByRole('button', { name: '扫码加入' }));
  expect(onInvite).toHaveBeenCalledTimes(1);
  expect(onImport).toHaveBeenCalledTimes(1);
});

it('shows real connection quality and triggers connectivity test from an online device', () => {
  const onTest = vi.fn();
  const peer = makePeer('10.173.0.10', true, '家庭存储');
  peer.links = [{ id: 'direct/1', state: 'up', primary: true, rtt_ms: 18.6, relay: true, loss_rate: 0.25 }];
  renderHome({
    config: makeConfig([makePeerConfig('nas', '10.173.0.10', '家庭存储')]),
    status: makeStatus({ nas: peer }),
    onTest,
  });

  const list = screen.getByRole('region', { name: '我的设备' });
  expect(within(list).getByText('Direct · 中继 · 丢包 25%')).toBeVisible();
  const testButton = screen.getByRole('button', { name: '测试 nas 连通性' });
  expect(testButton).toHaveTextContent('19 ms');
  fireEvent.click(testButton);
  expect(onTest).toHaveBeenCalledWith('nas');
});

it('moves filter focus without changing selection and clears search on Escape', () => {
  renderHome();
  const buttons = within(screen.getByRole('group', {name:'按状态筛选设备'})).getAllByRole('button');
  buttons[0].focus();
  fireEvent.keyDown(buttons[0], {key:'ArrowLeft'});
  expect(buttons[2]).toHaveFocus();
  expect(buttons[0]).toHaveAttribute('aria-pressed','true');
  fireEvent.keyDown(buttons[2], {key:'Home'});
  expect(buttons[0]).toHaveFocus();
  const search = screen.getByRole('searchbox');
  fireEvent.change(search,{target:{value:'nas'}});
  fireEvent.keyDown(search,{key:'Escape'});
  expect(search).toHaveValue('');
});

it('offers a channel fix only when no saved channel is enabled', () => {
  const config=makeConfig([]);
  config.drivers=[{driver:'direct',enabled:false,credentials:[]}];
  const onChannels=vi.fn();
  renderHome({config,status:makeStatus({}),onChannels});
  fireEvent.click(screen.getByRole('button',{name:'设置通道'}));
  expect(onChannels).toHaveBeenCalledOnce();
  expect(screen.queryByText(/自动选路/)).toBeNull();
});

it('does not mistake saved peers or an up link without a session for a connected device', () => {
  const peer=makePeer('10.173.0.10',true);
  peer.session_ids=[];
  const {props,rerender}=renderHome({config:makeConfig([makePeerConfig('nas',peer.ip)]),status:makeStatus({nas:peer})});
  expect(screen.getByText(/已保存 nas · 等待连接/)).toBeVisible();
  expect(screen.getByText(/互相添加/)).toBeVisible();
  rerender(<Home {...props} status={makeStatus({nas:{...peer,session_ids:[1]}})} />);
  expect(screen.queryByText(/等待连接/)).toBeNull();
});

it('distinguishes a pending or stale saved sync setting from manual pairing', () => {
  const { props, rerender } = renderHome({onMembership: vi.fn()});
  const config = {...props.config!, mesh:{sync_metadata:true,sync_peers:true}, restart_required:true};
  rerender(<Home {...props} config={config}/>);
  const entry = screen.getByRole('button', {name:/本机节点同步/});
  expect(entry).toHaveTextContent('待重启');
  expect(entry).not.toHaveTextContent('接纳可信设备介绍的新节点');
  config.restart_required = false;
  config.mesh.sync_peers = false;
  rerender(<Home {...props} config={config}/>);
  expect(entry).toHaveTextContent('仅手动配对');
  rerender(<Home {...props} config={config} configStale/>);
  expect(entry).toHaveTextContent('同步状态待确认');
});
