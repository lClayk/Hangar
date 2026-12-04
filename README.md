# Hangar

Hangar is a desktop app for running a Roblox game with coding agents. Your agents keep running in their own tools, such as Claude Code or Codex, and connect to Hangar over MCP. Hangar gives them Studio, your places and Open Cloud, and shows you everything they do.

For Windows 10 or 11 (x64) and macOS 11 or later. Written in Rust with a native GPUI window.

## What it does

- **Watch your agents.** Each agent session appears the moment it connects. You see the files it changed, its Studio edits (with revert), Studio's Output, its playtests and anything waiting on you.
- **Sync places with Studio.** Hangar syncs Rojo projects as they are, both ways: file edits reach Studio and Studio edits come back as files. Places can use Rojo, Argon or a custom command instead.
- **Give agents Studio.** Agents read and change the place, run Luau, render, and playtest, with every edit to a synced instance written back to its file. An agent working in the game folder uses your open Studio. Agents in their own git worktree get a hidden Studio each, so they can work in parallel.
- **Keep keys safe.** Your Open Cloud keys stay in Hangar, stored in Windows Credential Manager or the macOS Keychain. Agents never see them. Each game sets Allow, Ask or Deny per action, separately for its live and test experience, and Ask puts an approval in your Inbox.
- **Share skills.** A game's agent instructions live in its repo's `.agents/skills`, and Hangar hands them to every agent working on that game. Skills can come from GitHub and update from there.

## Install

Download the latest release from [GitHub Releases](https://github.com/lClayk/Hangar/releases).

- **Windows:** extract `Hangar-X.Y.Z-windows-x64.zip` anywhere and run `Hangar.exe`. Nothing to install, and no admin rights needed.
- **macOS:** open `Hangar-X.Y.Z-macos.zip` and move `Hangar.app` to Applications. The app isn't notarized yet, so the first time macOS blocks it, open System Settings > Privacy & Security and click Open Anyway.

The first launch walks you through setup: a theme, connecting Claude Code or Codex, the Studio plugin, your first game, and what Hangar may send. Hangar then lives in the tray (the menu bar on macOS) and updates itself.

## Connect an agent

Settings > Agents adds Hangar to Claude Code or Codex for you, or copies the command to add it anywhere else. An agent belongs to the game whose folder it works in, so set each game's folder on its Game page.

## Without the app

The sync and the MCP server also run on their own, on Windows, macOS and Linux:

```
cargo build -p hangar-sync-cli --release   # hangar-sync: sync a Rojo project with Studio
cargo build -p hangar-mcp --release        # HangarMCP: Studio tools for any MCP client
```

`hangar-sync plugin install`, then `hangar-sync serve MyGame`, and click Connect in Studio's Hangar plugin. See the [guide](docs/guide.md#without-the-app) for more.

## Docs

- [Guide](docs/guide.md): everything Hangar does, in detail.
- [Development](docs/development.md): building, releases, data files and the code layout.
- [Hangar Sync](docs/sync.md): how the sync engine works.
- [Privacy](PRIVACY.md): no accounts, no sign-in. Hangar sends no usage data until you finish setup, and then only what you turn on there. It checks GitHub for updates.
- [Impressum](https://mein.online-impressum.de/clayk/)

## License

Hangar is open source under the [GNU General Public License v3.0](LICENSE). You can use it for anything, including making games you sell, and change and share it, as long as anything you distribute that's built on it stays under the GPL with its source.

Hangar is free and comes without warranty. Where German law applies, liability for intent, gross negligence and injury to life, body or health is not excluded.

Under section 7 of the GPL, the license grants no rights to the name "Hangar" or its logo, and modified versions you distribute must use a different name. Third-party parts keep their own licenses: `patches/` (see the license files there) and the Inter font (`crates/app/assets/fonts/Inter-LICENSE.txt`).

Roblox and Roblox Studio are trademarks of Roblox Corporation. Hangar is not affiliated with, endorsed or sponsored by Roblox Corporation.
