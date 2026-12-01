import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useStory } from "../motion";
import { Cursor, Dot, Icon, StatusIcon, Swap, type IconName, type Status } from "./ui";

// The hero: Hangar's Overview for a demo game. An agent asks to publish Lobby on live, the request lands in
// Needs you, you allow it once, and the agent goes on to publish. Made-up data only.
//
// Steps: 0 the agent is playtesting, 1 its request lands, 2 the Inbox counts it, 3 the pointer reaches Allow,
// 4 it presses, 5 allowed and the agent publishes, 6 published. Reduced motion shows step 2, no pointer.
const beats = [1500, 700, 900, 1000, 260, 1700] as const;
const POSTER = 2;

// The request card's height plus the gap under it; what sits below slides by this before the card lands.
const SLOT = 116;

export function HeroStage() {
  const { ref, step } = useStory<HTMLDivElement>(beats, POSTER, 0.2);
  const allow = useRef<HTMLSpanElement>(null);
  const [target, setTarget] = useState({ x: 0, y: 0, rest: { x: 0, y: 0 } });

  // Where the pointer starts and where Allow is, in the stage's own pixels. Measured on mount and resize, and again
  // once the card has landed, just before the pointer sets off.
  const landedSettled = step >= 2;
  useLayoutEffect(() => {
    const stage = ref.current;
    const button = allow.current;
    if (!stage || !button) return;
    const measure = () => {
      const s = stage.getBoundingClientRect();
      const b = button.getBoundingClientRect();
      setTarget({
        x: b.left - s.left + b.width * 0.55,
        y: b.top - s.top + b.height * 0.55,
        rest: { x: Math.min(s.width - 40, b.left - s.left + 340), y: b.top - s.top + 150 },
      });
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(stage);
    return () => ro.disconnect();
  }, [ref, landedSettled]);

  const landed = step >= 1;
  const counted = step >= 2;
  const allowed = step >= 5;
  const agent: Status = counted && !allowed ? "waiting" : "working";
  const agentLine = allowed ? (step >= 6 ? "published" : "publishing") : counted ? "wants" : "playtest";
  const pointerAt = step >= 3 ? target : target.rest;

  return (
    <div
      ref={ref}
      role="img"
      aria-label="Hangar's Overview for a demo game. An agent asks to publish the Lobby place on live, the request lands in Needs you, and you allow it once."
      className="relative overflow-hidden rounded-[14px] border border-white/[0.09] bg-black shadow-[0_0_0_1px_rgba(0,0,0,0.6),0_40px_120px_-20px_rgba(255,255,255,0.06)]"
    >
      <TitleBar />
      <div className="flex">
        <Sidebar agent={agent} inbox={counted && !allowed ? 2 : 1} />
        <div className="min-w-0 flex-1 rounded-tl-[10px] border-l border-t border-border bg-panel max-sm:rounded-none max-sm:border-l-0">
          <div className="flex h-12 items-center gap-2.5 border-b border-divider px-5 text-[14px] font-medium text-title">
            <Icon name="home" className="size-[15px] text-muted" />
            Overview
          </div>
          <div className="flex gap-12 px-5 pb-10 pt-8 sm:px-8 lg:px-12">
            <div className="min-w-0 flex-1">
              <div className="flex items-baseline gap-2 text-[14px] font-semibold text-title">
                Needs you
                <Swap show={counted && !allowed ? 2 : 1} vertical className="font-normal text-faint" options={[[1, "1"], [2, "2"]]} />
              </div>

              {/* The request card: lands from above while what is below makes room. */}
              <div
                className="mv mt-3 rounded-[10px] border border-border bg-card"
                style={{ height: SLOT - 12, opacity: landed ? 1 : 0, transform: landed ? "none" : "translateY(-10px) scale(0.985)" }}
              >
                <div className="flex h-[52px] items-center gap-2 border-b border-divider px-4 text-[13.5px]">
                  <Icon name="shield" className="size-[14px] shrink-0 text-orange" />
                  <span className="truncate text-muted">
                    <span className="text-text max-lg:hidden">Shop purchase fix </span>Wants to <span className="text-title">publish Lobby</span> on{" "}
                    <span className="text-title">live</span>
                  </span>
                  <span className="ml-auto hidden shrink-0 text-[12.5px] text-faint xl:inline">with Main key</span>
                </div>
                <div className="relative flex h-[51px] items-center px-4">
                  <div className="mv flex items-center gap-2" style={{ opacity: allowed ? 0 : 1, transform: allowed ? "translateY(-6px)" : "none" }}>
                    <span
                      ref={allow}
                      className="mv-quick relative rounded-[6px] bg-white px-3 py-[5px] text-[13px] font-medium text-black"
                      style={{ transform: step === 4 ? "scale(0.94)" : "none" }}
                    >
                      Allow
                    </span>
                    <span className="rounded-[6px] bg-pop px-3 py-[5px] text-[13px] text-text">Allow for session</span>
                    <span className="rounded-[6px] bg-pop px-3 py-[5px] text-[13px] text-red max-[420px]:hidden">Deny</span>
                  </div>
                  <div
                    className="mv absolute inset-x-4 flex items-center gap-2 text-[13px]"
                    style={{ opacity: allowed ? 1 : 0, transform: allowed ? "none" : "translateY(6px)" }}
                  >
                    <Icon name="check" className="size-[14px] text-green" />
                    <span className="text-text">Allowed once</span>
                    <span className="text-faint">by you</span>
                  </div>
                  <span className="ml-auto hidden text-[12.5px] text-faint lg:inline">Publish places on live is set to Ask</span>
                </div>
              </div>

              <div className="mv" style={{ transform: landed ? "none" : `translateY(-${SLOT}px)` }}>
                <div className="flex h-[50px] items-center gap-2.5 rounded-[10px] border border-border bg-card px-4 text-[13.5px]">
                  <Icon name="key" className="size-[14px] shrink-0 text-orange" />
                  <span className="text-title">Main key</span>
                  <span className="hidden truncate text-faint md:inline">MyGame live, MyGame test</span>
                  <span className="ml-auto shrink-0 text-[12.5px] text-muted">Expires in 12 days</span>
                </div>

                <div className="mt-10 flex items-baseline gap-2 text-[14px] font-semibold text-title">
                  Agents <span className="font-normal text-faint">3</span>
                </div>
                <div className="mt-3 rounded-[10px] border border-border bg-card px-4 py-1.5 text-[13.5px]">
                  <AgentRow
                    status={agent}
                    name="Shop purchase fix"
                    time={counted ? "now" : "1m ago"}
                    line={
                      <Swap
                        show={agentLine}
                        options={[
                          ["playtest", "Playtest with 2 players, purchase succeeded"],
                          ["wants", "Wants to publish Lobby on live"],
                          ["publishing", "Publishing Lobby on live"],
                          ["published", "Published Lobby on live"],
                        ]}
                      />
                    }
                  />
                  <AgentRow status="working" name="Lobby UI pass" time="6 min ago" line="Changed 1 file" />
                  <div className="flex h-9 items-center gap-2 text-[12.5px] text-faint">
                    <Icon name="chevronRight" className="size-3" /> Finished 1
                  </div>
                </div>
              </div>
            </div>
            <Aside />
          </div>
        </div>
      </div>
      <Cursor x={pointerAt.x} y={pointerAt.y} shown={step >= 3 && step < 6} pressed={step === 4} />
    </div>
  );
}

function AgentRow({ status, name, time, line }: { status: Status; name: string; time: string; line: ReactNode }) {
  return (
    <div className="flex h-10 items-center gap-2.5">
      <Swap
        show={status}
        className="shrink-0"
        options={[
          ["waiting", <StatusIcon key="w" status="waiting" />],
          ["working", <StatusIcon key="k" status="working" />],
          ["done", <StatusIcon key="d" status="done" />],
        ]}
      />
      <span className="shrink-0 text-title">{name}</span>
      <span className="min-w-0 truncate text-muted max-sm:hidden">{line}</span>
      <span className="ml-auto shrink-0 text-[12.5px] text-faint">{time}</span>
    </div>
  );
}

function TitleBar() {
  return (
    <div className="flex h-11 items-center gap-2 px-4 text-[14px]">
      <span className="grid size-[22px] place-items-center rounded-[6px] bg-pop text-[11px] font-semibold text-title">M</span>
      <span className="font-semibold text-title">MyGame</span>
      <Icon name="chevron" className="size-3.5 text-muted" />
      <Icon name="search" className="ml-3 size-[15px] text-muted max-sm:hidden" />
      <Icon name="compose" className="ml-1.5 size-[15px] text-muted max-sm:hidden" />
      <span className="ml-auto flex items-center gap-5 text-faint" aria-hidden>
        <span className="h-px w-2.5 bg-current" />
        <span className="size-2.5 border border-current" />
        <span className="relative size-2.5 before:absolute before:left-1/2 before:top-[-1px] before:h-3 before:w-px before:rotate-45 before:bg-current after:absolute after:left-1/2 after:top-[-1px] after:h-3 after:w-px after:-rotate-45 after:bg-current" />
      </span>
    </div>
  );
}

function Sidebar({ agent, inbox }: { agent: Status; inbox: number }) {
  const item = (icon: IconName, label: string, extra?: ReactNode, on = false) => (
    <div className={`flex h-8 items-center gap-2.5 rounded-[7px] px-2.5 ${on ? "bg-[#1c1c1c] text-title" : "text-nav"}`}>
      <Icon name={icon} className="size-[15px]" />
      {label}
      {extra}
    </div>
  );
  return (
    <div className="hidden w-[212px] shrink-0 px-2.5 pb-8 pt-1 text-[13.5px] sm:block">
      {item("home", "Overview", null, true)}
      {item("inbox", "Inbox", <Swap show={inbox} vertical className="ml-auto text-[12.5px] text-orange" options={[[1, "1"], [2, "2"]]} />)}
      {item("activity", "Activity")}
      <div className="mt-5 flex h-7 items-center gap-1 px-2.5 text-[12.5px] text-faint">
        Game <Icon name="chevron" className="size-3" />
      </div>
      {item("game", "Game")}
      {item("box", "Places")}
      {item("shield", "Rules")}
      {item("book", "Skills")}
      <div className="mt-5 flex h-7 items-center gap-1 px-2.5 text-[12.5px] text-faint">
        Agents <Icon name="chevron" className="size-3" />
      </div>
      <SideAgent status={agent} name="Shop purchase fix" time="1m" />
      <SideAgent status="working" name="Lobby UI pass" time="6m" />
      <SideAgent status="done" name="Data migration" time="1h" />
    </div>
  );
}

function SideAgent({ status, name, time }: { status: Status; name: string; time: string }) {
  return (
    <div className="flex h-8 items-center gap-2.5 px-2.5 text-nav">
      <Swap
        show={status}
        options={[
          ["waiting", <StatusIcon key="w" status="waiting" className="size-[14px]" />],
          ["working", <StatusIcon key="k" status="working" className="size-[14px]" />],
          ["done", <StatusIcon key="d" status="done" className="size-[14px]" />],
        ]}
      />
      <span className="truncate text-text">{name}</span>
      <span className="ml-auto text-[12px] text-faint">{time}</span>
    </div>
  );
}

function Aside() {
  return (
    <div className="hidden w-[248px] shrink-0 text-[13.5px] lg:block">
      <div className="text-[12.5px] text-faint">Experiences</div>
      <div className="mt-2.5 space-y-2">
        {[
          ["Live", "123456"],
          ["Test", "654321"],
        ].map(([name, id]) => (
          <div key={name} className="flex items-center gap-3">
            <span className="w-9 text-text">{name}</span>
            <span className="font-mono text-[12px] text-faint">{id}</span>
            <span className="ml-auto flex items-center gap-1.5 text-[12.5px] text-muted">
              <Icon name="key" className="size-3" /> Main key
            </span>
          </div>
        ))}
      </div>
      <div className="mt-7 text-[12.5px] text-faint">Places</div>
      <div className="mt-2.5 space-y-2">
        {(
          [
            ["Lobby", "green", "Synced"],
            ["Arena", "green", "Synced"],
            ["Tutorial", "off", "Off"],
          ] as const
        ).map(([name, tone, state]) => (
          <div key={name} className="flex items-center gap-3">
            <Dot tone={tone} />
            <span className="text-text">{name}</span>
            <span className="ml-auto text-[12.5px] text-faint">{state}</span>
          </div>
        ))}
      </div>
      <div className="mt-7 text-[12.5px] text-faint">Keys</div>
      <div className="mt-2.5 space-y-2">
        <div className="flex items-center gap-2.5">
          <Icon name="key" className="size-3.5 text-muted" />
          <span className="text-text">Main key</span>
          <span className="ml-auto text-[12.5px] text-orange">12 d left</span>
        </div>
        <div className="flex items-center gap-2.5">
          <Icon name="key" className="size-3.5 text-muted" />
          <span className="text-text">Test automation</span>
          <span className="ml-auto text-[12.5px] text-faint">74 d left</span>
        </div>
      </div>
    </div>
  );
}
