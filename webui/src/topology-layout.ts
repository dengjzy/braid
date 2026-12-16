export interface Point { x: number; y: number }
export interface Size { width: number; height: number }
export type Box = Point & Size;
export type Offsets = Record<string, Point>;
export type Camera = { tx: number; ty: number; zoom: number; unit: number; minUnit: number };
export const card = { width: 206, height: 74 };
export const mapSize = { width: 148, height: 92 };
export const minZoom = 0.35;
export const maxZoom = 2.5;
const terminal = { width: 130, height: 44 };
const terminalGap = 34;
const gapX = 18;
const gapY = 16;

export function boundsOf(boxes: Box[]): Box {
  const x = Math.min(...boxes.map(b => b.x));
  const y = Math.min(...boxes.map(b => b.y));
  return {
    x, y, width: Math.max(...boxes.map(b => b.x + b.width)) - x,
    height: Math.max(...boxes.map(b => b.y + b.height)) - y,
  };
}

function terminalBox(box: Box): Box {
  return { ...terminal, x: box.x + box.width + terminalGap, y: box.y + (box.height - terminal.height) / 2 };
}

function frame(boxes: Box[]): Box {
  const box = boundsOf(boxes);
  return { x: box.x - 12, y: box.y - 27, width: box.width + 24, height: box.height + 39 };
}

type LayoutNode = { name: string; tags: string[] };

function groupedCards(nodes: LayoutNode[], exitName?: string | null) {
  const groups = new Map<string, string[]>();
  for (const node of nodes) {
    const tag = node.tags[0] || '未分组';
    if (!groups.has(tag)) groups.set(tag, []);
    groups.get(tag)!.push(node.name);
  }
  return Array.from(groups, ([tag, names]) => {
    const positions = new Map<string, Box>();
    // A lone tag occupies the whole ring around the hub.
    if (groups.size === 1) {
      const radius = Math.max(1.35, 1 / (2 * Math.sin(Math.PI / names.length)));
      const first = Math.max(0, names.indexOf(exitName ?? ''));
      names.forEach((name, index) => {
        const angle = (index - first) * 2 * Math.PI / names.length;
        positions.set(name, {
          ...card, x: radius * (card.width + 70) * Math.cos(angle) - card.width / 2,
          y: radius * (card.height + 66) * Math.sin(angle) - card.height / 2,
        });
      });
    } else {
      const ordered = [...names];
      const columns = Math.ceil(Math.sqrt(ordered.length / 2));
      if (exitName && columns > 1) {
        const idx = ordered.indexOf(exitName);
        if (idx >= 0 && idx % columns !== columns - 1) {
          const target = Math.min(ordered.length - 1, columns - 1);
          [ordered[idx], ordered[target]] = [ordered[target], ordered[idx]];
        }
      }
      const widths = Array.from({ length: columns }, (_, col) =>
        card.width + (ordered.some((name, i) => name === exitName && i % columns === col) ? terminal.width + terminalGap : 0));
      ordered.forEach((name, index) => {
        const col = index % columns;
        const x = widths.slice(0, col).reduce((sum, width) => sum + width + gapX, 0);
        positions.set(name, { ...card, x, y: Math.floor(index / columns) * (card.height + gapY) });
      });
    }
    const boxes = Array.from(positions.values());
    const exit = exitName && positions.get(exitName);
    if (exit) boxes.push(terminalBox(exit));
    const box = frame(boxes);
    // Pack sectors in card-width/card-height units to suit a wide instrument panel.
    const radius = Math.hypot(box.width / (card.width + gapX), box.height / (card.height + gapY)) / 2 + 0.18;
    return { tag, names, positions, box, radius };
  });
}

export function makeScene(localName: string, nodes: LayoutNode[], exitName: string | null | undefined, width: number, offsets: Offsets) {
  const positions = new Map<string, Box>([[localName, { ...card, x: -card.width / 2, y: -card.height / 2 }]]);
  const groups = nodes.length > 4 ? groupedCards(nodes, exitName) : [];
  if (groups.length) {
    // Each group has its own wedge, wide enough for its frame and its exit terminal.
    let radius = Math.max(...groups.map(g => g.radius)) + 0.95;
    const halfAngle = (r: number) => Math.asin(r / radius);
    while (groups.reduce((sum, group) => sum + halfAngle(group.radius), 0) > Math.PI) radius *= 1.06;
    const spare = (2 * Math.PI - groups.reduce((sum, g) => sum + 2 * halfAngle(g.radius), 0)) / groups.length;
    let angle = -halfAngle(groups[0].radius);
    for (const group of groups) {
      angle += halfAngle(group.radius);
      const dx = groups.length === 1 ? 0 : radius * (card.width + gapX) * Math.cos(angle) - group.box.x - group.box.width / 2;
      const dy = groups.length === 1 ? 0 : radius * (card.height + gapY) * Math.sin(angle) - group.box.y - group.box.height / 2;
      group.positions.forEach((box, name) => positions.set(name, { ...box, x: box.x + dx, y: box.y + dy }));
      angle += halfAngle(group.radius) + spare;
    }
  } else {
    const terminalWidth = exitName && nodes.some(n => n.name === exitName) ? terminal.width + terminalGap : 0;
    const linkWidth = Math.max(92, Math.min(392, width - 2 * card.width - terminalWidth - 96));
    nodes.forEach((node, index) => positions.set(node.name, {
      ...card, x: card.width / 2 + linkWidth,
      y: (index - (nodes.length - 1) / 2) * (card.height + gapY) - card.height / 2,
    }));
  }

  function decorations() {
    const exit = exitName && positions.get(exitName);
    const egress = exit ? terminalBox(exit) : null;
    const clusters = groups.map(({ tag, names }) => {
      const boxes = names.map(name => positions.get(name)!);
      return { tag, ...frame(boxes) };
    });
    const bounds = boundsOf([...positions.values(), ...clusters, ...(egress ? [egress] : [])]);
    return { egress, clusters, bounds };
  }

  const base = decorations().bounds;
  for (const [name, box] of positions) {
    const offset = offsets[name];
    positions.set(name, {
      ...box, x: box.x - base.x - base.width / 2 + (offset?.x || 0),
      y: box.y - base.y - base.height / 2 + (offset?.y || 0),
    });
  }
  return { positions, ...decorations() };
}

export function fitCamera(scene: ReturnType<typeof makeScene>, size: Size): Camera {
  const { bounds } = scene;
  const pad = size.width < 500 ? 12 : 24;
  function fit(bottom: number): Camera {
    const scale = Math.min(1, Math.max(1, size.width - 2 * pad) / bounds.width,
      Math.max(1, size.height - 2 * pad - bottom) / bounds.height);
    const zoom = Math.max(minZoom, scale);
    // Normalize very large scenes so the entire map can still fit on a phone at 35%.
    return {
      zoom, unit: scale / zoom, minUnit: scale / zoom,
      tx: size.width * (1 - zoom) / 2 - (bounds.x + bounds.width / 2) * scale,
      ty: size.height * (1 - zoom) / 2 - (bounds.y + bounds.height / 2) * scale - bottom / 2,
    };
  }
  const camera = fit(0);
  if (scene.clusters.length || Math.abs(camera.zoom - 1) > 0.02 || Math.abs(camera.tx) > 8 || Math.abs(camera.ty) > 8) {
    const overlap = [...scene.positions.values(), ...(scene.egress ? [scene.egress] : [])].some(box =>
      camera.tx + (size.width / 2 + (box.x + box.width) * camera.unit) * camera.zoom > size.width - mapSize.width - 16 &&
      camera.ty + (size.height / 2 + (box.y + box.height) * camera.unit) * camera.zoom > size.height - mapSize.height - 16);
    if (overlap) return fit(mapSize.height + 12);
  }
  return camera;
}

export function zoomAt(camera: Camera, requested: number, anchor: Point, center = anchor): Camera {
  const zoom = Math.min(maxZoom, Math.max(minZoom, requested));
  // Unfold a dense, fitted scene as the operator zooms in. At 100% a card is always full size.
  const unit = zoom >= 1 ? 1 : camera.minUnit + (1 - camera.minUnit) * (zoom - minZoom) / (1 - minZoom);
  const ratio = zoom * unit / (camera.zoom * camera.unit);
  return {
    ...camera, zoom, unit,
    tx: anchor.x - (anchor.x - camera.tx - center.x * camera.zoom) * ratio - center.x * zoom,
    ty: anchor.y - (anchor.y - camera.ty - center.y * camera.zoom) * ratio - center.y * zoom,
  };
}
