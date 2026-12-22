import { useEffect, useRef, useState } from "react";
import { Icon } from "../components/ui";
import { Film, shots } from "./Shot";
import { Terminal, type Line } from "./Terminal";

// Give an agent a task and watch the tools it calls. Each task changes the door in Studio, and they add up.
type Task = { ask: string; lines: Line[]; lands: number };

const tasks: Task[] = [
  {
    ask: "Make the lobby door 2 studs taller", lands: 3,
    lines: [
      { call: "inspect", args: 'path: "Workspace/Lobby/Door"' },
      { out: "Size [4, 8, 0.4]" },
      { call: "instance", args: "set Door Size [4, 10, 0.4]" },
      { out: "Wrote places/Lobby/Door.model.json", tone: "good" },
      { say: "The door is 10 studs tall now." },
    ],
  },
  {
    ask: "Hang a lamp over it", lands: 1,
    lines: [
      { call: "instance", args: "create Model Lamp in Workspace/Lobby" },
      { out: "Wrote places/Lobby/Lamp.model.json", tone: "good" },
      { call: "render", args: 'instance: "Workspace/Lobby"' },
      { out: "Rendered Lobby with the latest file edits" },
      { say: "I added a lamp over the door." },
    ],
  },
  {
    ask: "Playtest it with 2 players", lands: 1,
    lines: [
      { call: "playtest", args: 'action: "run", players: 2' },
      { out: "[server] Player1 joined" },
      { out: "[server] Player2 joined" },
      { out: "[client] Door opened", tone: "good" },
      { say: "Both players went through the door, with no errors in the Output." },
    ],
  },
];

export function TaskStage() {
  const [current, setCurrent] = useState<number | null>(null);
  const [shown, setShown] = useState(0);
  const [done, setDone] = useState<number[]>([]);
  const timer = useRef(0);
  const log = useRef<HTMLDivElement>(null);
  const task = current === null ? null : tasks[current];
  const busy = task !== null && shown < task.lines.length;

  useEffect(() => {
    if (!task || shown >= task.lines.length) return;
    const wait = matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : "call" in task.lines[shown] ? 650 : "say" in task.lines[shown] ? 700 : 420;
    timer.current = window.setTimeout(() => {
      if (shown === task.lands) setDone((d) => [...new Set([...d, current!])]);
      setShown(shown + 1);
    }, wait);
    return () => clearTimeout(timer.current);
  }, [task, shown, current]);
  useEffect(() => { log.current?.scrollTo({ top: log.current.scrollHeight }); }, [shown]);

  // The first task runs once by itself when the picture comes on screen.
  const stage = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const io = new IntersectionObserver(([e]) => {
      if (!e.isIntersecting) return;
      io.disconnect();
      setCurrent((c) => c ?? 0);
    }, { threshold: 0.6 });
    io.observe(stage.current!);
    return () => io.disconnect();
  }, []);

  const send = (i: number) => { if (!busy) { setCurrent(i); setShown(0); } };
  const [tall, lamp, played] = [0, 1, 2].map((i) => +done.includes(i));
  const state = shots.door.states[`${tall}${lamp}`], pieces = played ? state.open : current === 0 ? state.door : current === 1 && lamp ? state.lamp : state.none;

  return (
    <div className="task" ref={stage}>
      <div className="task-chat">
        <Terminal folder="places/Lobby" log={log} you={task?.ask} lines={task ? task.lines.slice(0, shown) : []} busy={busy}
          foot={done.length > 0 && !busy ? <button type="button" onClick={() => { setDone([]); setCurrent(null); setShown(0); }}>Start over</button> : undefined} />
        <div className="task-asks" role="group" aria-label="Tasks">
          {tasks.map((t, i) => (
            <button type="button" key={t.ask} disabled={busy} data-done={done.includes(i) || undefined} onClick={() => send(i)}>
              {t.ask} <Icon name={done.includes(i) ? "check" : "down"} className={done.includes(i) ? "size-4" : "size-4 rotate-180"} />
            </button>
          ))}
        </div>
      </div>
      <Film base="door" sheet="door-sheet" pieces={pieces} label={`Roblox Studio with a lobby. It has a${tall ? " tall" : ""} door${lamp ? ", a lit lamp over it" : ""}${played ? " standing open, and two players running through" : ""}.`} />
    </div>
  );
}
