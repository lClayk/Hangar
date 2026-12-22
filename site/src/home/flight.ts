import * as THREE from "three";
import { toBox, type Crate } from "./Hero";
import { LENGTH, stops } from "./route";
import type { Answer } from "./Stations";
import { AZ, createWorld, DOOR, EL, FOV, wx, wy, wz, type Pose } from "./world";

// The camera's way from the drawing down the hall, and the loop that draws it and places the boards.

const UNIT = 80; // CSS pixels of a board per world unit

// Where the boards stand: x, z and how far they turn toward the hall.
const boards = [
  { x: -5, z: -34, turn: 0.35 },
  { x: 5, z: -72, turn: -0.35 },
  { x: -5, z: -110, turn: 0.35 },
  { x: 0, z: DOOR + 19, turn: 0 },
];
const MIDDLE = 7.2;
const LEAN = 0.45; // how much closer the camera gets while it stays at a board

const clamp = (t: number) => Math.min(1, Math.max(0, t));
const mix = (a: number, b: number, t: number) => a + (b - a) * t;
const smooth = (t: number) => t * t * t * (t * (t * 6 - 15) + 10);
const part = (t: number, a: number, b: number) => clamp((t - a) / (b - a));

type View = { w: number; h: number; k: number; ox: number; oy: number };

// The view of the drawing (u 0) turning into a view straight through the gate (u 1). It keeps the size of what it looks
// at while the lens widens.
function approach(u: number, v: View): Pose {
  const e = smooth(u);
  const target = new THREE.Vector3(mix(wx(220), 0, e), mix(wy(60), 7.4, e), mix(wz(60), 0, e));
  const [az, el] = [mix(AZ, 0, e), mix(EL, 0.02, e)];
  const scale = Math.exp(mix(Math.log(10 * v.k), Math.log((v.w * 0.62) / 46), smooth(part(u, 0.1, 1))));
  const fov = mix(3.2, FOV, e ** 1.6);
  const dist = v.h / (2 * scale * Math.tan((fov * Math.PI) / 360));
  // Where the drawing puts the same point: 116, 378 is the hangar's near left corner in its 800 by 640 frame.
  const sx = v.ox + (116 + 280) * v.k - v.w / 2, sy = v.oy + (378 + 0.4 * 220 - 0.625 * 60 - 60) * v.k - v.h / 2;
  const range = Math.exp(mix(Math.log(4000), Math.log(62), e));
  return {
    pos: target.clone().add(new THREE.Vector3(Math.sin(az) * Math.cos(el), Math.sin(el), Math.cos(az) * Math.cos(el)).multiplyScalar(dist)),
    yaw: az, pitch: -el, fov, shift: [mix(sx, 0, e), mix(sy, 0, e)],
    fog: [dist - 6 * e, dist + range], deep: u > 0.86, round: 1 - e, dim: 1,
  };
}

const facing = (i: number, size: { w: number; h: number }, v: View) => {
  const b = boards[i];
  const s = Math.min((v.w - 170) / size.w, (v.h - 150) / size.h, 1.3);
  const d = v.h / (UNIT * s * 2 * Math.tan((FOV * Math.PI) / 360));
  return { pos: new THREE.Vector3(b.x + Math.sin(b.turn) * d, MIDDLE + 32 / UNIT / s, b.z + Math.cos(b.turn) * d), yaw: b.turn, d };
};

function poseAt(t: number, v: View, sizes: { w: number; h: number }[]): Pose {
  if (t <= 1) return approach(t, v);
  const inside = { pitch: 0, fov: FOV, shift: [0, 0] as [number, number], deep: true, round: 0 };
  const gate = approach(1, v);
  const n = stops.findIndex(([, leave]) => t <= leave);
  const i = n < 0 ? stops.length - 1 : n;
  const to = facing(i, sizes[i], v);
  const at = part(t, ...stops[i]);
  if (at > 0) {
    // At a board the camera keeps closing in a little, so scrolling is never dead.
    const lean = new THREE.Vector3(-Math.sin(to.yaw), 0, -Math.cos(to.yaw)).multiplyScalar(LEAN * at);
    return { ...inside, pos: to.pos.add(lean), yaw: to.yaw, fog: [3, 96], dim: 0.42 };
  }
  const from = i ? facing(i - 1, sizes[i - 1], v) : { pos: gate.pos, yaw: 0 };
  if (i) from.pos.add(new THREE.Vector3(-Math.sin(from.yaw), 0, -Math.cos(from.yaw)).multiplyScalar(LEAN));
  const raw = part(t, i ? stops[i - 1][1] : 1, stops[i][0]);
  const e = i ? smooth(raw) : 1 - (1 - raw) ** 2.4;
  const via = i ? new THREE.Vector3(-Math.sign(boards[i - 1].x) * 12.5, 7, boards[i - 1].z + 1) : new THREE.Vector3(1, 7.2, mix(gate.pos.z, to.pos.z, 0.55));
  const pos = from.pos.clone().multiplyScalar((1 - e) ** 2).addScaledVector(via, 2 * e * (1 - e)).addScaledVector(to.pos, e * e);
  return { ...inside, pos, yaw: mix(from.yaw, to.yaw, smooth(raw)), fog: [mix(i ? 3 : gate.fog[0], 3, e), mix(i ? 96 : gate.fog[1], 96, e)], dim: i ? mix(0.42, 1, Math.sin(Math.PI * e)) * 1 : mix(1, 0.42, smooth(part(raw, 0.5, 1))) };
}

// The matrices three's CSS3DRenderer uses, y flipped for CSS.
const cameraCss = (m: THREE.Matrix4) => "matrix3d(" + m.elements.map((n, i) => (i % 4 === 1 ? -n : n).toFixed(6)).join() + ")";
const boardCss = (m: THREE.Matrix4) => "matrix3d(" + m.elements.map((n, i) => (i > 3 && i < 8 ? -n : n).toFixed(6)).join() + ")";
const boardMatrix = boards.map((b) => new THREE.Matrix4().compose(new THREE.Vector3(b.x, MIDDLE, b.z), new THREE.Quaternion().setFromEuler(new THREE.Euler(0, b.turn, 0)), new THREE.Vector3(1 / UNIT, 1 / UNIT, 1 / UNIT)));

type Nodes = { root: HTMLElement; stage: HTMLElement; canvas: HTMLCanvasElement; hero: HTMLElement; drawing: SVGSVGElement; space: HTMLElement; lens: HTMLElement; boards: HTMLElement[] };
type Live = { crate: Crate; answer: Answer; wake: () => void };

// Starts the walk and returns what ends it. Throws without WebGL.
export function fly(on: Nodes, live: Live, set: { sync: (p: number) => void; play: (p: number) => void }) {
  const world = createWorld(on.canvas);
  let view: View, sizes: { w: number; h: number }[];
  let now = 0, open = 0, frame = 0, last = 0, begun = false;

  const goal = () => Math.min(LENGTH, Math.max(0, -on.root.getBoundingClientRect().top / view.h));
  const measure = () => {
    const r = on.stage.getBoundingClientRect();
    const moved = on.hero.style.transform;
    on.hero.style.transform = "";
    const m = on.drawing.getScreenCTM()!;
    on.hero.style.transform = moved;
    view = { w: r.width, h: r.height, k: m.a, ox: m.e - r.left, oy: m.f - r.top };
    sizes = on.boards.map((e) => ({ w: e.offsetWidth, h: e.offsetHeight }));
    world.resize(view.w, view.h);
    if (!begun) { now = goal(); begun = true; }
    wake();
  };

  const draw = () => {
    const t = now, pose = poseAt(t, view, sizes);
    // Outside is lit: with the door open the scene comes up out of the dark.
    const lit = smooth(part(open, 0.1, 0.8)) * part(t, stops[3][0] - 0.3, stops[3][0]);
    pose.dim = mix(pose.dim, 1, lit);
    pose.fog = [mix(pose.fog[0], 42, lit), mix(pose.fog[1], 120, lit)];
    const b = toBox(live.crate);
    const size: [number, number, number] = [b.w / 7.81, b.h / 8.66, b.d / 6.247];
    const home = [wx(b.x + b.w / 2), wy(b.z + b.h / 2), wz(b.y + b.d / 2)];
    // The part leads the way down the hall, waits at the door, and leaves once the visitor allows it.
    const lead = smooth(part(t, 0.5, 1.2));
    // It runs ahead out of sight while the camera is at a board.
    const settled = t > 1 && t < stops[2][1] + 0.4 ? part(1 - pose.dim, 0, 0.58) : 0;
    const ahead = Math.max(DOOR + 7, Math.min(-12, pose.pos.z - 44 - 60 * settled));
    const small = mix(1, 0.6, lead);
    for (const k of [0, 1, 2]) size[k] *= small;
    const center: [number, number, number] = [mix(home[0], 9, lead), mix(home[1], size[1] / 2, lead), mix(mix(home[2], ahead, lead), DOOR - 17, smooth(part(open, 0.45, 1)))];
    // At the third board it cannot run any further, so it waits right behind the board.
    const behind = settled * part(t, stops[1][1], stops[2][0] - 0.1);
    center[0] = mix(center[0], pose.pos.x - Math.tan(pose.yaw) * (pose.pos.z - center[2]), behind);
    center[0] = mix(center[0], 0, smooth(part(open, 0.1, 0.5)));
    world.render(pose, { center, size }, smooth(part(open, 0, 0.55)));

    const handed = t > 0.0005;
    // The drawing stays put over the scene while it fades, so its guides and handles go softly.
    on.drawing.style.opacity = String(1 - part(t, 0, 0.07));
    on.drawing.style.transform = handed ? `translateY(${t * view.h}px)` : "";
    on.drawing.style.visibility = t > 0.07 ? "hidden" : "";
    on.canvas.style.visibility = handed ? "visible" : "hidden";
    on.hero.style.transform = handed ? `translateY(${-Math.min(t, 1.2) * view.h}px)` : "";
    on.hero.style.visibility = t > 1.15 ? "hidden" : "";

    const persp = view.h / 2 / Math.tan((pose.fov * Math.PI) / 360);
    on.space.style.perspective = persp + "px";
    on.lens.style.transform = `translateZ(${persp}px)${cameraCss(world.camera.matrixWorldInverse)}translate(${view.w / 2}px,${view.h / 2}px)`;
    on.boards.forEach((el, i) => {
      const arrive = stops[i][0], leave = stops[i][1];
      const shown = smooth(part(t, arrive - (i ? 0.62 : 0.55), arrive - 0.1)) * (i === stops.length - 1 ? 1 : 1 - smooth(part(t, leave + 0.12, leave + 0.36)));
      el.style.opacity = shown.toFixed(3);
      el.style.visibility = shown > 0.004 ? "visible" : "hidden";
      el.style.pointerEvents = t > arrive - 0.12 && t < leave + 0.1 ? "auto" : "none";
      el.style.transform = "translate(-50%,-50%)" + boardCss(boardMatrix[i]);
    });
    set.sync(Math.round(part(t, stops[1][0] - 0.05, stops[1][1] - 0.12) * 200) / 200);
    set.play(Math.round(part(t, stops[2][0] - 0.05, stops[2][1] - 0.1) * 250) / 250);
  };

  // Runs only until the camera has caught up with the scroll position and the door with the answer.
  const tick = (time: number) => {
    const dt = Math.min(0.05, last ? (time - last) / 1000 : 0.016);
    last = time;
    const to = goal(), gate = live.answer === "allow" ? 1 : 0;
    now += (to - now) * (1 - Math.exp(-dt * 11));
    if (Math.abs(to - now) < 0.0004) now = to;
    open = gate > open ? Math.min(gate, open + dt / 2.2) : Math.max(gate, open - dt / 1.2);
    draw();
    if (now !== to || open !== gate) frame = requestAnimationFrame(tick);
    else frame = last = 0;
  };
  const wake = () => { if (!frame) frame = requestAnimationFrame(tick); };
  live.wake = wake;

  const ro = new ResizeObserver(measure);
  ro.observe(on.stage);
  void document.fonts.ready.then(measure);
  addEventListener("scroll", wake, { passive: true });
  return () => {
    cancelAnimationFrame(frame);
    ro.disconnect();
    removeEventListener("scroll", wake);
    live.wake = () => {};
    world.dispose();
  };
}
