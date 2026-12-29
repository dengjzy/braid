import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { App } from '../App';
import { agent } from '../agent';
import { getUpdates } from '../api';
import type { AvailableRelease, ComponentKind, Config, UpdatesStatus } from '../api';

const target = 'linux-x86_64';
const signer = 'ed25519:11qYAYdk9Jpj7z8q2TzJd8OKKpZHNKZ90tLy0D8j0F8=';
const newSigner = 'ed25519:PUAXw+hDiVqStwqnTRt+vJyYLM8uxJaMwM1V8Sr0Zgw=';
const binaries: Record<ComponentKind, string> = {
  core: 'braid', tailscale: 'braid-ts', netbird: 'braid-nb', easytier: 'braid-et', zerotier: 'braid-zt', vnt: 'braid-vnt',
};

function release(component: ComponentKind, changes: Partial<AvailableRelease> = {}): AvailableRelease {
  return {
    component, target, semver: '0.1.0', rank: 12, proto_abi: 1, sha256: 'a'.repeat(64), size: 14_820_112,
    signer_pubkey: signer, created_ms: 1_765_400_000_000, signature: `signed-${component}-${changes.target ?? target}`, sources: ['dell', 'nas'],
    local_cached: false, compatible: true, is_upgrade: true, ...changes,
  };
}

function updateStatus(): UpdatesStatus {
  const offers: Partial<Record<ComponentKind, AvailableRelease>> = {
    core: release('core', { sha256: 'b'.repeat(64) }),
    tailscale: release('tailscale', { notes: '改善通道重连' }),
    netbird: release('netbird', { compatible: false, proto_abi: 2, incompatible_reason: '当前核心仅支持 ABI 1' }),
    easytier: release('easytier', { is_upgrade: false, rank: 4 }),
  };
  return {
    enabled: true, managed: true, target, serve_port: 7737, store_dir: '/var/lib/braid/releases',
    trusted_signers: [signer], pending_core_upgrade: false, serve_active: true,
    components: (Object.keys(binaries) as ComponentKind[]).map((component, i) => ({
      component, binary: '/var/lib/braid/bin/' + binaries[component],
      installed: component === 'zerotier' ? null
        : { target, semver: '0.1.0', rank: i + 1, sha256: '1'.repeat(64), proto_abi: 1, updated_ms: 123 },
      available: offers[component] ?? null,
    })),
    staged_releases: [
      release('core', { target: 'darwin-arm64', rank: 24, notes: 'Mac 核心更新', local_cached: true, sources: ['dell'] }),
      release('tailscale', { target: 'windows-x86_64', rank: 18, notes: 'Windows 通道更新', sources: ['desktop'] }),
    ],
  };
}

type PostHandler = (path: string, init: RequestInit, updates: UpdatesStatus) => Response | Promise<Response>;

function fixture(onPost?: PostHandler) {
  const updates = updateStatus();
  const config: Config = {
    node: 'dell', managed: true, drivers: [], peers: [], paths: {},
    overlay: { cidr: '10.0.0.0/24', ip: '10.0.0.1', mtu: 1200, hosts_sync: true },
    routing: { hysteresis: 0.15, dup_small_bytes: 512, dup_rate_limit_bytes_per_second: 131072, dup_max_rtt_diff_ms: 150, prefer: [] },
  };
  const fetcher = vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method === 'POST' && onPost) return onPost(path, init, updates);
    switch (path) {
      case '/api/updates': return Response.json(updates);
      case '/api/config': return Response.json(config);
      case '/api/status': return Response.json({ node: config.node, overlay_ip: config.overlay.ip, peers: {} });
      case '/api/components':
      case '/api/events': return Response.json([]);
      default: return new Response(null, { status: 404 });
    }
  });
  vi.stubGlobal('fetch', fetcher);
  window.history.replaceState(null, '', '/');
  return { fetcher, updates };
}

async function confirmInstall() {
  const dialog = await screen.findByRole('alertdialog', { name: '确认安装 Braid 更新' });
  expect(dialog).toHaveTextContent('SHA-256');
  expect(dialog).toHaveTextContent(signer);
  expect(dialog).toHaveTextContent('旧版清单');
  fireEvent.click(within(dialog).getByRole('button', { name: '确认安装' }));
}

async function openUpdates() {
  fireEvent.click(await screen.findByRole('tab', { name: /^设置/ }));
  fireEvent.click(await screen.findByRole('tab', { name: /^组件更新/ }));
  return within(await screen.findByRole('region', { name: '本机组件与加密更新' }));
}

it('shows blocked releases with reasons and excludes them from both upgrade badges', async () => {
  const { updates } = fixture();
  updates.components[0].available = release('core',{ compatible:false, notes:'改善通道重连', incompatible_reason:'当前核心仅支持 ABI 1' });
  updates.serve_error = '端口正被使用';
  updates.serve_active = false;
  updates.pending_core_upgrade = true;
  render(<App />);
  const local = await openUpdates();
  expect(screen.queryAllByLabelText(/个组件可更新/)).toHaveLength(0);
  expect(local.getByText(target)).toBeVisible();
  expect(local.getByText(/7737/)).toBeVisible();
  expect(local.getByText(/端口正被使用/)).toBeVisible();
  expect(local.getByText(/正在等待新版本启动确认/)).toBeVisible();

  const core = local.getByRole('row', { name: /Braid/ });
  for(const text of ['v0.1.0 · 等级 12','14.1 MB','改善通道重连','所有通道的连接都可能短暂中断','当前核心仅支持 ABI 1']) expect(core).toHaveTextContent(text);
  expect(core).toHaveTextContent(/dell.*nas/);
  expect(within(core).getByRole('button',{name:/加密更新/})).toBeDisabled();
  for (const name of ['Tailscale','NetBird','EasyTier','ZeroTier','VNT']) expect(local.queryByRole('row',{name:new RegExp(name)})).toBeNull();
  const cache = screen.getByRole('region', { name: '跨平台分发缓存' });
  for (const value of ['darwin-arm64', '等级 24', 'Mac 核心更新', 'dell', '本机已缓存']) expect(cache).toHaveTextContent(value);
  expect(cache).not.toHaveTextContent('Windows 通道更新');
});

it.each([true, false])('offers only the whole Braid update and warns about all channels when managed = %s', async managed => {
  const { fetcher, updates } = fixture(() => Response.json({
    ok: true, component: 'core', semver: '0.1.0', rank: 12,
    hot_reloaded: false, restart_triggered: managed, restart_required: !managed,
  }));
  // Deliberately retain older per-channel rows and cached offers.
  updates.embedded = true;
  updates.managed = managed;
  updates.components[0].binary = null;
  render(<App />);
  const top = within(screen.getByRole('tab', { name: '设置' }));
  expect(await top.findByLabelText('1 个组件可更新')).toHaveTextContent('1');
  const local = await openUpdates();
  expect(within(screen.getByRole('tab', { name: '组件更新' })).getByLabelText('1 个组件可更新')).toBeVisible();
  expect(local.getAllByRole('rowheader')).toHaveLength(1);
  expect(local.getByRole('rowheader')).toHaveTextContent('Braid');
  expect(local.getByText(/通道和 Web 界面随 Braid 一起更新/)).toBeVisible();
  const impact = managed ? /请求重启服务.*所有通道.*可能短暂中断/ : /手动重启 Braid.*所有通道.*可能短暂中断/;
  expect(local.getByText(impact)).toBeVisible();
  const button = local.getByRole('button', { name: '加密更新 Braid' });
  expect(button).toHaveAttribute('data-agent-confirm', expect.stringMatching(impact));
  expect(button).toHaveAccessibleDescription(impact);
  expect(local.queryByRole('button', { name: '加密更新 Tailscale' })).toBeNull();
  const staged = screen.getByRole('region', { name: '跨平台分发缓存' });
  expect(staged).toHaveTextContent('Mac 核心更新');
  expect(staged).not.toHaveTextContent(/Tailscale|Windows 通道更新/);
  const command = screen.getByLabelText('发布命令');
  expect(command).toHaveTextContent('--component core --binary ./bin/braid --target linux-x86_64');
  expect(command).not.toHaveTextContent(/tailscale|zerotier|vnt/);
  fireEvent.click(button);
  await confirmInstall();
  expect(await local.findByText(managed ? /已请求重启服务/ : /请手动重启 Braid/)).toBeVisible();
  expect(fetcher).toHaveBeenCalledWith('/api/updates/apply', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ component: 'core', sha256: 'b'.repeat(64) }),
  }));
});

it('does not expose a channel-only cache after an embedded scan or through off-page controls', async () => {
  const { updates } = fixture((_path, _init, next) => {
    next.components[0].available = null;
    next.staged_releases = next.staged_releases.filter(item => item.component !== 'core');
    return Response.json({ ok: true, updates: next });
  });
  updates.embedded = true;
  updates.target = 'windows-x86_64';
  render(<App />);
  const local = await openUpdates();
  expect(screen.getByLabelText('发布命令')).toHaveTextContent('--component core --binary ./bin/braid.exe --target windows-x86_64');
  fireEvent.click(local.getByRole('button', { name: '扫描本地缓存' }));
  expect(await local.findByText('本地缓存扫描完成')).toBeVisible();
  expect(screen.queryByLabelText(/个组件可更新/)).toBeNull();
  expect(screen.queryByRole('region', { name: '跨平台分发缓存' })).toBeNull();
  fireEvent.click(screen.getByRole('tab', { name: '网络' }));
  const controls = await agent.query({ closed: true });
  expect(controls).toContainEqual(expect.objectContaining({ label: '扫描本地缓存', offPage: true }));
  expect(controls).not.toContainEqual(expect.objectContaining({ label: expect.stringMatching(/^加密更新 /) }));
}, 20_000);

it('discovers update controls through Agent Bridge while both navigation panels are closed', async () => {
  fixture();
  render(<App />);
  await within(screen.getByRole('tab', { name: /^设置/ })).findByLabelText('1 个组件可更新');
  const controls = await waitFor(() => agent.query({ closed: true }), { timeout: 15_000 });
  expect(controls).toContainEqual(expect.objectContaining({
    label: '加密更新 Braid', offPage: true, confirm: expect.stringContaining('等级 12'),
  }));
  expect(controls).toContainEqual(expect.objectContaining({ label: '扫描本地缓存', offPage: true }));
  expect(screen.getByRole('tab', { name: '设备' })).toHaveAttribute('aria-selected', 'true');
}, 20_000);

it('scans the cache on demand and publishes the new upgrade count', async () => {
  const { fetcher, updates } = fixture((_path, _init, status) => {
    status.components[0].available = release('core');
    return Response.json({ ok: true, updates: status });
  });
  updates.components.forEach(component => { component.available = null; });
  updates.staged_releases = [];
  render(<App />);
  const local = await openUpdates();
  expect(screen.queryByLabelText(/个组件可更新/)).toBeNull();
  expect(screen.queryByRole('region', { name: '跨平台分发缓存' })).toBeNull();
  fireEvent.click(local.getByRole('button', { name: '扫描本地缓存' }));
  await waitFor(() => expect(within(screen.getByRole('tab', { name: /^设置/ })).getByLabelText('1 个组件可更新')).toBeVisible());
  expect(fetcher).toHaveBeenCalledWith('/api/updates/scan', expect.objectContaining({ method: 'POST' }));
});

it('adds, copies and removes trusted keys and switches distribution live', async () => {
  const { fetcher } = fixture((_path, init, updates) => {
    Object.assign(updates, JSON.parse(String(init.body)));
    updates.serve_active = updates.enabled;
    return Response.json({ ok: true, restart_required: false, updates });
  });
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });
  try {
    render(<App />);
    const local = await openUpdates();
    const keys = within(screen.getByRole('region', { name: /受信任发布公钥/ }));
    expect(local.getByText('分发中')).toBeVisible();
    const add = keys.getByRole('button', { name: '添加公钥' });
    fireEvent.input(keys.getByLabelText('发布公钥'), { target: { value: newSigner } });
    expect(add).toHaveAttribute('data-agent-confirm');
    fireEvent.click(add);
    const remove = await keys.findByRole('button', { name: `移除发布公钥 ${newSigner}` });
    expect(fetcher).toHaveBeenCalledWith('/api/updates/config', expect.objectContaining({
      method: 'POST', body: JSON.stringify({ trusted_signers: [signer, newSigner] }),
    }));
    fireEvent.click(keys.getByRole('button', { name: `复制发布公钥 ${newSigner}` }));
    expect(writeText).toHaveBeenCalledWith(newSigner);
    expect(remove).toHaveAttribute('data-agent-confirm');
    fireEvent.click(remove);
    await waitFor(() => expect(remove).not.toBeInTheDocument());
    expect(fetcher).toHaveBeenCalledWith('/api/updates/config', expect.objectContaining({
      method: 'POST', body: JSON.stringify({ trusted_signers: [signer] }),
    }));
    const toggle = keys.getByRole('switch', { name: '启用网内加密更新' });
    expect(toggle).toHaveAttribute('data-agent-confirm');
    fireEvent.click(toggle);
    await waitFor(() => expect(toggle).not.toBeChecked());
    expect(local.getByText('已停用')).toBeVisible();
    expect(fetcher).toHaveBeenCalledWith('/api/updates/config', expect.objectContaining({
      method: 'POST', body: JSON.stringify({ enabled: false }),
    }));
    expect(screen.queryByRole('button', { name: '立即重启' })).toBeNull();
  } finally {
    Reflect.deleteProperty(navigator, 'clipboard');
  }
});

it('keeps rejected signer input editable and shows the daemon validation error inline', async () => {
  const { updates } = fixture(() => Response.json({ error: '公钥签名格式无效' }, { status: 400 }));
  updates.trusted_signers = [];
  render(<App />);
  await openUpdates();
  const keys = within(screen.getByRole('region', { name: /受信任发布公钥/ }));
  expect(keys.getByText(/尚未配置发布公钥/)).toBeVisible();
  const field = keys.getByLabelText('发布公钥');
  fireEvent.input(field, { target: { value: 'ed25519:invalid' } });
  fireEvent.click(keys.getByRole('button', { name: '添加公钥' }));
  expect(await keys.findByRole('alert')).toHaveTextContent('公钥签名格式无效');
  expect(field).toHaveValue('ed25519:invalid');
});

it('requires Agent approval before applying the Braid release and refreshes its installed rank', async () => {
  const { fetcher } = fixture((_path, _init, updates) => {
    const channel = updates.components.find(c => c.component === 'core')!;
    const { rank, semver, sha256 } = channel.available!;
    Object.assign(channel.installed!, { rank, semver, sha256 });
    channel.available!.is_upgrade = false;
    return Response.json({ ok: true, component: channel.component, rank, semver,
      hot_reloaded: false, restart_triggered: false, restart_required: true });
  });
  render(<App />);
  const local = await openUpdates();
  const apply = local.getByRole('button', { name: '加密更新 Braid' });
  expect(apply).toHaveAttribute('data-agent-confirm', expect.stringContaining('等级 12'));
  let pending!: ReturnType<typeof agent.act>;
  await act(async () => { pending = agent.act({ steps: [{ ref: '加密更新 Braid', action: 'press' }] }); });
  const approval = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
  expect(approval).toHaveTextContent('所有通道的连接都可能短暂中断');
  expect(fetcher.mock.calls.some(([url]) => url === '/api/updates/apply')).toBe(false);
  fireEvent.click(within(approval).getByRole('button', { name: '允许执行' }));
  expect(await act(() => pending)).toMatchObject({ ok: true });
  expect(fetcher.mock.calls.some(([url]) => url === '/api/updates/apply')).toBe(false);
  await confirmInstall();
  expect(fetcher).toHaveBeenCalledWith('/api/updates/apply', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ component: 'core', sha256: 'b'.repeat(64) }),
  }));
  const row = within(local.getByRole('row', { name: /Braid/ }));
  expect(await row.findByText('更新已安装，请手动重启 Braid 使更新生效。')).toBeVisible();
  expect(await row.findByText('暂无可用更新')).toBeVisible();
  expect(row.getByText('v0.1.0 · 等级 12')).toBeVisible();
});

it.each([
  [true, '已请求重启服务。重启后请刷新页面，核对 Braid 版本和链路状态。'],
  [false, '更新已安装，请手动重启 Braid 使更新生效。'],
] as const)('shows the core apply outcome when managed = %s', async (managed, message) => {
  const { fetcher, updates } = fixture(() => Response.json({ ok: true, component: 'core', semver: '0.1.0', rank: 12,
    hot_reloaded: false, restart_triggered: managed, restart_required: !managed }));
  updates.managed = managed;
  render(<App />);
  const local = await openUpdates();
  fireEvent.click(local.getByRole('button', { name: '加密更新 Braid' }));
  await confirmInstall();
  expect(await local.findByText(message)).toBeVisible();
  expect(fetcher).toHaveBeenCalledWith('/api/updates/apply', expect.objectContaining({
    method: 'POST', body: JSON.stringify({ component: 'core', sha256: 'b'.repeat(64) }),
  }));
});

it('prevents duplicate applies while busy and allows retry after a failed verification', async () => {
  let respond!: (response: Response) => void;
  const first = new Promise<Response>(resolve => { respond = resolve; });
  const post = vi.fn<PostHandler>().mockImplementationOnce(() => first).mockImplementationOnce(() =>
    Response.json({ ok: true, component: 'core', semver: '0.1.0', rank: 12,
      hot_reloaded: false, restart_triggered: true, restart_required: false }));
  fixture(post);
  render(<App />);
  const local = await openUpdates();
  const row = within(local.getByRole('row', { name: /Braid/ }));
  const apply = row.getByRole('button', { name: '加密更新 Braid' });
  fireEvent.click(apply);
  await confirmInstall();
  expect(apply).toBeDisabled();
  fireEvent.click(apply);
  expect(post).toHaveBeenCalledTimes(1);
  await act(async () => respond(Response.json({ error: '软件包校验失败' }, { status: 400 })));
  expect(await row.findByRole('alert')).toHaveTextContent('软件包校验失败');
  expect(apply).toBeEnabled();
  fireEvent.click(apply);
  await confirmInstall();
  expect(await row.findByText('已请求重启服务。重启后请刷新页面，核对 Braid 版本和链路状态。')).toBeVisible();
  expect(row.queryByRole('alert')).toBeNull();
  expect(post).toHaveBeenCalledTimes(2);
});

it.each([404, 405])('supports older daemons that return HTTP %d for component updates', async status => {
  const { fetcher } = fixture();
  const serve = fetcher.getMockImplementation()!;
  fetcher.mockImplementation((path, init) => path === '/api/updates'
    ? Promise.resolve(new Response('unsupported', { status })) : serve(path, init));
  expect(await getUpdates()).toBeNull();
  render(<App />);
  fireEvent.click(await screen.findByRole('tab', { name: '设置' }));
  expect(await screen.findByLabelText('本机名')).toHaveValue('dell');
  fireEvent.click(screen.getByRole('tab', { name: '组件更新' }));
  expect(await screen.findByText('此版本的本机服务不支持组件更新。')).toBeVisible();
  expect(screen.queryByLabelText(/个组件可更新/)).toBeNull();
});

it('saves an opt-in source, shows cached metadata and checks without installing', async () => {
  const { updates, fetcher } = fixture((path, init, status) => {
    if (path === '/api/updates/config') Object.assign(status, JSON.parse(String(init.body)));
    if (path === '/api/updates/scan') Object.assign(status.feed!, { state: 'verified', error: null });
    return Response.json({ ok: true, updates: status });
  });
  updates.feed_url = 'https://example.org/dist/index.json';
  Object.assign(updates.components[0].available!, {
    indexed: true, policy: { channel: 'preview', drivers: ['direct'], minimum_version: '0.0.8', expires_ms: 2_000_000_000_000 },
  });
  updates.feed = { state: 'cached', checked_ms: 1000, sequence: 14, expires_ms: 10000, error: 'index request failed' };
  render(<App />);
  const local = await openUpdates();
  const source = within(screen.getByRole('region', { name: '版本来源' }));
  expect(source.getByRole('status')).toHaveTextContent('使用上次验证的索引');
  expect(source.getByRole('alert')).toHaveTextContent('在线检查未完成');
  fireEvent.change(source.getByLabelText('版本通道'), { target: { value: 'preview' } });
  fireEvent.click(source.getByRole('button', { name: '保存更新设置' }));
  expect(await source.findByText('更新设置已保存')).toBeVisible();
  expect(updates.channel).toBe('preview');
  fireEvent.click(local.getByRole('button', { name: '检查更新' }));
  expect(await source.findByText(/在线索引已验证/)).toBeVisible();
  fireEvent.click(local.getByRole('button', { name: '加密更新 Braid' }));
  const dialog = await screen.findByRole('alertdialog', { name: '确认安装 Braid 更新' });
  expect(dialog).toHaveTextContent('未检测到独立恢复入口');
  expect(dialog).toHaveTextContent('签名索引 #14');
  expect(dialog).toHaveTextContent('v0.0.8');
  expect(dialog).toHaveTextContent('清单有效期');
  expect(dialog).toHaveTextContent(signer);
  fireEvent.click(within(dialog).getByRole('button', { name: '取消' }));
  expect(fetcher.mock.calls.some(([url]) => url === '/api/updates/apply')).toBe(false);
});
