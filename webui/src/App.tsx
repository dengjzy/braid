import { useEffect, useId, useRef, useState } from 'react';
import { Button } from '@ui-sdk/react/button';
import { Command, CommandEmpty, CommandGroup, CommandGroupLabel, CommandInput, CommandItem, CommandItemIcon, CommandList } from '@ui-sdk/react/command';
import { Dialog, DialogBackdrop, DialogClose, DialogContent, DialogTitle, DialogTrigger } from '@ui-sdk/react/dialog';
import { Tabs, TabsList, TabsPanel, TabsTab } from '@ui-sdk/react/tabs';
import { Toast, ToastClose, ToastDescription, ToastRegion, ToastTitle, createToaster } from '@ui-sdk/react/toast';
import { Tooltip, TooltipContent, TooltipTrigger } from '@ui-sdk/react/tooltip';
import { AgentConfirmation } from './AgentConfirmation';
import { copyText, driverLabel, errorMessage, latestMeta, post, samePeerSession } from './api';
import type { Component, Config, PingResult, Pings } from './api';
import { Icon } from './Icons';
import type { IconName } from './Icons';
import { NodeMetaDialog } from './NodeMetaDialog';
import type { MembershipIntent } from './MembershipPanel';
import { ChannelSettings, isAdvanced, Settings, SettingsDialogs, UpgradeBadge } from './Settings';
import type { SettingsDialog, SettingsTab } from './Settings';
import { ExitCheckContext, useExitCheck } from './ExitHealth';
import { useTelemetry } from './telemetry';
import { SCHEMES, useScheme } from './theme';
import type { Scheme } from './theme';
import { LinksView, NodesView, PeerDrawer } from './Views';
import type { LinksSubView } from './Views';

import { Home } from './Home';

const VIEWS = {
  home: '设备',
  network: '网络',
  settings: '设置',
} as const;
type View = keyof typeof VIEWS;
const NETWORK = { network: '网络概览', components: '通道', links: '连接质量' } as const;
type NetworkPage = keyof typeof NETWORK;
type Page = View | NetworkPage;

function isNetwork(value: string): value is NetworkPage {
  return Object.hasOwn(NETWORK, value);
}

const viewIcons: Record<View, IconName> = { home: 'monitor', network: 'nodes', settings: 'settings' };
const themeIcons: Record<Scheme, IconName> = { system: 'monitor', light: 'sun', dark: 'moon' };

function isView(value: string): value is View {
  return Object.hasOwn(VIEWS, value);
}

function parseRouteFromHash(): { view: Page; linksMode?: LinksSubView } {
  const hash = window.location.hash.slice(1);
  if (hash === 'events' || hash === 'links') return { view: 'links', linksMode: hash === 'events' ? 'events' : 'matrix' };
  if (hash === 'overview') return { view: 'network' };
  return { view: isView(hash) || isNetwork(hash) ? hash : 'home' };
}

export function App() {
  const initial = parseRouteFromHash();
  const { status, config, components, histories, sampledAt, statusError, configError, componentError,
    updates, updatesError, onUpdatesChange, membership, membershipError, onMembershipChange, refresh, editExitNode, exitNodeBusy } = useTelemetry();
  const isManaged = membership?.mode === 'managed';
  const exitCheck = useExitCheck(status, exitNodeBusy, Boolean(statusError));
  const upgradeCount = updates?.enabled && !updates.pending_core_upgrade
    ? updates.components.filter(c => c.available?.is_upgrade && c.available.compatible).length : 0;
  const [view, setView] = useState<Page>(initial.view);
  const [linksMode, setLinksMode] = useState<LinksSubView>(initial.linksMode ?? 'matrix');
  const [settingsTab, setSettingsTab] = useState<SettingsTab>('overlay');
  const [membershipIntent, setMembershipIntent] = useState<MembershipIntent>(null);
  const [openDrivers, setOpenDrivers] = useState<string[]>([]);
  const [routingPeer, setRoutingPeer] = useState<string | null>(null);
  const [selectedPeer, setSelectedPeer] = useState<string | null>(null);
  const [metaTarget, setMetaTarget] = useState<string | null>(null);
  const [dialog, setDialog] = useState<SettingsDialog | null>(null);
  const [toaster] = useState(() => createToaster());
  const [pings, setPings] = useState<Pings>({});
  const pendingPings = useRef(new Map<string, AbortController>());
  const previousStatus = useRef(status);
  const { scheme, changeScheme } = useScheme();

  useEffect(() => {
    const previous = previousStatus.current;
    previousStatus.current = status;
    if (!previous) return;
    const expired = Object.keys(previous.peers).filter(peer => statusError || !samePeerSession(previous, status, peer));
    if (!expired.length) return;
    for (const peer of expired) {
      pendingPings.current.get(peer)?.abort();
      pendingPings.current.delete(peer);
    }
    setPings(current => {
      const next = { ...current };
      for (const peer of expired) delete next[peer];
      return next;
    });
  }, [status, statusError]);

  useEffect(() => {
    if (view !== 'settings') {
      setSettingsTab(current => isAdvanced(current) ? 'overlay' : current);
      setRoutingPeer(null);
    }
  }, [view]);

  useEffect(() => {
    const requests = pendingPings.current;
    const onHashChange = () => {
      const next = parseRouteFromHash();
      setView(next.view);
      if (next.linksMode) setLinksMode(next.linksMode);
    };
    window.addEventListener('hashchange', onHashChange);
    return () => {
      window.removeEventListener('hashchange', onHashChange);
      for (const request of requests.values()) request.abort();
      requests.clear();
      toaster.dismiss();
    };
  }, [toaster]);

  function navigate(next: Page, replace = false) {
    if (next === 'links') setLinksMode('matrix');
    const hash = `#${next}`;
    if (window.location.hash !== hash) {
      if (replace) window.history.replaceState(window.history.state, '', hash);
      else window.location.hash = hash;
    }
    setView(next);
  }

  function openDialog(next: SettingsDialog) {
    if (isManaged && (next.kind === 'ticket' || next.kind === 'edit' || next.kind === 'remove')) return;
    setSelectedPeer(null);
    setDialog(next);
  }

  function openMembership(intent: MembershipIntent = null) {
    setSelectedPeer(null);
    setMembershipIntent(intent);
    setSettingsTab(membership ? 'peers' : 'overlay');
    navigate('settings');
  }

  function openRouting(peer: string) {
    setSelectedPeer(null);
    setRoutingPeer(peer);
    setSettingsTab('routing');
    navigate('settings');
  }

  function openDriver(driver: string) {
    setOpenDrivers((previous) => (previous.includes(driver) ? previous : [...previous, driver]));
    navigate('components');
  }

  function openEvents() {
    setLinksMode('events');
    setView('links');
    window.location.hash = '#events';
  }

  function openMeta(name: string) {
    setMetaTarget(name);
  }

  async function copyLocalIp() {
    const ip = status?.overlay_ip ?? config?.overlay.ip;
    if (!ip) return;
    try {
      await copyText(ip);
      toaster.success(`已复制本机 IP ${ip}`);
    } catch (error) {
      toaster.error('复制失败', { description: errorMessage(error) });
    }
  }

  async function ping(peer: string, count = 3, showDrawer = true) {
    if (showDrawer) setSelectedPeer(peer);
    if (pendingPings.current.has(peer)) return;
    const request = new AbortController();
    pendingPings.current.set(peer, request);
    setPings((previous) => ({ ...previous, [peer]: { pending: true } }));
    try {
      const result = await post<PingResult>('/api/ping', { peer, count }, { signal: request.signal });
      if (request.signal.aborted) return;
      if (result.peer !== peer) throw new Error('测试结果与所选设备不匹配');
      setPings((previous) => ({ ...previous, [peer]: { result } }));
    } catch (error) {
      if (request.signal.aborted) return;
      const message = errorMessage(error);
      setPings((previous) => ({ ...previous, [peer]: { error: message } }));
      toaster.error(`${peer} 测速失败`, { description: message });
    } finally {
      if (pendingPings.current.get(peer) === request) pendingPings.current.delete(peer);
    }
  }

  const livePeers = Object.keys(status?.peers ?? {});
  const peerNames = [...new Set([...livePeers, ...(config?.peers.map((peer) => peer.name) ?? [])])];
  const nodeName = status?.node ?? config?.node ?? 'Braid';
  const localIp = status?.overlay_ip ?? config?.overlay.ip ?? '';
  const localMeta = latestMeta(status, config);
  const localNote = localMeta.note ?? '';
  const localTags = localMeta.tags;
  const liveLabel = statusError
    ? `连接中断 · ${statusError}`
    : sampledAt
      ? `本机服务已响应 · 同步于 ${new Date(sampledAt).toLocaleTimeString('zh-CN', { hour12: false })}`
      : '正在连接本机服务';

  const activeMeta = metaTarget ? (() => {
    const isSelf = metaTarget === nodeName;
    if (isSelf) {
      return { name: nodeName, isSelf: true, note: localNote ?? '', tags: localTags };
    }
    const live = status?.peers[metaTarget];
    const saved = config?.peers.find((p) => p.name === metaTarget);
    const meta = latestMeta(live, saved);
    return {
      name: metaTarget,
      isSelf: false,
      note: meta.note ?? '',
      tags: meta.tags,
    };
  })() : null;

  return (
    <ExitCheckContext value={exitCheck}>
      <Tabs
        aria-label="Braid 视图"
        className="app-shell"
        orientation="horizontal"
        value={isNetwork(view) ? 'network' : view}
        onValueChange={(value, details) => { if (value && isView(value)) navigate(value, details.source === 'agent'); }}
      >
        <header className="topbar">
          <div className="topbar-inner">
            <div className="brand-cluster">
              <button type="button" className="wordmark" aria-label="Braid 设备首页" onClick={() => navigate('home')}>
                <svg width="36" height="36" viewBox="0 0 40 40" fill="none" strokeLinecap="round" strokeWidth="6" aria-hidden="true">
                  <path d="M5 10 V22 C5 35 17 36 23 24 L31 8" stroke="#305fea"/>
                  <path d="M35 30 V18 C35 5 23 4 17 16 L9 32" stroke="#17b8bd"/>
                  <path d="M11 32 C16 34 21 29 23 24 L27 16" stroke="#305fea"/>
                </svg>
                Braid
              </button>

            </div>

            <nav aria-label="主导航" className="top-nav">
              <TabsList aria-label="Braid 视图" className="main-tabs">
                {(Object.keys(VIEWS) as View[]).map((value) => (
                  <TabsTab key={value} value={value} aria-label={VIEWS[value]}
                    aria-description={value === 'settings' && upgradeCount > 0 ? `${upgradeCount} 个组件可更新` : undefined}>
                    <Icon name={viewIcons[value]} />
                    {VIEWS[value]}{value === 'settings' && <UpgradeBadge count={upgradeCount} />}
                  </TabsTab>
                ))}
              </TabsList>
            </nav>

            <div className="top-actions">
              <Button type="button" className="icon-button activity-button" aria-label="查看网络活动" title="网络活动" onClick={openEvents}>
                <Icon name="events" />
              </Button>
              <CommandPalette
                localName={nodeName}
                peers={peerNames}
                livePeers={livePeers}
                managed={isManaged}
                onView={navigate}
                onEvents={openEvents}
                onPeer={setSelectedPeer}
                onMeta={openMeta}
                onPing={(peer) => void ping(peer)}
                onInvite={() => (isManaged ? openMembership() : openDialog({ kind: 'ticket' }))}
                onTheme={changeScheme}
              />
              <Button
                className="icon-button theme-button"
                aria-label="切换外观模式"
                title={`外观：${SCHEMES.find((item) => item.value === scheme)?.label}`}
                onClick={() => {
                  const index = SCHEMES.findIndex((item) => item.value === scheme);
                  changeScheme(SCHEMES[(index + 1) % SCHEMES.length].value);
                }}
              >
                <Icon name={themeIcons[scheme]} />
              </Button>
              {view !== 'home' && (isManaged ? (
                <Button
                  data-variant="solid"
                  className="top-add-btn"
                  aria-label="成员管理"
                  onClick={() => openMembership()}
                >
                  <Icon name="shield" />
                  <span>成员管理</span>
                </Button>
              ) : (
                <Button
                  data-variant="solid"
                  className="top-add-btn"
                  aria-label="添加设备"
                  onClick={() => openDialog({ kind: 'ticket' })}
                >
                  <Icon name="plus" />
                  <span>添加设备</span>
                </Button>
              ))}
            </div>
          </div>
        </header>

        <main className="canvas" data-home={view === 'home'}>
          {view !== 'home' && (
            <div className="shell-identity" role="group" aria-label="本机">
              <Tooltip type="description">
                <TooltipTrigger className="live-indicator" aria-label={liveLabel}>
                  <span className={`dot ${statusError ? 'bad' : sampledAt ? 'ok' : ''}`} />
                </TooltipTrigger>
                <TooltipContent>{liveLabel}</TooltipContent>
              </Tooltip>
              <span className="brand-title" title={nodeName}>{nodeName}</span>
              {localIp && (
                <button
                  type="button"
                  className="node-ip mono"
                  aria-label={`复制本机 IP ${localIp}`}
                  title="点击复制本机 IP"
                  onClick={() => void copyLocalIp()}
                >
                  {localIp}
                </button>
              )}
              <button
                type="button"
                className="local-note-chip"
                aria-label="编辑本机备注与标签"
                title={localNote ? `${localNote}（点击编辑本机备注与标签）` : '点击添加本机备注与标签'}
                onClick={() => openMeta(nodeName)}
              >
                {localNote || '+ 本机备注'}
              </button>
            </div>
          )}
          {status?.embedded && status.exit_node && !status.exit_node.tun_name && !statusError && (
            <div className="panel-mode" role="status">
              <Icon name="monitor" />
              <div><strong>管理模式</strong>
                <span>可以配对设备。当前没有虚拟网卡，其他应用无法通过 Braid 地址连接。</span>
              </div>
              <details><summary>如何启用</summary>
                <p>在终端按 Ctrl+C 停止，再使用启动程序选 1。Linux 需要 TUN 和网络管理权限，Windows 需要管理员权限和程序目录下的 x64 wintun.dll。</p>
              </details>
            </div>
          )}
          <Banners
            config={config}
            components={components}
            sampledAt={sampledAt}
            statusError={statusError}
            configError={configError}
            componentError={componentError}
            onRestart={() => openDialog({ kind: 'restart' })}
            onCredentials={(driver) => {
              if (driver) openDriver(driver);
              else navigate('components');
            }}
          />

          <TabsPanel value="home" className="view-panel">
            <Home onChannels={() => navigate('components')} onRefresh={() => void refresh()}
              configStale={!!configError}
              membership={membership}
              onMembership={openMembership}
              onImport={() => openDialog({kind:'ticket',initial:'join'})}
              onRouting={openRouting} pings={pings} histories={histories}
              onTest={peer => void ping(peer, 3, false)} status={status} config={config} stale={Boolean(statusError)}
              onPeer={setSelectedPeer} onMeta={() => openMeta(nodeName)}
              onOverview={() => navigate('network')} onInvite={() => (isManaged ? openMembership() : openDialog({kind:'ticket'}))}
              onCopy={async ip => {
                try { await copyText(ip); toaster.success('已复制 ' + ip); }
                catch (error) { toaster.error('复制失败', {description: errorMessage(error)}); }
              }} />
          </TabsPanel>
          <TabsPanel value="network" keepMounted className="view-panel">
            <Tabs className="network-section" aria-label="网络功能"
              value={isNetwork(view) ? view : 'network'}
              onValueChange={(value, details) => {
                if (value && isNetwork(value)) navigate(value, details.source === 'agent');
              }}>
              <TabsList aria-label="网络功能" className="network-pages">
                {Object.entries(NETWORK).map(([id, title]) => (
                  <TabsTab key={id} value={id}>{title}</TabsTab>
                ))}
              </TabsList>
              <TabsPanel value="network" keepMounted className="view-panel">
                <NodesView
                  status={status}
                  onEditExitNode={editExitNode}
                  exitNodeBusy={exitNodeBusy}
                  config={config}
                  components={components}
                  histories={histories}
                  active={view === 'network'}
                  managed={isManaged}
                  onInvite={() => (isManaged ? openMembership() : openDialog({ kind: 'ticket' }))}
                  onPeer={setSelectedPeer}
                  onEditPeer={(peer) => openDialog({ kind: 'edit', peer })}
                  onRemovePeer={(peer) => openDialog({ kind: 'remove', peer })}
                  onRouting={openRouting}
                  onEditMeta={openMeta}
                  onDriver={openDriver}
                  onEvents={openEvents}
                  ping={ping}
                  pings={pings}
                  toaster={toaster}
                />
              </TabsPanel>

              <TabsPanel value="links" keepMounted className="view-panel">
                <LinksView
                  status={status}
                  config={config}
                  mode={linksMode}
                  onModeChange={mode => {
                    setLinksMode(mode);
                    window.history.replaceState(window.history.state, '', mode === 'events' ? '#events' : '#links');
                  }}
                  active={view === 'links'}
                  onPeer={setSelectedPeer}
                  ping={ping}
                  pings={pings}
                />
              </TabsPanel>

              <TabsPanel value="components" keepMounted className="view-panel">
                {config ? <ChannelSettings config={config} status={status} components={components}
                  updates={updates} refresh={refresh} toaster={toaster}
                  openDrivers={openDrivers} onOpenDriversChange={setOpenDrivers} />
                  : <div className="surface empty" role="status">
                      {configError ? '无法读取通道配置' : '正在读取通道配置…'}
                      {configError && <Button onClick={() => void refresh()}>重新读取配置</Button>}
                    </div>}
              </TabsPanel>
            </Tabs>
          </TabsPanel>

          <TabsPanel value="settings" keepMounted className="view-panel">
            {config ? (
              <Settings
                components={components}
                active={view === "settings"}
                config={config}
                status={status}
                onEditExitNode={editExitNode}
                exitNodeBusy={exitNodeBusy}
                refresh={refresh}
                updates={updates}
                updatesError={updatesError}
                upgradeCount={upgradeCount}
                onUpdatesChange={onUpdatesChange}
                membership={membership}
                membershipError={membershipError}
                onMembershipChange={onMembershipChange}
                membershipIntent={membershipIntent}
                onClearMembershipIntent={() => setMembershipIntent(null)}
                toaster={toaster}
                tab={settingsTab}
                onTabChange={(tab) => { setSettingsTab(tab); setRoutingPeer(null); }}
                scheme={scheme}
                onSchemeChange={changeScheme}
                onInvite={() => openDialog({ kind: 'ticket' })}
                onEditPeer={(peer) => openDialog({ kind: 'edit', peer })}
                onRemovePeer={(peer) => openDialog({ kind: 'remove', peer })}
                onEditMeta={openMeta}
                onRestart={() => openDialog({ kind: 'restart' })}
                routingPeer={routingPeer}
              />
            ) : (
              <div className="surface empty">
                <p>{configError ? `无法读取配置：${configError}` : '正在读取本机配置…'}</p>
                {configError && <Button onClick={() => void refresh()}>重新读取配置</Button>}
              </div>
            )}
          </TabsPanel>
        </main>
      </Tabs>

      <PeerDrawer
        peer={selectedPeer}
        status={status}
        config={config}
        managed={isManaged}
        onClose={() => setSelectedPeer(null)}
        onEdit={(peer) => openDialog({ kind: 'edit', peer })}
        onEditMeta={(peer) => { setSelectedPeer(null); openMeta(peer); }}
        onRemove={(peer) => openDialog({ kind: 'remove', peer })}
        onRouting={openRouting}
        ping={ping}
        pings={pings}
      />
      <NodeMetaDialog
        target={activeMeta}
        onClose={() => setMetaTarget(null)}
        refresh={refresh}
        toaster={toaster}
      />
      <SettingsDialogs
        config={config}
        configStale={Boolean(configError)}
        refresh={refresh}
        toaster={toaster}
        dialog={isManaged && dialog && dialog.kind !== 'restart' ? null : dialog}
        onClose={() => setDialog(null)}
      />
      <AgentConfirmation />
      <ToastRegion aria-label="操作通知" toaster={toaster}>
        {(notification) => (
          <Toast>
            <span className={`dot toast-dot ${notification.type === 'success' ? 'ok' : notification.type === 'error' ? 'bad' : 'accent'}`} aria-hidden="true" />
            <div><ToastTitle /><ToastDescription /></div>
            <ToastClose aria-label={`关闭通知：${notification.title}（${notification.id}）`} />
          </Toast>
        )}
      </ToastRegion>
    </ExitCheckContext>
  );
}

function Banners({ config, components, sampledAt, statusError, configError, componentError, onRestart, onCredentials }: {
  config: Config | null;
  components: Component[];
  sampledAt: number | null;
  statusError: string | null;
  configError: string | null;
  componentError: string | null;
  onRestart: () => void;
  onCredentials: (driver?: string) => void;
}) {
  const [dismissed, setDismissed] = useState<Set<string>>(() => new Set());
  const expirations = new Map<string, { driver: string; date: number; days: number }>();

  function collect(driver: string, expiry?: string | null) {
    if (!expiry) return;
    const date = Date.parse(expiry);
    const days = Math.ceil((date - Date.now()) / 86_400_000);
    const key = `${driver}:${date}`;
    if (Number.isFinite(date) && days <= 21 && !dismissed.has(key)) expirations.set(key, { driver, date, days });
  }

  for (const component of components) collect(component.driver, component.sidecar?.key_expiry);
  for (const driver of config?.drivers ?? []) {
    for (const credential of driver.credentials) collect(driver.driver, credential.expiry);
  }

  const error = statusError || configError || componentError;
  const errorSource = statusError ? '节点状态' : configError ? '本机配置' : '通道状态';
  if (!config?.restart_required && !expirations.size && !error) return null;

  return (
    <div className="banners">
      {config?.restart_required && (
        <div className="notice warn" role="status">
          <Icon name="warning" />
          <div className="notice-copy"><strong>配置已保存</strong><span>重启本机服务后生效。</span></div>
          {config.managed ? (
            <Button onClick={onRestart}>立即重启</Button>
          ) : (
            <span className="restart-hint">请在原终端停止服务，再打开启动程序或重新运行 <code>braid up</code></span>
          )}
        </div>
      )}
      {error && (
        <div className="notice bad" role="status">
          <Icon name="warning" />
          <div className="notice-copy"><strong>无法读取{errorSource}</strong><span>{sampledAt ? '保留最近一次数据。' : '正在重试连接。'} {error}</span></div>
        </div>
      )}
      {[...expirations].sort((a, b) => a[1].date - b[1].date).map(([key, { driver, date, days }]) => {
        const label = driverLabel(driver);
        const when = new Date(date).toLocaleDateString('zh-CN');
        return (
          <div key={key} className={`notice ${days <= 0 ? 'bad' : 'warn'}`}>
            <Icon name="warning" />
            <div className="notice-copy">
              <strong>{label} 密钥{days <= 0 ? '已过期' : `将在 ${days} 天后过期`}</strong>
              <span>{when} 到期，请及时更新。</span>
            </div>
            <Button aria-label={`更新 ${label} 密钥（${when} 到期）`} onClick={() => onCredentials(driver)}>更新密钥</Button>
            <Button className="icon-button" aria-label={`忽略 ${label} 密钥过期提醒（${when}）`}
              onClick={() => setDismissed((previous) => new Set(previous).add(key))}><Icon name="close" /></Button>
          </div>
        );
      })}
    </div>
  );
}

interface CommandChoice {
  value: string;
  label: string;
  icon: IconName;
  run: () => void;
}

function CommandPalette({ localName, peers, livePeers, managed = false, onView, onEvents, onPeer, onMeta, onPing, onInvite, onTheme }: {
  localName: string;
  peers: string[];
  livePeers: string[];
  managed?: boolean;
  onView: (view: Page) => void;
  onEvents: () => void;
  onPeer: (peer: string) => void;
  onMeta: (name: string) => void;
  onPing: (peer: string) => void;
  onInvite: () => void;
  onTheme: (theme: Scheme) => void;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const inputId = useId();
  const nextAction = useRef<(() => void) | null>(null);
  const modKey = /Mac|iPhone|iPad/.test(navigator.platform) ? '⌘' : 'Ctrl+';
  const groups: { label: string; choices: CommandChoice[] }[] = [
    {
      label: '视图',
      choices: [
        ...(Object.keys(VIEWS) as View[]).map((view) => ({
          value: view, label: `打开${VIEWS[view]}`, icon: viewIcons[view], run: () => onView(view),
        })),
        { value: 'overview', label: '打开网络概览', icon: 'nodes', run: () => onView('network') },
        { value: 'components', label: '打开通道', icon: 'links', run: () => onView('components') },
        { value: 'links', label: '打开链路与连接质量', icon: 'links', run: () => onView('links') },
        { value: 'events', label: '打开切换日志', icon: 'events', run: onEvents },
      ],
    },
    {
      label: '节点',
      choices: [
        { value: `meta:${localName}`, label: `编辑本机 ${localName} 备注与标签`, icon: 'settings', run: () => onMeta(localName) },
        ...peers.flatMap<CommandChoice>((peer) => [
          { value: `peer:${peer}`, label: `查看 ${peer} 详情`, icon: 'peer', run: () => onPeer(peer) },
          { value: `meta:${peer}`, label: `编辑 ${peer} 备注与标签`, icon: 'settings', run: () => onMeta(peer) },
          ...(livePeers.includes(peer) ? [{ value: `ping:${peer}`, label: `测 ${peer} 全部链路`, icon: 'pulse' as const, run: () => onPing(peer) }] : []),
        ]),
      ],
    },
    {
      label: '操作',
      choices: [
        { value: 'ticket', label: managed ? '成员管理' : '添加节点 / 邀请码', icon: managed ? 'shield' : 'ticket', run: onInvite },
        ...SCHEMES.map(({ value, label }) => ({
          value: `theme:${value}`, label: `外观 · ${label}`, icon: themeIcons[value], run: () => onTheme(value),
        })),
      ],
    },
  ];

  return (
    <Dialog open={open} onOpenChange={(next) => { setOpen(next); if (next) setQuery(''); }} onOpenChangeComplete={(next) => {
      if (!next) {
        const action = nextAction.current;
        nextAction.current = null;
        action?.();
      }
    }}>
      <DialogTrigger shortcut="mod+k" aria-label="打开命令面板" className="command-trigger">
        <Icon name="search" /> <kbd>{modKey}K</kbd>
      </DialogTrigger>
      <DialogBackdrop />
      <DialogContent className="command-dialog" initialFocus={() => document.getElementById(inputId)}>
        <div className="command-heading">
          <DialogTitle>命令面板</DialogTitle>
          <DialogClose className="icon-button" aria-label="关闭命令面板"><Icon name="close" /></DialogClose>
        </div>
        <Command aria-label="控制台命令" query={query} onQueryChange={setQuery} autoHighlight filter="contains" onAction={(value) => {
          nextAction.current = groups.flatMap(({ choices }) => choices).find((item) => item.value === value)?.run ?? null;
          setOpen(false);
        }}>
          <CommandInput id={inputId} aria-label="搜索命令" placeholder="搜索视图、节点或操作…" />
          <CommandEmpty>没有匹配项</CommandEmpty>
          <CommandList aria-label="可用命令">
            {groups.filter(({ choices }) => choices.length > 0).map(({ label, choices }) => (
              <CommandGroup key={label}>
                <CommandGroupLabel>{label}</CommandGroupLabel>
                {choices.map((item) => (
                  <CommandItem key={item.value} value={item.value} aria-label={item.label} label={item.label} keywords={[item.value]}>
                    <CommandItemIcon><Icon name={item.icon} /></CommandItemIcon>{item.label}
                  </CommandItem>
                ))}
              </CommandGroup>
            ))}
          </CommandList>
        </Command>
      </DialogContent>
    </Dialog>
  );
}
