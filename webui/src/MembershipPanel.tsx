import { useEffect, useState, type ReactNode } from 'react';
import {
  AlertDialog, AlertDialogBackdrop, AlertDialogClose, AlertDialogContent, AlertDialogDescription, AlertDialogTitle,
} from '@ui-sdk/react/alert-dialog';
import { Button } from '@ui-sdk/react/button';
import { Field, FieldDescription, FieldLabel } from '@ui-sdk/react/field';
import { Textarea } from '@ui-sdk/react/textarea';
import type { Toaster } from '@ui-sdk/react/toast';
import {
  api, copyText, errorMessage, latestMeta, MEMBERSHIP_ROLES, postMembership,
  type Config, type Membership, type MembershipMember, type MembershipRole, type Status,
} from './api';
import { Icon } from './Icons';
import { copySetting, FormError, technicalInput, useSave } from './settings-form';
import './membership.css';

// Display only. The engine independently decodes and validates the original ticket.
function ticketPreview(input: string) {
  const ticket = input.trim();
  if (!ticket.startsWith('braid1:') || ticket.length > 65536) return null;
  try {
    const binary = atob(ticket.slice(7).replace(/-/g, '+').replace(/_/g, '/'));
    const { version, node, overlay_ip, public_key } = JSON.parse(
      new TextDecoder('utf-8', { fatal: true }).decode(Uint8Array.from(binary, c => c.charCodeAt(0))),
    );
    if (version !== 1 || typeof node !== 'string' || typeof overlay_ip !== 'string' || typeof public_key !== 'string') return null;
    return { name: node, ip: overlay_ip, key: public_key };
  } catch {
    return null;
  }
}

export type MembershipIntent = 'create' | 'import' | null;

export interface MembershipPanelProps {
  membership: Membership;
  config: Config;
  status: Status | null;
  onMembershipChange: (next: Membership) => void;
  refresh: () => Promise<void>;
  toaster: Toaster<ReactNode>;
  initialAction?: MembershipIntent;
  onClearInitialAction?: () => void;
  onEditMeta: (name: string) => void;
}

function roleTone(role: MembershipRole): 'accent' | 'ok' | 'neutral' {
  if (role === 'owner') return 'accent';
  if (role === 'admin') return 'ok';
  return 'neutral';
}

function isLocalMember(member: MembershipMember, localName: string, localKey?: string | null) {
  return (Boolean(localKey) && member.public_key === localKey) || member.name === localName;
}

export function MembershipPanel({
  membership, config, status, onMembershipChange, refresh, toaster,
  initialAction, onClearInitialAction, onEditMeta,
}: MembershipPanelProps) {
  const localName = status?.node ?? config.node;
  const localKey = config.public_key;
  const isManaged = membership.mode === 'managed';
  const isOwner = isManaged && membership.role === 'owner';
  const isAdmin = isManaged && membership.role === 'admin';
  const canManage = isOwner || isAdmin;

  const [panel, setPanel] = useState<'create' | 'import' | null>(null);
  const [createConfirmed, setCreateConfirmed] = useState(false);

  const [manifestCode, setManifestCode] = useState('');
  const [inspectPreview, setInspectPreview] = useState<Membership | null>(null);
  const [inspectError, setInspectError] = useState('');
  const [inspecting, setInspecting] = useState(false);
  const [importConfirmed, setImportConfirmed] = useState(false);

  const [localInvite, setLocalInvite] = useState('');
  const [inviteLoading, setInviteLoading] = useState(false);
  const [inviteError, setInviteError] = useState('');

  const [ticket, setTicket] = useState('');
  const [ticketError, setTicketError] = useState('');

  const [exportedCode, setExportedCode] = useState('');
  const [submittedNotice, setSubmittedNotice] = useState('');

  const [revokeTarget, setRevokeTarget] = useState<{ member: MembershipMember; revision: number } | null>(null);
  const [confirmPersonalRevision, setConfirmPersonalRevision] = useState<number | null>(null);

  const action = useSave(toaster);
  const previewed = JSON.stringify(membership.members);
  useEffect(() => { setCreateConfirmed(false); }, [previewed]);
  const candidate = ticketPreview(ticket);

  useEffect(() => {
    setExportedCode('');
  }, [membership.revision]);

  useEffect(() => {
    if (revokeTarget && membership.revision !== revokeTarget.revision) {
      setRevokeTarget(null);
      toaster.info('清单版本已更新', { description: '请核对最新成员列表后再决定是否撤销。' });
    }
    if (confirmPersonalRevision !== null && membership.revision !== confirmPersonalRevision) {
      setConfirmPersonalRevision(null);
      toaster.info('清单版本已更新', { description: '请核对最新网络状态后再确认是否关闭受管模式。' });
    }
  }, [membership.revision, revokeTarget, confirmPersonalRevision, toaster]);

  useEffect(() => {
    if (!initialAction) return;
    if (initialAction === 'create' && !isManaged) {
      setPanel('create');
      setCreateConfirmed(false);
    } else if (initialAction === 'import') {
      setPanel('import');
    }
    onClearInitialAction?.();
  }, [initialAction, isManaged, onClearInitialAction]);

  useEffect(() => {
    if (isManaged && panel === 'create') {
      setPanel(null);
      setCreateConfirmed(false);
    }
  }, [isManaged, panel]);

  function resetImport() {
    setManifestCode('');
    setInspectPreview(null);
    setInspectError('');
    setImportConfirmed(false);
    action.clearError();
  }

  function changeManifestCode(next: string) {
    setManifestCode(next);
    setInspectPreview(null);
    setInspectError('');
    setImportConfirmed(false);
    action.clearError();
  }

  async function fetchLocalInvite() {
    if (inviteLoading) return;
    setInviteLoading(true);
    setInviteError('');
    try {
      const data = await api<{ ticket: string }>('/api/invite');
      if (!data.ticket?.startsWith('braid1:')) throw new Error('未获取到有效的本机邀请码');
      setLocalInvite(data.ticket);
    } catch (cause) {
      setInviteError(errorMessage(cause));
    } finally {
      setInviteLoading(false);
    }
  }

  async function runCreate() {
    if (!createConfirmed) return;
    await action.run(async () => {
      const next = await postMembership({ action: 'create', revision: membership.revision, expected_members: membership.members });
      onMembershipChange(next);
      setPanel(null);
      setCreateConfirmed(false);
      setExportedCode('');
      setSubmittedNotice('');
      await refresh();
      toaster.success('已创建受管网络', {
        description: '本机已设为所有者。请导出签名清单发给现有节点完成首次手工导入。',
      });
    });
  }

  async function runExport() {
    await action.run(async () => {
      const next = await postMembership({ action: 'export', revision: membership.revision });
      onMembershipChange(next);
      if (!next.code) throw new Error('未返回签名网络清单');
      try {
        await copyText(next.code);
        setExportedCode('');
        toaster.success('签名网络清单已复制', {
          description: '请通过可信渠道发给新设备或首次迁移的现有节点导入，勿公开转发。',
        });
      } catch {
        setExportedCode(next.code);
        toaster.info('无法自动复制到剪贴板', {
          description: '请手动复制下方临时显示的签名清单，复制后可点击清除。',
        });
      }
    });
  }

  async function runInspect() {
    const trimmed = manifestCode.trim();
    if (!trimmed) {
      setInspectError('请先粘贴签名网络清单。');
      return;
    }
    setInspecting(true);
    setInspectError('');
    setInspectPreview(null);
    setImportConfirmed(false);
    action.clearError();
    try {
      const preview = await postMembership({
        action: 'inspect',
        revision: membership.revision,
        code: trimmed,
      });
      setInspectPreview(preview);
    } catch (cause) {
      setInspectError(errorMessage(cause).replaceAll(trimmed, '[redacted]'));
    } finally {
      setInspecting(false);
    }
  }

  async function runImport() {
    const trimmed = manifestCode.trim();
    const ownerKey = inspectPreview?.owner_key;
    if (!trimmed || !ownerKey || !importConfirmed) return;
    await action.run(async () => {
      const next = await postMembership({
        action: 'import',
        revision: membership.revision,
        code: trimmed,
        owner_key: ownerKey,
      });
      onMembershipChange(next);
      resetImport();
      setPanel(null);
      setExportedCode('');
      setSubmittedNotice('');
      await refresh();
      toaster.success('已导入签名网络清单', {
        description: '已加入受管网络，后续成员变更将自动同步；离线设备将在重新联网后同步。',
      });
    }, trimmed);
  }

  async function runAddMember() {
    const trimmed = ticket.trim();
    if (!trimmed.startsWith('braid1:')) {
      setTicketError('请粘贴以 braid1: 开头的本机邀请码。');
      return;
    }
    if (!candidate) {
      setTicketError('未能读取设备信息，请重新复制完整邀请码。');
      return;
    }
    setTicketError('');
    await action.run(async () => {
      const next = await postMembership({
        action: 'add',
        revision: membership.revision,
        ticket: trimmed,
      });
      onMembershipChange(next);
      setTicket('');
      setExportedCode('');
      await refresh();
      if (next.submitted) {
        const message = '已向在线所有者提交入网申请，等待所有者签发并同步。';
        setSubmittedNotice(message);
        toaster.info('已提交等待同步', { description: message });
      } else {
        setSubmittedNotice('');
        toaster.success('已批准新设备加入受管网络', {
          description: '请导出签名清单发给新设备完成首次导入；已加入的在线节点会自动同步，离线设备待同步。',
        });
      }
    }, trimmed);
  }

  async function runRoleChange(member: MembershipMember, role: 'admin' | 'member') {
    await action.run(async () => {
      const next = await postMembership({
        action: 'role',
        revision: membership.revision,
        name: member.name,
        role,
      });
      onMembershipChange(next);
      setExportedCode('');
      setSubmittedNotice('');
      await refresh();
      toaster.success(`已将 ${member.name} 设为${MEMBERSHIP_ROLES[role]}`);
    });
  }

  async function runRevoke(target: { member: MembershipMember; revision: number }) {
    if (membership.revision !== target.revision) {
      throw new Error('清单版本已更新，请核对最新成员列表后重试。');
    }
    const next = await postMembership({
      action: 'revoke',
      revision: target.revision,
      name: target.member.name,
    });
    onMembershipChange(next);
    setExportedCode('');
    await refresh();
    if (next.submitted) {
      const message = `已向在线所有者提交撤销 ${target.member.name} 的请求，等待同步。`;
      setSubmittedNotice(message);
      toaster.info('已提交等待同步', { description: message });
    } else {
      setSubmittedNotice('');
      toaster.success(`已从全网撤销成员 ${target.member.name}`, {
        description: '在线节点将同步撤销，离线设备将在重新联网后同步。',
      });
    }
  }

  async function runPersonal(expectedRevision: number) {
    if (membership.revision !== expectedRevision) {
      throw new Error('清单版本已更新，请核对最新网络状态后重试。');
    }
    const next = await postMembership({ action: 'personal', revision: expectedRevision });
    onMembershipChange(next);
    setSubmittedNotice('');
    setExportedCode('');
    await refresh();
    toaster.success('已签发全网关闭受管模式', {
      description: '收到更新的设备将保留当前成员并恢复个人配对，不会回滚到迁移前。',
    });
  }

  const savedByName = new Map(config.peers.map((peer) => [peer.name, peer]));

  return (
    <div className="membership-stack">
      <section className="settings-panel surface membership-card" aria-label="网络模式与成员管理">
        <div className="membership-head">
          <div className="membership-title">
            <span className="membership-icon"><Icon name="shield" /></span>
            <div>
              <div className="membership-badges">
                <h4>{isManaged ? '受管网络' : '个人网络'}</h4>
                {isManaged && membership.role && (
                  <span className={`tag ${roleTone(membership.role)}`}>
                    本机：{MEMBERSHIP_ROLES[membership.role]}
                  </span>
                )}
              </div>
              <p className="muted">
                {isManaged
                  ? '所有者签发成员清单，已加入的设备自动同步。'
                  : '已配对的设备可邀请新成员。要限制批准权限，请创建或加入受管网络。'}
              </p>
            </div>
          </div>

          <div className="actions">
            {!isManaged ? (
              <>
                <Button
                  className="primary"
                  disabled={action.pending}
                  onClick={() => {
                    setPanel(panel === 'create' ? null : 'create');
                    setCreateConfirmed(false);
                    action.clearError();
                  }}
                >
                  创建或迁移为受管网络
                </Button>
                <Button
                  disabled={action.pending}
                  onClick={() => {
                    if (panel === 'import') {
                      setPanel(null);
                      resetImport();
                    } else {
                      setPanel('import');
                    }
                  }}
                >
                  加入受管网络
                </Button>
              </>
            ) : (
              <>
                {canManage && (
                  <Button className="primary" disabled={action.pending} onClick={() => void runExport()}>
                    导出签名清单
                  </Button>
                )}
                <Button
                  disabled={action.pending}
                  onClick={() => {
                    if (panel === 'import') {
                      setPanel(null);
                      resetImport();
                    } else {
                      setPanel('import');
                    }
                  }}
                >
                  导入签名清单
                </Button>
              </>
            )}
          </div>
        </div>

        {isManaged && (
          <dl className="driver-runtime-meta membership-meta">
            <div className="membership-id"><dt>网络 ID</dt><dd className="mono">{membership.network_id || '—'}</dd></div>
            <div><dt>清单版本</dt><dd className="mono">v{membership.revision}</dd></div>

            <div><dt>待确认设备</dt><dd className="mono">{membership.pending} 台</dd></div>
            <div className="membership-key-item">
              <dt>所有者公钥</dt>
              <dd className="mono">{membership.owner_key || '—'}</dd>
            </div>
          </dl>
        )}

        {isManaged && membership.pending > 0 && (
          <div className="membership-notice warn" role="status">
            <Icon name="warning" />
            <span>
              当前有 <strong>{membership.pending}</strong> 台设备尚未确认本版清单（离线或未完成首次导入）。
            </span>
          </div>
        )}

        {submittedNotice && (
          <div className="membership-notice info" role="status">
            <Icon name="info" />
            <span>{submittedNotice}</span>
            <Button data-variant="ghost" aria-label="关闭同步提示" onClick={() => setSubmittedNotice('')}>知道了</Button>
          </div>
        )}

        {exportedCode && (
          <div className="membership-subpanel" role="region" aria-label="签名网络清单临时复制">
            <Field>
              <FieldLabel>已导出的签名网络清单（仅本次内存显示）</FieldLabel>
              <Textarea className="mono" aria-label="已导出的签名网络清单" value={exportedCode} readOnly />
              <FieldDescription>请通过可信渠道发送给目标设备导入，切勿公开转发或长期保存。</FieldDescription>
            </Field>
            <div className="actions">
              <Button onClick={() => void copySetting(exportedCode, '签名网络清单', toaster)}>重试复制</Button>
              <Button data-variant="ghost" onClick={() => setExportedCode('')}>清除显示</Button>
            </div>
          </div>
        )}

        {!isManaged && panel === 'create' && (
          <div className="membership-subpanel" role="region" aria-label="创建或迁移受管网络">
            <div className="membership-subhead">
              <h5>预览现有成员并确认迁移</h5>
              <Button data-variant="ghost" onClick={() => { setPanel(null); setCreateConfirmed(false); }}>取消</Button>
            </div>
            <p className="muted">
              确认后将把本机（<code className="mono">{localName}</code>）设为所有者，并核准以下现有成员纳入受管网络。
              现有节点首次迁移须手工导入你导出的签名清单，完成导入后后续变更将自动同步；离线设备处于待同步状态，不是全网立刻完成。
            </p>
            <div className="table-region" role="region" tabIndex={0} aria-label="迁移成员预览表">
              <table className="data-table">
                <thead>
                  <tr>
                    <th scope="col">成员</th>
                    <th scope="col">迁移后角色</th>
                    <th scope="col">内网 IP</th>
                    <th scope="col">公钥</th>
                  </tr>
                </thead>
                <tbody>
                  {membership.members.map((member) => {
                    const self = isLocalMember(member, localName, localKey);
                    return (
                      <tr key={`${member.name}:${member.public_key}`}>
                        <th scope="row" className="mono">
                          {member.name} {self && <span className="tag neutral">本机</span>}
                        </th>
                        <td>
                          <span className={`tag ${self ? 'accent' : 'neutral'}`}>
                            {self ? '将设为所有者' : '将核准为成员'}
                          </span>
                        </td>
                        <td className="mono">{member.ip}</td>
                        <td className="mono membership-key-cell" title={member.public_key}>{member.public_key}</td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
            <label className="membership-check">
              <input
                type="checkbox"
                checked={createConfirmed}
                disabled={action.pending}
                onChange={(event) => setCreateConfirmed(event.target.checked)}
              />
              <span>我已核对以上现有成员，确认将本机设为所有者并核准现有成员</span>
            </label>
            <FormError>{action.error}</FormError>
            <div className="actions">
              <Button
                className="primary"
                disabled={!createConfirmed || action.pending}
                data-agent-confirm="创建或迁移为受管网络，将本机设为所有者并核准现有成员"
                onClick={() => void runCreate()}
              >
                {action.pending ? '正在创建…' : '确认创建受管网络'}
              </Button>
            </div>
          </div>
        )}

        {panel === 'import' && (
          <div className="membership-subpanel" role="region" aria-label="导入签名网络清单">
            <div className="membership-subhead">
              <h5>导入签名网络清单</h5>
              <Button data-variant="ghost" onClick={() => { setPanel(null); resetImport(); }}>关闭</Button>
            </div>
            <ol className="membership-steps muted">
              <li>新设备先获取本机邀请码（<code>braid1:</code>），交给网络所有者或管理员批准。</li>
              <li>管理员批准后导出签名网络清单并发回；现有节点首次迁移也须手工导入一次。</li>
              <li>在下方粘贴清单，先校验并核对所有者公钥和网络 ID，确认后再导入。加入后后续变更将自动同步。</li>
            </ol>

            {!isManaged && (
              <div className="membership-invite-box">
                <div className="membership-invite-row">
                  <span className="muted">还没有被管理员批准？先获取本机邀请码发给管理员：</span>
                  <Button data-variant="ghost" disabled={inviteLoading} onClick={() => void fetchLocalInvite()}>
                    {inviteLoading ? '获取中…' : localInvite ? '刷新本机邀请码' : '获取本机邀请码'}
                  </Button>
                </div>
                {inviteError && <FormError>{inviteError}</FormError>}
                {localInvite && (
                  <div className="membership-invite-code">
                    <Textarea className="mono" aria-label="待提交的本机邀请码" value={localInvite} readOnly />
                    <div className="actions">
                      <Button onClick={() => void copySetting(localInvite, '本机邀请码', toaster)}>复制本机邀请码</Button>
                      <Button data-variant="ghost" onClick={() => setLocalInvite('')}>隐藏</Button>
                    </div>
                  </div>
                )}
              </div>
            )}

            <Field invalid={Boolean(inspectError)}>
              <FieldLabel>签名网络清单</FieldLabel>
              <Textarea
                {...technicalInput}
                autoComplete="off"
                className="mono"
                aria-label="签名网络清单"
                placeholder="粘贴管理员发来的签名网络清单"
                value={manifestCode}
                onValueChange={changeManifestCode}
                disabled={inspecting || action.pending}
              />
              <FieldDescription>清单仅在本次内存校验和导入，不会持久化或写入日志。</FieldDescription>
            </Field>
            <FormError>{inspectError || action.error}</FormError>

            {inspectPreview && (
              <div className="membership-preview" role="region" aria-label="待核对的目标网络">
                <h6>待核对的目标受管网络</h6>
                <dl className="driver-runtime-meta membership-meta">
                  <div><dt>目标网络 ID</dt><dd className="mono">{inspectPreview.network_id || '—'}</dd></div>
                  <div><dt>清单版本</dt><dd className="mono">v{inspectPreview.revision}</dd></div>
                  <div><dt>成员数</dt><dd className="mono">{inspectPreview.members.length}</dd></div>
                  <div className="membership-key-item">
                    <dt>所有者公钥（请核对完整公钥）</dt>
                    <dd className="mono">{inspectPreview.owner_key || '—'}</dd>
                  </div>
                </dl>
                {inspectPreview.members.length > 0 && (
                  <div className="table-region" role="region" tabIndex={0} aria-label="目标网络成员列表">
                    <table className="data-table">
                      <thead>
                        <tr>
                          <th scope="col">成员</th>
                          <th scope="col">角色</th>
                          <th scope="col">内网 IP</th>
                          <th scope="col">公钥</th>
                        </tr>
                      </thead>
                      <tbody>
                        {inspectPreview.members.map((member) => (
                          <tr key={`${member.name}:${member.public_key}`}>
                            <th scope="row" className="mono">{member.name}</th>
                            <td><span className={`tag ${roleTone(member.role)}`}>{MEMBERSHIP_ROLES[member.role]}</span></td>
                            <td className="mono">{member.ip}</td>
                            <td className="mono membership-key-cell" title={member.public_key}>{member.public_key}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
                {!inspectPreview.owner_key ? (
                  <FormError>目标网络清单缺少所有者公钥，无法导入。</FormError>
                ) : (
                  <label className="membership-check">
                    <input
                      type="checkbox"
                      checked={importConfirmed}
                      disabled={action.pending}
                      onChange={(event) => setImportConfirmed(event.target.checked)}
                    />
                    <span>我已核对以上所有者公钥与网络 ID，确认导入此签名清单</span>
                  </label>
                )}
              </div>
            )}

            <div className="actions">
              <Button disabled={inspecting || action.pending || !manifestCode.trim()} onClick={() => void runInspect()}>
                {inspecting ? '校验中…' : '校验清单'}
              </Button>
              <Button
                className="primary"
                disabled={!inspectPreview?.owner_key || !importConfirmed || inspecting || action.pending}
                data-agent-confirm="导入已核对的签名网络清单并加入受管网络"
                onClick={() => void runImport()}
              >
                {action.pending ? '正在导入…' : '确认导入签名清单'}
              </Button>
            </div>
          </div>
        )}

        {isManaged && !canManage && (
          <div className="membership-notice info" role="status">
            <Icon name="info" />
            <span>当前为普通成员，不能自行批准新设备、调整角色或撤销成员。如需变更，请联系所有者或管理员。</span>
          </div>
        )}

        {isManaged && (
          <div className="membership-members">
            <header className="settings-toolbar">
              <strong>网络成员 · {membership.members.length}</strong>
              {canManage && <Button onClick={() => document.getElementById('membership-ticket')?.focus()}>批准新设备</Button>}
            </header>
            <div className="table-region" role="region" tabIndex={0} aria-label="受管网络成员表">
              <table className="data-table">
                <thead>
                  <tr>
                    <th scope="col">成员 / 备注</th>
                    <th scope="col">角色</th>
                    <th scope="col">内网 IP</th>
                    <th scope="col">公钥</th>
                    <th scope="col">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {membership.members.map((member) => {
                    const self = isLocalMember(member, localName, localKey);
                    const meta = self
                      ? latestMeta(status, config)
                      : latestMeta(status?.peers[member.name], savedByName.get(member.name));
                    const canPromote = isOwner && !self && member.role === 'member';
                    const canDemote = isOwner && !self && member.role === 'admin';
                    const canRevoke = canManage && !self && member.role === 'member';
                    return (
                      <tr key={`${member.name}:${member.public_key}`}>
                        <th scope="row">
                          <div className="mono">
                            {member.name} {self && <span className="tag neutral">本机</span>}
                          </div>
                          {!self && member.confirmed !== undefined && (
                            <small className={member.confirmed ? 'membership-acked' : 'membership-wait'}>
                              {member.confirmed ? '已确认' : '待确认'}
                            </small>
                          )}
                          {meta.note && <small className="muted">{meta.note}</small>}
                          {meta.tags.length > 0 && (
                            <div className="peer-table-tags">
                              {meta.tags.map((tag) => <span key={tag} className="node-tag-chip mono">#{tag}</span>)}
                            </div>
                          )}
                        </th>
                        <td>
                          <span className={`tag ${roleTone(member.role)}`}>{MEMBERSHIP_ROLES[member.role]}</span>
                        </td>
                        <td className="mono">{member.ip}</td>
                        <td className="membership-identity">
                          <details>
                            <summary aria-label={member.name + ' 的完整公钥'}>公钥</summary>
                            <span className="mono">{member.public_key}</span>
                          </details>
                        </td>
                        <td>
                          <div className="actions">
                            <Button
                              data-variant="ghost"
                              aria-label={`编辑成员 ${member.name} 备注`}
                              onClick={() => onEditMeta(member.name)}
                            >
                              备注
                            </Button>
                            {canPromote && (
                              <Button
                                data-variant="ghost"
                                disabled={action.pending}
                                aria-label={`将 ${member.name} 设为管理员`}
                                data-agent-confirm={`将成员 ${member.name} 设为受管网络管理员`}
                                onClick={() => void runRoleChange(member, 'admin')}
                              >
                                设为管理员
                              </Button>
                            )}
                            {canDemote && (
                              <Button
                                data-variant="ghost"
                                disabled={action.pending}
                                aria-label={`将 ${member.name} 降为普通成员`}
                                data-agent-confirm={`将管理员 ${member.name} 降为普通成员`}
                                onClick={() => void runRoleChange(member, 'member')}
                              >
                                降为成员
                              </Button>
                            )}
                            {canRevoke && (
                              <Button
                                data-variant="ghost"
                                className="ops-remove"
                                disabled={action.pending}
                                aria-label={`全网撤销成员 ${member.name}`}
                                onClick={() => setRevokeTarget({ member, revision: membership.revision })}
                              >
                                全网撤销
                              </Button>
                            )}
                          </div>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          </div>
        )}

        {isManaged && canManage && (
          <div className="membership-subpanel" role="region" aria-label="批准新设备加入">
            <h5>批准新设备加入</h5>
            <p className="muted">
              粘贴新设备的邀请码，核对公钥后批准。再导出签名清单，交给对方导入。
              {isAdmin && ' 若所有者在线，管理员提交的变更将转发给在线所有者签发并同步。'}
            </p>
            <Field invalid={Boolean(ticketError)}>
              <FieldLabel>新设备本机邀请码</FieldLabel>
              <Textarea
                {...technicalInput}
                autoComplete="off"
                className="mono"
                id="membership-ticket"
                aria-label="新设备本机邀请码"
                placeholder="braid1:…"
                value={ticket}
                onValueChange={(next) => { setTicket(next); setTicketError(''); action.clearError(); }}
                disabled={action.pending}
              />
            </Field>
            {candidate && (
              <div className="membership-candidate" role="status">
                <strong>{candidate.name} · {candidate.ip}</strong>
                <span className="mono">{candidate.key}</span>
                <span>请通过另一条可信渠道向设备持有人核对完整公钥。</span>
              </div>
            )}
            <FormError>{ticketError || (panel === null ? action.error : '')}</FormError>
            <div className="actions">
              <Button
                className="primary"
                disabled={action.pending || !ticket.trim()}
                data-agent-confirm="批准新设备加入受管网络"
                onClick={() => void runAddMember()}
              >
                {action.pending ? '正在提交…' : '批准加入'}
              </Button>
            </div>
          </div>
        )}

        {isOwner && (
          <div className="setting-row membership-danger-row">
            <div>
              <h4>全网关闭受管模式</h4>
              <p className="muted">保留当前成员，恢复个人配对。此操作影响整个网络。</p>
            </div>
            <Button
              data-variant="ghost"
              className="ops-remove"
              disabled={action.pending}
              onClick={() => setConfirmPersonalRevision(membership.revision)}
            >
              全网关闭受管模式
            </Button>
          </div>
        )}
      </section>

      {revokeTarget && (
        <ConfirmMembershipDialog
          title={`全网撤销成员 ${revokeTarget.member.name}？`}
          description={`确认后将从受管网络全网撤销 ${revokeTarget.member.name}（${revokeTarget.member.ip}）。在线节点将断开会话并移除路由，离线设备处于待同步状态，重新联网后同步生效，不是全网立刻完成。`}
          label={`确认全网撤销 ${revokeTarget.member.name}`}
          confirm={`从受管网络全网撤销成员 ${revokeTarget.member.name}（${revokeTarget.member.ip}）`}
          pendingAnnouncement={`正在撤销成员 ${revokeTarget.member.name}`}
          onClose={() => setRevokeTarget(null)}
          action={() => runRevoke(revokeTarget)}
          toaster={toaster}
        />
      )}

      {confirmPersonalRevision !== null && (
        <ConfirmMembershipDialog
          title="确认全网关闭受管模式？"
          description="该操作将由所有者签发全网关闭受管模式（并非仅本机退出）。所有收到更新的设备都会保留当前成员名单并恢复个人配对，不会回滚到迁移前的配置，且此后不再受所有者/管理员权限约束；离线设备将在重新联网后同步。"
          label="确认全网关闭受管模式"
          confirm="由所有者签发全网关闭受管模式，所有收到更新的设备将保留当前成员并恢复个人配对"
          pendingAnnouncement="正在全网关闭受管模式"
          onClose={() => setConfirmPersonalRevision(null)}
          action={() => runPersonal(confirmPersonalRevision)}
          toaster={toaster}
        />
      )}
    </div>
  );
}

function ConfirmMembershipDialog({
  title, description, label, confirm, pendingAnnouncement, action, onClose, toaster,
}: {
  title: string;
  description: string;
  label: string;
  confirm: string;
  pendingAnnouncement: string;
  action: () => Promise<void>;
  onClose: () => void;
  toaster: Toaster<ReactNode>;
}) {
  const [error, setError] = useState('');
  async function execute() {
    setError('');
    try {
      await action();
    } catch (cause) {
      const message = errorMessage(cause);
      setError(message);
      toaster.error('操作失败', { description: message });
      throw cause;
    }
  }
  return (
    <AlertDialog open onOpenChange={(open) => { if (!open) onClose(); }} pendingAnnouncement={pendingAnnouncement}>
      <AlertDialogBackdrop />
      <AlertDialogContent className="settings-dialog">
        <AlertDialogTitle>{title}</AlertDialogTitle>
        <AlertDialogDescription>{description}</AlertDialogDescription>
        <FormError>{error}</FormError>
        <div className="actions">
          <AlertDialogClose aria-label="取消操作">取消</AlertDialogClose>
          <AlertDialogClose
            className="danger"
            aria-label={label}
            data-agent-confirm={confirm}
            value="confirm"
            action={execute}
          >
            {label}
          </AlertDialogClose>
        </div>
      </AlertDialogContent>
    </AlertDialog>
  );
}
