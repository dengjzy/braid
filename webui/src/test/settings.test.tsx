import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { createToaster } from '@ui-sdk/react/toast';
import { expect, it, vi } from 'vitest';
import { Settings, SettingsDialogs } from '../Settings';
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
  return { config, refresh: vi.fn(async () => {}), toaster: createToaster(), onClose: vi.fn() };
}

it('saves EasyTier configuration and its credential independently', async () => {
  const fetcher = vi.fn(async () => response({ ok: true, restart_required: true }));
  vi.stubGlobal('fetch', fetcher);
  const { refresh, toaster } = services();
  render(<Settings
    config={config}
    status={null}
    onEditExitNode={vi.fn()}
    exitNodeBusy={false}
    refresh={refresh}
    toaster={toaster}
    tab="drivers"
    scheme="system"
    onTabChange={() => {}}
    onSchemeChange={() => {}}
    onInvite={() => {}}
    onEditPeer={() => {}}
    onEditMeta={() => {}}
    onRemovePeer={() => {}}
    onRestart={() => {}}
  />);

  fireEvent.click(screen.getByRole('button', { name: /EasyTier/ }));
  fireEvent.click(screen.getByRole('switch', { name: '启用 EasyTier' }));
  fireEvent.input(screen.getByLabelText('EasyTier 网络名'), { target: { value: 'field-net' } });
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
};

function showExitSettings(initial: Partial<ExitNodeStatus> = {}) {
  const status: Status = {
    node: 'laptop', overlay_ip: config.overlay.ip,
    peers: {
      nas: { ip: '10.173.0.10', can_exit: true, links: [] },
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
  return { edit, update: (next: Partial<ExitNodeStatus>) => rerender(view(next)), section: within(screen.getByRole('region', { name: '出口节点设置' })) };
}

it('applies each exit role separately and keeps a previously selected offline node available', async () => {
  const { section, edit, update } = showExitSettings();
  const advertise = section.getByRole('switch', { name: '开放本机作为出口节点' });
  const select = section.getByRole('combobox', { name: '出口节点' });
  expect(select).toHaveTextContent('不使用');
  expect(agent.snapshot()).toEqual(expect.arrayContaining([
    expect.objectContaining({ label: '开放本机作为出口节点', confirm: expect.any(String) }),
    expect.objectContaining({ label: '出口节点', confirm: expect.any(String) }),
    expect.objectContaining({ label: '出口模式', confirm: expect.any(String) }),
    expect.objectContaining({ label: '允许局域网直连', confirm: expect.any(String) }),
  ]));
  fireEvent.click(advertise);
  await waitFor(() => expect(advertise).toBeEnabled());
  expect(edit).toHaveBeenCalledExactlyOnceWith({ advertise: true });
  update({ advertise: true });
  expect(advertise).toBeChecked();
  expect(select).toBeDisabled();
  expect(section.getByText('本机正开放为出口，请先关闭')).toBeVisible();
  fireEvent.click(advertise);
  await waitFor(() => expect(advertise).toBeEnabled());
  expect(edit).toHaveBeenLastCalledWith({ advertise: false });
  update({});
  fireEvent.click(select);
  const options = within(await screen.findByRole('listbox'));
  expect(options.queryByRole('option', { name: 'tablet' })).toBeNull();
  fireEvent.click(options.getByRole('option', { name: 'nas' }));
  await waitFor(() => expect(edit).toHaveBeenLastCalledWith({ use_node: 'nas' }));
  update({ use_node: 'offline' });
  expect(advertise).toBeDisabled();
  expect(section.getByText('使用远程出口时不可同时开放本机出口，防止路由环路')).toBeVisible();
  expect(select).toHaveTextContent('offline（已配置）');
  fireEvent.click(select);
  fireEvent.click(within(await screen.findByRole('listbox')).getByRole('option', { name: '不使用' }));
  await waitFor(() => expect(edit).toHaveBeenLastCalledWith({ clear_use_node: true }));
});

it('switches modes live, limits LAN controls to global mode and displays proxy runtime details', async () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });
  try {
    const { section, edit, update } = showExitSettings({ use_node: 'nas' });
    const lan = section.getByRole('switch', { name: '允许局域网直连' });
    expect(lan).toBeChecked();
    fireEvent.click(lan);
    await waitFor(() => expect(lan).toBeEnabled());
    expect(edit).toHaveBeenCalledExactlyOnceWith({ allow_lan: false });
    expect(section.getByText('未启动')).toBeVisible();
    fireEvent.click(section.getByRole('button', { name: '复制本地代理地址' }));
    expect(writeText).toHaveBeenCalledExactlyOnceWith('127.0.0.1:7736');
    fireEvent.click(section.getByRole('radio', { name: '仅本地代理' }));
    await waitFor(() => expect(edit).toHaveBeenLastCalledWith({ mode: 'proxy' }));
    update({ use_node: 'nas', mode: 'proxy', local_proxy_listen: '127.0.0.1:8899', proxy_active: true });
    expect(section.queryByRole('switch', { name: '允许局域网直连' })).toBeNull();
    expect(section.getByText('运行中')).toBeVisible();
    expect(section.getByText('127.0.0.1:8899')).toBeVisible();
    update({ use_node: 'nas', mode: 'proxy', local_proxy_listen: '127.0.0.1:8899', local_proxy_bound: '127.0.0.1:50123', proxy_active: true });
    expect(section.getByText('127.0.0.1:50123')).toBeVisible();
    fireEvent.click(section.getByRole('button', { name: '复制本地代理地址' }));
    expect(writeText).toHaveBeenLastCalledWith('127.0.0.1:50123');
    fireEvent.click(section.getByRole('radio', { name: 'L3 全局' }));
    await waitFor(() => expect(edit).toHaveBeenLastCalledWith({ mode: 'tun' }));
    update({ use_node: 'nas', local_proxy_listen: null, os_route_error: 'route failed', proxy_error: 'port busy' });
    expect(section.getByText('未配置')).toBeVisible();
    expect(section.queryByRole('button', { name: '复制本地代理地址' })).toBeNull();
    expect(section.getByText('系统路由：route failed')).toHaveAttribute('role', 'alert');
    expect(section.getByText('本地代理：port busy')).toHaveAttribute('role', 'alert');
  } finally {
    Reflect.deleteProperty(navigator, 'clipboard');
  }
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

  const dialog = within(screen.getByRole('dialog', { name: '添加节点 / 邀请码' }));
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
  const fetcher = vi.fn(async (_path: string, request?: RequestInit) => {
    if (request?.method === 'DELETE' && removeAttempts++ === 0) {
      return response({ error: '节点配置暂时无法写入' }, 500);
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
  const remove = dialog.getByRole('button', { name: '确认移除 nas' });
  expect(remove).toHaveAttribute('data-agent-confirm', expect.stringContaining('braid.yaml'));
  fireEvent.click(remove);
  expect(await dialog.findByRole('alert')).toHaveTextContent('节点配置暂时无法写入');
  expect(props.onClose).toHaveBeenCalledTimes(1);

  fireEvent.click(remove);
  await waitFor(() => expect(props.onClose).toHaveBeenCalledTimes(2));
  expect(fetcher).toHaveBeenLastCalledWith('/api/peers/nas', expect.objectContaining({ method: 'DELETE' }));
});
