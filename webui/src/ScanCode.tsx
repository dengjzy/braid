import { useEffect, useRef, useState } from 'react';
import { Button } from '@ui-sdk/react/button';
import jsQR from 'jsqr';
import { FormError } from './settings-form';

export function readBraidCode(image: ImageData) {
  const text = jsQR(image.data, image.width, image.height, { inversionAttempts: 'dontInvert' })?.data.trim();
  if (!text) return null;
  if (text.length > 4096 || !/^braid[1345]:[\w.-]+$/.test(text)) throw Error('请扫描 Braid 生成的邀请码或设备卡片。');
  return text;
}

function pixels(source: HTMLVideoElement | ImageBitmap, width: number, height: number, limit: number) {
  const canvas = document.createElement('canvas');
  const scale = Math.min(1, limit / Math.max(width, height));
  canvas.width = Math.max(1, Math.round(width * scale));
  canvas.height = Math.max(1, Math.round(height * scale));
  const ctx = canvas.getContext('2d');
  if (!ctx) throw Error('当前浏览器无法读取图片，请粘贴邀请码。');
  ctx.drawImage(source, 0, 0, canvas.width, canvas.height);
  return ctx.getImageData(0, 0, canvas.width, canvas.height);
}

export function ReadCode({ onRead, disabled, mobileOnly = false }: {
  onRead: (text: string) => void; disabled: boolean; mobileOnly?: boolean;
}) {
  const input = useRef<HTMLInputElement>(null);
  const video = useRef<HTMLVideoElement>(null);
  const [camera, setCamera] = useState(false);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const callback = useRef(onRead);
  useEffect(() => { callback.current = onRead; }, [onRead]);
  const generation = useRef(0);
  useEffect(() => {
    if (disabled) setCamera(false);
    return () => { generation.current++; };
  }, [disabled]);

  function accept(text: string) {
    if (mobileOnly && !text.startsWith('braid3:')) throw Error('这是电脑邀请码，请在「导入节点邀请码」中读取。');
    callback.current(text);
  }

  useEffect(() => {
    if (!camera || disabled) return;
    const player = video.current;
    if (!player) return;
    let stopped = false;
    let stream: MediaStream | undefined;
    let timer: number | undefined;
    function stop(message = '') {
      if (stopped) return;
      setError(message);
      setCamera(false);
    }
    const hide = () => { if (document.hidden) stop(); };
    document.addEventListener('visibilitychange', hide);
    const timeout = window.setTimeout(() => stop('未读到二维码。请调亮屏幕、对准完整二维码，或从图片读取。'), 45000);
    const frame = () => {
      if (stopped) return;
      try {
        if (player.videoWidth && player.videoHeight && player.readyState >= 2) {
          const code = readBraidCode(pixels(player, player.videoWidth, player.videoHeight, 960));
          if (code) {
            stop();
            accept(code);
            return;
          }
        }
        timer = window.setTimeout(frame, 260);
      } catch (e) { stop(e instanceof Error ? e.message : '扫码失败，请从图片读取。'); }
    };
    navigator.mediaDevices.getUserMedia({ video: { facingMode: { ideal: 'environment' } }, audio: false })
      .then(async result => {
        if (stopped) { result.getTracks().forEach(t => t.stop()); return; }
        stream = result;
        player.srcObject = result;
        await player.play();
        frame();
      }).catch(() => stop('无法打开摄像头。请检查相机权限，或从图片读取二维码。'));
    return () => {
      stopped = true;
      document.removeEventListener('visibilitychange', hide);
      window.clearTimeout(timer);
      window.clearTimeout(timeout);
      stream?.getTracks().forEach(t => t.stop());
      player.srcObject = null;
    };
  }, [camera, disabled, mobileOnly]);

  async function decode(file: File) {
    const id = ++generation.current;
    setBusy(true);
    setError('');
    try {
      if (file.size > 8 * 1024 * 1024) throw Error('图片超过 8 MB，请裁剪到二维码区域后重试。');
      const image = await createImageBitmap(file);
      try {
        if (id !== generation.current) return;
        let code = readBraidCode(pixels(image, image.width, image.height, 1800));
        if (!code && Math.max(image.width, image.height) < 680) {
          const canvas = document.createElement('canvas');
          canvas.width = image.width * 3;
          canvas.height = image.height * 3;
          const ctx = canvas.getContext('2d');
          if (ctx) {
            ctx.imageSmoothingEnabled = false;
            ctx.drawImage(image,0,0,canvas.width,canvas.height);
            code = readBraidCode(ctx.getImageData(0,0,canvas.width,canvas.height));
          }
        }
        if (!code) throw Error('未识别到二维码。请上传完整清晰的二维码，或粘贴对方发来的文本。');
        accept(code);
      } finally { image.close(); }
    } catch (e) {
      if (id === generation.current) setError(e instanceof Error && !(e instanceof DOMException) ? e.message : '无法读取图片，请使用 PNG 或 JPG。');
    } finally { setBusy(false); }
  }

  return <div className="scan-code">
    {camera && <video ref={video} muted playsInline aria-label="扫码预览"/>}
    <div className="scan-actions">
      {typeof navigator.mediaDevices?.getUserMedia === 'function' && <Button type="button" disabled={busy || disabled}
        onClick={() => { setError(''); setCamera(!camera); }}>{camera ? '关闭摄像头' : '打开摄像头扫码'}</Button>}
      {typeof createImageBitmap === 'function' && <>
        <input hidden type="file" accept="image/jpeg,image/png,image/webp" ref={input} onChange={event => {
          const file = event.target.files?.[0];
          event.target.value = '';
          if (file) void decode(file);
        }}/>
        <Button type="button" disabled={busy || disabled || camera} onClick={() => input.current?.click()}>{busy ? '识别中…' : '从图片读取二维码'}</Button>
      </>}
    </div>
    <small>{camera ? '请将一个完整二维码放在画面中央。' : '二维码仅在本机识别。也可直接粘贴完整文本。'}</small>
    <FormError>{error}</FormError>
  </div>;
}
