import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { createToaster } from '@ui-sdk/react/toast';
import { expect, it, vi } from 'vitest';
import { MobileCards, PairingCode } from '../PairingCode';

it('renders invitation text locally and falls back when too large', () => {
  const { rerender } = render(<PairingCode value="braid1:abc" />);
  expect(screen.getByRole('img', { name:'本机配对二维码' }).tagName).toBe('svg');
  rerender(<PairingCode value="braid5:hybrid" />);
  expect(screen.getByRole("img")).toBeVisible();
  rerender(<PairingCode value={'braid1:' + 'X'.repeat(3000)} />);
  expect(screen.queryByRole('img')).toBeNull();
});

it('requires explicit disclosure, separate consent and re-confirmation of edited cards', async () => {
  const request = vi.fn(async () => new Response(JSON.stringify({card:'braid3:local.sig',restart_required:true})));
  vi.stubGlobal('fetch',request);
  const close=vi.fn();
  render(<MobileCards toaster={createToaster()} onClose={close}/>);
  expect(request).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText('手动交换卡片'));
  fireEvent.click(screen.getByText('显示本机设备卡片'));
  await screen.findByRole('img');
  const input=screen.getByRole('textbox');
  const save=screen.getByText('保存对方卡片');
  fireEvent.change(input,{target:{value:'braid3:local.sig'}});
  fireEvent.click(screen.getByRole('checkbox'));
  expect(save).toBeDisabled();
  fireEvent.change(input,{target:{value:'braid3:remote.sig'}});
  expect(save).toBeDisabled();
  fireEvent.click(screen.getByRole('checkbox'));
  fireEvent.click(save);
  await waitFor(()=>expect(close).toHaveBeenCalledTimes(1));
  expect(request).toHaveBeenLastCalledWith('/api/card',expect.objectContaining({method:'POST',body:JSON.stringify({card:'braid3:remote.sig'})}));
});

it('waits for approval and binds it to the displayed request', async () => {
  const request=vi.fn(async (_url:string,init:RequestInit)=>{
    const {action}=JSON.parse(String(init.body));
    return Response.json(action==='start'?{code:'braid4:abc',control:'nonce',until:Date.now()/1000+180}:
      {state:'pending',device:{name:'Android',ip:'10.1.1.2',check:'001234',id:'phone'}});
  });
  vi.stubGlobal('fetch',request);
  const {unmount}=render(<MobileCards toaster={createToaster()} onClose={vi.fn()}/>);
  fireEvent.click(screen.getByText('生成一次性二维码'));
  await screen.findByText('001234');
  expect(screen.queryByRole('img')).toBeNull();
  expect(request.mock.calls.map(([,init])=>JSON.parse(String(init.body)).action)).toEqual(['directory','start','poll']);
  fireEvent.click(screen.getByText('允许加入'));
  expect(request).toHaveBeenLastCalledWith('/api/pair',expect.objectContaining({body:JSON.stringify({action:'approve',control:'nonce',request:'phone'})}));
  unmount();
  expect(request).toHaveBeenLastCalledWith('/api/pair',expect.objectContaining({body:JSON.stringify({action:'cancel',control:'nonce'})}));
});
