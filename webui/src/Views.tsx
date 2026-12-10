import { useEffect, useState, type ReactNode } from 'react';
import { Button } from '@ui-sdk/react/button';
import {
  Drawer, DrawerBackdrop, DrawerClose, DrawerContent, DrawerDescription, DrawerTitle,
} from '@ui-sdk/react/drawer';
import { Input } from '@ui-sdk/react/input';
import { Select, SelectContent, SelectTrigger, SelectValue } from '@ui-sdk/react/select';
import {
  SegmentedControl, SegmentedControlIndicator, SegmentedControlItem,
} from '@ui-sdk/react/segmented-control';
import {
  Timeline, TimelineConnector, TimelineDescription, TimelineItem, TimelineMarker, TimelineTime,
  TimelineTitle,
} from '@ui-sdk/react/timeline';
import type { Toaster } from '@ui-sdk/react/toast';
import {
  addressOf, api, copyText, driverLabel, driverOf, DRIVERS, errorMessage, fmtMs, fmtPct,
  LABELS, latestMeta, localProxyAddress, REASONS, STATES,
  type Component, type Config, type DriverName, type ExitNodeEdit, type ExitNodeStatus, type Histories, type Link, type Peer, type PingResult,
  type Pings, type PingState, type RouterEvent, type Status,
} from './api';
import { Icon } from './Icons';
import { POLL_INTERVAL } from './telemetry';
import { Topology, type TopologyNode } from './Topology';

export type LinksSubView = 'matrix' | 'events';

type PingProps = {
  ping: (peer: string, count?: number) => Promise<void>;
  pings: Pings;
};

type Choice = { value: string; label: string };
type Tone = 'ok' | 'warn' | 'bad' | 'accent' | 'backup' | 'neutral';

const ALL_NODES = ':all';
const PATCHBAY_BASE: readonly DriverName[] = ['direct', 'easytier', 'tailscale', 'netbird', 'zerotier'];
const PING_COUNTS = Array.from({ length: 20 }, (_, i) => ({
  value: String(i + 1),
  label: `${i + 1} 次`,
}));
const EVENT_LIMITS = [20, 50, 100, 200].map((count) => ({
  value: String(count),
  label: `最近 ${count} 条`,
}));

function CompactSelect({ label, options, value, onChange }: {
  label: string;
  options: Choice[];
  value: string;
  onChange: (value: string) => void;
}) {
  return (
    <Select aria-label={label} items={options} value={value} onValueChange={(next) => next != null && onChange(next)}>
      <SelectTrigger aria-label={label}><SelectValue /></SelectTrigger>
      <SelectContent />
    </Select>
  );
}

function nodeOptions(names: string[]): Choice[] {
  return [
    { value: ALL_NODES, label: '全部节点' },
    ...[...new Set(names)].sort().map((name) => ({ value: name, label: name })),
  ];
}

function StatusPill({ tone, label }: { tone: Tone; label: string }) {
  return <span className={`state-pill ${tone}`}><span className="dot" aria-hidden="true" />{label}</span>;
}

function linkTone(state: string): Tone {
  if (state === 'up') return 'ok';
  if (state === 'down') return 'bad';
  if (state === 'idle') return 'neutral';
  return 'warn';
}

function LinkRole({ link }: { link: Link }) {
  if (link.primary) return <span className="tag accent">主线</span>;
  if (link.backup) return <span className="tag backup">备线</span>;
  return <span className="muted">—</span>;
}

function ChannelBadges({ link }: { link: Link }) {
  return <>
    {link.relay && <span className="tag warn">中继</span>}
    {link.tcp && <span className="tag neutral">TCP</span>}
  </>;
}

function TruncatedAddress({ address }: { address: string }) {
  return <code className="ops-address-trunc" title={address}>{address}</code>;
}

function rttOrder(left: Link, right: Link) {
  return (left.rtt_ms ?? Infinity) - (right.rtt_ms ?? Infinity) || left.id.localeCompare(right.id);
}

function average(values: readonly (number | null | undefined)[]) {
  const finite = values.filter((value): value is number => value != null && Number.isFinite(value));
  return finite.length ? finite.reduce((sum, value) => sum + value, 0) / finite.length : null;
}

function pingLinkIds(result: PingResult) {
  return [...new Set(result.rounds.flatMap((round) => Object.keys(round.links)))].sort();
}

const disconnectExitConfirm = '确定断开出口节点，恢复本机直连出网？';

function ExitButton({ label, ariaLabel, confirm, disabled, title, active, apply }: {
  label: string;
  ariaLabel?: string;
  confirm: string;
  disabled: boolean;
  title?: string;
  active?: boolean;
  apply: () => Promise<void>;
}) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');

  async function submit() {
    setPending(true);
    setError('');
    try {
      await apply();
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setPending(false);
    }
  }

  return <>
    <Button
      data-variant="ghost" className={active ? 'exit-active' : undefined}
      aria-label={ariaLabel ?? label} aria-busy={pending} data-agent-confirm={confirm}
      disabled={disabled || pending} title={title} onClick={() => void submit()}
    >
      {pending ? '正在应用…' : label}
    </Button>
    {error && <span className="exit-action-error" role="alert">{error}</span>}
  </>;
}

function ExitStatusStrip({ exit, ip, busy, onEdit }: {
  exit: ExitNodeStatus;
  ip?: string;
  busy: boolean;
  onEdit: (edit: ExitNodeEdit) => Promise<void>;
}) {
  const remote = exit.use_node;
  const tun = exit.mode === 'tun';
  const proxyAddress = localProxyAddress(exit);
  const warnings = [exit.os_route_error, exit.proxy_error].filter(Boolean);
  const running = remote ? (tun ? exit.os_route_active : exit.proxy_active) : exit.advertise;

  return (
    <section className="exit-strip surface" aria-label="当前出口">
      <div className="exit-summary">
        <i className={`dot ${warnings.length || !running ? 'warn' : 'ok'}`} aria-hidden="true" />
        {remote ? <>
          <span>出口节点：<strong className="mono">{remote}</strong>{ip && <> <code>({ip})</code></>}</span>
          <span className="exit-mode mono">
            {tun ? 'L3 全局' : `代理 ${proxyAddress ?? '· 未监听'}`}
          </span>
        </> : <span>本机已开放为出口节点 · 代理端口 <code>{exit.exit_proxy_port}</code></span>}
      </div>
      {warnings.map((warning, index) => (
        <span className="exit-warning" role="alert" key={index}><Icon name="warning" />{warning}</span>
      ))}
      <div className="exit-strip-actions">
        {remote ? <>
          <ExitButton
            label={tun ? '切到代理' : '切到 L3'}
            confirm={tun ? '将出口模式切换为仅本地代理？' : '将出口模式切换为 L3 全局？'}
            disabled={busy} apply={() => onEdit({ mode: tun ? 'proxy' : 'tun' })}
          />
          <ExitButton label="断开出口" confirm={disconnectExitConfirm} disabled={busy} apply={() => onEdit({ clear_use_node: true })} />
        </> : (
          <ExitButton label="关闭出口" confirm="确定关闭本机出口节点？" disabled={busy} apply={() => onEdit({ advertise: false })} />
        )}
      </div>
    </section>
  );
}

function NodeInstrument({
  name,
  peer,
  note,
  tags,
  focused,
  expanded,
  ping,
  pingState,
  onFocus,
  onToggleExpand,
  onCopyIp,
  onEditMeta,
  onTagClick,
  onOpenDrawer,
  onEditPeer,
  onRouting,
  onRemovePeer,
  exitAction,
}: {
  name: string;
  peer: Peer;
  note?: string | null;
  tags: string[];
  focused: boolean;
  expanded: boolean;
  ping: PingProps['ping'];
  pingState?: PingState;
  onFocus: () => void;
  onToggleExpand: () => void;
  onCopyIp: (ip: string) => void;
  onEditMeta: () => void;
  onTagClick: (tag: string) => void;
  onOpenDrawer: () => void;
  onEditPeer: () => void;
  onRouting: () => void;
  onRemovePeer: () => void;
  exitAction: ReactNode;
}) {
  const sortedLinks = [...peer.links].sort(
    (left, right) => Number(Boolean(right.primary)) - Number(Boolean(left.primary))
      || Number(Boolean(right.backup)) - Number(Boolean(left.backup))
      || rttOrder(left, right),
  );
  const up = sortedLinks.filter((l) => l.state === 'up');
  const best = up.find((l) => l.rtt_ms != null);
  const primary = up.find((l) => l.primary) ?? best;
  const pending = peer.links.some((l) => l.state === 'handshaking' || l.state === 'suspect');
  const tone: Tone = up.length ? 'ok' : pending ? 'warn' : 'neutral';
  const fusedAvg = pingState?.result ? average(pingState.result.rounds.map((r) => r.fused_ms)) : null;

  const hasVnt = peer.links.some((l) => driverOf(l.id) === 'vnt');
  const meterDrivers: readonly DriverName[] = hasVnt ? [...PATCHBAY_BASE, 'vnt'] : PATCHBAY_BASE;
  const maxMeterRtt = Math.max(10, ...up.map((l) => l.rtt_ms ?? 0));

  return (
    <section
      className={`node-inst surface ${focused ? 'focused' : ''}`}
      aria-label={`节点 ${name}`}
    >
      <div className="node-inst-main">
        {/* Left: Identity + Editable Note + Tags + Giant RTT Readout */}
        <div className="node-inst-id">
          <div className="node-inst-head">
            <span className={`dot ${tone}`} aria-hidden="true" />
            <button type="button" className="node-inst-name mono" onClick={onFocus} aria-label={`聚焦节点 ${name}`}>
              {name}
            </button>
            {peer.can_exit && <span className="node-exit-badge mono" title="可用作出口节点">EXIT</span>}
            <button
              type="button"
              className="node-inst-ip mono"
              onClick={() => onCopyIp(peer.ip)}
              aria-label={`复制 ${name} IP ${peer.ip}`}
              title="点击复制 IP"
            >
              {peer.ip}
            </button>
          </div>

          <button
            type="button"
            className={`node-inst-note ${note ? 'has-note' : ''}`}
            onClick={onEditMeta}
            aria-label={`编辑 ${name} 备注与标签`}
            title={note ? `${note}（点击编辑备注与标签）` : '点击添加机器备注'}
          >
            {note || '+ 添加机器备注…'}
          </button>

          <div className="node-inst-tags">
            {tags.map((tag) => (
              <button
                key={tag}
                type="button"
                className="node-tag-chip mono"
                onClick={() => onTagClick(tag)}
              >
                #{tag}
              </button>
            ))}
            <button
              type="button"
              className="node-tag-edit mono"
              aria-label={`编辑 ${name} 标签`}
              onClick={onEditMeta}
            >
              编辑标签
            </button>
          </div>

          <div className="node-inst-readout">
            {primary && primary.rtt_ms != null ? (
              <>
                <span className="node-inst-rtt mono">{primary.rtt_ms.toFixed(1)}</span>
                <span className="node-inst-unit mono muted">
                  ms · {driverLabel(primary.id)}
                  {primary.jitter_ms != null ? ` · ±${primary.jitter_ms.toFixed(1)}` : ''}
                </span>
              </>
            ) : (
              <span className="node-inst-offline mono muted">{pending ? '连接中…' : '离线'}</span>
            )}
          </div>
        </div>

        {/* Center: 5-Channel Patchbay Meters */}
        <div className={`patchbay-grid ${meterDrivers.length > 5 ? 'six' : ''}`}>
          {meterDrivers.map((driver) => {
            const bestLink = up.find((l) => driverOf(l.id) === driver);
            const isPrimary = Boolean(bestLink?.primary);
            const isBackup = Boolean(bestLink?.backup && !isPrimary);
            const pct = bestLink?.rtt_ms != null ? Math.max(12, Math.min(100, (bestLink.rtt_ms / maxMeterRtt) * 100)) : 0;
            const cls = isPrimary ? 'primary' : isBackup ? 'backup' : bestLink ? 'up' : 'idle';
            return (
              <div key={driver} className={`meter-cell ${cls}`}>
                <div className="meter-top">
                  <span className="meter-driver">{LABELS[driver]}</span>
                  {isPrimary && <span className="meter-role mono">主</span>}
                  {isBackup && <span className="meter-role mono">备</span>}
                </div>
                <div className="meter-val mono">
                  {bestLink?.rtt_ms != null ? `${bestLink.rtt_ms.toFixed(1)}ms` : '—'}
                </div>
                <div className="meter-track">
                  {bestLink && <div className="meter-fill" style={{ width: `${pct.toFixed(0)}%` }} />}
                </div>
              </div>
            );
          })}
        </div>

        {/* Right: Instrument Actions */}
        <div className="node-inst-actions">
          <Button
            aria-label={`测速 ${name}`}
            data-variant="ghost"
            className="mono"
            disabled={pingState?.pending}
            onClick={() => void ping(name, 3)}
          >
            {pingState?.pending ? 'PING…' : '测速'}
          </Button>
          <Button
            aria-label={expanded ? `收起 ${name} 明细` : `展开 ${name} 明细`}
            data-variant={expanded ? 'solid' : 'ghost'}
            className="mono"
            onClick={onToggleExpand}
          >
            {expanded ? '收起' : `明细 (${peer.links.length})`}
          </Button>
          {exitAction}
        </div>
      </div>

      {/* Inline Expandable 2-Column Endpoint Matrix */}
      {expanded && (
        <div className="node-inst-detail">
          <div className="node-inst-detail-bar mono">
            <span className="muted">
              全部链路 · {up.length}/{peer.links.length} 可用
              {best && ` · 丢包 ${fmtPct(best.loss_rate)}`}
              {!pingState?.pending && fusedAvg != null && <strong className="ping-inline-ok"> · 实测 {fmtMs(fusedAvg)}</strong>}
              {pingState?.error && <span className="ops-error"> · {pingState.error}</span>}
            </span>
            <div className="node-inst-detail-links-act">
              <button type="button" className="text-link" onClick={onOpenDrawer}>详情 / 测速</button>
              <button type="button" className="text-link" onClick={onEditPeer}>编辑地址</button>
              <button type="button" className="text-link" onClick={onRouting}>路由</button>
              <button type="button" className="text-link ops-remove" onClick={onRemovePeer}>移除</button>
            </div>
          </div>

          {sortedLinks.length > 0 ? (
            <div className="endpoint-matrix">
              {sortedLinks.map((link) => {
                const roleClass = link.primary ? 'primary' : link.backup ? 'backup' : link.state === 'up' ? 'up' : 'down';
                return (
                  <div key={link.id} className={`endpoint-row ${roleClass}`}>
                    <div className="endpoint-left">
                      <span className={`ep-dot ${roleClass}`} aria-hidden="true" />
                      <span className="ep-driver mono">{driverLabel(link.id)}</span>
                      <TruncatedAddress address={addressOf(link.id)} />
                      <ChannelBadges link={link} />
                    </div>
                    <span className={`ep-rtt mono ${roleClass}`}>
                      {link.state === 'up' ? fmtMs(link.rtt_ms) : (STATES[link.state] ?? link.state)}
                    </span>
                  </div>
                );
              })}
            </div>
          ) : (
            <p className="muted">当前没有可用链路</p>
          )}
        </div>
      )}
    </section>
  );
}

export function NodesView({
  status, config, components, active, onInvite, onPeer, onEditPeer, onRemovePeer, onRouting,
  onEditMeta, onDriver, onEvents, onEditExitNode, exitNodeBusy, ping, pings, toaster,
}: PingProps & {
  status: Status | null;
  config: Config | null;
  components: Component[];
  histories: Histories;
  active: boolean;
  onInvite: () => void;
  onPeer: (peer: string) => void;
  onEditPeer: (peer: string) => void;
  onRemovePeer: (peer: string) => void;
  onRouting: (peer: string) => void;
  onEditMeta: (name: string) => void;
  onDriver: (driver: DriverName) => void;
  onEvents: () => void;
  onEditExitNode: (edit: ExitNodeEdit) => Promise<void>;
  exitNodeBusy: boolean;
  toaster: Toaster<ReactNode>;
}) {
  const [recentEvents, setRecentEvents] = useState<RouterEvent[]>([]);
  const [focusedNode, setFocusedNode] = useState<string | null>(null);
  const [expandedNode, setExpandedNode] = useState<string | null>(null);
  const [topoCollapsed, setTopoCollapsed] = useState(false);
  const [tagFilter, setTagFilter] = useState<string>(ALL_NODES);
  const [query, setQuery] = useState('');

  useEffect(() => {
    if (!active) return;
    const controller = new AbortController();
    const load = () => {
      void api<RouterEvent[]>('/api/events?limit=3', { signal: controller.signal })
        .then((list) => { if (!controller.signal.aborted) setRecentEvents(list); })
        .catch(() => {});
    };
    load();
    const timer = window.setInterval(load, POLL_INTERVAL * 3);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [active]);

  const peerEntries = Object.entries(status?.peers ?? {}).sort(([a], [b]) => a.localeCompare(b));
  const savedByName = new Map((config?.peers ?? []).map((p) => [p.name, p]));
  const localName = status?.node ?? config?.node ?? 'Braid';
  const localIp = status?.overlay_ip ?? config?.overlay.ip ?? '';
  const localMeta = latestMeta(status, config);
  const localNote = localMeta.note;
  const localTags = localMeta.tags;

  // Default focus on first node once loaded so topology highlight is crisp
  const effectiveFocused = focusedNode && status?.peers && Object.hasOwn(status.peers, focusedNode)
    ? focusedNode
    : (peerEntries[0]?.[0] ?? null);

  // Collect all tags across remote nodes
  const tagCounts = new Map<string, number>();
  const enriched = peerEntries.map(([name, peer]) => {
    const saved = savedByName.get(name);
    const { note, tags } = latestMeta(peer, saved);
    for (const tag of tags) tagCounts.set(tag, (tagCounts.get(tag) ?? 0) + 1);
    return { name, peer, note, tags };
  });

  const q = query.trim().toLowerCase();
  const matchesFilter = (item: (typeof enriched)[number]) => {
    if (tagFilter !== ALL_NODES && !item.tags.includes(tagFilter)) return false;
    if (!q) return true;
    return item.name.toLowerCase().includes(q)
      || item.peer.ip.includes(q)
      || (item.note ?? '').toLowerCase().includes(q)
      || item.tags.some((t) => t.toLowerCase().includes(q));
  };

  const topologyNodes: TopologyNode[] = enriched.map((item) => ({
    name: item.name,
    ip: item.peer.ip,
    note: item.note,
    tags: item.tags,
    peer: item.peer,
    visible: matchesFilter(item),
  }));

  const visibleNodes = enriched.filter(matchesFilter);
  const allLinks = peerEntries.flatMap(([, p]) => p.links);
  const upLinks = allLinks.filter((l) => l.state === 'up');
  const bestRtt = upLinks.reduce<number | null>((best, l) => (
    l.rtt_ms != null && (best == null || l.rtt_ms < best) ? l.rtt_ms : best
  ), null);

  const compByDriver = new Map(components.map((c) => [c.driver, c]));
  const driverCfgByName = new Map((config?.drivers ?? []).map((d) => [d.driver, d]));
  const jackDrivers = DRIVERS.map((driver) => {
    const live = compByDriver.get(driver);
    const cfg = driverCfgByName.get(driver);
    const running = driver === 'direct' ? Boolean(live) : live?.sidecar?.pid != null;
    const ip = driver === 'direct'
      ? (live?.direct_addr ?? cfg?.listen ?? '[::]:7733')
      : (live?.sidecar?.start?.self_underlay_ip ?? (cfg?.enabled ? '启动中' : 'OFF'));
    return { driver, running, enabled: Boolean(cfg?.enabled || live), ip };
  });

  async function copyPeerIp(ip: string) {
    try {
      await copyText(ip);
      toaster.success(`已复制 ${ip}`);
    } catch (error) {
      toaster.error('复制失败', { description: errorMessage(error) });
    }
  }

  const latestEvent = recentEvents[0];
  const exit = status?.exit_node;

  return (
    <div className="ops-view">
      {/* V2 Braided Mesh Topology × V3 Instrument Grid */}
      {status && (
        <Topology
          exitNode={exit}
          localName={localName}
          localIp={localIp}
          localNote={localNote}
          localTags={localTags}
          nodes={topologyNodes}
          totalUpLinks={upLinks.length}
          totalLinks={allLinks.length}
          bestRtt={bestRtt}
          focusedNode={effectiveFocused}
          collapsed={topoCollapsed}
          onToggleCollapse={() => setTopoCollapsed((prev) => !prev)}
          onFocusNode={(name) => {
            setFocusedNode(name);
            setExpandedNode(name);
          }}
          onEditLocalMeta={() => onEditMeta(localName)}
        />
      )}

      {/* Tag Filter & Search Bar */}
      {peerEntries.length > 0 && (
        <div className="filter-bar surface">
          <div className="tag-filter-row" role="group" aria-label="按标签筛选节点">
            <button
              type="button"
              className={`tag-filter-btn mono ${tagFilter === ALL_NODES ? 'active' : ''}`}
              onClick={() => setTagFilter(ALL_NODES)}
            >
              全部 ({peerEntries.length})
            </button>
            {[...tagCounts.entries()].map(([tag, count]) => (
              <button
                key={tag}
                type="button"
                className={`tag-filter-btn mono ${tagFilter === tag ? 'active' : ''}`}
                onClick={() => setTagFilter((cur) => (cur === tag ? ALL_NODES : tag))}
              >
                #{tag} <span>{count}</span>
              </button>
            ))}
          </div>
          <Input
            type="search"
            aria-label="搜索节点"
            className="node-search-input"
            value={query}
            onValueChange={setQuery}
            placeholder="搜索主机名 / 备注 / 标签 / IP…"
          />
        </div>
      )}

      {exit && (exit.use_node || exit.advertise) && (
        <ExitStatusStrip
          key={exit.use_node ?? localName}
          exit={exit}
          ip={exit.use_node ? status?.peers[exit.use_node]?.ip ?? savedByName.get(exit.use_node)?.ip : undefined}
          busy={exitNodeBusy} onEdit={onEditExitNode}
        />
      )}

      {/* Hardware Instrument Node Modules */}
      {!status ? (
        <div className="surface empty">正在读取节点状态…</div>
      ) : peerEntries.length === 0 ? (
        <div className="surface empty-guide">
          <p className="empty-title">还没有其他节点</p>
          <p className="muted">添加一台机器后，Braid 会自动通过多通道建立加密直连，并同步到全网。</p>
          <Button data-variant="solid" onClick={onInvite}>添加节点</Button>
        </div>
      ) : visibleNodes.length === 0 ? (
        <div className="surface empty">
          <span>没有匹配当前条件的节点</span>
          <button
            type="button"
            className="text-link clear-filter-btn"
            onClick={() => { setTagFilter(ALL_NODES); setQuery(''); }}
          >
            清除筛选
          </button>
        </div>
      ) : (
        <div className="node-inst-list" aria-label="节点列表">
          {visibleNodes.map((item) => (
            <NodeInstrument
              key={item.name}
              name={item.name}
              peer={item.peer}
              note={item.note}
              tags={item.tags}
              focused={effectiveFocused === item.name}
              expanded={expandedNode === item.name}
              exitAction={(item.peer.can_exit || exit?.use_node === item.name) && (
                exit?.use_node === item.name ? (
                  <ExitButton
                    key="disconnect" active label="取消出口" ariaLabel={`取消出口 ${item.name}`} confirm={disconnectExitConfirm}
                    disabled={exitNodeBusy} apply={() => onEditExitNode({ clear_use_node: true })}
                  />
                ) : (
                  <ExitButton
                    key="connect" label="设为出口" ariaLabel={`设为出口 ${item.name}`} confirm={`确定使用 ${item.name} 作为出口节点？`}
                    disabled={exitNodeBusy || Boolean(exit?.advertise)}
                    title={exit?.advertise ? '本机正开放为出口，请先关闭' : undefined}
                    apply={() => onEditExitNode({ use_node: item.name })}
                  />
                )
              )}
              ping={ping}
              pingState={pings[item.name]}
              onFocus={() => setFocusedNode(item.name)}
              onToggleExpand={() => {
                setFocusedNode(item.name);
                setExpandedNode((cur) => (cur === item.name ? null : item.name));
              }}
              onCopyIp={(ip) => void copyPeerIp(ip)}
              onEditMeta={() => onEditMeta(item.name)}
              onTagClick={(tag) => setTagFilter((cur) => (cur === tag ? ALL_NODES : tag))}
              onOpenDrawer={() => onPeer(item.name)}
              onEditPeer={() => onEditPeer(item.name)}
              onRouting={() => onRouting(item.name)}
              onRemovePeer={() => onRemovePeer(item.name)}
            />
          ))}
        </div>
      )}

      {/* Bottom Local Hardware Jacks + Latest Switch Event */}
      <footer className="inst-footer">
        <div className="jack-strip" aria-label="本机通道">
          <span className="jack-label mono muted">本机通道</span>
          {jackDrivers.map((item) => (
            <button
              key={item.driver}
              type="button"
              className={`jack-pill mono ${item.running ? 'running' : 'off'}`}
              onClick={() => onDriver(item.driver)}
              title={`打开 ${LABELS[item.driver]} 设置`}
            >
              <span className={`dot ${item.running ? 'ok' : ''}`} aria-hidden="true" />
              <span className="jack-name">{LABELS[item.driver]}</span>
              <span className="jack-ip muted">{item.ip}</span>
            </button>
          ))}
        </div>

        <div className="footer-event mono muted">
          {latestEvent ? (
            <>
              <span>
                最近切换 {new Date(latestEvent.timestamp).toLocaleTimeString('zh-CN', { hour12: false })} · {latestEvent.peer} → {latestEvent.new_link ? driverLabel(latestEvent.new_link) : '—'}
              </span>
              <button type="button" className="text-link" onClick={onEvents}>切换日志</button>
            </>
          ) : (
            <button type="button" className="text-link" onClick={onEvents}>切换日志</button>
          )}
        </div>
      </footer>
    </div>
  );
}

type SortKey = 'rtt' | 'loss' | 'jitter' | 'cost';
type LinkRow = { peer: string; ip: string; link: Link };

function sortValue(link: Link, key: SortKey): number {
  const value = key === 'rtt' ? link.rtt_ms : key === 'loss' ? link.loss_rate : key === 'jitter' ? link.jitter_ms : link.cost;
  return value ?? Infinity;
}

export function LinksView({ status, config, mode, onModeChange, active, onPeer, ping, pings }: PingProps & {
  status: Status | null;
  config: Config | null;
  mode: LinksSubView;
  onModeChange: (mode: LinksSubView) => void;
  active: boolean;
  onPeer: (peer: string) => void;
}) {
  const [search, setSearch] = useState('');
  const [peerFilter, setPeerFilter] = useState(ALL_NODES);
  const [stateFilter, setStateFilter] = useState('all');
  const [sort, setSort] = useState<{ key: SortKey; dir: 'asc' | 'desc' }>({ key: 'rtt', dir: 'asc' });

  const [eventPeer, setEventPeer] = useState(ALL_NODES);
  const [eventLimit, setEventLimit] = useState('50');
  const [eventsResult, setEventsResult] = useState<{ query: string; list: RouterEvent[]; error: string | null } | null>(null);

  const eventQuery = new URLSearchParams({
    limit: eventLimit,
    ...(eventPeer === ALL_NODES ? {} : { peer: eventPeer }),
  }).toString();

  useEffect(() => {
    if (!active || mode !== 'events') return;
    const controller = new AbortController();
    const load = () => {
      void api<RouterEvent[]>(`/api/events?${eventQuery}`, { signal: controller.signal })
        .then((list) => { if (!controller.signal.aborted) setEventsResult({ query: eventQuery, list, error: null }); })
        .catch((error) => {
          if (controller.signal.aborted) return;
          setEventsResult((prev) => ({
            query: eventQuery,
            list: prev?.query === eventQuery ? prev.list : [],
            error: errorMessage(error),
          }));
        });
    };
    load();
    const timer = window.setInterval(load, POLL_INTERVAL * 2);
    return () => { controller.abort(); window.clearInterval(timer); };
  }, [active, mode, eventQuery]);

  const peers = Object.entries(status?.peers ?? {});
  const allPeerNames = [...peers.map(([n]) => n), ...(config?.peers.map((p) => p.name) ?? [])];
  const term = search.trim().toLowerCase();

  const rows: LinkRow[] = peers
    .filter(([peer]) => peerFilter === ALL_NODES || peer === peerFilter)
    .flatMap(([peer, state]) => state.links.map((link) => ({ peer, ip: state.ip, link })))
    .filter(({ link }) => stateFilter === 'all' || (stateFilter === 'up' ? link.state === 'up' : link.state !== 'up'))
    .filter(({ peer, ip, link }) => !term || `${peer} ${ip} ${link.id} ${driverLabel(link.id)}`.toLowerCase().includes(term))
    .sort((left, right) => {
      const diff = sortValue(left.link, sort.key) - sortValue(right.link, sort.key);
      if (diff !== 0) return sort.dir === 'asc' ? diff : -diff;
      return left.peer.localeCompare(right.peer) || left.link.id.localeCompare(right.link.id);
    });

  const toggleSort = (key: SortKey) => {
    setSort((cur) => ({ key, dir: cur.key === key && cur.dir === 'asc' ? 'desc' : 'asc' }));
  };

  const columns: { key: SortKey; label: string }[] = [
    { key: 'rtt', label: '延迟' },
    { key: 'loss', label: '丢包' },
    { key: 'jitter', label: '抖动' },
    { key: 'cost', label: '评分' },
  ];

  const currentEvents = eventsResult?.query === eventQuery ? eventsResult : null;
  const repeated = new Map<string, number>();

  return (
    <div className="ops-view">
      <div className="diag-toolbar">
        <SegmentedControl
          aria-label="链路视图切换"
          value={mode}
          onValueChange={(next) => { if (next === 'matrix' || next === 'events') onModeChange(next); }}
        >
          <SegmentedControlIndicator />
          <SegmentedControlItem value="matrix">全部链路</SegmentedControlItem>
          <SegmentedControlItem value="events">切换日志</SegmentedControlItem>
        </SegmentedControl>

        {mode === 'matrix' ? (
          <div className="diag-filters">
            <Input
              aria-label="搜索链路"
              className="search-input"
              placeholder="搜索地址、节点或通道"
              type="search"
              value={search}
              onValueChange={setSearch}
            />
            <CompactSelect label="筛选节点" options={nodeOptions(peers.map(([n]) => n))} value={peerFilter} onChange={setPeerFilter} />
            <SegmentedControl
              aria-label="链路状态"
              value={stateFilter}
              onValueChange={(next) => next && setStateFilter(next)}
            >
              <SegmentedControlIndicator />
              <SegmentedControlItem value="all">全部</SegmentedControlItem>
              <SegmentedControlItem value="up">在线</SegmentedControlItem>
              <SegmentedControlItem value="bad">异常</SegmentedControlItem>
            </SegmentedControl>
          </div>
        ) : (
          <div className="diag-filters">
            <CompactSelect label="日志节点" options={nodeOptions(allPeerNames)} value={eventPeer} onChange={setEventPeer} />
            <CompactSelect label="日志数量" options={EVENT_LIMITS} value={eventLimit} onChange={setEventLimit} />
          </div>
        )}
      </div>

      {mode === 'matrix' ? (
        <section className="surface ops-matrix">
          <div className="table-region ops-table-scroll" tabIndex={0} role="region" aria-label="全部链路表">
            <table className="ops-data-table ops-link-table">
              <thead>
                <tr>
                  <th scope="col">节点</th>
                  <th scope="col">通道 / 地址</th>
                  <th scope="col">状态</th>
                  {columns.map(({ key, label }) => (
                    <th scope="col" key={key} className="ops-numeric"
                      aria-sort={sort.key === key ? (sort.dir === 'asc' ? 'ascending' : 'descending') : undefined}>
                      <Button className="ops-sort" data-variant="ghost" onClick={() => toggleSort(key)}>
                        {label} <span aria-hidden="true">{sort.key === key ? (sort.dir === 'asc' ? '↑' : '↓') : '↕'}</span>
                      </Button>
                    </th>
                  ))}
                  <th scope="col">线路</th>
                  <th scope="col">操作</th>
                </tr>
              </thead>
              <tbody>
                {rows.length ? rows.map(({ peer, ip, link }) => (
                  <tr key={`${peer}:${link.id}`}>
                    <td>
                      <Button className="ops-peer-link mono" data-variant="ghost" onClick={() => onPeer(peer)}>{peer}</Button>
                      <small className="mono muted">{ip}</small>
                    </td>
                    <td className="channel-cell">
                      <div className="channel-cell-driver">
                        <span className="mono">{driverLabel(link.id)}</span>
                        <ChannelBadges link={link} />
                      </div>
                      <TruncatedAddress address={addressOf(link.id)} />
                    </td>
                    <td>
                      <StatusPill tone={linkTone(link.state)} label={STATES[link.state] ?? link.state} />
                    </td>
                    <td className="ops-numeric mono">{fmtMs(link.rtt_ms)}</td>
                    <td className="ops-numeric mono">{fmtPct(link.loss_rate)}</td>
                    <td className="ops-numeric mono">{fmtMs(link.jitter_ms)}</td>
                    <td className="ops-numeric mono">{link.cost?.toFixed(1) ?? '—'}</td>
                    <td><LinkRole link={link} /></td>
                    <td>
                      <Button
                        aria-label={`测速 ${peer}（${driverLabel(link.id)} ${addressOf(link.id)}）`}
                        data-variant="ghost"
                        className="mono"
                        disabled={pings[peer]?.pending}
                        onClick={() => void ping(peer, 3)}
                      >
                        Ping
                      </Button>
                    </td>
                  </tr>
                )) : (
                  <tr>
                    <td colSpan={9} className="ops-no-rows">
                      {status ? '没有符合筛选条件的链路' : '正在读取链路状态…'}
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>
        </section>
      ) : (
        <>
          {currentEvents?.error && <p className="ops-event-error" role="status">无法读取切换日志：{currentEvents.error}</p>}
          {currentEvents?.list.length ? (
            <div className="surface ops-event-feed">
              <Timeline aria-label="路由切换日志">
                {currentEvents.list.map((event) => {
                  const key = `${event.timestamp}:${event.peer}:${event.old_link ?? ''}:${event.new_link ?? ''}:${event.reason}`;
                  const occurrence = repeated.get(key) ?? 0;
                  repeated.set(key, occurrence + 1);
                  const date = new Date(event.timestamp);
                  const validDate = Number.isFinite(date.getTime());
                  return (
                    <TimelineItem key={`${key}:${occurrence}`}>
                      <TimelineMarker />
                      <TimelineConnector />
                      <TimelineTitle>
                        <strong className="mono">{event.peer}</strong>
                        <span className="tag accent">{REASONS[event.reason] ?? event.reason}</span>
                      </TimelineTitle>
                      <TimelineTime className="mono" dateTime={validDate ? date.toISOString() : undefined}>
                        {validDate ? date.toLocaleString('zh-CN', { hour12: false }) : String(event.timestamp)}
                      </TimelineTime>
                      <TimelineDescription>
                        <span className="ops-event-path">
                          <EventLink id={event.old_link} />
                          <span className="muted" aria-label="切换至">→</span>
                          <EventLink id={event.new_link} />
                        </span>
                        {event.detection_ms != null && (
                          <span className="ops-detection muted">耗时 <code>{event.detection_ms} ms</code></span>
                        )}
                      </TimelineDescription>
                    </TimelineItem>
                  );
                })}
              </Timeline>
            </div>
          ) : !currentEvents?.error && <p className="empty surface">{currentEvents ? '暂无切换日志' : '正在读取日志…'}</p>}
        </>
      )}
    </div>
  );
}

function EventLink({ id }: { id?: string | null }) {
  return id ? <span>{driverLabel(id)} <code>{addressOf(id)}</code></span> : <span className="muted">—</span>;
}

function PingRounds({ result }: { result: PingResult }) {
  const ids = pingLinkIds(result);
  return (
    <div className="table-region ops-table-scroll ops-rounds" tabIndex={0} role="region" aria-label="测速结果">
      <table className="ops-data-table">
        <thead>
          <tr>
            <th scope="col">次序</th>
            <th scope="col">实测延迟</th>
            {ids.map((id) => <th scope="col" key={id}>{driverLabel(id)} <small className="mono">{addressOf(id)}</small></th>)}
          </tr>
        </thead>
        <tbody>
          {result.rounds.map((round, index) => (
            <tr key={index + 1}>
              <th scope="row">{index + 1}</th>
              <td className="mono">{fmtMs(round.fused_ms)}</td>
              {ids.map((id) => <td key={id} className="mono">{fmtMs(round.links[id])}</td>)}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function AddressList({ addresses }: { addresses: string[] }) {
  return addresses.length ? [...new Set(addresses)].map((address) => <code key={address}>{address}</code>) : '—';
}

function DrawerPeerContent({ name, runtime, config, onEdit, onEditMeta, onRemove, onRouting, ping, pingState }: {
  name: string;
  runtime?: Peer;
  config: Config | null;
  onEdit: (peer: string) => void;
  onEditMeta: (peer: string) => void;
  onRemove: (peer: string) => void;
  onRouting: (peer: string) => void;
  ping: PingProps['ping'];
  pingState?: PingState;
}) {
  const [count, setCount] = useState('3');
  const saved = config?.peers.find((item) => item.name === name);
  const { note, tags } = latestMeta(runtime, saved);
  const sortedLinks = [...(runtime?.links ?? [])].sort(
    (left, right) => Number(Boolean(right.primary)) - Number(Boolean(left.primary))
      || Number(Boolean(right.backup)) - Number(Boolean(left.backup))
      || rttOrder(left, right),
  );
  const upCount = sortedLinks.filter((l) => l.state === 'up').length;

  return (
    <>
      <div className="drawer-meta-bar">
        <div><span className="muted">节点 IP</span><strong className="mono">{runtime?.ip ?? saved?.ip ?? '—'}</strong></div>
        <div><span className="muted">可用链路</span><strong className="mono">{upCount}/{sortedLinks.length}</strong></div>
        {runtime?.session_ids && (
          <div><span className="muted">会话 ID</span><code className="mono">{runtime.session_ids.join(' / ')}</code></div>
        )}
      </div>

      <section className="ops-drawer-section">
        <div className="drawer-section-head">
          <h3>备注与标签</h3>
          <Button data-variant="ghost" aria-label={`编辑 ${name} 备注与标签`} onClick={() => onEditMeta(name)}>编辑</Button>
        </div>
        <p className={note ? '' : 'muted'}>{note || '尚未设置备注'}</p>
        {tags.length > 0 && (
          <div className="node-inst-tags">
            {tags.map((t) => <span key={t} className="node-tag-chip mono">#{t}</span>)}
          </div>
        )}
      </section>

      <section className="ops-drawer-section">
        <div className="drawer-section-head">
          <h3>测速</h3>
          <div className="ops-ping-controls">
            <CompactSelect label="测速次数" options={PING_COUNTS} value={count} onChange={setCount} />
            <Button
              aria-label={`执行 ${name} 测速`}
              data-variant="solid"
              disabled={!runtime || pingState?.pending}
              onClick={() => void ping(name, Number(count))}
            >
              开始测速
            </Button>
          </div>
        </div>
        <div aria-live="polite">
          {pingState?.pending && <p className="muted">正在测速…</p>}
          {pingState?.error && <p className="ops-error">{pingState.error}</p>}
          {!pingState?.pending && pingState?.result && <PingRounds result={pingState.result} />}
        </div>
      </section>

      <section className="ops-drawer-section">
        <h3>全部链路</h3>
        {sortedLinks.length ? (
          <ul className="ops-detail-links">
            {sortedLinks.map((link) => (
              <li key={link.id}>
                <div className="ops-detail-link-top">
                  <div className="ops-detail-link-id">
                    <span className="ops-driver-name mono">{driverLabel(link.id)} <ChannelBadges link={link} /></span>
                    <TruncatedAddress address={addressOf(link.id)} />
                  </div>
                  <div className="ops-detail-link-state">
                    <StatusPill tone={linkTone(link.state)} label={STATES[link.state] ?? link.state} />
                  </div>
                </div>
                <div className="ops-detail-link-metrics">
                  <span>延迟 <code>{fmtMs(link.rtt_ms)}</code></span>
                  <span>丢包 <code>{fmtPct(link.loss_rate)}</code></span>
                  <span>抖动 <code>{fmtMs(link.jitter_ms)}</code></span>
                  <span>评分 <code>{link.cost?.toFixed(1) ?? '—'}</code></span>
                  <LinkRole link={link} />
                </div>
              </li>
            ))}
          </ul>
        ) : <p className="muted">暂无链路</p>}
      </section>

      <section className="ops-drawer-section">
        <h3>配置与操作</h3>
        {saved ? (
          <>
            <dl className="ops-component-fields ops-drawer-addresses">
              <dt>静态直连</dt><dd><AddressList addresses={saved.static_direct} /></dd>
              {saved.underlay.map(({ driver, addresses }) => (
                <div key={driver}><dt>{LABELS[driver] ?? driver}</dt><dd><AddressList addresses={addresses} /></dd></div>
              ))}
            </dl>
            <div className="actions">
              <Button aria-label={`编辑 ${name} 地址`} onClick={() => onEdit(name)}>编辑地址</Button>
              <Button aria-label={`查看 ${name} 路由`} onClick={() => onRouting(name)}>路由偏好</Button>
              <Button aria-label={`移除节点 ${name}`} data-variant="ghost" className="ops-remove" onClick={() => onRemove(name)}>移除节点</Button>
            </div>
          </>
        ) : <p className="muted">当前配置中没有此节点。</p>}
      </section>
    </>
  );
}

export function PeerDrawer({ peer, status, config, onClose, onEdit, onEditMeta, onRemove, onRouting, ping, pings }: PingProps & {
  peer: string | null;
  status: Status | null;
  config: Config | null;
  onClose: () => void;
  onEdit: (peer: string) => void;
  onEditMeta: (peer: string) => void;
  onRemove: (peer: string) => void;
  onRouting: (peer: string) => void;
}) {
  const runtime = status && peer != null && Object.hasOwn(status.peers, peer) ? status.peers[peer] : undefined;
  return (
    <Drawer open={peer != null} onOpenChange={(open) => { if (!open) onClose(); }} side="end">
      <DrawerBackdrop />
      <DrawerContent className="ops-drawer" initialFocus="content">
        <header className="ops-drawer-header">
          <div>
            <DrawerTitle className="mono">{peer ? `${peer} · 节点详情` : '节点详情'}</DrawerTitle>
            <DrawerDescription>{runtime?.ip ?? ''}</DrawerDescription>
          </div>
          <DrawerClose aria-label="关闭节点详情">关闭</DrawerClose>
        </header>
        <div className="ops-drawer-scroll">
          {peer != null && (
            <DrawerPeerContent
              key={peer}
              name={peer}
              runtime={runtime}
              config={config}
              onEdit={onEdit}
              onEditMeta={onEditMeta}
              onRemove={onRemove}
              onRouting={onRouting}
              ping={ping}
              pingState={pings[peer]}
            />
          )}
        </div>
      </DrawerContent>
    </Drawer>
  );
}
