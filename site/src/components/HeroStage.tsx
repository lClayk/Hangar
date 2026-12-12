import { useState } from "react";
import { Dot, Icon, StatusIcon, type IconName, type Status } from "./ui";

// A self-contained example. A choice only changes the selected session in this preview.
type Session = {
  title: string;
  agent: string;
  log: [IconName, string, string][];
  action: string;
  result: string;
};

const sessions: Session[] = [
  {
    title: "Lobby lighting",
    agent: "Claude Code",
    log: [
      ["check", "Playtest passed", "2 players"],
      ["cube", "Edited 4 lights", "Workspace / Lobby"],
      ["file", "Lighting.luau", "+18  −6"],
    ],
    action: "publish Lobby to the live game",
    result: "Published Lobby to the live game",
  },
  {
    title: "Shop purchase fix",
    agent: "Codex",
    log: [
      ["check", "Purchase test passed", "2 players"],
      ["file", "Products.luau", "+12  −4"],
      ["database", "Read player data", "Test"],
    ],
    action: "write to the test DataStore",
    result: "Updated the test DataStore",
  },
  {
    title: "Spawn points",
    agent: "Claude Code",
    log: [
      ["cube", "Moved 3 spawn points", "Workspace / Lobby"],
      ["file", "Spawns.luau", "+9  −2"],
      ["check", "Type check passed", "luau-lsp"],
    ],
    action: "run Luau in Studio",
    result: "Ran Luau in Studio",
  },
];

type Decision = "allow" | "deny";

export function HeroStage() {
  const [selected, select] = useState(0);
  const [decisions, setDecisions] = useState<Partial<Record<number, Decision>>>({});
  const session = sessions[selected];
  const decision = decisions[selected];
  const setDecision = (value: Decision | undefined) => setDecisions({ ...decisions, [selected]: value });
  const status = (i: number): Status => decisions[i] ? "done" : "waiting";

  return (
    <section aria-label="Interactive agent demo" className="demo">
      <div className="demo-bar">
        <img src={import.meta.env.BASE_URL + "favicon.svg"} width="23" height="23" alt="" />
        <strong>MyGame</strong>
        <span className="text-edge">/</span>
        Agents
        <span className="ml-auto">Interactive demo</span>
      </div>
      <div className="demo-grid">
        <div className="sessions" role="group" aria-label="Example sessions">
          <div className="demo-label">Agents <span>{sessions.length}</span></div>
          {sessions.map(({ title, agent }, i) => (
            <button type="button" key={title} aria-pressed={selected === i} onClick={() => select(i)}>
              <StatusIcon status={status(i)} className="mt-0.5 size-[15px] shrink-0" />
              <span>
                {title}
                <small>{agent}</small>
                <span className="sr-only">{decisions[i] ? "Finished" : "Waiting for approval"}</span>
              </span>
            </button>
          ))}
        </div>
        <div className="session-body">
          <div className="flex items-center gap-2.5">
            <StatusIcon status={status(selected)} className="size-[18px]" />
            <h3 className="text-lg font-semibold tracking-tight text-white">{session.title}</h3>
            <span className="ml-auto hidden text-muted sm:block">{session.agent}</span>
          </div>
          <div className="decision" role="group" aria-label="Simulate an approval">
            <div className="flex items-start gap-2" role="status" aria-atomic="true">
              {decision ? (
                <>
                  <Icon name={decision === "allow" ? "check" : "close"} className={decision === "allow" ? "text-green" : "text-red"} />
                  {decision === "allow" ? session.result : "Denied the request to " + session.action}
                </>
              ) : (
                <>
                  <Icon name="shield" className="text-orange" />
                  <span><strong>{session.agent}</strong> wants to <strong>{session.action}</strong>.</span>
                </>
              )}
            </div>
            <div className="mt-4 flex items-center gap-2">
              <button type="button" className={decision ? "" : "accept"} onClick={() => setDecision(decision ? undefined : "allow")}>
                {decision ? <><Icon name="reset" className="size-3.5" /> Try again</> : "Allow once"}
              </button>
              {!decision && <button type="button" onClick={() => setDecision("deny")}>Deny</button>}
              <span className="ml-auto text-xs text-muted max-sm:hidden">
                {decision ? (decision === "allow" ? "Allowed once" : "Denied") : "Rule set to Ask"}
              </span>
            </div>
          </div>
          <div className="demo-label">Activity</div>
          {session.log.map(([icon, action, detail]) => (
            <div className="event" key={action}>
              <Icon name={icon} className={icon === "check" ? "size-4 text-green" : "size-4 text-muted"} />
              {action}
              <span className="ml-auto text-muted">{detail}</span>
            </div>
          ))}
        </div>
        <div className="place-preview">
          <div className="flex items-center gap-2">
            <Icon name="box" className="size-4 text-muted" />
            <strong>Lobby</strong>
            <span className="ml-auto flex items-center gap-1.5 text-xs text-nav"><Dot tone="green" /> Synced</span>
          </div>
          <img src={import.meta.env.BASE_URL + "hangar.svg"} alt="" width="800" height="640" />
          <div className="event"><Icon name="branch" /> Studio lane<span className="ml-auto text-nav">Local</span></div>
          <div className="event"><Icon name="sync" /> Two-way sync<span className="ml-auto text-nav">On</span></div>
        </div>
      </div>
    </section>
  );
}
