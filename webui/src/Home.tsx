import { useState } from 'react';
import { pathLabel, latestMeta, type Config, type Peer, type Status } from './api';
import { exitProblem, reachable } from './ExitHealth';
import { Icon } from './Icons';
import { connectionAdvice } from './ConnectionHelp';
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
}

type PeerState = 'stale' | 'pending' | 'online' | 'unreachable';
type StateFilter = 'all' | 'online' | 'unreachable';

function getPeerState(ready: boolean, peer?: Peer): PeerState {
  if (!ready) return 'stale';
  if (!peer || (!reachable(peer) && peer.links.some(link => link.state === 'pending'))) return 'pending';
  return reachable(peer) ? 'online' : 'unreachable';
}

function Weave() {
  return <svg className="weave" aria-hidden="true" viewBox="0 0 520 200" preserveAspectRatio="none">
    {['#7fe3d4','#a8cfd0','#eef7f6'].map((color,i) =>
      <g key={color} stroke={color} fill="none">
        {Array.from({length:9},(_,j) => <path key={j} opacity={0.28 + j * 0.045}
          d={`M-5 ${40+i*65+j*4} C190 ${-35+i*145-j*2} 285 ${340-i*240+j*4} 530 ${28+i*59+j*6}`} />)}
      </g>)}
  </svg>;
}

export function Home({ config,status,stale,onPeer,onCopy,onOverview,onMeta,onInvite,onImport,onTest,onChannels,onRefresh }: HomeProps) {
  const [filter,setFilter] = useState('');
  const [stateFilter,setStateFilter] = useState<StateFilter>('all');
  const name = status?.node ?? config?.node;
  const ip = status?.overlay_ip ?? config?.overlay.ip;
  const saved = new Map(config?.peers.map(p => [p.name,p]));
  const live = status?.peers ?? {};
  const peers = [...new Set([...Object.keys(live), ...saved.keys()])].sort();
  const ready = !!status && !stale;
  const states = new Map<string, PeerState>(peers.map(n => [n, getPeerState(ready, live[n])]));
  const online = peers.filter(n => states.get(n) === 'online').length;
  const unreachable = peers.filter(n => states.get(n) === 'unreachable').length;
  const pending = peers.filter(n => states.get(n) === 'pending').length;
  const activeStateFilter: StateFilter = ready && peers.length > 0 ? stateFilter : 'all';
  const disabled = Boolean(config?.drivers.length && !config.drivers.some(d => d.enabled));
  const single = peers.length === 1 ? peers[0] : null;
  const advice = ready && single ? connectionAdvice(config,live[single]) : null;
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
  return <div className="desk" data-first={!peers.length}>
    <section className="desk-local hp-hero" aria-label="本机">
      <Weave/>
      <div className="hp-hero-top">
        <div className="desk-status"><i className={ready ? 'lit' : ''} />{stale ? '本机服务失联 · 数据可能过期' : ready ? '本机服务运行中' : '正在连接本机服务'}</div>
        {ready && <span className="hp-network-pill"><Icon name="braid"/>私有网络</span>}
      </div>
      <div className="hp-hero-body">
        <div className="hp-identity">
          <h1>{name || 'Braid'}</h1>
        </div>
        <div className="desk-info hp-info">
          {ip && <button type="button" className="hp-ip" title="复制本机 IP" aria-label={'复制本机 IP '+ip} onClick={() => onCopy(ip)}>
            <span className="hp-ip-label">Braid 地址</span>
            <code>{ip}</code>
            <Icon name="copy"/>
          </button>}
          {name && <button type="button" className="hp-note" aria-label="编辑本机备注与标签" onClick={onMeta}>
            <span>{latestMeta(status,config).note || '添加备注'}</span>
            <Icon name="chevronRight"/>
          </button>}
        </div>
      </div>
    </section>

    {peers.length > 0 && <div className="desk-head hp-head">
      <div className="hp-heading">
        <div className="hp-head-title">
          <h2>我的设备</h2>
          {ready && peers.length > 0 && <span className="hp-total">{online} / {peers.length} 在线</span>}
        </div>
        {!ready ? <span className="desk-summary hp-summary">状态待确认</span>
          : <div className="desk-filters hp-filters" role="group" aria-label="按状态筛选设备"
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
      {(peers.length>1 || filter) && <label className="hp-search">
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

    {advice && single && <div className="connection-help" role="status">
      <div><strong>{saved.has(single) ? '已保存 ' : ''}{single} · 等待连接</strong><p>{advice}</p></div>
      <div className="help-actions">
        {onChannels && <button type="button" onClick={onChannels}>检查通道</button>}
        {!disabled && <button type="button" onClick={onInvite}>交换邀请码</button>}
      </div>
    </div>}
    <section className="desk-list hp-list" aria-label="我的设备">
      {!peers.length ? <div className="desk-welcome hp-welcome">
        <div className="hp-welcome-head">
          <span className="hp-welcome-icon"><Icon name="links"/></span>
          <div>
            <span className="hp-kicker">{ready && config ? '本机网络已初始化' : stale ? '本机服务失联' : '正在读取本机'}</span>
            <h3>{ready && config ? '邀请设备加入你的私有网络' : stale ? '暂时无法获取设备' : '正在读取设备'}</h3>
          </div>
        </div>
        {ready && config ? <>
          <p className="hp-lead">请先在两台设备上安装并打开 Braid。</p>
          <div className="start-options">
            <div>
              <strong>这是第一台设备</strong>
              <p>生成一次性二维码，邀请手机或电脑加入。</p>
              <button type="button" className="desk-cta hp-primary" onClick={onInvite}><Icon name="plus"/>创建网络</button>
            </div>
            {onImport && <div>
              <strong>我收到了邀请</strong>
              <p>扫码、从图片识别，或粘贴邀请码。</p>
              <button type="button" className="desk-action hp-secondary" onClick={onImport}><Icon name="ticket"/>扫码加入</button>
            </div>}
          </div>
          {disabled ? <div className="connection-help">
            <p>尚未启用通道。请先启用 Direct，保存并重启后再连接。</p>
            <button type="button" onClick={onChannels}>设置通道</button>
          </div> : <p className="auto-path"><Icon name="links"/>Braid 会从双方可用的通道中自动选路，无需手动选择。</p>}
        </> : <div className="hp-lead"><p>{stale ? '请确认本机 Braid 正在运行，再重新读取设备。' : '正在连接本机服务，请稍候。'}</p>
          {onRefresh && <button className="hp-secondary" onClick={onRefresh}>重新读取</button>}</div>}
      </div> : visible.length===0 ? <div className="desk-welcome desk-empty hp-empty" role="status" aria-live="polite">
        <span className="hp-empty-icon"><Icon name={query ? 'search' : 'links'}/></span>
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
            : activeStateFilter === 'unreachable'
              ? pending > 0
                ? `暂无已确认未连通的设备，另有 ${pending} 台设备状态待加载。`
                : `全部 ${peers.length} 台设备当前均已连通。`
              : pending > 0 && unreachable === 0
                ? `暂无已确认在线的设备，有 ${pending} 台设备状态待加载。`
                : '当前没有可连通的在线设备，可检查对端网络或切换查看全部设备。'}</p>
        <div className="desk-empty-actions hp-empty-actions">
          {query && <button type="button" className="desk-action hp-secondary" onClick={()=>setFilter('')}>清除搜索</button>}
          {activeStateFilter !== 'all' && <button type="button" className="desk-action hp-secondary" onClick={()=>setStateFilter('all')}>查看全部设备</button>}
        </div>
      </div> :
        visible.map(n => {
          const peer = live[n];
          const state = states.get(n) ?? 'stale';
          const addr = peer?.ip ?? saved.get(n)?.ip;
          const note = latestMeta(peer,saved.get(n)).note;
          const up = state === 'online';
          const primary = up ? peer?.links.find(l => l.primary && l.state==='up') : undefined;
          const rtt = primary?.rtt_ms;
          const quality = primary && rtt != null
            ? [pathLabel(primary), primary.relay && !primary.direct_kind ? '中继' : '', primary.loss_rate != null ? '丢包 ' + Math.round(100 * primary.loss_rate) + '%' : ''].filter(Boolean).join(' · ')
            : up ? '等待探测回包' : '';
          const stateLabel = state === 'stale' ? '待确认' : state === 'pending' ? '待加载' : up ? '在线' : '未连通';
          const dotClass = state === 'online' ? 'lit' : state === 'unreachable' ? 'off' : '';
          return <div className="desk-row hp-row" key={n} data-state={state}>
            <button type="button" className="desk-device hp-device" onClick={()=>onPeer(n)}>
              <span className="desk-icon hp-device-icon"><Icon name="monitor"/></span>
              <span className="hp-device-copy">
                <strong>{n}</strong>
                {note && <small>{note}</small>}
                {quality && <small className="hp-quality">{quality}</small>}
              </span>
            </button>
            {addr && <button type="button" className="desk-ip hp-addr" title="复制设备 IP" aria-label={'复制 '+n+' IP '+addr} onClick={()=>onCopy(addr)}><code>{addr}</code><Icon name="copy"/></button>}
            <span className="desk-state hp-state"><i className={dotClass}/><span>{stateLabel}</span></span>
            {onTest && ready && peer ?
              <button type="button" className="desk-rtt quick-test hp-rtt-btn" title="重新测试连通性" aria-label={'测试 ' + n + ' 连通性'}
                onClick={() => onTest(n)}>{rtt != null ? Math.round(rtt)+' ms' : '测试'} <Icon name="links"/></button>
              : <span className="desk-rtt hp-rtt-value">{rtt!=null ? Math.round(rtt)+' ms':'—'}</span>}
            <button type="button" className="desk-open hp-open" title="设备详情" aria-label={'查看 '+n+' 详情'} onClick={()=>onPeer(n)}><Icon name="chevronRight"/></button>
          </div>;
        })}
    </section>

    {peers.length > 0 && <button type="button" className="desk-exit hp-exit" onClick={onOverview}>
      <span className="desk-icon hp-exit-icon"><Icon name="links"/></span>
      <span className="hp-exit-copy"><strong>出口节点</strong><small>{!ready || !exit ? '出口状态待确认' : !exit.use_node ? (exit.advertise?'本机提供出口':'使用本机网络') :
        [exit.use_node,exit.mode==='proxy'?'应用代理':'系统 IPv4',problem || '前往检测'].join(' · ')}</small></span>
      <span className="hp-exit-action">管理出口</span>
      <span className="hp-exit-chevron"><Icon name="chevronRight"/></span>
    </button>}
  </div>;
}
