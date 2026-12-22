import { memo, useState, type ReactNode } from "react";
import { Icon } from "../components/ui";
import { Editor } from "./Editor";
import { Film, picture, shots, Still, type Piece } from "./Shot";
import { Terminal, type Line } from "./Terminal";

const guide = import.meta.env.BASE_URL + "docs/#";

function Board({ id, title, second, text, link, children }: { id: string; title: string; second: string; text: string; link: [string, string]; children: ReactNode }) {
  return (
    <div className={"board board-" + id}>
      <div className="board-head">
        <h2>{title}<br /><span>{second}</span></h2>
        <p>{text} <a href={guide + link[1]}>{link[0]}</a></p>
      </div>
      {children}
    </div>
  );
}

// What each demo place looks like in Studio, and its last Output. The app window further down shows the same ones.
type Out = [string, ("good" | "bad" | "note")?];
export const places: Record<"Lobby" | "Shop" | "Arena", { shot: string; label: string; output: Out[] }> = {
  Lobby: { shot: "lobby", label: "Roblox Studio with a lobby at night, two lamps by its entrance selected", output: [["Lighting loaded", "note"], ["Hangar: rendered Lobby at 21:30", "good"]] },
  Shop: { shot: "shop-crate", label: "Roblox Studio with a market stall, the crate on its counter selected", output: [["Shop loaded 12 products"], ["Purchase granted: StarterPack", "good"]] },
  Arena: { shot: "arena", label: "Roblox Studio with a desert arena, players standing on three selected spawn pads", output: [["Player4 joined"], ["4 players spawned apart", "good"]] },
};

// 1. Three lanes, three Studios. Click one to bring it to the front.
const lanes = [["Lobby", "Claude Code"], ["Shop", "Codex"], ["Arena", "Claude Code"]] as const;
export const LanesBoard = memo(function LanesBoard() {
  const [front, setFront] = useState(1);
  return (
    <Board id="lanes" title="A separate Studio" second="for each agent" text="To run several agents at once, give each its own git worktree. Hangar opens a Studio for each one, synced from that folder." link={["How lanes work", "lanes"]}>
      <div className="fan">
        {lanes.map(([name, agent], i) => (
          <button type="button" key={name} aria-pressed={front === i} aria-label={`Show ${agent}’s ${name} Studio`} data-at={(i - front + 3) % 3} onClick={() => setFront(i)}>
            <span>{agent}</span>
            <Still name={places[name].shot} label={places[name].label} />
          </button>
        ))}
      </div>
    </Board>
  );
});

const between = (p: number, a: number, b: number) => Math.min(1, Math.max(0, (p - a) / (b - a)));
const ease = (t: number) => t * t * (3 - 2 * t);

// 2. A price typed in a file reaches Studio, then a crate dragged in Studio reaches its file. p runs 0 to 1.
const Num = ({ children }: { children: ReactNode }) => <i>{children}</i>;
export const SyncBoard = memo(function SyncBoard({ p }: { p: number }) {
  const typed = ["99", "9", "", "1", "14", "149"][Math.min(5, Math.floor(between(p, 0.06, 0.32) * 6))];
  const typing = p > 0.05 && p < 0.55, saved = p > 0.4, price = p > 0.47 ? "149" : "99";
  const { shop } = shots, last = shop.move.length - 1;
  const slide = ease(between(p, 0.58, 0.78)) * last, at = Math.round(slide);
  const x = (-0.6 + (3.6 * at) / last).toFixed(1).replace("-0.0", "0.0");
  const selected = p > 0.56, written = p > 0.85;
  const wire = p > 0.38 && p < 0.52 ? 1 : p > 0.77 && p < 0.88 ? -1 : 0;
  const product = (key: string, value: ReactNode) => <>{"  "}<s>{key}</s> = <b>{"{"}</b> <s>price</s> = <Num>{value}</Num> <b>{"}"}</b>,</>;
  return (
    <Board id="sync" title="Two-way sync" second="with Studio" text="Save a script and it updates in Studio. Move a part in Studio and its file gets the new position. You can also use Rojo or Argon." link={["How sync works", "places-and-sync"]}>
      <div className="sync">
        <Editor docs={[
          {
            name: "Products.luau", folder: "places › Shop › shared", kind: "luau", state: saved ? "saved" : typed !== "99" ? "edited" : undefined, at: typing ? 1 : undefined,
            lines: [<><em>return</em> <b>{"{"}</b></>, <>{product("StarterPack", <>{typed}{typing && !saved && <u />}</>)}</>, product("VipPass", 399), product("DoubleCoins", 249), product("ExtraPet", 799), <b>{"}"}</b>],
          },
          {
            name: "Crate.model.json", folder: "places › Shop", kind: "json", state: written ? "studio" : undefined, at: written ? 4 : undefined, tone: "in",
            lines: [<b>{"{"}</b>, <>{"  "}<s>"className"</s>: <q>"Part"</q>,</>, <>{"  "}<s>"properties"</s>: <b>{"{"}</b></>, <>{"    "}<s>"Size"</s>: [<Num>2.2</Num>, <Num>1.9</Num>, <Num>1.9</Num>],</>, <>{"    "}<s>"Position"</s>: [<Num>{written ? x : "-0.6"}</Num>, <Num>5</Num>, <Num>2.5</Num>],</>, <>{"    "}<s>"Anchored"</s>: <var>true</var></>, <b>{"} }"}</b>],
          },
        ]} />
        <div className="sync-wire" data-go={wire || undefined} aria-hidden><i /></div>
        <Film base="shop" sheet="shop-sheet" pieces={selected ? shop.move[at] : p > 0.47 ? shop.price : shop.start} label={`Roblox Studio with a market stall. The crate on its counter costs ${price} Robux.`}>
          {selected && p < 0.84 && <path d="M0 0v19l4.4-4 3 7 3.4-1.4-3-7h6z" transform={`translate(${488 + 85 * (at / last)} ${468 + 9 * (at / last)})`} fill="#fff" stroke="#000" strokeWidth="1.2" />}
        </Film>
      </div>
    </Board>
  );
});

// 3. An agent plays the obby, falls, fixes the jump and plays it again.
const pick = <T,>(list: T[], t: number) => list[Math.min(list.length - 1, Math.floor(t * list.length))];
function obby(p: number): [string, Piece[]] {
  const o = shots.obby;
  if (p < 0.03) return ["obby", o.far];
  if (p < 0.31) return ["obby-play", pick(o.fail, between(p, 0.03, 0.31))];
  if (p < 0.34) return ["obby-play", o.playFar];
  if (p < 0.37) return ["obby", o.far];
  if (p < 0.49) return ["obby", pick(o.move, between(p, 0.37, 0.47))];
  if (p < 0.53) return ["obby", o.near];
  return ["obby-play", pick(o.win, between(p, 0.53, 0.92))];
}
const FRAMES = [0.11, 0.23, 0.285, 0.64, 0.76, 0.92];
const steps: [number, Line][] = [
  [0.02, { call: "playtest", args: 'action: "start"' }],
  [0.06, { call: "input", args: 'hold: "W", jump: true' }],
  [0.27, { out: "[client] Fell at Jump3", tone: "bad" }],
  [0.38, { call: "instance", args: 'set Jump3 Position [34.4, 1.4, 0]' }],
  [0.46, { out: "Wrote places/Obby/Jump3.model.json" }],
  [0.52, { call: "playtest", args: 'action: "start"' }],
  [0.91, { out: "[client] Reached the finish", tone: "good" }],
  [0.95, { say: "Jump3 was 2 studs too far away. I moved it closer, and the player reached the finish." }],
];
export const PlayBoard = memo(function PlayBoard({ p }: { p: number }) {
  const [base, pieces] = obby(p);
  return (
    <Board id="play" title="Agents can playtest" second="your game" text="They start a playtest, walk the character, press keys and take screenshots. Here one finds a jump that is too far and fixes it." link={["All Studio tools", "studio-tools"]}>
      <div className="play">
        <Terminal folder="places/Obby" you="Can a new player finish the obby?" lines={steps.filter(([from]) => p >= from).map(([, l]) => l)} busy={p < 0.95} />
        <Film base={base} others={["obby", "obby-play"].filter((n) => n !== base)} sheet="obby-sheet" pieces={pieces} label="Roblox Studio with a player jumping between stone pillars over a canyon" w={1250} h={644} />
        <div className="film" aria-label="Storyboard of the playtest">
          {FRAMES.map((f, i) => <div key={i} data-on={p >= f || undefined} data-bad={i === 2 || undefined}><img src={picture("film-" + i)} alt="" loading="lazy" /></div>)}
        </div>
      </div>
    </Board>
  );
});

// 4. The door to live. It opens only when the visitor allows it, and stays that way for the rest of the page.
export type Answer = "allow" | "deny" | null;
export const GateBoard = memo(function GateBoard({ answer, setAnswer }: { answer: Answer; setAnswer: (a: Answer) => void }) {
  return (
    <Board id="gate" title="Approve changes" second="to your live game" text="Each Open Cloud action is set to Allow, Ask or Deny. With Ask, the request waits in your inbox until you answer it." link={["Keys and rules", "keys-and-rules"]}>
      <div className="ask" data-answer={answer ?? undefined}>
        <div className="app-title"><span className="app-mark">M</span><strong>MyGame</strong><Icon name="chevron" className="size-3.5 text-muted" /><svg className="win-buttons" viewBox="0 0 74 10" fill="none" stroke="currentColor" aria-hidden><path d="M1 5h9M33 1h8v8h-8zM64.5.5l9 9M73.5.5l-9 9" /></svg></div>
        <div className="ask-in">
          <h3>Inbox <b>{answer ? 0 : 1}</b></h3>
          <div className="app-card">
            <div className="ask-top"><Icon name={answer === "allow" ? "check" : answer === "deny" ? "close" : "shield"} /> <p role="status">{answer === "allow" ? <><b>Published Shop</b> to live</> : answer === "deny" ? <>You denied this request</> : <>Codex wants to <b>publish Shop</b> on <b>live</b></>}</p><time>with Main key</time></div>
            <dl>
              <div><dt>Replaces</dt><dd>The live place, with what its files hold</dd></div>
              <div><dt>Changed</dt><dd>2 files <em>+22</em> <s>-10</s></dd></div>
              <div><dt>Tested</dt><dd>Purchase with 2 players</dd></div>
            </dl>
            <div className="ask-buttons">
              {answer ? <button type="button" onClick={() => setAnswer(null)}>Ask again</button> : (
                <>
                  <button type="button" className="app-yes" onClick={() => setAnswer("allow")}>Allow</button>
                  <button type="button" onClick={() => setAnswer("allow")}>Allow for session</button>
                  <button type="button" className="app-no" onClick={() => setAnswer("deny")}>Deny</button>
                </>
              )}
              <span>Set to Ask</span>
            </div>
          </div>
        </div>
      </div>
    </Board>
  );
});
