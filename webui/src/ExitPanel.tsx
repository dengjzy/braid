import { useId, useImperativeHandle, useRef, useState, type Ref } from 'react';
import { Button } from '@ui-sdk/react/button';
import type { ExitMode, ExitNodeEdit, ExitNodeStatus, Peer } from './api';
import { ExitHealth, exitProblem, reachable, useInspection } from './ExitHealth';
import { copySetting, FormError, type SettingsServices, useSave } from './settings-form';
import './exit-panel.css';

const choices = {
  local: { title: '本机出网', hint: '沿用本机网络设置', icon: 'M4 5h16v12H4zM2 20h20M12 17v3' },
  proxy: { title: '指定应用', hint: '仅使用代理的应用', icon: 'M3 4h18v16H3zM3 9h18M7 6.5h.1M11 6.5h.1M8 13l2 2-2 2M13 17h3' },
  tun: { title: '全局 IPv4', hint: '更改系统 IPv4 路由', icon: 'M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0M2 12h20M12 2q-9 10 0 20 9-10 0-20' },
};
type Way = 'local' | ExitMode;
type Draft = { way: Way; node: string; lan: boolean };
export type ExitEditor = { preview: (name: string | null) => void };
type Props = {
  ref?: Ref<ExitEditor>;
  exit: ExitNodeStatus;
  peers: Record<string, Peer>;
  busy: boolean;
  onEdit: (edit: ExitNodeEdit) => Promise<void>;
  toaster: SettingsServices['toaster'];
};

const command = 'braid via -- curl -I --proto-default https example.com';
const defaultListen = '127.0.0.1:7736';

export function ExitPanel(props: Props) {
  // A change made in another tab invalidates the draft. Polling link state must
  // never silently replace a peer the user has already chosen.
  const { use_node, mode, allow_lan, advertise, local_proxy_listen } = props.exit;
  return <Editor key={JSON.stringify([use_node, mode, allow_lan, advertise, local_proxy_listen])} {...props} />;
}

function Editor({ ref, exit, peers, busy, onEdit, toaster }: Props) {
  const id = useId();
  const root = useRef<HTMLElement>(null);
  const save = useSave(toaster);
  const inspection = useInspection();
  const locked = busy || save.pending;
  const current: Way = exit.use_node ? exit.mode : 'local';
  const activePeer = exit.use_node ? peers[exit.use_node] : undefined;
  const problem = exitProblem(exit, activePeer);
  const [draft, setDraft] = useState<Draft>({ way: current, node: exit.use_node ?? '', lan: exit.allow_lan });
  const { way, node, lan } = draft;
  const remote = way !== 'local';
  const changed = current !== way || (remote && node !== exit.use_node) || (way === 'tun' && exit.allow_lan !== lan);
  const enableProxy = way === 'proxy' && exit.local_proxy_listen === null;
  const enabled = (name: string) => peers[name]?.can_exit && reachable(peers[name]);
  const names = Object.keys(peers).filter(name => peers[name].can_exit).sort();
  if (node && !names.includes(node)) names.unshift(node);
  const available = names.filter(enabled);
  const blocked = remote && (inspection?.stale || exit.advertise || !enabled(node) || (way === 'tun' && !exit.tun_name));
  const routeError = exit.os_route_error;
  const retry = !exit.advertise && Boolean(problem || routeError || exit.proxy_error);
  const address = !changed && way === 'proxy' && !problem && !inspection?.stale ? exit.local_proxy_bound : null;
  const warning = inspection?.warning || (problem || routeError ? '请检查' : null)
    || (inspection?.mismatch ? '系统代理指向其他地址' : null);
  const active = inspection?.stale ? '节点状态已过期' : current === 'local'
    ? (routeError && !exit.advertise ? '路由清理异常' : '本机出网')
    : [choices[current].title + ' → ' + exit.use_node,
      warning ?? (current === 'proxy' ? '代理已监听' : '路由已安装')].join(' · ');
  const confirm = way === 'local' ? '停止使用 Braid 出口，保留其他 VPN 和系统代理设置？'
    : way === 'proxy' ? '使用 ' + node + ' 作为指定应用的出口' + (enableProxy ? '，同时开启本地代理' : '') + '？'
    : '将系统 IPv4 路由切换到 ' + node + (lan ? '，允许局域网直连？' : '，不添加局域网直连规则？');
  const selectedPeer = node ? peers[node] : undefined;
  const peerReady = Boolean(node && enabled(node));
  const peerState = !selectedPeer ? '未找到节点信息'
    : !reachable(selectedPeer) ? '当前离线或会话未建立'
    : !selectedPeer.can_exit ? '对端未开放出口'
    : '在线且已开放出口';
  const verifyState = way === 'local' ? null
    : changed || current === 'local' || way !== current ? 'pending'
    : inspection?.stale || problem || inspection?.error || warning ? 'warn'
    : inspection?.result ? 'ok' : 'idle';
  const verification = way === 'local' ? null
    : changed || current === 'local' || way !== current ? '应用后需手动检测'
    : inspection?.stale ? '状态已过期，需刷新'
    : problem ? '出口异常，暂不可检测'
    : inspection?.error ? '手动检测失败，可重试'
    : !inspection?.result ? '尚未手动检测'
    : warning ? '手动检测未通过'
    : inspection.result.mode === 'tun' ? '仅 IPv4 路由匹配'
    : inspection.mismatch ? '仅代理路径通过 · 系统代理不同'
    : '仅代理路径通过';
  const hasErrors = Boolean(routeError || exit.proxy_error);

  function change(next: Draft) {
    save.clearError();
    setDraft(next);
  }
  function select(next: Way) {
    change({ ...draft, way: next, node: node || (available.length === 1 ? available[0] : '') });
  }
  useImperativeHandle(ref, () => ({
    preview(name) {
      if (locked) return;
      const next = name ? 'proxy' : 'local';
      change({ way: next, node: name ?? '', lan: exit.allow_lan });
      root.current?.querySelector<HTMLInputElement>('input[value="' + next + '"]')?.focus({ preventScroll: true });
      root.current?.scrollIntoView?.({ block: 'nearest' });
    },
  }));
  function apply() {
    if (locked || blocked) return;
    const edit: ExitNodeEdit = way === 'local' ? { clear_use_node: true }
      : way === 'tun' ? { use_node: node, mode: 'tun', allow_lan: lan }
      : { use_node: node, mode: 'proxy', ...(enableProxy && { local_proxy_listen: defaultListen }) };
    void save.run(() => onEdit(edit));
  }

  return <section className="egress" ref={root} aria-label="出网方式" aria-busy={locked}>
    <header className="egress-head">
      <h3>出网方式</h3>
      <span role="status" className="egress-current" data-warning={Boolean(warning)}>
        {locked ? '正在应用…' : inspection?.stale ? active : '当前 · ' + active}
      </span>
    </header>
    <div className="egress-choices" role="radiogroup" aria-label="选择出网方式">
      {(Object.keys(choices) as Way[]).map(key => {
        const item = choices[key];
        return <label key={key}>
          <input type="radio" name={id} value={key} aria-label={item.title}
            disabled={locked || (exit.advertise && key !== 'local')} checked={way === key} onChange={() => select(key)} />
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d={item.icon} /></svg>
          <span className="egress-choice-copy">
            <span className="egress-choice-title">
              <strong>{item.title}</strong>
              <em className="egress-card-kind">{key === 'local' ? '本机' : '远程'}</em>
            </span>
            <small>{item.hint}</small>
          </span>
        </label>;
      })}
    </div>
    <div className="egress-scope" data-kind={way === 'local' ? 'local' : 'remote'}>
      <span className="egress-scope-badge">{way === 'local' ? '本机网络' : '远程出口'}</span>
      <span className="egress-scope-copy">
        {way === 'local'
          ? '流量沿本机现有网络发出，不经过远端出口；保留其他 VPN 与系统代理设置。'
          : way === 'proxy'
            ? (node ? `配置为仅让使用下方本地代理的应用经过「${node}」；其他应用仍走本机网络。`
              : '请选择远程节点；配置后仅使用下方本地代理的应用经过远端出口。')
            : (node ? `配置为更改系统 IPv4 路由，经「${node}」出网；IPv6、其他 VPN 和更具体路由保持原样。`
              : '请选择远程节点；配置后仅更改系统 IPv4 路由。')}
      </span>
      {verification && <span className="egress-verify" data-state={verifyState}>{verification}</span>}
    </div>

    {exit.advertise && <div className="egress-service">
      <strong>本机正在提供出口</strong>
      <span>{exit.proxy_active ? '代理端口 ' + exit.exit_proxy_port : '出口代理未监听'} · IPv4 转发{exit.os_route_active ? '已配置' : '未就绪'}</span>
      <span>请先在本机网络设置中关闭出口共享，再选择其他节点。</span>
    </div>}
    {remote && <div className="egress-options">
      <label className="egress-peer">出口节点
        <select aria-label="出口节点" value={node} disabled={locked || exit.advertise || !available.length}
          onChange={event => change({ ...draft, node: event.target.value })}>
          {!node && <option value="" disabled>{available.length ? '请选择节点' : '无可用出口'}</option>}
          {names.map(name => <option key={name} value={name} disabled={!enabled(name)}>
            {name}{enabled(name) ? '' : !reachable(peers[name]) ? '（离线）' : '（未开放出口）'}
          </option>)}
        </select>
      </label>
      {way === 'tun' && <label className="egress-lan">
        <input type="checkbox" checked={lan} disabled={locked || !exit.tun_name}
          onChange={event => change({ ...draft, lan: event.target.checked })} />
        允许局域网直连
      </label>}
      {address && (
        <div className="egress-address">
          <span>HTTP / SOCKS5</span><code>{address}</code>
          <Button data-variant="ghost" aria-label="复制本地代理地址"
            onClick={() => void copySetting(address, '本地代理地址', toaster)}>复制地址</Button>
        </div>
      )}
    </div>}
    {remote && node && <div className="egress-peer-status" data-ready={peerReady}>
      <span className="egress-peer-state">{peerState}</span>
      {selectedPeer?.ip && <span className="egress-peer-ip mono">{selectedPeer.ip}</span>}
      <span className="egress-peer-current">{!changed && exit.use_node === node ? '当前配置' : '待应用'}</span>
    </div>}

    {remote && !inspection?.stale && <div className="egress-description">
      {way === 'proxy'
        ? <>{address ? '在应用里填入上方地址，或用下方命令启动支持代理的程序。'
          : '启用后，在应用里设置代理，或通过 braid via 启动支持代理的程序。'}其他应用沿用原有网络。</>
        : <>仅影响 IPv4。IPv6 保持原样，其他 VPN 和更具体的路由仍可能优先。</>}
      {enableProxy && <span>应用时将开启本地代理，优先使用 {defaultListen}。</span>}
    </div>}
    {inspection?.stale && <span className="exit-warning" role="alert">暂时无法读取当前路径，恢复后可重新选择出口。</span>}
    {changed && way === 'local' && <div className="egress-description">
      停止使用 Braid 出口，保留其他 VPN 和系统代理设置。已手动填写 Braid 地址的应用需同步取消代理。
    </div>}
    {changed && remote && !enabled(node) && <span className="exit-warning">
      {node ? '所选节点已离线或未开放出口，请重新选择。' : !available.length
        ? '暂无在线出口。请在另一台设备上开放出口并确认两端已连接。' : '请选择一个在线出口。'}
    </span>}
    {changed && way === 'tun' && !exit.tun_name && <span role="alert" className="exit-warning">
      当前未启用系统 TUN，无法接管 IPv4 流量。可先选择指定应用。
    </span>}
    {address && <div className="egress-command">
      <code>{command}</code>
      <Button data-variant="ghost" onClick={() => void copySetting(command, '命令', toaster)}>复制命令</Button>
    </div>}
    {!changed && <ExitHealth exit={exit} peer={activePeer} busy={locked} />}
    <FormError>{routeError && '系统路由：' + routeError}</FormError>
    <FormError>{exit.proxy_error && '本地代理：' + exit.proxy_error}</FormError>
    {hasErrors && <span className="egress-recovery">
      下一步：{routeError && exit.proxy_error ? '确认本机路由权限，并检查代理端口占用后重试。'
        : routeError ? '确认本机具备路由权限后重试。' : '确认代理端口未被占用后重试。'}
    </span>}
    <FormError>{save.error}</FormError>
    {save.error && <span className="egress-recovery">下一步：检查节点是否在线及配置是否可写，然后重试。</span>}
    {(changed || (retry && !blocked)) && <div className="egress-actions">
      <span className="muted">{changed ? '尚未应用' : way === 'local' ? '请重试清理出口设置' : '可重新应用当前设置'}</span>
      {changed && <Button data-variant="ghost" disabled={locked} onClick={() =>
        change({ way: current, node: exit.use_node ?? '', lan: exit.allow_lan })}>取消</Button>}
      <Button data-agent-confirm={confirm} className="primary" disabled={locked || blocked} onClick={apply}>
        {changed ? '应用更改' : '重试'}
      </Button>
    </div>}
  </section>;
}
