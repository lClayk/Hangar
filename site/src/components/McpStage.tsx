import type { ReactNode } from "react";
import { useStory } from "../motion";

// An agent's Hangar MCP calls and what comes back: a small reply, a value in the wrong form answered with the form it
// wants, then the fix written to its file. Each line arrives in turn, the way a session reads.
//
// Steps: line i shows from step i + 1. Reduced motion shows every line.
// A reply line is a list of pieces that wrap whole, so a name never parts from its value on a narrow screen.
type Entry = { call: true; tool: string; args: string } | { call: false; parts: ReactNode[]; note?: string };

const entries: Entry[] = [
  { call: true, tool: "inspect", args: "Workspace/Lobby/Door" },
  { call: false, parts: ["Door", <Dim key="p">Part,</Dim>, <Dim key="f">from places/Lobby/Door.model.json</Dim>] },
  {
    call: false,
    parts: [
      <Pair key="s" name="Size" value="[4, 8, 1]" />,
      <Pair key="t" name="Transparency" value="0.5" />,
      <Pair key="a" name="Anchored" value="true" />,
    ],
  },
  { call: false, parts: [<Pair key="c" name="Children" value="Hinge, ProximityPrompt" />], note: "41 tokens" },
  { call: true, tool: "instance set", args: 'Workspace.Lobby.Door Size "4 9 1"' },
  { call: false, parts: ["Size takes a Vector3, like", <V key="v">[4, 9, 1]</V>] },
  { call: true, tool: "instance set", args: "Workspace.Lobby.Door Size [4, 9, 1]" },
  { call: false, parts: ["Set Size. Wrote", "places/Lobby/Door.model.json"] },
];

const beats = [600, 380, 140, 140, 900, 420, 900, 420] as const;
const POSTER = entries.length;

export function McpStage() {
  const { ref, step } = useStory<HTMLDivElement>(beats, POSTER);
  return (
    <div
      ref={ref}
      role="img"
      aria-label="An agent inspects a door in Studio and gets a four line reply. It sets Size in the wrong form, is told the form Size takes, then sets it and the change is written to the door's file."
      className="overflow-hidden rounded-[14px] border border-white/[0.09] bg-panel">
      <div className="flex h-11 items-center gap-2 border-b border-divider px-4 text-[13px]">
        <span className="text-title">Lobby door resize</span>
        <span className="text-faint">Hangar MCP</span>
      </div>
      <div className="px-3 py-4 font-mono text-[clamp(10px,2.9vw,12px)] leading-[1.7] sm:px-5 sm:text-[12.5px]">
        {entries.map((e, i) => (
          <div
            key={i}
            className={`mv flex gap-3 ${e.call && i > 0 ? "mt-4" : ""}`}
            style={{ opacity: step > i ? 1 : 0, transform: step > i ? "none" : "translateY(6px)" }}
          >
            <span className="w-2 shrink-0 select-none text-faint">{e.call ? ">" : ""}</span>
            {e.call ? (
              <span className="min-w-0 [overflow-wrap:anywhere]">
                <span className="text-title">{e.tool}</span> <span className="text-muted">{e.args}</span>
              </span>
            ) : (
              <span className="flex min-w-0 flex-1 flex-wrap gap-x-[1ch] text-text">
                {e.parts.map((part, j) => (
                  <span key={j} className="[overflow-wrap:anywhere]">
                    {part}
                  </span>
                ))}
                {e.note && <span className="ml-auto whitespace-nowrap pl-3 text-faint">{e.note}</span>}
              </span>
            )}
          </div>
        ))}
      </div>
    </div>
  );
}

function Pair({ name, value }: { name: string; value: string }) {
  return (
    <span className="mr-[1ch]">
      {name} <V>{value}</V>
    </span>
  );
}

function V({ children }: { children: ReactNode }) {
  return <span className="text-[#f0b37e]">{children}</span>;
}

function Dim({ children }: { children: ReactNode }) {
  return <span className="text-faint">{children}</span>;
}
