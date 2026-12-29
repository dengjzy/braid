import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { createToaster } from '@ui-sdk/react/toast';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../App';
import { Home } from '../Home';
import { MembershipPanel } from '../MembershipPanel';
import { SettingsDialogs } from '../SettingsDialogs';
import type { Config, Membership, Status } from '../api';

function config(enabled: boolean): Config {
  return {
    node: 'desk',
    managed: false,
    overlay: { cidr: '10.42.0.0/24', ip: '10.42.0.1', mtu: 1200, hosts_sync: false },
    mesh: { sync_metadata: false, sync_peers: enabled },
    drivers: [], peers: [], paths: {},
    routing: { hysteresis: 0.1, dup_small_bytes: 0, dup_rate_limit_bytes_per_second: 0, dup_max_rtt_diff_ms: 0, prefer: [] },
  };
}

function services() {
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({ ticket: 'braid1:sample', node: 'desk', direct: [] })));
  return { refresh: vi.fn(async () => {}), toaster: createToaster(), onClose: vi.fn() };
}

it('explains both directions of peer sync and updates on config refresh without losing a draft', async () => {
  const props = { ...services(), dialog: { kind: 'ticket' } as const };
  const { rerender } = render(<SettingsDialogs {...props} config={config(true)} />);
  const invite = within(screen.getByRole('dialog', { name: '添加设备' }));
  expect(invite.getByText(/本机节点同步已开启/)).toHaveTextContent(/介绍新节点.*自动接纳/);
  fireEvent.click(invite.getByRole('tab', { name: '导入节点邀请码' }));
  const draft = invite.getByRole('textbox', { name: '节点邀请码' });
  fireEvent.input(draft, { target: { value: 'braid1:example' } });
  rerender(<SettingsDialogs {...props} config={{ ...config(false), managed: true }} />);
  expect(invite.getByText(/本机节点同步已关闭/)).toHaveTextContent(/手动配对.*不会自动收发/);
  expect(invite.getByRole('button', { name: '确认添加节点' }))
    .toHaveAttribute('data-agent-confirm', expect.stringContaining('不会自动收发'));
  expect(draft).toHaveValue('braid1:example');
  expect(await invite.findByDisplayValue('braid1:sample')).toBeInTheDocument();
  expect(fetch).toHaveBeenCalledTimes(1);
});

it('does not assume saved, missing or stale settings describe current membership policy', async () => {
  const props = { ...services(), dialog: { kind: 'ticket' } as const };
  const { rerender } = render(<SettingsDialogs {...props} config={{ ...config(false), restart_required: true }} />);
  const invite = within(screen.getByRole('dialog', { name: '添加设备' }));
  expect(invite.getByText(/已保存的节点同步设置为关闭/)).toHaveTextContent('重启前可能仍按旧设置运行');
  expect(invite.queryByText(/本机节点同步已关闭/)).toBeNull();
  rerender(<SettingsDialogs {...props} config={{ ...config(true), mesh: undefined }} />);
  expect(invite.getByText(/本机节点同步状态未知/)).toBeVisible();
  rerender(<SettingsDialogs {...props} config={config(false)} configStale />);
  expect(invite.getByText(/本机节点同步状态未知/)).toHaveTextContent(/同步开启时.*自动接纳/);
  expect(await invite.findByDisplayValue('braid1:sample')).toBeInTheDocument();
});

it.each([true, false])('clarifies that removal is local when automatic peer sync is %s', (enabled) => {
  render(<SettingsDialogs {...services()} config={config(enabled)} dialog={{ kind: 'remove', peer: 'nas' }} />);
  const dialog = screen.getByRole('alertdialog', { name: '移除节点 nas？' });
  expect(dialog).toHaveTextContent(/仅从本机配置移除.*重启后生效.*不支持全网撤销/);
  expect(dialog).toHaveTextContent(enabled ? '本机节点同步已开启。可信设备' : '本机节点同步已关闭。同步开启时');
  expect(within(dialog).getByRole('button', { name: '确认移除 nas' }))
    .toHaveAttribute('data-agent-confirm', expect.stringContaining('其他设备仍会保留该节点'));
  expect(fetch).not.toHaveBeenCalled();
});

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  window.history.replaceState(null, '', '/#home');
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function appConfig(overrides: Partial<Config> = {}): Config {
  return {
    node: 'desk',
    public_key: 'ed25519:desk-full-key',
    managed: true,
    restart_required: false,
    overlay: { cidr: '10.42.0.0/24', ip: '10.42.0.1', mtu: 1200, hosts_sync: false },
    mesh: { sync_metadata: true, sync_peers: true },
    drivers: [{ driver: 'direct', enabled: true, credentials: [] }],
    peers: [
      { name: 'nas', ip: '10.42.0.2', public_key: 'ed25519:nas-full-key', static_direct: [], underlay: [] },
      { name: 'phone', ip: '10.42.0.3', public_key: 'ed25519:phone-full-key', static_direct: [], underlay: [] },
    ],
    paths: {},
    routing: { hysteresis: 0.1, dup_small_bytes: 0, dup_rate_limit_bytes_per_second: 0, dup_max_rtt_diff_ms: 0, prefer: [] },
    ...overrides,
  };
}

function appStatus(cfg: Config): Status {
  return {
    node: cfg.node,
    overlay_ip: cfg.overlay.ip,
    peers: Object.fromEntries(cfg.peers.map((peer) => [
      peer.name,
      {
        ip: peer.ip,
        session_ids: [1],
        links: [{ id: 'direct/192.168.1.2:7733', state: 'up', primary: true, rtt_ms: 5.2 }],
      },
    ])),
  };
}

function personalMembership(): Membership {
  return {
    mode: 'personal',
    role: null,
    network_id: null,
    owner_key: null,
    revision: 0,
    members: [
      { name: 'desk', ip: '10.42.0.1', public_key: 'ed25519:desk-full-key', role: 'member' },
      { name: 'nas', ip: '10.42.0.2', public_key: 'ed25519:nas-full-key', role: 'member' },
    ],
    pending: 0,
  };
}

function managedMembership(role: 'owner' | 'admin' | 'member', pending = 0): Membership {
  return {
    mode: 'managed',
    role,
    network_id: 'net-unibraid-01',
    owner_key: 'ed25519:owner-full-key-9999',
    revision: 4,
    members: [
      { name: 'owner-box', ip: '10.42.0.1', public_key: 'ed25519:owner-full-key-9999', role: 'owner' },
      { name: 'ops-admin', ip: '10.42.0.2', public_key: 'ed25519:admin-full-key-8888', role: 'admin' },
      { name: 'nas', ip: '10.42.0.3', public_key: 'ed25519:nas-full-key-7777', role: 'member' },
      { name: 'phone', ip: '10.42.0.4', public_key: 'ed25519:phone-full-key-6666', role: 'member' },
    ],
    pending,
  };
}

it('degrades cleanly to personal flow when /api/membership returns 404 without errors or writes', async () => {
  const cfg = appConfig();
  const status = appStatus(cfg);
  const fetcher = vi.fn(async (path: string, init?: RequestInit) => {
    const url = new URL(path, 'http://127.0.0.1');
    if (url.pathname === '/api/config') return Response.json(cfg);
    if (url.pathname === '/api/status') return Response.json(status);
    if (url.pathname === '/api/components') return Response.json([]);
    if (url.pathname === '/api/updates') return new Response(null, { status: 404 });
    if (url.pathname === '/api/membership') return new Response(null, { status: 404 });
    return new Response(JSON.stringify({ error: `Unexpected ${init?.method ?? 'GET'} ${path}` }), { status: 404 });
  });
  vi.stubGlobal('fetch', fetcher);

  render(<App />);
  expect(await screen.findByRole('button', { name: '添加设备' })).toBeVisible();
  expect(screen.getByRole('button', { name: /本机节点同步/ })).toBeVisible();
  expect(screen.queryByText(/无法读取成员管理/)).toBeNull();
  expect(fetcher.mock.calls.some(([, init]) => init?.method === 'POST')).toBe(false);

  fireEvent.click(screen.getByRole('tab', { name: '设置' }));
  fireEvent.click(screen.getByRole('tab', { name: '节点管理' }));
  expect(screen.getByRole('button', { name: '添加节点 / 邀请码' })).toBeVisible();
  expect(screen.queryByRole('region', { name: '网络模式与成员管理' })).toBeNull();
});

it('supports personal first-run managed entries and creates a managed network after member preview confirmation', async () => {
  const cfg = appConfig({ peers: [] });
  const onMembership = vi.fn();
  const onInvite = vi.fn();
  const onImport = vi.fn();
  render(
    <Home
      config={cfg}
      status={appStatus(cfg)}
      stale={false}
      membership={personalMembership()}
      onMembership={onMembership}
      onInvite={onInvite}
      onImport={onImport}
      onPeer={vi.fn()}
      onCopy={vi.fn()}
      onOverview={vi.fn()}
      onMeta={vi.fn()}
    />,
  );
  expect(screen.getByRole('button', { name: '创建网络' })).toBeVisible();
  expect(screen.getByRole('button', { name: '扫码加入' })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: '创建受管网络' }));
  expect(onMembership).toHaveBeenCalledWith('create');
  fireEvent.click(screen.getByRole('button', { name: '加入受管网络' }));
  expect(onMembership).toHaveBeenCalledWith('import');

  const created: Membership = {
    mode: 'managed',
    role: 'owner',
    network_id: 'net-new',
    owner_key: 'ed25519:desk-full-key',
    revision: 1,
    members: [
      { name: 'desk', ip: '10.42.0.1', public_key: 'ed25519:desk-full-key', role: 'owner' },
      { name: 'nas', ip: '10.42.0.2', public_key: 'ed25519:nas-full-key', role: 'member' },
    ],
    pending: 1,
  };
  const fetcher = vi.fn(async () => Response.json(created));
  vi.stubGlobal('fetch', fetcher);
  const onMembershipChange = vi.fn();
  const refresh = vi.fn(async () => {});

  render(
    <MembershipPanel
      membership={personalMembership()}
      config={appConfig()}
      status={appStatus(appConfig())}
      onMembershipChange={onMembershipChange}
      refresh={refresh}
      toaster={createToaster()}
      initialAction="create"
      onEditMeta={vi.fn()}
    />,
  );

  const preview = screen.getByRole('region', { name: '创建或迁移受管网络' });
  expect(within(preview).getByText('将设为所有者')).toBeVisible();
  expect(within(preview).getByText('将核准为成员')).toBeVisible();
  expect(within(preview).getByText(/现有节点首次迁移须手工导入/)).toBeVisible();

  const confirmBtn = within(preview).getByRole('button', { name: '确认创建受管网络' });
  expect(confirmBtn).toBeDisabled();
  expect(fetcher).not.toHaveBeenCalled();

  fireEvent.click(within(preview).getByRole('checkbox'));
  expect(confirmBtn).toBeEnabled();
  fireEvent.click(confirmBtn);

  await waitFor(() => expect(fetcher).toHaveBeenCalledWith('/api/membership', expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({ action: 'create', revision: 0, expected_members: personalMembership().members }),
  })));
  expect(onMembershipChange).toHaveBeenCalledWith(created);
  expect(refresh).toHaveBeenCalledTimes(1);
});

const deviceTicket = 'braid1:' + btoa(JSON.stringify({
  version: 1, node: 'workstation', overlay_ip: '10.50.1.8', public_key: 'ed25519:workstation-public',
})).replace(/=+$/, '');

it('exports without persistence, inspects target manifest, and imports with full previewed owner_key', async () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });

  const ownerState = managedMembership('owner');
  const exportedCode = 'braid-manifest-secret-code-123';
  const fetcher = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/api/invite') return Response.json({ ticket: 'braid1:new-device-ticket' });
    const body = JSON.parse(String(init?.body ?? '{}'));
    if (body.action === 'export') return Response.json({ ...ownerState, code: exportedCode });
    if (body.action === 'inspect') return Response.json(ownerState);
    if (body.action === 'import') return Response.json({ ...ownerState, role: 'member' });
    return new Response(null, { status: 404 });
  });
  vi.stubGlobal('fetch', fetcher);

  const onMembershipChange = vi.fn();
  const refresh = vi.fn(async () => {});
  const { unmount } = render(
    <MembershipPanel
      membership={ownerState}
      config={appConfig({ node: 'owner-box', public_key: 'ed25519:owner-full-key-9999' })}
      status={null}
      onMembershipChange={onMembershipChange}
      refresh={refresh}
      toaster={createToaster()}
      onEditMeta={vi.fn()}
    />,
  );

  fireEvent.click(screen.getByRole('button', { name: '导出签名清单' }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith(exportedCode));
  expect(fetcher).toHaveBeenCalledWith('/api/membership', expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({ action: 'export', revision: 4 }),
  }));
  expect(localStorage.length).toBe(0);
  expect(sessionStorage.length).toBe(0);
  unmount();

  onMembershipChange.mockClear();
  render(
    <MembershipPanel
      membership={personalMembership()}
      config={appConfig()}
      status={null}
      onMembershipChange={onMembershipChange}
      refresh={refresh}
      toaster={createToaster()}
      initialAction="import"
      onEditMeta={vi.fn()}
    />,
  );

  fireEvent.click(screen.getByRole('button', { name: '获取本机邀请码' }));
  expect(await screen.findByDisplayValue('braid1:new-device-ticket')).toBeVisible();

  const input = screen.getByRole('textbox', { name: '签名网络清单' });
  fireEvent.input(input, { target: { value: exportedCode } });
  fireEvent.click(screen.getByRole('button', { name: '校验清单' }));

  const targetRegion = await screen.findByRole('region', { name: '待核对的目标网络' });
  expect(within(targetRegion).getByText('net-unibraid-01')).toBeVisible();
  expect(within(targetRegion).getAllByText('ed25519:owner-full-key-9999')[0]).toBeVisible();
  expect(onMembershipChange).not.toHaveBeenCalled();

  const importBtn = screen.getByRole('button', { name: '确认导入签名清单' });
  expect(importBtn).toBeDisabled();
  fireEvent.click(within(targetRegion).getByRole('checkbox'));
  expect(importBtn).toBeEnabled();
  fireEvent.click(importBtn);

  await waitFor(() => expect(fetcher).toHaveBeenCalledWith('/api/membership', expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({
      action: 'import',
      revision: 0,
      code: exportedCode,
      owner_key: 'ed25519:owner-full-key-9999',
    }),
  })));
  expect(onMembershipChange).toHaveBeenCalledWith(expect.objectContaining({ mode: 'managed', role: 'member' }));
  expect(localStorage.length).toBe(0);
  expect(sessionStorage.length).toBe(0);
});

it('supports owner add, role changes, double-confirmed revoke, and personal switch', async () => {
  const state = managedMembership('owner', 2);
  const fetcher = vi.fn(async (_path: string, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body ?? '{}'));
    if (body.action === 'add') return Response.json({ ...state, revision: 5 });
    if (body.action === 'role') return Response.json({ ...state, revision: 5 });
    if (body.action === 'revoke') return Response.json({ ...state, revision: 5, members: state.members.filter((m) => m.name !== body.name) });
    if (body.action === 'personal') return Response.json(personalMembership());
    return new Response(null, { status: 404 });
  });
  vi.stubGlobal('fetch', fetcher);

  const onMembershipChange = vi.fn();
  render(
    <MembershipPanel
      membership={state}
      config={appConfig({ node: 'owner-box', public_key: 'ed25519:owner-full-key-9999' })}
      status={null}
      onMembershipChange={onMembershipChange}
      refresh={vi.fn(async () => {})}
      toaster={createToaster()}
      onEditMeta={vi.fn()}
    />,
  );

  expect(within(screen.getByRole('region', { name: '网络模式与成员管理' })).getByRole('status'))
    .toHaveTextContent(/当前有 2 台设备尚未确认本版清单（离线或未完成首次导入）/);

  const ticketBox = screen.getByRole('textbox', { name: '新设备本机邀请码' });
  fireEvent.input(ticketBox, { target: { value: 'invalid-ticket' } });
  fireEvent.click(screen.getByRole('button', { name: '批准加入' }));
  expect(screen.getByText('请粘贴以 braid1: 开头的本机邀请码。')).toBeVisible();
  expect(fetcher).not.toHaveBeenCalled();

  fireEvent.input(ticketBox, { target: { value: 'braid1:broken' } });
  fireEvent.click(screen.getByRole('button', { name: '批准加入' }));
  expect(screen.getByText(/未能读取设备信息/)).toBeVisible();
  expect(fetcher).not.toHaveBeenCalled();
  fireEvent.input(ticketBox, { target: { value: deviceTicket } });
  expect(screen.getByText('ed25519:workstation-public')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: '批准加入' }));
  await waitFor(() => expect(fetcher).toHaveBeenCalledWith('/api/membership', expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({ action: 'add', revision: 4, ticket: deviceTicket }),
  })));

  fireEvent.click(screen.getByRole('button', { name: '将 nas 设为管理员' }));
  await waitFor(() => expect(fetcher).toHaveBeenCalledWith('/api/membership', expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({ action: 'role', revision: 4, name: 'nas', role: 'admin' }),
  })));

  fireEvent.click(screen.getByRole('button', { name: '将 ops-admin 降为普通成员' }));
  await waitFor(() => expect(fetcher).toHaveBeenCalledWith('/api/membership', expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({ action: 'role', revision: 4, name: 'ops-admin', role: 'member' }),
  })));

  expect(screen.queryByRole('button', { name: '全网撤销成员 owner-box' })).toBeNull();
  expect(screen.queryByRole('button', { name: '全网撤销成员 ops-admin' })).toBeNull();

  fireEvent.click(screen.getByRole('button', { name: '全网撤销成员 phone' }));
  const revokeDialog = screen.getByRole('alertdialog', { name: '全网撤销成员 phone？' });
  expect(revokeDialog).toHaveTextContent(/离线设备处于待同步状态.*不是全网立刻完成/);
  fireEvent.click(within(revokeDialog).getByRole('button', { name: '确认全网撤销 phone' }));
  await waitFor(() => expect(fetcher).toHaveBeenCalledWith('/api/membership', expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({ action: 'revoke', revision: 4, name: 'phone' }),
  })));

  fireEvent.click(screen.getByRole('button', { name: '全网关闭受管模式' }));
  const personalDialog = screen.getByRole('alertdialog', { name: '确认全网关闭受管模式？' });
  expect(personalDialog).toHaveTextContent(/并非仅本机退出.*保留当前成员名单.*不会回滚到迁移前/);
  fireEvent.click(within(personalDialog).getByRole('button', { name: '确认全网关闭受管模式' }));
  await waitFor(() => expect(fetcher).toHaveBeenCalledWith('/api/membership', expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({ action: 'personal', revision: 4 }),
  })));
});

it('clears stale exported manifest after mutation and closes confirmation dialogs when revision changes', async () => {
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value: { writeText: vi.fn(async () => { throw new Error('denied'); }) },
  });
  const state = managedMembership('owner');
  const fetcher = vi.fn(async (_path: string, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body ?? '{}'));
    if (body.action === 'export') return Response.json({ ...state, code: 'braid-manifest-stale' });
    if (body.action === 'add') return Response.json({ ...state, revision: 5 });
    return new Response(null, { status: 404 });
  });
  vi.stubGlobal('fetch', fetcher);

  const props = {
    membership: state,
    config: appConfig({ node: 'owner-box', public_key: 'ed25519:owner-full-key-9999' }),
    status: null,
    onMembershipChange: vi.fn(),
    refresh: vi.fn(async () => {}),
    toaster: createToaster(),
    onEditMeta: vi.fn(),
  };
  const { rerender } = render(<MembershipPanel {...props} />);

  fireEvent.click(screen.getByRole('button', { name: '导出签名清单' }));
  expect(await screen.findByDisplayValue('braid-manifest-stale')).toBeVisible();

  fireEvent.input(screen.getByRole('textbox', { name: '新设备本机邀请码' }), { target: { value: deviceTicket } });
  fireEvent.click(screen.getByRole('button', { name: '批准加入' }));
  await waitFor(() => expect(screen.queryByDisplayValue('braid-manifest-stale')).toBeNull());

  fireEvent.click(screen.getByRole('button', { name: '全网撤销成员 phone' }));
  expect(screen.getByRole('alertdialog', { name: '全网撤销成员 phone？' })).toBeVisible();
  rerender(<MembershipPanel {...props} membership={{ ...state, revision: 5 }} />);
  await waitFor(() => expect(screen.queryByRole('alertdialog', { name: '全网撤销成员 phone？' })).toBeNull());

  fireEvent.click(screen.getByRole('button', { name: '全网关闭受管模式' }));
  expect(screen.getByRole('alertdialog', { name: '确认全网关闭受管模式？' })).toBeVisible();
  rerender(<MembershipPanel {...props} membership={{ ...state, revision: 6 }} />);
  await waitFor(() => expect(screen.queryByRole('alertdialog', { name: '确认全网关闭受管模式？' })).toBeNull());
});

it('shows submitted sync state for admins and hides owner-only controls', async () => {
  const state = managedMembership('admin');
  const fetcher = vi.fn(async (_path: string, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body ?? '{}'));
    if (body.action === 'add' || body.action === 'revoke') {
      return Response.json({ ...state, pending: 1, submitted: true });
    }
    return new Response(null, { status: 404 });
  });
  vi.stubGlobal('fetch', fetcher);

  render(
    <MembershipPanel
      membership={state}
      config={appConfig({ node: 'ops-admin', public_key: 'ed25519:admin-full-key-8888' })}
      status={null}
      onMembershipChange={vi.fn()}
      refresh={vi.fn(async () => {})}
      toaster={createToaster()}
      onEditMeta={vi.fn()}
    />,
  );

  expect(screen.queryByRole('button', { name: /设为管理员/ })).toBeNull();
  expect(screen.queryByRole('button', { name: /降为普通成员/ })).toBeNull();
  expect(screen.queryByRole('button', { name: '全网关闭受管模式' })).toBeNull();

  fireEvent.input(screen.getByRole('textbox', { name: '新设备本机邀请码' }), { target: { value: deviceTicket } });
  fireEvent.click(screen.getByRole('button', { name: '批准加入' }));
  expect(await screen.findByText(/已向在线所有者提交入网申请，等待所有者签发并同步/)).toBeVisible();

  fireEvent.click(screen.getByRole('button', { name: '全网撤销成员 phone' }));
  const dialog = screen.getByRole('alertdialog', { name: '全网撤销成员 phone？' });
  fireEvent.click(within(dialog).getByRole('button', { name: '确认全网撤销 phone' }));
  expect(await screen.findByText(/已向在线所有者提交撤销 phone 的请求，等待同步/)).toBeVisible();
});

it('hides all management and legacy mutation controls for regular members in managed mode', async () => {
  const cfg = appConfig({
    node: 'nas',
    public_key: 'ed25519:nas-full-key-7777',
    peers: [
      { name: 'owner-box', ip: '10.42.0.1', public_key: 'ed25519:owner-full-key-9999', static_direct: [], underlay: [] },
      { name: 'phone', ip: '10.42.0.4', public_key: 'ed25519:phone-full-key-6666', static_direct: [], underlay: [] },
    ],
  });
  const status = appStatus(cfg);
  const memberState = managedMembership('member');
  const fetcher = vi.fn(async (path: string) => {
    const url = new URL(path, 'http://127.0.0.1');
    if (url.pathname === '/api/config') return Response.json(cfg);
    if (url.pathname === '/api/status') return Response.json(status);
    if (url.pathname === '/api/components') return Response.json([]);
    if (url.pathname === '/api/events') return Response.json([]);
    if (url.pathname === '/api/updates') return new Response(null, { status: 404 });
    if (url.pathname === '/api/membership') return Response.json(memberState);
    return new Response(null, { status: 404 });
  });
  vi.stubGlobal('fetch', fetcher);

  render(<App />);
  const manageBtn = await screen.findByRole('button', { name: '成员管理' });
  expect(manageBtn).toBeVisible();
  expect(screen.queryByRole('button', { name: '添加设备' })).toBeNull();

  fireEvent.click(manageBtn);
  expect(await screen.findByText(/当前为普通成员，不能自行批准新设备/)).toBeVisible();
  expect(screen.queryByRole('button', { name: '导出签名清单' })).toBeNull();
  expect(screen.queryByRole('button', { name: '批准加入' })).toBeNull();
  expect(screen.queryByRole('button', { name: /全网撤销/ })).toBeNull();
  expect(screen.queryByRole('button', { name: /设为管理员/ })).toBeNull();
  expect(screen.queryByRole('button', { name: '全网关闭受管模式' })).toBeNull();
  expect(screen.queryByRole('button', { name: '添加节点 / 邀请码' })).toBeNull();

  fireEvent.click(screen.getByRole('tab', { name: '常规' }));
  expect(screen.getByRole('textbox', { name: '本机名' })).toBeDisabled();
  expect(screen.getByRole('textbox', { name: '网段' })).toBeDisabled();
  expect(screen.getByRole('textbox', { name: '本机 IP' })).toBeDisabled();
  expect(screen.getByRole('switch', { name: '加密自动同步新节点' })).toBeDisabled();
  expect(screen.getByRole('switch', { name: '省电模式' })).not.toBeDisabled();

  fireEvent.click(screen.getByRole('tab', { name: '网络' }));
  expect(screen.queryByRole('button', { name: '添加设备' })).toBeNull();
  expect(screen.getByRole('button', { name: '成员管理' })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: '展开 phone 明细' }));
  expect(screen.queryByRole('button', { name: '编辑地址' })).toBeNull();
  expect(screen.queryByRole('button', { name: '移除' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: '详情 / 测速' }));
  const drawer = await screen.findByRole('dialog');
  expect(within(drawer).queryByRole('button', { name: '编辑 phone 地址' })).toBeNull();
  expect(within(drawer).queryByRole('button', { name: '移除节点 phone' })).toBeNull();
  expect(within(drawer).getByRole('button', { name: '查看 phone 路由' })).toBeVisible();
});

it('replaces first-run pairing buttons with member management in managed mode', () => {
  const cfg = appConfig({ node: 'owner-box', peers: [] });
  const onMembership = vi.fn();
  const { rerender } = render(
    <Home
      config={cfg}
      status={appStatus(cfg)}
      stale={false}
      membership={managedMembership('owner')}
      onMembership={onMembership}
      onInvite={vi.fn()}
      onImport={vi.fn()}
      onPeer={vi.fn()}
      onCopy={vi.fn()}
      onOverview={vi.fn()}
      onMeta={vi.fn()}
    />,
  );
  expect(screen.queryByRole('button', { name: '创建网络' })).toBeNull();
  expect(screen.queryByRole('button', { name: '扫码加入' })).toBeNull();
  expect(screen.getByRole('heading', { name: '管理受管网络成员' })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: '进入成员管理' }));
  expect(onMembership).toHaveBeenCalledTimes(1);

  rerender(
    <Home
      config={cfg}
      status={appStatus(cfg)}
      stale={false}
      membership={managedMembership('member')}
      onMembership={onMembership}
      onInvite={vi.fn()}
      onImport={vi.fn()}
      onPeer={vi.fn()}
      onCopy={vi.fn()}
      onOverview={vi.fn()}
      onMeta={vi.fn()}
    />,
  );
  expect(screen.getByRole('heading', { name: '已加入受管网络' })).toBeVisible();
  expect(screen.getByText(/当前为普通成员，不能自行批准新设备加入/)).toBeVisible();
  expect(screen.queryByRole('button', { name: '创建网络' })).toBeNull();
});
