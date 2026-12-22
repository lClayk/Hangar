import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode, type RefObject } from "react";
import { Icon } from "../components/ui";
import { at, box, onFloor, Part, pt, type Box } from "./line";

// The hangar drawing with a live part in it. The part and its file are one thing: drag or resize the
// part and the numbers change, change a number and the part moves. Ten pixels are one stud.
export type Crate = { size: number[]; pos: number[] };
type Side = "file" | "studio";
const S = 10;
const half = (n: number) => Math.round(n * 2) / 2;
const within = (n: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, n));

export const rest: Crate = { size: [5, 5, 4], pos: [0, 5, -1.5] };
const start: Crate = { size: [5, 5, 4], pos: [0, 2.5, -4] };

// Keeps the part on the floor, under the roof and out of the walls. Position is the center, like in Studio; the
// middle of the doorway is 0, and -Z goes into the hangar.
function fit({ size, pos }: Crate): Crate {
  const s = [within(size[0], 1, 14), within(size[1], 1, 10), within(size[2], 1, 9)].map(half);
  const z = within(pos[2], -6 + s[2] / 2, 13 - s[2] / 2);
  // How far its back is behind the facade. Further in, the right wall and the roof would cover more of it, so it
  // stays that much further from them and is always in full view.
  const deep = s[2] / 2 - z;
  const inside = deep > 0;
  const x = inside ? within(pos[0], -12.4 + s[0] / 2, 12.5 - s[0] / 2 - deep) : within(pos[0], -20 + s[0] / 2, 17 - s[0] / 2);
  const roof = inside ? 14 - 1.025 * deep : 18;
  return { size: s, pos: [half(x), within(pos[1], s[1] / 2, Math.max(s[1], Math.floor(roof * 2) / 2) - s[1] / 2), z] };
}
export const toBox = ({ size: [w, h, d], pos: [x, y, z] }: Crate): Box =>
  box((x + 18 - w / 2) * S, (-z - d / 2) * S, (y - h / 2) * S, w * S, d * S, h * S, { hot: true });

const front = "M0 0V-126C51-202 116-246 180-246S309-202 360-126V0H310V-142H50V0Z";
const ribs = [[192, "#87898b"], [160, "#959699"], [128, "#a5a9ae"], [96, "#b2b4b8"], [64, "#c3c4c6"], [32, "#d3d5d9"], [0, "#fff"]] as const;

// The hall takes over from this drawing on scroll, so it shares the part and needs to know where the drawing is.
export function HeroPart({ crate, setCrate, svg }: { crate: Crate; setCrate: (c: Crate) => void; svg: RefObject<SVGSVGElement | null> }) {
  const [last, setLast] = useState<{ side: Side; line: "Size" | "Position"; n: number } | null>(null);
  const drag = useRef<{ x: number; y: number; from: Crate; axis: number } | null>(null);
  const touched = useRef(false);

  // One move on load: the part comes out of the hangar and its file follows.
  useEffect(() => {
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    setCrate(start);
    let frame = 0;
    const begin = performance.now() + 700;
    const step = (now: number) => {
      if (touched.current) return;
      const t = within((now - begin) / 1100, 0, 1);
      const e = 1 - (1 - t) ** 4;
      setCrate({ size: rest.size, pos: rest.pos.map((v, i) => start.pos[i] + (v - start.pos[i]) * e) });
      if (t < 1) frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
    return () => cancelAnimationFrame(frame);
  }, []);

  const change = (side: Side, line: "Size" | "Position", next: Crate) => {
    touched.current = true;
    const to = fit(next);
    if (String(to.size) === String(crate.size) && String(to.pos) === String(crate.pos)) return;
    setCrate(to);
    setLast((l) => ({ side, line, n: (l?.n ?? 0) + 1 }));
  };

  // Resizing keeps the opposite face where it is.
  const grow = (from: Crate, axis: number, by: number): Crate => {
    const size = [...from.size], pos = [...from.pos];
    const lo = 1, hi = [14, 10, 9][axis];
    const d = half(within(size[axis] + by, lo, hi)) - size[axis];
    size[axis] += d;
    pos[axis] += d / 2;
    return { size, pos };
  };

  const hold = (axis: number) => ({
    onPointerDown: (e: PointerEvent) => {
      e.preventDefault();
      e.stopPropagation();
      touched.current = true;
      e.currentTarget.setPointerCapture(e.pointerId);
      drag.current = { x: e.clientX, y: e.clientY, from: { size: crate.size.map(half), pos: crate.pos.map(half) }, axis };
    },
    onPointerMove: (e: PointerEvent) => {
      const g = drag.current;
      if (!g || g.axis !== axis) return;
      const scale = svg.current!.getScreenCTM()!.a;
      const dx = (e.clientX - g.x) / scale, dy = (e.clientY - g.y) / scale;
      const [x, y] = onFloor(dx, dy);
      if (axis < 0) change("studio", "Position", { size: g.from.size, pos: [half(g.from.pos[0] + x / S), g.from.pos[1], half(g.from.pos[2] - y / S)] });
      else change("studio", "Size", grow(g.from, axis, [(dx + 0.4 * dy) / 1.16, -dy, (-dx + 0.625 * dy) / 1.39][axis] / S));
    },
    onPointerUp: () => { drag.current = null; },
    onPointerCancel: () => { drag.current = null; },
  });
  const nudge = (e: KeyboardEvent) => {
    const by = ({ ArrowLeft: [-0.5, 0], ArrowRight: [0.5, 0], ArrowUp: [0, -0.5], ArrowDown: [0, 0.5] } as Record<string, number[]>)[e.key];
    if (!by) return;
    e.preventDefault();
    change("studio", "Position", { size: crate.size, pos: [crate.pos[0] + by[0], crate.pos[1], crate.pos[2] + by[1]] });
  };

  const b = toBox(crate);
  const [X, Y, Z] = [b.x + b.w, b.y + b.d, b.z + b.h];
  const shadow = `M${pt(b.x, b.y, 0)}L${pt(X, b.y, 0)}L${pt(X, Y, 0)}L${pt(b.x, Y, 0)}ZM${pt(b.x, b.y, 0)}L${pt(b.x, b.y, b.z)}M${pt(X, b.y, 0)}L${pt(X, b.y, b.z)}M${pt(X, Y, 0)}L${pt(X, Y, b.z)}`;
  const handles = [
    [at([X, b.y + b.d / 2, b.z + b.h / 2]), [1, 0.4], "Width"],
    [at([b.x + b.w / 2, b.y + b.d / 2, Z]), [0, -1], "Height"],
    [at([b.x + b.w / 2, b.y, b.z + b.h / 2]), [-1, 0.625], "Depth"],
  ] as const;

  const numbers = (line: "Size" | "Position", values: number[]) => values.map((v, i) => (
    <span key={i}>
      <Num label={`${line} ${"XYZ"[i]}`} value={half(v)} set={(n) => {
        const next = { size: [...crate.size], pos: [...crate.pos] };
        next[line === "Size" ? "size" : "pos"][i] = n;
        change("file", line, next);
      }} />{i < 2 && ", "}
    </span>
  ));

  return (
    <div className="hero-part">
      <svg ref={svg} viewBox="0 22 800 600" fill="none" strokeLinejoin="round" role="group" aria-label="A hangar with an orange part. Drag the part to move it.">
        <Hangar id="hero-soft">
          <path d={shadow} stroke="#ff903f" strokeWidth="1.2" strokeDasharray="3 4" />
          <g className="hero-crate" tabIndex={0} role="application" aria-label="Orange part. Arrow keys move it." onKeyDown={nudge} {...hold(-1)}><Part {...b} /></g>
          {handles.map(([[x, y], [dx, dy], name], i) => (
            <g key={name} className={"hero-handle hero-handle-" + i} {...hold(i)}>
              <path d={`M${x} ${y}l${dx * 21} ${dy * (i === 1 ? 24 : 21)}`} stroke="#fff" strokeWidth="1.4" />
              <circle cx={x + dx * 21} cy={y + dy * (i === 1 ? 24 : 21)} r="17" fill="transparent" />
              <circle cx={x + dx * 21} cy={y + dy * (i === 1 ? 24 : 21)} r="5.5" fill="#000" stroke="#fff" strokeWidth="1.8" />
              <title>{name}</title>
            </g>
          ))}
        </Hangar>
      </svg>

      <div className="hero-file" role="group" aria-label="The part's file">
        <div className="hero-file-bar">
          <Icon name="file" className="size-3.5" /> Crate.model.json
          <span role="status">{!last ? "Synced" : last.side === "file" ? "Applied in Studio" : "Saved from Studio"}</span>
        </div>
        <pre>
          <div>{"{ "}<i>"className"</i>: <i>"Part"</i>,</div>
          <div>{"  "}<i>"properties"</i>: {"{"}</div>
          {(["Size", "Position"] as const).map((line) => (
            <div key={line} className="hero-line">
              {last?.line === line && last.side === "studio" && <b key={last.n} aria-hidden />}
              {"    "}<i>"{line}"</i>: [{numbers(line, line === "Size" ? crate.size : crate.pos)}]{line === "Size" && ","}
            </div>
          ))}
          <div>{"} }"}</div>
        </pre>
      </div>
      <p className="hero-hint">Drag the part, or change a number.</p>
    </div>
  );
}

// The hangar itself, in an 800 by 640 frame. Children stand on its floor.
export function Hangar({ id, children }: { id: string; children?: ReactNode }) {
  return (
    <>
      <mask id={id}><ellipse cx="284" cy="14" rx="429" ry="265" fill="url(#line-fade)" /></mask>
      <g transform="translate(116 378)">
        <g mask={`url(#${id})`}>
          <g transform="matrix(1 .4 1 -.625 0 0)">
            <path transform="translate(-18 -16)" d="M-300-300H740V560H-300Z" fill="url(#line-grid)" />
            <path d="M-300 0H740M-300 208H740M0-300V560M360-300V560" stroke="#797979" strokeDasharray="4 5" />
          </g>
        </g>
        <g stroke="#6b6e74" strokeDasharray="3 5" strokeWidth="1.15">
          <path d="M0 64V-208M208-256V-350M360 216V144M568 76V-194" />
          <path d="M-64-151.6 0-126-56-91M568-112 630-87.2M568-112 623-146.375" />
        </g>
        <path d={[[0, -208], [208, -350], [568, -194], [0, 64], [360, 216], [568, 76]].map(([x, y]) => `M${x - 6} ${y}h12m-6-6v12`).join("")} stroke="#a3a6aa" strokeWidth="1.25" />
        <g strokeWidth="1.5">
          {ribs.map(([y, color]) => (
            <g key={y} transform={`translate(${y} ${y * -0.625})`} stroke={color}>
              <path d="M50 20 66 10V-132L50-122Z" fill="#18191a" />
              <path d="M360 144L376 134V8L360 18Z" fill="#0b0c0d" />
              <path d="M0-126C51-181.6 116-199.6 180-174S309-78.4 360 18L376 8C325-88.4 260-158.4 196-184S67-191.6 16-136Z" fill="url(#line-shade)" />
              <path transform="matrix(1 .4 0 1 0 0)" d={front} fill="#060607" />
            </g>
          ))}
        </g>
        <path transform="matrix(1 .4 0 1 0 0)" d={front} stroke="#fff" strokeWidth="1.8" fill="#dedfe1" pointerEvents="none" />
        {children}
      </g>
    </>
  );
}

function Num({ label, value, set }: { label: string; value: number; set: (n: number) => void }) {
  const [draft, setDraft] = useState<string | null>(null);
  const text = draft ?? String(value);
  return (
    <input
      aria-label={label} inputMode="decimal" value={text} style={{ width: `${Math.max(1, text.length) + 0.9}ch` }}
      onFocus={(e) => e.target.select()} onBlur={() => setDraft(null)}
      onKeyDown={(e) => {
        const by = e.key === "ArrowUp" ? 0.5 : e.key === "ArrowDown" ? -0.5 : 0;
        if (!by) return;
        e.preventDefault();
        setDraft(null);
        set(value + by);
      }}
      onChange={(e) => {
        setDraft(e.target.value);
        const n = Number(e.target.value);
        if (e.target.value.trim() && Number.isFinite(n)) set(n);
      }}
    />
  );
}
