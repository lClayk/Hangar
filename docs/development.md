# Developing Hangar

## Build and check

```
cargo build    # Hangar and HangarMCP side by side; run Hangar to start the tray host
```

macOS needs Xcode's command line tools. Before pushing:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Testing

| Variable | Does |
| --- | --- |
| `HANGAR_DATA_DIR` | Use another data folder. Never touches the Run key or LaunchAgent. |
| `HANGAR_DEMO=1` | A fresh data folder with made-up games, keys and agents, for screenshots. |
| `HANGAR_RUN_KEY` | A scratch HKCU key to test Start with Windows against. |
| `HANGAR_UPDATE_FEED` | A local JSON file shaped like GitHub's releases list, to test updates. |
| `Hangar --quit` | Quits the running Hangar. Exit 0 quit, 1 none running, 2 still running after 30 s. |

## Releases

- A release is tagged `vX.Y.Z` with `Hangar-X.Y.Z-windows-x64.zip`, `Hangar-X.Y.Z-macos.zip` (universal `Hangar.app`, signed ad hoc) and `SHA256SUMS.txt`.
- It also carries `hangar-sync` alone, for CI and Rojo users without the app: `hangar-sync-X.Y.Z-<os>-<arch>.zip` for `windows-x86_64`, `macos-aarch64`, `macos-x86_64` and `linux-x86_64`, each with the executable at its root, named as Rojo names its downloads. Rokit takes them on Linux and macOS (`rokit add lClayk/Hangar hangar-sync`). On Windows it picks the app's zip instead, since it prefers the asset whose name is closest to the repository's, so download the zip there.
- `gh workflow run release.yml` on `main` builds, packages and checks every zip as artifacts. It publishes nothing. Join the three `SHA256SUMS.txt` files into one.
- macOS is only built there, and only built and checked (macOS runners cost 10x; lint and tests run on Windows). `-f macos_only=true --ref <branch>` checks a branch on macOS alone.
- Hangar checks for releases at start and every 6 hours unless Automatic update checks is off (Settings > About), and Beta updates also offers pre-releases. Updating swaps the exes in place on Windows (running ones are renamed aside) or replaces `Hangar.app`, then restarts the host.

## Data

`%LOCALAPPDATA%\Hangar`, `~/Library/Application Support/Hangar` on macOS, or `HANGAR_DATA_DIR`:

| File | Holds |
| --- | --- |
| `settings.json` | App settings. |
| `account.json` | Keys (never their secrets) and games: experiences, folder, rules, places; the default rules. |
| `sessions/<id>.jsonl` | One file per agent: its activity history and audit log. |
| `journal/` | Files two-way sync overwrote or deleted, newest 200 batches per place or lane, up to 1 GB. |
| `renders/` | The newest 20 renders. |
| `luau-lsp/` | Roblox type definitions (refreshed weekly) and sourcemaps. |
| `docs/` | Roblox engine reference pages agents looked up (refreshed weekly). |
| `bridge.json` | The installed Studio plugin's version and build. |
| `control.json` | The running app's control API (port, token, bridge port). |
| `logs/hangar.log` | Starts, exits, panics and crashes; `hangar.live` marks a running host. |
| `logs/telemetry.log` | Every event sent (see the [privacy policy](../PRIVACY.md)). |
| `telemetry.json`, `count.json`, `warned.json` | Telemetry install ID, active install counting, key expiry warnings shown. |

## Layout

| Crate | Holds |
| --- | --- |
| `crates/core` | The model: keys, games, rules, agents, approvals, settings, skills. `command.rs` is every change the window can ask for. |
| `crates/app` | `Hangar`: the tray host (`host.rs`, `hub.rs`) and the GPUI window (`--window`, `view.rs`, `pages.rs`, `places.rs`). `ipc.rs` connects them. |
| `crates/cloud` | Open Cloud calls, key introspection, Credential Manager and Keychain, skills from GitHub. |
| `crates/control` | The control API between the host and HangarMCP. |
| `crates/mcp` | `HangarMCP`, the stdio MCP server each agent runs. |
| `crates/sync` | The sync engine: Rojo projects to instance trees, patches, place files, sourcemaps. |
| `crates/server` | Hangar Sync's server and the Studio plugin (`bridge/`), shared by the app, `hangar-sync` and HangarMCP. |
| `crates/places` | Places and lanes: tool servers, hidden Studio windows. |
| `crates/cli` | `hangar-sync`. |
| `patches/` | GPUI's Windows backend with an idle fix. |

How the sync engine and its Studio protocol work is in [sync.md](sync.md).
