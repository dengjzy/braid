import { useId } from 'react';
import { driverLabel, fmtMs, pathLabel, type Link } from './api';
import { Icon } from './Icons';
import './path-diagram.css';

interface PathDiagramProps {
  local: string;
  remote: string;
  localTags: string[];
  remoteTags: string[];
  primary?: Link;
  backup?: Link;
  stale: boolean;
  online: boolean;
  onLink: (id: string) => void;
  onRouting: () => void;
}

const systems = new Map([
  ['linux', 'Linux'], ['macos', 'macOS'], ['mac_os', 'macOS'], ['darwin', 'macOS'],
  ['windows', 'Windows'], ['android', 'Android'], ['ios', 'iOS'],
]);

// Tags are optional, user-editable hints. Avoid guessing from a node's name.
export function deviceSystem(tags: readonly string[]): string | undefined {
  const values = new Set(tags.map(tag => tag.trim().replace(/^#/, '').toLowerCase())
    .filter(tag => tag.startsWith('os:')).map(tag => systems.get(tag.slice(3))));
  return values.size === 1 ? values.values().next().value : undefined;
}

export function PathDiagram({
  local, remote, localTags, remoteTags, primary, backup, stale, online, onLink, onRouting,
}: PathDiagramProps) {
  const connected = online && !stale;
  const main = connected && primary?.state === 'up' ? primary : undefined;
  const standby = connected && backup?.state === 'up' && backup.id !== main?.id ? backup : undefined;
  const both = Boolean(main && standby);
  const empty = !main && !standby;
  const emptyLabel = stale ? '状态待更新' : online ? '路径未报告' : '连接待确认';
  const mainPath = both ? 'M0 50 C12 50 12 0 25 0 H75 C88 0 88 50 100 50' : 'M0 50 H100';
  const standbyPath = both ? 'M0 50 C12 50 12 100 25 100 H75 C88 100 88 50 100 50' : 'M0 50 H100';

  return (
    <div className="ub-diagram" role="group" aria-label="设备连接示意图">
      <div className="ub-diagram-stage">
        <div className="ub-diagram-tools">
          <span><Icon name="braid" />{both ? '主备路径' : '连接路径'}</span>
          <button type="button" onClick={onRouting}><Icon name="settings" />选路设置</button>
        </div>
        <Endpoint local name={local} tags={localTags} />
        <div className="ub-diagram-wires" data-dual={both} data-tone={empty ? 'idle' : main ? 'primary' : 'backup'}>
          <svg viewBox="0 0 100 100" preserveAspectRatio="none" fill="none" aria-hidden="true">
            {main && <>
              <path d={mainPath} strokeWidth="8" strokeOpacity=".07" />
              <path d={mainPath} strokeWidth="2.4" />
            </>}
            {standby && <path d={standbyPath} className="ub-diagram-backup" strokeWidth="1.8" strokeDasharray="5 5" />}
            {empty && <path d="M0 50 H100" strokeWidth="1.5" strokeDasharray="5 6" />}
          </svg>
          {main && <RouteBadge link={main} onLink={onLink} />}
          {standby && <RouteBadge backup link={standby} onLink={onLink} />}
          {empty && <span className="ub-diagram-pill">{emptyLabel}</span>}
        </div>
        <Endpoint name={remote} tags={remoteTags} />
      </div>
    </div>
  );
}

function RouteBadge({ link, backup, onLink }: { link: Link; backup?: boolean; onLink: (id: string) => void }) {
  const latency = link.rtt_ms != null && link.rtt_ms >= 0 && Number.isFinite(link.rtt_ms)
    ? fmtMs(link.rtt_ms).replace('.0 ms', ' ms') : null;
  const role = backup ? '备用路径' : '主路径';
  const label = [role, pathLabel(link), latency ?? '暂无延迟数据'].join(' · ');
  return (
    <button type="button" className="ub-diagram-pill" aria-label={label} title={label}
      data-backup={Boolean(backup)} onClick={() => onLink(link.id)}>
      <span>{driverLabel(link.id)}</span>
      {latency && <span>{latency}</span>}
    </button>
  );
}

function Endpoint({ name, tags, local = false }: { name: string; tags: string[]; local?: boolean }) {
  const system = deviceSystem(tags);
  const label = local ? '本机' : system ?? '对端';
  return (
    <div className="ub-diagram-end" data-local={local}>
      <svg viewBox="0 0 152 108" aria-hidden="true" focusable="false">
        {system === 'macOS' ? <Laptop /> : system === 'Android' || system === 'iOS' ? <Phone /> :
          <Monitor warm={system === 'Linux'} />}
      </svg>
      <div>
        <strong title={name} dir="auto">{name}</strong>
        <span>{label}</span>
      </div>
    </div>
  );
}

// Original device artwork shared with the Rune design. Absolute gradients are in the
// same 152 × 108 view box as the paths. Every SVG paint server needs an instance ID.
type LayerProps = {
  stops: [number, string][];
  axis?: [number, number, number, number];
} & ({ d: string } | { rect: [number, number, number, number, number] });

function Layer(props: LayerProps) {
  const id = useId();
  const [x1, y1, x2, y2] = props.axis ?? [0, 0, 0, 1];
  const fill = 'url(#' + id + ')';
  return <>
    <defs>
      <linearGradient id={id} x1={x1} y1={y1} x2={x2} y2={y2}
        gradientUnits={props.axis ? 'userSpaceOnUse' : 'objectBoundingBox'}>
        {props.stops.map(([offset, color]) => <stop key={offset} offset={offset} stopColor={color} />)}
      </linearGradient>
    </defs>
    {'d' in props ? <path d={props.d} fill={fill} /> : <rect fill={fill} x={props.rect[0]} y={props.rect[1]}
      width={props.rect[2]} height={props.rect[3]} rx={props.rect[4]} />}
  </>;
}

function Shadow({ y, radius }: { y: number; radius: number }) {
  const id = useId();
  return <>
    <defs>
      <radialGradient id={id}>
        <stop stopColor="#263c66" />
        <stop offset="1" stopColor="#263c66" stopOpacity="0" />
      </radialGradient>
    </defs>
    <ellipse cx="76" cy={y} rx={radius} ry="8" fill={'url(#' + id + ')'} opacity=".19" />
    <ellipse cx="76" cy={y} rx={radius * .79} ry="3" fill={'url(#' + id + ')'} opacity=".31" />
  </>;
}

function Monitor({ warm }: { warm: boolean }) {
  return <>
    <Shadow y={97} radius={53} />
    <Layer rect={[49, 95, 54, 3, 1.3]}
      stops={[[0, '#a2afc2'], [1, '#65748a']]} />
    <Layer d="M49 96 L55 91 Q56 90 58 90 H94 Q96 90 97 91 L103 96 Z" axis={[49, 96, 103, 96]}
      stops={[[0, '#e2e9f2'], [0.5, '#a0adbe'], [1, '#f5f8fd']]} />
    <Layer d="M66 79 H86 V89 Q86 92 91 94 H61 Q66 92 66 89 Z" axis={[76, 82, 76, 94]}
      stops={[[0, '#5b677b'], [0.45, '#9aa8ba'], [1, '#dfe6ee']]} />
    <Layer rect={[10, 7, 132, 76, 4]}
      stops={[[0, '#9aa9ba'], [1, '#546070']]} />
    <Layer rect={[10.6, 7.7, 130.8, 74.5, 3.5]}
      stops={[[0, '#252f40'], [1, '#101722']]} />
    {warm ? <>
      <Layer rect={[13.4, 10.6, 125.2, 67.8, 1]} axis={[28, 14, 132, 74]}
        stops={[[0, '#ffad56'], [0.4, '#f95e2b'], [1, '#c32655']]} />
      <Layer d="M13.4 30 Q73 18 93 78.4 H14.4 Q13.4 78.4 13.4 77.4 Z"
        stops={[[0, '#ff754d'], [1, '#e4333f']]} />
      <Layer d="M13.4 67 C83 83 82 5 138.6 18 V77.4 Q138.6 78.4 137.6 78.4 H14.4 Q13.4 78.4 13.4 77.4 Z" axis={[112, 16, 93, 78]}
        stops={[[0, '#ff9971'], [0.3, '#db3057'], [1, '#572061']]} />
      <Layer d="M47 78.4 C88 72 100 31 138.6 33 V62 C120 61 101 70 92 78.4 Z"
        stops={[[0, '#fa4660'], [1, '#8e1952']]} />
    </> : <>
      <Layer rect={[13.4, 10.6, 125.2, 67.8, 1]} axis={[22, 6, 113, 70]}
        stops={[[0, '#66b8ff'], [0.46, '#d3f5ff'], [1, '#68c7fd']]} />
      <Layer d="M13.4 21 C45 26 48 66 96 48 Q120 38 138.6 41 V72 H13.4 Z"
        stops={[[0, '#b7f8ff'], [1, '#1d83f5']]} />
      <Layer d="M13.4 58 C83 70 64 12 138.6 20 V72 H13.4 Z" axis={[105, 17, 112, 69]}
        stops={[[0, '#75ebff'], [0.26, '#309eff'], [0.7, '#125bf3'], [1, '#1334bc']]} />
      <Layer d="M13.4 37 C67 22 74 85 138.6 36 V77.4 Q138.6 78.4 137.6 78.4 H14.4 Q13.4 78.4 13.4 77.4 Z" axis={[16, 50, 139, 55]}
        stops={[[0, '#2183ff'], [0.35, '#1647d8'], [0.65, '#72dfff'], [1, '#3e7bfb']]} />
      <Layer d="M13.4 64 C66 91 86 30 138.6 46 V77.4 Q138.6 78.4 137.6 78.4 H14.4 Q13.4 78.4 13.4 77.4 Z" axis={[91, 39, 109, 79]}
        stops={[[0, '#50ecff'], [0.39, '#247bff'], [1, '#1426b4']]} />
      <Layer d="M31 78.4 C72 74 72 43 122 45 C89 47 92 68 78 78.4 Z"
        stops={[[0, '#88ebff'], [1, '#273de8']]} />
    </>}
  </>;
}

function Laptop() {
  return <>
    <Shadow y={96} radius={75} />
    <Layer rect={[17.5, 12, 117, 78.5, 5]}
      stops={[[0, '#8c97aa'], [1, '#576372']]} />
    <Layer rect={[18.2, 12.7, 115.6, 77.1, 4.4]}
      stops={[[0, '#212536'], [1, '#10121c']]} />
    <Layer rect={[21.3, 15.7, 109.4, 70.2, 2]} axis={[38, 15.7, 117, 72]}
      stops={[[0, '#7961f2'], [0.36, '#c997ff'], [0.64, '#ffc3aa'], [1, '#f57571']]} />
    <Layer d="M21.3 44 C66 61 74 37 86 15.7 H116 C97 31 104 67 64 84 H21.3 Z" axis={[70, 19, 94, 70]}
      stops={[[0, '#ffb8cb'], [0.43, '#ff898c'], [1, '#d24783']]} />
    <Layer d="M21.3 23 C54 25 74 78 130.7 46 V83.9 Q130.7 85.9 128.7 85.9 H23.3 Q21.3 85.9 21.3 83.9 Z" axis={[32, 32, 124, 69]}
      stops={[[0, '#b5b7ff'], [0.4, '#7054ff'], [0.7, '#8447dd'], [1, '#43248c']]} />
    <Layer d="M21.3 70 C65 87 88 33 130.7 39 V54 C102 53 92 75 73 85.9 H23.3 Q21.3 85.9 21.3 83.9 Z" axis={[90, 36, 99, 75]}
      stops={[[0, '#ffbdcc'], [0.42, '#de78f1'], [1, '#5d32ca']]} />
    <Layer d="M21.3 56 C44 54 77 97 130.7 65 V83.9 Q130.7 85.9 128.7 85.9 H23.3 Q21.3 85.9 21.3 83.9 Z" axis={[51, 60, 65, 89]}
      stops={[[0, '#9073ff'], [0.48, '#442cc3'], [1, '#181674']]} />
    <rect x="68.5" y="14.7" width="15" height="4" rx="1.4" fill="#171a25" />
    <rect x="75.4" y="16.1" width="1.2" height="1.2" rx="0.6" fill="#404c68" />
    <Layer d="M18 89 H134 L147 92.8 H5 Z"
      stops={[[0, '#8e9aad'], [1, '#f2f6fc']]} />
    <Layer d="M5 92.6 H147 Q146 96.6 138 96.6 H14 Q6 96.6 5 92.6 Z" axis={[5, 92.6, 5, 96.6]}
      stops={[[0, '#e9f1fe'], [0.31, '#b4bfd0'], [1, '#748398']]} />
    <Layer d="M64 92.5 H88 Q87 94.5 85 94.5 H67 Q65 94.5 64 92.5 Z"
      stops={[[0, '#54637b'], [1, '#b4bfd0']]} />
  </>;
}

function Phone() {
  return <>
    <Shadow y={99} radius={39} />
    <rect x="51" y="30" width="1.5" height="17" rx="0.6" fill="#697389" />
    <rect x="99.5" y="37" width="1.5" height="11" rx="0.6" fill="#697389" />
    <Layer rect={[51.8, 3, 48.4, 96, 8.5]}
      stops={[[0, '#9eaabe'], [1, '#526176']]} />
    <rect x="52.6" y="3.8" width="46.8" height="94.4" rx="8" fill="#141925" />
    <Layer rect={[54.7, 5.9, 42.6, 90.2, 6]} axis={[60, 6, 92, 97]}
      stops={[[0, '#428bfc'], [0.41, '#7af5eb'], [1, '#035fb6']]} />
    <Layer d="M54.7 25 Q88 36 97.3 76 V90 Q64 65 54.7 62 Z"
      stops={[[0, '#94ffe5'], [1, '#147fdc']]} />
    <Layer d="M54.7 74 C78 47 62 38 97.3 20 V90.1 Q97.3 96.1 91.3 96.1 H60.7 Q54.7 96.1 54.7 90.1 Z" axis={[61, 52, 95, 72]}
      stops={[[0, '#3cd5dc'], [0.46, '#166af4'], [1, '#243091']]} />
    <Layer d="M54.7 85 Q75 85 97.3 53 V83 Q86 96 64 96 H61 Q54.7 96 54.7 90 Z"
      stops={[[0, '#45a7ff'], [1, '#3124a6']]} />
    <rect x="74.2" y="8" width="3.6" height="3.6" rx="1.8" fill="#10151b" />
    <rect x="68" y="92.6" width="16" height="1.2" rx="0.6" fill="#e8edfe" />
  </>;
}
