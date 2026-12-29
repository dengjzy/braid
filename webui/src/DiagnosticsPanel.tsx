import { useCallback, useEffect, useRef, useState } from 'react';
import { Button } from '@ui-sdk/react/button';
import { api, errorMessage, LABELS, post, REASONS } from './api';
import './diagnostics.css';

const levels = { debug: '采样', info: '信息', warn: '警告', error: '错误' };
type Level = keyof typeof levels;
type Entry = {
  timestamp_ms: number; level: Level; event: string; peer?: number; driver?: string;
  previous_driver?: string; detection_ms?: number; route_gap_ms?: number; reason?: string; retry_secs?: number;
  run?: { id: number; version: number[]; rank: number }; path?: number; previous_path?: number;
  sample?: { online: boolean; tx_bytes: number; rx_bytes: number; dropped: number; errors: number };
};
type Report = {
  schema: number; generated_ms: number; version: string; build_rank: number;
  uptime_secs: number; rss_bytes?: number; peer_count: number; reachable: number;
  checks: { code: string; hint: string; level: Level }[];
  log: { persistent: boolean; write_error: boolean; dropped: number; debug_remaining_secs: number; entries: Entry[] };
};

const names: Record<string, string> = {
  engine_started: '节点已启动', engine_stopped: '节点已停止', engine_failed: '节点异常退出',
  network_changed: '系统网络变化', channel_starting: '通道正在启动', channel_ready: '通道已就绪',
  channel_online: '通道上线', channel_offline: '通道离线', channel_retry: '通道重试',
  channel_stopping: '通道正在停止', channel_sleeping: '通道休眠', channel_isolated: '通道已隔离',
  session_established: '认证会话已建立', route_switched: '路径切换', stun_discovered: '发现 STUN 映射',
  relay_connected: '中继已连接', relay_retry: '中继重连', exit_changed: '出口设置已更新',
  exit_failed: '出口不可用', update_checked: '更新检查完成', update_check_failed: '更新检查失败',
  update_staged: '新版本等待重启', update_failed: '更新失败', update_confirmed: '新版本已确认',
  update_rolled_back: '已回滚更新', debug_enabled: '开始采样', debug_disabled: '停止采样', channel_sample: '通道采样',
};
const hints: Record<string, string> = {
  no_tun: '系统隧道未启用。若要访问虚拟地址，请检查启动方式和网络权限。',
  no_peers: '还没有配对设备。配对后即可验证连接。',
  peers_unreachable: '部分设备暂时不可达。请在节点列表检查对端是否在线。',
  single_path: '有设备只剩一条可用路径。检查其他通道能否作为备用。',
  channel_isolated: '有通道被隔离。请在允许短暂断网时重启 Braid。',
  channel_error: '有通道报告异常。请在通道设置里检查登录状态。',
  exit_failed: '出口异常。请检查所选节点、转发权限和代理端口。',
  journal_incomplete: '磁盘日志可能不完整。请检查剩余空间、目录权限和重复运行的实例。',
};

function bytes(n: number) {
  return n < 1024 ? n + ' B' : n < 1048576 ? (n / 1024).toFixed(1) + ' KiB' : (n / 1048576).toFixed(1) + ' MiB';
}

function describe(entry: Entry) {
  const parts: string[] = [];
  if (entry.event === 'engine_started' && entry.run) {
    parts.push('v' + entry.run.version.join('.') + ' · 构建 ' + entry.run.rank, '启动编号 ' + entry.run.id.toString(16).padStart(8, '0'));
  }
  if (entry.peer !== undefined) parts.push('设备 #' + entry.peer.toString(16).padStart(8, '0'));
  if (entry.event === 'route_switched') {
    const from = entry.previous_driver ? LABELS[entry.previous_driver] : '无路径';
    const to = entry.driver ? LABELS[entry.driver] : '无路径';
    if (from === to && entry.previous_path !== undefined && entry.path !== undefined) {
      parts.push(from + ' #' + entry.previous_path.toString(16) + ' → ' + to + ' #' + entry.path.toString(16));
    } else {
      parts.push(from + ' → ' + to);
    }
  } else if (entry.driver) parts.push(LABELS[entry.driver]);
  if (entry.reason) parts.push(REASONS[entry.reason] ?? entry.reason);
  if (entry.detection_ms !== undefined) parts.push('检测用时 ' + entry.detection_ms + ' ms');
  if (entry.route_gap_ms !== undefined) parts.push('无可用路径 ' + entry.route_gap_ms + ' ms');
  if (entry.retry_secs !== undefined) parts.push(entry.retry_secs + ' 秒后重试');
  if (entry.sample) {
    const s = entry.sample;
    parts.push(s.online ? '在线' : '离线', '发送 ' + bytes(s.tx_bytes), '接收 ' + bytes(s.rx_bytes),
      '丢弃 ' + s.dropped, '错误 ' + s.errors);
  }
  return parts.join('，');
}

function download(report: Report) {
  const url = URL.createObjectURL(new Blob([JSON.stringify(report, null, 2)], { type: 'application/json' }));
  const link = document.createElement('a');
  link.href = url;
  link.download = 'braid-diagnostics-' + report.generated_ms + '.json';
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export function DiagnosticsPanel() {
  const [report, setReport] = useState<Report>();
  const [level, setLevel] = useState<Level | 'all'>('all');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const request = useRef<AbortController | null>(null);

  const refresh = useCallback(async (minutes?: number) => {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    const { signal } = controller;
    setBusy(true);
    try {
      if (minutes !== undefined) await post('/api/logs/debug', { minutes }, { signal });
      const next = await api<Report>('/api/diagnostics', { signal });
      if (next.schema !== 1 || !next.log) throw new Error('请检查本机服务版本');
      if (!signal.aborted) { setReport(next); setError(''); }
    } catch (e) {
      if (!signal.aborted) setError(errorMessage(e));
    } finally {
      if (request.current === controller) { request.current = null; setBusy(false); }
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => {
      if (document.visibilityState === 'visible') void refresh();
    }, 10000);
    return () => { clearInterval(timer); request.current?.abort(); request.current = null; };
  }, [refresh]);

  const log = report?.log;
  const sampling = Boolean(log?.debug_remaining_secs);
  const entries = log?.entries.filter(item => level === 'all' || item.level === level) ?? [];

  return <div className="settings-stack">
    <section className="settings-panel surface support-panel" aria-label="运行诊断">
      <header className="settings-toolbar">
        <h4>运行诊断</h4>
        <div className="actions">
          <Button disabled={busy} onClick={() => void refresh()}>刷新</Button>
          <Button disabled={!report} onClick={() => report && download(report)}
            data-agent-confirm="将当前脱敏诊断报告保存到本机？">导出脱敏报告</Button>
        </div>
      </header>
      {error && <p role="alert" className="settings-error">未能更新诊断信息，请检查服务后重试。{error}</p>}
      {!report && !error && <p role="status">正在读取运行状态…</p>}
      {report && <>
        <div className="support-facts">
          <span>可达设备 <b>{report.reachable}/{report.peer_count}</b></span>
          <span>运行 <b>{Math.floor(report.uptime_secs / 60)} 分钟</b></span>
          {report.rss_bytes != null && <span>内存 <b>{bytes(report.rss_bytes)}</b></span>}
          <span>版本 <b>v{report.version} #{report.build_rank}</b></span>
        </div>
        {report.checks.length ? <ul className="support-checks">
          {report.checks.map(issue => <li key={issue.code} data-level={issue.level}>{hints[issue.code] ?? issue.hint}</li>)}
        </ul> : <p className="muted">本次检查未发现异常。</p>}
        <p className="muted">报告包含连接质量、通道计数和最近 200 条事件。设备代号每次启动都会更换。报告不包含名称、地址、密钥或配置文件，仅保存在本机。</p>
      </>}
    </section>
    {log && <section className="settings-panel surface support-panel" aria-label="事件日志">
      <header className="settings-toolbar">
        <h4>事件日志</h4>
        <div className="actions">
          <select className="support-select" aria-label="日志级别" value={level} onChange={e => setLevel(e.target.value as typeof level)}>
            <option value="all">全部级别</option>
            {Object.entries(levels).map(([key, label]) => <option key={key} value={key}>{label}</option>)}
          </select>
          <Button disabled={busy} onClick={() => void refresh(sampling ? 0 : 10)}>
            {sampling ? '停止采样' : '采样 10 分钟'}
          </Button>
        </div>
      </header>
      <p className="muted" role="status">
        {log.write_error ? '日志写入异常' : log.persistent ? '日志已启用轮转保存' : '日志仅保存在内存中'}。
        {log.dropped > 0 && '未写入 ' + log.dropped + ' 条。'}
        {sampling ? '每 10 秒记录一次通道计数，还剩 ' + Math.ceil(log.debug_remaining_secs / 60) + ' 分钟。' : '临时采样会每 10 秒记录一次通道计数。'}
      </p>
      {entries.length ? <ol className="support-timeline">
        {entries.map((entry, i) => {
          const time = new Date(entry.timestamp_ms);
          const detail = describe(entry);
          return <li key={entry.timestamp_ms + '-' + i} data-level={entry.level}>
            <time dateTime={time.toISOString()} title={time.toLocaleString()}>{time.toLocaleString('zh-CN', {
              month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false,
            })}</time>
            <span className="support-level">{levels[entry.level]}</span>
            <div><strong>{names[entry.event] ?? entry.event}</strong>{detail && <p className="muted">{detail}</p>}</div>
          </li>;
        })}
      </ol> : <p className="muted">没有符合当前级别的事件。</p>}
    </section>}
  </div>;
}
