import type { ReactNode } from "react";
import { useStory } from "../motion";
import { Dot, Icon, Swap, type IconName } from "./ui";

// Sync both ways: a saved file reaches Studio, then an edit made in Studio comes back to its file.
//
// Steps: 0 idle, 1 Products.luau is saved with a new price, 2 the change travels to Studio, 3 Studio has it,
// 4 someone changes the Door's Transparency in Studio, 5 it travels back, 6 Door.model.json has it.
// Reduced motion shows step 6, both changes made.
const beats = [900, 450, 750, 1500, 450, 750] as const;
const POSTER = 6;

export function SyncStage() {
  const { ref, step } = useStory<HTMLDivElement>(beats, POSTER);
  const toStudio = step >= 1;
  const inStudio = step >= 3;
  const studioEdit = step >= 4;
  const inFile = step >= 6;
  const log = inFile ? "back" : inStudio ? "there" : "idle";

  return (
    <div
      ref={ref}
      role="img"
      aria-label="A price saved in Products.luau reaches the Products module in Studio. Then the Door's Transparency, changed in Studio, is written back to Door.model.json."
    >
      <div className="flex flex-col items-stretch lg:flex-row">
        <Panel
          head={
            <>
              <Icon name="box" className="size-[14px] text-muted" />
              <span className="text-title">Lobby</span>
              <span className="font-mono text-[12px] text-faint">places/Lobby</span>
            </>
          }
        >
          <FileBlock name="src/shared/Products.luau">
            <Line n={1}>
              <K>return</K> {"{"}
            </Line>
            <Line n={2} lit={toStudio && !studioEdit}>
              {"  "}StarterPack = {"{"} price = <Val show={toStudio ? 1 : 0} values={["99", "149"]} /> {"}"},
            </Line>
            <Line n={3}>
              {"  "}VipPass = {"{"} price = <N>399</N> {"}"},
            </Line>
            <Line n={4}>{"}"}</Line>
          </FileBlock>
          <FileBlock name="src/workspace/Door.model.json">
            <Line n={1}>{"{"}</Line>
            <Line n={2}>
              {"  "}<S>"className"</S>: <S>"Part"</S>,
            </Line>
            <Line n={3} lit={inFile}>
              {"  "}<S>"properties"</S>: {"{"} <S>"Transparency"</S>: <Val show={inFile ? 1 : 0} values={["0", "0.5"]} /> {"}"}
            </Line>
            <Line n={4}>{"}"}</Line>
          </FileBlock>
        </Panel>

        <Wire step={step} />

        <Panel
          head={
            <>
              <span className="text-title">Studio</span>
              <span className="text-faint">Lobby</span>
              <span className="ml-auto flex items-center gap-2 text-[12.5px] text-muted">
                <Dot tone="green" /> Synced
              </span>
            </>
          }
        >
          <div className="py-2 text-[13px]">
            <Tree depth={0} icon="cube" name="Workspace" />
            <Tree depth={1} icon="cube" name="Door" kind="Part" selected />
            <Tree depth={0} icon="box" name="ReplicatedStorage" />
            <Tree depth={1} icon="box" name="Shared" />
            <Tree depth={2} icon="file" name="Products" kind="ModuleScript" lit={inStudio && !studioEdit} />
          </div>
          <div className="border-t border-divider px-4 py-3 text-[13px]">
            <div className="text-[12px] text-faint">Properties of Door</div>
            <div className="mt-2 grid grid-cols-[1fr_auto] gap-y-1.5">
              <span className="text-muted">Anchored</span>
              <span className="text-text">true</span>
              <span className="relative text-muted">
                <Glow on={studioEdit && !inFile} />
                <span className="relative">Transparency</span>
              </span>
              <span className="relative text-right text-title">
                <Val show={studioEdit ? 1 : 0} values={["0", "0.5"]} />
              </span>
            </div>
          </div>
        </Panel>
      </div>
      <p className="mt-5 flex items-center gap-2.5 text-[14px] text-muted">
        <Swap
          show={log}
          options={[
            ["idle", "Watching places/Lobby"],
            ["there", "Products.luau reached Studio as one undo step"],
            ["back", "The Studio edit was written to Door.model.json, its old copy kept in the journal"],
          ]}
        />
      </p>
    </div>
  );
}

function Panel({ head, children }: { head: ReactNode; children: ReactNode }) {
  return (
    <div className="min-w-0 flex-1 overflow-hidden rounded-[12px] border border-white/[0.08] bg-panel">
      <div className="flex h-11 items-center gap-2.5 border-b border-divider px-4 text-[13.5px]">{head}</div>
      {children}
    </div>
  );
}

function FileBlock({ name, children }: { name: string; children: ReactNode }) {
  return (
    <div className="border-b border-divider py-3 last:border-b-0">
      <div className="flex items-center gap-2 px-4 pb-2 font-mono text-[12px] text-faint">
        <Icon name="file" className="size-3" />
        {name}
      </div>
      <pre className="overflow-x-auto font-mono text-[clamp(10px,2.7vw,12.5px)] leading-[1.75] text-text">{children}</pre>
    </div>
  );
}

// A highlight band behind the line or row that just changed, faded with opacity so nothing repaints.
function Glow({ on }: { on: boolean }) {
  return <span aria-hidden className="mv absolute -inset-x-4 inset-y-0 bg-white/[0.06]" style={{ opacity: on ? 1 : 0 }} />;
}

function Line({ n, lit = false, children }: { n: number; lit?: boolean; children: ReactNode }) {
  return (
    <div className="relative px-1 sm:px-4">
      <span aria-hidden className="mv absolute inset-0 border-l-2 border-green bg-green/[0.08]" style={{ opacity: lit ? 1 : 0 }} />
      <span className="relative mr-1 sm:mr-4 inline-block w-3 select-none text-right text-[#4a4a4a]">{n}</span>
      <span className="relative whitespace-pre-wrap">{children}</span>
    </div>
  );
}

function Val({ show, values }: { show: 0 | 1; values: readonly [string, string] }) {
  return (
    <Swap
      show={show}
      vertical
      className="text-[#f0b37e]"
      options={[
        [0, values[0]],
        [1, values[1]],
      ]}
    />
  );
}

const K = ({ children }: { children: ReactNode }) => <span className="text-[#c49cf5]">{children}</span>;
const N = ({ children }: { children: ReactNode }) => <span className="text-[#f0b37e]">{children}</span>;
const S = ({ children }: { children: ReactNode }) => <span className="text-[#9fd49a]">{children}</span>;

function Tree({ depth, icon, name, kind, selected = false, lit = false }: { depth: number; icon: IconName; name: string; kind?: string; selected?: boolean; lit?: boolean }) {
  return (
    <div className={`relative flex h-8 items-center gap-2 pr-4 ${selected ? "bg-white/[0.04]" : ""}`} style={{ paddingLeft: 16 + depth * 18 }}>
      <span aria-hidden className="mv absolute inset-0 border-l-2 border-green bg-green/[0.08]" style={{ opacity: lit ? 1 : 0 }} />
      <Icon name={icon} className="relative size-[14px] text-muted" />
      <span className="relative text-text">{name}</span>
      {kind && <span className="relative text-[12px] text-faint">{kind}</span>}
    </div>
  );
}

// The link between the two panels and the change travelling along it: right to Studio, then back.
// Horizontal beside the panels on wide screens, vertical between them when they stack.
// The pulse is a wire-long strip, bright at its leading end, slid along with a transform. Going out it starts one
// length before the wire; coming back it is first moved, unseen, one length past it.
function Wire({ step }: { step: number }) {
  const back = step >= 4;
  const offset = step < 2 ? -100 : step === 4 ? 100 : 0;
  const shown = step === 2 || step === 5;
  const pulse = (axis: "X" | "Y", reach: number, className: string) => {
    const dir = axis === "X" ? (back ? "left" : "right") : back ? "top" : "bottom";
    return (
      <span
        className={`absolute inset-0 ${className}`}
        style={{
          transform: `translate${axis}(${offset}%)`,
          opacity: shown ? 1 : 0,
          transition: `opacity 260ms var(--ease-quick), transform ${step === 4 ? 0 : 750}ms cubic-bezier(0.65, 0, 0.35, 1)`,
          background: `linear-gradient(to ${dir}, transparent calc(100% - ${reach}px), #fff calc(100% - ${reach / 4}px))`,
        }}
      />
    );
  };
  return (
    <div aria-hidden className="relative flex shrink-0 items-center justify-center max-lg:h-14 lg:w-24">
      <span className="absolute bg-border max-lg:inset-y-0 max-lg:left-1/2 max-lg:w-px lg:inset-x-0 lg:top-1/2 lg:h-px" />
      <span className="absolute overflow-hidden max-lg:inset-y-0 max-lg:left-1/2 max-lg:w-px lg:inset-x-0 lg:top-1/2 lg:h-px">
        {pulse("X", 64, "max-lg:hidden")}
        {pulse("Y", 40, "lg:hidden")}
      </span>
    </div>
  );
}
