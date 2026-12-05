import type { ReactNode } from "react";
import { HeroStage } from "./components/HeroStage";
import { Logo } from "./components/Logo";
import { McpStage } from "./components/McpStage";
import { PlacesStage } from "./components/PlacesStage";
import { SyncStage } from "./components/SyncStage";
import { links } from "./config";
import { useInView } from "./motion";

const nav = [
  { href: "#places", label: "Places" },
  { href: "#sync", label: "Sync" },
  { href: "#agents", label: "Agents" },
  { href: "#mcp", label: "MCP" },
  { href: "#open-source", label: "Open source" },
  { href: `${import.meta.env.BASE_URL}docs/`, label: "Docs" },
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
  return <div className={`mx-auto w-full max-w-[1200px] px-4 sm:px-6 lg:px-8 ${className}`}>{children}</div>;
}

// The primary action, the same everywhere it appears.
function DownloadButton({ size = "md" }: { size?: "sm" | "md" }) {
  const sizes = { sm: "px-3 py-1.5 text-[13px]", md: "px-5 py-2.5 text-[15px]" } as const;
  return (
    <a
      href={links.release ?? "#download"}
      className={`inline-block rounded-lg bg-white font-medium text-black transition-[background-color,transform] duration-150 ease-[var(--ease-quick)] hover:bg-[#dcdcdc] active:scale-[0.97] ${sizes[size]}`}
    >
      {size === "sm" ? "Download" : "Download for Windows"}
    </a>
  );
}

// Hangar is in beta: said next to the big download buttons, as plain text.
function BetaTag() {
  return <span className="text-[14px] text-faint">Beta</span>;
}

function Header() {
  return (
    <header className="sticky top-0 z-40 bg-black/70 backdrop-blur-xl backdrop-saturate-150">
      <Container className="flex h-16 items-center gap-10">
        <a href="#top" aria-label="Hangar home" className="rounded-sm">
          <Logo />
        </a>
        <nav aria-label="Sections" className="hidden flex-1 md:block">
          <ul className="flex gap-1 text-[13.5px] text-muted">
            {nav.map((item) => (
              <li key={item.href}>
                <a
                  href={item.href}
                  className="rounded-md px-3 py-1.5 transition-colors duration-150 ease-[var(--ease-quick)] hover:bg-white/[0.06] hover:text-white"
                >
                  {item.label}
                </a>
              </li>
            ))}
          </ul>
        </nav>
        <div className="ml-auto md:ml-0">
          <DownloadButton size="sm" />
        </div>
      </Container>
      <div aria-hidden className="header-line absolute inset-x-0 bottom-0 h-px bg-white/[0.08]" />
    </header>
  );
}

function Hero() {
  return (
    <section id="top" aria-labelledby="hero-title" className="relative overflow-x-clip pt-16 sm:pt-28">
      <Container>
        <h1
          id="hero-title"
          className="rise max-w-[20ch] text-balance text-[2.75rem] font-[560] leading-[1.02] tracking-[-0.035em] text-title sm:text-[4rem] lg:text-[4.75rem]"
        >
          Run your Roblox game with coding agents.
        </h1>
        <p className="rise-2 mt-6 max-w-[34rem] text-[17px] leading-[1.55] text-muted sm:text-[19px]">
          Your places, Studio and agents in one window. Files and Studio stay in sync both ways, and agents work inside
          the rules you set.
        </p>
        <div className="rise-3 mt-9 flex flex-wrap items-center gap-x-7 gap-y-4">
          <span className="flex items-center gap-3">
            <DownloadButton />
            <BetaTag />
          </span>
          {links.repo ? (
            <a href={links.repo} className="text-[15px] text-text transition-colors duration-150 hover:text-white">
              View source on GitHub
            </a>
          ) : (
            <span className="text-[14px] text-faint">First release coming soon</span>
          )}
        </div>
      </Container>
      <Container className="relative mt-14 sm:mt-16">
        {/* One fixed light behind the window's top edge, so the edge reads against the black. */}
        <div
          aria-hidden
          className="pointer-events-none absolute -top-48 left-1/2 h-96 w-[120%] -translate-x-1/2 bg-[radial-gradient(closest-side,rgba(255,255,255,0.06),transparent)]"
        />
        <div className="light-up fade-foot relative">
          <HeroStage />
        </div>
      </Container>
    </section>
  );
}

// The product screenshots in public/shots, captured from a demo profile (made-up names and IDs).
// Each has a tighter crop (`<name>-sm.webp`) that phones get instead, so the UI stays readable.
const shots = {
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

// A product screenshot. `bare` drops the frame for shots that carry their own card edge.
function Shot({ name, bare = false }: { name: keyof typeof shots; bare?: boolean }) {
  const shot = shots[name];
  return (
    <picture className={`block overflow-hidden rounded-[14px] ${bare ? "" : "border border-white/[0.09] bg-black"}`}>
      <source media="(max-width: 639px)" srcSet={`${import.meta.env.BASE_URL}shots/${name}-sm.webp`} width={shot.sm.w} height={shot.sm.h} />
      <img src={`${import.meta.env.BASE_URL}shots/${name}.webp`} alt={shot.alt} width={shot.w} height={shot.h} loading="lazy" decoding="async" className="block h-auto w-full" />
    </picture>
  );
}

// A product picture that lights up the first time it scrolls into view. Copy around it never waits on motion.
function Stage({ children, className = "" }: { children: ReactNode; className?: string }) {
  const ref = useInView<HTMLDivElement>(0.2);
  return (
    <div ref={ref} className={`stage ${className}`}>
      {children}
    </div>
  );
}

function SectionHead({ id, title, children }: { id: string; title: string; children: ReactNode }) {
  return (
    <div className="grid gap-5 lg:grid-cols-2 lg:gap-16">
      <h2 id={id} className="max-w-[18ch] text-balance text-[2.1rem] font-[560] leading-[1.06] tracking-[-0.03em] text-title sm:text-[2.75rem] lg:text-[3rem]">
        {title}
      </h2>
      <p className="max-w-[32rem] text-[17px] leading-[1.6] text-muted lg:pt-2.5 lg:text-[18px]">{children}</p>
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
          <dd className="mt-1.5 text-[15px] leading-[1.6] text-muted">{p.body}</dd>
        </div>
      ))}
    </dl>
  );
}

function Section({ id, children, className = "" }: { id?: string; children: ReactNode; className?: string }) {
  return (
    <section id={id} aria-labelledby={id ? `${id}-title` : undefined} className={`py-24 sm:py-36 ${className}`}>
      <Container>{children}</Container>
    </section>
  );
}

function Code({ children }: { children: ReactNode }) {
  return <code className="whitespace-nowrap font-mono text-[0.92em] text-text">{children}</code>;
}

function Places() {
  return (
    <Section id="places" className="!pt-16 sm:!pt-24">
      <SectionHead id="places-title" title="One workspace per game.">
        Each game gets its places, Studio windows, rules and skills. Start a place from its menu and see what syncs, what
        changed and what needs you.
      </SectionHead>
      <Stage className="mt-14 sm:mt-20">
        <PlacesStage />
      </Stage>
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
      <SectionHead id="sync-title" title="Files and Studio, both ways.">
        Hangar Sync sends each file change to Studio and writes Studio's edits back to your files. No separate server
        process to run.
      </SectionHead>
      <Stage className="mt-14 sm:mt-20">
        <SyncStage />
      </Stage>
      <div className="mt-20 sm:mt-28">
        <Points items={syncPoints} />
      </div>
      <div className="mt-20 grid items-start gap-8 border-t border-divider pt-12 sm:mt-28 lg:grid-cols-[minmax(0,22rem)_1fr] lg:gap-16">
        <div>
          <h3 className="text-[15px] font-medium text-title">Also a command line tool</h3>
          <p className="mt-1.5 text-[15px] leading-[1.6] text-muted">The same sync without the app, built from source on Windows, macOS and Linux.</p>
        </div>
        <Terminal />
      </div>
    </Section>
  );
}

// Real hangar-sync commands from docs/guide.md, for the standalone CLI.
function Terminal() {
  const lines: [string, string][] = [
    ["hangar-sync plugin install", "once, then restart Studio"],
    ["hangar-sync serve MyGame", "sync both ways"],
    ["hangar-sync build MyGame -o MyGame.rbxl", "a place file"],
    ["hangar-sync import NewGame", "a project from Studio"],
  ];
  return (
    <pre className="overflow-x-auto font-mono text-[13px] leading-[2]">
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
    body: "Open Cloud keys live in Windows Credential Manager or the macOS Keychain. Hangar picks one that reaches the game; agents never see it.",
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
        Instructions live in <Code>.hangar/skills</Code>, versioned with the game, for every agent.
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
      <Stage className="mt-14 sm:mt-20">
        <div className="[mask-image:linear-gradient(to_bottom,#000_85%,transparent)]">
          <Shot name="agent" />
        </div>
      </Stage>
      <div className="mt-14 sm:mt-20">
        <Points items={workPoints} />
      </div>
      <div className="mt-24 grid items-center gap-12 sm:mt-32 lg:grid-cols-[minmax(0,1fr)_minmax(0,22rem)] lg:gap-16">
        <Stage>
          <Shot name="rules" bare />
        </Stage>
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
      <div className="grid items-start gap-12 lg:grid-cols-[minmax(0,1fr)_minmax(0,34rem)] lg:gap-16">
        <div>
          <h2 id="mcp-title" className="max-w-[16ch] text-balance text-[2.1rem] font-[560] leading-[1.06] tracking-[-0.03em] text-title sm:text-[2.75rem] lg:text-[3rem]">
            Studio tools that keep replies small.
          </h2>
          <p className="mt-6 max-w-[30rem] text-[17px] leading-[1.6] text-muted lg:text-[18px]">
            Hangar MCP gives agents Studio itself, in fewer calls and fewer tokens. Values take the forms agents try first,
            and a wrong one answers with the form it wants.
          </p>
        </div>
        <Stage>
          <McpStage />
        </Stage>
      </div>
      <table className="mt-20 w-full border-collapse text-left text-[15px] sm:mt-28">
        <caption className="sr-only">Hangar MCP's Studio tools</caption>
        <thead className="sr-only">
          <tr>
            <th scope="col">Tool</th>
            <th scope="col">What it does</th>
          </tr>
        </thead>
        <tbody className="grid lg:grid-cols-2 lg:gap-x-16">
          {tools.map(([name, what]) => (
            <tr key={name} className="flex gap-6 border-t border-divider py-4 align-baseline">
              <th scope="row" className="w-[38%] shrink-0 font-mono text-[13.5px] font-normal leading-[1.6] text-title">
                {name}
              </th>
              <td className="leading-[1.55] text-muted">{what}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <p className="mt-6 text-[14px] leading-[1.6] text-faint">
        Works with the Hangar app, with a running <Code>hangar-sync serve</Code>, or on its own.
      </p>
    </Section>
  );
}

const pieces: { name: string; what: string; platforms: string }[] = [
  { name: "Hangar", what: "The app. Places, sync, agents, keys and rules.", platforms: "Windows. macOS (unstable)." },
  { name: "hangar-sync", what: "Hangar Sync as a command line tool, Rojo project compatible.", platforms: "Windows, macOS, Linux, from source" },
  { name: "HangarMCP", what: "Studio tools for any coding agent, as a stdio MCP server.", platforms: "Windows, macOS, Linux, from source" },
];

function OpenSource() {
  return (
    <Section id="open-source" className="border-t border-divider">
      <SectionHead id="open-source-title" title="Open source under GPL-3.0.">
        Use Hangar for anything, including games you sell. Change it and share it; what you distribute built on it stays
        open with its source.
      </SectionHead>
      <ul className="mt-16 grid gap-10 sm:mt-20 md:grid-cols-3 md:gap-0 md:divide-x md:divide-divider">
        {pieces.map((p) => (
          <li key={p.name} className="md:px-8 md:first:pl-0 md:last:pr-0">
            <h3 className="text-[19px] font-medium tracking-[-0.015em] text-title">{p.name}</h3>
            <p className="mt-2 text-[15px] leading-[1.6] text-muted">{p.what}</p>
            <p className="mt-4 text-[14px] text-faint">{p.platforms}</p>
          </li>
        ))}
      </ul>
      {links.repo && (
        <a
          href={links.repo}
          className="mt-10 inline-block text-[15px] text-text underline decoration-edge underline-offset-4 transition-colors duration-150 hover:text-white hover:decoration-white"
        >
          Read the source on GitHub
        </a>
      )}
    </Section>
  );
}

function Download() {
  return (
    <section id="download" aria-labelledby="download-title" className="border-t border-divider py-28 sm:py-40">
      <Container className="flex flex-col items-start gap-8 sm:items-center sm:text-center">
        <h2 id="download-title" className="text-balance text-[2.4rem] font-[560] leading-[1.04] tracking-[-0.035em] text-title sm:text-[3.5rem]">
          {links.release ? "Download Hangar." : "The first release is on its way."}
        </h2>
        <p className="max-w-[34rem] text-[17px] leading-[1.6] text-muted">
          {links.release
            ? "The app for Windows. hangar-sync and HangarMCP build from source on Windows, macOS and Linux."
            : "Downloads and source open with the first release."}
        </p>
        {links.release && (
          <>
            <span className="flex items-center gap-3">
              <DownloadButton />
              <BetaTag />
            </span>
            <p className="max-w-[34rem] text-[14px] leading-[1.6] text-faint">
              <a href={links.release} className="text-text underline decoration-edge underline-offset-4 hover:text-white">
                macOS (unstable)
              </a>
              : not yet tested on a real Mac, and it may break. Windows is the supported platform.
            </p>
          </>
        )}
      </Container>
    </section>
  );
}

function Footer() {
  return (
    <footer className="border-t border-divider py-10">
      <Container className="flex flex-col gap-4 text-[13.5px] text-faint sm:flex-row sm:items-center sm:gap-8">
        <Logo className="text-[15px]" />
        <span>Open source under GPL-3.0</span>
        <a href={`${import.meta.env.BASE_URL}docs/`} className="hover:text-text">
          Docs
        </a>
        <a href={`${import.meta.env.BASE_URL}privacy/`} className="hover:text-text">
          Privacy policy
        </a>
        <a href="https://mein.online-impressum.de/clayk/" className="hover:text-text">
          Impressum
        </a>
        <span className="sm:ml-auto">Roblox is a trademark of Roblox Corporation. Hangar is not affiliated with it.</span>
      </Container>
      <Container>
        <p id="privacy" className="mt-6 max-w-[46rem] text-[13.5px] leading-[1.6] text-faint">
          Privacy: this site counts page views with PostHog, without cookies, without storing anything in your browser
          and without keeping your IP address. On first launch the app asks what it may send: a daily install count
          without an install ID, anonymous usage data and crash reports, all off unless you turn them on. It never sends
          names of your games, their IDs, paths, code or keys on purpose, and everything it sends is in a log you can
          open.
        </p>
      </Container>
    </footer>
  );
}
