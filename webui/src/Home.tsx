import { useState } from 'react';
import { allSleeping, pathLabel, latestMeta, MEMBERSHIP_ROLES, type Config, type Histories, type Membership, type Peer, type Pings, type Status } from './api';
import { exitProblem, reachable } from './ExitHealth';
import { Icon } from './Icons';
import { DevicePaths } from './DevicePaths';
import type { MembershipIntent } from './MembershipPanel';
import { deviceSystem } from './PathDiagram';
import './home-product.css';
import './onboarding.css';

interface HomeProps {
  config: Config | null;
  status: Status | null;
  stale: boolean;
  onPeer: (name: string) => void;
  onCopy: (ip: string) => void;
  onOverview: () => void;
  onMeta: () => void;
  onInvite: () => void;
  onChannels?: () => void;
  onRefresh?: () => void;
  onImport?: () => void;
  onTest?: (name: string) => void;
  onRouting?: (name: string) => void;
  onMembership?: (intent?: MembershipIntent) => void;
  membership?: Membership | null;
  configStale?: boolean;
  pings?: Pings;
  histories?: Histories;
}

type PeerState = 'stale' | 'pending' | 'sleeping' | 'online' | 'unreachable';
type StateFilter = 'all' | 'online' | 'unreachable';

function getPeerState(ready: boolean, peer?: Peer): PeerState {
  if (!ready) return 'stale';
  if (allSleeping(peer)) return 'sleeping';
  if (!peer || (!reachable(peer) && peer.links.some(link => ['pending','handshaking'].includes(link.state)))) return 'pending';
  return reachable(peer) ? 'online' : 'unreachable';
}

export function Home({ config,status,stale,onPeer,onCopy,onOverview,onMeta,onInvite,onImport,onTest,onChannels,onRefresh,onRouting,onMembership,membership: networkMembership,configStale,pings,histories }: HomeProps) {
  const [filter,setFilter] = useState('');
  const [stateFilter,setStateFilter] = useState<StateFilter>('all');
  const name = status?.node ?? config?.node;
  const ip = status?.overlay_ip ?? config?.overlay.ip;
  const saved = new Map(config?.peers.map(p => [p.name,p]));
  const live = status?.peers ?? {};
  const peers = [...new Set([...Object.keys(live), ...saved.keys()])].sort();
  const ready = !!status && !stale;
  const isManaged = networkMembership?.mode === 'managed';
  const roleLabel = networkMembership?.role ? MEMBERSHIP_ROLES[networkMembership.role] : '普通成员';
  const canManage = isManaged && (networkMembership.role === 'owner' || networkMembership.role === 'admin');
  const sync = config?.mesh?.sync_peers;
  const membership = !ready || configStale || typeof sync !== 'boolean' ? '同步状态待确认'
    : config?.restart_required ? '待重启，当前设置未确认'
    : sync ? '接纳可信设备介绍的新节点' : '仅手动配对';
  const membershipEntry = networkMembership
    ? isManaged
      ? {
          title: `受管网络 · ${roleLabel}`,
          detail: `v${networkMembership.revision} · ${networkMembership.members.length} 台成员${networkMembership.pending > 0 ? ` · ${networkMembership.pending} 台未确认` : ''}`,
        }
      : {
          title: '网络与成员',
          detail: `个人网络 · ${networkMembership.members.length} 台设备`,
        }
    : { title: '本机节点同步', detail: membership };
  const states = new Map<string, PeerState>(peers.map(n => [n, getPeerState(ready, live[n])]));
  const online = peers.filter(n => states.get(n) === 'online').length;
  const unreachable = peers.filter(n => states.get(n) === 'unreachable').length;
  const pending = peers.filter(n => states.get(n) === 'pending').length;
  const asleep = peers.filter(n => states.get(n) === 'sleeping').length;
  const activeStateFilter: StateFilter = ready && peers.length > 0 ? stateFilter : 'all';
  const disabled = Boolean(config?.drivers.length && !config.drivers.some(d => d.enabled));
  const [selected, setSelected] = useState<string>();
  const [mobileDetail, setMobileDetail] = useState(false);
  const exit = status?.exit_node;
  const problem = exit?.use_node ? exitProblem(exit,live[exit.use_node]) : null;
  const query = filter.trim();
  const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
  const searchMatched = peers.filter(n => {
    const fields = [n, live[n]?.ip, saved.get(n)?.ip, latestMeta(live[n],saved.get(n)).note];
    const haystack = fields.join(' ').toLowerCase();
    return terms.every(term => haystack.includes(term));
  });
  const visible = activeStateFilter === 'all'
    ? searchMatched
    : searchMatched.filter(n => states.get(n) === activeStateFilter);
  const filterLabel = activeStateFilter === 'online' ? '在线' : '未连通';
  const current = selected && visible.includes(selected) ? selected : visible[0];
  const currentIp = current ? live[current]?.ip ?? saved.get(current)?.ip : undefined;
  function selectPeer(n: string) {
    setSelected(n);
    setMobileDetail(true);
  }
  return <div className="ub-home" data-detail={mobileDetail && !!current} data-first={!peers.length}>
    <aside className="ub-directory">
      <section className="ub-local" aria-label="本机">
        <span className="ub-device-icon"><Icon name="monitor"/></span>
        <div>
          <strong>{name || 'Braid'} <small>本机</small></strong>
          {ip && <button type="button" title="复制本机 IP" aria-label={'复制本机 IP '+ip} onClick={() => onCopy(ip)}>{ip}<Icon name="copy"/></button>}
        </div>
        {name && <button type="button" title={latestMeta(status,config).note || '编辑本机备注与标签'} aria-label="编辑本机备注与标签" onClick={onMeta}><Icon name="settings"/></button>}
      </section>
    {peers.length > 0 && <div className="ub-directory-head">
      <div className="ub-summary">
        <div className="ub-count">
          <h2>我的设备</h2>
          {ready && peers.length > 0 && <span className="ub-total">{online} / {peers.length} 在线</span>}
        </div>
        {!ready ? <span className="ub-stale">状态待确认</span>
          : <div className="ub-filters" role="group" aria-label="按状态筛选设备"
            onKeyDown={event => {
              if (event.altKey || event.ctrlKey || event.metaKey) return;
              const items = Array.from(event.currentTarget.querySelectorAll('button'));
              const index = items.findIndex(item => item === event.target);
              if (index < 0) return;
              const next = new Map([
                ['Home', 0], ['End', items.length - 1],
                ['ArrowLeft', (index + items.length - 1) % items.length],
                ['ArrowRight', (index + 1) % items.length],
              ]).get(event.key);
              if (next === undefined) return;
              event.preventDefault();
              items[next].focus();
            }}>
            <button
              type="button"
              className={activeStateFilter === 'all' ? 'active' : undefined}
              aria-pressed={activeStateFilter === 'all'}
              tabIndex={activeStateFilter === 'all' ? 0 : -1}
              onClick={() => setStateFilter('all')}
            >
              全部 <span>{peers.length}</span>
            </button>
            <button
              type="button"
              className={activeStateFilter === 'online' ? 'active' : undefined}
              aria-pressed={activeStateFilter === 'online'}
              tabIndex={activeStateFilter === 'online' ? 0 : -1}
              onClick={() => setStateFilter('online')}
            >
              在线 <span>{online}</span>
            </button>
            <button
              type="button"
              className={[activeStateFilter === 'unreachable' ? 'active' : '', unreachable > 0 ? 'has-issue' : ''].filter(Boolean).join(' ') || undefined}
              aria-pressed={activeStateFilter === 'unreachable'}
              tabIndex={activeStateFilter === 'unreachable' ? 0 : -1}
              onClick={() => setStateFilter('unreachable')}
            >
              未连通 <span>{unreachable}</span>
            </button>
          </div>}
      </div>
      {peers.length > 0 && <label className="ub-search">
        <Icon name="search"/>
        <input type="search" onKeyDown={e => {
          if (e.key === 'Escape' && filter && !e.nativeEvent.isComposing) {
            e.preventDefault();
            e.stopPropagation();
            setFilter('');
          }
        }} value={filter} onChange={e=>setFilter(e.target.value)} placeholder="搜索名称、备注或 IP" aria-label="搜索设备"/>
      </label>}
    </div>}


      <section className="ub-devices" aria-label="我的设备">
        {peers.length>0 && (visible.length===0 ? <div className="ub-empty" role="status" aria-live="polite">
        <span className="ub-empty-icon"><Icon name={query ? 'search' : 'links'}/></span>
        <h3>{query && activeStateFilter !== 'all'
          ? `在${filterLabel}设备中未找到匹配项`
          : query ? '没有匹配的设备'
          : activeStateFilter === 'unreachable' ? '当前没有未连通的设备' : '当前没有在线设备'}</h3>
        <p>{query && activeStateFilter !== 'all'
          ? searchMatched.length > 0
            ? `未找到与「${query}」匹配的${filterLabel}设备，全部设备中有 ${searchMatched.length} 台匹配。`
            : `未找到与「${query}」匹配的${filterLabel}设备，可尝试更换关键词或查看全部设备。`
          : query
            ? `未找到与「${query}」匹配的名称、备注或 IP。`
            : asleep > 0 ? `${asleep} 台设备的通道正在休眠，未计入在线或未连通。`
            : activeStateFilter === 'unreachable'
              ? pending > 0
                ? `暂无已确认未连通的设备，另有 ${pending} 台设备状态待加载。`
                : `全部 ${peers.length} 台设备当前均已连通。`
              : pending > 0 && unreachable === 0
                ? `暂无已确认在线的设备，有 ${pending} 台设备状态待加载。`
                : '当前没有可连通的在线设备，可检查对端网络或切换查看全部设备。'}</p>
        <div className="ub-tools">
          {query && <button type="button" className="ub-button" onClick={()=>setFilter('')}>清除搜索</button>}
          {activeStateFilter !== 'all' && <button type="button" className="ub-button" onClick={()=>setStateFilter('all')}>查看全部设备</button>}
        </div>
      </div> :

          visible.map(n => {
            const peer = live[n];
            const state = states.get(n) ?? 'stale';
            const addr = peer?.ip ?? saved.get(n)?.ip;
            const meta = latestMeta(peer,saved.get(n));
            const system = deviceSystem(meta.tags);
            const up = state === 'online';
            const primary = up ? peer?.links.find(l => l.primary && l.state==='up') : undefined;
            const rtt = primary?.rtt_ms;
            const quality = primary && rtt != null
              ? [pathLabel(primary), primary.relay && !primary.direct_kind ? '中继' : '', primary.loss_rate != null ? '丢包 ' + Math.round(100 * primary.loss_rate) + '%' : ''].filter(Boolean).join(' · ')
              : up ? '等待探测回包' : '';
            const stateLabel = state === 'stale' ? '待确认' : state === 'pending' ? '待加载' : state === 'sleeping' ? '休眠' : up ? '在线' : '未连通';
            return <div className="desk-row ub-device" key={n} data-selected={current===n} data-state={state}>
              <button type="button" className="ub-choose" aria-label={'选择设备 '+n} aria-current={current===n} onClick={()=>selectPeer(n)}>
                <span className="ub-device-icon desk-state" title={stateLabel}>
                  <Icon name={system==='iOS'||system==='Android'?'phone':system==='Linux'?'nodes':'monitor'}/>
                  <i className={up?'lit':state==='unreachable'?'off':''}/>
                </span>
                <span className="ub-device-copy">
                  <strong title={n}>{n}</strong>
                  <small>{addr}</small>
                  {meta.note && <small title={meta.note}>{meta.note}</small>}
                  {primary && (primary.loss_rate??0) > 0 && <small className="ub-quality" title={quality}>{quality}</small>}
                </span>
              </button>
              <span className="ub-state">{stateLabel}</span>
              {onTest && ready && peer && <button className="ub-quick-test" type="button" disabled={!!pings?.[n]?.pending}
                aria-label={'测试 '+n+' 连通性'} title={quality||'测试连接'} onClick={()=>{ selectPeer(n); onTest(n); }}>
                {pings?.[n]?.pending?'…':rtt!=null?Math.round(rtt)+' ms':'测试'}
              </button>}
            </div>;
          }))}
      </section>
      {peers.length>0 && (isManaged
        ? onMembership && <button type="button" className="ub-add" onClick={() => onMembership()}><Icon name="shield"/>成员管理</button>
        : <button type="button" className="ub-add" onClick={onInvite}><Icon name="plus"/>添加设备</button>)}
      {onMembership && (peers.length>0 || isManaged) && <button type="button" className="ub-membership" onClick={() => onMembership()}>
        <Icon name="shield"/><span><strong>{membershipEntry.title}</strong><small>{membershipEntry.detail}</small></span>
        <Icon name="chevronRight"/>
      </button>}
      <button type="button" className="ub-exit" onClick={onOverview}>
        <Icon name="links"/><span><strong>管理出口</strong><small>{!ready || !exit ? '出口状态待确认' : !exit.use_node ? (exit.advertise?'本机提供出口':'使用本机网络') :
          [exit.use_node,exit.mode==='proxy'?'应用代理':'系统 IPv4',problem].filter(Boolean).join(' · ')}</small></span>
        <Icon name="chevronRight"/>
      </button>
    </aside>
    {!peers.length ? (
      <div className="ub-welcome">
        <div className="ub-welcome-head">
          <span className="ub-welcome-icon"><Icon name={isManaged ? 'shield' : 'links'}/></span>
          <div>
            <span className="ub-kicker">{isManaged ? `受管网络 · ${roleLabel}` : ready && config ? '本机网络已初始化' : stale ? '本机服务失联' : '正在读取本机'}</span>
            <h3>{isManaged
              ? (canManage ? '管理受管网络成员' : '已加入受管网络')
              : ready && config ? '邀请设备加入你的私有网络' : stale ? '暂时无法获取设备' : '正在读取设备'}</h3>
          </div>
        </div>
        {ready && config ? (isManaged ? <>
          <p className="ub-lead">{canManage
            ? '让新设备获取本机邀请码（braid1:）并交由你批准，再导出签名网络清单发给新设备导入。已加入的在线节点会自动同步，离线设备待重新联网后同步。'
            : '当前为普通成员，不能自行批准新设备加入。如需添加或移除成员，请联系网络所有者或管理员。'}</p>
          {onMembership && <div className="ub-tools">
            <button type="button" className="ub-solid" onClick={() => onMembership()}><Icon name="shield"/>进入成员管理</button>
          </div>}
          {disabled ? <div className="connection-help">
            <p>尚未启用通道。请先启用 Direct，保存并重启后再连接。</p>
            <button type="button" onClick={onChannels}>设置通道</button>
          </div> : <p className="auto-path"><Icon name="links"/>Braid 会从双方可用的通道中自动选路，无需手动选择。</p>}
        </> : <>
          <p className="ub-lead">请先在两台设备上安装并打开 Braid。</p>
          <div className="start-options">
            <div>
              <strong>这是第一台设备</strong>
              <p>生成一次性二维码，邀请手机或电脑加入。</p>
              <button type="button" className="ub-solid" onClick={onInvite}><Icon name="plus"/>创建网络</button>
            </div>
            {onImport && <div>
              <strong>我收到了邀请</strong>
              <p>扫码、从图片识别，或粘贴邀请码。</p>
              <button type="button" className="ub-button" onClick={onImport}><Icon name="ticket"/>扫码加入</button>
            </div>}
          </div>
          {networkMembership?.mode === 'personal' && onMembership && (
            <div className="ub-managed-entry">
              <div>
                <strong>多人或受管网络</strong>
                <p>指定所有者与管理员审批成员，或导入签名网络清单加入已有受管网络。</p>
              </div>
              <div className="ub-managed-actions">
                <button type="button" className="ub-button" onClick={() => onMembership('create')}>创建受管网络</button>
                <button type="button" className="ub-button" onClick={() => onMembership('import')}>加入受管网络</button>
              </div>
            </div>
          )}
          {disabled ? <div className="connection-help">
            <p>尚未启用通道。请先启用 Direct，保存并重启后再连接。</p>
            <button type="button" onClick={onChannels}>设置通道</button>
          </div> : <p className="auto-path"><Icon name="links"/>Braid 会从双方可用的通道中自动选路，无需手动选择。</p>}
        </>) : <div className="ub-lead"><p>{stale ? '请确认本机 Braid 正在运行，再重新读取设备。' : '正在连接本机服务，请稍候。'}</p>
          {onRefresh && <button className="ub-button" onClick={onRefresh}>重新读取</button>}</div>}
      </div>
    ) : current ? <DevicePaths key={current} name={current} ip={currentIp} status={status} config={config} stale={stale}
      histories={histories} ping={pings?.[current]} onCopy={onCopy} onTest={onTest} onPeer={onPeer}
      onChannels={onChannels} onRouting={onRouting} onBack={()=>setMobileDetail(false)}/>
      : <div className="ub-no-selection"><Icon name="search"/>调整筛选条件以查看设备</div>}
  </div>;
}
