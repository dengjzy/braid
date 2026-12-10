export const DRIVERS = ['direct', 'tailscale', 'netbird', 'easytier', 'vnt', 'zerotier'] as const;
export type DriverName = (typeof DRIVERS)[number];

export const LABELS: Record<string, string> = {
  direct: 'Direct',
  tailscale: 'Tailscale',
  netbird: 'NetBird',
  easytier: 'EasyTier',
  vnt: 'VNT',
  zerotier: 'ZeroTier',
};

export const STATES: Record<string, string> = {
  up: '在线',
  suspect: '波动',
  handshaking: '连接中',
  down: '断开',
  idle: '待机',
};

export const REASONS: Record<string, string> = {
  link_available: '已连通',
  better_cost: '切至更优线路',
  probe_timeout: '心跳超时',
  sidecar_offline: '通道离线',
};

export interface Link {
  id: string;
  state: string;
  mode?: string | null;
  rtt_ms?: number | null;
  loss_rate?: number | null;
  jitter_ms?: number | null;
  cost?: number | null;
  relay?: boolean;
  tcp?: boolean;
  primary?: boolean;
  backup?: boolean;
}

export interface Peer {
  ip: string;
  can_exit?: boolean;
  exit_proxy_port?: number;
  exit_cap_updated_ms?: number;
  note?: string | null;
  tags?: string[];
  meta_updated_ms?: number;
  session_ids?: number[] | null;
  links: Link[];
}

export type ExitMode = 'tun' | 'proxy';

export interface ExitNodeConfig {
  advertise: boolean;
  use_node?: string | null;
  mode: ExitMode;
  allow_lan: boolean;
  exit_proxy_port: number;
  local_proxy_listen?: string | null;
}

export interface ExitNodeStatus extends ExitNodeConfig {
  local_proxy_bound?: string | null;
  os_route_active: boolean;
  os_route_error?: string | null;
  proxy_active: boolean;
  proxy_error?: string | null;
}

export interface ExitNodeEdit {
  advertise?: boolean;
  use_node?: string;
  clear_use_node?: boolean;
  mode?: ExitMode;
  allow_lan?: boolean;
  exit_proxy_port?: number;
  local_proxy_listen?: string | null;
}

export function localProxyAddress({
  local_proxy_bound, local_proxy_listen = '127.0.0.1:7736',
}: Pick<ExitNodeStatus, 'local_proxy_bound' | 'local_proxy_listen'>): string | null {
  return local_proxy_bound ?? local_proxy_listen;
}

export interface Status {
  node: string;
  exit_node?: ExitNodeStatus;
  overlay_ip: string;
  note?: string | null;
  tags?: string[];
  meta_updated_ms?: number;
  peers: Record<string, Peer>;
}

export interface Credential {
  name: string;
  present: boolean;
  source: string;
  expiry?: string | null;
}

export interface Driver {
  driver: string;
  enabled: boolean;
  listen_port?: number | null;
  listen?: string | null;
  binary?: string | null;
  credentials: Credential[];
  options?: Record<string, unknown>;
}

export interface Component {
  driver: string;
  binary?: string | null;
  direct_addr?: string | null;
  sidecar?: {
    pid?: number | null;
    start?: { self_underlay_ip?: string | null } | null;
    restart_count?: number;
    restart_delay_ms?: number | null;
    key_expiry?: string | null;
    sha256?: string | null;
    last_error?: string | null;
  } | null;
}

export interface PeerConfig {
  name: string;
  ip: string;
  public_key?: string | null;
  note?: string | null;
  tags?: string[];
  meta_updated_ms?: number;
  static_direct: string[];
  underlay: { driver: string; addresses: string[] }[];
}

export interface MeshConfig {
  sync_metadata: boolean;
  sync_peers: boolean;
}

export interface Config {
  node: string;
  exit_node?: ExitNodeConfig;
  note?: string | null;
  tags?: string[];
  meta_updated_ms?: number;
  public_key?: string | null;
  direct_endpoints?: string[];
  managed: boolean;
  restart_required?: boolean;
  overlay: { cidr: string; ip: string; mtu: number; hosts_sync: boolean; split_dns?: boolean };
  mesh?: MeshConfig;
  drivers: Driver[];
  peers: PeerConfig[];
  routing: {
    hysteresis: number;
    dup_small_bytes: number;
    dup_rate_limit_bytes_per_second: number;
    dup_max_rtt_diff_ms: number;
    prefer: { peer: string; drivers: string[] }[];
  };
  paths: Record<string, string>;
}

export interface RouterEvent {
  timestamp: number | string;
  peer: string;
  old_link?: string | null;
  new_link?: string | null;
  reason: string;
  detection_ms?: number | null;
}

export interface PingResult {
  peer: string;
  rounds: { links: Record<string, number | null>; fused_ms?: number | null }[];
}

export interface PingState {
  pending?: boolean;
  result?: PingResult;
  error?: string;
}

export interface NodeMetaResponse {
  ok: boolean;
  restart_required: boolean;
  synced: boolean;
  node: string;
  note?: string | null;
  tags: string[];
  meta_updated_ms: number;
}

export type Pings = Record<string, PingState>;
export type Histories = Record<string, (number | null)[]>;

export function historyKey(peer: string, link: string): string {
  return JSON.stringify([peer, link]);
}

export function driverOf(id: string): string {
  return id.split('/')[0];
}

export function driverLabel(id: string): string {
  const driver = driverOf(id);
  return LABELS[driver] ?? driver;
}

export function addressOf(id: string): string {
  const slash = id.indexOf('/');
  return slash >= 0 ? id.slice(slash + 1) : id;
}

export function fmtMs(value?: number | null): string {
  return typeof value === 'number' && Number.isFinite(value) ? `${value.toFixed(1)} ms` : '—';
}

export function fmtPct(value?: number | null): string {
  return typeof value === 'number' && Number.isFinite(value) ? `${(value * 100).toFixed(1)}%` : '—';
}

export function latestMeta(
  live?: { note?: string | null; tags?: string[]; meta_updated_ms?: number } | null,
  saved?: { note?: string | null; tags?: string[]; meta_updated_ms?: number } | null,
): { note: string | null; tags: string[] } {
  const liveTs = live?.meta_updated_ms ?? 0;
  const savedTs = saved?.meta_updated_ms ?? 0;
  if (saved && savedTs >= liveTs) {
    return { note: saved.note ?? null, tags: saved.tags ?? [] };
  }
  return { note: live?.note ?? saved?.note ?? null, tags: live?.tags ?? saved?.tags ?? [] };
}

export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export async function api<T = unknown>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, { cache: 'no-store', ...init });
  const data: unknown = await response.json().catch(() => null);
  if (data && typeof data === 'object' && 'error' in data && typeof data.error === 'string') {
    throw new Error(data.error);
  }
  if (!response.ok || data === null) throw new Error(`HTTP ${response.status}`);
  return data as T;
}

export function post<T = unknown>(path: string, body?: unknown, init?: RequestInit): Promise<T> {
  return api<T>(path, {
    ...init,
    method: 'POST',
    ...(body === undefined ? {} : {
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    }),
  });
}

export function put<T = unknown>(path: string, body?: unknown, init?: RequestInit): Promise<T> {
  return api<T>(path, {
    ...init,
    method: 'PUT',
    ...(body === undefined ? {} : {
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    }),
  });
}

export async function copyText(text: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
    return;
  } catch {
    const focused = document.activeElement;
    const parent = focused?.closest('[role="dialog"], [role="alertdialog"]') ?? document.body;
    const field = document.createElement('textarea');
    field.value = text;
    field.readOnly = true;
    field.setAttribute('aria-label', '复制内容');
    field.style.cssText = 'position:fixed;inset:0 auto auto 0;opacity:0;pointer-events:none';
    parent.append(field);
    try {
      field.select();
      if (!document.execCommand('copy')) throw new Error('浏览器未允许复制');
    } finally {
      field.remove();
      if (focused instanceof HTMLElement) focused.focus({ preventScroll: true });
    }
  }
}
