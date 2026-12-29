import { useId, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { Button } from '@ui-sdk/react/button';
import { applyUpdate, configureUpdates, errorMessage, scanUpdates } from './api';
import type { AvailableRelease, ComponentKind, ComponentUpdateStatus, UpdateConfigEdit, UpdatesStatus } from './api';
import { Icon } from './Icons';
import { InstallConfirmation, ReleaseSource } from './ReleaseSource';
import { copySetting, submit, TextField, ToggleField } from './settings-form';
import type { SettingsServices } from './settings-form';

type UpdatePanelProps = SettingsServices & {
  updates: UpdatesStatus;
  onUpdatesChange: (updates: UpdatesStatus) => void;
};

type Action = ComponentKind | 'scan' | 'signers' | 'add' | 'feed';

function versionLabel(release: { semver: string; rank: number }) {
  return `v${release.semver} · 等级 ${release.rank}`;
}

function packageSize(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function sources(release: AvailableRelease) {
  const locations = [...release.sources];
  if (release.indexed) locations.push('在线索引');
  return `来源：${locations.join(', ') || (release.local_cached ? '本机' : '暂无节点')}`;
}

function explainUpdate(reason: string) {
  const translations: Record<string, string> = {
    'overlay TUN is inactive': '当前没有虚拟网卡，暂时无法向其他设备分发更新。',
    'release rolled back, waiting for a corrected build': '此版本已回滚，等待新的修复版本。',
    'release not listed in a current verified index': '此版本未列入当前有效的签名索引。',
    'release outside its validity window': '此版本不在有效期内，请检查系统时间或重新检查更新。',
    'release rank already applied': '此版本的发布序号未超过已安装记录。',
    'stop Braid and replace the Windows executable manually': '请退出 Braid，再手动替换 Windows 程序。',
  };
  if (reason.startsWith('release missing enabled channel ')) return '此版本缺少已启用的通道 ' + reason.split(' ').at(-1);
  if (reason.startsWith('requires Braid ')) return '请先升级到 Braid ' + reason.split(' ')[2] + ' 或更高版本。';
  return translations[reason] ?? reason;
}

function ComponentRow({ item, managed, enabled, busy, applying, feedback, onApply }: {
  item: ComponentUpdateStatus;
  managed: boolean;
  enabled: boolean;
  busy: boolean;
  applying: boolean;
  feedback: ReactNode;
  onApply: (release: AvailableRelease) => void;
}) {
  const { installed, available } = item;
  const impactId = useId();
  const label = "Braid";
  const restart = managed ? '更新后将请求重启服务' : '更新后需手动重启 Braid';
  const impact = `${restart}，所有通道的连接都可能短暂中断。`;
  const warning = available && !available.compatible
    ? explainUpdate(available.incompatible_reason || '协议 ABI 不兼容，请先升级核心程序')
    : null;

  return (
    <tr>
      <th scope="row">{label}</th>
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
        ) : <span className="muted">暂无可用更新</span>}
        {feedback}
      </td>
    </tr>
  );
}

function StagedReleases({ releases }: { releases: AvailableRelease[] }) {
  if (!releases.length) return null;
  return (
    <section className="settings-panel surface update-panel" aria-label="跨平台分发缓存">
      <h4>跨平台分发缓存</h4>
      <ul className="staged-list">
        {releases.map(release => (
          <li key={release.signature} className="staged-release">
            <div className="staged-heading">
              <strong>Braid</strong>
              <span className="tag neutral mono">{release.target}</span>
              <span className={`tag ${release.local_cached ? 'ok' : 'neutral'}`}>{release.local_cached ? '本机已缓存' : release.indexed ? '在线索引' : '远端节点'}</span>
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
  const [review, setReview] = useState<AvailableRelease | null>(null);
  const checkLabel = updates.feed_url ? '检查更新' : '扫描本地缓存';
  const [pending, setPending] = useState<Action | null>(null);
  const [feedback, setFeedback] = useState<{ action: Action; message: string; error?: boolean } | null>(null);
  const lock = useRef(false);
  const busy = pending !== null;
  const key = keyDraft.trim();
  const packArgs = `core --binary ./bin/braid${updates.target.startsWith('windows-') ? '.exe' : ''} --target ${updates.target}`;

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
      return result.restart_triggered
        ? '已请求重启服务。重启后请刷新页面，核对 Braid 版本和链路状态。'
        : '更新已安装，请手动重启 Braid 使更新生效。';
    }, true);
  }

  function saveConfig(action: 'signers' | 'add' | 'feed', edit: UpdateConfigEdit, message: string) {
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
          <Button aria-label={checkLabel} disabled={busy || !updates.enabled} aria-busy={pending === 'scan'} onClick={() => {
            void run('scan', async () => {
              const result = await scanUpdates();
              onUpdatesChange(result.updates);
              if (result.updates.feed?.error) return '已扫描本机缓存，在线检查未完成。请查看版本来源。';
              return result.updates.feed_url ? '版本检查完成' : '本地缓存扫描完成';
            });
          }}>{pending === 'scan' ? '正在扫描…' : checkLabel}</Button>
        </header>
        <div className="update-meta">
          <code>{updates.target}</code>
          <span>内网端口 {updates.serve_port}</span>
          <span className={`state-pill ${updates.serve_error ? 'warn' : updates.serve_active ? 'ok' : 'neutral'}`}>
            {updates.serve_error ? '分发异常' : updates.serve_active ? '分发中' : '已停用'}
          </span>
        </div>
        <p className="muted">通道和 Web 界面随 Braid 一起更新，重启后生效。检查更新只会提示新版本，安装前需要确认。</p>
        {updates.serve_error && <p className="update-warning" role="status"><Icon name="warning" />{explainUpdate(updates.serve_error)}</p>}
        {updates.pending_core_upgrade && <p className="update-warning" role="status"><Icon name="warning" />核心程序已替换，正在等待新版本启动确认。</p>}
        {responseFor('scan')}
        <table className="update-table" aria-label="本机组件版本">
          <thead><tr><th scope="col">组件</th><th scope="col">已安装</th><th scope="col">更新状态</th></tr></thead>
          <tbody>{updates.components.map(item => (
            <ComponentRow key={item.component} item={item} enabled={updates.enabled && !updates.pending_core_upgrade} managed={updates.managed}
              busy={busy} applying={pending === item.component} feedback={responseFor(item.component)} onApply={setReview} />
          ))}</tbody>
        </table>
      </section>

      <InstallConfirmation release={review} updates={updates} onChoose={release => {
        setReview(null);
        if (release) apply(release);
      }} />
      <ReleaseSource updates={updates} busy={busy} feedback={responseFor('feed')}
        onSave={edit => saveConfig('feed', edit, '更新设置已保存')} />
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

      <StagedReleases releases={updates.staged_releases} />
    </div>
  );
}
