import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent } from 'react';
import { Button } from '@ui-sdk/react/button';
import { Dialog, DialogContent } from '@ui-sdk/react/dialog';
import { pathLabel, fmtMs, type ExitNodeStatus, type Peer } from './api';
import { card, fitCamera, makeScene, maxZoom, minZoom, zoomAt, type Box, type Camera, type Offsets, type Point } from './topology-layout';
import { exitProblem, reachable, useInspection } from './ExitHealth';
import { TopologyMinimap } from './TopologyMinimap';

export interface TopologyNode {
  name: string;
  ip: string;
  note?: string | null;
  tags: string[];
  peer: Peer;
  visible: boolean;
}

function ellipsizeNote(text: string, maxUnits: number): string {
  let units = 0;
  let cut = 0;
  for (const ch of text) {
    const w = ch.charCodeAt(0) > 0x2e7f ? 2 : 1.05;
    if (units + w > maxUnits) return `${text.slice(0, cut).trimEnd()}…`;
    units += w;
    cut += ch.length;
  }
  return text;
}

const layoutKey = 'braid-topo-layout-v1';

function readOffsets(): Offsets {
  try {
    const stored = JSON.parse(localStorage.getItem(layoutKey) ?? '{}');
    return Object.fromEntries(Object.entries(stored).filter(([, point]) => point !== null && typeof point === 'object'
      && 'x' in point && Number.isFinite(point.x) && 'y' in point && Number.isFinite(point.y))) as Offsets;
  } catch { return {}; }
}

function saveOffsets(offsets: Offsets) {
  try {
    if (Object.keys(offsets).length) localStorage.setItem(layoutKey, JSON.stringify(offsets));
    else localStorage.removeItem(layoutKey);
  } catch { /* The current session can still keep its layout. */ }
}

function Braid({ hub, box, node, detailed, activeExit, stacked, highlight }: {
  hub: Box; box: Box; node: TopologyNode; detailed: boolean; activeExit: boolean; stacked: boolean; highlight: boolean;
}) {
  const links = node.peer.links.filter(link => link.state === 'up').sort((a, b) =>
    (a.rtt_ms ?? Infinity) - (b.rtt_ms ?? Infinity) || a.id.localeCompare(b.id));
  const primary = reachable(node.peer) ? links.find(link => link.primary) : undefined;
  const backup = primary ? links.find(link => link.backup && link !== primary) : undefined;
  const candidates = links.filter(link => link !== primary && link !== backup);
  const dx = box.x - hub.x;
  const dy = box.y - hub.y;
  const horizontal = (stacked && Math.abs(dx) > card.width) || Math.abs(dx) / card.width >= Math.abs(dy) / card.height;
  const sx = hub.x + hub.width / 2 + (horizontal ? Math.sign(dx) * hub.width / 2 : 0);
  const sy = hub.y + hub.height / 2 + (horizontal ? 0 : Math.sign(dy) * hub.height / 2);
  const ex = box.x + box.width / 2 - (horizontal ? Math.sign(dx) * box.width / 2 : 0);
  const ey = box.y + box.height / 2 - (horizontal ? 0 : Math.sign(dy) * box.height / 2);
  const mx = (sx + ex) / 2;
  const my = (sy + ey) / 2;
  const curve = (bend: number) => horizontal
    ? `M ${sx} ${sy} C ${mx} ${sy + bend} ${mx} ${ey - bend} ${ex} ${ey}`
    : `M ${sx} ${sy} C ${sx + bend} ${my} ${ex - bend} ${my} ${ex} ${ey}`;
  return (
    <g className="topo-strand-group" opacity={activeExit ? 1 : !node.visible ? 0.18 : highlight ? 1 : 0.65} aria-hidden="true">
      {detailed && primary && candidates.map((link, i) => <path key={link.id} d={curve((i % 2 ? -1 : 1) * (26 + i * 7))} className="strand-cand" />)}
      {detailed && backup && <path d={curve(-18)} className="strand-backup" />}
      <path d={curve(0)} className={activeExit ? 'strand-primary topo-exit-link' : primary ? 'strand-primary' : 'strand-down'} />
      {!activeExit && detailed && primary && <path d={curve(0)} className="strand-flow" />}
      {stacked && primary && horizontal && Math.abs(ex - sx) > 128 && (
        <g transform={`translate(${mx} ${my - (dy > 0 ? -16 : 16)})`}>
          <rect x="-55" y="-10" width="110" height="20" rx="10" className="topo-pill-bg" />
          <text y="4" textAnchor="middle" className="topo-pill-text mono">{pathLabel(primary)} {fmtMs(primary.rtt_ms).replace(' ms', 'ms')}</text>
        </g>
      )}
    </g>
  );
}

interface Gesture {
  id: number; start: Point; camera: Camera; name?: string;
  origin: Point; moved: boolean; lastOffset?: Point;
}

export function Topology({
  localName, localIp, localNote, localTags, nodes, exitNode, totalUpLinks, totalLinks, bestRtt,
  focusedNode, collapsed, onToggleCollapse, onFocusNode, onEditLocalMeta,
}: {
  localName: string; localIp: string; localNote?: string | null; localTags: string[];
  nodes: TopologyNode[]; exitNode?: ExitNodeStatus; totalUpLinks: number; totalLinks: number;
  bestRtt: number | null; focusedNode: string | null; collapsed: boolean; onToggleCollapse: () => void;
  onFocusNode: (name: string) => void; onEditLocalMeta: () => void;
}) {
  const [svg, setSvg] = useState<SVGSVGElement | null>(null);
  const sectionRef = useRef<HTMLElement>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const fullscreenButton = useRef<HTMLButtonElement>(null);
  const returnTo = useRef<{ height: number; x: number; y: number; camera: Camera | null } | null>(null);
  const canvasId = useId();
  const [fullscreen, setFullscreen] = useState(false);
  const [hovered, setHovered] = useState<string | null>(null);
  const [offsets, setOffsets] = useState<Offsets>(readOffsets);
  const [manualCamera, setCamera] = useState<Camera | null>(null);
  const [size, setSize] = useState({ width: 960, height: 260 });
  const gesture = useRef<Gesture | null>(null);
  const suppressClick = useRef(false);
  const height = nodes.length > 4 ? 452 : Math.max(218, nodes.length * 90 + 44);
  const selected = exitNode?.use_node;
  const inspection = useInspection();
  const endpoint = !inspection?.warning && selected && exitNode && !exitProblem(exitNode, nodes.find(n => n.name === selected)?.peer) ? selected : null;
  const systemExit = exitNode?.mode === 'tun' ? endpoint : null;
  const scene = useMemo(() => makeScene(localName, nodes, systemExit, size.width, offsets),
    [localName, nodes, systemExit, size.width, offsets]);
  const fitted = fitCamera(scene, size);
  const camera = manualCamera ?? fitted;
  const { tx, ty, zoom, unit } = camera;
  const center = { x: size.width / 2, y: size.height / 2 };
  const hub = scene.positions.get(localName)!;
  const showMap = nodes.length > 4 || fullscreen || (manualCamera != null
    && (Math.abs(zoom - 1) > 0.02 || Math.abs(tx) > 8 || Math.abs(ty) > 8));

  useLayoutEffect(() => {
    if (!svg) return;
    function measure() {
      const rect = svg!.getBoundingClientRect();
      if (rect.width && rect.height) setSize(old => old.width === rect.width && old.height === rect.height
        ? old : { width: rect.width, height: rect.height });
    }
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(svg);
    return () => observer.disconnect();
  }, [svg]);

  useEffect(() => {
    if (!svg) return;
    function wheel(event: WheelEvent) {
      event.preventDefault();
      if (gesture.current) return;
      const rect = svg!.getBoundingClientRect();
      const delta = event.deltaY * (event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? size.height : 1);
      const factor = Math.exp(-delta * (event.ctrlKey ? 0.009 : 0.002));
      const anchor = { x: event.clientX - rect.left, y: event.clientY - rect.top };
      setCamera(previous => {
        const current = previous ?? fitted;
        return zoomAt(current, current.zoom * factor, anchor, { x: size.width / 2, y: size.height / 2 });
      });
    }
    svg.addEventListener('wheel', wheel, { passive: false });
    return () => svg.removeEventListener('wheel', wheel);
  }, [svg, fitted.tx, fitted.ty, fitted.zoom, fitted.unit, size.height, size.width]);

  function exitFullscreen() {
    setFullscreen(false);
    setCamera(returnTo.current?.camera ?? null);
  }

  useLayoutEffect(() => {
    if (!fullscreen) {
      const previous = returnTo.current;
      if (previous) {
        const target = fullscreenButton.current ?? sectionRef.current?.querySelector<HTMLButtonElement>('[aria-expanded]');
        target?.focus({ preventScroll: true });
        if (window.scrollX !== previous.x || window.scrollY !== previous.y) window.scrollTo(previous.x, previous.y);
        returnTo.current = null;
      }
      return;
    }

    const escape = (event: globalThis.KeyboardEvent) => {
      const activeDialog = document.activeElement?.closest('[role="dialog"], [role="alertdialog"]');
      if (event.key === 'Escape' && !event.defaultPrevented && (!activeDialog || activeDialog === dialogRef.current)) {
        event.preventDefault(); exitFullscreen();
      }
    };
    window.addEventListener('keydown', escape);
    return () => window.removeEventListener('keydown', escape);
  }, [fullscreen]);

  function pointerDown(event: PointerEvent<SVGSVGElement>) {
    if (event.button !== 0 || gesture.current) return;
    const node = (event.target as Element).closest<SVGGElement>('[data-node]');
    const name = node?.dataset.node;
    gesture.current = {
      id: event.pointerId, start: { x: event.clientX, y: event.clientY }, camera, name,
      origin: name && offsets[name] ? offsets[name] : { x: 0, y: 0 }, moved: false,
    };
    suppressClick.current = false;
    (node ?? event.currentTarget).setPointerCapture?.(event.pointerId);
  }

  function pointerMove(event: PointerEvent<SVGSVGElement>) {
    const drag = gesture.current;
    if (!drag || event.pointerId !== drag.id) return;
    const dx = event.clientX - drag.start.x;
    const dy = event.clientY - drag.start.y;
    if (!drag.moved && Math.hypot(dx, dy) < 5) return;
    drag.moved = true;
    suppressClick.current = true;
    if (drag.name) {
      const scale = drag.camera.zoom * drag.camera.unit;
      const offset = { x: drag.origin.x + dx / scale, y: drag.origin.y + dy / scale };
      drag.lastOffset = offset;
      setOffsets({ ...offsets, [drag.name]: offset });
      setCamera(drag.camera);
    } else {
      setCamera({ ...drag.camera, tx: drag.camera.tx + dx, ty: drag.camera.ty + dy });
    }
  }

  function pointerEnd(event: PointerEvent<SVGSVGElement>) {
    const drag = gesture.current;
    if (!drag || drag.id !== event.pointerId) return;
    if (drag.name && drag.lastOffset) saveOffsets({ ...offsets, [drag.name]: drag.lastOffset });
    gesture.current = null;
  }

  function keyboard(event: KeyboardEvent<SVGSVGElement>) {
    const step = event.shiftKey ? 80 : 32;
    const moves: Record<string, Point> = {
      ArrowLeft: { x: step, y: 0 }, ArrowRight: { x: -step, y: 0 },
      ArrowUp: { x: 0, y: step }, ArrowDown: { x: 0, y: -step },
    };
    const move = moves[event.key];
    if (move) setCamera({ ...camera, tx: tx + move.x, ty: ty + move.y });
    else if (event.key === '+' || event.key === '=') setCamera(zoomAt(camera, zoom * 1.2, center));
    else if (event.key === '-') setCamera(zoomAt(camera, zoom / 1.2, center));
    else return;
    event.preventDefault();
  }

  function toggleFullscreen() {
    if (fullscreen) { exitFullscreen(); return; }
    returnTo.current = {
      height: sectionRef.current!.getBoundingClientRect().height,
      x: window.scrollX, y: window.scrollY, camera: manualCamera,
    };
    setFullscreen(true);
    setCamera(null);
  }
  function autoLayout() { setOffsets({}); saveOffsets({}); setCamera(null); }
  const nodeCards = [
    { name: localName, ip: localIp, note: localNote, tags: localTags, visible: true, peer: null },
    ...nodes,
  ];
  function locate(name: string) {
    const point = scene.positions.get(name);
    if (!point) return;
    setCamera({ ...fitted, zoom: 1, unit: 1, tx: -point.x - card.width / 2, ty: -point.y - card.height / 2 });
    if (name !== localName) onFocusNode(name);
  }
  const proxy = exitNode?.local_proxy_bound;

  const content = (<>
      <div className={`topo-bar${collapsed ? ' collapsed' : ''}`}>
        {!collapsed && <div className="topo-legend mono">
          <span className="topo-legend-item"><i className="legend-primary" aria-hidden="true" />主线</span>
          <span className="topo-legend-item"><i className="legend-backup" aria-hidden="true" />备线</span>
          <span className="topo-legend-item"><i className="legend-cand" aria-hidden="true" />候选</span>
        </div>}
        <span className="topo-summary">
          {nodes.length} 台节点 · {totalUpLinks}/{totalLinks} 条路径在线{bestRtt != null ? ` · 最快 ${bestRtt.toFixed(1)} ms` : ''}
        </span>
        <div className="topo-controls" role="group" aria-label="拓扑画布工具">
          {!collapsed && <>
            <select aria-label="定位设备" className="topo-locate" value="" onChange={event => locate(event.target.value)}>
              <option disabled value="">定位设备</option>
              {nodeCards.map(n => <option key={n.name} value={n.name}>{n.name}{!n.peer ? ' · 本机' : ''}</option>)}
            </select>
            <div className="topo-zoom-controls">
              <Button data-variant="ghost" aria-label="缩小" disabled={zoom <= minZoom} onClick={() => setCamera(zoomAt(camera, zoom / 1.2, center))}>−</Button>
              <Button data-variant="ghost" aria-label="重置缩放" title="重置为 100%" onClick={() => setCamera(zoomAt(camera, 1, center))}>{Math.round(zoom * 100)}%</Button>
              <Button data-variant="ghost" aria-label="放大" disabled={zoom >= maxZoom} onClick={() => setCamera(zoomAt(camera, zoom * 1.2, center))}>+</Button>
            </div>
            <Button data-variant="ghost" aria-label="适应画布" onClick={() => setCamera(null)}>适应画布</Button>
            <Button data-variant="ghost" aria-label="自动排布" data-agent-confirm="确定清除手动布局并重新排布所有节点？" onClick={autoLayout}>自动排布</Button>
            <Button ref={fullscreenButton} data-variant="ghost" aria-label={fullscreen ? '退出全屏' : '全屏'} aria-pressed={fullscreen} onClick={toggleFullscreen}>{fullscreen ? '退出全屏' : '全屏'}</Button>
          </>}
          <Button data-variant="ghost" aria-label={collapsed ? '展开拓扑' : '收起拓扑'} aria-expanded={!collapsed} aria-controls={canvasId}
            onClick={() => { if (fullscreen) toggleFullscreen(); onToggleCollapse(); }}>{collapsed ? '展开拓扑' : '收起拓扑'}</Button>
        </div>
      </div>

      {!collapsed && <div className="topo-viewport" id={canvasId} style={{ height: fullscreen ? 'calc(100dvh - 84px)' : height }}>
        <svg ref={setSvg} className="topo-svg" role="group" tabIndex={0} aria-label={`${localName} 到 ${nodes.length} 台节点的编织拓扑`}
          style={{ backgroundPosition: `${tx}px ${ty}px`, backgroundSize: `${20 * zoom}px ${20 * zoom}px` }}
          onPointerDown={pointerDown} onPointerMove={pointerMove} onPointerUp={pointerEnd}
          onPointerCancel={pointerEnd} onLostPointerCapture={pointerEnd} onKeyDown={keyboard}>
          <defs>
            <clipPath id={`${canvasId}-name`}><rect x="24" width={card.width - 76} height="35" /></clipPath>
            <clipPath id={`${canvasId}-detail`}><rect x="14" width={card.width - 28} height={card.height} /></clipPath>
            <clipPath id={`${canvasId}-peer-badge`}><rect x="14" width={card.width - 68} height={card.height} /></clipPath>
            <clipPath id={`${canvasId}-local-badge`}><rect x="14" width={card.width - 104} height={card.height} /></clipPath>
          </defs>
          <g transform={`translate(${tx} ${ty}) scale(${zoom})`}>
            <g transform={`translate(${center.x} ${center.y}) scale(${unit})`}>
              {scene.clusters.map(cluster => <g key={cluster.tag} className="topo-cluster">
                <rect x={cluster.x} y={cluster.y} width={cluster.width} height={cluster.height} rx="5" />
                <text x={cluster.x + 12} y={cluster.y + 17} className="mono">#{cluster.tag.slice(0, 19)}</text>
              </g>)}
              {nodes.map(node => {
                const activeExit = endpoint === node.name;
                const highlight = activeExit || node.name === hovered || node.name === focusedNode;
                return <Braid key={node.name} hub={hub} box={scene.positions.get(node.name)!} node={node}
                  detailed={nodes.length <= 5 || highlight} activeExit={activeExit} stacked={nodes.length <= 4} highlight={highlight} />;
              })}
              {scene.egress && exitNode?.use_node && (() => {
                const pill = scene.egress;
                const x = scene.positions.get(exitNode.use_node)!.x + card.width;
                const y = pill.y + pill.height / 2;
                const path = `M ${x} ${y} H ${pill.x - 3}`;
                return <g className="topo-egress">
                  <path d={path} className="strand-primary topo-exit-link" />
                  <path d={`M ${pill.x - 9} ${y - 4} l 6 4 -6 4`} className="topo-egress-arrow" />
                  <rect {...pill} rx="4" className="topo-egress-box" />
                  <text x={pill.x + 12} y={pill.y + 18} className="topo-egress-title mono">系统路由</text>
                  <text x={pill.x + 12} y={pill.y + 34} className="topo-node-sub mono">IPv4 已安装</text>
                </g>;
              })()}
              {nodeCards.map(node => {
                const { x, y } = scene.positions.get(node.name)!;
                const isExit = node.name === endpoint;
                const up = node.peer?.links.filter(link => link.state === 'up').length ?? 0;
                const active = reachable(node.peer ?? undefined);
                const route = active && node.peer?.links.find(link => link.primary && link.state === 'up');
                const pending = node.peer?.links.some(link => link.state === 'handshaking' || link.state === 'suspect');
                const viaProxy = endpoint && exitNode?.mode === 'proxy';
                const badge = node.peer
                  ? (isExit && viaProxy ? '应用代理' : node.peer.can_exit ? 'EXIT' : '')
                  : exitNode?.advertise ? '提供出口' : viaProxy && proxy ? `代理 ${proxy.split(':').pop()}` : '';
                const compactBadge = badge === 'EXIT';
                const activate = () => node.peer ? onFocusNode(node.name) : onEditLocalMeta();
                return <g key={node.name} data-node={node.name} transform={`translate(${x} ${y})`}
                  opacity={node.visible || isExit ? 1 : 0.25} className="topo-node-btn" role="button" tabIndex={0}
                  aria-label={node.peer ? `聚焦节点 ${node.name}` : `编辑本机 ${node.name} 备注与标签`}
                  onPointerEnter={() => setHovered(node.name)} onPointerLeave={() => setHovered(null)}
                  onFocus={() => setHovered(node.name)} onBlur={() => setHovered(null)}
                  onClick={event => { if (!suppressClick.current || event.detail === 0) activate(); }}
                  onKeyDown={event => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); activate(); } }}>
                  <rect {...card} rx="12" className={`topo-node-box${!node.peer ? ' local' : ''}${node.name === focusedNode && node.visible ? ' focused' : ''}${isExit ? ' is-exit' : ''}`} />
                  <circle cx="14" cy="19" r="3.5" className={!node.peer || active ? 'topo-dot-ok' : pending ? 'topo-dot-warn' : 'topo-dot-idle'} />
                  <text x="25" y="24" className="topo-node-name mono" clipPath={`url(#${canvasId}-name)`}>{node.name}</text>
                  <text x={card.width - 13} y="23" textAnchor="end" className={node.peer ? 'topo-node-ratio mono' : 'topo-local-badge-text'}>{node.peer ? `${up}/${node.peer.links.length}` : '本机'}</text>
                  <text x="14" y="44" className={`topo-node-note${node.note ? ' has-note' : ''}`}
                    clipPath={`url(#${canvasId}-${badge ? (compactBadge ? 'peer-badge' : 'local-badge') : 'detail'})`}>
                    {ellipsizeNote(node.note || (node.peer ? route ? pathLabel(route) + (route.relay && !route.direct_kind ? ' · 中继' : '') + ' · ' + fmtMs(route.rtt_ms) : pending ? '正在探测' : '未连通' : '点击添加本机备注'), badge ? (compactBadge ? 21 : 15) : 28)}
                  </text>
                  {badge && <g className="topo-exit-badge">
                    <rect x={card.width - (compactBadge ? 49 : 84)} y="30" width={compactBadge ? 36 : 71} height="18" rx="2" />
                    <text x={card.width - (compactBadge ? 31 : 48.5)} y="43" textAnchor="middle" className="mono">{badge}</text>
                  </g>}
                  <text x="14" y="63" className="topo-node-sub mono" clipPath={`url(#${canvasId}-detail)`}>{[node.ip, ...node.tags.slice(0, 2).map(t => `#${t}`)].join(' · ')}</text>
                </g>;
              })}
            </g>
          </g>
        </svg>
        {showMap && <TopologyMinimap positions={scene.positions} bounds={scene.bounds} camera={camera} size={size}
          localName={localName} exitName={endpoint}
          onCenter={point => setCamera({ ...camera, tx: center.x - (center.x + point.x * unit) * zoom, ty: center.y - (center.y + point.y * unit) * zoom })} />}
      </div>}
    </>
  );
  return (
    <section ref={sectionRef} className="topo-stage surface" aria-label="网络拓扑"
      style={fullscreen ? { height: returnTo.current?.height } : undefined}>
      {fullscreen
        ? <Dialog open onOpenChange={open => { if (!open) exitFullscreen(); }}>
            <DialogContent ref={dialogRef} className="topo-fullscreen" aria-label="全屏拓扑"
              initialFocus={() => fullscreenButton.current}>{content}</DialogContent>
          </Dialog>
        : content}
    </section>
  );
}
