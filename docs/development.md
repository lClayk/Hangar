# Developing Hangar

## Building

```
cargo build
```

This builds `Hangar.exe` and `HangarMCP.exe` side by side (`Hangar` and `HangarMCP` on macOS). Run `Hangar.exe` to start the tray host. On macOS, building needs Xcode's command line tools.

Before pushing: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.

## Releases and updates

A release is tagged `vX.Y.Z` on GitHub and carries three assets: `Hangar-X.Y.Z-windows-x64.zip`, with `Hangar.exe`, `HangarMCP.exe` and `hangar-sync.exe` at its root (release builds, the C runtime linked in) and their licenses; `Hangar-X.Y.Z-macos.zip`, with `Hangar.app` (universal, signed ad hoc), whose `Contents/MacOS` holds `Hangar`, `HangarMCP` and `hangar-sync`; and `SHA256SUMS.txt` with both zips' SHA-256 (`<hex>  <zip name>`, one line each). Hangar checks the releases at start and every 6 hours; when a newer one is out, a button at the bottom of the sidebar opens its notes and Restart to update. Updating swaps the three exes in place on Windows (running ones are renamed aside, so agents' HangarMCP sessions keep running), replaces the whole `Hangar.app` on macOS, and restarts the host. Settings > About has Check for updates and Beta updates, which also offers pre-releases. To make the files, run the Release ZIP workflow on `main` (`gh workflow run release.yml`) and download its two artifacts, joining their `SHA256SUMS.txt` lines into one file: it builds, packages (`package.ps1`, `package-macos.sh`) and tests them (`tests/check_bundle.py`, `tests/check_bundle_macos.py`), and publishes nothing. It is the only place macOS is built, and there it only builds and checks the app, as macOS runners cost ten times as much (the lint and tests run on Windows); it runs on pull requests that change packaging, and `gh workflow run release.yml --ref <branch> -f macos_only=true` checks a branch on macOS alone. To test, point `HANGAR_UPDATE_FEED` at a local JSON file shaped like GitHub's releases list, its assets' `browser_download_url` being local paths.

## Data

Everything lives in `%LOCALAPPDATA%\Hangar` (`~/Library/Application Support/Hangar` on macOS), or `HANGAR_DATA_DIR` when set:

- `settings.json` - app settings.
- `logs/hangar.log` - starts, exits and their reason, panics and crashes (faults on Windows only) of the host and the window (rolled to `hangar.old.log` past 1 MB); `logs/hangar.live` marks a running host, so the next start can tell the last one did not exit cleanly. Settings > About > Logs opens the folder.
- `logs/telemetry.log` - every daily count, usage event and crash report sent, with when (see the [privacy policy](../PRIVACY.md)).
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
- `crates/app` - `Hangar.exe`. The tray host: `host.rs` (message loop, window process, notifications), `hub.rs` (keys and games, agent sessions and the places engine; answers HangarMCP), `sources.rs` (checks linked skills on GitHub), `gh.rs` (the GitHub CLI's token and sign-in, shared with the window), `tray.rs`, `instance.rs`, `platform_windows.rs` and `platform_macos.rs` (the main thread's loop and process helpers), `startup.rs` (start at sign-in), `updates.rs` (app updates), `log.rs` (the log, shared with the window). The window (`--window`): `window.rs`, `view.rs` (title bar, account menu, sidebar, shortcuts), `pages.rs` (routing and the setup pages), `overview.rs` (Overview, Inbox, Activity), `agent.rs` (an agent's page and diff sheet), `places.rs` (places, lanes and sync diagnostics), `forms.rs` (dialogs, the command palette), `imports.rs` (Add from GitHub and skill updates), `connect.rs` (Connect an agent: Claude Code and Codex through their CLIs), `menu.rs` (menus), `tips.rs` (tooltips), `update_view.rs` (the update popover, About's update rows, the unclean-exit banner), `ui.rs` (shared pieces), `theme.rs` (the solid palettes, and the ones derived from a backdrop). `ipc.rs` is the line protocol between them; `cli.rs` runs other tools' command lines for both.
- `crates/cloud` - Open Cloud calls made with stored keys, key introspection, the secrets in Credential Manager or the Keychain, and reading skills from GitHub (`github.rs`).
- `crates/control` - the control API between the host and HangarMCP: typed calls, the host's server, the client.
- `crates/mcp` - `HangarMCP.exe`, Hangar MCP: the stdio MCP server each agent session runs, with the app, a `hangar-sync serve` or on its own. `session.rs` finds or hosts the bridge port's owner, `tools.rs` lists and runs the tools, `studio.rs` the Studio tools and their replies, `check.rs` luau-lsp, `rpc.rs` the protocol and instructions.
- `crates/sync` - Hangar sync: loads a Rojo project into an instance tree, turns file changes into patches, builds place and model files and the sourcemap. See [sync.md](sync.md).
- `crates/server` - Hangar Sync's server, shared by the app, `hangar-sync` and Hangar MCP: the bridge port, sync per target, two-way writes, the bridge plugin (`bridge/`, with the Studio tools in `Tools.luau`) and the control API for one target.
- `crates/places` - the app's places and lanes around that server: tool servers (Rojo, Argon, custom), lanes and their changed files, hidden Studio windows (`studio_process.rs`, with macOS in `studio_process_macos.rs`; processes and ports in `procs.rs` and `procs_macos.rs`).
- `crates/cli` - `hangar-sync`, the standalone sync tool.
- `patches/` - GPUI's Windows backend with an idle fix, shared with Rojo Manager.
