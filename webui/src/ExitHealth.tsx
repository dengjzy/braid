import { createContext, useContext, useEffect, useRef, useState } from 'react';
import { Button } from '@ui-sdk/react/button';
import { errorMessage, post, type ExitNodeStatus, type Peer, type Status } from './api';

export function reachable(peer?: Peer) {
  return Boolean(peer?.session_ids?.length && peer.links.some(link => link.primary && link.state === 'up'));
}

export function exitProblem(exit: ExitNodeStatus, peer?: Peer): string | null {
  if (!exit.use_node) return null;
  if (!reachable(peer)) return '出口节点离线或会话未建立';
  if (!peer?.can_exit) return '对端未开放出口';
  if (exit.mode === 'tun') return exit.os_route_active ? null : '系统 IPv4 路由未安装';
  if (exit.proxy_error) return '代理启动异常';
  if (exit.local_proxy_listen === null) return '本地代理已禁用';
  if (!exit.local_proxy_bound) return '未检测到本地监听地址';
  return exit.proxy_active ? null : '代理暂时无法转发';
}

type ProxyState = 'match' | 'other' | 'disabled' | 'unknown';
type SystemProxy = {
  http: ProxyState; https: ProxyState; socks: ProxyState;
  http_port: number | null; https_port: number | null; socks_port: number | null;
  automatic: boolean;
};
type Check = { mode: 'proxy'; bound?: string; system: SystemProxy | null; outcome: 'connected' | 'timeout' | 'rejected' | 'unavailable' }
  | { mode: 'tun'; route_matches: boolean | null };

function systemSummary(system: SystemProxy) {
  const display = (state: ProxyState, port: number | null) => {
    if (state === 'match') return '指向 Braid';
    if (state === 'other') return port ? `指向其他代理（端口 ${port}）` : '指向其他代理';
    return state === 'disabled' ? '未启用' : '未知';
  };
  const http = display(system.http, system.http_port);
  const https = display(system.https, system.https_port);
  return [
    http === https ? `系统 HTTP 和 HTTPS 代理${http}` : `系统 HTTP 代理${http}，HTTPS 代理${https}`,
    `SOCKS ${display(system.socks, system.socks_port)}`,
    ...(system.automatic ? ['已启用自动代理，实际路径由规则决定'] : []),
  ].join('。') + '。';
}

const outcomes = {
  connected: '已通过该代理连到 example.com:443。',
  timeout: '代理连接测试超时。请检查对端网络和 DNS。',
  rejected: '出口未能连接测试站点。请检查对端访问权限和 DNS。',
  unavailable: '未收到有效的代理响应。请检查对端代理是否监听。',
};

type Inspection = { key: string; pending?: boolean; error?: string; result?: Check; time?: string };

export function useExitCheck(status: Status | null, busy: boolean, stale: boolean) {
  const exit = status?.exit_node;
  const peer = exit?.use_node ? status?.peers[exit.use_node] : undefined;
  const [state, setState] = useState<Inspection>();
  const request = useRef<AbortController | null>(null);
  // Both panels and the topology share the same observation. Retire it as
  // soon as the path, session or effective configuration changes.
  const key = !busy && !stale && exit?.use_node && !exitProblem(exit, peer)
    ? JSON.stringify([exit, peer?.session_ids, peer?.exit_proxy_port, peer?.exit_cap_updated_ms,
        peer?.links.find(link => link.primary)?.id])
    : '';
  useEffect(() => {
    setState(undefined);
    return () => {
      request.current?.abort();
      request.current = null;
    };
  }, [key]);

  async function check() {
    if (!key || !exit || request.current) return;
    const controller = new AbortController();
    request.current = controller;
    const { signal } = controller;
    setState({ key, pending: true });
    try {
      const result = await post<Check>('/api/exit-node/check', { peer: exit.use_node, mode: exit.mode }, { signal });
      if (signal.aborted) return;
      if (result.mode !== exit.mode || (result.mode === 'proxy' && result.bound && result.bound !== exit.local_proxy_bound)) {
        throw new Error('出网方式或代理端口已变化，请重新检测');
      }
      setState({ key, result, time: new Date().toLocaleTimeString('zh-CN', { hour12: false }) });
    } catch (error) {
      if (!signal.aborted) setState({ key, error: errorMessage(error) });
    } finally {
      if (request.current === controller) request.current = null;
    }
  }
  const current = key && state?.key === key ? state : undefined;
  const result = current?.result;
  let warning: string | null = null;
  if (stale) warning = '状态已过期';
  else if (current?.error) warning = '检测失败';
  else if (result?.mode === 'tun' && result.route_matches !== true) {
    warning = result.route_matches === false ? '测试路由未走出口' : '路由无法确认';
  } else if (result?.mode === 'proxy' && result.outcome !== 'connected') {
    warning = '代理出网测试失败';
  }
  // Other proxy settings may bypass a working listener. Keep the explicit
  // app path visible in the topology in this case.
  const system = result?.mode === 'proxy' ? result.system : null;
  const mismatch = system && [system.http, system.https, system.socks].includes('other');
  return { ...current, stale, check, warning, mismatch };
}

export const ExitCheckContext = createContext<ReturnType<typeof useExitCheck> | null>(null);
export const useInspection = () => useContext(ExitCheckContext);

export function ExitHealth({ exit, peer, busy }: { exit: ExitNodeStatus; peer?: Peer; busy: boolean }) {
  const inspection = useInspection();
  const problem = exitProblem(exit, peer);
  if (!exit.use_node || inspection?.stale) return null;
  if (problem) return (
    <span className="exit-warning" role="alert">
      {problem}。{exit.mode === 'tun' && exit.os_route_active
        ? '系统仍装有出口路由。如需停止使用，请切回本机出网。'
        : exit.mode === 'tun' && !exit.tun_name
          ? '当前未启用系统 TUN，无法接管 IPv4 流量。'
          : exit.local_proxy_listen === null && exit.mode === 'proxy'
            ? '重试以开启本地代理。' : '请检查节点或切换出口。'}
    </span>
  );
  if (!inspection) return null;
  const { pending, error, result, time, check, warning, mismatch } = inspection;
  const proxy = exit.mode === 'proxy';
  const description = proxy ? '通过此代理连接 example.com:443，并检查系统代理设置' : '查询前往 1.1.1.1 的 IPv4 路由，不发送网络请求';
  const failed = Boolean(result && (result.mode === 'proxy' ? result.outcome !== 'connected' : result.route_matches !== true));
  const verdict = !result ? null
    : result.mode === 'proxy'
      ? (result.outcome === 'connected' ? '代理路径检测通过' : '代理路径检测未通过')
      : (result.route_matches === true ? 'IPv4 路由匹配'
        : result.route_matches === false ? 'IPv4 路由不匹配' : 'IPv4 路由未确认');
  const next = result
    ? result.mode === 'proxy'
      ? (result.outcome === 'timeout' ? '确认节点在线后重试；若仍超时，请检查对端网络、防火墙和 DNS。'
        : result.outcome === 'rejected' ? '确认对端可访问目标站点并检查 DNS，然后重试。'
        : result.outcome === 'unavailable' ? '确认对端出口代理已监听后重试。'
        : mismatch ? '在需要使用出口的应用内指定代理地址；如需系统全局代理，请另行调整系统代理设置。'
        : null)
      : (result.route_matches === true ? null
        : result.route_matches === false ? '检查其他 VPN、虚拟网卡或更具体的系统路由规则，然后重新检查。'
        : '确认本机系统路由表可读取且 TUN 已启用，然后重新检查。')
    : error ? '确认本机 Braid 服务与出口节点在线，然后重新检测。' : null;
  return <div className="exit-check">
    <Button data-variant="ghost" title={description} data-agent-confirm={description}
      disabled={pending || busy} onClick={() => void check()}>
      {pending ? '检测中…' : proxy ? '检测代理出网' : '检查系统路由'}
    </Button>
    <span className="exit-check-hint">
      <span className="muted">{proxy ? '通过代理测试 example.com:443' : '只查询到 1.1.1.1 的路由'}</span>
      <span className="exit-manual">手动触发 · 仅按需检测</span>
    </span>
    {error && <span className="exit-action-error" role="alert">检测失败，{error}</span>}
    {result && <div className="exit-result" role="status" data-warning={Boolean(warning)}>
      <div className="exit-result-head">
        <span className="muted mono">上次检测 {time}</span>
        <span className="exit-verdict" data-tone={failed ? 'warn' : 'ok'}>{verdict}</span>
      </div>
      {result.mode === 'proxy' ? <>
        <strong>{outcomes[result.outcome]}</strong>{' '}
        {result.system ? <span className={mismatch ? 'exit-system-mismatch' : undefined}>
          {systemSummary(result.system)}
          {mismatch && result.outcome === 'connected' &&
            <>若要让这个应用经过 {exit.use_node}，请在应用内指定 <code>{exit.local_proxy_bound}</code>。</>}
        </span>
          : '当前无法读取系统代理设置，请在应用中核对地址和端口。'}
      </> : <span>
        {result.route_matches === true ? '到 1.1.1.1 的路由经过 Braid。此项仅检查路由，未测试公网连通性。'
          : result.route_matches === false ? '到 1.1.1.1 的路由未经过 Braid。请检查其他 VPN 或路由规则。'
          : '无法读取系统路由，尚不能确认流量路径。'}
      </span>}
      <div className="exit-result-scope">
        {result.mode === 'proxy'
          ? '验证范围：仅本次从本机代理到 example.com:443 的路径；不代表其他应用或全部流量可用，也不代表公网出口 IP 已改变。'
          : '验证范围：仅本机前往 1.1.1.1 的 IPv4 路由；不代表公网可达，也不代表公网出口 IP 已改变。'}
      </div>
      {next && <div className="exit-next">下一步：{next}</div>}
    </div>}
    {error && next && <span className="exit-next">下一步：{next}</span>}
  </div>;
}
