import './route-explanation.css';

export type RouteReason =
  | 'no_path'
  | 'no_backup'
  | 'missing_rtt'
  | 'rtt_diff_too_high'
  | 'backup_loss_too_high'
  | 'rate_limit_reached'
  | 'duplicate';

export type RouteExplanationData = {
  online_paths: number;
  primary: string | null;
  /** Candidate only unless duplicate is true. */
  backup: string | null;
  packet_bytes: number;
  duplicate: boolean;
  reason: RouteReason;
  primary_rtt_ms: number | null;
  backup_rtt_ms: number | null;
  rtt_diff_ms: number | null;
  max_rtt_diff_ms: number;
  backup_loss_rate: number | null;
  max_backup_loss_rate: number;
  /** Includes the simulated packet once. Null at or above the limit, or without a path. */
  projected_egress_bytes: number | null;
  rate_limit_bytes_per_sec: number;
};

const reasons: Record<RouteReason, string> = {
  no_path: '没有可用路径',
  no_backup: '没有可用备路',
  missing_rtt: '等待主备路径的延迟数据',
  rtt_diff_too_high: '主备延迟差达到上限',
  backup_loss_too_high: '备路丢包率达到上限',
  rate_limit_reached: '近 1 秒的发送量达到双发上限',
  duplicate: '主路和备路各发一份',
};

function measurement(value: number | null, unit: 'ms' | '%') {
  if (value == null) return '未获取';
  const scaled = unit === '%' ? value * 100 : value;
  const rounded = Number(scaled.toFixed(2));
  return `${rounded === scaled ? '' : '≈ '}${rounded}${unit === '%' ? '%' : ' ms'}`;
}

export function RouteExplanation({ explanation }: { explanation?: RouteExplanationData | null }) {
  if (!explanation) return null;
  const { online_paths, primary, backup, packet_bytes, duplicate, reason } = explanation;
  const { projected_egress_bytes, rate_limit_bytes_per_sec } = explanation;

  return (
    <section className="route-explanation" aria-label="交互包选路">
      <details>
        <summary>
          <span className="route-outcome">
            <span className="muted">交互小包模拟</span>
            <span>
              {primary != null && !duplicate && <>仅走主路，</>}
              <span>{reasons[reason]}</span>
            </span>
          </span>
          <span className="route-toggle">选路依据</span>
        </summary>
        <p className="muted">模拟下一包 · {packet_bytes} 字节 IPv4 交互小包 · 非 SSH 实测</p>
        {primary == null ? <p>当前没有在线主路，模拟包无法发出。</p> : (
          <dl>
            <div><dt>在线路径</dt><dd>{online_paths} 条</dd></div>
            <div>
              <dt>主路</dt>
              <dd><code>{primary}</code> RTT <code>{measurement(explanation.primary_rtt_ms, 'ms')}</code></dd>
            </div>
            {backup != null && <>
              <div>
                <dt>{duplicate ? '备路' : '候选备路'}</dt>
                <dd><code>{backup}</code> RTT <code>{measurement(explanation.backup_rtt_ms, 'ms')}</code></dd>
              </div>
              <div>
                <dt>延迟差（备路减主路）</dt>
                <dd>
                  <code>{measurement(explanation.rtt_diff_ms, 'ms')}</code>
                  <span>需 &lt; {explanation.max_rtt_diff_ms} ms</span>
                </dd>
              </div>
              <div>
                <dt>备路丢包率</dt>
                <dd>
                  <code>{measurement(explanation.backup_loss_rate, '%')}</code>
                  <span>需 &lt; {explanation.max_backup_loss_rate * 100}%</span>
                </dd>
              </div>
            </>}
            <div>
              <dt>近 1 秒发往此节点的总量（含模拟包）</dt>
              <dd>
                <code>{projected_egress_bytes ?? `≥ ${rate_limit_bytes_per_sec}`} B</code>
                <span>需 &lt; {rate_limit_bytes_per_sec} B</span>
              </dd>
            </div>
            <div>
              <dt>统计范围</dt>
              <dd>包含发往此节点的所有流量，双发只计一次。</dd>
            </div>
          </dl>
        )}
      </details>
    </section>
  );
}
