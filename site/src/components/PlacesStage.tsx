import { useStory } from "../motion";
import { Dot, Icon, Swap } from "./ui";

// The Places page: Lobby starts syncing. Its dot and line say what sync is doing, from off to watching the files
// to a Studio synced. Made-up names and place IDs.
//
// Steps: 0 Lobby is off, 1 Start sync is pressed, 2 watching the files, 3 its Studio connects and syncs.
// Reduced motion shows step 3.
const beats = [1100, 220, 1300] as const;
const POSTER = 3;

type Row = { name: string; id: string; protectedPlace: boolean };

const rows: Row[] = [
  { name: "Lobby", id: "123456", protectedPlace: true },
  { name: "Arena", id: "234567", protectedPlace: true },
  { name: "Tutorial", id: "345678", protectedPlace: false },
];

type State = "off" | "watching" | "synced";

export function PlacesStage() {
  const { ref, step } = useStory<HTMLDivElement>(beats, POSTER);
  const lobby: State = step >= 3 ? "synced" : step >= 2 ? "watching" : "off";
  const states: Record<string, State> = { Lobby: lobby, Arena: "synced", Tutorial: "off" };

  return (
    <div
      ref={ref}
      role="img"
      aria-label="Hangar's Places page with Lobby, Arena and Tutorial. Lobby starts syncing: off, then watching its files, then synced with one Studio."
      className="overflow-hidden rounded-[14px] border border-white/[0.09] bg-panel @container">
      <div className="flex h-12 items-center gap-2.5 border-b border-divider px-5 text-[14px]">
        <Icon name="box" className="size-[15px] text-muted" />
        <span className="font-medium text-title">Places</span>
        <span className="ml-auto flex gap-2 text-[13px] @max-lg:hidden">
          <span className="flex items-center gap-1.5 rounded-[6px] border border-border-2 px-2.5 py-1 text-text">
            <Icon name="down" className="size-3.5" /> Import place
          </span>
          <span className="flex items-center gap-1.5 rounded-[6px] border border-border-2 px-2.5 py-1 text-text">
            <Icon name="plus" className="size-3.5" /> Add place
          </span>
        </span>
      </div>
      <div className="space-y-2 px-3 py-4 @lg:px-6 @lg:py-6 @4xl:px-16">
        {rows.map((row) => (
          <PlaceRow key={row.name} row={row} state={states[row.name]} pressed={row.name === "Lobby" && step === 1} />
        ))}
      </div>
    </div>
  );
}

function PlaceRow({ row, state, pressed }: { row: Row; state: State; pressed: boolean }) {
  const tone = state === "synced" ? "green" : state === "watching" ? "yellow" : "off";
  return (
    <div className="flex items-center gap-2 @lg:gap-3.5 rounded-[10px] border border-border bg-card px-2 @lg:px-4 py-3">
      <Dot tone={tone} />
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2 text-[14px]">
          <span className="font-medium text-title">{row.name}</span>
          <span className="@max-sm:hidden rounded-[5px] bg-pop px-1.5 py-px text-[12px] text-muted">Hangar</span>
          {row.protectedPlace && (
            <span className="flex items-center gap-1 rounded-[5px] bg-pop px-1.5 py-px text-[12px] text-muted @max-lg:hidden">
              <Icon name="lock" className="size-3" /> Protected
            </span>
          )}
        </div>
        <div className="mt-1 flex items-center gap-2.5 text-[13px] text-muted">
          <Swap
            show={state}
            options={[
              ["off", "Off"],
              ["watching", "Watching files"],
              ["synced", "Synced with 1 Studio"],
            ]}
          />
          <span className="shrink-0 font-mono text-[12px] text-faint @max-xl:hidden">
            <span className="text-text">live</span> {row.id}
          </span>
        </div>
      </div>
      <span
        className="mv-quick flex shrink-0 items-center gap-1.5 rounded-[6px] border border-border-2 bg-pop px-2.5 py-1 text-[13px] text-text"
        style={{ transform: pressed ? "scale(0.94)" : "none" }}
      >
        <Swap
          show={state === "off" ? "start" : "stop"}
          options={[
            ["start", <span key="s" className="flex items-center gap-1.5"><Icon name="play" className="size-3" /> Start sync</span>],
            ["stop", <span key="t" className="flex items-center gap-1.5"><span className="size-2 rounded-[1px] bg-current" /> Stop sync</span>],
          ]}
        />
      </span>
      <Icon name="more" className="size-4 shrink-0 text-faint @max-lg:hidden" />
    </div>
  );
}
