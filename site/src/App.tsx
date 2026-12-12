import { useEffect, useState } from "react";
import { HeroStage } from "./components/HeroStage";
import { Logo } from "./components/Logo";
import { McpStage } from "./components/McpStage";
import { PlacesStage } from "./components/PlacesStage";
import { SyncStage } from "./components/SyncStage";
import { Icon } from "./components/ui";
import { links } from "./config";
import { useInitialAnchor } from "./motion";
import "./landing.css";

const base = import.meta.env.BASE_URL;
const guide = base + "docs/";

export function App() {
  useInitialAnchor();
  return (
    <>
      <a href="#main" className="sr-only focus:not-sr-only focus:fixed focus:left-4 focus:top-3 focus:z-50 focus:bg-white focus:px-3 focus:py-2 focus:text-black">
        Skip to content
      </a>
      <header className="site-header">
        <nav className="wrap" aria-label="Main">
          <a href="#top" aria-label="Hangar home"><Logo /></a>
          <a href="#agents" className="max-md:hidden">Agents</a>
          <a href="#sync" className="max-md:hidden">Sync</a>
          <a href="#mcp" className="max-md:hidden">MCP</a>
          <a href={guide} className="ml-auto">Docs <Icon name="arrowUpRight" className="size-3.5 max-sm:hidden" /></a>
          {links.repo && <a href={links.repo} className="max-sm:hidden">GitHub <Icon name="arrowUpRight" className="size-3.5" /></a>}
          <a className="compact-download" href="#download"><Icon name="download" /> Download</a>
        </nav>
      </header>
      <main id="main" className="wrap">
        <Hero />
        <Tour />
        <Mcp />
        <Download />
      </main>
      <footer className="wrap site-footer">
        <a href="#top" aria-label="Hangar home"><Logo className="text-[17px]" /></a>
        <a href={guide}>Docs</a>
        <a href={guide + "development/"}>Development</a>
        <a id="privacy" href={base + "privacy/"}>Privacy policy</a>
        <a href="https://mein.online-impressum.de/clayk/">Impressum</a>
        <p>Roblox is a trademark of Roblox Corporation. Hangar is not affiliated with it.</p>
        {import.meta.env.VITE_POSTHOG_KEY && <p className="w-full">This site counts page views with PostHog without cookies or stored IP addresses.</p>}
      </footer>
    </>
  );
}

function DownloadLink() {
  if (!links.release) return <span>First release coming soon</span>;
  return (
    <a className="primary-link" href={links.release}>
      <svg viewBox="0 0 16 16" width="16" height="16" fill="currentColor" aria-hidden>
        <path d="M0 0h7.5v7.5H0zM8.5 0H16v7.5H8.5zM0 8.5h7.5V16H0zm8.5 0H16V16H8.5z" />
      </svg>
      Download for Windows
    </a>
  );
}

function Hero() {
  return (
    <section id="top" className="intro">
      <div>
        <h1>Build Roblox games<br />with coding agents.</h1>
        <p>Hangar connects Claude Code, Codex and other agents to Roblox Studio. See every edit and approve what goes live.</p>
        <div className="actions">
          <DownloadLink />
          <a href={guide}><Icon name="book" className="size-[17px]" /> Read the guide</a>
        </div>
        <div className="platform">Windows 10 and 11 <span>/</span> Beta <span>/</span> <a href="#open-source">Open source</a></div>
      </div>
      <img className="illustration" src={base + "hangar.svg"} alt="" width="800" height="640" fetchPriority="high" />
    </section>
  );
}

const features = [
  {
    id: "agents", icon: "branch", title: "Agent sessions", summary: "Follow each agent’s work in Studio.",
    heading: "One Studio per agent.",
    body: "Each agent can work in a separate copy of your place. Follow its edits, Studio output and playtests in Hangar. End the session to revoke its tools.",
    link: "How lanes work", anchor: "lanes", stage: HeroStage,
  },
  {
    id: "places", icon: "box", title: "Places", summary: "Manage every place in your game.",
    heading: "One workspace for the whole game.",
    body: "Open a Rojo project or import a place from Studio. Pick Hangar, Rojo or Argon for each place and see which Studio windows are connected.",
    link: "Set up a place", anchor: "places-and-sync", stage: PlacesStage,
  },
  {
    id: "sync", icon: "sync", title: "Two-way sync", summary: "Edit in Studio or in your files.",
    heading: "From files to Studio and back.",
    body: "Save a file and Hangar applies it in Studio as one undo step. Edit in Studio and the change goes back to disk. If the two disagree, you choose which version to keep.",
    link: "Explore sync options", anchor: "places-and-sync", stage: SyncStage,
  },
  {
    id: "rules", icon: "shield", title: "Access rules", summary: "Decide when agents need approval.",
    heading: "You decide what goes live.",
    body: "Set Allow, Ask or Deny for each Open Cloud action. Give agents more room on test and require approval on live. Hangar keeps your keys in Windows Credential Manager or macOS Keychain.",
    link: "Set up keys and rules", anchor: "keys-and-rules", stage: Rules,
  },
] as const;

function Rules() {
  return (
    <picture className="block">
      <source media="(max-width: 639px)" srcSet={base + "shots/rules-sm.webp"} width="535" height="325" />
      <img className="w-full" src={base + "shots/rules.webp"} alt="Live and test permissions for DataStores, publishing, Luau, assets and products." width="790" height="355" loading="lazy" />
    </picture>
  );
}

const matchHash = () => features.find(feature => "#" + feature.id === location.hash);

function Tour() {
  const [active, setActive] = useState(() => matchHash() ?? features[0]);
  useEffect(() => {
    const followLink = () => {
      const match = matchHash();
      if (match) setActive(match);
      else if (!location.hash) setActive(features[0]);
    };
    window.addEventListener("hashchange", followLink);
    return () => window.removeEventListener("hashchange", followLink);
  }, []);

  return (
    <section className="tour" aria-label="Product tour">
      <nav className="feature-links" aria-label="Features">
        {features.map(feature => (
          <a key={feature.id} id={feature.id} href={"#" + feature.id} aria-current={active === feature ? "true" : undefined}>
            <span><Icon name={feature.icon} className="size-[19px]" /> {feature.title}</span>
            <small>{feature.summary}</small>
          </a>
        ))}
      </nav>
      <div className={"feature feature-" + active.id}>
        <active.stage />
        <div className="description">
          <h2>{active.heading}</h2>
          <p>{active.body}</p>
          <a className="read-link" href={guide + "#" + active.anchor}>
            {active.link} <Icon name="chevronRight" className="size-3.5" />
          </a>
        </div>
      </div>
    </section>
  );
}

const tools = [
  ["tree, search, inspect", "Find instances and the files they come from."],
  ["instance", "Create, move or change instances in one undo step."],
  ["script", "Read or edit scripts in Studio and their source files."],
  ["run_luau", "Run Luau after the latest file edits reach Studio."],
  ["playtest", "Start a playtest, run code and return the output."],
  ["render", "Capture a part, a model or a GUI as an image."],
  ["studio_output", "Read new output with repeated messages folded."],
  ["check", "Check types with the project’s luau-lsp."],
];

function Mcp() {
  return (
    <section id="mcp" className="chapter">
      <div className="feature">
        <div className="description">
          <h2>Studio tools for your MCP client.</h2>
          <p>Connect an agent to inspect a place, edit instances and run playtests. Here it checks a door’s size, corrects the value and writes the change to disk.</p>
          <a href={guide + "#agents"} className="read-link">Connect an agent <Icon name="chevronRight" className="size-3.5" /></a>
        </div>
        <McpStage />
      </div>
      <details>
        <summary><Icon name="terminal" /> Browse Studio tools <Icon name="chevron" className="ml-auto size-4" /></summary>
        <dl>
          {tools.map(([name, description]) => (
            <div key={name}><dt><code>{name}</code></dt><dd>{description}</dd></div>
          ))}
        </dl>
        <a href={guide + "#studio-tools"} className="read-link">Full tool reference <Icon name="chevronRight" className="size-3.5" /></a>
      </details>
    </section>
  );
}

function Download() {
  return (
    <section className="chapter install" id="download">
      <div className="description">
        <h2>Get Hangar.</h2>
        <p>Windows 10 and 11, currently in beta.</p>
        <DownloadLink />
        {links.release && <p className="note"><a href={links.release}>macOS build</a> is unstable and untested on a Mac.</p>}
      </div>
      <div className="description" id="open-source">
        <h2>Open source.</h2>
        <p>Hangar is free under GPL-3.0. You can also build the sync CLI and MCP server for Windows, macOS and Linux.</p>
        <div className="flex flex-wrap gap-x-6">
          {links.repo && <a href={links.repo} className="read-link">View on GitHub <Icon name="arrowUpRight" className="size-3.5" /></a>}
          <a href={guide + "#without-the-app"} className="read-link">Use the CLI <Icon name="chevronRight" className="size-3.5" /></a>
        </div>
      </div>
    </section>
  );
}
