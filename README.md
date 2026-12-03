# Hangar

Hangar is one full-screen place to run a Roblox game with coding agents. Each game gets a workspace with its places, Studio windows, rules and skills, and Open Cloud keys are shared across games, and you watch and steer the agents working on it. It is not a chat app: agents run in your own tools (Codex, Claude Code and others) and connect to Hangar over MCP.

Windows first, macOS later. Written in Rust with a native GPUI window.

## What it does

- **Agents.** An agent shows up the moment its session connects, named after its tool and folder ("Claude Code in MyGame"), and everything it does is recorded from its first call: files changed and synced, Studio changes (with revert), Studio's Output, DataStore reads, playtests, and anything waiting on you. Agents may name their work with the `task` tool, which renames the entry, and mark it done or failed with a summary; a task named after that is a new entry from the same session. Nothing needs a task. When the agent's tool closes, an unfinished task shows as ended and its lane's Studio closes; a session that did nothing leaves no entry. End a session to revoke its tools and close its Studio and lane.
- **Keys and rules.** Hangar holds your Open Cloud keys for all your games; one key can reach many games, and agents never see one. Secrets live in Windows Credential Manager. Paste a key and Hangar asks Roblox for its name, owner, expiry, scopes and the experiences it reaches. Each game sets its own rules per action (read or write DataStores, publish, run Luau, upload assets, edit products), separately for its live and test experience: Allow, Ask or Deny. When an agent acts, Hangar picks a key that reaches the experience and follows the game's rule. Ask puts an approval in your Inbox; you can allow once or for the rest of that session.
- **Places and Studio.** Places sync from Rojo projects, unchanged. Each place picks how (edit it on the Places page): Hangar (the default) syncs the files itself, with no server process: it watches them and sends each change to the place's Studios, and keeps `sourcemap.json` beside the project file up to date for luau-lsp. Rojo, Argon or a custom command run that tool's server instead (`{project}` and `{port}` are filled in), and you connect its own Studio plugin. With the Rojo plugin from Settings > Agents (the official one for your Rojo, downloaded and changed on your PC), which can replace Rojo Manager's after asking (to go back, delete `HangarRojo.rbxm` from Studio's Plugins folder and install Rojo Manager's again), Rojo connects by itself and Hangar shows its real state; Rojo still asks before its first sync into a published place, and you can accept or abort it in Hangar, which says what it would add, change and remove. In a Rojo place Hangar also keeps `sourcemap.json` up to date, starts a crashed server again, keeps the last 20 copies of what Rojo removed that was only in Studio (Backups, in the place's menu), and Pull from Studio writes what Studio has back to the files with `rojo syncback` (Rojo 7.7 or later), after listing them. Agents do the same in their lane with `sync` `rojo`. When Rojo or Argon writes to a Studio that something else syncs, the Places page and agents say so. Rokit installs the tools, Hangar never bundles them: Install tools, in a place's menu, runs `rokit install` and `wally install` for the project in a console, and gets Rokit first when it is missing. None syncs nothing. Picking a project folder fills in the place's name from its project file and suggests Rojo or Argon when a `rokit.toml`, `aftman.toml` or `foreman.toml` lists it; a new game offers the place folders it finds. The Places page shows each place's state, tags for what its switches change (Protected, One-way, Playtest sync; the switches are in its menu; what a new place starts with, its tool, two-way sync and Protected for a live place, is set in Settings > Places), what needs you (file errors, differences, an outdated bridge) and what is selected in its Studio; its sync status opens the diagnostics: each Studio's applied revision, every file error and the whole sync log. Open in Studio, in a place's menu, opens its published place, or a place file built from its folder; while the place syncs, that Studio connects as usual (a published place's through Studio's Hangar button). Agents do the same with `places` `open`. An agent's lane is the place's folder in its own working copy (the folder it runs in), synced the same way into its own Studio, hidden unless you show it. Lanes show under their place on the Places page, where you show, hide or close their Studios. Agents in the same folder share a lane. When an agent runs Luau or starts a playtest, Hangar first waits until Studio has its latest edits. Hangar shows each lane's changed files from git.
- **Two-way sync.** In Hangar mode, edits made in Studio (by you, or by an agent's Luau) come back as file changes, on by default and switchable per place. A file it overwrites or deletes is copied to the journal first. Where Studio and the files disagree when a Studio connects, Hangar lists the differences and holds Studio's edits to them until you keep the files' or Studio's version. A place that opens its live place is protected by default: files never reach that Studio, though its edits still come back. Playtest sync, off by default per place, also sends file edits into a running playtest's server. In Team Create only one Studio syncs a place; the others show who does. Import place turns the place open in a Studio into a new project (files plus a `default.project.json`) in an empty folder. A project's `Terrain.MaterialColors` reaches Studio like any other property.
- **Studio tools for agents.** Hangar MCP gives agents Studio itself: `tree`, `search` and `inspect` to look (each synced instance names the file it comes from), `instance` to set properties, attributes and tags or to create, clone, move, delete and insert (a whole subtree in one create, many paths in one set or move, or several changes as `ops` in one undo step, all or nothing), `script` to read and edit scripts, `selection`, `render` (a part, a model, a GUI in StarterGui or the camera's view, returned as an image and saved as a PNG), `run_luau`, `playtest` (`run` plays, runs code in the server, stops and returns what the code returned and printed with the Output, in one call) and `studio_output` (only lines since the agent's last read, repeats and stack traces folded). `inspect` shows the properties that differ from a new instance's and names the children, and `tree` shows same-named siblings once with a count, so replies stay small. Paths and values take the forms agents try first: `Workspace/Map/Door` or Studio's dotted `Workspace.Map.Door`, a UDim2 as `[0.5, 0, 0.5, 0]` or nested like Rojo's, and a wrong value answers with the form it takes. Every tool first waits until Studio has the agent's latest file edits. A change to a synced instance is written to its files and the reply names them; a script edit on a synced script goes straight to its file. Agents also type check with luau-lsp (the game's own, through Rokit, listed only when it runs in the agent's folder) and the live sourcemap, settle differences and import a place. Not covered on purpose: breakpoints, the device simulator, profilers and input simulation; `run_luau` reaches what else Studio's API can.
- **The Studio bridge.** Hangar's Studio plugin, `HangarBridge.rbxm`, is built by Hangar itself and applies Hangar sync in Studio. It stays dormant in Studios Hangar did not open: no requests, only a Hangar button in the Plugins tab, which opens the Hangar Sync widget. Connect there (port 34881 for the app) connects that Studio until you disconnect or close it; the widget then shows a status dot, the project, what the connection is doing, and the host, port and revision, in Studio's light or dark theme. When a first connect finds Studio and the files apart, the widget counts the differences and nothing changes until you pick Use files or Keep Studio. Studios Hangar opens for lanes connect on their own: their place file carries a one-time token the plugin removes on load and Hangar confirms. Install or update it under Settings > Agents, which shows the installed version against the one Hangar carries; open Studios load it on their next start. A Studio still running a bridge older than version 4 shows as needing an update, since it cannot sync; two-way sync needs version 5, playtest sync, import and render need version 6, the Studio tools need version 8, batches, subtrees and changes to several paths need version 9 (an older bridge answers them with how to update), and version 10 takes dotted paths and more value forms. Through it agents run Luau in Edit mode or in a playtest's server, and start playtests: solo, or a local server with 2 to 8 clients. Output from Studio, the server and each client (marked with its player's name) reaches the agent and the window.
- **Skills.** Instructions every agent gets. They live in the game's repo as `.hangar/skills/*.md` (a small front matter with `name` and `summary`, then the instructions), so they are versioned with the game. Set the game's folder on its Game page. Add from GitHub takes a link to a skill file or a folder of skills (public repos work as is; private ones use your [GitHub CLI](https://cli.github.com) sign-in, shown under Settings > Agents; Hangar never stores the token). A linked skill records its source and checks it when you open Skills or come back to the window, at most hourly, or on Check for updates. A newer version shows on the skill with a diff: Update replaces it (your edits are kept in a `.bak` beside it), Keep local skips that version, Unlink stops checking.

## Hangar Sync standalone

`hangar-sync` is the same sync without the app, for Windows, macOS and Linux. Build it with `cargo build -p hangar-sync-cli --release`, then:

```
hangar-sync plugin install            # once: the Hangar plugin into Studio (restart Studio)
hangar-sync init MyGame               # or use any Rojo project as it is
hangar-sync serve MyGame              # port 34881; --port 34895 while the Hangar app runs
```

In Studio, click Hangar in the Plugins tab, then Connect with the same port. Edits flow both ways: file changes reach Studio (one undo per change), Studio edits are written to the files, and whatever they overwrite is kept in the journal. `sourcemap.json` stays current for luau-lsp, and serve only prints Studios connecting and leaving, errors and the edits it wrote. Also: `hangar-sync build MyGame -o MyGame.rbxl` (or `.rbxlx`, `.rbxm`, `.rbxmx`), `hangar-sync sourcemap MyGame --watch`, and `hangar-sync import NewGame` to turn the place open in Studio into a project. Hangar MCP gives agents Studio tools on a running serve (below).

## Hangar MCP standalone

`HangarMCP` is also an MCP server for Roblox Studio without the app, for Windows, macOS and Linux. Build it with `cargo build -p hangar-mcp --release` and add it to your agent as a stdio server (`HangarMCP`, or `HangarMCP --port 34895` for another bridge port; `HANGAR_BRIDGE_PORT` works too). It adapts to whoever owns the bridge port:

- **The Hangar app** runs there: all of Hangar's tools, lanes and Open Cloud included, and the window shows what the agent does.
- **`hangar-sync serve`** runs there: the Studio tools plus `sync` and `check`, and Studio edits to synced instances land in the project's files.
- **Nothing** runs there: the session hosts the bridge port itself, with no sync, and offers the Studio tools on the place open in Studio (`sync import` turns it into a project). Click Hangar in Studio's Plugins tab, then Connect with the same port. Other sessions on that port share it; when the hosting one ends, the next takes over.

`HangarMCP plugin install` installs the Studio plugin, like `hangar-sync plugin install`. The tool list only shows what the host can do, and changes when it does.

## Status

Early. The first launch opens a short setup: a look, Claude Code, Codex and the Studio plugin, your game, and what Hangar may send (Settings > About > Setup runs it again). It starts with no games. `HANGAR_DEMO=1` starts a new data folder with made-up games, keys and agents instead, for test windows and screenshots. `Hangar.exe` runs in the tray and owns the keys, games, agent sessions and places; the window is its own process, so closing it frees its memory while agents keep working. Launching `Hangar.exe` again, or the tray icon, opens the window. Start with Windows (Settings > About, on for a new install) adds a `Hangar` value to the current user's Run key that starts it with `--background`, straight to the tray; a host started from a moved folder points the value at itself. An isolated profile (`HANGAR_DATA_DIR`) never touches the Run key unless `HANGAR_RUN_KEY` names a scratch key under HKCU to test with. `Hangar.exe --quit` quits the running Hangar the way the tray's Quit does and waits for it: exit code 0 when it quit, 1 when none was running, 2 when it is still running after 30 seconds. Settings > About > Restart Hangar quits cleanly and starts again, like an update does. When an approval arrives and the window isn't in front, Hangar shows a notification (Settings > Notifications); clicking it opens the Inbox.

Agents connect with `HangarMCP.exe` (Settings > Agents adds it to Claude Code, in user scope, or Codex with their own CLIs, shows whether each has it and points at this Hangar, and copies the line to run elsewhere). A session belongs to the game whose folder holds the agent's working directory, so set the game's folder on its Game page first.

Hangar has no user accounts and no sign-in.

## Building

```
cargo build
```

This builds `Hangar.exe` and `HangarMCP.exe` side by side. Run `Hangar.exe` to start the tray host.

Before pushing: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.

### Releases and updates

A release is tagged `vX.Y.Z` on GitHub and carries two assets: `Hangar-X.Y.Z-windows-x64.zip`, with `Hangar.exe`, `HangarMCP.exe` and `hangar-sync.exe` at its root (release builds, the C runtime linked in), their licenses, and `SHA256SUMS.txt` with the zip's SHA-256 (`<hex>  Hangar-X.Y.Z-windows-x64.zip`). Hangar checks the releases at start and every 6 hours; when a newer one is out, a button at the bottom of the sidebar opens its notes and Restart to update. Updating swaps the three exes in place (running ones are renamed aside, so agents' HangarMCP sessions keep running) and restarts the host. Settings > About has Check for updates and Beta updates, which also offers pre-releases. To make both files, run the Release ZIP workflow on `main` (`gh workflow run release.yml`) and download its artifact: it builds, packages (`package.ps1`) and tests them (`tests/check_bundle.py`), and publishes nothing. To test, point `HANGAR_UPDATE_FEED` at a local JSON file shaped like GitHub's releases list, its assets' `browser_download_url` being local paths.

## Privacy

The full policy is in [PRIVACY.md](PRIVACY.md) and on the site at `/privacy/`.

Hangar sends nothing until you finish its setup, whose last step shows three switches. Settings > Privacy has the same three:

- **Count active installs**, on by default: one `daily_count` event a day with the version, whether it is the install's first count ever, this week and this month, and its age (up to a week, up to a month, older). No install ID; each event has a random one that is never saved. `count.json` holds the first and last day counted.
- **Share anonymous usage data**, off by default: that Hangar started (version, Windows build, debug or release, beta updates on), which pages you open, and a few features: a place added or synced (and with which tool: Hangar, Rojo, Argon, custom or none), the Studio bridge installed or updated, an app update installed, an agent connected (Claude Code, Codex or other), an Open Cloud action an agent ran (which action, live or test), Studio changes reverted (how many), and projects imported from Rojo Manager (how many).
- **Send crash reports**, off by default: for each crash `logs/hangar.log` records after you turn it on, once: panic or fault, host or window, the version, and where in Hangar's code it happened (`crates/...` source files and lines, function names). Paths outside Hangar's sources are dropped, and a panic message that could hold a path, an ID, a name or quoted text is withheld.

Never sent: game, place, experience or project names and IDs, file paths, user names, code, keys, Studio output or anything agents say. Usage events and crash reports carry a random install ID made when you first opt in to either (deleted when both are off). Every event asks PostHog (EU cloud) to keep no person profile, IP address or location. Events leave in one batch every few minutes and on quit; a switch turned off drops what it queued. Every event sent is also written to `logs/telemetry.log`, which See what's sent in Settings > Privacy opens.

The website counts page views with PostHog too, cookieless, with no IP address kept and nothing else recorded.

## Data

Everything lives in `%LOCALAPPDATA%\Hangar`, or `HANGAR_DATA_DIR` when set:

- `settings.json` - app settings.
- `logs/hangar.log` - starts, exits and their reason, panics and crashes of the host and the window (rolled to `hangar.old.log` past 1 MB); `logs/hangar.live` marks a running host, so the next start can tell the last one did not exit cleanly. Settings > About > Logs opens the folder.
- `logs/telemetry.log` - every daily count, usage event and crash report sent, with when (see Privacy).
- `telemetry.json` - the random install ID telemetry uses, and which crashes were already sent. Only there while usage data or crash reports are on.
- `warned.json` - the key expiry warnings already shown, so each shows once.
- `count.json` - the first and last day this install was counted. Only there while Count active installs is on.
- `bridge.json` - the version of the installed Studio plugin.
- `control.json` - the running app's control API (port, token, bridge port); `control-<port>.json` is a running `hangar-sync serve`'s.
- `account.json` - keys (never their secrets) and workspaces: name, experiences, game folder, rules, places.
- `sessions/<id>.jsonl` - one file per agent: a header line, then one line per event. It is the agent's activity history and audit log.
- `demo/` - with `HANGAR_DEMO`, the demo games' folders, with their skills and a small Rojo project per place.
- `journal/` - copies of files two-way sync overwrote or deleted, the newest 200 batches per place or lane.
- `renders/` - the newest 20 renders agents asked for.
- `luau-lsp/` - Roblox's type definitions for checks (refreshed weekly) and sourcemaps for targets not syncing.

## Layout

- `crates/core` - the model: keys, workspaces with their experiences and rules, agents and approvals. `command.rs` holds every change the window can ask for, `snapshot.rs` the state the host sends it, `store.rs` saves and loads it, `skills.rs` reads and writes skill files, `settings.rs` holds app settings, `demo.rs` the demo games.
- `crates/app` - `Hangar.exe`. The tray host: `host.rs` (message loop, window process, notifications), `hub.rs` (keys and games, agent sessions and the places engine; answers HangarMCP), `sources.rs` (checks linked skills on GitHub), `gh.rs` (the GitHub CLI's token and sign-in, shared with the window), `tray.rs`, `instance.rs`, `platform.rs`, `updates.rs` (app updates), `log.rs` (the log, shared with the window). The window (`--window`): `window.rs`, `view.rs` (title bar, account menu, sidebar, shortcuts), `pages.rs` (routing and the setup pages), `overview.rs` (Overview, Inbox, Activity), `agent.rs` (an agent's page and diff sheet), `places.rs` (places, lanes and sync diagnostics), `forms.rs` (dialogs, the command palette), `imports.rs` (Add from GitHub and skill updates), `connect.rs` (Connect an agent: Claude Code and Codex through their CLIs), `menu.rs` (menus), `update_view.rs` (the update popover, About's update rows, the unclean-exit banner), `ui.rs` (shared pieces), `theme.rs` (the Obsidian and Graphite palettes). `ipc.rs` is the line protocol between them; `cli.rs` runs other tools' command lines for both.
- `crates/cloud` - Open Cloud calls made with stored keys, key introspection, the secrets in Credential Manager, and reading skills from GitHub (`github.rs`).
- `crates/control` - the control API between the host and HangarMCP: typed calls, the host's server, the client.
- `crates/mcp` - `HangarMCP.exe`, Hangar MCP: the stdio MCP server each agent session runs, with the app, a `hangar-sync serve` or on its own. `session.rs` finds or hosts the bridge port's owner, `tools.rs` lists and runs the tools, `studio.rs` the Studio tools and their replies, `check.rs` luau-lsp, `rpc.rs` the protocol and instructions.
- `crates/sync` - Hangar sync: loads a Rojo project into an instance tree, turns file changes into patches, builds place and model files and the sourcemap. See `docs/sync.md`.
- `crates/server` - Hangar Sync's server, shared by the app, `hangar-sync` and Hangar MCP: the bridge port, sync per target, two-way writes, the bridge plugin (`bridge/`, with the Studio tools in `Tools.luau`) and the control API for one target.
- `crates/places` - the app's places and lanes around that server: tool servers (Rojo, Argon, custom), lanes and their changed files, hidden Studio windows.
- `crates/cli` - `hangar-sync`, the standalone sync tool.
- `patches/` - GPUI's Windows backend with an idle fix, shared with Rojo Manager.

## License

Hangar is open source under the [GNU General Public License v3.0](LICENSE). You can use it for anything, including making games you sell, and change and share it, as long as anything you distribute that is built on it stays under the GPL with its source.

The name "Hangar" and its logo are not covered by the license; forks need their own name. Third-party parts keep their own licenses: `patches/` (see the license files there) and the Inter font (`crates/app/assets/fonts/Inter-LICENSE.txt`).
