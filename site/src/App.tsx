import type { ReactNode } from "react";
import { Logo } from "./components/Logo";
import { links } from "./config";

const nav = [
  { href: "#sync", label: "Sync" },
  { href: "#agents", label: "Agents" },
  { href: "#mcp", label: "MCP" },
  { href: "#open-source", label: "Open source" },
];

export function App() {
  return (
    <>
      <a
        href="#main"
        className="sr-only focus:not-sr-only focus:fixed focus:left-4 focus:top-3 focus:z-50 focus:bg-white focus:px-3 focus:py-2 focus:text-black"
      >
        Skip to content
      </a>
      <Header />
      <main id="main">
        <Hero />
        <Places />
        <Sync />
        <Agents />
        <Mcp />
        <OpenSource />
        <Download />
      </main>
      <Footer />
    </>
  );
}

function Container({ children, className = "" }: { children: ReactNode; className?: string }) {
  return <div className={`mx-auto w-full max-w-[1160px] px-4 sm:px-6 lg:px-8 ${className}`}>{children}</div>;
}

function Header() {
  return (
    <header className="sticky top-0 z-40 border-b border-divider bg-black/80 backdrop-blur-md">
      <Container className="flex h-14 items-center gap-8">
        <a href="#top" aria-label="Hangar home" className="rounded-sm">
          <Logo />
        </a>
        <nav aria-label="Sections" className="hidden flex-1 md:block">
          <ul className="flex gap-7 text-[14px] text-muted">
            {nav.map((item) => (
              <li key={item.href}>
                <a href={item.href} className="transition-colors duration-150 hover:text-white">
                  {item.label}
                </a>
              </li>
            ))}
          </ul>
        </nav>
        <a
          href={links.release ?? "#download"}
          className="ml-auto rounded-md bg-white px-3 py-1.5 text-[13.5px] font-medium text-black transition-colors duration-150 hover:bg-[#d9d9d9] md:ml-0"
        >
          Download
        </a>
      </Container>
    </header>
  );
}

function Hero() {
  return (
    <section id="top" aria-labelledby="hero-title" className="pt-20 sm:pt-28">
      <Container className="rise">
        <h1
          id="hero-title"
          className="max-w-[15ch] text-balance text-[2.6rem] font-medium leading-[1.04] tracking-[-0.03em] text-title sm:text-[3.75rem] lg:text-[4.5rem]"
        >
          Run your Roblox game with coding agents.
        </h1>
        <p className="mt-6 max-w-[34rem] text-[17px] leading-[1.6] text-muted sm:text-[18px]">
          Hangar keeps your places, Studio and agents in one window. Files and Studio stay in sync both ways, and every
          agent works inside the rules you set.
        </p>
        <div className="mt-9 flex flex-wrap items-center gap-x-6 gap-y-4">
          <a
            href={links.release ?? "#download"}
            className="rounded-lg bg-white px-5 py-2.5 text-[15px] font-medium text-black transition-colors duration-150 hover:bg-[#d9d9d9]"
          >
            Download for Windows
          </a>
          {links.repo ? (
            <a href={links.repo} className="text-[15px] text-text transition-colors duration-150 hover:text-white">
              View source on GitHub
            </a>
          ) : (
            <span className="text-[14px] text-faint">First release coming soon</span>
          )}
        </div>
      </Container>
      <Container className="rise-late mt-16 sm:mt-20">
        <Shot name="overview" priority fade />
      </Container>
    </section>
  );
}

// The product screenshots in public/shots, captured from a demo profile (made-up names and IDs).
// Each has a tighter crop (`<name>-sm.webp`) that phones get instead, so the UI stays readable.
const shots = {
  overview: {
    w: 1440,
    h: 640,
    sm: { w: 648, h: 405 },
    alt: "Hangar's Overview for a demo game: an agent asks to publish the Lobby place on live with Allow, Allow for session and Deny, beside the game's agents, places, experiences and keys.",
  },
  places: {
    w: 1190,
    h: 320,
    sm: { w: 645, h: 230 },
    alt: "Hangar's Places page: Lobby, Arena and Tutorial, each syncing with Hangar, protected, with their live place IDs.",
  },
  agent: {
    w: 1440,
    h: 660,
    sm: { w: 655, h: 515 },
    alt: "An agent session page: its task, the two files it changed, a DataStore read, a two-player playtest, Studio output, and a publish request waiting for approval.",
  },
  rules: {
    w: 790,
    h: 355,
    sm: { w: 535, h: 325 },
    alt: "The Rules table: Allow, Ask or Deny for reading and writing DataStores, publishing places, executing Luau, uploading assets and editing products, for live and test.",
  },
} as const;

// A product screenshot on a lifted layer, the way the app layers its own surfaces.
function Shot({ name, priority = false, fade = false }: { name: keyof typeof shots; priority?: boolean; fade?: boolean }) {
  const shot = shots[name];
  return (
    <div className={fade ? "sm:[mask-image:linear-gradient(to_bottom,#000_72%,transparent)]" : undefined}>
      <picture className="block rounded-[14px] border border-border bg-panel p-1.5 sm:p-2">
        <source media="(max-width: 639px)" srcSet={`/shots/${name}-sm.webp`} width={shot.sm.w} height={shot.sm.h} />
        <img
          src={`/shots/${name}.webp`}
          alt={shot.alt}
          width={shot.w}
          height={shot.h}
          loading={priority ? "eager" : "lazy"}
          decoding="async"
          fetchPriority={priority ? "high" : "auto"}
          className="block h-auto w-full rounded-[9px] border border-white/[0.06]"
        />
      </picture>
    </div>
  );
}

function SectionHead({ id, title, children }: { id: string; title: string; children: ReactNode }) {
  return (
    <div className="max-w-[40rem]">
      <h2 id={id} className="text-balance text-[2rem] font-medium leading-[1.1] tracking-[-0.03em] text-title sm:text-[2.6rem]">
        {title}
      </h2>
      <p className="mt-5 text-[17px] leading-[1.6] text-muted">{children}</p>
    </div>
  );
}

type Point = { title: string; body: ReactNode };

// Short titled points: a grid of up to three columns, or one column beside a picture (stacked).
function Points({ items, stacked = false }: { items: Point[]; stacked?: boolean }) {
  return (
    <dl className={`grid gap-x-12 gap-y-9 ${stacked ? "sm:grid-cols-2 lg:grid-cols-1" : "sm:grid-cols-2 lg:grid-cols-3"}`}>
      {items.map((p) => (
        <div key={p.title}>
          <dt className="text-[15px] font-medium text-title">{p.title}</dt>
          <dd className="mt-2 text-[15px] leading-[1.6] text-muted">{p.body}</dd>
        </div>
      ))}
    </dl>
  );
}

function Section({ id, children, className = "" }: { id?: string; children: ReactNode; className?: string }) {
  return (
    <section id={id} aria-labelledby={id ? `${id}-title` : undefined} className={`py-20 sm:py-32 ${className}`}>
      <Container>{children}</Container>
    </section>
  );
}

function Code({ children }: { children: ReactNode }) {
  return <code className="whitespace-nowrap font-mono text-[0.92em] text-text">{children}</code>;
}

function Places() {
  return (
    <Section id="places" className="pt-16 sm:pt-20">
      <SectionHead id="places-title" title="One workspace per game.">
        Each game gets a workspace with its places, Studio windows, rules and skills. Open a place in Studio from its
        menu and see at a glance what syncs, what changed and what needs you.
      </SectionHead>
      <div className="mt-14">
        <Shot name="places" />
      </div>
    </Section>
  );
}

const syncPoints: Point[] = [
  {
    title: "Rojo projects, unchanged",
    body: "Your project file works as it is. Switch between Hangar and Rojo whenever you like.",
  },
  {
    title: "Studio edits become files",
    body: "Change something in Studio and it is written to the file that owns it. Each file change reaches Studio as one undo.",
  },
  {
    title: "Nothing silently lost",
    body: "Anything an edit overwrites or deletes is copied to the journal first.",
  },
  {
    title: "You settle differences",
    body: "When Studio and the files disagree, Hangar lists the differences and waits until you pick a side.",
  },
  {
    title: "Live places protected",
    body: "A Studio that opens your live place never receives files. Its edits still come back.",
  },
  {
    title: "Ready for luau-lsp",
    body: (
      <>
        <Code>sourcemap.json</Code> stays current beside your project file.
      </>
    ),
  },
];

function Sync() {
  return (
    <Section id="sync" className="border-t border-divider">
      <div className="grid items-start gap-12 lg:grid-cols-[1fr_minmax(0,30rem)] lg:gap-16">
        <SectionHead id="sync-title" title="Files and Studio, both ways.">
          Hangar Sync watches your files and sends each change to Studio, and writes Studio's edits back to your files.
          No separate server process to run.
        </SectionHead>
        <Terminal />
      </div>
      <div className="mt-20">
        <Points items={syncPoints} />
      </div>
    </Section>
  );
}

// Real hangar-sync commands from the README, for the standalone CLI.
function Terminal() {
  const lines: [string, string][] = [
    ["hangar-sync plugin install", "once, then restart Studio"],
    ["hangar-sync serve MyGame", "sync both ways"],
    ["hangar-sync build MyGame -o MyGame.rbxl", "a place file"],
    ["hangar-sync import NewGame", "a project from Studio"],
  ];
  return (
    <figure className="rounded-xl border border-border bg-panel">
      <figcaption className="border-b border-divider px-4 py-3 text-[13px] text-muted">
        Also a standalone CLI for Windows, macOS and Linux
      </figcaption>
      <pre className="overflow-x-auto px-4 py-4 font-mono text-[13px] leading-[1.9]">
        {lines.map(([cmd, note]) => (
          <div key={cmd}>
            <span className="select-none text-faint">$ </span>
            <span className="text-title">{cmd}</span>
            <span className="block pl-4 text-faint sm:inline sm:pl-3">
              <span className="select-none"># </span>
              {note}
            </span>
          </div>
        ))}
      </pre>
    </figure>
  );
}

const controlPoints: Point[] = [
  {
    title: "Rules per game",
    body: "Allow, Ask or Deny each action, from DataStore writes to publishing, separately for live and test.",
  },
  {
    title: "Approvals in your Inbox",
    body: "An Ask waits for you. Allow it once, or for the rest of that session.",
  },
  {
    title: "Keys stay with you",
    body: "Open Cloud keys live in Windows Credential Manager. Hangar picks one that reaches the game; agents never see it.",
  },
];

const workPoints: Point[] = [
  {
    title: "Every session has a page",
    body: "Its task, the files it changed, its playtests and what waits on you. End it to revoke its tools.",
  },
  {
    title: "A lane for each agent",
    body: "Agents work in their own copy of a place, synced into their own hidden Studio, apart from yours.",
  },
  {
    title: "Skills in your repo",
    body: (
      <>
        Instructions live in <Code>.hangar/skills</Code>, versioned with the game, for every agent or one role.
      </>
    ),
  },
];

function Agents() {
  return (
    <Section id="agents" className="border-t border-divider">
      <SectionHead id="agents-title" title="Agents do the work. You stay in charge.">
        Agents run in the tools you already use, like Codex and Claude Code, and connect to Hangar over MCP. Hangar never
        starts one on its own, and shows everything each one did.
      </SectionHead>
      <div className="mt-16">
        <Shot name="agent" />
      </div>
      <div className="mt-16">
        <Points items={workPoints} />
      </div>
      <div className="mt-24 grid items-center gap-12 lg:grid-cols-[minmax(0,1fr)_minmax(0,22rem)] lg:gap-16">
        <Shot name="rules" />
        <Points items={controlPoints} stacked />
      </div>
    </Section>
  );
}

const tools: [string, string][] = [
  ["tree, search, inspect", "Look around Studio. Each synced instance names the file it comes from."],
  ["instance", "Set, create, clone, move or delete. Many changes in one undo step, all or nothing."],
  ["script", "Read and edit scripts. Edits to a synced script go straight to its file."],
  ["run_luau", "Runs once Studio has the agent's latest file edits."],
  ["playtest", "Play, run code in the server, stop, and return the result with the Output. One call."],
  ["render", "A part, a model or a GUI, returned as an image."],
  ["studio_output", "Only lines since the last read, with repeats and stack traces folded."],
  ["check", "Type checks with your game's own luau-lsp."],
];

function Mcp() {
  return (
    <Section id="mcp" className="border-t border-divider">
      <div className="grid gap-12 lg:grid-cols-[minmax(0,26rem)_1fr] lg:gap-20">
        <SectionHead id="mcp-title" title="Studio tools that keep replies small.">
          Hangar MCP gives agents Studio itself, built to take fewer calls and fewer tokens. Values take the forms
          agents try first, and a wrong one answers with the form it wants.
        </SectionHead>
        <div>
          <table className="w-full border-collapse text-left text-[15px]">
            <caption className="sr-only">Hangar MCP's Studio tools</caption>
            <thead className="sr-only">
              <tr>
                <th scope="col">Tool</th>
                <th scope="col">What it does</th>
              </tr>
            </thead>
            <tbody>
              {tools.map(([name, what]) => (
                <tr key={name} className="border-b border-divider align-baseline first:border-t">
                  <th scope="row" className="w-[38%] py-3.5 pr-6 font-mono text-[13.5px] font-normal text-title">
                    {name}
                  </th>
                  <td className="py-3.5 leading-[1.55] text-muted">{what}</td>
                </tr>
              ))}
            </tbody>
          </table>
          <p className="mt-6 text-[14px] leading-[1.6] text-faint">
            Works with the Hangar app, with a running <Code>hangar-sync serve</Code>, or on its own.
          </p>
        </div>
      </div>
    </Section>
  );
}

const pieces: { name: string; what: string; platforms: string }[] = [
  { name: "Hangar", what: "The app. Places, sync, agents, keys and rules.", platforms: "Windows. macOS later." },
  { name: "hangar-sync", what: "Hangar Sync as a command line tool, Rojo project compatible.", platforms: "Windows, macOS, Linux" },
  { name: "HangarMCP", what: "Studio tools for any coding agent, as a stdio MCP server.", platforms: "Windows, macOS, Linux" },
];

function OpenSource() {
  return (
    <Section id="open-source" className="border-t border-divider">
      <SectionHead id="open-source-title" title="Open source under GPL-3.0.">
        Use Hangar for anything, including games you sell. Change it and share it; what you distribute built on it stays
        open with its source.
      </SectionHead>
      <ul className="mt-16 grid gap-10 md:grid-cols-3 md:gap-0 md:divide-x md:divide-divider">
        {pieces.map((p) => (
          <li key={p.name} className="md:px-8 md:first:pl-0 md:last:pr-0">
            <h3 className="text-[19px] font-medium tracking-[-0.015em] text-title">{p.name}</h3>
            <p className="mt-2 text-[15px] leading-[1.6] text-muted">{p.what}</p>
            <p className="mt-4 text-[14px] text-faint">{p.platforms}</p>
          </li>
        ))}
      </ul>
      {links.repo && (
        <a href={links.repo} className="mt-8 inline-block text-[15px] text-text underline decoration-edge underline-offset-4 transition-colors duration-150 hover:text-white hover:decoration-white">
          Read the source on GitHub
        </a>
      )}
    </Section>
  );
}

function Download() {
  return (
    <Section id="download" className="border-t border-divider">
      <div className="flex flex-col gap-10 lg:flex-row lg:items-end lg:justify-between">
        <div className="max-w-[40rem]">
          <h2 id="download-title" className="text-balance text-[2rem] font-medium leading-[1.1] tracking-[-0.03em] text-title sm:text-[2.6rem]">
            {links.release ? "Download Hangar." : "The first release is on its way."}
          </h2>
          <p className="mt-5 text-[17px] leading-[1.6] text-muted">
            {links.release
              ? "The app for Windows, with hangar-sync and HangarMCP for Windows, macOS and Linux."
              : "Downloads and source open with the first release."}
          </p>
        </div>
        {links.release ? (
          <a
            href={links.release}
            className="self-start rounded-lg bg-white px-5 py-2.5 text-[15px] font-medium text-black transition-colors duration-150 hover:bg-[#d9d9d9] lg:self-auto"
          >
            Download for Windows
          </a>
        ) : null}
      </div>
    </Section>
  );
}

function Footer() {
  return (
    <footer className="border-t border-divider py-10">
      <Container className="flex flex-col gap-4 text-[13.5px] text-faint sm:flex-row sm:items-center sm:gap-8">
        <Logo className="text-[15px]" />
        <span>Open source under GPL-3.0</span>
        <span className="sm:ml-auto">Not affiliated with Roblox Corporation.</span>
      </Container>
    </footer>
  );
}
