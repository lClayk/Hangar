import type { ReactNode } from "react";

// Small pieces the staged product pictures share. They draw Hangar's own UI with made-up data only.

const paths = {
  home: "M3 10.5 12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6h-6v6H4a1 1 0 0 1-1-1z",
  inbox: "M3 13h5l1.5 3h5L16 13h5M5 5h14l2 8v6a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-6z",
  activity: "M3 12h4l3 8 4-16 3 8h4",
  game: "M6 9v4M4 11h4M15 10h.01M18 12h.01M7 5h10a5 5 0 0 1 5 5v3a4 4 0 0 1-7 2.6L14 14h-4l-1 1.6A4 4 0 0 1 2 13v-3a5 5 0 0 1 5-5z",
  box: "M21 8 12 3 3 8v8l9 5 9-5zM3 8l9 5 9-5M12 13v8",
  shield: "M12 3 4 6v6c0 5 3.5 8 8 9 4.5-1 8-4 8-9V6z",
  book: "M4 4.5A1.5 1.5 0 0 1 5.5 3H20v15H5.5A1.5 1.5 0 0 0 4 19.5zM4 19.5A1.5 1.5 0 0 0 5.5 21H20",
  search: "M11 18a7 7 0 1 0 0-14 7 7 0 0 0 0 14zM21 21l-5-5",
  compose: "M12 4H5a1 1 0 0 0-1 1v14a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-7M18.5 2.5a2.1 2.1 0 0 1 3 3L12 15l-4 1 1-4z",
  key: "M15.5 7.5 19 4M17 6l2 2M10.5 13.5a4.5 4.5 0 1 1-6.4 6.4 4.5 4.5 0 0 1 6.4-6.4zm0 0L14 10",
  check: "M5 12.5 10 17 19 7",
  file: "M14 3H6a1 1 0 0 0-1 1v16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1V8zM14 3v5h5",
  chevron: "m6 9 6 6 6-6",
  chevronRight: "m9 6 6 6-6 6",
  play: "M7 4v16l13-8z",
  database: "M12 8c4.4 0 8-1.3 8-3s-3.6-3-8-3-8 1.3-8 3 3.6 3 8 3zM4 5v14c0 1.7 3.6 3 8 3s8-1.3 8-3V5M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3",
  lock: "M6 11h12v10H6zM8.5 11V7.5a3.5 3.5 0 0 1 7 0V11",
  more: "M5 12h.01M12 12h.01M19 12h.01",
  down: "M12 4v15M6 13l6 6 6-6",
  plus: "M12 5v14M5 12h14",
  terminal: "M4 4h16v16H4zM8 9l3 3-3 3M13 15h3",
  cube: "M21 8 12 3 3 8v8l9 5 9-5zM3 8l9 5 9-5M12 13v8",
} as const;

export type IconName = keyof typeof paths;

export function Icon({ name, className = "size-4" }: { name: IconName; className?: string }) {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={1.8} strokeLinecap="round" strokeLinejoin="round" className={className} aria-hidden>
      <path d={paths[name]} />
    </svg>
  );
}

// An agent's status, drawn the way the app draws it: waiting on you, working, or finished.
export type Status = "waiting" | "working" | "done";

export function StatusIcon({ status, className = "size-[15px]" }: { status: Status; className?: string }) {
  if (status === "waiting")
    return (
      <svg viewBox="0 0 16 16" className={className} aria-hidden>
        <circle cx="8" cy="8" r="7" fill="var(--color-orange)" />
        <path d="M8 4.2v4.6" stroke="#000" strokeWidth="1.9" strokeLinecap="round" />
        <circle cx="8" cy="11.4" r="1.05" fill="#000" />
      </svg>
    );
  if (status === "working")
    return (
      <svg viewBox="0 0 16 16" className={className} aria-hidden>
        <circle cx="8" cy="8" r="6.2" fill="none" stroke="var(--color-yellow)" strokeWidth="1.6" />
        <path d="M8 3.6a4.4 4.4 0 0 1 0 8.8z" fill="var(--color-yellow)" />
      </svg>
    );
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden>
      <circle cx="8" cy="8" r="7" fill="var(--color-violet)" />
      <path d="m5 8.2 2 2 4-4.2" stroke="#000" strokeWidth="1.7" fill="none" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

// Shows one of several options in the same spot. All are laid out in one grid cell, so the slot keeps the width of
// the widest and nothing around it moves; the shown one fades in while the others slide out of the way.
export function Swap<K extends string | number>({
  show,
  options,
  className = "",
  vertical = false,
}: {
  show: K;
  options: readonly (readonly [K, ReactNode])[];
  className?: string;
  vertical?: boolean;
}) {
  const index = options.findIndex(([key]) => key === show);
  return (
    <span className={`inline-grid ${className}`}>
      {options.map(([key, node], i) => {
        const offset = i === index ? "none" : vertical ? `translateY(${i < index ? -70 : 70}%)` : `translateY(${i < index ? -5 : 5}px)`;
        return (
          <span
            key={key}
            aria-hidden={i !== index}
            className="mv col-start-1 row-start-1"
            style={{ opacity: i === index ? 1 : 0, transform: offset }}
          >
            {node}
          </span>
        );
      })}
    </span>
  );
}

// A status dot in the app's colors, crossfading when the color changes.
export function Dot({ tone }: { tone: "off" | "yellow" | "green" }) {
  const tones = { off: "bg-[#5a5a5a]", yellow: "bg-yellow", green: "bg-green" } as const;
  return (
    <span className="relative inline-block size-[7px] shrink-0">
      {(Object.keys(tones) as (keyof typeof tones)[]).map((t) => (
        <span key={t} className={`mv absolute inset-0 rounded-full ${tones[t]}`} style={{ opacity: t === tone ? 1 : 0 }} />
      ))}
    </span>
  );
}

// The pointer the stories use to show where a person acts. Placed with a transform in its stage's pixels.
export function Cursor({ x, y, shown, pressed }: { x: number; y: number; shown: boolean; pressed: boolean }) {
  return (
    <span
      aria-hidden
      className="mv-cursor pointer-events-none absolute left-0 top-0 z-20"
      style={{ opacity: shown ? 1 : 0, transform: `translate(${x}px, ${y}px)` }}
    >
      <svg
        viewBox="0 0 20 22"
        className="mv-quick block h-[22px] w-[20px] drop-shadow-[0_2px_6px_rgba(0,0,0,0.6)]"
        style={{ transform: pressed ? "scale(0.88)" : "none", transformOrigin: "3px 2px" }}
      >
        <path d="M3 2v15.5l4.2-3.9 2.7 6.1 2.6-1.1-2.7-6h5.8z" fill="#fff" stroke="#000" strokeWidth="1.2" strokeLinejoin="round" />
      </svg>
    </span>
  );
}
