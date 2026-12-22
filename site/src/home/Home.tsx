import { useState } from "react";
import { Logo } from "../components/Logo";
import { Icon } from "../components/ui";
import { links } from "../config";
import { useInitialAnchor } from "../motion";
import { AgentsStage } from "./Agents";
import { Hall } from "./Hall";
import { Hangar } from "./Hero";
import { box, LineDefs, Part } from "./line";
import type { Answer } from "./Stations";
import { RulesStage } from "./Rules";
import { TaskStage } from "./Task";
import "../landing.css";
import "./home.css";
import "./hall.css";

const base = import.meta.env.BASE_URL;
const guide = base + "docs/";
const release = links.release ?? guide;

// The tools agents use most. The guide has all of them.
const tools = [
  ["search", "Find instances by name, class or property, and text in scripts"],
  ["script", "Read and edit scripts, or find and replace across all of them"],
  ["instance", "Create, change, move and delete instances in one undo step"],
  ["run_luau", "Run Luau in Edit mode, on a playtest's server or in a client"],
  ["playtest", "Start a playtest with up to 8 clients, and simulate devices or a slow network"],
  ["input", "Press keys, type, click, scroll and walk the character"],
  ["render", "Take a screenshot, a storyboard or a video of the place"],
  ["studio_output", "Read new Output lines from the server and each client"],
  ["profile", "Find slow scripts, memory use and long frames"],
  ["asset", "Search the Creator Store, check an asset's scripts and insert it"],
];

export function Home() {
  useInitialAnchor();
  const [answer, setAnswer] = useState<Answer>(null);
  return (
    <div className="home">
      <a href="#main" className="sr-only focus:not-sr-only focus:fixed focus:left-4 focus:top-3 focus:z-50 focus:bg-white focus:px-3 focus:py-2 focus:text-black">Skip to content</a>
      <LineDefs />
      <header className="site-header">
        <nav className="wrap" aria-label="Main">
          <a href="#top" aria-label="Hangar home"><Logo /></a>
          <a href="#agents" className="max-md:hidden">Agents</a>
          <a href="#sync" className="max-md:hidden">Sync</a>
          <a href="#playtests" className="max-md:hidden">Playtests</a>
          <a href="#app" className="max-md:hidden">The app</a>
          <a href={guide} className="ml-auto">Docs</a>
          {links.repo && <a href={links.repo} className="max-sm:hidden">GitHub</a>}
          <a className="compact-download" href={release}><Icon name="download" /> Download</a>
        </nav>
      </header>

      <main id="main">
        <div id="top" />
        <Hall answer={answer} setAnswer={setAnswer}>
          <h1>Build Roblox games<br />with coding agents.</h1>
          <p>Hangar connects Claude Code, Codex and other coding agents to Roblox Studio. It shows what they change and, by default, asks you before they publish to your live game.</p>
          <div className="actions">
            <DownloadLink />
            <a href={guide}><Icon name="book" className="size-[17px]" /> Read the guide</a>
          </div>
          <div className="platform">Beta for Windows 10 and 11. Free and open source.</div>
        </Hall>

        <div className="wrap">
        <section id="app" className="part">
          <h2 className="big">See what each<br /><span>agent is doing</span></h2>
          <AgentsStage />
          <p className="under">An agent’s page lists the files it changed, its Studio edits, playtests and Output. You can approve requests there, revert Studio edits, or end the session, which cuts the agent off from Studio and your keys. <a href={guide + "#agents"}>More about agents</a></p>
        </section>

        <section id="tools" className="part">
          <h2 className="big">What a task<br /><span>looks like</span></h2>
          <TaskStage />
        </section>

        <section className="part tools">
          <h2>Studio tools</h2>
          <dl>
            {tools.map(([name, does]) => <div key={name}><dt>{name}</dt><dd>{does}</dd></div>)}
          </dl>
          <a href={guide + "#studio-tools"} className="read-link">All Studio tools <Icon name="chevronRight" className="size-3.5" /></a>
        </section>

        <section id="rules" className="part split">
          <div>
            <h2>Rules for test and live</h2>
            <p>A new game allows every Open Cloud action on test. On live, agents can read DataStores, products and settings, and have to ask for the rest. You can change each rule. Your keys are stored in Windows Credential Manager, and agents never see them.</p>
            <a href={guide + "#keys-and-rules"} className="read-link">Keys and rules <Icon name="chevronRight" className="size-3.5" /></a>
          </div>
          <RulesStage />
        </section>

        <section id="download" className="part end">
          <div>
            <h2 className="big">Download<br /><span>Hangar</span></h2>
            <div className="actions">
              <DownloadLink />
              {links.repo && <a href={links.repo}>Source on GitHub</a>}
            </div>
            <p>Hangar is free under GPL-3.0. There is a <a href={release}>macOS build</a>, but it has never been tested on a real Mac. The <a href={guide + "#without-the-app"}>sync CLI and MCP server</a> also run without the app, on Windows, macOS and Linux.</p>
          </div>
          {/* The part is where the visitor left it: still inside, or out the door. */}
          <svg viewBox="40 24 720 600" fill="none" strokeLinejoin="round" aria-hidden>
            <Hangar id="end-soft">
              <g className="end-part" data-out={answer === "allow" || undefined}><Part {...box(150, 20, 0, 50, 40, 50, { hot: true })} /></g>
            </Hangar>
          </svg>
        </section>
        </div>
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
    </div>
  );
}

function DownloadLink() {
  if (!links.release) return <span>First release coming soon</span>;
  return (
    <a className="primary-link" href={links.release}>
      <svg viewBox="0 0 16 16" width="16" height="16" fill="currentColor" aria-hidden><path d="M0 0h7.5v7.5H0zM8.5 0H16v7.5H8.5zM0 8.5h7.5V16H0zm8.5 0H16V16H8.5z" /></svg>
      Download for Windows
    </a>
  );
}
