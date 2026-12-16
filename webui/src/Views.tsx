import { connectionAdvice } from './ConnectionHelp';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Button } from '@ui-sdk/react/button';
import {
  Drawer, DrawerBackdrop, DrawerClose, DrawerContent, DrawerTitle,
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
  addressOf, api, componentStatus, copyText, driverLabel, pathLabel, directLabels, DRIVERS, errorMessage, fmtMs, fmtPct,
  LABELS, latestMeta, REASONS, STATES,
  type Component, type Config, type DriverName, type ExitNodeEdit, type Histories, type Link, type Peer, type PingResult,
  type Pings, type PingState, type RouterEvent, type Status,
} from './api';
import { Icon } from './Icons';
import { reachable } from './ExitHealth';
import { ExitPanel, type ExitEditor } from './ExitPanel';
import { RouteExplanation } from './RouteExplanation';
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
  if (state === 'idle' || state === 'asleep' || state === 'sleeping') return 'neutral';
  return 'warn';
}

function LinkRole({ link }: { link: Link }) {
  if (link.state !== "up") return <span className="muted">—</span>;
  if (link.primary) return <span className="tag accent">主线</span>;
  if (link.backup) return <span className="tag backup">备线</span>;
  return <span className="muted">—</span>;
}

function ChannelBadges({ link }: { link: Link }) {
  return <>
    {link.relay && !link.direct_kind && <span className="tag warn">中继</span>}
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
    (left, right) => Number(right.state === 'up') - Number(left.state === 'up')
      || Number(Boolean(right.primary)) - Number(Boolean(left.primary))
      || Number(Boolean(right.backup)) - Number(Boolean(left.backup))
      || rttOrder(left, right),
  );
  const online = sortedLinks.filter(link => link.state === 'up').length;
  const pending = sortedLinks.some(link => link.state === 'handshaking' || link.state === 'suspect');
  const sleeping = sortedLinks.length > 0 && sortedLinks.every(link => link.state === 'asleep' || link.state === 'sleeping');
  const status = online ? '在线' : pending ? '连接中' : sleeping ? '休眠中' : '离线';
  const visibleLinks = expanded ? sortedLinks : sortedLinks.slice(0, 4);
  const hiddenCount = sortedLinks.length - visibleLinks.length;
  const fusedAvg = pingState?.result ? average(pingState.result.rounds.map(round => round.fused_ms)) : null;

  return (
    <section
      className={`node-inst surface ${focused ? 'focused' : ''}`}
      aria-label={`节点 ${name}`}
    >
      <div className="node-inst-main">
        <div className="node-inst-id">
          <div className="node-inst-head">
            <button type="button" className="node-inst-name mono" title={name} onClick={onFocus} aria-label={`聚焦节点 ${name}`}>
              {name}
            </button>
            <button
              type="button"
              className="node-inst-ip mono"
              onClick={() => onCopyIp(peer.ip)}
              aria-label={`复制 ${name} IP ${peer.ip}`}
              title="点击复制 IP"
            >
              {peer.ip}
            </button>
            <span className="node-inst-state">
              <span className={`dot ${online ? 'ok' : pending ? 'warn' : 'neutral'}`} aria-hidden="true" />
              {status}
            </span>
            {peer.can_exit && <span className="node-exit-badge mono" title="此节点已声明可提供出口">EXIT</span>}
          </div>
          <div className="node-inst-tags">
            <button
              type="button"
              className={`node-inst-note ${note ? 'has-note' : ''}`}
              onClick={onEditMeta}
              aria-label={`编辑 ${name} 备注与标签`}
              title={note ? `${note}（点击编辑）` : '添加备注'}
            >
              {note || '添加备注'}
            </button>
            {tags.map(tag => (
              <button key={tag} type="button" className="node-tag-chip" title={tag} onClick={() => onTagClick(tag)}>
                #{tag}
              </button>
            ))}
            <button type="button" className="node-tag-edit" aria-label={`编辑 ${name} 标签`} onClick={onEditMeta}>
              {tags.length ? '编辑标签' : '添加标签'}
            </button>
          </div>
        </div>
        <div className="node-inst-actions">
          <Button
            aria-label={`测速 ${name}`}
            data-variant="ghost"
            disabled={pingState?.pending}
            onClick={() => void ping(name, 3)}
          >
            {pingState?.pending ? '测速中…' : '测速'}
          </Button>
          <Button
            aria-label={expanded ? `收起 ${name} 明细` : `展开 ${name} 明细`}
            aria-expanded={expanded}
            data-variant={expanded ? 'solid' : 'ghost'}
            onClick={onToggleExpand}
          >
            {expanded ? '收起' : '明细'}
          </Button>
          {exitAction}
        </div>
      </div>

      {visibleLinks.length ? (
        <ul className="node-paths" aria-label={`${name} 的连接路径`}>
          {visibleLinks.map(link => {
            const active = link.state === 'up';
            const role = !active ? STATES[link.state] ?? link.state
              : link.primary ? '主路' : link.backup ? '备路' : '可用';
            const tone = active && link.backup && !link.primary ? 'backup' : linkTone(link.state);
            const address = addressOf(link.id);
            return (
              <li key={link.id} className={`node-path${expanded ? ' expanded' : ''}`}>
                <span className={`node-path-role ${tone}`}>{role}</span>
                <span className="node-path-driver">{pathLabel(link)}</span>
                <span className="node-path-address mono" title={address}>{address}</span>
                <span className="node-path-rtt mono" title="往返延迟">
                  {active && link.rtt_ms != null ? <><span>{link.rtt_ms.toFixed(1)}</span> ms</> : '—'}
                </span>
                {expanded && (
                  <div className="node-path-metrics">
                    {active && <><span>抖动 {fmtMs(link.jitter_ms)}</span><span>丢包 {fmtPct(link.loss_rate)}</span></>}
                    <ChannelBadges link={link} />
                  </div>
                )}
              </li>
            );
          })}
          {hiddenCount > 0 && (
            <li className="node-path-more">
              <button type="button" className="text-link" onClick={onToggleExpand}>再查看 {hiddenCount} 条路径</button>
            </li>
          )}
        </ul>
      ) : (
        <p className="node-path-empty muted">尚无链路，请检查节点地址和已启用的通道。</p>
      )}

      <RouteExplanation explanation={peer.explanation} />

      {expanded && (
        <div className="node-inst-detail-bar">
          <span className="muted">
            {online}/{sortedLinks.length} 条路径可用
            {!pingState?.pending && fusedAvg != null && <strong className="ping-inline-ok"> · 融合探测 {fmtMs(fusedAvg)}</strong>}
            {pingState?.error && <span className="ops-error"> · {pingState.error}</span>}
          </span>
          <div className="node-inst-detail-links-act">
            <button type="button" className="text-link" onClick={onOpenDrawer}>详情 / 测速</button>
            <button type="button" className="text-link" onClick={onEditPeer}>编辑地址</button>
            <button type="button" className="text-link" onClick={onRouting}>路由</button>
            <button type="button" className="text-link ops-remove" onClick={onRemovePeer}>移除</button>
          </div>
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
  const editor = useRef<ExitEditor>(null);
  const [recentEvents, setRecentEvents] = useState<RouterEvent[]>([]);
  const [focusedNode, setFocusedNode] = useState<string | null>(null);
  const [expandedNode, setExpandedNode] = useState<string | null>(null);
  const [topoCollapsed, setTopoCollapsed] = useState(() => window.innerWidth < 640);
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
  const jackDrivers = DRIVERS.filter(driver => {
    const state = compByDriver.get(driver)?.state;
    return driverCfgByName.get(driver)?.enabled || (compByDriver.has(driver) && state !== 'disabled');
  }).map((driver) => {
    const live = compByDriver.get(driver);
    const cfg = driverCfgByName.get(driver);
    const state = componentStatus(live, cfg?.enabled);
    const running = state.tone === 'ok';
    const address = driver === 'direct' ? live?.direct_addr : live?.sidecar?.start?.self_underlay_ip;
    return { driver, running, ip: running && address ? address : state.label };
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
      {status && exit && <div className="surface egress-overview">
        <ExitPanel ref={editor} exit={exit} peers={status.peers} busy={exitNodeBusy}
          onEdit={onEditExitNode} toaster={toaster} />
      </div>}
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

      {/* Hardware Instrument Node Modules */}
      {!status ? (
        <div className="surface empty">正在读取节点状态…</div>
      ) : peerEntries.length === 0 ? (
        <div className="surface empty-guide">
          <p className="empty-title">还没有其他节点</p>
          <p className="muted">双方交换邀请码后，Braid 会尝试建立加密连接。要获得备用链路，请在两端配置额外的可用通道。</p>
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
              exitAction={exit && (item.peer.can_exit || exit.use_node === item.name) && (
                exit.use_node === item.name ? (
                  <Button data-variant="ghost" className="exit-active" aria-label={'取消出口 ' + item.name}
                    disabled={exitNodeBusy} onClick={() => editor.current?.preview(null)}>切回本机…</Button>
                ) : (
                  <Button data-variant="ghost" aria-label={'设为出口 ' + item.name}
                    disabled={exitNodeBusy || exit.advertise || !reachable(item.peer)}
                    title={exit.advertise ? '本机正开放为出口，请先关闭' : !reachable(item.peer) ? '出口节点离线' : '在出网方式中选择并确认'}
                    onClick={() => editor.current?.preview(item.name)}>设为出口…</Button>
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
        {jackDrivers.length > 0 && <div className="jack-strip" aria-label="本机通道">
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
        </div>}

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
  const [kind, setKind] = useState('all');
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
    .filter(({ link }) => {
      if (stateFilter === 'bad') return link.state === 'down' || link.state === 'suspect';
      if (stateFilter === 'asleep') return link.state === 'asleep' || link.state === 'sleeping';
      return stateFilter === 'all' || link.state === stateFilter;
    })
    .filter(({ link }) => kind === 'all' || link.direct_kind === kind)
    .filter(({ peer, ip, link }) => !term || `${peer} ${ip} ${link.id} ${pathLabel(link)}`.toLowerCase().includes(term))
    .sort((left, right) => {
      const diff = sortValue(left.link, sort.key) - sortValue(right.link, sort.key);
      if (diff !== 0) return sort.dir === 'asc' ? diff : -diff;
      return left.peer.localeCompare(right.peer) || left.link.id.localeCompare(right.link.id);
    });

  const firstLink = new Map<string, string>();
  for (const { peer, link } of rows) {
    if (!firstLink.has(peer)) firstLink.set(peer, link.id);
  }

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
            <CompactSelect label="路径类型" options={[{value:'all', label:'全部路径'}, ...Object.entries(directLabels).map(([value,label]) => ({value,label}))]} value={kind} onChange={setKind} />
            <CompactSelect label="筛选节点" options={nodeOptions(peers.map(([n]) => n))} value={peerFilter} onChange={setPeerFilter} />
            <SegmentedControl
              aria-label="链路状态"
              value={stateFilter}
              onValueChange={(next) => next && setStateFilter(next)}
            >
              <SegmentedControlIndicator />
              <SegmentedControlItem value="all">全部</SegmentedControlItem>
              <SegmentedControlItem value="up">在线</SegmentedControlItem>
              <SegmentedControlItem value="asleep">休眠</SegmentedControlItem>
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
                        <span className="mono">{pathLabel(link)}</span>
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
                      {firstLink.get(peer) === link.id && (
                        <Button
                          aria-label={`测 ${peer} 全部链路`}
                          data-variant="ghost"
                          disabled={pings[peer]?.pending}
                          onClick={() => void ping(peer, 3)}
                        >
                          {pings[peer]?.pending ? '测速中…' : '测全部链路'}
                        </Button>
                      )}
                    </td>
                  </tr>
                )) : (
                  <tr>
                    <td colSpan={9} className="ops-no-rows">
                      {!status ? '正在读取链路状态…'
                        : kind === 'p2p' && !term && stateFilter === 'all' && status.stun_mapped
                          ? '已获取本机公网映射，尚未发现匹配的公网 P2P 链路'
                          : '没有符合筛选条件的链路'}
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
                          <span className="ops-detection muted">检测耗时 <code>{event.detection_ms} ms</code></span>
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

function pingSample(round: PingResult['rounds'][number], id: string) {
  const skip = round.skipped?.[id];
  if (skip === 'sleeping') return '休眠跳过';
  if (skip === 'no_session') return '无会话跳过';
  if (skip === 'no_route') return '无可用路径';
  if (skip === 'send_failed') return '本机发送失败';
  if (skip) return '未探测';
  if (id === 'fused') {
    if (round.fused_ms != null) return round.fused_ms;
    if (!Object.keys(round.links).some(link => !round.skipped?.[link])) return '未探测';
    return null;
  }
  return Object.hasOwn(round.links, id) ? round.links[id] : '未探测';
}

function PingRounds({ result }: { result: PingResult }) {
  const { rounds } = result;
  const links = new Set(rounds.flatMap(round => [...Object.keys(round.links), ...Object.keys(round.skipped ?? {})]));
  links.delete('fused');
  const rows = ['fused', ...[...links].sort()].map(id => {
    const samples = rounds.map(round => pingSample(round, id));
    const replies = samples.filter(value => typeof value === 'number').length;
    const timeouts = samples.filter(value => value === null).length;
    return { id, samples, replies, sent: replies + timeouts };
  });
  return (
    <div className="table-region ops-table-scroll ops-rounds" tabIndex={0} role="region" aria-label="测速结果">
      <table className="ops-data-table">
        <caption>{rows.some(row => row.replies) ? '回复数 / 探测次数，跳过的轮次不计入。'
          : rows.some(row => row.sent) ? '本次探测均无响应。' : '本次未发出探测。'}</caption>
        <thead>
          <tr>
            <th scope="col">路径</th>
            <th scope="col">回复</th>
            {rounds.map((_, index) => <th scope="col" key={index}>第 {index + 1} 轮</th>)}
          </tr>
        </thead>
        <tbody>
          {rows.map(({ id, samples, replies, sent }) => (
            <tr key={id}>
              <th scope="row">{id === 'fused' ? '融合探测' : <>{driverLabel(id)}<small className="mono">{addressOf(id)}</small></>}</th>
              <td className="mono">{sent ? `${replies}/${sent}` : '未发送'}</td>
              {samples.map((sample, index) => (
                <td key={index} className={sample === null ? 'ops-error' : 'mono'}>
                  {typeof sample === 'number' ? fmtMs(sample) : sample ?? '超时'}
                </td>
              ))}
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

  const ip = runtime?.ip ?? saved?.ip;
  const primary = reachable(runtime) ? sortedLinks.find(link => link.primary && link.state === 'up') : undefined;
  const advice = connectionAdvice(config, runtime, pingState);
  const [copyResult, setCopyResult] = useState('');
  useEffect(() => {
    if (!copyResult) return;
    const timer = setTimeout(() => setCopyResult(''), 2400);
    return () => clearTimeout(timer);
  }, [copyResult, ip]);

  return (
    <>
      <section className="peer-overview" aria-label="连接概况">
        <div className="peer-address">
          <strong data-online={!!primary}>{primary ? '在线' : runtime ? '未连通' : '状态待确认'}</strong>
          {ip && <Button aria-label={'复制 ' + name + ' IP ' + ip} onClick={async () => {
            try { await copyText(ip); setCopyResult('已复制'); }
            catch { setCopyResult('复制失败，请手动复制'); }
          }}><code>{ip}</code><Icon name="copy"/></Button>}
          <span role="status">{copyResult}</span>
        </div>
        <div className="drawer-meta-bar">
          <div><span>自动选路</span><strong>{primary ? pathLabel(primary) + (primary.relay && !primary.direct_kind ? ' · 中继' : '') : '—'}</strong></div>
          <div><span>延迟</span><strong>{fmtMs(primary?.rtt_ms)}</strong></div>
          <div><span>可用链路</span><strong>{upCount} / {sortedLinks.length}</strong></div>
        </div>
        {advice && <p className="peer-help" role="status">{advice}</p>}
      </section>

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
          <h3>链路探测</h3>
          <div className="ops-ping-controls">
            <CompactSelect label="测速次数" options={PING_COUNTS} value={count} onChange={setCount} />
            <Button
              aria-label={`执行 ${name} 测速`}
              data-variant="solid"
              disabled={!runtime || pingState?.pending}
              onClick={() => void ping(name, Number(count))}
            >
              测全部链路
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
                    <span className="ops-driver-name mono">{pathLabel(link)} <ChannelBadges link={link} /></span>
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
              {!!runtime?.session_ids?.length && <div><dt>会话 ID</dt><dd className="mono">{runtime.session_ids.join(' / ')}</dd></div>}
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
            <DrawerTitle>{peer ? `${peer} · 节点详情` : '节点详情'}</DrawerTitle>
          </div>
          <DrawerClose aria-label="关闭节点详情"><Icon name="close"/></DrawerClose>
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
