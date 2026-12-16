import { useId, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { Button } from '@ui-sdk/react/button';
import { applyUpdate, configureUpdates, errorMessage, LABELS, scanUpdates } from './api';
import type { AvailableRelease, ComponentKind, ComponentUpdateStatus, UpdateConfigEdit, UpdatesStatus } from './api';
import { Icon } from './Icons';
import { copySetting, submit, TextField, ToggleField } from './settings-form';
import type { SettingsServices } from './settings-form';

type UpdatePanelProps = SettingsServices & {
  updates: UpdatesStatus;
  onUpdatesChange: (updates: UpdatesStatus) => void;
};

type Action = ComponentKind | 'scan' | 'signers' | 'add';

function componentName(component: ComponentKind, embedded?: boolean) {
  if (component === 'core') return embedded ? 'Braid' : '核心程序';
  return LABELS[component];
}

function versionLabel(release: { semver: string; rank: number }) {
  return `v${release.semver} · 等级 ${release.rank}`;
}

function packageSize(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function sources(release: AvailableRelease) {
  return `来源：${release.sources.join(', ') || (release.local_cached ? '本机' : '暂无节点')}`;
}

function ComponentRow({ item, embedded, managed, enabled, busy, applying, feedback, onApply }: {
  item: ComponentUpdateStatus;
  embedded?: boolean;
  managed: boolean;
  enabled: boolean;
  busy: boolean;
  applying: boolean;
  feedback: ReactNode;
  onApply: (release: AvailableRelease) => void;
}) {
  const { component, binary, installed, available } = item;
  const impactId = useId();
  const label = componentName(component, embedded);
  const isCore = component === 'core';
  const restart = managed ? '更新后将请求重启服务' : '更新后需手动重启 Braid';
  const impact = isCore
    ? `${restart}，所有通道的连接都可能短暂中断。`
    : '更新此通道时，使用它的连接可能中断。';
  const warning = available && !available.compatible
    ? available.incompatible_reason || '协议 ABI 不兼容，请先升级核心程序'
    : null;

  return (
    <tr>
      <th scope="row">
        {isCore && !embedded ? '核心程序 · 含 Web 界面' : label}
        {!embedded && binary && <code className="update-binary muted" title={binary}>{binary.split(/[/\\]/).pop()}</code>}
      </th>
      <td className="update-installed" data-label="已安装">
        {installed ? <>
          <span className="tag neutral mono">{versionLabel(installed)}</span>
          <small className="update-hash mono muted" title={`SHA-256 ${installed.sha256}`}>SHA-256 {installed.sha256.slice(0, 8)}</small>
        </> : <span className="muted">未安装</span>}
      </td>
      <td className="update-available" data-label="更新状态">
        {available?.is_upgrade ? (
          <div className="update-offer">
            <strong className="update-version mono">{versionLabel(available)}</strong>
            <span className="muted">{packageSize(available.size)} · {sources(available)}</span>
            {available.notes && <p>{available.notes}</p>}
            <p className="update-warning" id={impactId}><Icon name="warning" />{impact}</p>
            {warning && <p className="update-warning"><Icon name="warning" />{warning}</p>}
            <Button
              key={available.signature}
              className="primary"
              aria-label={`加密更新 ${label}`}
              aria-describedby={impactId}
              data-agent-confirm={`确定加密更新 ${label} 到 v${available.semver}（等级 ${available.rank}）？${impact}`}
              disabled={busy || !enabled || !available.compatible}
              aria-busy={applying}
              onClick={() => onApply(available)}
            >{applying ? '正在更新…' : '加密更新'}</Button>
          </div>
        ) : <span className="muted">{embedded ? '暂无可用更新' : installed ? '已是最新' : '暂无可用包'}</span>}
        {feedback}
      </td>
    </tr>
  );
}

function StagedReleases({ releases, embedded }: { releases: AvailableRelease[]; embedded?: boolean }) {
  if (!releases.length) return null;
  return (
    <section className="settings-panel surface update-panel" aria-label="跨平台分发缓存">
      <h4>跨平台分发缓存</h4>
      <ul className="staged-list">
        {releases.map(release => (
          <li key={release.signature} className="staged-release">
            <div className="staged-heading">
              <strong>{componentName(release.component, embedded)}</strong>
              <span className="tag neutral mono">{release.target}</span>
              <span className={`tag ${release.local_cached ? 'ok' : 'neutral'}`}>{release.local_cached ? '本机已缓存' : '远端节点'}</span>
            </div>
            <div className="staged-meta">
              <span className="mono">{versionLabel(release)}</span>
              <span>{packageSize(release.size)}</span>
              <span>{sources(release)}</span>
            </div>
            {release.notes && <p>{release.notes}</p>}
          </li>
        ))}
      </ul>
    </section>
  );
}

export function UpdatePanel({ updates, onUpdatesChange, refresh, toaster }: UpdatePanelProps) {
  const [keyDraft, setKeyDraft] = useState('');
  const [pending, setPending] = useState<Action | null>(null);
  const [feedback, setFeedback] = useState<{ action: Action; message: string; error?: boolean } | null>(null);
  const lock = useRef(false);
  const busy = pending !== null;
  const key = keyDraft.trim();
  const packArgs = updates.embedded
    ? `core --binary ./bin/braid${updates.target.startsWith('windows-') ? '.exe' : ''} --target ${updates.target}`
    : '<core|tailscale|netbird|easytier|zerotier|vnt> --binary <path>';

  async function run(action: Action, operation: () => Promise<string>, refreshAfter = false) {
    if (lock.current) return;
    lock.current = true;
    setPending(action);
    setFeedback(null);
    try {
      const message = await operation();
      setFeedback({ action, message });
      if (refreshAfter) await refresh();
    } catch (error) {
      setFeedback({ action, message: errorMessage(error), error: true });
    } finally {
      lock.current = false;
      setPending(null);
    }
  }

  function responseFor(action: Action) {
    if (feedback?.action !== action) return null;
    return <p className={`update-feedback ${feedback.error ? 'settings-error' : 'muted'}`} role={feedback.error ? 'alert' : 'status'}>{feedback.message}</p>;
  }

  function apply(release: AvailableRelease) {
    void run(release.component, async () => {
      const result = await applyUpdate(release.component, release.sha256);
      if (updates.embedded) return result.restart_triggered
        ? '已请求重启服务。重启后请刷新页面，核对 Braid 版本和链路状态。'
        : '更新已安装，请手动重启 Braid 使更新生效。';
      if (result.restart_triggered) return '核心程序已替换，服务正在重启，数秒后请刷新页面';
      if (result.hot_reloaded) return '通道已重新加载，请在「网络」的「连接质量」中检查连接状态。';
      if (result.restart_required) return '已替换完成，请重启 braid 进程生效';
      return '组件已替换完成';
    }, true);
  }

  function saveConfig(action: 'signers' | 'add', edit: UpdateConfigEdit, message: string) {
    void run(action, async () => {
      const result = await configureUpdates(edit);
      onUpdatesChange(result.updates);
      if (action === 'add') setKeyDraft(current => current.trim() === key ? '' : current);
      return message;
    });
  }

  return (
    <div className="settings-stack">
      <section className="settings-panel surface update-panel" aria-label="本机组件与加密更新">
        <header className="settings-toolbar">
          <h4>本机组件与加密更新</h4>
          <Button aria-label="扫描本地缓存" disabled={busy} aria-busy={pending === 'scan'} onClick={() => {
            void run('scan', async () => {
              const result = await scanUpdates();
              onUpdatesChange(result.updates);
              return '本地缓存扫描完成';
            });
          }}>{pending === 'scan' ? '正在扫描…' : '扫描本地缓存'}</Button>
        </header>
        <div className="update-meta">
          <code>{updates.target}</code>
          <span>内网端口 {updates.serve_port}</span>
          <span className={`state-pill ${updates.serve_error ? 'warn' : updates.serve_active ? 'ok' : 'neutral'}`}>
            {updates.serve_error ? '分发异常' : updates.serve_active ? '分发中' : '已停用'}
          </span>
        </div>
        {updates.embedded && <p className="muted">通道和 Web 界面随 Braid 一起更新，重启后生效。</p>}
        {updates.serve_error && <p className="update-warning" role="status"><Icon name="warning" />{updates.serve_error}</p>}
        {updates.pending_core_upgrade && <p className="update-warning" role="status"><Icon name="warning" />核心程序已替换，正在等待新版本启动确认。</p>}
        {responseFor('scan')}
        <table className="update-table" aria-label="本机组件版本">
          <thead><tr><th scope="col">组件</th><th scope="col">已安装</th><th scope="col">更新状态</th></tr></thead>
          <tbody>{updates.components.map(item => (
            <ComponentRow key={item.component} item={item} embedded={updates.embedded} enabled={updates.enabled} managed={updates.managed}
              busy={busy} applying={pending === item.component} feedback={responseFor(item.component)} onApply={apply} />
          ))}</tbody>
        </table>
      </section>

      <section className="settings-panel surface update-panel" aria-label="受信任发布公钥">
        <h4>受信任发布公钥</h4>
        <ToggleField name="updates_enabled" label="启用网内加密更新" checked={updates.enabled} disabled={busy}
          confirm={`确定${updates.enabled ? '停用' : '启用'}网内加密更新并立即生效？`}
          onChange={enabled => saveConfig('signers', { enabled }, enabled ? '已启用网内加密更新' : '已停用网内加密更新')} />
        {updates.trusted_signers.length ? (
          <ul className="signer-list">{updates.trusted_signers.map(signer => (
            <li key={signer} className="signer-row">
              <code title={signer}>{signer}</code>
              <div className="actions">
                <Button className="icon-button" aria-label={`复制发布公钥 ${signer}`} title="复制发布公钥"
                  onClick={() => copySetting(signer, '发布公钥', toaster)}><Icon name="copy" /></Button>
                <Button data-variant="ghost" aria-label={`移除发布公钥 ${signer}`} disabled={busy}
                  data-agent-confirm={`确定移除发布公钥 ${signer}？本机将停止信任此公钥签名的更新。`}
                  onClick={() => saveConfig('signers', { trusted_signers: updates.trusted_signers.filter(value => value !== signer) }, '已移除发布公钥')}
                >移除</Button>
              </div>
            </li>
          ))}</ul>
        ) : <p className="muted">尚未配置发布公钥。添加你的发布公钥后，本机才会接收并验证网内加密更新。</p>}
        {responseFor('signers')}
        <form className="signer-form" onSubmit={event => submit(event, () => {
          if (key) saveConfig('add', { trusted_signers: [...updates.trusted_signers, key] }, '已添加发布公钥');
        })}>
          <TextField label="发布公钥" name="release_pubkey" value={keyDraft} placeholder="ed25519:…" required
            onChange={value => {
              setKeyDraft(value);
              if (feedback?.action === 'add') setFeedback(null);
            }} />
          <Button type="submit" disabled={busy || !key} data-agent-confirm={`确定信任发布公钥 ${key} 并立即生效？`}>
            <Icon name="plus" /><span>添加公钥</span>
          </Button>
        </form>
        {responseFor('add')}
        <pre className="update-cli" aria-label="发布命令"><code>{`braid release keygen --out release.key\nbraid release pack --key release.key --component ${packArgs} --config braid.yaml`}</code></pre>
      </section>

      <StagedReleases releases={updates.staged_releases} embedded={updates.embedded} />
    </div>
  );
}
