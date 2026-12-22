import { useEffect, useRef, useState, type ReactNode } from "react";
import { HeroPart, rest, type Crate } from "./Hero";
import { GateBoard, LanesBoard, PlayBoard, SyncBoard, type Answer } from "./Stations";
import { LENGTH, stops } from "./route";

// The first screens of the page: the hero, then a walk through the hangar. Scrolling moves a camera from the drawing's
// view through the gate and down the hall, stopping at four boards. The boards are normal HTML, placed in the same 3D
// space with CSS. Nothing renders unless the page scrolls or something in it changes.
// On small screens, with reduced motion or without WebGL the same boards simply follow the hero as sections.

const canWalk = () => matchMedia("(min-width: 1000px) and (min-height: 600px) and (prefers-reduced-motion: no-preference)").matches;

export function Hall({ children, answer, setAnswer }: { children: ReactNode; answer: Answer; setAnswer: (a: Answer) => void }) {
  const [walk, setWalk] = useState(canWalk);
  const [crate, setCrate] = useState<Crate>(rest);
  const [sync, setSync] = useState(0);
  const [play, setPlay] = useState(0);
  const root = useRef<HTMLDivElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const hero = useRef<HTMLDivElement>(null);
  const drawing = useRef<SVGSVGElement>(null);
  const space = useRef<HTMLDivElement>(null);
  const lens = useRef<HTMLDivElement>(null);
  const els = useRef<(HTMLDivElement | null)[]>([]);
  const live = useRef({ crate, answer, wake: () => {} });
  live.current.crate = crate;
  live.current.answer = answer;
  useEffect(() => live.current.wake(), [crate, answer]);

  useEffect(() => {
    const queries = [matchMedia("(min-width: 1000px)"), matchMedia("(min-height: 600px)"), matchMedia("(prefers-reduced-motion: no-preference)")];
    const check = () => setWalk(canWalk());
    queries.forEach((q) => q.addEventListener("change", check));
    return () => queries.forEach((q) => q.removeEventListener("change", check));
  }, []);

  useEffect(() => {
    if (!walk) return;
    let stop = () => {}, gone = false;
    // The 3D code loads after the hero is on screen, and never where the page is flat.
    void import("./flight").then(({ fly }) => {
      if (gone) return;
      const nodes = { root: root.current!, stage: stage.current!, canvas: canvas.current!, hero: hero.current!, drawing: drawing.current!, space: space.current!, lens: lens.current!, boards: els.current.map((e) => e!) };
      try { stop = fly(nodes, live.current, { sync: setSync, play: setPlay }); } catch { setWalk(false); }
    }, () => setWalk(false));
    return () => { gone = true; stop(); };
  }, [walk]);

  const list = [<LanesBoard />, <SyncBoard p={walk ? sync : 1} />, <PlayBoard p={walk ? play : 1} />, <GateBoard answer={answer} setAnswer={setAnswer} />];
  const top = (
    <div className="wrap intro" ref={hero}>
      <div>{children}</div>
      <HeroPart crate={crate} setCrate={setCrate} svg={drawing} />
    </div>
  );
  const ids = ["agents", "sync", "playtests", "live"];
  if (!walk)
    return <div className="flat" key="flat">{top}<div className="wrap">{list.map((b, i) => <section key={i} id={ids[i]}>{b}</section>)}</div></div>;
  return (
    <div className="hall" key="hall" ref={root} style={{ height: `${(LENGTH + 1) * 100}vh` }}>
      {/* A link to a board that plays with the scroll lands a little into it. */}
      {ids.map((id, i) => <span key={id} id={id} className="hall-stop" style={{ top: `${(stops[i][0] + (i === 1 || i === 2 ? 0.4 : 0.03)) * 100}vh` }} />)}
      <div className="hall-stage" ref={stage}>
        <canvas ref={canvas} aria-hidden />
        {top}
        <div className="hall-space" ref={space}>
          <div className="hall-lens" ref={lens}>
            {list.map((b, i) => <div key={i} className="hall-board" ref={(el) => { els.current[i] = el; }}>{b}</div>)}
          </div>
        </div>
      </div>
    </div>
  );
}
