import { ReadCode } from './ScanCode';
import { useEffect, useRef, useState } from 'react';
import { QRCodeSVG } from 'qrcode.react';
import { Button } from '@ui-sdk/react/button';
import { api, post } from './api';
import { copySetting, FormError, useSave, type SettingsServices } from './settings-form';
import './pairing-code.css';

export function PairingCode({ value }: { value: string }) {
  const svg = useRef<SVGSVGElement>(null);
  const [failed, setFailed] = useState(false);
  if (value.length > 2300 || !/^braid[1345]:[\w.-]+$/.test(value)) return <p className="muted">请直接复制下方的文本。</p>;
  async function download() {
    const code = svg.current;
    if (!code) return;
    setFailed(false);
    const clone = code.cloneNode(true);
    if (!(clone instanceof SVGSVGElement)) return;
    const size = code.viewBox.baseVal.width * 8;
    clone.removeAttribute('style');
    clone.setAttribute('width',String(size));
    clone.setAttribute('height',String(size));
    const url = URL.createObjectURL(new Blob([new XMLSerializer().serializeToString(clone)], {type:'image/svg+xml'}));
    try {
      const img = new Image();
      img.src = url;
      await img.decode();
      const canvas = document.createElement('canvas');
      canvas.width = canvas.height = size;
      const ctx = canvas.getContext('2d');
      if (!ctx) throw Error();
      ctx.drawImage(img,0,0);
      const link = document.createElement('a');
      link.download = 'Braid-invite.png';
      link.href = canvas.toDataURL('image/png');
      link.click();
    } catch { setFailed(true); }
    finally { URL.revokeObjectURL(url); }
  }
  return <div className="share-qr">
    <QRCodeSVG ref={el => {
      svg.current = el;
      if (el?.viewBox?.baseVal) el.style.width = Math.max(192, el.viewBox.baseVal.width * 4) + 'px';
    }} className="pair-code" value={value} level="M" marginSize={4} size={248} role="img" aria-label="本机配对二维码" />
    <Button type="button" data-variant="ghost" onClick={() => void download()}>保存高清二维码</Button>
    {failed && <FormError>保存失败，请复制下方文本。</FormError>}
  </div>;
}

function ManualCards({toaster,onClose,initialCard,refresh}: Pick<SettingsServices,'toaster'> & {onClose:()=>void; initialCard?:string; refresh?: SettingsServices['refresh']}) {
  const [card,setCard] = useState('');
  const [other,setOther] = useState(initialCard ?? '');
  const [confirmed,setConfirmed] = useState(false);
  const action = useSave(toaster);
  function change(value:string) {
    setOther(value.trim());
    setConfirmed(false);
    action.clearError();
  }
  return <div className="settings-stack settings-ticket-content">
    <p className="muted">双方各自保存对方的设备卡片。卡片含公开地址与公钥，可重复使用，请只与可信设备交换。</p>
    {card ? <>
      <PairingCode value={card}/>
      <Button onClick={()=>void copySetting(card,'本机设备卡片',toaster)}>复制本机设备卡片</Button>
    </> : <Button disabled={action.pending} onClick={()=>void action.run(async()=>{
      const value = await api<{card:string}>('/api/card');
      if (!value.card?.startsWith('braid3:')) throw Error('未取得本机设备卡片');
      setCard(value.card);
    })}>显示本机设备卡片</Button>}
    <label>对方的设备卡片
      <textarea className="pair-input mono" value={other} disabled={action.pending} autoComplete="off" spellCheck={false}
        placeholder="braid3:…" onChange={e=>change(e.target.value)} />
    </label>
    <ReadCode mobileOnly onRead={change} disabled={action.pending}/>
    {other && <label><input type="checkbox" checked={confirmed} disabled={action.pending} onChange={e=>setConfirmed(e.target.checked)}/> 我已通过可信渠道核对对方，允许添加这台设备</label>}
    <FormError>{other && other===card ? '请使用对方的卡片。' : action.error}</FormError>
    <Button className="primary" disabled={!confirmed || !other.startsWith('braid3:') || other===card || action.pending}
      data-agent-confirm="保存对方的设备卡片并修改本机配对设置"
      onClick={()=>void action.run(async()=>{
        await post('/api/card',{card:other});
        void refresh?.();
        toaster.success('已保存设备卡片',{description:'请重启 Braid 生效，并确认对方也已保存本机卡片。'});
        onClose();
      })}>保存对方卡片</Button>
  </div>;
}

type Invitation = {code:string; control:string; until:number};
type PairStatus = {state:string; device?:{name:string;ip:string;check:string;id:string}};

export function MobileCards(props: Parameters<typeof ManualCards>[0]) {
  const [manual,setManual] = useState(!!props.initialCard);
  const [invite,setInvite] = useState<Invitation>();
  const [status,setStatus] = useState<PairStatus>({state:''});
  const [error,setError] = useState('');
  const [busy,setBusy] = useState(false);
  const [remote,setRemote]=useState(()=>localStorage.getItem("pairOffline")!=="1");
  const [origin,setOrigin]=useState('');
  const [fallbacks,setFallbacks]=useState('');
  const [choices,setChoices]=useState<string[]>([]);
  const [remaining,setRemaining] = useState(180);
  const callbacks = useRef(props);
  callbacks.current = props;
  useEffect(()=>{
    if(!invite) return;
    let closed = false;
    let timer:number;
    async function poll(current:Invitation) {
      try {
        const next = await post<PairStatus>('/api/pair',{action:'poll',control:current.control});
        if(closed) return;
        setStatus(next);
        setRemaining(Math.max(0,current.until-Math.floor(Date.now()/1000)));
        if(next.state==='approved'){
          callbacks.current.toaster.success('已允许加入，正在连接');
          callbacks.current.onClose();
          void callbacks.current.refresh?.();
          return;
        }
        if(['denied','expired','failed'].includes(next.state)){
          setError(next.state==='denied'?'已拒绝加入':next.state==='expired'?'二维码已过期':'配对中断，请核实中继是否可用，并检查设备列表');
          setInvite(undefined);
          setBusy(false);
          return;
        }
        timer=window.setTimeout(()=>void poll(current),650);
      }catch{
        if(!closed){setError('无法查询配对进度，请检查电脑网络和设备列表');setInvite(undefined);setBusy(false);}
      }
    }
    void poll(invite);
    return ()=>{closed=true;window.clearTimeout(timer);void post('/api/pair',{action:'cancel',control:invite.control}).catch(()=>{});};
  },[invite]);

  async function directory(){
    try{
      const {url}=await post<{url:string}>('/api/pair',{action:'directory'});
      if(!url)throw Error();
      const res=await fetch(url,{credentials:'omit',referrerPolicy:'no-referrer',signal:AbortSignal.timeout(2300)});
      if(!res.ok)throw Error();
      const map=await res.json();
      const hosts:string[]=[];
      for(const id of Object.keys(map.Regions)){
        for(const node of map.Regions[id].Nodes){
          if(typeof node.HostName==='string' && /^[a-z0-9.-]+$/i.test(node.HostName))hosts.push(new URL('//'+node.HostName,url).origin);
        }
      }
      if(!hosts.length)throw Error();
      setChoices(hosts);
      const reachable:string[]=[];
      await Promise.allSettled([...new Set(hosts)].slice(0,8).map(async host=>{
        await fetch(host+'/',{mode:'no-cors',credentials:'omit',referrerPolicy:'no-referrer',signal:AbortSignal.timeout(2200)});
        reachable.push(host);
      }));
      const [primary='', ...rest]=reachable.slice(0,3);
      setOrigin(primary);
      setFallbacks(rest.join(', '));
      return reachable.slice(0,3);
    }catch{return [];}
  }
  async function submit(action:'start'|'deny'|'approve'){
    if(busy)return;
    setBusy(true);
    setError('');
    try{
      if(action==='start'){
        setStatus({state:'connecting'});
        const [relay,...backups]=!remote ? [] : origin.trim()
          ? [origin.trim(), ...fallbacks.split(/[,，\s]+/).filter(Boolean)]
          : await directory();
        const options=relay?{remote:{origin:relay,stun:[],...(backups.length ? {backups} : {})}}:{};
        setInvite(await post<Invitation>('/api/pair',{action,...options}));
        setBusy(false);
      }else{
        await post('/api/pair',{action,control:invite?.control,request:status.device?.id});
      }
    }catch(e){
      setBusy(false);
      setInvite(undefined);
      setError(e instanceof Error?e.message:'请检查网络后重试');
    }
  }
  if(manual)return <ManualCards {...props}/>;
  const device=status.device;
  if(!invite)return <div className="pair-start">
    {error && <FormError>{error}</FormError>}
    <ol className="pair-steps">
      <li>让新设备扫描本机生成的一次性二维码</li>
      <li>核对两台设备的六位数字，一致后允许加入</li>
    </ol>
    <p className="muted">{remote?'优先直连。会查询 Tailcat 目录准备备用中继，中继可见连接地址。':'本次配对不查询中继目录。STUN 地址发现需在 Direct 设置中单独关闭。'}</p>
    <details><summary>连接选项</summary>
    <label className="online-choice"><input type="checkbox" checked={remote} disabled={busy} onChange={e=>{setRemote(e.target.checked);localStorage.setItem("pairOffline",e.target.checked?"0":"1");}}/> 允许使用公网辅助服务</label>
    {remote && <div className="online-pair">
      {choices.length>0 && <select aria-label="中继节点" value={origin} onChange={e=>{setOrigin(e.target.value);setFallbacks('');}}>{choices.map(host=><option key={host}>{host}</option>)}</select>}
      <label>中继地址<input value={origin} placeholder="自动选择" onChange={e=>setOrigin(e.target.value)}/></label>
      {origin.trim() && <label>备用中继<input value={fallbacks} placeholder="最多两个 HTTPS 地址，用逗号分隔" onChange={e=>setFallbacks(e.target.value)}/></label>}
      <small className="muted">留空自动选择。配对成功后，最多同时检测三个 DERP 节点。与旧版配对时请手填单个中继地址。</small>
    </div>}
    <small className="muted">STUN 地址发现可在「网络 → 通道 → Direct」单独设置。</small>
    </details>
    <div className="pair-actions">
      <Button className="primary" disabled={busy} onClick={()=>void submit('start')}>{busy?'正在准备…':'生成一次性二维码'}</Button>
      <Button data-variant="ghost" disabled={busy} onClick={()=>setManual(true)}>手动交换卡片</Button>
    </div>
  </div>;
  if(status.state==='connecting')return <p>正在准备安全连接…</p>;
  if(device)return <div className="pair-check">
    <p>{device.name} · {device.ip} 请求加入</p>
    <h2>{device.check}</h2>
    <p>请核对另一台设备上的六位数字。数字不一致或不认识这台设备，请拒绝。</p>
    <div className="pair-actions">
      <Button disabled={busy} onClick={()=>void submit('deny')}>拒绝</Button>
      <Button className="primary" disabled={busy} data-agent-confirm="true" onClick={()=>void submit('approve')}>允许加入</Button>
    </div>
  </div>;
  return <>{remote && invite.code.startsWith("braid4:") && <p>中继目录不可用，本次请在同一网络扫码。</p>}<PairingCode value={invite.code}/><Button onClick={()=>void copySetting(invite.code,'一次性邀请码',props.toaster)}>复制一次性邀请码</Button><p>仅限一台设备 · {remaining} 秒后失效，请勿转发</p></>;
}
