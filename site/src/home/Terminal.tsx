import { Fragment, type ReactNode, type Ref } from "react";

// Claude Code in a terminal.
export type Line = { call: string; args: string } | { out: string; tone?: "bad" | "good" } | { say: string };

export function Terminal({ folder, you, lines, busy, input, foot, log }: { folder: string; you?: string; lines: Line[]; busy?: boolean; input?: ReactNode; foot?: ReactNode; log?: Ref<HTMLDivElement> }) {
  return (
    <div className="term">
      <div className="term-tabs"><span><Clawd /> Claude Code <svg viewBox="0 0 8 8" stroke="currentColor" aria-hidden><path d="m1 1 6 6M7 1 1 7" /></svg></span><i>+</i><svg className="win-buttons" viewBox="0 0 74 10" fill="none" stroke="currentColor" aria-hidden><path d="M1 5h9M33 1h8v8h-8zM64.5.5l9 9M73.5.5l-9 9" /></svg></div>
      <div className="term-log" ref={log} role="log" aria-label="What the agent does">
        <div className="term-hello"><Clawd /><p><b>Claude Code</b><br />~/MyGame/{folder}</p></div>
        {you && <p className="term-you">{you}</p>}
        {lines.map((l, i) => (
          <Fragment key={i}>
            {"call" in l ? <p className="term-call"><b>hangar - {l.call}</b> (MCP)({l.args})</p>
              : "out" in l ? <p className="term-out" data-tone={l.tone} data-first={"call" in (lines[i - 1] ?? {}) || undefined}>{l.out}</p>
              : <p className="term-call term-say">{l.say}</p>}
          </Fragment>
        ))}
        {busy && <p className="term-busy">Working… <span>(esc to interrupt)</span></p>}
      </div>
      <div className="term-input">{input ?? <u />}</div>
      <div className="term-foot">{foot ?? "? for shortcuts"}</div>
    </div>
  );
}

const Clawd = () => <svg className="clawd" viewBox="0 0 18 10" fill="#d97757" aria-hidden><path d="M3 0h12v3h2.5v2.5H15V8H3V5.5H.5V3H3zM4 8h1.3v2H4zM6.5 8h1.3v2H6.5zM10.2 8h1.3v2h-1.3zM12.7 8H14v2h-1.3z" /><path d="M5.5 2.2h1.3v2H5.5zM11.2 2.2h1.3v2h-1.3z" fill="#0c0c0d" /></svg>;
