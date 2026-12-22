import type { ReactNode } from "react";

// The site's line drawing style: parts in one projection, x along the facade, y into the
// depth, z up, all in pixels. Everything is gray line work except the one part the picture is about.
export type Vec = readonly [number, number, number];
export const at = ([x, y, z]: Vec) => [x + y, 0.4 * x - 0.625 * y - z] as const;
export const pt = (x: number, y: number, z: number) => at([x, y, z]).map((n) => +n.toFixed(2)).join(" ");
export const poly = (...points: Vec[]) => "M" + points.map((p) => pt(...p)).join("L") + "Z";

// How far a pointer move goes along the floor.
export const onFloor = (dx: number, dy: number) => {
  const x = (dy + 0.625 * dx) / 1.025;
  return [x, dx - x] as const;
};

export type Box = { x: number; y: number; z: number; w: number; d: number; h: number; hot?: boolean; tone?: string; className?: string };
export const box = (x: number, y: number, z: number, w: number, d: number, h: number, rest: Partial<Box> = {}): Box => ({ x, y, z, w, d, h, ...rest });

export function Part({ x, y, z, w, d, h, hot, tone = "#8d9096", className }: Box) {
  const [X, Y, Z] = [x + w, y + d, z + h];
  const front = poly([x, y, z], [X, y, z], [X, y, Z], [x, y, Z]);
  const side = poly([X, y, z], [X, Y, z], [X, Y, Z], [X, y, Z]);
  const top = poly([x, y, Z], [X, y, Z], [X, Y, Z], [x, Y, Z]);
  if (hot)
    return (
      <g className={className} stroke="#ff903f" strokeWidth="1.6" strokeLinejoin="round">
        <path d={front} fill="#c75a1d" />
        <path d={front} fill="url(#line-dots)" />
        <path d={side} fill="#6e2d10" />
        <path d={top} fill="#ffac6f" />
      </g>
    );
  return (
    <g className={className} stroke={tone} strokeWidth="1.3" strokeLinejoin="round">
      <path d={front} fill="#0a0a0b" />
      <path d={side} fill="#050506" />
      <path d={top} fill="url(#line-shade)" />
    </g>
  );
}

const behind = (a: Box, b: Box) => a.y >= b.y + b.d - 0.01 || a.x + a.w <= b.x + 0.01 || a.z + a.h <= b.z + 0.01;

// Draws parts back to front.
export function Parts({ boxes }: { boxes: Box[] }) {
  const out: Box[] = [];
  const seen = new Set<Box>();
  const visit = (b: Box) => {
    if (seen.has(b)) return;
    seen.add(b);
    for (const a of boxes) if (a !== b && behind(a, b) && !behind(b, a)) visit(a);
    out.push(b);
  };
  boxes.forEach(visit);
  return <>{out.map((b) => <Part key={boxes.indexOf(b)} {...b} />)}</>;
}

// The hatch and dot fills, once per page.
export function LineDefs() {
  return (
    <svg width="0" height="0" className="absolute" aria-hidden>
      <defs>
        <pattern id="line-shade" width="5" height="5" patternUnits="userSpaceOnUse">
          <rect width="5" height="5" fill="#131313" />
          <path d="M0 5 5 0M-2 2 2-2M3 7 7 3" stroke="#85878b" strokeWidth=".9" />
        </pattern>
        <pattern id="line-dots" width="3" height="3" patternUnits="userSpaceOnUse">
          <circle cx="1.5" cy="1.5" r=".92" fill="#ff914b" />
        </pattern>
        <pattern id="line-grid" width="36" height="32" patternUnits="userSpaceOnUse">
          <path d="M0 16H36M18 0V32" stroke="#343538" strokeWidth=".92" />
        </pattern>
        <radialGradient id="line-fade">
          <stop offset=".4" stopColor="#fff" />
          <stop offset="1" stopColor="#fff" stopOpacity="0" />
        </radialGradient>
      </defs>
    </svg>
  );
}

// A Studio viewport: a grid floor that fades out, and whatever stands on it.
export function Viewport({ id, label, children, viewBox = "0 0 460 320", x = 90, y = 200 }: { id: string; label: string; children: ReactNode; viewBox?: string; x?: number; y?: number }) {
  return (
    <svg viewBox={viewBox} className="h-full w-full" preserveAspectRatio="xMidYMid slice" role="img" aria-label={label} fill="none">
      <mask id={id}><ellipse cx="140" cy="-10" rx="330" ry="200" fill="url(#line-fade)" /></mask>
      <g transform={`translate(${x} ${y})`}>
        <g mask={`url(#${id})`}><path transform="matrix(1 .4 1 -.625 0 0)" d="M-300-300H540V460H-300Z" fill="url(#line-grid)" /></g>
        {children}
      </g>
    </svg>
  );
}
