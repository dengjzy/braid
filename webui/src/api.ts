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
  asleep: '按需休眠',
  sleeping: '按需休眠',
};

export const REASONS: Record<string, string> = {
  link_available: '已连通',
  better_cost: '切至更优线路',
  probe_timeout: '心跳超时',
  sidecar_offline: '通道离线',
  sidecar_sleeping: '通道按需休眠',
};

export const directLabels = {
  lan: '局域网直连', p2p: '公网 P2P', derp: 'DERP 中继', private: '内网直连', tcp_relay: 'TCP 中继',
};

export function pathLabel(link: Link): string {
  return (link.direct_kind && directLabels[link.direct_kind]) || driverLabel(link.id);
}

export interface Link {
  direct_kind?: keyof typeof directLabels;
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
  explanation?: import('./RouteExplanation').RouteExplanationData;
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
  tun_name?: string | null;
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

export interface Status {
  stun_mapped?: boolean;
  node: string;
  embedded?: boolean;
  pid?: number | null;
  rss_bytes?: number | null;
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
  provider_links?: { console: string; docs: string };
  enabled: boolean;
  listen_port?: number | null;
  listen?: string | null;
  binary?: string | null;
  credentials: Credential[];
  options?: Record<string, unknown>;
}

export interface ChannelStats {
  tx_enqueued: number;
  tx_packets: number;
  tx_bytes: number;
  tx_errors: number;
  tx_dropped: number;
  rx_packets: number;
  rx_bytes: number;
  rx_errors: number;
  rx_dropped: number;
  poll_errors: number;
  tx_queue: number;
  rx_queue: number;
  queue_capacity: number;
}

export interface Component {
  driver: string;
  embedded?: boolean;
  online?: boolean | null;
  generation?: number;
  peer_count?: number;
  restart_required?: boolean;
  last_error?: string | null;
  stats?: ChannelStats | null;
  state?: 'disabled' | 'sleeping' | 'starting' | 'running' | 'stopping';
  residency?: string[];
  pinned_by?: string[];
  binary?: string | null;
  direct_addr?: string | null;
  sidecar?: {
    pid?: number | null;
    start?: { self_underlay_ip?: string | null; listen_port?: number | null } | null;
    restart_count?: number;
    restart_delay_ms?: number | null;
    key_expiry?: string | null;
    sha256?: string | null;
    last_error?: string | null;
  } | null;
}

export function componentStatus(live?: Component, enabled = false) {
  const state = live?.state;
  if (live?.restart_required) return { label: '需重启 Braid', tone: 'bad' };
  if (state === 'sleeping') return { label: STATES.sleeping, tone: 'neutral' };
  if (state === 'disabled') return { label: '未开启', tone: 'neutral' };
  if (state === 'stopping') return { label: '停止中', tone: 'warn' };
  if (state === 'running' && live?.online === false) return { label: '运行中 · 离线', tone: 'warn' };
  if (state === 'running') {
    return { label: '运行中', tone: 'ok' };
  }
  if (live?.last_error || live?.sidecar?.last_error) return { label: '启动异常', tone: 'bad' };
  if (state === 'starting') return { label: '启动中', tone: 'warn' };
  return { label: enabled ? '暂无运行信息' : '未开启', tone: 'neutral' };
}

export type ComponentKind = 'core' | 'tailscale' | 'netbird' | 'easytier' | 'zerotier' | 'vnt';

export interface InstalledComponentRecord {
  target: string;
  semver: string;
  rank: number;
  proto_abi: number;
  sha256: string;
  updated_ms: number;
}

export type ReleaseChannel = 'stable' | 'beta' | 'preview';

export interface AvailableRelease {
  indexed?: boolean;
  policy?: { channel: ReleaseChannel; drivers: DriverName[]; minimum_version: string; expires_ms: number; commit?: string };
  component: ComponentKind;
  target: string;
  semver: string;
  rank: number;
  proto_abi: number;
  sha256: string;
  size: number;
  signer_pubkey: string;
  created_ms: number;
  notes?: string | null;
  signature: string;
  sources: string[];
  local_cached: boolean;
  compatible: boolean;
  incompatible_reason?: string | null;
  is_upgrade: boolean;
}

export interface ComponentUpdateStatus {
  component: ComponentKind;
  binary?: string | null;
  installed: InstalledComponentRecord | null;
  available: AvailableRelease | null;
}

export interface UpdateConfig {
  feed_url?: string;
  check_interval_hours?: number;
  download_kib_per_sec?: number;
  channel?: ReleaseChannel;
  enabled: boolean;
  trusted_signers: string[];
  serve_port: number;
  store_dir?: string | null;
}

export type UpdateConfigEdit = Partial<Omit<UpdateConfig, 'store_dir'>>;

export interface UpdatesStatus extends UpdateConfig {
  feed?: {
    state: 'disabled' | 'local' | 'unchecked' | 'cached' | 'verified' | 'failed' | 'expired' | 'untrusted';
    checked_ms: number | null; expires_ms: number | null; sequence: number | null; error: string | null;
  };
  recovery_launcher?: boolean;
  last_upgrade?: { result: string; timestamp_ms: number; semver: string; rank: number; sha256: string; highest_rank: number } | null;
  embedded?: boolean;
  target: string;
  store_dir: string;
  managed: boolean;
  pending_core_upgrade: boolean;
  serve_active: boolean;
  serve_error?: string | null;
  components: ComponentUpdateStatus[];
  staged_releases: AvailableRelease[];
}

export function visibleUpdates(updates: UpdatesStatus): UpdatesStatus {
  return {
    ...updates,
    embedded: true,
    components: updates.components.filter(item => item.component === 'core').map(item => ({
      ...item,
      available: item.available?.component === 'core' ? item.available : null,
    })),
    staged_releases: (updates.staged_releases ?? []).filter(release => release.component === 'core'),
  };
}

export interface ApplyUpdateResult {
  ok: true;
  component: ComponentKind;
  semver: string;
  rank: number;
  hot_reloaded: boolean;
  restart_triggered: boolean;
  restart_required: boolean;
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
  lazy?: { mode: 'off' | 'asymmetric' | 'symmetric' };
  available_drivers?: DriverName[];
  node: string;
  update?: UpdateConfig;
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
  route_gap_ms?: number | null;
}

export interface PingResult {
  peer: string;
  rounds: {
    links: Record<string, number | null>;
    skipped?: Record<string, string>;
    fused_ms?: number | null;
  }[];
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

// Peer names can be reused after a restart, a removal or an address change.
export function samePeerSession(previous: Status | null, next: Status | null, name: string) {
  const a = previous?.peers[name];
  const b = next?.peers[name];
  return !!a && !!b && previous?.pid === next?.pid && previous?.node === next?.node
    && previous?.overlay_ip === next?.overlay_ip && a.ip === b.ip
    && a.session_ids?.[0] === b.session_ids?.[0] && a.session_ids?.[1] === b.session_ids?.[1];
}

export function sleeping(link: Link) {
  return link.state === 'sleeping' || link.state === 'asleep';
}

export function allSleeping(peer?: Peer) {
  return !!peer?.links.length && peer.links.every(sleeping);
}

export function historyKey(peer: string, link: string): string {
  return JSON.stringify([peer, link]);
}

export function driverOf(id: string): string {
  return id.split('/')[0];
}

export function driverLabel(id: string): string {
  if (id.startsWith('direct/derp@')) return directLabels.derp;
  const driver = driverOf(id);
  return LABELS[driver] ?? driver;
}

export function addressOf(id: string): string {
  if (id.startsWith('direct/derp@')) return id.slice('direct/derp@'.length);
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

async function readJson<T>(response: Response): Promise<T> {
  const data: unknown = await response.json().catch(() => null);
  if (data && typeof data === 'object' && 'error' in data && typeof data.error === 'string') {
    throw new Error(data.error);
  }
  if (!response.ok || data === null) throw new Error(`HTTP ${response.status}`);
  return data as T;
}

export async function api<T = unknown>(path: string, init?: RequestInit): Promise<T> {
  return readJson<T>(await fetch(path, { cache: 'no-store', ...init }));
}

export type MembershipMode = 'personal' | 'managed';
export type MembershipRole = 'owner' | 'admin' | 'member';

export const MEMBERSHIP_ROLES: Record<MembershipRole, string> = {
  owner: '所有者',
  admin: '管理员',
  member: '普通成员',
};

export interface MembershipMember {
  name: string;
  ip: string;
  public_key: string;
  role: MembershipRole;
  confirmed?: boolean;
}

export interface Membership {
  mode: MembershipMode;
  role: MembershipRole | null;
  network_id: string | null;
  owner_key: string | null;
  revision: number;
  members: MembershipMember[];
  pending: number;
}

export interface MembershipActionResult extends Membership {
  code?: string;
  submitted?: boolean;
}

export async function getUpdates(init?: RequestInit): Promise<UpdatesStatus | null> {
  const response = await fetch('/api/updates', { cache: 'no-store', ...init });
  if (response.status === 404 || response.status === 405) return null;
  return readJson<UpdatesStatus>(response);
}

export async function getMembership(init?: RequestInit): Promise<Membership | null> {
  const response = await fetch('/api/membership', { cache: 'no-store', ...init });
  if (response.status === 404 || response.status === 405) return null;
  return readJson<Membership>(response);
}

export type MembershipRequest =
  | { action: 'create'; revision: number; expected_members: MembershipMember[] }
  | { action: 'export'; revision: number }
  | { action: 'inspect'; revision: number; code: string }
  | { action: 'import'; revision: number; code: string; owner_key: string }
  | { action: 'add'; revision: number; ticket: string }
  | { action: 'revoke'; revision: number; name: string }
  | { action: 'role'; revision: number; name: string; role: 'admin' | 'member' }
  | { action: 'personal'; revision: number };

export function postMembership(body: MembershipRequest, init?: RequestInit): Promise<MembershipActionResult> {
  return post<MembershipActionResult>('/api/membership', body, init);
}

export function configureUpdates(edit: UpdateConfigEdit) {
  return post<{ ok: true; restart_required: false; updates: UpdatesStatus }>('/api/updates/config', edit);
}

export function scanUpdates() {
  return post<{ ok: true; updates: UpdatesStatus }>('/api/updates/scan', {});
}

export function applyUpdate(component: ComponentKind, sha256: string) {
  return post<ApplyUpdateResult>('/api/updates/apply', { component, sha256 });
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

export function pingSample(round: PingResult['rounds'][number], id: string) {
  const skip = round.skipped?.[id];
  if (skip === 'sleeping') return '休眠跳过';
  if (skip === 'no_session') return '无会话跳过';
  if (skip === 'no_route') return '无可用路径';
  if (skip === 'send_failed') return '本机发送失败';
  if (skip) return '未探测';
  if (id === 'fused') {
    if (round.fused_ms != null) return round.fused_ms;
    if (!Object.hasOwn(round, 'fused_ms') || !Object.keys(round.links).some(link => !round.skipped?.[link])) return '未探测';
    return null;
  }
  return Object.hasOwn(round.links, id) ? round.links[id] : '未探测';
}
