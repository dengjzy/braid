import { fireEvent, render, screen, within } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import type { Peer, PingResult, Status } from '../api';
import { Home } from '../Home';

const main = 'direct/192.0.2.10:7777';
const alt = 'direct/192.0.2.12:7777';
const sleep = 'zerotier/192.0.2.14:7777';
const testResult: PingResult = {
  peer: 'alpha',
  rounds: [
    { links: { [main]: 0, [alt]: null, [sleep]: null }, skipped: { [sleep]: 'sleeping' }, fused_ms: 0 },
    { links: { [main]: null, [alt]: null }, skipped: { [main]: 'send_failed', [alt]: 'no_session', [sleep]: 'sleeping', fused: 'no_route' }, fused_ms: null },
  ],
};
function sample(): Status {
  const peer: Peer = {
    ip: '192.0.2.1', session_ids: [1, 2], links: [
      { id: alt, state: 'down', rtt_ms: 31, loss_rate: 0.9 },
      { id: main, state: 'up', rtt_ms: 0, loss_rate: 0, primary: true },
      { id: sleep, state: 'asleep' },
    ],
  };
  return { node: 'local', overlay_ip: '192.0.2.90', peers: {
    alpha: peer, beta: { ip: '192.0.2.2', session_ids: [3,4], links: [{id: 'vnt/example', state: 'up', primary: true}] },
  }};
}
function setup(stale = false) {
  const props = {
    config: null, status: sample(), stale, onPeer: vi.fn(), onCopy: vi.fn(), onOverview: vi.fn(),
    onMeta: vi.fn(), onInvite: vi.fn(), onTest: vi.fn(), pings: {alpha: {result: testResult}},
  };
  return {props, ...render(<Home {...props}/>)};
}

it('shows actual driver paths and per-address results without counting skipped probes as loss', () => {
  const {props} = setup();
  const section = within(screen.getByRole('region', {name: 'alpha 连接路径'}));
  expect(section.getByText('0.0 ms')).toBeVisible();
  expect(section.getByText('0.0%')).toBeVisible();
  expect(section.getByText('休眠跳过')).toBeVisible();
  expect(section.getAllByText('1 / 1')).toHaveLength(2);
  expect(section.queryByText('31.0 ms')).toBeNull();
  expect(section.queryByText('NetBird')).toBeNull();
  fireEvent.click(section.getByRole('button', {name:/Direct.*2 条路径/}));
  expect(section.getByText('192.0.2.12:7777')).toBeVisible();
  expect(section.getByText('0 / 1')).toBeVisible();
  fireEvent.click(screen.getByRole('button', {name:'重新测试'}));
  expect(props.onTest).toHaveBeenCalledWith('alpha');
});

it('uses the selected peer and its own data and drops removed selections', () => {
  const {props,rerender} = setup();
  fireEvent.click(screen.getByRole('button',{name:'选择设备 beta'}));
  const detail=within(screen.getByRole('region',{name:'beta 连接路径'}));
  expect(detail.getByText('VNT')).toBeVisible();
  expect(detail.queryByText('Direct')).toBeNull();
  fireEvent.click(screen.getByRole('button',{name:'复制 beta IP 192.0.2.2'}));
  expect(props.onCopy).toHaveBeenCalledWith('192.0.2.2');
  const status=sample();
  delete status.peers.beta;
  rerender(<Home {...props} status={status}/>);
  expect(screen.getByRole('region',{name:'alpha 连接路径'})).toBeVisible();
});

it('hides stale metrics and cannot issue a probe until the service recovers', () => {
  const {props,rerender}=setup();
  rerender(<Home {...props} stale/>);
  expect(screen.queryByRole('button',{name:'重新测试'})).toBeNull();
  expect(screen.queryByText('1 / 1')).toBeNull();
  expect(screen.queryByText('0.0 ms')).toBeNull();
  expect(screen.queryByText('私网已连接')).toBeNull();
  expect(props.onTest).not.toHaveBeenCalled();
});

it('fetches scoped route activity only while viewing the events tab', async () => {
  const fetcher=vi.fn(async()=>new Response(JSON.stringify([
    {peer:'alpha',timestamp:1000,old_link: main,new_link: alt,reason:'better_cost'},
    {peer:'beta',timestamp:1000,reason:'other_device_event'},
  ])));
  vi.stubGlobal('fetch',fetcher);
  setup();
  expect(fetcher).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('tab',{name:'活动记录'}));
  expect(await screen.findByText('切至更优线路')).toBeVisible();
  expect(screen.queryByText('other_device_event')).toBeNull();
  expect(fetcher).toHaveBeenCalledWith(expect.stringContaining('peer=alpha'),expect.anything());
  fireEvent.click(screen.getByRole('button',{name:'选择设备 beta'}));
  expect(screen.queryByText('切至更优线路')).toBeNull();
});

it('keeps sleeping peers out of the unreachable count and never reports skipped tests as timeouts', () => {
  const {props,rerender}=setup();
  const status=sample();
  status.peers.alpha.links=[{id:sleep,state:'asleep'}];
  const pings={alpha:{result:{peer:'alpha',rounds:[
    {links:{[sleep]:null},skipped:{[sleep]:'sleeping',fused:'no_route'},fused_ms:null},
  ]}}};
  rerender(<Home {...props} status={status} pings={pings}/>);
  expect(within(screen.getByRole('region',{name:'我的设备'})).getByText('休眠')).toBeVisible();
  expect(screen.getByRole('button',{name:/^未连通/})).toHaveTextContent('未连通 0');
  expect(screen.getByText('休眠跳过')).toBeVisible();
  expect(screen.queryByText(/上次测试没有收到回包/)).toBeNull();
  expect(screen.queryByText(/私网已连接/)).toBeNull();
});

it('distinguishes the last probe failing from an established session going offline', () => {
  const {props,rerender}=setup();
  const result={peer:'alpha',rounds:[{links:{[main]:null},fused_ms:null}]};
  rerender(<Home {...props} pings={{alpha:{result}}}/>);
  expect(screen.getByText(/上次测试没有收到回包/)).toBeVisible();
  expect(screen.getByText('路径已连接')).toBeVisible();
  expect(screen.queryByText(/等待连接/)).toBeNull();
});
