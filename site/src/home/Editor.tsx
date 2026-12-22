import { Fragment, type ReactNode } from "react";

// A code editor with two files open, one above the other.
export type Doc = { name: string; folder: string; kind: "luau" | "json"; state?: "edited" | "saved" | "studio"; lines: ReactNode[]; at?: number; tone?: "edit" | "in" };
const Kind = ({ kind }: { kind: Doc["kind"] }) => kind === "luau"
  ? <svg viewBox="0 0 16 16" aria-hidden><path d="M4.2 1.7 14.3 4.2 11.8 14.3 1.7 11.8z" fill="#00a2ff" /><path d="m8.7 4.8 2.7.7-.7 2.7-2.7-.7z" fill="#1f1f1f" /></svg>
  : <svg viewBox="0 0 16 16" fill="none" stroke="#e8c04a" strokeWidth="1.500" strokeLinecap="round" aria-hidden><path d="M6 2.5c-3 0-1 4.5-3.5 5.5C5 9 3 13.5 6 13.5M10 2.5c3 0 1 4.5 3.5 5.5C11 9 13 13.5 10 13.500" /></svg>;

export function Editor({ docs }: { docs: Doc[] }) {
  const on = docs.find((d) => d.at !== undefined) ?? docs[0];
  return (
    <div className="code">
      <div className="code-title"><i>File</i><i>Edit</i><i>Selection</i><i>View</i><i>Go</i><span>MyGame</span><svg className="win-buttons" viewBox="0 0 74 10" fill="none" stroke="currentColor" aria-hidden><path d="M1 5h9M33 1h8v8h-8zM64.5.5l9 9M73.5.5l-9 9" /></svg></div>
      <div className="code-side" aria-hidden>
        {["M7 3h9l4 4v11h-13zM4 7v14h12", "M10.5 17a6.5 6.5 0 1 0 0-13 6.5 6.5 0 0 0 0 13zM20 20l-5-5", "M7 4.5a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM7 15.5a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM17 7a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM7 8.5v7M17 11c0 3-10 1.5-10 4.500", "M4 4h7v7H4zM4 13.5h7v7H4zM13.5 13.5h7v7h-7zM15 4.5l5-1 1 5-5 1z"].map((d, i) => <svg key={i} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.500" strokeLinejoin="round" data-on={!i || undefined}><path d={d} /></svg>)}
      </div>
      <div className="code-docs">
        {docs.map((d) => (
          <Fragment key={d.name}>
            <div className="code-tab"><span><Kind kind={d.kind} /> {d.name} {d.state === "edited" ? <i aria-label="Unsaved" /> : <svg viewBox="0 0 8 8" stroke="currentColor" aria-hidden><path d="m1 1 6 6M7 1 1 7" /></svg>}</span><em>{d.state === "studio" ? "Saved from Studio" : d.state === "saved" ? "Saved" : ""}</em></div>
            <div className="code-path">{d.folder} <s>›</s> {d.name}</div>
            <pre>{d.lines.map((l, i) => <div key={i} data-n={i + 1} data-at={d.at === i ? d.tone ?? "edit" : undefined}>{l}</div>)}</pre>
          </Fragment>
        ))}
      </div>
      <div className="code-foot"><span>main*</span><span>0 errors</span><span>Ln {(on.at ?? 0) + 1}</span><span>UTF-8</span><span>{on.kind === "luau" ? "Luau" : "JSON"}</span></div>
    </div>
  );
}
