import { useState, type ComponentProps } from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { Topology, type TopologyNode } from '../Topology';
import { fitCamera, makeScene, zoomAt, type Camera } from '../topology-layout';

const layoutKey = 'braid-topo-layout-v1';

function makeNodes(count: number): TopologyNode[] {
  return Array.from({ length: count }, (_, index) => {
    const name = `node-${index}`;
    const ip = `10.0.0.${index + 2}`;
    return {
      name, ip, tags: [['Lab'], ['Home'], []][index % 3], visible: true,
      peer: { ip, session_ids: [15, 17], can_exit: index === 0, links: [
        { id: 'direct/a', state: 'up', primary: true, rtt_ms: 4 },
        { id: 'tailscale/b', state: 'up', backup: true, rtt_ms: 8 },
        { id: 'netbird/c', state: 'up', rtt_ms: 12 },
      ] },
    };
  });
}

function mountCanvas(count = 2, overrides: Partial<ComponentProps<typeof Topology>> = {}) {
  const props = {
    localName: 'local', localIp: '10.0.0.1', localTags: [], nodes: makeNodes(count),
    totalUpLinks: count * 3, totalLinks: count * 3, bestRtt: 4, focusedNode: null,
    onFocusNode: vi.fn(), onEditLocalMeta: vi.fn(), ...overrides,
  };
  function Canvas() {
    const [collapsed, setCollapsed] = useState(false);
    return <Topology {...props} collapsed={collapsed} onToggleCollapse={() => setCollapsed(value => !value)} />;
  }
  return { ...render(<Canvas />), props };
}

const button = (name: string) => screen.getByRole('button', { name });
const zoom = () => parseInt(button('重置缩放').textContent!, 10);
const minimap = () => screen.queryByLabelText('拓扑缩略图');

function camera(svg: SVGSVGElement) {
  const transform = svg.querySelector('g[transform*="scale("]')!.getAttribute('transform')!;
  return transform.match(/-?\d+(?:\.\d+)?(?:e[-+]?\d+)?/gi)!.map(Number);
}

function drag(element: Element, from: [number, number], to: [number, number]) {
  fireEvent.pointerDown(element, { pointerId: 1, button: 0, clientX: from[0], clientY: from[1] });
  fireEvent.pointerMove(element, { pointerId: 1, buttons: 1, clientX: to[0], clientY: to[1] });
  fireEvent.pointerUp(element, { pointerId: 1, button: 0, clientX: to[0], clientY: to[1] });
}

beforeEach(() => {
  localStorage.clear();
  vi.stubGlobal('PointerEvent', class extends MouseEvent {
    readonly pointerId = 1;
    readonly isPrimary = true;
  });
});

it('zooms, fits, resets the layout, expands and collapses from the canvas toolbar', () => {
  localStorage.setItem(layoutKey, JSON.stringify({ 'node-0': { x: 810, y: 675 } }));
  mountCanvas();
  fireEvent.click(button('重置缩放'));
  expect(zoom()).toBe(100);
  fireEvent.click(button('放大'));
  expect(zoom()).toBeGreaterThan(100);
  expect(minimap()).toBeInTheDocument();
  fireEvent.click(button('缩小'));
  expect(zoom()).toBe(100);
  fireEvent.click(button('适应画布'));
  expect(zoom()).toBeLessThan(100);
  expect(localStorage.getItem(layoutKey)).toBeTruthy();
  fireEvent.click(button('自动排布'));
  expect(localStorage.getItem(layoutKey)).toBeNull();

  fireEvent.click(button('全屏'));
  expect(button('退出全屏')).toBeVisible();
  expect(minimap()).toBeInTheDocument();
  fireEvent.keyDown(window, { key: 'Escape' });
  expect(button('全屏')).toBeVisible();
  fireEvent.click(button('收起拓扑'));
  expect(document.querySelector('.topo-svg')).toBeNull();
  fireEvent.click(button('展开拓扑'));
  expect(document.querySelector('.topo-svg')).toBeInTheDocument();
});

it('pans the background and minimap, anchors wheel zoom on the cursor, and limits its range', () => {
  mountCanvas();
  const svg = document.querySelector<SVGSVGElement>('.topo-svg')!;
  expect(minimap()).toBeNull();
  const before = camera(svg);
  drag(svg, [130, 80], [170, 96]);
  const [x, y, scale] = camera(svg);
  expect(x - before[0]).toBeCloseTo(40);
  expect(y - before[1]).toBeCloseTo(16);
  expect(minimap()).toBeInTheDocument();

  const wheel = new WheelEvent('wheel', { bubbles: true, cancelable: true, clientX: 250, clientY: 50, deltaY: -100, ctrlKey: true });
  fireEvent(svg, wheel);
  const [zx, zy, newScale] = camera(svg);
  expect(wheel.defaultPrevented).toBe(true);
  expect(newScale).toBeGreaterThan(scale);
  expect((250 - zx) / newScale).toBeCloseTo((250 - x) / scale);
  expect((50 - zy) / newScale).toBeCloseTo((50 - y) / scale);
  drag(minimap()!, [45, 30], [120, 56]);
  expect(camera(svg)[0]).not.toBeCloseTo(zx);
  for (let i = 0; i < 30; i++) fireEvent.wheel(svg, { deltaY: -400 });
  expect(zoom()).toBe(250);
  for (let i = 0; i < 30; i++) fireEvent.wheel(svg, { deltaY: 400 });
  expect(zoom()).toBe(35);
  expect(localStorage.getItem(layoutKey)).toBeNull();
});

it('persists remote and local drags, while clicks within the five-pixel threshold still select', () => {
  const first = mountCanvas();
  const remote = button('聚焦节点 node-0');
  const local = button('编辑本机 local 备注与标签');
  const original = remote.getAttribute('transform');
  drag(remote, [60, 80], [63, 82]);
  fireEvent.click(remote, { detail: 1 });
  expect(first.props.onFocusNode).toHaveBeenCalledTimes(1);
  expect(localStorage.getItem(layoutKey)).toBeNull();
  drag(remote, [60, 80], [92, 112]);
  fireEvent.click(remote, { detail: 1 });
  expect(first.props.onFocusNode).toHaveBeenCalledTimes(1);
  drag(local, [60, 80], [122, 94]);
  expect(first.props.onEditLocalMeta).not.toHaveBeenCalled();
  const saved = JSON.parse(localStorage.getItem(layoutKey)!);
  expect(Object.keys(saved).sort()).toEqual(['local', 'node-0']);
  const moved = remote.getAttribute('transform');
  expect(moved).not.toBe(original);
  first.unmount();
  mountCanvas();
  expect(button('聚焦节点 node-0')).toHaveAttribute('transform', moved);
  fireEvent.click(button('自动排布'));
  expect(button('聚焦节点 node-0')).toHaveAttribute('transform', original);
});

it('clusters large meshes by primary tag and keeps every peer accessible', () => {
  mountCanvas(24, { focusedNode: 'node-1', exitNode: {
    advertise: false, mode: 'proxy', use_node: 'node-0', allow_lan: true,
    exit_proxy_port: 7736, os_route_active: false, proxy_active: true, local_proxy_bound: '127.0.0.1:8123',
  } });
  expect(minimap()).toBeInTheDocument();
  const labels = Array.from(document.querySelectorAll('.topo-cluster text'), el => el.textContent);
  expect(labels.sort()).toEqual(['#Home', '#Lab', '#未分组'].sort());
  expect(screen.getAllByRole('button', { name: /^聚焦节点 node-/ })).toHaveLength(24);
  expect(screen.getByText('应用代理')).toBeInTheDocument();
  expect(minimap()!.querySelectorAll('circle')).toHaveLength(25);
  expect(minimap()!.querySelector('.topo-mini-exit')).toBeInTheDocument();
  expect(document.querySelectorAll('.topo-strand-group .strand-primary')).toHaveLength(24);
  expect(document.querySelectorAll('.strand-backup')).toHaveLength(2);
  fireEvent.pointerOver(button('聚焦节点 node-2'));
  expect(document.querySelectorAll('.strand-backup')).toHaveLength(3);
  fireEvent.pointerOut(button('聚焦节点 node-2'));
  expect(document.querySelectorAll('.strand-backup')).toHaveLength(2);
});

it('renders four peers in the stacked view and marks a local exit', () => {
  mountCanvas(4, { exitNode: {
    advertise: true, mode: 'tun', allow_lan: true, exit_proxy_port: 7736,
    os_route_active: true, proxy_active: false,
  } });
  expect(document.querySelector('.topo-cluster')).toBeNull();
  expect(button('编辑本机 local 备注与标签')).toHaveTextContent('提供出口');
  expect(button('聚焦节点 node-0')).toHaveTextContent('EXIT');
});

it('keeps layout controls usable with unreadable or unavailable storage', () => {
  localStorage.setItem(layoutKey, '{');
  const first = mountCanvas();
  expect(button('聚焦节点 node-0')).toBeVisible();
  first.unmount();
  const denied = () => { throw new DOMException('Storage is disabled', 'SecurityError'); };
  vi.stubGlobal('localStorage', { getItem: denied, setItem: denied, removeItem: denied });
  mountCanvas();
  const node = button('聚焦节点 node-0');
  const original = node.getAttribute('transform');
  drag(node, [40, 60], [72, 90]);
  expect(node.getAttribute('transform')).not.toBe(original);
  fireEvent.click(button('自动排布'));
  expect(node.getAttribute('transform')).toBe(original);
});

it('fits a dense mesh on a phone and keeps the same point under the cursor at full magnification', () => {
  const size = { width: 362, height: 452 };
  const scene = makeScene('local', makeNodes(30), 'node-0', size.width, {});
  const fitted = fitCamera(scene, size);
  const center = { x: size.width / 2, y: size.height / 2 };
  const anchor = { x: 100, y: 74 };
  const worldAtAnchor = (view: Camera) => [
    ((anchor.x - view.tx) / view.zoom - center.x) / view.unit,
    ((anchor.y - view.ty) / view.zoom - center.y) / view.unit,
  ];
  expect(fitted.zoom).toBe(0.35);
  for (const box of [...scene.positions.values(), scene.egress!]) {
    const left = fitted.tx + (center.x + box.x * fitted.unit) * fitted.zoom;
    const top = fitted.ty + (center.y + box.y * fitted.unit) * fitted.zoom;
    expect(left).toBeGreaterThan(0);
    expect(top).toBeGreaterThan(0);
    expect(left + box.width * fitted.unit * fitted.zoom).toBeLessThan(size.width);
    expect(top + box.height * fitted.unit * fitted.zoom).toBeLessThan(size.height);
  }
  const full = zoomAt(fitted, 2.5, anchor, center);
  expect(full.unit * full.zoom).toBe(2.5);
  const [x, y] = worldAtAnchor(fitted);
  expect(worldAtAnchor(full)[0]).toBeCloseTo(x);
  expect(worldAtAnchor(full)[1]).toBeCloseTo(y);
});

it('centers a remote device and returns to the fitted scene without moving nodes', () => {
  const { props, container } = mountCanvas(8);
  const svg = container.querySelector<SVGSVGElement>('.topo-svg')!;
  const fitted = camera(svg);
  const locate = screen.getByRole('combobox', {name:'定位设备'});
  fireEvent.change(locate, {target:{value:'node-4'}});
  expect(props.onFocusNode).toHaveBeenCalledWith('node-4');
  expect(zoom()).toBe(100);
  expect(camera(svg)).not.toEqual(fitted);
  fireEvent.click(button('适应画布'));
  expect(camera(svg)).toEqual(fitted);
  expect(localStorage.getItem(layoutKey)).toBeNull();
});

it('does not promote an up link to primary without a live session and a primary route', () => {
  const nodes = makeNodes(2);
  nodes[0].peer.session_ids = [];
  nodes[1].peer.links[0].primary = false;
  const {container} = mountCanvas(2, {nodes});
  expect(container.querySelectorAll('.topo-strand-group .strand-primary')).toHaveLength(0);
  expect(container.querySelectorAll('.topo-strand-group .strand-down')).toHaveLength(2);
});
