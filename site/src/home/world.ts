import * as THREE from "three";
import { LineMaterial } from "three/examples/jsm/lines/LineMaterial.js";
import { LineSegments2 } from "three/examples/jsm/lines/LineSegments2.js";
import { LineSegmentsGeometry } from "three/examples/jsm/lines/LineSegmentsGeometry.js";

// The hero's hangar as a real place the camera can enter. The drawing's projection is an orthographic view from 30
// degrees up and 38.66 to the side, so with a long lens this scene lands on the drawing line for line, and the drawing
// can hand over to it unseen. These turn the drawing's pixels into world units; one unit is 10 px of the drawing.
export const AZ = 0.6748, EL = Math.PI / 6;
export const wx = (a: number) => (a - 180) / 7.81;
export const wz = (b: number) => -b / 6.247;
export const wy = (z: number) => z / 8.66;

export const GAP = -wz(32); // between two ribs
const RIBS = 33, THICK = -wz(16);
export const DOOR = -(RIBS - 1) * GAP - THICK / 2;
export const FOV = 42;

export type Pose = {
  pos: THREE.Vector3; yaw: number; pitch: number; fov: number; shift: [number, number];
  fog: [number, number]; deep: boolean; round: number; dim: number;
};
export type Crate = { center: [number, number, number]; size: [number, number, number] };

const lineColors = ["#ffffff", "#d3d5d9", "#c3c4c6", "#b2b4b8", "#a5a9ae", "#959699", "#87898b"];

const vertex = /* glsl */ `
  varying vec3 vN; varying vec3 vP; varying float vD;
  void main() {
    vec4 p = vec4(position, 1.0);
    #ifdef USE_INSTANCING
      p = instanceMatrix * p;
    #endif
    vec4 w = modelMatrix * p;
    vN = normal; vP = w.xyz;
    vec4 v = viewMatrix * w;
    vD = -v.z;
    gl_Position = projectionMatrix * v;
  }`;
// Flat fills: front, side, and a hatch on everything that faces up, drawn in screen space like the drawing's pattern.
const solid = /* glsl */ `
  uniform vec2 uFog; uniform float uPx, uDim, uWhite, uHot, uOpacity;
  varying vec3 vN; varying vec3 vP; varying float vD;
  void main() {
    vec2 s = gl_FragCoord.xy / uPx;
    vec3 c;
    float up = step(0.12, vN.y);
    if (uHot > 0.5) {
      vec2 d = fract(s / 2.7) - 0.5;
      float dot_ = 1.0 - smoothstep(0.26, 0.42, length(d));
      c = vN.y > 0.5 ? vec3(1.0, 0.675, 0.435) : vN.z > 0.5 ? mix(vec3(0.78, 0.353, 0.114), vec3(1.0, 0.569, 0.294), dot_) : vec3(0.431, 0.176, 0.063);
    } else {
      float h = abs(fract((s.x - s.y) / 4.1) - 0.5) * 4.1;
      vec3 hatch = mix(vec3(0.5), vec3(0.075), smoothstep(0.35, 0.95, h));
      c = mix(vN.z > 0.5 ? vec3(0.024) : vec3(0.05), hatch, up);
      if (uWhite > 0.5 && vN.z > 0.5) c = vec3(0.87, 0.875, 0.882);
    }
    float f = 1.0 - smoothstep(uFog.x, uFog.y, vD);
    gl_FragColor = vec4(c * f * mix(uDim, 1.0, uHot), uOpacity);
  }`;
const floor = /* glsl */ `
  uniform vec2 uFog; uniform float uDim, uRound;
  varying vec3 vN; varying vec3 vP; varying float vD;
  float grid(float v) { float w = fwidth(v); return 1.0 - smoothstep(0.0, w * 1.25, abs(fract(v - 0.5) - 0.5)); }
  void main() {
    float g = max(grid((vP.x + 23.05) / 4.6095), grid(vP.z / 5.1225));
    float r = length((vP.xz - vec2(0.9, -15.5)) / vec2(47.0, 47.0));
    float a = mix(1.0, 1.0 - smoothstep(0.42, 1.0, r), uRound);
    float f = 1.0 - smoothstep(uFog.x, uFog.y, vD);
    gl_FragColor = vec4(vec3(0.21) * g * a * f * uDim, 1.0);
  }`;

export function createWorld(canvas: HTMLCanvasElement) {
  const renderer = new THREE.WebGLRenderer({ canvas, antialias: true, powerPreference: "high-performance" });
  renderer.setClearColor(0x000000, 1);
  renderer.outputColorSpace = THREE.LinearSRGBColorSpace; // colors are written as they should appear
  THREE.ColorManagement.enabled = false;
  const scene = new THREE.Scene();
  const camera = new THREE.PerspectiveCamera(FOV, 1, 0.3, 500);
  camera.rotation.order = "YXZ";

  const shared = { uFog: { value: new THREE.Vector2() }, uPx: { value: 1 }, uDim: { value: 1 }, uRound: { value: 1 } };
  const fill = (extra: { white?: boolean; hot?: boolean } = {}) => new THREE.ShaderMaterial({
    vertexShader: vertex, fragmentShader: solid, side: THREE.DoubleSide,
    polygonOffset: true, polygonOffsetFactor: 1, polygonOffsetUnits: 2,
    uniforms: { ...shared, uWhite: { value: extra.white ? 1 : 0 }, uHot: { value: extra.hot ? 1 : 0 }, uOpacity: { value: 1 } },
  });
  const lineMats: LineMaterial[] = [];
  const lines = (positions: number[], colors: number[], width: number) => {
    const g = new LineSegmentsGeometry();
    g.setPositions(positions);
    g.setColors(colors);
    const m = new LineMaterial({ vertexColors: true, linewidth: width, fog: true });
    lineMats.push(m);
    const l = new LineSegments2(g, m);
    l.frustumCulled = false;
    scene.add(l);
    return l;
  };
  scene.fog = new THREE.Fog(0x000000, 1, 100);

  // One rib is the Gate profile, extruded.
  const shape = new THREE.Shape();
  shape.moveTo(wx(0), 0);
  shape.lineTo(wx(0), wy(126));
  shape.bezierCurveTo(wx(51), wy(202), wx(116), wy(246), wx(180), wy(246));
  shape.bezierCurveTo(wx(244), wy(246), wx(309), wy(202), wx(360), wy(126));
  for (const [a, z] of [[360, 0], [310, 0], [310, 142], [50, 142], [50, 0]]) shape.lineTo(wx(a), wy(z));
  const rib = new THREE.ExtrudeGeometry(shape, { depth: THICK, bevelEnabled: false, curveSegments: 26 }).translate(0, 0, -THICK);
  const ribEdges = new THREE.EdgesGeometry(rib, 25).attributes.position.array as Float32Array;

  const facade = new THREE.Mesh(rib, fill({ white: true }));
  const inner = new THREE.InstancedMesh(rib, fill(), RIBS - 1);
  for (let i = 1; i < RIBS; i++) inner.setMatrixAt(i - 1, new THREE.Matrix4().makeTranslation(0, 0, -i * GAP));
  inner.frustumCulled = false;
  scene.add(facade, inner);

  const pos: number[] = [], col: number[] = [];
  const paint = (c: THREE.Color, times = 2) => { for (let k = 0; k < times; k++) col.push(c.r, c.g, c.b); };
  for (let i = 0; i < RIBS; i++) {
    const c = new THREE.Color(lineColors[Math.min(i, 6)]);
    for (let k = 0; k < ribEdges.length; k += 6) {
      pos.push(ribEdges[k], ribEdges[k + 1], ribEdges[k + 2] - i * GAP, ribEdges[k + 3], ribEdges[k + 4], ribEdges[k + 5] - i * GAP);
      paint(c);
    }
  }
  const ribLines = lines(pos, col, 1.25);
  const perRib = ribEdges.length / 6;

  const ground = new THREE.Mesh(new THREE.PlaneGeometry(400, 520).rotateX(-Math.PI / 2).translate(0, -0.02, -140), new THREE.ShaderMaterial({
    vertexShader: vertex, fragmentShader: floor, uniforms: shared, blending: THREE.AdditiveBlending, depthWrite: false, transparent: true,
  }));
  scene.add(ground);

  // The taxi line down the hall, the door to live at its end, and the spot the part ends up on outside.
  const mark: number[] = [], markCol: number[] = [];
  const seg = (list: number[], cols: number[], a: number[], b: number[], c: string) => { list.push(...a, ...b); const k = new THREE.Color(c); cols.push(k.r, k.g, k.b, k.r, k.g, k.b); };
  for (let z = -8; z > DOOR - 40; z -= 5) seg(mark, markCol, [0, 0, z], [0, 0, z - 2.4], "#8b8e94");
  const pad = DOOR - 17;
  for (const [a, b] of [[[-7, 7], [7, 7]], [[7, 7], [7, -7]], [[7, -7], [-7, -7]], [[-7, -7], [-7, 7]]]) seg(mark, markCol, [a[0], 0, pad + a[1]], [b[0], 0, pad + b[1]], "#c9ccd1");
  const marks = lines(mark, markCol, 1.5);

  const door = new THREE.Group();
  const W = wx(310), H = wy(142);
  const slab = new THREE.Mesh(new THREE.BoxGeometry(W * 2, H, 0.7).translate(0, H / 2, 0), fill());
  door.add(slab);
  const slat: number[] = [], slatCol: number[] = [];
  for (let i = 0; i <= 9; i++) seg(slat, slatCol, [-W, (H * i) / 9, 0.36], [W, (H * i) / 9, 0.36], i === 0 ? "#e8eaed" : "#5d6067");
  for (const x of [-W, -W / 3, W / 3, W]) seg(slat, slatCol, [x, 0, 0.36], [x, H, 0.36], "#5d6067");
  const slats = lines(slat, slatCol, 1.4);
  door.add(slats);
  door.position.z = DOOR;
  scene.add(door);

  const box = new THREE.BoxGeometry(1, 1, 1);
  const part = new THREE.Group();
  part.add(new THREE.Mesh(box, fill({ hot: true })));
  const boxEdges = Array.from(new THREE.EdgesGeometry(box).attributes.position.array);
  const orange = new THREE.Color("#ff903f");
  const partLines = lines(boxEdges, boxEdges.map((_, i) => [orange.r, orange.g, orange.b][i % 3]), 1.4);
  part.add(partLines);
  scene.add(part);

  let w = 1, h = 1;
  return {
    camera,
    resize(width: number, height: number) {
      [w, h] = [width, height];
      const px = Math.min(devicePixelRatio, 2);
      renderer.setPixelRatio(px);
      renderer.setSize(w, h, false);
      shared.uPx.value = px;
      for (const m of lineMats) m.resolution.set(w, h);
    },
    render(p: Pose, crate: Crate, open: number) {
      const reach = p.fog[0];
      camera.fov = p.fov;
      camera.aspect = w / h;
      camera.near = Math.max(0.3, reach - 160);
      camera.far = reach + 700;
      camera.position.copy(p.pos);
      camera.rotation.set(p.pitch, p.yaw, 0);
      if (p.shift[0] || p.shift[1]) camera.setViewOffset(w, h, -p.shift[0], -p.shift[1], w, h);
      else camera.clearViewOffset();
      camera.updateProjectionMatrix();
      camera.updateMatrixWorld();

      shared.uFog.value.set(...p.fog);
      shared.uDim.value = p.dim;
      shared.uRound.value = p.round;
      (scene.fog as THREE.Fog).near = p.fog[0];
      (scene.fog as THREE.Fog).far = p.fog[1];
      for (const m of lineMats) if (m !== partLines.material) m.color.setScalar(p.dim);

      inner.count = p.deep ? RIBS - 1 : 6;
      (ribLines.geometry as LineSegmentsGeometry).instanceCount = (p.deep ? RIBS : 7) * perRib;
      marks.visible = door.visible = p.deep;
      door.position.y = open * (H + 0.5);
      part.position.set(...crate.center);
      part.scale.set(...crate.size);
      renderer.render(scene, camera);
    },
    dispose: () => renderer.dispose(),
  };
}
export type World = ReturnType<typeof createWorld>;
