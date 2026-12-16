import { Icon } from './Icons';
import { ReadCode } from './ScanCode';
import { MobileCards, PairingCode } from './PairingCode';
import { useEffect, useRef, useState } from 'react';
import {
  AlertDialog, AlertDialogBackdrop, AlertDialogClose, AlertDialogContent, AlertDialogDescription, AlertDialogTitle,
} from '@ui-sdk/react/alert-dialog';
import { Button } from '@ui-sdk/react/button';
import { Dialog, DialogBackdrop, DialogClose, DialogContent, DialogDescription, DialogTitle } from '@ui-sdk/react/dialog';
import { Field, FieldDescription, FieldLabel } from '@ui-sdk/react/field';
import { Tabs, TabsList, TabsPanel, TabsTab } from '@ui-sdk/react/tabs';
import { Textarea } from '@ui-sdk/react/textarea';
import { api, DRIVERS, errorMessage, LABELS, post } from './api';
import type { Config, PeerConfig } from './api';
import {
  cidrRange, copySetting, FormActions, FormError, ipv4, stringList, submit, technicalInput, TextField, useDraft, useSave,
} from './settings-form';
import type { SettingsServices } from './settings-form';

export type SettingsDialog = { kind: 'ticket'; initial?: 'join' } | { kind: 'restart' } | { kind: 'edit' | 'remove'; peer: string };
type DialogServices = SettingsServices & { onClose: () => void };

type TicketNode = {
  node: string;
  overlay_ip: string;
  public_key: string;
  direct: string[];
};

type Invite = TicketNode & { ticket: string };
type Preview = { ticket: TicketNode; already_exists: boolean; conflict?: string | null };

export function SettingsDialogs({ dialog, config, ...services }: DialogServices & {
  dialog: SettingsDialog | null;
  config: Config | null;
}) {
  if (!dialog) return null;
  if (dialog.kind === 'ticket') return <TicketDialog initial={dialog.initial} {...services} />;
  if (dialog.kind === 'restart') {
    const managed = Boolean(config?.managed);
    return (
      <MutationDialog
        {...services}
        key="restart"
        title="重启 Braid 服务？"
        description={managed ? '系统将重启 Braid 并重新加载配置，期间隧道连接会中断。' : '当前由终端前台运行，请在原终端停止后重新启动。'}
        label="确认重启"
        confirm="立即重启 Braid 后台服务，隧道连接将短暂中断"
        pendingAnnouncement="正在请求重启服务"
        success="已触发服务重启"
        available={managed}
        action={() => post('/api/restart')}
      />
    );
  }
  const peerName = dialog.peer;
  if (dialog.kind === 'remove') {
    return (
      <MutationDialog
        {...services}
        key={`remove:${peerName}`}
        title={`移除节点 ${peerName}？`}
        description="节点及其路由偏好将从本机配置中移除，重启后停止连接该机器。"
        label={`确认移除 ${peerName}`}
        confirm={`从 braid.yaml 移除节点 ${peerName} 及其路由偏好（重启后生效）`}
        pendingAnnouncement={`正在移除节点 ${peerName}`}
        success={`已移除节点 ${peerName}`}
        action={async () => {
          await api(`/api/peers/${encodeURIComponent(peerName)}`, { method: 'DELETE' });
          await services.refresh();
        }}
      />
    );
  }
  const peer = config?.peers.find((entry) => entry.name === peerName);
  return (
    <PeerDialog
      key={`edit:${peerName}`}
      {...services}
      peerName={peerName}
      peer={peer}
      config={config}
    />
  );
}

function TicketDialog({ onClose, refresh, toaster, initial }: DialogServices & { initial?: 'join' }) {
  const [tab, setTab] = useState<'join'|'invite'|'mobile'>(initial ?? 'mobile');
  const [savedName, setSavedName] = useState('');
  const [scannedCard, setScannedCard] = useState('');
  const [copied, setCopied] = useState(false);
  const [invite, setInvite] = useState<Invite | null>(null);
  const [inviteError, setInviteError] = useState('');
  const [inviteAttempt, retryInvite] = useState(0);
  const [once,setOnce]=useState('');
  const [ticket, setTicket] = useState('');
  const [preview, setPreview] = useState<Preview | null>(null);
  const [previewing, setPreviewing] = useState(false);
  const [previewError, setPreviewError] = useState('');
  const previewRequest = useRef<AbortController | null>(null);
  const join = useSave(toaster);

  useEffect(() => {
    const request = new AbortController();
    setInviteError('');
    api<Invite>('/api/invite', { signal: request.signal })
      .then((response) => { if (!request.signal.aborted) setInvite(response); })
      .catch((cause) => { if (!request.signal.aborted) setInviteError(errorMessage(cause)); });
    return () => request.abort();
  }, [inviteAttempt]);

  useEffect(() => () => previewRequest.current?.abort(), []);

  function changeTicket(next: string) {
    previewRequest.current?.abort();
    previewRequest.current = null;
    setOnce('');
    setTicket(next);
    setPreview(null);
    setPreviewError('');
    setPreviewing(false);
    join.clearError();
  }

  async function inspectTicket(text = ticket.trim()) {
    if (text.startsWith('braid3:')) {
      changeTicket('');
      setScannedCard(text);
      setTab('mobile');
      return;
    }
    if (invite && text === invite.ticket) {
      setPreviewError('这是本机邀请码。请粘贴另一台设备的邀请码。');
      return;
    }
    if (!text) {
      setPreviewError('请粘贴新节点的邀请码。');
      return;
    }
    previewRequest.current?.abort();
    const request = new AbortController();
    previewRequest.current = request;
    setPreview(null);
    setPreviewing(true);
    setPreviewError('');
    try {
      if(/^braid[45]:/.test(text)){
        const data=await post<{preview:string}>('/api/pair',{action:'previewJoin',code:text},{signal:request.signal});
        if(!request.signal.aborted)setOnce(data.preview);
        return;
      }
      const response = await post<Preview>('/api/ticket/preview', { ticket: text }, { signal: request.signal });
      if (!request.signal.aborted) setPreview(response);
    } catch (cause) {
      if (!request.signal.aborted) setPreviewError('无法校验，请确认邀请码完整且来自另一台设备。' + errorMessage(cause).replaceAll(text, '…'));
    } finally {
      if (previewRequest.current === request) {
        setPreviewing(false);
        previewRequest.current = null;
      }
    }
  }

  async function joinPeer() {
    if(once && !previewing){
      await join.run(async()=>{
        const {peer}=await post<{peer:string}>('/api/pair',{action:'join',code:ticket.trim()});
        await refresh();
        toaster.success('已添加 '+peer);
        onClose();
      },ticket.trim());
      return;
    }
    if (!preview || preview.conflict || previewing) return;
    await join.run(async () => {
      const { synced } = await post<{ synced: boolean }>('/api/join', { ticket: ticket.trim() });
      await refresh();
      toaster.success(`已添加节点 ${preview.ticket.node}`, {
        description: `本机已保存，节点同步${synced ? '已开启' : '未开启'}。请确认对方也已导入本机邀请码，再到设备页测试。`,
      });
      if (initial === 'join') {
        setSavedName(preview.ticket.node);
        changeTicket('');
        setTab('invite');
      } else onClose();
    }, ticket.trim());
  }

  return (
    <Dialog open dismissible={!join.pending} onOpenChange={(open, details) => {
      if (!open && join.pending) details.cancel();
      else if (!open) onClose();
    }}>
      <DialogBackdrop />
      <DialogContent className="settings-dialog ticket-dialog">
        <DialogTitle>添加设备</DialogTitle>
        <DialogDescription>{{invite:'电脑之间先发送本机邀请码，再把对方的邀请码带回这里导入。推荐使用「扫码配对」。',join:'扫描对方二维码，或粘贴邀请码。核对设备后再添加。',mobile:'手机或电脑均可加入。请只邀请你信任的设备。'}[tab]}</DialogDescription>
        <Tabs value={tab} onValueChange={value => { if(join.pending)return; setScannedCard(''); setTab(value === 'mobile' ? value : value === 'join' ? 'join' : 'invite'); }} aria-label="邀请码步骤">
          <TabsList aria-label="邀请码步骤" className="settings-tabs">
            <TabsTab value="mobile">扫码配对</TabsTab>
            <TabsTab value="join">导入节点邀请码</TabsTab>
            <TabsTab value="invite">本机邀请码</TabsTab>

          </TabsList>
          <TabsPanel value="mobile">{tab === 'mobile' && <MobileCards toaster={toaster} onClose={onClose} initialCard={scannedCard} refresh={refresh}/>}</TabsPanel>
          <TabsPanel value="invite" keepMounted>
            <div className="settings-stack settings-ticket-content">
              {invite ? <>
                {savedName && <p className="peer-help" role="status">已保存 {savedName}。请让对方扫描下方二维码，完成双向添加。双方都已添加时，关闭此窗口查看连接状态。</p>}
                <PairingCode value={invite.ticket}/>
                <Field>
                  <FieldLabel>本机邀请码</FieldLabel>
                  <Textarea className="mono" value={invite.ticket} readOnly aria-label="本机邀请码" />
                  <FieldDescription>邀请码可重复使用，请只发给可信设备。</FieldDescription>
                </Field>
                <TicketDetails node={invite} />
                <div className="actions">
                  <Button className="primary" onClick={async () => {
                    if (await copySetting(invite.ticket, '本机邀请码', toaster)) {
                      setCopied(true);
                      if (!savedName) setTab('join');
                    }
                  }}>复制本机邀请码</Button>
                </div>
              </> : inviteError ? <>
                <FormError>{inviteError}</FormError>
                <div className="actions"><Button onClick={() => retryInvite((value) => value + 1)}>重新获取邀请码</Button></div>
              </> : <p className="muted" role="status">正在生成邀请码…</p>}
            </div>
          </TabsPanel>
          <TabsPanel value="join" keepMounted>
            {copied && <p role="status" className="pair-hint">本机邀请码已复制。请发给对方，再将对方的邀请码粘贴到下方。</p>}
            <div className="settings-stack settings-ticket-content">
              {tab === 'join' && <ReadCode disabled={join.pending || previewing} onRead={text => {
                if (text.startsWith('braid3:')) {
                  changeTicket('');
                  setScannedCard(text);
                  setTab('mobile');
                } else {
                  changeTicket(text);
                  void inspectTicket(text);
                }
              }}/>}
              <Field invalid={Boolean(previewError)}>
                <FieldLabel>节点邀请码</FieldLabel>
                <Textarea
                  {...technicalInput}
                  className="mono"
                  aria-label="节点邀请码"
                  value={ticket}
                  onValueChange={changeTicket}
                  placeholder="粘贴一次性邀请码或 braid1 邀请码"
                  disabled={join.pending}
                />
              </Field>

              <FormError>{previewError || join.error}</FormError>
              {once && <div role="status"><p>{once}</p>{join.pending?'等待对方允许加入…':'核对设备和中继服务后再确认添加。'}</div>}
              {preview && (
                <div className="ticket-preview">
                  <TicketDetails node={preview.ticket} />
                  {preview.conflict ? <FormError>{preview.conflict}</FormError> :
                    <p className="muted">{preview.already_exists ? '该节点已存在，确认后将更新本机保存的节点信息。' : '校验通过，确认后将在本机添加该节点并尝试连接。'}</p>}
                </div>
              )}
              <div className="actions">
                <Button aria-label="校验邀请码" disabled={previewing || join.pending} onClick={() => void inspectTicket()}>{previewing ? '校验中…' : '校验邀请码'}</Button>
                <Button
                  className="primary"
                  aria-label="确认添加节点"
                  data-agent-confirm={`导入已校验节点${preview ? ` ${preview.ticket.node}` : ''}并写入 braid.yaml，开启节点同步时会向其他在线节点发送节点信息`}
                  disabled={(!once && (!preview || Boolean(preview.conflict))) || previewing || join.pending}
                  onClick={joinPeer}
                >{join.pending ? '正在添加…' : '确认添加'}</Button>
              </div>
            </div>
          </TabsPanel>
        </Tabs>
        <p className="sync-notice">启用节点同步后，Braid 会尝试把设备信息同步给其他在线节点。</p>
        <DialogClose className="ticket-close" aria-label="关闭邀请码窗口"><Icon name="close"/></DialogClose>
      </DialogContent>
    </Dialog>
  );
}

function TicketDetails({ node }: { node: TicketNode }) {
  return (
    <dl className="ticket-details">
      <dt>节点名</dt><dd className="mono">{node.node ?? '—'}</dd>
      <dt>内网 IP</dt><dd className="mono">{node.overlay_ip ?? '—'}</dd>
      <dt>公钥</dt><dd className="mono">{node.public_key ?? '—'}</dd>
      <dt>直连地址</dt><dd className="mono">{node.direct?.length ? node.direct.join(' · ') : '—'}</dd>
    </dl>
  );
}

function PeerDialog({ peerName, peer, config, onClose, refresh, toaster }: DialogServices & {
  peerName: string;
  peer?: PeerConfig;
  config: Config | null;
}) {
  const addressDraft = useDraft({
    ip: peer?.ip ?? '',
    static_direct: peer?.static_direct.join('\n') ?? '',
  });
  const underlayDraft = useDraft<Record<string, string>>(
    Object.fromEntries(peer?.underlay.map(({ driver, addresses }) => [driver, addresses.join('\n')]) ?? []),
  );
  const drivers = [...new Set([...(config?.available_drivers ?? DRIVERS).filter(driver => driver !== 'direct'), ...Object.keys(underlayDraft.value)])];
  const save = useSave(toaster);
  const [ipError, setIpError] = useState('');

  function validateIp() {
    const address = ipv4(addressDraft.value.ip.trim());
    const range = config ? cidrRange(config.overlay.cidr) : null;
    if (address === null) return '请输入有效的 IPv4 地址。';
    if (range && (address < range.start || address >= range.end)) return '节点 IP 须位于网段内。';
    if (config?.overlay.ip === addressDraft.value.ip.trim() ||
        config?.peers.some((entry) => entry.name !== peerName && entry.ip === addressDraft.value.ip.trim())) {
      return '此 IP 已被其他节点使用。';
    }
    return '';
  }

  async function savePeer() {
    const error = validateIp();
    setIpError(error);
    if (error) return;
    await save.run(async () => {
      const underlay = drivers.map((driver) => ({
        driver, addresses: stringList(underlayDraft.value[driver] ?? ''),
      })).filter((entry) => entry.addresses.length > 0);
      await api(`/api/peers/${encodeURIComponent(peerName)}`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          ip: addressDraft.value.ip.trim(),
          static_direct: stringList(addressDraft.value.static_direct),
          underlay,
        }),
      });
      await refresh();
      toaster.success(`已保存节点 ${peerName}`);
      onClose();
    });
  }

  return (
    <Dialog open dismissible={!save.pending} onOpenChange={(open, details) => {
      if (!open && save.pending) details.cancel();
      else if (!open) onClose();
    }}>
      <DialogBackdrop />
      <DialogContent className="settings-dialog peer-dialog">
        <DialogTitle className="mono">编辑节点 {peerName}</DialogTitle>
        <DialogDescription>支持 IPv4 与带方括号的 IPv6，每行一个「地址:端口」。</DialogDescription>
        {peer ? (
          <form noValidate onSubmit={(event) => submit(event, savePeer)}>
            <fieldset className="settings-fields" disabled={save.pending}>
              <TextField
                label={`${peerName} 内网 IP`}
                name="ip"
                value={addressDraft.value.ip}
                onChange={(next) => { addressDraft.set('ip', next); setIpError(''); save.clearError(); }}
                onBlur={() => setIpError(validateIp())}
                error={ipError}
                required
              />
              <TextField
                label={`${peerName} 直连地址`}
                name="static_direct"
                value={addressDraft.value.static_direct}
                onChange={(next) => { addressDraft.set('static_direct', next); save.clearError(); }}
                placeholder="192.168.1.10:7733"
                multiline
              />
              {drivers.map((driver) => (
                <TextField
                  key={driver}
                  label={`${peerName} ${LABELS[driver] ?? driver} 地址`}
                  name={driver}
                  value={underlayDraft.value[driver] ?? ''}
                  onChange={(next) => { underlayDraft.set(driver, next); save.clearError(); }}
                  multiline
                />
              ))}
            </fieldset>
            <FormActions label={`保存节点 ${peerName}`} confirm={`修改节点 ${peerName} 的地址并写入 braid.yaml（重启后生效）`} pending={save.pending} error={save.error}>
              <DialogClose aria-label="取消编辑节点">取消</DialogClose>
            </FormActions>
          </form>
        ) : <>
          <p className="muted">配置中找不到这个节点。</p>
          <div className="actions"><DialogClose aria-label="关闭节点编辑">关闭</DialogClose></div>
        </>}
      </DialogContent>
    </Dialog>
  );
}

function MutationDialog({ title, description, label, confirm, pendingAnnouncement, success, action, available = true, toaster, onClose }: DialogServices & {
  title: string;
  description: string;
  label: string;
  confirm: string;
  pendingAnnouncement: string;
  success: string;
  action: () => Promise<unknown>;
  available?: boolean;
}) {
  const [error, setError] = useState('');
  async function execute() {
    setError('');
    try {
      await action();
      toaster.success(success);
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
          <AlertDialogClose aria-label={available ? `取消${label.slice(2)}` : '关闭提示'}>{available ? '取消' : '关闭'}</AlertDialogClose>
          {available && <AlertDialogClose
            className="danger"
            aria-label={label}
            data-agent-confirm={confirm}
            value="confirm"
            action={execute}
          >{label}</AlertDialogClose>}
        </div>
      </AlertDialogContent>
    </AlertDialog>
  );
}
