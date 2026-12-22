import { useState } from "react";
import { Icon, StatusIcon, type IconName, type Status } from "../components/ui";
import { places } from "./Stations";
import { Still } from "./Shot";

// Hangar's own window with an agent open, and that agent's Studio in front of it. Made-up data; answers and
// Show or Hide only change this picture.
type Session = {
  title: string; agent: string; place: keyof typeof places; ago: string; task: string; add: number; del: number; files: string[]; mins: number;
  log: [IconName, string, string, string][]; ask?: [string, string]; warn?: string; skills: string;
};

const sessions: Session[] = [
  {
    title: "Shop purchase fix", agent: "Codex", place: "Shop", ago: "1m", add: 22, del: 10, mins: 15, files: ["server/Shop.luau", "shared/Products.luau"],
    task: "New players get ProductNotFound when buying the starter pack. Find why and fix it, then test a purchase in a 2-player playtest.",
    log: [["database", "Read DataStore", "PlayerData", "on test"], ["play", "Playtest with 2 players,", "purchase succeeded", ""]],
    ask: ["publish Shop", "Published Shop"], warn: "Infinite yield possible on ReplicatedStorage", skills: "Data, UI",
  },
  {
    title: "Lobby lighting", agent: "Claude Code", place: "Lobby", ago: "4m", add: 18, del: 6, mins: 9, files: ["client/Lighting.luau"],
    task: "The lobby is too dark at night. Add two lamps by the entrance and warm up the light.",
    log: [["cube", "Created", "2 lamps", "in Workspace/Lobby"], ["check", "Took a render,", "entrance is lit", ""]],
    ask: ["publish Lobby", "Published Lobby"], skills: "Building",
  },
  {
    title: "Spawn points", agent: "Claude Code", place: "Arena", ago: "now", add: 9, del: 2, mins: 6, files: ["server/Spawns.luau"],
    task: "Players spawn inside each other in the arena. Spread the spawn points out and check with 4 players.",
    log: [["cube", "Moved", "3 spawn points", "in Workspace/Arena"], ["play", "Playtest running with", "4 players", ""]],
    skills: "Building, Data",
  },
];

type Answer = "allow" | "deny";

export function AgentsStage() {
  const [at, open] = useState(0);
  const [answers, setAnswers] = useState<Record<number, Answer | undefined>>({});
  const [hidden, setHidden] = useState<Record<number, boolean>>({});
  const s = sessions[at];
  const answer = answers[at];
  const status = (i: number): Status => (!sessions[i].ask ? "working" : answers[i] ? "done" : "waiting");
  const waiting = sessions.filter((_, i) => status(i) === "waiting").length;
  const step = (by: number) => open((at + by + sessions.length) % sessions.length);
  const shown = !hidden[at];

  return (
    <section className="app-stage" aria-label="Interactive demo of Hangar's window">
      <div className="app">
        <div className="app-title">
          <span className="app-mark">M</span><strong>MyGame</strong>
          <Icon name="chevron" className="size-3.5 text-muted" />
          <Icon name="search" className="app-title-icon size-4" /><Icon name="compose" className="size-4" />
          <svg viewBox="0 0 92 12" className="app-controls" aria-hidden><path d="M2 6h9M42 2h8v8h-8zM82 2l8 8m0-8-8 8" stroke="currentColor" fill="none" /></svg>
        </div>
        <div className="app-side">
          <div className="app-nav">
            <span><Icon name="home" /> Overview</span>
            <span><Icon name="inbox" /> Inbox {waiting > 0 && <b>{waiting}</b>}</span>
            <span><Icon name="activity" /> Activity</span>
          </div>
          <div className="app-nav app-game">
            <small>Game <Icon name="chevron" className="size-3" /></small>
            <span><Icon name="game" /> Game</span>
            <span><Icon name="box" /> Places</span>
            <span><Icon name="shield" /> Rules</span>
            <span><Icon name="book" /> Skills</span>
          </div>
          <div className="app-agents" role="group" aria-label="Agents">
            <small>Agents <Icon name="chevron" className="size-3" /></small>
            {sessions.map((x, i) => (
              <button type="button" key={x.title} aria-pressed={i === at} onClick={() => open(i)}>
                <StatusIcon status={status(i)} className="size-[15px] shrink-0" />
                <span>{x.title}</span><time>{x.ago}</time>
              </button>
            ))}
          </div>
        </div>
        <div className="app-main">
          <div className="app-head">
            <StatusIcon status={status(at)} className="size-[15px]" /> <strong>{s.title}</strong>
            <Icon name="more" className="app-more size-4" /><span>{at + 1} / {sessions.length}</span>
            <button type="button" aria-label="Previous agent" onClick={() => step(-1)}><Icon name="down" className="size-4 rotate-180" /></button>
            <button type="button" aria-label="Next agent" onClick={() => step(1)}><Icon name="down" className="size-4" /></button>
          </div>
          <div className="app-body" key={at}>
            <h3>{s.title}</h3>
            <p>{s.task}</p>
            <div className="app-stats">
              <span><b>{s.files.length}</b> {s.files.length === 1 ? "file" : "files"}</span>
              <span><b className="text-green">+{s.add}</b> <b className="text-red">-{s.del}</b></span>
              <span><b>{s.mins} min</b> working</span>
            </div>
            <h4>Activity</h4>
            <ol className="app-log">
              <li><Icon name="terminal" /><span><b>{s.agent}</b> took the task</span><time>{s.mins} min ago</time></li>
              {s.log.slice(0, 1).map(([icon, a, b, c]) => <li key={b}><Icon name={icon} /><span>{a} <b>{b}</b> {c}</span><time>{s.mins - 3} min ago</time></li>)}
              <li><Icon name="file" /><div className="app-card"><p><b>Changed {s.files.length} {s.files.length === 1 ? "file" : "files"}</b> <b className="text-green">+{s.add}</b> <b className="text-red">-{s.del}</b></p><p>{s.files.map((f) => <code key={f}>{f}</code>)}</p></div><time>5 min ago</time></li>
              {s.log.slice(1).map(([icon, a, b, c]) => <li key={b}><Icon name={icon} /><span>{a} <b>{b}</b> {c}</span><time>4 min ago</time></li>)}
              {s.ask && (
                <li className="app-ask"><Icon name={answer === "allow" ? "check" : answer === "deny" ? "close" : "shield"} className={answer === "allow" ? "text-green" : answer === "deny" ? "text-red" : "text-orange"} />
                  <div className="app-card">
                    <p role="status">{answer === "allow" ? <><b>{s.ask[1]}</b> to live</> : answer === "deny" ? <>You denied this request</> : <>Wants to <b>{s.ask[0]}</b> on <b>live</b> <time>with Main key</time></>}</p>
                    <div>
                      {answer ? (
                        <button type="button" onClick={() => setAnswers({ ...answers, [at]: undefined })}>Ask again</button>
                      ) : (
                        <>
                          <button type="button" className="app-yes" onClick={() => setAnswers({ ...answers, [at]: "allow" })}>Allow</button>
                          <button type="button" onClick={() => setAnswers({ ...answers, [at]: "allow" })}>Allow for session</button>
                          <button type="button" className="app-no" onClick={() => setAnswers({ ...answers, [at]: "deny" })}>Deny</button>
                        </>
                      )}
                    </div>
                  </div>
                </li>
              )}
            </ol>
          </div>
          <div className="app-info">
            <dl>
              <div><dt>Status</dt><dd><StatusIcon status={status(at)} className="size-[14px]" /> {{ waiting: "Waiting on you", working: "Working", done: "Done" }[status(at)]}</dd></div>
              <div><dt>Agent</dt><dd>{s.agent}</dd></div>
              <div><dt>Place</dt><dd>{s.place}, lane {at + 1}</dd></div>
              <div><dt>Sync</dt><dd><i /> Synced</dd></div>
              <div><dt>Studio</dt><dd>{shown ? "Shown" : "Hidden"} <button type="button" onClick={() => setHidden({ ...hidden, [at]: shown })}>{shown ? "Hide" : "Show"}</button></dd></div>
              <div><dt>Skills</dt><dd>{s.skills}</dd></div>
            </dl>
            <h5><Icon name="terminal" className="size-4" /> Output</h5>
            {[...(s.warn ? [[s.warn, "warn"]] : []), ...places[s.place].output].map(([line, tone]) => <p key={line} data-tone={tone}><time>4 min</time> {line}</p>)}
          </div>
        </div>
      </div>

      <div className="studio" data-hidden={shown ? undefined : ""} aria-hidden={!shown}>
        <Still name={places[s.place].shot} label={places[s.place].label} />
      </div>
    </section>
  );
}
