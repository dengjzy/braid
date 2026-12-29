import { useRef, type PointerEvent } from 'react';
import { boundsOf, mapSize, type Box, type Camera, type Point, type Size } from './topology-layout';

export function TopologyMinimap({ positions, bounds, size, camera, localName, exitName, onCenter }: {
  positions: Map<string, Box>; bounds: Box; size: Size; camera: Camera;
  localName: string; exitName?: string | null; onCenter: (point: Point) => void;
}) {
  const viewport = {
    x: (-camera.tx / camera.zoom - size.width / 2) / camera.unit,
    y: (-camera.ty / camera.zoom - size.height / 2) / camera.unit,
    width: size.width / (camera.zoom * camera.unit),
    height: size.height / (camera.zoom * camera.unit),
  };
  const extent = boundsOf([bounds, viewport]);
  const scale = Math.min((mapSize.width - 14) / extent.width, (mapSize.height - 14) / extent.height);
  const projection = {
    scale, x: (mapSize.width - extent.width * scale) / 2 - extent.x * scale,
    y: (mapSize.height - extent.height * scale) / 2 - extent.y * scale,
  };
  // Keep the miniature's coordinate system stationary underneath a moving pointer.
  const drag = useRef<{ pointerId: number; projection: typeof projection } | null>(null);
  const map = drag.current?.projection ?? projection;
  function seek(event: PointerEvent<SVGSVGElement>) {
    if (drag.current?.pointerId !== event.pointerId) return;
    const rect = event.currentTarget.getBoundingClientRect();
    const x = (event.clientX - rect.left) * mapSize.width / (rect.width || mapSize.width);
    const y = (event.clientY - rect.top) * mapSize.height / (rect.height || mapSize.height);
    onCenter({ x: (x - map.x) / map.scale, y: (y - map.y) / map.scale });
  }
  return (
    <svg className="topo-minimap" viewBox={`0 0 ${mapSize.width} ${mapSize.height}`}
      role="button" tabIndex={0} aria-label="拓扑缩略图"
      onPointerDown={event => {
        if (drag.current || event.button !== 0) return;
        drag.current = { pointerId: event.pointerId, projection };
        event.currentTarget.setPointerCapture?.(event.pointerId);
        seek(event);
      }}
      onPointerMove={seek}
      onPointerUp={event => { if (drag.current?.pointerId === event.pointerId) { seek(event); drag.current = null; } }}
      onLostPointerCapture={() => { drag.current = null; }}
      onPointerCancel={() => { drag.current = null; }}
      onKeyDown={event => {
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault();
          onCenter({ x: bounds.x + bounds.width / 2, y: bounds.y + bounds.height / 2 });
        }
      }}
    >
      <rect x={map.x + viewport.x * map.scale} y={map.y + viewport.y * map.scale}
        width={viewport.width * map.scale} height={viewport.height * map.scale} className="topo-mini-window" />
      {Array.from(positions, ([name, box]) => (
        <circle key={name} cx={map.x + (box.x + box.width / 2) * map.scale}
          cy={map.y + (box.y + box.height / 2) * map.scale} r={name === localName || name === exitName ? 3 : 2}
          className={name === localName ? 'topo-mini-hub' : name === exitName ? 'topo-mini-exit' : 'topo-mini-peer'} />
      ))}
    </svg>
  );
}
