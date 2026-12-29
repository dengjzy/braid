import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { createToaster, Toast, ToastRegion, ToastTitle } from '@ui-sdk/react/toast';
import { expect, it, vi } from 'vitest';
import { ChannelSettings, Settings, SettingsDialogs } from '../Settings';
import type { Config, ExitNodeEdit, ExitNodeStatus, Status } from '../api';
import { agent } from '../agent';

const config: Config = {
  node: 'laptop',
  managed: true,
  overlay: { cidr: '10.173.0.0/16', ip: '10.173.0.20', mtu: 1200, hosts_sync: true, split_dns: false },
  mesh: { sync_metadata: true, sync_peers: true },
  drivers: [],
  peers: [{
    name: 'nas',
    ip: '10.173.0.10',
    static_direct: ['192.168.1.10:7733'],
    underlay: [{ driver: 'tailscale', addresses: ['100.64.0.10:7733'] }],
  }],
  routing: { hysteresis: 0.15, dup_small_bytes: 512, dup_rate_limit_bytes_per_second: 131072, dup_max_rtt_diff_ms: 150, prefer: [] },
  paths: {},
};

function response(data: unknown, status = 200) {
  return new Response(JSON.stringify(data), { status });
}

function services() {
  const toaster = createToaster();
  render(<ToastRegion aria-label="操作通知" toaster={toaster}>{() => <Toast><ToastTitle /></Toast>}</ToastRegion>);
  return {
    config, refresh: vi.fn(async () => {}), toaster, onClose: vi.fn(),
    updates: null, upgradeCount: 0, updatesError: null, onUpdatesChange: vi.fn(),
  };
}

it.each([
  ['NetBird', 'Setup Key', 'https://app.netbird.io/settings?tab=setup-keys', 'docs.netbird.io'],
  ['Tailscale', 'Auth Key', 'https://console.tailscale.com/admin/settings/keys', 'tailscale.com'],
  ['ZeroTier', 'Network ID', 'https://central.zerotier.com/', 'docs.zerotier.com'],
])('guides %s users to official resources without sharing input', (label, field, url, docs) => {
  const fetcher = vi.fn();
  vi.stubGlobal('fetch', fetcher);
  const driver = { driver: label.toLowerCase(), enabled: false, credentials: [],
    provider_links: { console: url, docs: 'https://' + docs + '/guide' } };
  render(<ChannelSettings {...services()} config={{ ...config, drivers: [driver] }} status={null} />);
  fireEvent.click(screen.getByRole('button', { name: new RegExp(label) }));
  const input = screen.getByLabelText(label + (label === 'ZeroTier' ? ' 网络 ID' : ' 密钥'));
  fireEvent.input(input, { target: { value: 'synthetic-local-value' } });
  const links = within(screen.getByLabelText(label + ' 接入指引'));
  expect(links.getByRole('link', { name: new RegExp(field) })).toHaveAttribute('href', url);
  const guide = links.getByRole('link', { name: label + ' 官方说明' }) as HTMLAnchorElement;
  expect(guide.hostname).toBe(docs);
  for (const link of links.getAllByRole('link')) {
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noopener noreferrer');
    expect(link).toHaveAttribute('referrerpolicy', 'no-referrer');
    expect(link.getAttribute('href')).toMatch(/^https:\/\//);
    expect(link.getAttribute('href')).not.toContain('synthetic-local-value');
  }
  expect(fetcher).not.toHaveBeenCalled();
});

it.each([
  undefined,
  { console: 'https://app.netbird.io.example.org/', docs: 'https://docs.netbird.io/' },
  { console: 'http://app.netbird.io/', docs: 'https://docs.netbird.io/' },
  { console: 'https://app.netbird.io/', docs: 'https://other.example.org/' },
])('keeps offline instructions when official links are absent or invalid (%j)', (provider_links) => {
  const driver = { driver: 'netbird', enabled: false, credentials: [], provider_links };
  render(<ChannelSettings {...services()} config={{ ...config, drivers: [driver] }} status={null} />);
  fireEvent.click(screen.getByRole('button', { name: /NetBird/ }));
  const guide = within(screen.getByLabelText('NetBird 接入指引'));
  expect(guide.queryByRole('link')).toBeNull();
  expect(guide.getByText(/Create Setup Key/)).toBeVisible();
});

it('rejects a ZeroTier node ID and all-zero network ID before saving a network', async () => {
  const fetcher = vi.fn(async (_path: string, _init: RequestInit) => response({ ok: true }));
  vi.stubGlobal('fetch', fetcher);
  render(<ChannelSettings {...services()} status={null} />);
  fireEvent.click(screen.getByRole('button', { name: /ZeroTier/ }));
  expect(screen.getByLabelText('ZeroTier 网络内 UDP 端口', { selector: 'input' })).toBeVisible();
  expect(screen.getByText(/外层 UDP 端口由系统分配/)).toBeVisible();
  const input = screen.getByLabelText('ZeroTier 网络 ID');
  const save = screen.getByRole('button', { name: '保存 ZeroTier 配置' });
  for (const value of ['123456789a', '0000000000000000', '1234567890abcdefg']) {
    fireEvent.input(input, { target: { value } });
    fireEvent.click(save);
    expect(await screen.findByText(/10 位的 Node ID/)).toBeVisible();
    expect(fetcher).not.toHaveBeenCalled();
  }
  fireEvent.input(input, { target: { value: ' 001122334455AbCd ' } });
  fireEvent.click(save);
  await waitFor(() => expect(fetcher).toHaveBeenCalledTimes(1));
  expect(fetcher.mock.calls[0][0]).toBe('/api/driver');
  expect(JSON.parse(String(fetcher.mock.calls[0][1].body))).toMatchObject({
    driver: 'zerotier', enabled: true, network_id: '001122334455AbCd',
  });
});

it('does not silently replace an invalid ZeroTier port on blur and submit it', async () => {
  const fetcher = vi.fn(async (_path: string, _init: RequestInit) => response({ ok: true }));
  vi.stubGlobal('fetch', fetcher);
  render(<ChannelSettings {...services()} status={null} />);
  fireEvent.click(screen.getByRole('button', { name: /ZeroTier/ }));
  fireEvent.input(screen.getByLabelText('ZeroTier 网络 ID'), { target: { value: '0011223344556677' } });
  const port = screen.getByLabelText('ZeroTier 网络内 UDP 端口', { selector: 'input' });
  const save = screen.getByRole('button', { name: '保存 ZeroTier 配置' });
  for (const value of ['0', '65536']) {
    fireEvent.focus(port);
    fireEvent.input(port, { target: { value } });
    fireEvent.blur(port);
    fireEvent.click(save);
    expect(port).toHaveValue(value);
    expect(await screen.findByText(/端口须为 1–65535/)).toBeVisible();
    expect(fetcher).not.toHaveBeenCalled();
  }
  fireEvent.input(port, { target: { value: '7734' } });
  fireEvent.blur(port);
  fireEvent.click(save);
  await waitFor(() => expect(fetcher).toHaveBeenCalledTimes(1));
  expect(JSON.parse(String(fetcher.mock.calls[0][1].body))).toMatchObject({
    driver: 'zerotier', enabled: true, listen_port: 7734,
  });
});

it('saves EasyTier configuration and its credential independently', async () => {
  const fetcher = vi.fn(async () => response({ ok: true, restart_required: true }));
  vi.stubGlobal('fetch', fetcher);
  const props = services();
  const { refresh } = props;
  render(<ChannelSettings
    {...props}
    status={null}
  />);

  fireEvent.click(screen.getByRole('button', { name: /EasyTier/ }));
  fireEvent.click(screen.getByRole('switch', { name: '启用 EasyTier' }));
  fireEvent.input(screen.getByLabelText('EasyTier 网络名'), { target: { value: 'field-net' } });
  const filters = within(screen.getByRole('group', { name: '筛选通道' }));
  fireEvent.click(filters.getByRole('button', {name:/需注意/}));
  expect(screen.queryByRole('button', {name:/EasyTier/})).toBeNull();
  fireEvent.click(filters.getByRole('button', {name:/全部/}));
  expect(screen.getByLabelText('EasyTier 网络名')).toHaveValue('field-net');
  fireEvent.input(screen.getByLabelText('EasyTier 节点地址'), { target: { value: 'tcp://192.168.1.10:11010\nudp://192.168.1.20:11010' } });
  const secret = screen.getByLabelText('EasyTier 密钥', { exact: true });
  fireEvent.input(secret, { target: { value: 'private-credential' } });
  fireEvent.click(screen.getByRole('button', { name: '保存 EasyTier 配置' }));

  await waitFor(() => expect(refresh).toHaveBeenCalledTimes(1));
  expect(fetcher).toHaveBeenCalledExactlyOnceWith('/api/driver', expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({
      driver: 'easytier', enabled: true, listen_port: 7733, network_name: 'field-net',
      peers: ['tcp://192.168.1.10:11010', 'udp://192.168.1.20:11010'],
    }),
  }));
  expect(secret).toHaveValue('private-credential');

  fireEvent.click(screen.getByRole('button', { name: '显示 EasyTier 密钥' }));
  expect(secret).toHaveAttribute('type', 'text');
  fireEvent.click(screen.getByRole('button', { name: '保存 EasyTier 密钥' }));
  await waitFor(() => expect(refresh).toHaveBeenCalledTimes(2));
  expect(fetcher).toHaveBeenLastCalledWith('/api/credential', expect.objectContaining({
    method: 'POST',
    body: JSON.stringify({ driver: 'easytier', value: 'private-credential' }),
  }));
  expect(secret).toHaveValue('');
  expect(secret).toHaveAttribute('type', 'password');
});

const exitStatus: ExitNodeStatus = {
  advertise: false, mode: 'tun', allow_lan: true, exit_proxy_port: 7736, proxy_active: false, os_route_active: false,
  tun_name: 'braid0', local_proxy_listen: '127.0.0.1:7736',
};

function showExitSettings(initial: Partial<ExitNodeStatus> = {}) {
  const status: Status = {
    node: 'laptop', overlay_ip: config.overlay.ip,
    peers: {
      nas: { ip: '10.173.0.10', can_exit: true, session_ids: [1, 2], links: [{ id: 'direct/127.0.0.1:7733', state: 'up', primary: true }] },
      sleeping: { ip: '10.173.0.41', can_exit: true, links: [{ id: 'tailscale/a', state: 'asleep' }] },
      tablet: { ip: '10.173.0.40', links: [] },
    },
  };
  const edit = vi.fn<(edit: ExitNodeEdit) => Promise<void>>().mockResolvedValue(undefined);
  const props = {
    ...services(), config: { ...config, exit_node: exitStatus }, status, tab: 'overlay' as const,
    scheme: 'system' as const, onTabChange: vi.fn(), onSchemeChange: vi.fn(), onInvite: vi.fn(), onEditPeer: vi.fn(),
    onEditMeta: vi.fn(), onRemovePeer: vi.fn(), onRestart: vi.fn(), exitNodeBusy: false, onEditExitNode: edit,
  };
  const view = (overrides: Partial<ExitNodeStatus>) =>
    <Settings {...props} status={{ ...status, exit_node: { ...exitStatus, ...overrides } }} />;
  const { rerender } = render(view(initial));
  return { status, edit, update: (next: Partial<ExitNodeStatus>) => rerender(view(next)), section: within(screen.getByRole('region', { name: '出口节点设置' })) };
}

it('explains which changes stay local when peer discovery is enabled', () => {
  showExitSettings();
  expect(screen.getByText(/改址不会自动同步/)).toBeVisible();
  expect(screen.getByText(/不会同步已有节点的改址、移除操作或服务密钥/)).toBeVisible();
});

it('separates advertising from client mode, blocks inactive peers and allows abandoning a stale selection', async () => {
  const { section, edit, update } = showExitSettings();
  const advertise = section.getByRole('switch', { name: '开放本机作为出口节点' });
  const panel = () => within(section.getByRole('region', { name: '出网方式' }));
  expect(panel().getByRole('radio', { name: '本机出网' })).toBeChecked();
  expect(panel().queryByRole('combobox', { name: '出口节点' })).toBeNull();
  expect(agent.snapshot()).toEqual(expect.arrayContaining([
    expect.objectContaining({ label: '开放本机作为出口节点', confirm: expect.any(String) }),
  ]));
  fireEvent.click(advertise);
  await waitFor(() => expect(advertise).toBeEnabled());
  expect(edit).toHaveBeenCalledExactlyOnceWith({ advertise: true });
  update({ advertise: true, os_route_active: true, proxy_active: true });
  expect(advertise).toBeChecked();
  expect(panel().getByRole('radio', { name: '指定应用' })).toBeDisabled();
  expect(panel().getByRole('radio', { name: '全局 IPv4' })).toBeDisabled();
  expect(panel().getByText('本机正在提供出口')).toBeVisible();
  expect(panel().getByText(/代理端口 7736.*IPv4 转发已配置/)).toBeVisible();
  expect(panel().queryByRole('button', { name: '复制本地代理地址' })).toBeNull();
  fireEvent.click(advertise);
  await waitFor(() => expect(advertise).toBeEnabled());
  expect(edit).toHaveBeenLastCalledWith({ advertise: false });
  update({});
  edit.mockClear();
  fireEvent.click(panel().getByRole('radio', { name: '指定应用' }));
  const select = panel().getByRole('combobox', { name: '出口节点' });
  expect(select).toHaveValue('nas');
  expect(within(select).queryByRole('option', { name: /tablet/ })).toBeNull();
  expect(within(select).getByRole('option', { name: /sleeping/ })).toBeDisabled();
  expect(edit).not.toHaveBeenCalled();
  const apply = panel().getByRole('button', { name: '应用更改' });
  expect(apply).toHaveAttribute('data-agent-confirm', expect.stringContaining('nas'));
  expect(agent.snapshot()).toEqual(expect.arrayContaining([
    expect.objectContaining({ label: '应用更改', confirm: expect.any(String) }),
  ]));
  fireEvent.click(apply);
  await waitFor(() => expect(apply).toBeEnabled());
  expect(edit).toHaveBeenCalledExactlyOnceWith({ use_node: 'nas', mode: 'proxy' });
  update({ use_node: 'offline', mode: 'proxy' });
  expect(advertise).toBeDisabled();
  expect(section.getByText('使用远程出口时不可同时开放本机出口，防止路由环路')).toBeVisible();
  const stale = panel().getByRole('combobox', { name: '出口节点' });
  expect(stale).toHaveValue('offline');
  expect(within(stale).getByRole('option', { name: /offline.*离线/ })).toBeDisabled();
  fireEvent.click(panel().getByRole('radio', { name: '本机出网' }));
  expect(edit).toHaveBeenCalledTimes(1);
  fireEvent.click(panel().getByRole('button', { name: '应用更改' }));
  await waitFor(() => expect(edit).toHaveBeenLastCalledWith({ clear_use_node: true }));
});

it('applies mode and LAN preference together, copies only bound proxy details and exposes errors', async () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });
  try {
    const { section, edit, update } = showExitSettings({ use_node: 'nas', os_route_active: true });
    const lan = section.getByRole('checkbox', { name: '允许局域网直连' });
    expect(lan).toBeChecked();
    fireEvent.click(lan);
    expect(lan).not.toBeChecked();
    expect(edit).not.toHaveBeenCalled();
    fireEvent.click(section.getByRole('button', { name: '应用更改' }));
    await waitFor(() => expect(lan).toBeEnabled());
    expect(edit).toHaveBeenCalledExactlyOnceWith({ use_node: 'nas', mode: 'tun', allow_lan: false });
    update({ use_node: 'nas', os_route_active: true, allow_lan: false });
    expect(section.queryByRole('button', { name: '复制本地代理地址' })).toBeNull();
    expect(writeText).not.toHaveBeenCalled();
    fireEvent.click(section.getByRole('radio', { name: '指定应用' }));
    expect(section.queryByRole('checkbox', { name: '允许局域网直连' })).toBeNull();
    expect(edit).toHaveBeenCalledTimes(1);
    fireEvent.click(section.getByRole('button', { name: '应用更改' }));
    await waitFor(() => expect(edit).toHaveBeenLastCalledWith({ use_node: 'nas', mode: 'proxy' }));
    const proxy: Partial<ExitNodeStatus> = {
      use_node: 'nas', mode: 'proxy', local_proxy_listen: '127.0.0.1:8899', proxy_active: true,
    };
    update(proxy);
    expect(section.getByText(/未检测到本地监听地址/)).toBeVisible();
    expect(section.queryByText('127.0.0.1:8899')).toBeNull();
    expect(section.queryByRole('button', { name: '复制本地代理地址' })).toBeNull();
    expect(section.queryByRole('button', { name: '复制命令' })).toBeNull();
    update({ ...proxy, local_proxy_bound: '127.0.0.1:50123' });
    expect(section.getByText('127.0.0.1:50123')).toBeVisible();
    fireEvent.click(section.getByRole('button', { name: '复制本地代理地址' }));
    expect(writeText).toHaveBeenLastCalledWith('127.0.0.1:50123');
    fireEvent.click(section.getByRole('button', { name: '复制命令' }));
    expect(writeText).toHaveBeenLastCalledWith('braid via -- curl -I --proto-default https example.com');
    fireEvent.click(section.getByRole('radio', { name: '全局 IPv4' }));
    expect(section.queryByRole('button', { name: '复制命令' })).toBeNull();
    fireEvent.click(section.getByRole('button', { name: '应用更改' }));
    await waitFor(() => expect(edit).toHaveBeenLastCalledWith({ use_node: 'nas', mode: 'tun', allow_lan: true }));
    update({ use_node: 'nas', local_proxy_listen: null, os_route_error: 'route failed', proxy_error: 'port busy' });
    expect(section.queryByRole('button', { name: '复制本地代理地址' })).toBeNull();
    expect(section.getByText('系统路由：route failed')).toHaveAttribute('role', 'alert');
    expect(section.getByText('本地代理：port busy')).toHaveAttribute('role', 'alert');
  } finally {
    Reflect.deleteProperty(navigator, 'clipboard');
  }
});

it('prevents a global change without a TUN and explicitly enables a disabled listener for application mode', async () => {
  const { section, edit } = showExitSettings({ tun_name: null, local_proxy_listen: null });
  fireEvent.click(section.getByRole('radio', { name: '全局 IPv4' }));
  expect(section.getByText(/当前未启用系统 TUN/)).toBeVisible();
  expect(section.getByRole('checkbox', { name: '允许局域网直连' })).toBeDisabled();
  const apply = section.getByRole('button', { name: '应用更改' });
  expect(apply).toBeDisabled();
  fireEvent.click(apply);
  expect(edit).not.toHaveBeenCalled();
  fireEvent.click(section.getByRole('radio', { name: '指定应用' }));
  expect(section.getByText(/应用时将开启本地代理/)).toHaveTextContent('127.0.0.1:7736');
  expect(section.queryByRole('button', { name: '复制本地代理地址' })).toBeNull();
  expect(edit).not.toHaveBeenCalled();
  fireEvent.click(section.getByRole('button', { name: '应用更改' }));
  await waitFor(() => expect(edit).toHaveBeenCalledExactlyOnceWith({
    use_node: 'nas', mode: 'proxy', local_proxy_listen: '127.0.0.1:7736',
  }));
});

it('preserves the chosen peer if it goes offline during preview and requires another explicit choice', async () => {
  const { section, edit, update, status } = showExitSettings();
  fireEvent.click(section.getByRole('radio', { name: '指定应用' }));
  const select = section.getByRole('combobox', { name: '出口节点' });
  expect(select).toHaveValue('nas');
  status.peers.sleeping = { ...status.peers.nas, ip: '10.173.0.41', session_ids: [5, 6] };
  status.peers.nas.session_ids = null;
  update({});
  expect(select).toHaveValue('nas');
  expect(within(select).getByRole('option', { name: /nas.*离线/ })).toBeDisabled();
  expect(section.getByRole('button', { name: '应用更改' })).toBeDisabled();
  expect(edit).not.toHaveBeenCalled();
  fireEvent.change(select, { target: { value: 'sleeping' } });
  expect(edit).not.toHaveBeenCalled();
  fireEvent.click(section.getByRole('button', { name: '应用更改' }));
  await waitFor(() => expect(edit).toHaveBeenCalledExactlyOnceWith({ use_node: 'sleeping', mode: 'proxy' }));
});

it('retains current exit settings after a rejected live edit and allows retry', async () => {
  const { section, edit } = showExitSettings();
  edit.mockRejectedValueOnce(new Error('配置文件只读'));
  const advertise = section.getByRole('switch', { name: '开放本机作为出口节点' });
  fireEvent.click(advertise);
  expect(await section.findByRole('alert')).toHaveTextContent('配置文件只读');
  expect(advertise).not.toBeChecked();
  fireEvent.click(advertise);
  await waitFor(() => expect(advertise).toBeEnabled());
  expect(section.queryByRole('alert')).toBeNull();
  expect(edit).toHaveBeenCalledTimes(2);
});

it('requires a preview of the current ticket before importing it', async () => {
  const fetcher = vi.fn(async (path: string) => {
    if (path === '/api/invite') return response({
      ticket: 'braid1:local', node: 'laptop', overlay_ip: '10.173.0.20', direct: [],
    });
    if (path === '/api/ticket/preview') return response({
      ticket: { node: 'lab', overlay_ip: '10.173.0.30', direct: [] }, already_exists: false,
    });
    return response({ ok: true, restart_required: false, hot_applied: true });
  });
  vi.stubGlobal('fetch', fetcher);
  const props = services();
  render(<SettingsDialogs {...props} dialog={{ kind: 'ticket' }} />);

  const dialog = within(screen.getByRole('dialog', { name: '添加设备' }));
  fireEvent.click(dialog.getByRole('tab', { name: '导入节点邀请码' }));
  const input = dialog.getByLabelText('节点邀请码');
  const join = dialog.getByRole('button', { name: '确认添加节点' });
  const preview = dialog.getByRole('button', { name: '校验邀请码' });
  expect(join).toBeDisabled();
  fireEvent.input(input, { target: { value: 'braid1:old' } });
  fireEvent.click(preview);
  await dialog.findByText('10.173.0.30');
  expect(join).toBeEnabled();

  fireEvent.input(input, { target: { value: 'braid1:new' } });
  expect(join).toBeDisabled();
  expect(dialog.queryByText('10.173.0.30')).not.toBeInTheDocument();

  fireEvent.click(preview);
  await dialog.findByText('10.173.0.30');
  fireEvent.click(join);
  await waitFor(() => expect(props.onClose).toHaveBeenCalledTimes(1));
  expect(fetcher).toHaveBeenLastCalledWith('/api/join', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ ticket: 'braid1:new' }),
  }));
});

it('edits complete node addresses and retains the remove confirmation after an API error', async () => {
  let removeAttempts = 0;
  const removeError = '节点配置暂时无法写入';
  const fetcher = vi.fn(async (_path: string, request?: RequestInit) => {
    if (request?.method === 'DELETE' && removeAttempts++ === 0) {
      return response({ error: removeError }, 500);
    }
    return response({ ok: true, restart_required: true });
  });
  vi.stubGlobal('fetch', fetcher);
  const props = services();
  const { rerender } = render(<SettingsDialogs {...props} dialog={{ kind: 'edit', peer: 'nas' }} />);
  const edit = within(screen.getByRole('dialog', { name: '编辑节点 nas' }));
  fireEvent.input(edit.getByLabelText('nas 直连地址'), { target: { value: '192.168.1.11:7733\n[fd00::1]:7733' } });
  fireEvent.input(edit.getByLabelText('nas Tailscale 地址'), { target: { value: '' } });
  fireEvent.click(edit.getByRole('button', { name: '保存节点 nas' }));
  await waitFor(() => expect(props.onClose).toHaveBeenCalledTimes(1));
  expect(fetcher).toHaveBeenLastCalledWith('/api/peers/nas', expect.objectContaining({
    method: 'PUT',
    body: JSON.stringify({ ip: '10.173.0.10', static_direct: ['192.168.1.11:7733', '[fd00::1]:7733'], underlay: [] }),
  }));

  rerender(<SettingsDialogs {...props} dialog={{ kind: 'remove', peer: 'nas' }} />);
  const dialog = within(screen.getByRole('alertdialog', { name: '移除节点 nas？' }));
  expect(dialog.getByText(/其他设备仍会保留该节点/)).toBeVisible();
  expect(dialog.getByText(/可信设备可能再次将它添加回来/)).toBeVisible();
  const remove = dialog.getByRole('button', { name: '确认移除 nas' });
  expect(remove).toHaveAttribute('data-agent-confirm', expect.stringContaining('braid.yaml'));
  const actionWarning = "[ui-sdk] an action failed. The error is in its part's `error` state.";
  const originalWarn = console.warn;
  const warnings = vi.spyOn(console, 'warn').mockImplementation((...args) => {
    const [message, error] = args;
    if (args.length === 2 && message === actionWarning && error instanceof Error && error.message === removeError) return;
    originalWarn(...args);
  });
  try {
    fireEvent.click(remove);
    expect(await dialog.findByRole('alert')).toHaveTextContent(removeError);
    expect(warnings).toHaveBeenCalledExactlyOnceWith(actionWarning, new Error(removeError));
  } finally {
    warnings.mockRestore();
  }
  expect(props.onClose).toHaveBeenCalledTimes(1);

  fireEvent.click(remove);
  await waitFor(() => expect(props.onClose).toHaveBeenCalledTimes(2));
  expect(fetcher).toHaveBeenLastCalledWith('/api/peers/nas', expect.objectContaining({ method: 'DELETE' }));
});

it('only offers linked channels when the daemon supplies its build profile', () => {
  render(<ChannelSettings
    {...services()}
    config={{ ...config, available_drivers: ['direct', 'vnt'] }}
    status={null}
  />);
  expect(screen.getByRole('button', { name: /VNT/i })).toBeTruthy();
  expect(screen.queryByRole('button', { name: /EasyTier/i })).toBeNull();
});

it('keeps the Direct STUN server across toggles and supports resetting to Cloudflare', async () => {
  const fetcher = vi.fn(async () => response({ ok: true, restart_required: true }));
  vi.stubGlobal('fetch', fetcher);
  const props = services();
  render(<ChannelSettings {...props} status={null} config={{ ...config, drivers: [{
    driver: 'direct', enabled: true, credentials: [], listen: '[::]:7733',
    options: { stun_enabled: true, stun_servers: ['stun.example.org:4567'] },
  }] }} />);
  fireEvent.click(screen.getByRole('button', { name: /Direct/ }));
  const toggle = screen.getByRole('switch', { name: 'STUN 地址发现' });
  expect(toggle).toBeChecked();
  fireEvent.click(toggle);
  expect(screen.queryByLabelText('STUN 服务器')).toBeNull();
  fireEvent.click(toggle);
  expect(screen.getByLabelText('STUN 服务器')).toHaveValue('stun.example.org:4567');
  fireEvent.click(screen.getByRole('button', { name: '恢复 Cloudflare 默认地址' }));
  expect(screen.getByLabelText('STUN 服务器')).toHaveValue('stun.cloudflare.com:3478');
  fireEvent.click(screen.getByRole('button', { name: '保存 Direct 配置' }));
  await waitFor(() => expect(props.refresh).toHaveBeenCalledTimes(1));
  expect(fetcher).toHaveBeenCalledWith('/api/driver', expect.objectContaining({
    body: expect.stringContaining('"stun_servers":["stun.cloudflare.com:3478"]'),
  }));
});
