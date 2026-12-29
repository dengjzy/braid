import { useEffect, useRef, useState } from 'react';
import { Tabs, TabsList, TabsPanel, TabsTab } from '@ui-sdk/react/tabs';
import {
  addressOf, api, driverLabel, driverOf, errorMessage, fmtMs, fmtPct, historyKey,
  allSleeping, latestMeta, pathLabel, pingSample, REASONS, sleeping, STATES,
  type Config, type Histories, type Link, type Peer, type PingResult, type PingState, type RouterEvent, type Status,
} from './api';
import { reachable } from './ExitHealth';
import { connectionAdvice } from './ConnectionHelp';
import { Icon } from './Icons';
import { deviceSystem, PathDiagram } from './PathDiagram';

type Tone = 'ok' | 'warn' | 'bad' | 'primary' | 'quiet';
type Pane = 'paths' | 'diagnostics' | 'activity';

function rank(l: Link) {
  if (l.state === 'up') return l.primary ? 0 : l.backup ? 1 : 2;
  if (l.state === 'suspect') return 3;
  if (l.state === 'down') return 5;
  return 4;
}

// Multiple Direct endpoints are common. Preserve every address, but show one
// measured path per driver in the summary, rather than averaging unrelated RTTs.
export function channels(links: Link[]) {
  const groups = new Map<string, Link[]>();
  for (const link of links) {
    const driver = driverOf(link.id);
    if (!groups.has(driver)) groups.set(driver, []);
    groups.get(driver)!.push(link);
  }
  const compare = (a: Link, b: Link) => rank(a) - rank(b) || a.id.localeCompare(b.id);
  return [...groups.values()].map(rows => rows.sort(compare)).sort((a, b) => compare(a[0], b[0]));
}

function pathStatus(link: Link, connected: boolean): [string,Tone] {
  if (link.state === 'up') {
    if (!connected) return ['等待会话', 'warn'];
    if (link.primary) return ['主路径', 'primary'];
    if (link.backup) return ['备用', 'ok'];
    return ['可用', 'quiet'];
  }
  if (sleeping(link)) return ['休眠', 'quiet'];
  if (link.state === 'down') return ['未连通', 'bad'];
  if (link.state === 'suspect') return ['波动', 'warn'];
  return [STATES[link.state] ?? '待确认', 'quiet'];
}

export function probeSummary(result: PingResult, id: string) {
  const samples = result.rounds.map(round => pingSample(round, id));
  const replies = samples.filter(sample => typeof sample === 'number').length;
  const sent = replies + samples.filter(sample => sample === null).length;
  const skips = [...new Set(samples.filter(s => typeof s === 'string'))];
  const label = sent ? replies + ' / ' + sent : skips.length === 1 ? skips[0] : '未发送';
  return { label, sent, replies, detail: samples.map(s => typeof s === 'number' ? fmtMs(s) : s ?? '超时').join(' · ') };
}

function Samples({ping, id}: {ping?: PingState; id: string}) {
  if (!ping?.result) return <span className="ub-muted">{ping?.pending ? '测试中' : ping?.error ? '失败' : '未测试'}</span>;
  const { label, sent, replies, detail } = probeSummary(ping.result, id);
  const tone: Tone = !sent ? 'quiet' : !replies ? 'bad' : sent > replies ? 'warn' : 'ok';
  return <span title={detail} data-tone={tone}>{label}</span>;
}

function Sparkline({history}: {history?: (number | null)[]}) {
  const points = history?.slice(-40) ?? [];
  const valid = points.filter((n): n is number => n !== null);
  if (valid.length < 2) return null;
  const low = Math.min(...valid);
  const span = Math.max(1, Math.max(...valid) - low);
  const d = points.map((n,i) => n == null ? '' :
    (i && points[i-1] != null ? 'L' : 'M') + (i * 84 / (points.length - 1)) + ' ' + (18 - (n - low) * 14 / span)
  ).join(' ');
  return <svg className="ub-spark" aria-hidden="true" viewBox="0 0 84 22">
    <path d={d} stroke="currentColor" strokeWidth="1.5" fill="none" strokeLinejoin="round" />
  </svg>;
}

function Mark({driver}: {driver: string}) {
  return <span className="ub-mark" aria-hidden="true">
    {driver === 'direct' ? <svg viewBox="0 0 24 24"><path d="M3 8h17l-5-5M21 16H4l5 5" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" fill="none"/></svg>
      : driver === 'netbird' ? <svg viewBox="0 0 24 24"><path d="M1 12L7 4L19 2L15 8L23 7L15 15L7 14L11 20L5 17Z M7 11L17 6L12 11Z" fill="currentColor" fillRule="evenodd"/></svg>
      : driver === 'tailscale' ? <svg viewBox="0 0 24 24">{Array.from({length:9},(_,i)=>
        <circle key={i} cx={5+i%3*7} cy={5+Math.floor(i/3)*7} r="2.35" fill="currentColor" opacity={[3,4,5,7].includes(i)?1:.32}/>)}</svg>
      : driver === 'zerotier' ? <svg viewBox="0 0 24 24"><path d="M4 9L12 4L20 9V16L12 21L4 16Z M4 9L12 14L20 9 M12 14V21" fill="none" stroke="currentColor" strokeWidth="2" strokeLinejoin="round"/></svg>
      : <Icon name="links"/>}
  </span>;
}

function PathRow({rows,peer,connected,histories,ping,expanded,toggle}: {
  rows: Link[]; peer: string; connected:boolean; histories?: Histories; ping?: PingState;
  expanded:boolean; toggle: () => void;
}) {
  const link = rows[0];
  const driver = driverOf(link.id);
  const title = driverLabel(driver);
  const [label, tone] = pathStatus(link, connected);
  const active = link.state === 'up';
  return <div className="ub-channel" data-driver={driver}>
    <button className="ub-link-grid" type="button" aria-expanded={expanded}
      aria-label={title+' · '+rows.length+' 条路径 · '+label} onClick={toggle}>
      <span className="ub-channel-name"><Mark driver={driver}/><span>{title}
        {rows.length>1 && <small> · {rows.length}</small>}</span></span>
      <span className="ub-tag" data-tone={tone}>{label}</span>
      <span className="ub-latency">{active && <Sparkline history={histories?.[historyKey(peer,link.id)]}/>}
        {active ? fmtMs(link.rtt_ms) : '—'}</span>
      <span className="ub-loss">{active ? fmtPct(link.loss_rate) : '—'}</span>
      <span className="ub-replies"><Samples ping={ping} id={link.id}/></span>
      <Icon name={expanded?'chevron':'chevronRight'}/>
    </button>
    {expanded && <div className="ub-addresses">
      {rows.map(item => {
        const [state, color] = pathStatus(item, connected);
        const up = item.state === 'up';
        return <div key={item.id} className="ub-address">
          <div><strong>{pathLabel(item)}</strong><code>{addressOf(item.id)}</code></div>
          <span data-tone={color}>{state}</span>
          <span>延迟 {up ? fmtMs(item.rtt_ms) : '—'} · 丢包 {up ? fmtPct(item.loss_rate) : '—'}</span>
          <span>回包 <Samples ping={ping} id={item.id}/></span>
        </div>;
      })}
      {rows.length > 1 && <small>概览显示首条路径的数据，各地址分别统计。</small>}
    </div>}
  </div>;
}

function Activity({name}: {name: string}) {
  const [events, setEvents] = useState<RouterEvent[]>();
  const [error, setError] = useState('');
  useEffect(() => {
    const request = new AbortController();
    let timer: number;
    const query = new URLSearchParams({peer: name, limit:'30'});
    async function refresh() {
      try {
        const data = await api<RouterEvent[]>('/api/events?' + query, { signal: request.signal });
        if (request.signal.aborted) return;
        setEvents(data.filter(item => item.peer === name));
        setError('');
      } catch (e) {
        if (!request.signal.aborted) setError(errorMessage(e));
      }
      if (!request.signal.aborted) timer = window.setTimeout(refresh, 4000);
    }
    void refresh();
    return () => { request.abort(); window.clearTimeout(timer); };
  }, [name]);
  return <div className="ub-activity">
    {error && <p role="alert">无法刷新路由记录 · {error}</p>}
    {!error && !events?.length && <p>{events ? '这台设备暂无路由切换记录。' : '正在读取路由记录…'}</p>}
    {events?.map((event,i) => <div className="ub-event" key={i}>
      <Icon name="events"/>
      <div><strong>{REASONS[event.reason] ?? event.reason}</strong>
        <p>{event.old_link ?? '无可用路径'} → {event.new_link ?? '无可用路径'}</p></div>
      <time>{new Date(event.timestamp).toLocaleString('zh-CN',{hour12:false})}</time>
    </div>)}
  </div>;
}

interface DetailProps {
  name: string;
  ip?: string;
  status: Status | null;
  config: Config | null;
  stale: boolean;
  histories?: Histories;
  ping?: PingState;
  onCopy: (ip:string)=>void;
  onTest?: (name:string)=>void;
  onPeer: (name:string)=>void;
  onRouting?: (name:string)=>void;
  onChannels?: ()=>void;
  onBack: ()=>void;
}

function Diagnostics({management,peer,groups,connected,ping,onChannels,show}: {
  management: string; peer: Peer; groups: Link[][]; connected:boolean; ping?:PingState;
  onChannels?:()=>void; show:(driver:string)=>void;
}) {
  const failed = groups.filter(group=>group.every(link=>link.state==='down'||link.state==='suspect'));
  const asleep = groups.filter(group=>group.every(sleeping));
  const up = groups.filter(group=>group.some(l=>l.state==='up')).length;
  const pending = groups.length - up - failed.length - asleep.length;
  const summary = [up+' 可用', asleep.length+' 休眠', failed.length+' 异常'];
  if (pending) summary.push(pending+' 待确认');
  const fused = ping?.result && probeSummary(ping.result, 'fused');
  const title = management === '未启用' ? '仅管理模式' : allSleeping(peer) ? '通道按需休眠' : !connected ? '连接尚未建立'
    : fused?.sent && !fused.replies ? '最近的融合测试没有回包'
    : management === '未知' ? '路径已连接，虚拟网卡状态未知'
    : failed.length ? '私网可用，部分通道异常' : '私网路径可用';
  return <div className="ub-diag">
    <h3><Icon name={failed.length||!connected||management==='未启用'?'warning':'pulse'}/>{title}</h3>
    <dl>
      <div><dt>本机虚拟网卡</dt><dd>{management}</dd></div>
      <div><dt>加密会话</dt><dd>{peer.session_ids?.length ? '已建立' : '未建立'}</dd></div>
      <div><dt>通道状态</dt><dd>{summary.join(' · ')}</dd></div>
      <div><dt>融合测试</dt><dd><Samples ping={ping} id="fused"/></dd></div>
    </dl>
    <div className="ub-tools">
      {failed.map(([link])=><button type="button" key={link.id} onClick={()=>show(driverOf(link.id))}>排查 {driverLabel(driverOf(link.id))}</button>)}
      {onChannels && <button type="button" onClick={onChannels}><Icon name="settings"/>通道设置</button>}
    </div>
  </div>;
}

export function DevicePaths({name, ip, status, config, stale, histories, ping, onCopy, onTest, onPeer, onRouting, onChannels, onBack}: DetailProps) {
  const [panel,setPanel] = useState<Pane>('paths');
  const [expanded,setExpanded] = useState('');
  const table = useRef<HTMLDivElement>(null);
  // The list shortcut can start a test while another pane is open.
  useEffect(() => {
    if (ping?.pending) setPanel('paths');
  }, [ping?.pending]);
  const peer = !stale && status && Object.hasOwn(status.peers,name) ? status.peers[name] : undefined;
  const saved = config?.peers.find(p=>p.name===name);
  const local = status?.node ?? config?.node;
  const meta = latestMeta(peer,saved);
  const tags = meta.tags;
  const system = deviceSystem(tags);
  const links = peer?.links ?? [];
  const groups = channels(links);
  const online = reachable(peer);
  const primary = links.find(l=>l.primary && l.state==='up');
  const backup = links.find(l=>l.backup && l.state==='up' && !l.primary);
  const management = !stale && status?.exit_node ? status.exit_node.tun_name || (status.embedded ? '未启用':'未知') : '未知';
  const state = stale || !status ? '待确认' : !peer ? '待加载' : allSleeping(peer) ? '按需休眠'
    : !online && links.some(l=>['pending','handshaking'].includes(l.state)) ? '连接中' : !online ? '未连通'
    : management==='未启用' ? '通道已连接' : management==='未知' ? '路径已连接' : '私网已连接';
  const hint = !stale && status ? connectionAdvice(config,peer,ping) : null;
  function show(driver: string) {
    setExpanded(driver);
    setPanel('paths');
    requestAnimationFrame(()=>{
      const el = [...(table.current?.querySelectorAll<HTMLElement>('.ub-channel') ?? [])].find(row=>row.dataset.driver===driver);
      el?.scrollIntoView({block:'nearest'});
      el?.querySelector('button')?.focus({preventScroll:true});
    });
  }
  const hasIssue = groups.some(group=>group.every(l=>l.state==='down'||l.state==='suspect'));
  return <article className="ub-detail" aria-label={name+' 网络详情'}>
    <button className="ub-back" type="button" onClick={onBack}><Icon name="chevronRight"/>设备列表</button>
    <header className="ub-peer-header">
      <div className="ub-identity">
        <div><h1>{name}</h1><span className="ub-online" data-tone={online?'ok':'quiet'}>{state}</span></div>
        <p>{[system,ip,meta.note].filter(Boolean).join('  ·  ')}</p>
      </div>
      <div className="ub-tools">
        {ip && <button type="button" aria-label={'复制 '+name+' IP '+ip} onClick={()=>onCopy(ip)}><Icon name="copy"/>复制 IP</button>}
        {peer && onTest && <button className="ub-solid" type="button" disabled={ping?.pending}
          onClick={()=>{setPanel('paths');onTest(name);}}><Icon name="pulse"/>{ping?.pending?'测试中…':ping?.result?'重新测试':'测试连接'}</button>}
        <button type="button" aria-label={'查看 '+name+' 详情'} title="设备详情与管理" onClick={()=>onPeer(name)}><Icon name="settings"/></button>
      </div>
    </header>
    {local && <PathDiagram local={local} remote={name} localTags={latestMeta(status,config).tags} remoteTags={tags}
      primary={primary} backup={backup} stale={stale || !status || !peer} online={online}
      onLink={id=>show(driverOf(id))} onRouting={()=>onRouting ? onRouting(name) : onPeer(name)}/>}
    {hint && <div className="connection-help">
      <div><strong>{online ? '上次连接测试' : allSleeping(peer) ? '按需休眠' : (saved?'已保存 ':'')+name+' · 等待连接'}</strong><p>{hint}</p></div>
      {onChannels && <button type="button" onClick={onChannels}>检查通道</button>}
    </div>}
    <Tabs value={panel} onValueChange={value=>{if(value)setPanel(value as Pane);}} className="ub-panes">
      <div className="ub-pane-title">
        <TabsList aria-label="设备信息">
          <TabsTab value="paths">连接路径</TabsTab>
          <TabsTab value="diagnostics">网络诊断{hasIssue && <i/>}</TabsTab>
          <TabsTab value="activity">活动记录</TabsTab>
        </TabsList>
        {peer?.session_ids?.length ? <span><Icon name="shield"/>端到端加密</span> : null}
      </div>
      {!peer ? <p className="ub-hint">{stale ? '本机服务失联，实时数据暂不可用。' : '等待读取设备状态。'}</p> : <>
        <TabsPanel value="paths">
          <section aria-label={name+' 连接路径'} className="ub-paths" data-tested={!!ping}>
            {ping && <div className="ub-result" aria-live="polite">
              {ping.error ? '连接测试失败 · '+ping.error : <>融合回包 <Samples ping={ping} id="fused"/></>}
              {ping.result && <small>跳过的轮次不计入丢包</small>}
            </div>}
            {groups.length ? <div ref={table}>
              <div className="ub-link-grid ub-col-title"><span>通道</span><span>状态</span><span className="ub-latency">往返延迟</span><span className="ub-loss">丢包率</span><span className="ub-replies">测试回包</span></div>
              {groups.map(rows=><PathRow key={driverOf(rows[0].id)} rows={rows} peer={name} connected={online}
                histories={histories} ping={ping} expanded={expanded===driverOf(rows[0].id)}
                toggle={()=>setExpanded(expanded===driverOf(rows[0].id)?'':driverOf(rows[0].id))}/>)}
            </div> : <p className="ub-hint">尚未发现连接路径。</p>}
            <p className="ub-hint"><Icon name="info"/>{groups.some(g=>g.length>1)?'点开通道查看各地址的测试回包和状态。':'测试连接会同时探测可用路径，休眠通道会跳过。'}</p>
          </section>
        </TabsPanel>
        <TabsPanel value="diagnostics"><Diagnostics management={management} peer={peer} groups={groups} connected={online} ping={ping} onChannels={onChannels} show={show}/></TabsPanel>
        <TabsPanel value="activity">{panel==='activity' && <Activity name={name}/>}</TabsPanel>
      </>}
    </Tabs>
  </article>;
}
