# Hangar

Hangar is one full-screen place to run a Roblox game with coding agents. Each game gets a workspace with its places, Studio windows, rules and skills, and Open Cloud keys are shared across games, and you watch and steer the agents working on it. It is not a chat app: agents run in your own tools (Codex, Claude Code and others) and connect to Hangar over MCP.

Windows first, macOS later. Written in Rust with a native GPUI window.

## What it does

- **Agents.** Every agent session gets a page: its task, what it did (files changed and synced, DataStore reads, playtests), and anything waiting on you. End a session to revoke its tools and close its Studio and lane.
- **Keys and rules.** Hangar holds your Open Cloud keys for the whole account; one key can reach many games, and agents never see one. Secrets live in Windows Credential Manager. Paste a key and Hangar asks Roblox for its name, owner, expiry, scopes and the experiences it reaches. Each game sets its own rules per action (read or write DataStores, publish, run Luau, upload assets, edit products), separately for its live and test experience: Allow, Ask or Deny. When an agent acts, Hangar picks a key that reaches the experience and follows the game's rule. Ask puts an approval in your Inbox; you can allow once or for the rest of that session.
- **Places and Studio.** Places sync from files. Lanes are copies of a place that agents work in side by side, each with its own Studio, hidden unless you show it. Agents get Studio tools from Hangar, or from an outside Studio MCP for jobs Hangar doesn't cover yet.
- **Skills.** General skills go to every agent; role skills (UI, Data, Building, ...) go to agents working in that role. They live in the game's repo as `.hangar/skills/*.md` (a small front matter with `name`, `summary` and an optional `role`, then the instructions), so they are versioned with the game. Set the game's folder on its Game page.

## Status

Early. The first launch seeds a made-up demo account (About > Reset demo data brings it back). Keys, workspaces, places, rules, skills and agent tasks can be added, edited and removed, and every change is saved. The MCP server, control API, places engine and Open Cloud calls are built as crates but not yet wired into the app. Next:

1. A tray host that owns everything, with the window as a separate process.
2. Real agent sessions over MCP, gated by the rules, with places, Studio and Open Cloud behind them.
3. Accounts (Clerk) and opt-in analytics (PostHog).
4. More settings.

## Building

```
cargo run -p hangar
```

Before pushing: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.

## Data

Everything lives in `%LOCALAPPDATA%\Hangar`, or `HANGAR_DATA_DIR` when set:

- `settings.json` - app settings.
- `account.json` - keys (never their secrets) and workspaces: name, experiences, game folder, rules, places, Studio tools.
- `sessions/<id>.jsonl` - one file per agent: a header line, then one line per event. It is the agent's activity history and audit log.
- `demo/` - the demo games' folders, with their skills.

## Layout

- `crates/core` - the model: the account's keys, workspaces with their experiences and rules, agents and approvals. `store.rs` saves and loads it, `skills.rs` reads and writes skill files, `settings.rs` holds app settings, `demo.rs` the demo account.
- `crates/app` - `Hangar.exe`, the GPUI window: `view.rs` (title bar, account menu, sidebar, shortcuts), `pages.rs` (each page), `forms.rs` (dialogs, the command palette, menus), `ui.rs` (shared pieces), `theme.rs` (the Obsidian and Graphite palettes).
- `crates/cloud` - Open Cloud calls made with stored keys, key introspection, and the secrets in Credential Manager.
- `crates/control` - the control API between the host and HangarMCP: typed calls, the host's server, the client.
- `crates/mcp` - `HangarMCP.exe`, the stdio MCP server each agent session runs.
- `crates/places` - Rojo servers, lanes as git worktrees, hidden Studio windows and the Studio bridge.
- `patches/` - GPUI's Windows backend with an idle fix, shared with Rojo Manager.
