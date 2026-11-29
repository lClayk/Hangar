# Hangar

Hangar is one full-screen place to run a Roblox game with coding agents. Each game gets a workspace with its places, Studio windows, rules and skills, and Open Cloud keys are shared across games, and you watch and steer the agents working on it. It is not a chat app: agents run in your own tools (Codex, Claude Code and others) and connect to Hangar over MCP.

Windows first, macOS later. Written in Rust with a native GPUI window.

## What it does

- **Agents.** Every agent session gets a page: its task, what it did (files changed and synced, DataStore reads, playtests), and anything waiting on you. End a session to revoke its tools and close its Studio and lane.
- **Keys and rules.** Hangar holds your Open Cloud keys for the whole account; one key can reach many games, and agents never see one. Each game sets its own rules per action (read or write DataStores, publish, run Luau, upload assets, edit products), separately for its live and test experience: Allow, Ask or Deny. When an agent acts, Hangar picks a key that reaches the experience and follows the game's rule. Ask puts an approval in your Inbox; you can allow once or for the rest of that session.
- **Places and Studio.** Places sync from files. Lanes are copies of a place that agents work in side by side, each with its own Studio, hidden unless you show it. Agents get Studio tools from Hangar, or from an outside Studio MCP for jobs Hangar doesn't cover yet.
- **Skills.** General skills go to every agent; role skills (UI, Data, Building, ...) go to agents working in that role.

## Status

Early. The window and the model are in place and run on made-up demo workspaces. Everything in the window works against them in memory: keys, workspaces, places, skills and agent tasks can be added, edited and removed, and Ctrl K searches all of it. Nothing but settings is saved yet. Next:

1. Hangar's MCP server and a control API in the app, so real agents show up and ask for approvals.
2. Places and Rojo sync, lanes, and hidden Studio windows (carried over from Rojo Manager).
3. Open Cloud calls made with stored keys, an audit log, and expiry warnings.
4. Accounts (Clerk) and opt-in analytics (PostHog).
5. More settings.

## Building

```
cargo run -p hangar
```

Before pushing: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.

## Layout

- `crates/core` - the model: the account's keys, workspaces with their experiences and rules, agents and approvals. `settings.rs` holds app settings (appearance, agents, keys, notifications, privacy), saved to `%LOCALAPPDATA%\Hangar\settings.json`, or `HANGAR_DATA_DIR`. `demo.rs` holds the demo workspaces.
- `crates/app` - `Hangar.exe`, the GPUI window: `view.rs` (title bar, account menu, sidebar, shortcuts), `pages.rs` (each page), `forms.rs` (dialogs, the command palette, menus), `ui.rs` (shared pieces), `theme.rs` (the Obsidian and Graphite palettes).
- `patches/` - GPUI's Windows backend with an idle fix, shared with Rojo Manager.
