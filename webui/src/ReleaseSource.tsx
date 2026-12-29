import type { ReactNode } from 'react';
import { Button } from '@ui-sdk/react/button';
import {
  AlertDialog, AlertDialogBackdrop, AlertDialogClose, AlertDialogContent,
  AlertDialogDescription, AlertDialogTitle,
} from '@ui-sdk/react/alert-dialog';
import { LABELS } from './api';
import type { AvailableRelease, ReleaseChannel, UpdateConfigEdit, UpdatesStatus } from './api';
import { NumericField, submit, TextField, useDraft } from './settings-form';

const channels = { stable: '稳定版', beta: '测试版', preview: '预览版' };
const sourceStates = {
  disabled: '已停用更新', local: '仅检查本地和已配对设备', unchecked: '尚未检查在线版本',
  cached: '使用上次验证的索引', verified: '在线索引已验证', failed: '检查失败',
  expired: '索引已过期，请重新检查', untrusted: '请先添加受信任的发布公钥',
};
const outcomes: Record<string, string> = {
  image_changed: '程序文件发生变化，已保留异常文件并回滚',
  confirmed: '启动检查通过', boot_limit: '多次启动未确认，已回滚', launch_failed: '启动失败，已回滚',
  health_failed: '连接检查超时，已回滚', transaction_failed: '安装未完成，已回滚', manual_rollback: '已手动回滚',
};

export function ReleaseSource({ updates, busy, onSave, feedback }: {
  updates: UpdatesStatus; busy: boolean; onSave: (edit: UpdateConfigEdit) => void; feedback: ReactNode;
}) {
  const { feed, last_upgrade: previous } = updates;
  const { value, set } = useDraft({
    url: updates.feed_url ?? '', channel: updates.channel ?? 'stable',
    hours: (updates.check_interval_hours ?? 6) as number | null,
    rate: (updates.download_kib_per_sec ?? 0) as number | null,
  });
  if (!feed) return null;
  const valid = value.hours !== null && value.rate !== null && Number.isInteger(value.hours)
    && Number.isInteger(value.rate) && value.hours >= 0 && value.hours <= 168 && value.rate >= 0;

  return <section className="settings-panel surface update-panel" aria-label="版本来源">
    <h4>版本来源</h4>
    <p role="status">
      {sourceStates[feed.state]}
      {feed.sequence != null && '，索引序号 ' + feed.sequence}
      {feed.checked_ms != null && '，最近检查于 ' + new Date(feed.checked_ms).toLocaleString()}
      {feed.expires_ms != null && '，有效期至 ' + new Date(feed.expires_ms).toLocaleString()}
    </p>
    {feed.error && <p role="alert" className="update-warning">在线检查未完成，请核对地址、公钥、时间和索引序号。{feed.error}</p>}
    {previous && <p className={previous.result === 'confirmed' ? 'muted' : 'update-warning'}>
      上次更新 v{previous.semver}（等级 {previous.rank}）{outcomes[previous.result] ?? previous.result}。
      {new Date(previous.timestamp_ms).toLocaleString()}
    </p>}
    <form className="feed-form" onSubmit={event => submit(event, () => {
      if (valid && !busy) onSave({ feed_url: value.url.trim(), channel: value.channel,
        check_interval_hours: value.hours!, download_kib_per_sec: value.rate! });
    })}>
      <TextField name="feed_url" label="签名索引地址" value={value.url} onChange={url => set('url', url)}
        placeholder="使用 HTTPS，地址以 index.json 结尾"
        description="留空时不访问在线源。设置后，只允许安装有效索引列出的版本。请勿填写含口令或令牌的地址。" />
      <div className="feed-fields">
        <label>版本通道
          <select className="support-select" value={value.channel} onChange={e => set('channel', e.target.value as ReleaseChannel)}>
            {Object.entries(channels).map(([key, name]) => <option key={key} value={key}>{name}</option>)}
          </select>
        </label>
        <NumericField name="check_interval_hours" label="检查间隔（小时）" min={0} max={168} step={1}
          value={value.hours} onChange={v => set('hours', v)} description="0 表示仅手动检查" />
        <NumericField name="download_kib_per_sec" label="在线限速（KiB/s）" min={0} max={4294967295} step={1}
          value={value.rate} onChange={v => set('rate', v)} description="0 表示不限速" />
      </div>
      <div className="actions">
        <Button type="submit" disabled={busy || !valid} data-agent-confirm="确认修改更新来源和在线检查设置？">保存更新设置</Button>
      </div>
    </form>
    {feedback}
  </section>;
}

export function InstallConfirmation({ release, updates, onChoose }: {
  release: AvailableRelease | null; updates: UpdatesStatus; onChoose: (release: AvailableRelease | null) => void;
}) {
  const stillValid = updates.enabled && !updates.pending_core_upgrade && updates.components.some(({ available }) =>
    available?.signature === release?.signature && available?.sha256 === release?.sha256 &&
    available?.compatible && available.is_upgrade);
  return <AlertDialog open={release !== null} onOpenChange={(open, details) => {
    if (!open) onChoose(details.returnValue === 'install' && stillValid ? release : null);
  }}>
    <AlertDialogBackdrop />
    <AlertDialogContent className="agent-confirm-dialog release-confirm" data-agent-hidden>
      <AlertDialogTitle>确认安装 Braid 更新</AlertDialogTitle>
      <AlertDialogDescription>
        {updates.managed ? '安装完成后服务将重启。' : '安装完成后需要手动重启。'}
        所有连接都可能短暂中断。远程操作前，请先确认有其他方式可以访问这台设备。
      </AlertDialogDescription>
      {release && <dl>
        <dt>目标版本</dt><dd>v{release.semver}（等级 {release.rank}）</dd>
        <dt>平台</dt><dd>{release.target}</dd>
        <dt>清单来源</dt><dd>{release.indexed ? '签名索引' + (updates.feed?.sequence != null ? ' #' + updates.feed.sequence : '')
          : release.local_cached ? '本机缓存' : '已配对设备'}</dd>
        {release.policy ? <>
          <dt>版本通道</dt><dd>{channels[release.policy.channel]}</dd>
          <dt>包含通道</dt><dd>{release.policy.drivers.map(d => LABELS[d]).join('、')}</dd>
          <dt>最低版本</dt><dd>v{release.policy.minimum_version}</dd>
          <dt>清单有效期</dt><dd>至 {new Date(release.policy.expires_ms).toLocaleString()}</dd>
          {release.policy.commit && <><dt>提交</dt><dd className="mono">{release.policy.commit}</dd></>}
        </> : <><dt>旧版清单</dt><dd>未声明通道组合、最低版本和有效期</dd></>}
        <dt>发布公钥</dt><dd className="update-confirm-hash">{release.signer_pubkey}</dd>
        <dt>SHA-256</dt><dd className="update-confirm-hash">{release.sha256}</dd>
        <dt>恢复入口</dt><dd>{updates.recovery_launcher ? '独立启动检查已启用' : '未检测到独立恢复入口，请保留本机访问方式'}</dd>
      </dl>}
      {!stillValid && release && <p role="alert">版本或配置已变更，请取消并重新检查更新。</p>}
      <div className="dialog-actions">
        <AlertDialogClose>取消</AlertDialogClose>
        <AlertDialogClose value="install" data-variant="solid" disabled={!stillValid}>确认安装</AlertDialogClose>
      </div>
    </AlertDialogContent>
  </AlertDialog>;
}
