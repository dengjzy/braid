import { useEffect, useRef, useState, useSyncExternalStore } from 'react';
import {
  Accordion, AccordionHeader, AccordionItem, AccordionPanel, AccordionTrigger,
} from '@ui-sdk/react/accordion';
import { Button } from '@ui-sdk/react/button';
import { Dialog, DialogBackdrop, DialogClose, DialogContent, DialogDescription, DialogTitle } from '@ui-sdk/react/dialog';
import { Field, FieldDescription, FieldLabel } from '@ui-sdk/react/field';
import { PasswordInput, PasswordInputControl, PasswordInputToggle } from '@ui-sdk/react/password-input';
import { SegmentedControl, SegmentedControlIndicator, SegmentedControlItem } from '@ui-sdk/react/segmented-control';
import { Tabs, TabsList, TabsPanel, TabsTab } from '@ui-sdk/react/tabs';
import { agent, getAuditLog, getWebMcpStatus, subscribeAuditLog, subscribeWebMcpStatus } from './agent';
import { componentStatus, DRIVERS, LABELS, post } from './api';
import type { ChannelStats, Component, Config, Driver, DriverName, ExitNodeEdit, Membership, Status, UpdatesStatus } from './api';
import { SCHEMES } from './theme';
import type { Scheme } from './theme';
import {
  cidrRange, copySetting, FormActions, FormError, ipv4, NumericField, stringList, submit, TextField,
  ToggleField, useDraft, useSave,
} from './settings-form';
import type { SettingsServices } from './settings-form';
import { ExitPanel } from './ExitPanel';
import { UpdatePanel } from './UpdatePanel';
import { DiagnosticsPanel } from './DiagnosticsPanel';
import { MembershipPanel, type MembershipIntent } from './MembershipPanel';
import { ProviderGuide } from './ProviderGuide';

export { SettingsDialogs } from './SettingsDialogs';
export type { SettingsDialog } from './SettingsDialogs';

const sections = {
  overlay: '常规',
  peers: '节点管理',
  updates: '组件更新',
  diagnostics: '日志与诊断',
  advanced: '高级设置',
};
const advancedSections = { routing: '路由', process: '进程信息', agent: 'Agent' };
export type SettingsTab = Exclude<keyof typeof sections, 'advanced'> | keyof typeof advancedSections;

export function isAdvanced(value: string): value is keyof typeof advancedSections {
  return Object.hasOwn(advancedSections, value);
}

export function UpgradeBadge({ count }: { count: number }) {
  return count > 0 ? <span className="nav-badge mono" aria-label={`${count} 个组件可更新`}>{count}</span> : null;
}

type SettingsProps = SettingsServices & {
  components?: Component[];
  active?: boolean;
  config: Config | null;
  status: Status | null;
  onEditExitNode: (edit: ExitNodeEdit) => Promise<void>;
  exitNodeBusy: boolean;
  updates: UpdatesStatus | null | undefined;
  updatesError: string | null;
  upgradeCount: number;
  onUpdatesChange: (updates: UpdatesStatus) => void;
  membership?: Membership | null;
  membershipError?: string | null;
  onMembershipChange?: (next: Membership) => void;
  membershipIntent?: MembershipIntent;
  onClearMembershipIntent?: () => void;
  tab: SettingsTab;
  onTabChange: (tab: SettingsTab) => void;
  scheme: Scheme;
  onSchemeChange: (scheme: Scheme) => void;
  onInvite: () => void;
  onEditPeer: (name: string) => void;
  onRemovePeer: (name: string) => void;
  onEditMeta: (name: string) => void;
  onRestart: () => void;
  routingPeer?: string | null;
};

export function Settings({
  components = [], active = true,
  config, status, onEditExitNode, exitNodeBusy, updates, updatesError, upgradeCount, onUpdatesChange,
  membership, membershipError, onMembershipChange, membershipIntent, onClearMembershipIntent,
  tab, onTabChange,
  scheme, onSchemeChange, onInvite, onEditPeer, onRemovePeer, onEditMeta,
  onRestart, routingPeer, refresh, toaster,
}: SettingsProps) {
  const isManaged = membership?.mode === 'managed';
  return (
    <Tabs
      className="settings-layout"
      value={isAdvanced(tab) ? 'advanced' : tab}
      aria-label="设置分类"
      onValueChange={(value) => {
        if (value === 'advanced') onTabChange('routing');
        else if (value === 'overlay' || value === 'peers' || value === 'updates' || value === 'diagnostics') onTabChange(value);
      }}
    >
      <aside className="settings-rail">
        <TabsList aria-label="设置分类" className="settings-tabs">
          {Object.entries(sections).map(([value, label]) => (
            <TabsTab key={value} value={value} aria-label={label}
              aria-description={value === 'updates' && upgradeCount > 0 ? `${upgradeCount} 个组件可更新` : undefined}>
              {label}{value === 'updates' && <UpgradeBadge count={upgradeCount} />}
            </TabsTab>
          ))}
        </TabsList>
        {tab === 'overlay' && <p className="settings-rail-note">出口设置立即生效。本机网络设置重启后生效。</p>}
      </aside>
      <div className="settings-content">
        {config ? (
          <>
            <TabsPanel value="overlay" keepMounted className="settings-tab-panel">
              <div className="settings-stack">
                <ExitNodeSettings config={config} status={status} onEditExitNode={onEditExitNode} exitNodeBusy={exitNodeBusy} toaster={toaster} />
                <Appearance scheme={scheme} onSchemeChange={onSchemeChange} />
                <OverlayForm config={config} managed={isManaged} refresh={refresh} toaster={toaster} onEditMeta={() => onEditMeta(config.node)} />
              </div>
            </TabsPanel>
            <TabsPanel value="peers" keepMounted className="settings-tab-panel">
              <div className="settings-stack">
                {membershipError && <FormError>无法读取成员管理：{membershipError}</FormError>}
                {membership && onMembershipChange && (
                  <MembershipPanel
                    membership={membership}
                    config={config}
                    status={status}
                    onMembershipChange={onMembershipChange}
                    refresh={refresh}
                    toaster={toaster}
                    initialAction={membershipIntent}
                    onClearInitialAction={onClearMembershipIntent}
                    onEditMeta={onEditMeta}
                  />
                )}
                {!isManaged && (
                  <PeersForm peers={config.peers} onInvite={onInvite} onEditPeer={onEditPeer} onEditMeta={onEditMeta} onRemovePeer={onRemovePeer} />
                )}
              </div>
            </TabsPanel>
            <TabsPanel value="updates" keepMounted className="settings-tab-panel">
              {updatesError && <FormError>无法读取组件更新：{updatesError}</FormError>}
              {updates
                ? <UpdatePanel updates={updates} onUpdatesChange={onUpdatesChange} refresh={refresh} toaster={toaster} />
                : !updatesError && <p className="surface empty" role="status">
                    {updates === null ? '此版本的本机服务不支持组件更新。' : '正在读取组件更新…'}
                  </p>}
            </TabsPanel>
            <TabsPanel value="diagnostics" className="settings-tab-panel">
              {active && tab === 'diagnostics' && <DiagnosticsPanel />}
            </TabsPanel>
            <TabsPanel value="advanced" keepMounted className="settings-tab-panel">
              <Tabs className="advanced-section" aria-label="高级选项"
                value={isAdvanced(tab) ? tab : 'routing'}
                onValueChange={value => { if (value && isAdvanced(value)) onTabChange(value); }}>
                <TabsList className="network-pages" aria-label="高级选项">
                  {Object.entries(advancedSections).map(([id, title]) => (
                    <TabsTab key={id} value={id}>{title}</TabsTab>
                  ))}
                </TabsList>
                <TabsPanel value="routing" keepMounted className="view-panel">
                  <p className="advanced-hint">通常保留默认值即可。路由偏好在重启后生效。</p>
                  <RoutingForm config={config} refresh={refresh} toaster={toaster}
                    highlight={active && tab === 'routing' ? routingPeer : null} />
                </TabsPanel>
                <TabsPanel value="process" keepMounted className="view-panel">
                  <ProcessInfo config={config} status={status} components={components}
                    onRestart={onRestart} toaster={toaster} />
                </TabsPanel>
                <TabsPanel value="agent" className="view-panel">
                  {active && tab === 'agent' && <AgentDiagnostics />}
                </TabsPanel>
              </Tabs>
            </TabsPanel>
          </>
        ) : (
          <p className="empty surface" role="status">正在读取本机配置…</p>
        )}
      </div>
    </Tabs>
  );
}

type ConfigProps = SettingsServices & { config: Config };

export function ChannelSettings({
  config, status, components = [], openDrivers, onOpenDriversChange, refresh, toaster,
}: ConfigProps & {
  status: Status | null;
  components?: Component[];
  updates?: UpdatesStatus | null;
  openDrivers?: string[];
  onOpenDriversChange?: (next: string[]) => void;
}) {
  const [localOpenDrivers, setLocalOpenDrivers] = useState<string[]>([]);
  const expandedDrivers = openDrivers ?? localOpenDrivers;
  const setExpandedDrivers = onOpenDriversChange ?? setLocalOpenDrivers;

  return (
    <div className="network-channels">
      <div className="channel-heading">
        <h2>连接通道</h2>
        <p>设备已能互连时，无需额外配置。需要更多连接方式时，再启用其他通道。</p>
      </div>
      <DriversForm config={config} components={components} stunMapped={status?.stun_mapped}
        openDrivers={expandedDrivers} onOpenDriversChange={setExpandedDrivers}
        refresh={refresh} toaster={toaster} />
    </div>
  );
}

function ExitNodeSettings({ config, status, onEditExitNode, exitNodeBusy, toaster }: Pick<
  SettingsProps, 'status' | 'onEditExitNode' | 'exitNodeBusy' | 'toaster'
> & { config: Config }) {
  const save = useSave(toaster);
  const live = status?.exit_node;
  const exit = live ?? config.exit_node;
  if (!exit) return null;

  const busy = !live || exitNodeBusy || save.pending;
  const selected = exit.use_node ?? '';
  return (
    <section className="settings-panel surface settings-exit" aria-label="出口节点设置" aria-busy={busy}>
      {live && status
        ? <ExitPanel exit={live} peers={status.peers} busy={busy} onEdit={onEditExitNode} toaster={toaster} />
        : <span className="muted">等待读取出网方式…</span>}
      <ToggleField
        name="advertise" label="开放本机作为出口节点" checked={exit.advertise}
        disabled={busy || Boolean(selected)} onChange={(advertise) => void save.run(() => onEditExitNode({ advertise }))}
        description={selected ? '使用远程出口时不可同时开放本机出口，防止路由环路'
          : live?.advertise && live.proxy_active ? '其他节点可使用出口代理 ' + config.overlay.ip + ':' + live.exit_proxy_port
          : '允许其他节点通过本机出网，将配置 IPv4 转发与出口代理。'}
        confirm={exit.advertise ? '关闭本机出口节点？' : '开放本机作为出口节点？'}
      />
      <FormError>{save.error}</FormError>
    </section>
  );
}

type OverlayField = 'node' | 'cidr' | 'ip' | 'mtu';
const overlayKeys = ['node', 'cidr', 'ip', 'mtu'] as const;

function OverlayForm({ config, managed = false, refresh, toaster, onEditMeta }: ConfigProps & { managed?: boolean; onEditMeta: () => void }) {
  const powerSaving = (config.lazy?.mode ?? 'off') !== 'off';
  const draft = useDraft({
    power_saving: powerSaving,
    node: config.node,
    ...config.overlay,
    mtu: config.overlay.mtu as number | null,
    split_dns: Boolean(config.overlay.split_dns),
    sync_metadata: config.mesh?.sync_metadata ?? true,
    sync_peers: config.mesh?.sync_peers ?? true,
  });
  const { value } = draft;
  const [errors, setErrors] = useState<Partial<Record<OverlayField, string>>>({});
  const save = useSave(toaster);

  function update<K extends keyof typeof value>(key: K, next: (typeof value)[K]) {
    draft.set(key, next);
    setErrors((current) => ({
      ...current, [key]: undefined,
      ...(key === 'cidr' || key === 'ip' ? { ip: undefined, cidr: undefined } : {}),
    }));
    save.clearError();
  }

  function validate(key: OverlayField) {
    const range = cidrRange(value.cidr.trim());
    const ip = ipv4(value.ip.trim());
    switch (key) {
      case 'node': {
        const name = value.node.trim();
        if (!/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i.test(name)) {
          return '输入 1–63 个字母、数字或连字符，首尾须为字母或数字。';
        }
        if (config.peers.some((peer) => peer.name.toLowerCase() === name.toLowerCase())) {
          return '此名称已被其他节点使用。';
        }
        return '';
      }
      case 'cidr':
        if (!range) return '输入有效的 IPv4 网段，例如 10.173.0.0/16。';
        if (config.peers.some((peer) => {
          const peerIp = ipv4(peer.ip);
          return peerIp !== null && (peerIp < range.start || peerIp >= range.end);
        })) return '网段须包含所有已配置节点的 IP。';
        return '';
      case 'ip':
        if (ip === null) return '输入有效的 IPv4 地址，例如 10.173.0.20。';
        if (range && (ip < range.start || ip >= range.end)) return '本机 IP 须位于网段内。';
        if (config.peers.some((peer) => peer.ip === value.ip.trim())) return '此 IP 已被其他节点使用。';
        return '';
      case 'mtu':
        return value.mtu !== null && Number.isInteger(value.mtu) && value.mtu >= 576 && value.mtu <= 1500
          ? '' : 'MTU 须为 576–1500 之间的整数。';
    }
  }

  function blur(key: OverlayField) {
    setErrors((current) => ({ ...current, [key]: validate(key) }));
  }

  async function saveOverlay() {
    const nextErrors = Object.fromEntries(overlayKeys.map((key) => [key, validate(key)]));
    setErrors(nextErrors);
    if (Object.values(nextErrors).some(Boolean)) return;
    await save.run(async () => {
      await post('/api/overlay', {
        ...value, power_saving: value.power_saving === powerSaving ? undefined : value.power_saving,
        node: value.node.trim(), cidr: value.cidr.trim(), ip: value.ip.trim(),
      });
      await refresh();
      draft.reset();
      toaster.success('网络配置已保存');
    });
  }

  return (
    <section className="settings-panel surface">
      <div className="setting-row">
        <div>
          <h4 className="mono">{config.node} · 备注与标签</h4>
          <p className="muted">
            {config.note || '未设置本机备注'}
            {config.tags?.length ? ` · ${config.tags.map((t) => `#${t}`).join(' ')}` : ''}
          </p>
        </div>
        <Button data-variant="ghost" onClick={onEditMeta}>编辑备注/标签</Button>
      </div>

      {managed && (
        <p className="muted" role="status">
          当前处于受管网络模式：本机名、网段、本机 IP 与新节点自动同步由受管清单统一管理，不可在此直接修改。
        </p>
      )}
      <form noValidate onSubmit={(event) => submit(event, saveOverlay)}>
        <fieldset className="settings-fields" disabled={save.pending}>
          <TextField name="node" label="本机名" value={value.node} disabled={managed} onChange={(next) => update('node', next)} onBlur={() => blur('node')} error={errors.node} description={managed ? '受管模式下由网络清单管理。' : '用在邀请码和节点列表中。'} required />
          <TextField name="cidr" label="网段" value={value.cidr} disabled={managed} onChange={(next) => update('cidr', next)} onBlur={() => blur('cidr')} error={errors.cidr} description={managed ? '受管模式下由网络清单管理。' : '所有节点使用同一虚拟网段，例如 172.29.73.0/24。避开局域网、VPN 和容器网段。'} required />
          <TextField name="ip" label="本机 IP" value={value.ip} disabled={managed} onChange={(next) => update('ip', next)} onBlur={() => blur('ip')} error={errors.ip} description={managed ? '受管模式下不可直接改址。' : '选择未占用的地址。改址不会自动同步，请在其他设备的「节点管理」中更新本机对应的 IP 并重启。'} required />
          <NumericField name="mtu" label="MTU" value={value.mtu} min={576} max={1500} onChange={(next) => update('mtu', next)} onBlur={() => blur('mtu')} error={errors.mtu} />
          <ToggleField name="power_saving" label="省电模式" checked={value.power_saving} onChange={(next) => update('power_saving', next)} description="让闲置的备用通道休眠，唤醒时可能需要等待。关闭后，已启用的通道会保持运行。保存并重启后生效。" />
          <ToggleField name="hosts_sync" label="同步系统 hosts 文件" checked={value.hosts_sync} onChange={(next) => update('hosts_sync', next)} description="写入本机与各节点主机名映射。" />
          <ToggleField name="split_dns" label="Split DNS" checked={value.split_dns} disabled onChange={() => {}} description="此版本暂未实现分流解析，可使用 hosts 文件映射节点名称。" />
          <ToggleField name="sync_metadata" label="加密同步备注与标签" checked={value.sync_metadata} onChange={(next) => update('sync_metadata', next)} description="开启后与可信节点交换备注和标签。关闭并重启后，本机停止收发，其他节点已保存的内容会保留。" />
          <ToggleField name="sync_peers" label="加密自动同步新节点" checked={value.sync_peers} disabled={managed} onChange={(next) => update('sync_peers', next)} description={managed ? '受管模式下成员由签名清单同步，不受此开关控制。' : '开启后，本机会介绍新设备，也可自动接纳可信设备介绍的新节点。关闭并重启后仍可手动配对。不会同步已有节点的改址、移除操作或服务密钥。'} />
        </fieldset>
        <FormActions label="保存网络设置" confirm="修改本机网络或同步配置并写入 braid.yaml（重启后生效）" pending={save.pending} error={save.error} />
      </form>
    </section>
  );
}

const credentialLabels: Partial<Record<DriverName, string>> = {
  tailscale: 'Auth key', netbird: 'Setup key', easytier: '网络密钥', vnt: 'Token',
};

function expiryStatusOf(value?: string | null) {
  if (!value) return null;
  const date = new Date(value);
  const remaining = date.getTime() - Date.now();
  if (!Number.isFinite(remaining)) return null;
  const tone = remaining <= 0 ? 'bad' : remaining <= 21 * 86_400_000 ? 'warn' : 'neutral';
  return { label: date.toLocaleDateString('zh-CN'), tone, iso: value };
}

function ProcessSummary({ status }: { status: Status | null }) {
  const rss = status?.rss_bytes;
  return (
    <section className="process-summary" aria-label="Braid 网络进程">
      <div className="settings-toolbar">
        <h4>Braid 网络进程</h4>
        <dl className="process-metrics">
          {status?.pid != null && <div><dt>PID</dt><dd className="mono">{status.pid}</dd></div>}
          {rss != null && <div><dt>常驻内存</dt><dd className="mono">{(rss / 1024 ** 2).toFixed(1)} MiB</dd></div>}
        </dl>
      </div>
      <p className="muted">所有通道共用一个进程，可独立启停。修改通道配置后需重启 Braid。连接情况请查看「连接质量」。</p>
    </section>
  );
}

const channelInfo: Record<DriverName, [string, string]> = {
  direct: ['D', '设备直连与中继'],
  tailscale: ['TS', 'Auth key'],
  netbird: ['NB', 'Setup key'],
  easytier: ['ET', '网络名称与密钥'],
  vnt: ['V', 'Token'],
  zerotier: ['ZT', '网络 ID'],
};

function DriversForm({ config, stunMapped, components, openDrivers, onOpenDriversChange, refresh, toaster }: ConfigProps & {
  components: Component[];
  stunMapped?: boolean;
  openDrivers: string[];
  onOpenDriversChange: (next: string[]) => void;
}) {
  const byDriver = new Map(components.map((item) => [item.driver, item]));

  const [filter, setFilter] = useState('all');
  const channels = (config.available_drivers ?? DRIVERS).map(driver => {
    const saved = config.drivers.find(item => item.driver === driver);
    const live = byDriver.get(driver);
    const status = componentStatus(live, saved?.enabled);
    return { driver, saved, live, status };
  });
  const filters = [
    { id: 'all', label: '全部', items: channels },
    { id: 'enabled', label: '已启用', items: channels.filter(c => c.saved?.enabled) },
    { id: 'issues', label: '需注意', items: channels.filter(c => ['warn','bad'].includes(c.status.tone)) },
  ];
  const visible = filters.find(f => f.id === filter) ?? filters[0];

  return (<>
    <div className="channel-tools" role="group" aria-label="筛选通道">
      {filters.map(f => <button key={f.id} type="button" aria-pressed={filter === f.id} onClick={() => setFilter(f.id)}>
        {f.label} <span>{f.items.length}</span>
      </button>)}
    </div>
    {!visible.items.length && <p className="channel-empty" role="status">{filter === 'issues' ? '当前没有通道报告警告或错误' : '当前没有符合条件的通道'}</p>}
    <Accordion
      multiple
      className="driver-accordion surface"
      aria-label="通道列表"
      value={openDrivers}
      onValueChange={onOpenDriversChange}
    >
      {channels.map(channel => {
        const { driver, saved, live, status } = channel;
        const sidecar = live?.sidecar;
        const isDirect = driver === 'direct';
        const { label: state, tone } = status;
        const label = LABELS[driver];
        const summary = isDirect
          ? (live?.direct_addr ?? null)
          : sidecar?.start?.self_underlay_ip;

        return (
          <AccordionItem key={driver} value={driver} className="driver-accordion-item" hidden={!visible.items.includes(channel)}>
            <AccordionHeader className="driver-accordion-header">
              <AccordionTrigger className="driver-accordion-trigger">
                <span className="channel-mark" data-enabled={!!saved?.enabled} aria-hidden="true">{channelInfo[driver][0]}</span>
                <span className="channel-copy"><span className="driver-row-title">{label}</span>
                  <span className="driver-row-meta muted">{summary || channelInfo[driver][1]}</span>
                </span>
                <span className={`tag ${tone}`}>{state}</span>
              </AccordionTrigger>
            </AccordionHeader>
            <AccordionPanel className="driver-accordion-panel">
              <DriverDetail
                driver={driver}
                config={saved}
                live={live}
                stunMapped={stunMapped}
                refresh={refresh}
                toaster={toaster}
              />
            </AccordionPanel>
          </AccordionItem>
        );
      })}
    </Accordion>
  </>);
}

function ChannelCounters({ label, stats }: { label: string; stats: ChannelStats }) {
  const rows = [
    ['数据包', stats.tx_packets, stats.rx_packets],
    ['字节', stats.tx_bytes, stats.rx_bytes],
    ['队列占用', `${stats.tx_queue} / ${stats.queue_capacity}`, `${stats.rx_queue} / ${stats.queue_capacity}`],
    ['本机丢弃', stats.tx_dropped, stats.rx_dropped],
    ['收发错误', stats.tx_errors, stats.rx_errors],
  ] as const;
  return (
    <details className="channel-counters">
      <summary>{label} 本机收发统计</summary>
      <table className="data-table" aria-label={`${label} 本机收发统计`}>
        <thead><tr><th scope="col">指标</th><th scope="col">发送</th><th scope="col">接收</th></tr></thead>
        <tbody>
          {rows.map(([name, tx, rx]) => (
            <tr key={name}>
              <th scope="row">{name}</th>
              <td className="mono">{tx.toLocaleString('zh-CN')}</td>
              <td className="mono">{rx.toLocaleString('zh-CN')}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <p className="muted">自 Braid 启动以来，累计有 {stats.tx_enqueued} 个包进入发送队列，状态查询失败 {stats.poll_errors} 次。发送量按本机写入统计，无法据此确认对端已收到。</p>
    </details>
  );
}

function DriverDetail({ driver, config, live, stunMapped, refresh, toaster }: SettingsServices & {
  stunMapped?: boolean;
  driver: DriverName;
  config?: Driver;
  live?: Component;
}) {
  const label = LABELS[driver];
  const options = config?.options;
  const credential = credentialLabels[driver];
  const sidecar = live?.sidecar;
  const isDirect = driver === 'direct';
  const expiry = expiryStatusOf(sidecar?.key_expiry ?? config?.credentials?.find((c) => c.expiry)?.expiry);
  const boundPort = sidecar?.start?.listen_port;
  const defaultStun = String(options?.stun_default ?? 'stun.cloudflare.com:3478');
  const savedStun = [
    ...(typeof options?.stun_socket === 'string' ? [options.stun_socket] : []),
    ...(Array.isArray(options?.stun_servers) ? options.stun_servers : []),
  ].join(', ') || defaultStun;
  const lastError = live?.last_error ?? sidecar?.last_error;

  const draft = useDraft({
    enabled: Boolean(config?.enabled),
    listen: config?.listen ?? '[::]:7733',
    stun_enabled: options?.stun_enabled !== false,
    stun_servers: savedStun,
    listen_port: (config?.listen_port ?? 7733) as number | null,
    network_id: typeof options?.network_id === 'string' ? options.network_id : '',
    network_name: typeof options?.network_name === 'string' ? options.network_name : '',
    ip: typeof options?.ip === 'string' ? options.ip : '',
    peers: Array.isArray(options?.peers) ? options.peers.join('\n') : '',
  });
  const { value } = draft;
  const save = useSave(toaster);
  const [portError, setPortError] = useState('');
  const [ipError, setIpError] = useState('');
  const [networkIdError, setNetworkIdError] = useState('');
  const minPort = driver === 'zerotier' && value.enabled ? 1 : 0;
  // NumberInput clamps on blur. Let saveDriver reject an invalid ZeroTier
  // port instead of silently changing the destination (e.g. 0 to 1).
  const portBounds = driver === 'zerotier' ? {} : { min: 0, max: 65535 };

  function update<K extends keyof typeof value>(key: K, next: (typeof value)[K]) {
    draft.set(key, next);
    setPortError('');
    setIpError('');
    setNetworkIdError('');
    save.clearError();
  }

  async function saveDriver() {
    const port = value.listen_port;
    const listen = value.listen.trim();
    if (isDirect ? !listen : port === null || !Number.isInteger(port) || port < minPort || port > 65535) {
      setPortError(isDirect ? '请输入监听地址。' : `端口须为 ${minPort}–65535 之间的整数。`);
      return;
    }
    const servers = stringList(value.stun_servers.replaceAll('，', ','));
    if (isDirect && value.stun_enabled && !servers.length) {
      setPortError('请填写 STUN 地址或恢复默认。');
      return;
    }
    const ip = value.ip.trim();
    const networkId = value.network_id.trim();
    if (driver === 'zerotier' && (networkId || value.enabled)
        && (!/^[0-9a-f]{16}$/i.test(networkId) || networkId === '0000000000000000')) {
      setNetworkIdError('请复制非零的 16 位十六进制 Network ID。10 位的 Node ID 是设备编号。');
      return;
    }
    if ((driver === 'easytier' || driver === 'vnt') && (ip || options?.ip) && ipv4(ip) === null) {
      setIpError('请输入有效的 IPv4 地址。');
      return;
    }
    await save.run(async () => {
      await post('/api/driver', {
        driver,
        enabled: value.enabled,
        ...(isDirect ? {
          listen, stun_enabled: value.stun_enabled,
          ...(value.stun_servers !== savedStun && value.stun_enabled ? { stun_servers: servers } : {}),
        } : { listen_port: port }),
        ...(driver === 'zerotier' && (networkId || options?.network_id) ? { network_id: networkId } : {}),
        ...(driver === 'easytier' ? {
          ...(value.network_name.trim() || options?.network_name ? { network_name: value.network_name.trim() } : {}),
          peers: stringList(value.peers),
        } : {}),
        ...((driver === 'vnt' || driver === 'easytier') && ip ? { ip } : {}),
      });
      await refresh();
      draft.reset();
      toaster.success(`${label} 通道已保存`);
    });
  }

  return (
    <div className="driver-detail-body">
      {(live?.restart_required || lastError) && (
        <div className="ops-error ops-component-error" role="alert">
          {live?.restart_required && <p>无法确认通道已停止。请重启 Braid 后再使用此通道，期间所有通道的连接都可能中断。</p>}
          {lastError && <p>{lastError}</p>}
        </div>
      )}

      {(live || expiry) && (
        <dl className="driver-runtime-meta">
          {isDirect && live?.direct_addr && (
            <div><dt>公网地址发现</dt><dd>{stunMapped == null ? '未运行' : stunMapped ? '已获取映射' : '暂未获取映射'}</dd></div>
          )}
          {live?.direct_addr && <div><dt>监听地址</dt><dd className="mono">{live.direct_addr}</dd></div>}
          {sidecar?.start?.self_underlay_ip && <div><dt>通道 IP</dt><dd className="mono">{sidecar.start.self_underlay_ip}</dd></div>}
          {boundPort != null && boundPort > 0 && <div><dt>{driver === 'zerotier' ? '网络内 UDP 端口' : '实际监听端口'}</dt><dd className="mono">{boundPort}</dd></div>}
          {!isDirect && live?.state === 'running' && live.peer_count != null && (
            <div><dt>通道报告的在线节点</dt><dd className="mono">{live.peer_count}</dd></div>
          )}
          {expiry && <div><dt>密钥到期</dt><dd><time className={`mono ops-expiry ${expiry.tone}`} dateTime={expiry.iso}>{expiry.label}</time></dd></div>}
        </dl>
      )}

      <form noValidate onSubmit={(event) => submit(event, saveDriver)}>
        <fieldset className="settings-fields" disabled={save.pending}>
          <ToggleField name="enabled" label={`启用 ${label}`} checked={value.enabled} onChange={(next) => update('enabled', next)} />
          {isDirect ? (
            <>
            <ToggleField name="stun_enabled" label="STUN 地址发现" checked={value.stun_enabled} onChange={(next) => update('stun_enabled', next)} description="帮助异地设备尝试直连。服务商会看到本机的公网地址和端口。仅限局域网时可关闭。保存并重启后生效。" />
            {value.stun_enabled && <>
              <TextField name="stun_servers" label="STUN 服务器" value={value.stun_servers} onChange={(next) => update('stun_servers', next)} placeholder={defaultStun} description="默认使用 Cloudflare。可填最多 5 个公网域名和端口，用逗号分隔。" required />
              <Button type="button" data-variant="ghost" onClick={() => update('stun_servers', defaultStun)}>恢复 Cloudflare 默认地址</Button>
            </>}
            <TextField name="listen" label="Direct 监听地址" value={value.listen} onChange={(next) => update('listen', next)} placeholder="[::]:7733" error={portError} required />
            </>
          ) : (
            <NumericField
              name="listen_port"
              label={driver === 'zerotier' ? 'ZeroTier 网络内 UDP 端口' : `${label} 监听端口`}
              description={driver === 'zerotier' ? '可与其他通道使用相同端口号。外层 UDP 端口由系统分配，通常无需设置公网端口映射。' : undefined}
              value={value.listen_port} onChange={(next) => update('listen_port', next)}
              {...portBounds} error={portError}
            />
          )}
          {driver === 'zerotier' && <>
            <ProviderGuide driver={driver} links={config?.provider_links} />
            <TextField name="network_id" label="ZeroTier 网络 ID" value={value.network_id} error={networkIdError} onChange={(next) => { update('network_id', next); update('enabled', Boolean(next.trim())); }} />
          </>}
          {driver === 'easytier' && <TextField name="network_name" label="EasyTier 网络名" value={value.network_name} onChange={(next) => update('network_name', next)} />}
          {(driver === 'vnt' || driver === 'easytier') && <TextField name="ip" label={`${label} 通道 IP`} value={value.ip} onChange={(next) => update('ip', next)} error={ipError} />}
          {driver === 'easytier' && <TextField name="peers" label="EasyTier 节点地址" value={value.peers} onChange={(next) => update('peers', next)} multiline description="每行一个地址，可带协议和端口。" />}
        </fieldset>
        <FormActions label={`保存 ${label} 配置`} confirm={`保存 ${label} 通道配置并写入 braid.yaml（重启后生效）`} pending={save.pending} error={save.error} />
      </form>

      {credential && (
        <CredentialForm
          driver={driver}
          credential={credential}
          links={config?.provider_links}
          configured={config?.credentials?.find((item) => item.present)}
          refresh={refresh}
          toaster={toaster}
        />
      )}
    </div>
  );
}

function CredentialForm({ driver, credential, configured, links, refresh, toaster }: SettingsServices & {
  driver: DriverName; credential: string; configured?: { source: string };
  links?: Driver['provider_links'];
}) {
  const label = LABELS[driver];
  const [value, setValue] = useState('');
  const [visible, setVisible] = useState(false);
  const save = useSave(toaster);

  const activate = driver === 'tailscale' || driver === 'netbird';
  async function saveCredential() {
    const secret = value.trim();
    if (!secret) return;
    await save.run(async () => {
      await post('/api/credential', { driver, value: secret, ...(activate ? { activate: true } : {}) });
      setValue('');
      setVisible(false);
      toaster.success(`${label} 密钥已保存`);
      await refresh();
    }, secret);
  }

  return (
    <form className="credential-form" onSubmit={(event) => submit(event, saveCredential)}>
      <ProviderGuide driver={driver} links={links} />
      <div data-agent-secret>
        <Field name="credential">
          <FieldLabel>{label} 密钥</FieldLabel>
          <PasswordInput
            value={value}
            onValueChange={(next) => { setValue(next); save.clearError(); }}
            visible={visible}
            onVisibleChange={setVisible}
            autoComplete="off"
            disabled={save.pending}
            required
          >
            <PasswordInputControl aria-label={`${label} 密钥`} />
            <PasswordInputToggle aria-label={`${visible ? '隐藏' : '显示'} ${label} 密钥`} />
          </PasswordInput>
          <FieldDescription>{credential} · {configured ? <>已配置 · <code>{configured.source}</code></> : '未配置'}</FieldDescription>
        </Field>
      </div>
      <FormActions label={`保存 ${label} 密钥`} confirm={activate ? `保存密钥并启用 ${label}，重启 Braid 后尝试入网` : `将 ${label} 密钥写入本机文件（重启后生效）`} pending={save.pending} error={save.error} />
    </form>
  );
}

function PeersForm({ peers, onInvite, onEditPeer, onEditMeta, onRemovePeer }: Pick<SettingsProps, 'onInvite' | 'onEditPeer' | 'onEditMeta' | 'onRemovePeer'> & { peers: Config['peers'] }) {
  return (
    <section className="settings-section">
      <header className="settings-toolbar">
        <span className="muted">共 <strong className="mono">{peers.length}</strong> 台节点</span>
        <Button className="primary" onClick={onInvite}>添加节点 / 邀请码</Button>
      </header>
      {peers.length ? (
        <div className="table-region settings-peers" role="region" tabIndex={0} aria-label="节点配置表">
          <table className="data-table">
            <thead>
              <tr>
                <th scope="col">节点 / 备注</th>
                <th scope="col">IP</th>
                <th scope="col">直连地址</th>
                <th scope="col">底层通道</th>
                <th scope="col">操作</th>
              </tr>
            </thead>
            <tbody>
              {peers.map((peer) => (
                <tr key={peer.name}>
                  <th scope="row">
                    <div className="mono">{peer.name}</div>
                    {peer.note && <small className="muted">{peer.note}</small>}
                    {peer.tags && peer.tags.length > 0 && (
                      <div className="peer-table-tags">
                        {peer.tags.map((t) => <span key={t} className="node-tag-chip mono">#{t}</span>)}
                      </div>
                    )}
                  </th>
                  <td className="mono">{peer.ip}</td>
                  <td className="mono">{peer.static_direct.join(' · ') || '—'}</td>
                  <td>{peer.underlay.length ? peer.underlay.map(({ driver, addresses }) => (
                    <div className="underlay-line" key={driver}><span>{LABELS[driver] ?? driver}</span> <code>{addresses.join(' · ')}</code></div>
                  )) : '—'}</td>
                  <td>
                    <div className="actions">
                      <Button data-variant="ghost" aria-label={`编辑节点 ${peer.name} 备注`} onClick={() => onEditMeta(peer.name)}>备注</Button>
                      <Button data-variant="ghost" aria-label={`编辑节点 ${peer.name}`} onClick={() => onEditPeer(peer.name)}>地址</Button>
                      <Button data-variant="ghost" className="ops-remove" aria-label={`移除节点 ${peer.name}`} onClick={() => onRemovePeer(peer.name)}>移除</Button>
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : <p className="empty surface">还没有添加其他节点。</p>}
    </section>
  );
}

const routingFields = [
  { name: 'hysteresis', label: '切换迟滞', max: 1, step: 0.05, description: '新线路需达到的延迟/评分改善比例。' },
  { name: 'dup_small_bytes', label: '小包双发阈值（字节）', description: '按载荷长度判断交互小包。设为 0 后，有数据的交互包不再按小包双发。' },
  { name: 'dup_rate_limit_bytes_per_second', label: '双发限速（字节 / 秒）', description: '近 1 秒发往同一节点的总量达到此值时，交互小包仅走主路。大文件传输也计入总量。' },
  { name: 'dup_max_rtt_diff_ms', label: '双发最大延迟差（ms）' },
] as const;

function RoutingForm({ config, refresh, toaster, highlight }: ConfigProps & { highlight?: string | null }) {
  const { prefer, ...numbers } = config.routing;
  const draft = useDraft<{ [K in keyof typeof numbers]: number | null }>(numbers);
  const names = [...new Set([...config.peers.map((peer) => peer.name), ...prefer.map((item) => item.peer)])];
  const preferences = useDraft<Record<string, string>>(Object.fromEntries(prefer.map(({ peer, drivers }) => [peer, drivers.join(', ')])));
  const [errors, setErrors] = useState<Record<string, string>>({});
  const target = useRef<HTMLDivElement>(null);
  const save = useSave(toaster);

  useEffect(() => {
    if (highlight) target.current?.scrollIntoView?.({ block: 'nearest' });
  }, [highlight]);

  function clearError(key: string) {
    setErrors((current) => ({ ...current, [key]: '' }));
    save.clearError();
  }

  async function saveRouting() {
    const invalid: Record<string, string> = {};
    for (const field of routingFields) {
      const value = draft.value[field.name];
      if (field.name === 'hysteresis') {
        if (value === null || !Number.isFinite(value) || value < 0 || value > 1) invalid[field.name] = '迟滞须在 0–1 之间。';
      } else if (value === null || !Number.isSafeInteger(value) || value < 0) {
        invalid[field.name] = '请输入非负整数。';
      }
    }
    const next = names.map((peer) => {
      const drivers = stringList(lookupPreference(preferences.value, peer)).map((driver) => driver.toLowerCase());
      if (drivers.some((driver) => !(config.available_drivers ?? DRIVERS).some((available) => driver === available))) {
        invalid[`prefer:${peer}`] = '请输入下列通道标识。';
      } else if (drivers.length !== new Set(drivers).size) {
        invalid[`prefer:${peer}`] = '同一通道只能出现一次。';
      }
      return { peer, drivers };
    }).filter(({ drivers }) => drivers.length > 0);
    setErrors(invalid);
    if (Object.keys(invalid).length) return;

    await save.run(async () => {
      await post('/api/routing', { ...draft.value, prefer: next });
      await refresh();
      draft.reset();
      preferences.reset();
      toaster.success('路由设置已保存');
    });
  }

  return (
    <section className="settings-panel surface">
      <form noValidate onSubmit={(event) => submit(event, saveRouting)}>
        <fieldset className="settings-fields" disabled={save.pending}>
          {routingFields.map((field) => (
            <NumericField
              key={field.name}
              name={field.name}
              label={field.label}
              min={0}
              max={'max' in field ? field.max : undefined}
              step={'step' in field ? field.step : undefined}
              description={'description' in field ? field.description : undefined}
              value={draft.value[field.name]}
              error={errors[field.name]}
              onChange={(next) => { draft.set(field.name, next); clearError(field.name); }}
            />
          ))}
        </fieldset>
        <fieldset className="settings-preferences settings-stack" disabled={save.pending}>
          <legend>通道同分时的优先顺序</legend>
          <p className="muted">优先选择评分更低的链路。评分相同时，按填写顺序选择通道。用逗号分隔，留空表示无偏好。可选通道有 {(config.available_drivers ?? DRIVERS).map((driver) => <code key={driver}>{driver}</code>)}</p>
          {names.length ? names.map((name) => (
            <div key={name} ref={highlight === name ? target : undefined} className={highlight === name ? 'settings-highlight' : undefined}>
              <TextField
                label={`${name} 通道优先顺序`}
                value={lookupPreference(preferences.value, name)}
                onChange={(next) => { preferences.set(name, next); clearError(`prefer:${name}`); }}
                placeholder="direct, tailscale"
                error={errors[`prefer:${name}`]}
              />
            </div>
          )) : <p className="muted">添加节点后可按节点指定通道顺序。</p>}
        </fieldset>
        <FormActions label="保存路由设置" confirm="修改路由设置并写入 braid.yaml（重启后生效）" pending={save.pending} error={save.error} />
      </form>
    </section>
  );
}

function lookupPreference(preferences: Record<string, string>, peer: string) {
  return Object.hasOwn(preferences, peer) ? preferences[peer] : '';
}

const pathLabels: Record<string, string> = {
  config: '配置文件', identity: '身份私钥', state: '状态目录', socks: 'Socket 目录',
};

function Appearance({ scheme, onSchemeChange }: Pick<SettingsProps, 'scheme' | 'onSchemeChange'>) {
  return (
    <section className="settings-panel surface">
      <div className="setting-row">
        <div>
          <h4>外观</h4>
          <p className="muted">可跟随系统切换浅色和深色。</p>
        </div>
        <SegmentedControl aria-label="外观模式" value={scheme} onValueChange={(value) => {
          const mode = SCHEMES.find((option) => option.value === value);
          if (mode) onSchemeChange(mode.value);
        }}>
          <SegmentedControlIndicator />
          {SCHEMES.map(({ value, label }) => <SegmentedControlItem key={value} value={value}>{label}</SegmentedControlItem>)}
        </SegmentedControl>
      </div>
    </section>
  );
}

function ChannelProcess({ live }: { live: Component }) {
  const label = LABELS[live.driver] ?? live.driver;
  const sidecar = live.sidecar;
  const residency = live?.residency ?? live?.pinned_by;
  if (!residency?.length && !live.generation && sidecar?.restart_count == null
    && sidecar?.restart_delay_ms == null && !live.stats) return null;

  return (
    <section className="settings-panel surface">
      <h4>{label}</h4>
      <dl className="driver-runtime-meta">
        {!!residency?.length && <div><dt>常驻原因</dt><dd className="mono">{residency.join(' · ')}</dd></div>}
        {!!live.generation && <div><dt>实例序号</dt><dd className="mono">{live.generation}</dd></div>}
        {sidecar?.restart_count != null && <div><dt>通道重启次数</dt><dd className="mono">{sidecar.restart_count}</dd></div>}
        {sidecar?.restart_delay_ms != null && <div><dt>重试间隔</dt><dd className="mono">{sidecar.restart_delay_ms} ms</dd></div>}
      </dl>
      {live.stats && <ChannelCounters label={label} stats={live.stats} />}
    </section>
  );
}

function ProcessInfo({ config, status, components, onRestart, toaster }:
  Pick<SettingsProps, 'status' | 'onRestart' | 'toaster'> & {
    config: Config; components: Component[];
  }) {
  return (
    <div className="settings-system-stack" role="region" aria-label="运行详情">
      <section className="settings-panel surface">
        <ProcessSummary status={status} />
        <div className="setting-row">
          <div>
            <h4>后台服务</h4>
            <p className="muted">{config.managed ? '系统托管服务会在重启后重新加载配置，期间隧道连接会中断。' : '当前由终端前台运行，请在终端重启。'}</p>
          </div>
          <div className="actions">
            <span className={`tag ${config.managed ? 'ok' : 'neutral'}`}>{config.managed ? '系统托管' : '前台运行'}</span>
            {config.managed && <Button onClick={onRestart}>重启服务</Button>}
          </div>
        </div>

        {Object.keys(config.paths).length > 0 && <div className="setting-block">
          <h4>文件位置</h4>
          <dl className="settings-paths">
            {Object.entries(config.paths).map(([key, path]) => {
              const label = pathLabels[key] ?? key;
              return (
                <div key={key} className="settings-path">
                  <dt>{label}</dt>
                  <dd><code>{path}</code></dd>
                  <Button data-variant="ghost" aria-label={`复制${label}路径`} onClick={() => copySetting(path, label + '路径', toaster)}>复制</Button>
                </div>
              );
            })}
          </dl>
        </div>}
      </section>
      {components.map(live => <ChannelProcess key={live.driver} live={live} />)}
    </div>
  );
}

function AgentDiagnostics() {
  const audit = useSyncExternalStore(subscribeAuditLog, getAuditLog);
  const webmcp = useSyncExternalStore(subscribeWebMcpStatus, getWebMcpStatus);
  const [snapshot, setSnapshot] = useState<string | null>(null);
  const [count, setCount] = useState(0);

  useEffect(() => {
    const update = () => {
      const components = agent.snapshot();
      setCount(components.reduce((total, component) => {
        if (component.component === 'closed' || component.offPage) return total;
        return total + (component.component === 'more' ? component.more ?? 0 : 1);
      }, 0));
    };
    update();
    const timer = window.setInterval(update, 1500);
    return () => window.clearInterval(timer);
  }, [audit]);

  return (
    <section className="settings-panel surface">
      <header className="settings-toolbar">
        <h4>Agent Bridge 与 WebMCP</h4>
        <div className="actions">
          <span className="tag ok">Agent 可用</span>
          <span className={`tag ${webmcp.registered ? 'ok' : 'neutral'}`}>
            {webmcp.registered ? 'WebMCP 已注册' : !webmcp.supported ? '当前浏览器未开启 WebMCP' : webmcp.pending ? 'WebMCP 注册中' : 'WebMCP 未注册'}
          </span>
        </div>
      </header>
      <div className="agent-meta-row">
        <span className="muted">当前组件 <strong className="mono">{count}</strong> · 操作记录 <strong className="mono">{audit.length}</strong></span>
        <Button data-variant="ghost" aria-label="查看 Agent 快照" onClick={() => setSnapshot(JSON.stringify(agent.snapshot(), null, 2))}>查看快照</Button>
      </div>
      {audit.length > 0 && (
        <div className="table-region" tabIndex={0} role="region" aria-label="Agent 操作记录表">
          <table className="data-table">
            <thead><tr><th scope="col">时间</th><th scope="col">来源</th><th scope="col">组件</th><th scope="col">动作</th><th scope="col">值</th><th scope="col">说明</th></tr></thead>
            <tbody>{[...audit].reverse().map((entry, index) => (
              <tr key={`${entry.timestamp}:${audit.length - index}`}>
                <td className="mono"><time dateTime={entry.timestamp}>{new Date(entry.timestamp).toLocaleTimeString('zh-CN')}</time></td>
                <td>{entry.source}</td><td>{entry.label ?? entry.component}</td><td>{entry.key}</td>
                <td><code>{typeof entry.value === 'string' ? entry.value : JSON.stringify(entry.value) ?? '—'}</code></td>
                <td>{entry.reason || '—'}</td>
              </tr>
            ))}</tbody>
          </table>
        </div>
      )}
      <Dialog open={snapshot !== null} onOpenChange={(open) => { if (!open) setSnapshot(null); }}>
        <DialogBackdrop />
        <DialogContent className="settings-dialog snapshot-dialog">
          <DialogTitle>Agent 快照</DialogTitle>
          <DialogDescription>当前可供 Agent 读取和调用的页面组件。</DialogDescription>
          <pre tabIndex={0} aria-label="Agent 快照 JSON" className="settings-snapshot mono">{snapshot}</pre>
          <div className="actions"><DialogClose aria-label="关闭快照窗口">关闭</DialogClose></div>
        </DialogContent>
      </Dialog>
    </section>
  );
}
