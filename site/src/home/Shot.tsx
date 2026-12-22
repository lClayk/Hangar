import { useEffect, useRef, type ReactNode } from "react";
import data from "./shots/shots.json";

// Photographs of real Roblox Studio windows. site/scenes builds the demo places in Studio, takes the pictures and packs them.
const files = import.meta.glob("./shots/*.webp", { eager: true, query: "?url&no-inline", import: "default" }) as Record<string, string>;
export const picture = (name: string) => files[`./shots/${name}.webp`];
export type Piece = number[]; // where it is in the sheet, its size, and where it goes: x, y, w, h, x, y
type Obby = Record<"far" | "near" | "playFar" | "playNear", Piece[]> & Record<"move" | "fail" | "win", Piece[][]>;
export const shots = data as unknown as {
  shop: { start: Piece[]; price: Piece[]; move: Piece[][] };
  door: { states: Record<string, Record<"door" | "none" | "open" | "lamp", Piece[]>> };
  obby: Obby;
};

export const Still = ({ name, label }: { name: string; label: string }) => (
  <div className="rs"><img src={picture(name)} alt={label} width="1050" height="768" loading="lazy" decoding="async" /></div>
);

// Draws one frame of a sequence: a whole window with the pieces that differ on top. The pictures load once the page is scrolled.
export function Film({ base, others = [], sheet, pieces, label, w = 1050, h = 768, children }: { base: string; others?: string[]; sheet: string; pieces: Piece[]; label: string; w?: number; h?: number; children?: ReactNode }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const loaded = useRef<Record<string, HTMLImageElement>>({});
  const now = useRef({ base, pieces });
  now.current = { base, pieces };
  const names = [base, ...others, sheet].sort().join();
  const draw = () => {
    const c = canvas.current?.getContext("2d"), whole = loaded.current[now.current.base], parts = loaded.current[sheet];
    if (!c || !whole) return;
    c.drawImage(whole, 0, 0);
    if (parts) for (const [sx, sy, pw, ph, x, y] of now.current.pieces) c.drawImage(parts, sx, sy, pw, ph, x, y, pw, ph);
  };
  useEffect(() => {
    let gone = false;
    const get = async (name: string) => {
      const im = new Image();
      im.src = picture(name);
      await im.decode().catch(() => {});
      if (!gone && im.naturalWidth) { loaded.current[name] = im; draw(); }
    };
    const start = () => { removeEventListener("scroll", start); names.split(",").forEach((n) => void get(n)); };
    if (scrollY > 0) start();
    else addEventListener("scroll", start, { passive: true });
    return () => { gone = true; removeEventListener("scroll", start); };
  }, [names]);
  useEffect(draw, [base, pieces]);
  return <div className="rs" style={{ aspectRatio: `${w} / ${h}` }}><canvas ref={canvas} width={w} height={h} role="img" aria-label={label} />{children && <svg viewBox={`0 0 ${w} ${h}`} aria-hidden>{children}</svg>}</div>;
}
