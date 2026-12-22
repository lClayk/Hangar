import { useState } from "react";
import { Icon } from "../components/ui";

// The game's rules on live, and what happens to the last request under them.
type Rule = "Allow" | "Ask" | "Deny";
const options: Rule[] = ["Allow", "Ask", "Deny"];
const rows: { name: string; live: Rule; wants: string; done: string }[] = [
  { name: "Read DataStores", live: "Allow", wants: "read PlayerData", done: "Read PlayerData" },
  { name: "Write DataStores", live: "Ask", wants: "write PlayerData", done: "Wrote PlayerData" },
  { name: "Publish places", live: "Ask", wants: "publish Lobby", done: "Published Lobby" },
  { name: "Edit products", live: "Ask", wants: "set Starter Pack to 149 Robux", done: "Set Starter Pack to 149 Robux" },
  { name: "Ban players", live: "Deny", wants: "ban a player", done: "Banned a player" },
];

export function RulesStage() {
  const [rules, setRules] = useState(rows.map((r) => r.live));
  const [test, setTest] = useState<Rule[]>(rows.map(() => "Allow"));
  const [at, setAt] = useState(2);
  const [answer, setAnswer] = useState<"allow" | "deny" | null>(null);
  const [n, setN] = useState(0);
  const pick = (i: number, rule: Rule) => {
    setRules(rules.map((r, j) => (j === i ? rule : r)));
    setAt(i);
    setAnswer(null);
    setN(n + 1);
  };
  const row = rows[at], rule = rules[at];
  const outcome = rule === "Allow" || answer === "allow" ? "done" : rule === "Deny" || answer === "deny" ? "denied" : "waiting";
  return (
    <div className="rules">
      <div className="rules-table">
        <div className="rules-top"><span>Action</span><span>Live</span><span>Test</span></div>
        {rows.map((r, i) => (
          <div key={r.name} data-on={i === at || undefined}>
            <span>{r.name}</span>
            <span className="rules-seg" role="group" aria-label={r.name + " on live"}>
              {options.map((o) => <button type="button" key={o} aria-pressed={rules[i] === o} onClick={() => pick(i, o)}>{o}</button>)}
            </span>
            <span className="rules-seg" role="group" aria-label={r.name + " on test"}>
              {options.map((o) => <button type="button" key={o} aria-pressed={test[i] === o} onClick={() => setTest(test.map((x, j) => (j === i ? o : x)))}>{o}</button>)}
            </span>
          </div>
        ))}
      </div>
      <div className="rules-result" key={n} data-outcome={outcome}>
        <Icon name={outcome === "done" ? "check" : outcome === "denied" ? "close" : "shield"} className="size-5" />
        <p role="status">
          {outcome === "done" ? <><b>{row.done}</b> on live</> : outcome === "denied" ? <>Refused to <b>{row.wants}</b> on live</> : <>Codex wants to <b>{row.wants}</b> on live</>}
        </p>
        <div>
          {outcome === "waiting" ? (
            <>
              <button type="button" className="app-yes" onClick={() => setAnswer("allow")}>Allow</button>
              <button type="button" className="app-no" onClick={() => setAnswer("deny")}>Deny</button>
            </>
          ) : (
            <span>{answer ? (answer === "allow" ? "You allowed it" : "You denied it") : rule === "Allow" ? "Your rule allows it" : "Your rule denies it"}</span>
          )}
        </div>
      </div>
    </div>
  );
}
