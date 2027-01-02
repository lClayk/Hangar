# Hangar guide

Hangar is in beta. Report bugs on [GitHub Issues](https://github.com/lClayk/Hangar/issues). Attach `logs/hangar.log` (Settings > About > Logs), after removing place IDs, names and paths.

## Install

1. Download the ZIP from [Releases](https://github.com/lClayk/Hangar/releases).
2. Extract the whole ZIP. Running Hangar.exe from inside the ZIP doesn't work, and Hangar says so.
3. Run Hangar.exe from the extracted folder.

Hangar is new and unsigned, so Windows may show "Windows protected your PC". Click **More info**, then **Run anyway**. Antivirus may also flag it, since it is a new unsigned app that updates itself.

**macOS (unstable).** A macOS build is on Releases too. It has never run on a real Mac and may break. Windows is the supported platform.

## Setup

1. Launch Hangar.
2. Setup walks you through a theme, Claude Code and Codex, the Studio plugin, your first game (or importing Rojo Manager's projects), what Hangar may send and whether it starts with Windows. Settings > About > Setup runs it again.
3. Hangar then lives in the tray (the menu bar on macOS). Closing the window frees its memory; agents keep working. The tray's Sync menu starts and stops each place's sync, and a dot on its icon says a place's sync needs you (red) or an agent waits for approval (orange).

Start with Windows (Open at login on macOS) is only on if you leave it on in setup's last step. Settings > About changes it later.

## Agents

**Connect.** Settings > Agents adds Hangar to Claude Code or Codex, or copies the server as JSON for any other MCP client. With only their VS Code extension installed, it edits their config file (`~/.claude.json` or `~/.codex/config.toml`) the way their CLI would. Sessions already open load it once restarted. Claude Code gets it at user scope, so every Claude Code session, in any folder, carries Hangar's tools. Codex servers are always global. An agent belongs to the game whose folder it works in, or whose repo it is a worktree of, so set each game's folder on its Game page. An agent that starts in a Rojo project no game has yet adds it as a new game (its git repo, or else the folder), with the place folders New game would offer, each synced with the default tool (Argon where its toolchain file lists Argon). One that started elsewhere, such as in a scratch folder it made the project from, adds it with `places add_game` and the project's folder. An agent in any other folder works on a game by naming it: `game` on `lane open`, `task` or `places open` (`places` lists your games and their places). It then works as if from that game's folder, with its lanes, sync, tasks, Open Cloud and approvals: its file edits go to that folder, and the files its tools take (`instance save`, `sync build`, `cloud upload` and the rest) are in it, relative paths included. The files `instance save` and `load` and `profile` write or read themselves may also be in the folder it started in or the system's temp folder, where agents keep scratch files. So an orchestrator's subagents reach the game's lanes with no setup, each with its own `owner`. With one game in Hangar it needs no name: the first call that needs a game gets it. It works in one game at a time, and naming another switches once its lanes are closed and no other call on its connection is running. Until it names one it gets the Studio tools in a Studio connected to Hangar (see Lanes); once you set a game's folder there, its next call that needs the game moves it into that game. An agent in a game's folder that names another game is refused, since its files are elsewhere. When Hangar isn't running, an agent's Hangar MCP starts it in the tray, unless you quit it from the tray: then agents ask you to open it, and can wait until you do.

**Watch.** Each session appears when it connects, named after its tool and folder ("Claude Code in MyGame"). Its page shows:

- files it changed and synced
- Studio changes, with revert
- Studio's Output, DataStore reads and playtests
- anything waiting on you

To copy Output, select lines: drag or Shift+click for a range, Ctrl+click to add or remove one. The copy button and Ctrl+C copy the selected lines the Warn or Err filter shows, or every shown line when none is selected.

An agent shows up once it names its work with the `task` tool, or asks you to approve something; a session that only connects never lists. **End session** revokes its tools, closes its lane's Studio (your own Studio stays open) and tells the agent you ended it. A session goes on after its task finishes, so its Studio changes can still be reverted and the session ended from that task's page. The sidebar and Overview list only agents at work: one waiting on your approval, or the current task of a connected session that did something in the last hour. A finished task stays until its session starts the next one, goes quiet or disconnects. Everything else settles by itself, folded under **Earlier N** at the end of the sidebar's agents and unfolded while one of them is open. An agent comes back as soon as it works again. Their events stay in Activity.

**Guidance.** Agents start knowing the game's places, experiences, keys and rules. Settings > Advanced holds the instructions they get on connect; edit any block, or Reset it. An agent outside every game's folder learns how to name a game, or work in a connected Studio.

**Beyond Studio.** Agents can also:

- open a published place, a saved version, a temporary baseplate or a local place file in a visible Studio with `places open`
- start and stop a place's sync, as the tray does, except a Protected place's (`sync start`, `sync stop`)
- read a sync's whole log, Rojo's or Argon's output included (`sync log`)
- check whether the Studio plugin and Studio are installed, and install or update it or Hangar's Rojo plugin (`setup`)
- change Hangar itself: its settings, a game's page and rules, and its places (`app`, below)
- read the skills built into your Studio's Assistant beside the game's (`skill`)
- add a place to the game, or give a place a place ID or the game an experience it lacks (`places add`, `places link`). Each waits in your Inbox as an approval naming the game, place, IDs and live or test, unless you set Places and IDs to Allow (below); then it applies at once and shows in Activity. `places` never changes an ID already set; `app` does.

**Changing Hangar.** An agent can change what you can, for its own game and for the app's settings, when you ask it to. The window shows each change as it happens, and Activity keeps it. Settings > Agents > Agents may change sets Allow, Ask or Deny for each part:

| Part | Covers | At first |
| --- | --- | --- |
| Preferences and names | Theme, notifications, editor and other settings that are taste; a game's name, picture and workspace; a place's sync tool and switches; a stricter rule, or Protected on | Allow |
| Places and IDs | Adding a place; place IDs, experience IDs, folders and project files | Ask |
| Rules and safeguards | A looser rule, or Protected off; Refuse changed uploads off, full-screen recordings, another Studio MCP; usage data; the guidance agents read; a custom sync command; these four settings | Ask |
| Removing | A place, a game or a finished task | Ask |

A change that touches two parts takes the stricter one. A test experience usually has looser rules than live, and Hangar can't tell whose experience an ID is, so naming one also counts as Rules and safeguards while test is looser. So does another ID or sync tool on a Protected place.

Some things stay yours alone: keys, answering approvals, ending another agent's session, closing a Studio that isn't the agent's own, and installing an app update or restarting Hangar, which cuts off every agent.

An approval to change Hangar has no Allow for session: one allowed change never opens the door to the next.

## Places and sync

A place is a Rojo project folder, used as it is. A folder with several project files holds a place for each: New game offers them all, and Add place and Edit place pick the file. Place IDs are optional. Without one, or while the game has no universe for it, Studio opens a place built from the folder, which the place's card marks as Local build. A place ID saved for a game without that universe fills the universe in from Roblox. Editing a place never closes its Studio. Each place picks a sync tool, the default from Settings > Places. Add place suggests the tool a `rokit.toml`, `aftman.toml` or `foreman.toml` lists, and New game notes it. Places an agent adds take the default tool, except Argon where the toolchain lists it: Hangar sync reads Rojo projects unchanged, so a listed Rojo stays a suggestion. A Hangar place whose toolchain lists Rojo says so on its card, with Use Rojo to switch.

| Tool | What runs |
| --- | --- |
| **Hangar** (default) | Hangar's own two-way sync. No server process. |
| **Rojo**, **Argon** | That tool's server and its own Studio plugin. |
| **Custom** | Any command; `{project}` and `{port}` are filled in. |
| **None** | Nothing. |

**Hangar sync.** File edits reach Studio, and Studio edits come back as files. Files it overwrites are copied to the journal first. If Studio and the files disagree when a Studio connects, you pick which side wins. `sourcemap.json` stays current for luau-lsp, with every instance as `rojo sourcemap --include-non-scripts` writes it; turn off luau-lsp's `sourcemap.autogenerate` setting so the two do not overwrite each other.

**Rojo.** Rojo mode has no two-way sync, sync barrier or journal: Studio edits reach files only through Pull from Studio, and agents' tools answer unverified instead of waiting for Rojo to apply their edits. With the Rojo plugin from Settings > Agents, Rojo connects by itself and you approve its first sync in Hangar. Hangar restarts a crashed server, keeps the last 20 things Rojo removed that only existed in Studio (Backups), and Pull from Studio writes Studio back to files with `rojo syncback` (Rojo 7.7+).

**A place's menu** has Open in Studio, Install tools (`rokit install` and `wally install`), Import place (turns the open place into a new project) and these switches:

- **Two-way sync**: Studio edits come back as files. On by default.
- **Protected**: keeps files and agents out of the live place's Studio; agents get a lane. Off by default.
- **Playtest sync**: sends file edits into a running playtest. Running scripts keep their old code until restart. Turn it on first in Settings > Places > Advanced.
- **Lanes start from the published place**: lanes open a copy of the place as it is on Roblox, with their files served in (see Lanes). Shown for a place with a place ID. Off by default.

A place that syncs when Hangar quits or updates syncs again when it next starts, on the same port when it runs a server; one you stopped stays off. Its journal and Rojo's Backups stay in its menu while it does not sync.

**Tools.** Settings > Tools lists the tools in Rokit's global manifest with the version it pinned, and Rojo, Lune, Wally, Selene and StyLua while it lacks them. Install and Update run Rokit in a console, installing Rokit first when it is missing. A project's own `rokit.toml` pins stay as they are.

Defaults for new places are in Settings > Places. Click a place's sync status for diagnostics: each Studio's revision, file errors and the sync log. In Team Create, one Studio syncs and the others show who.

## Lanes

**File and baseplate previews.** Agents open a local file or a temporary baseplate with `places open`. A preview is a snapshot that doesn't sync; for live sync, they use a project lane. Each agent has one at a time: it picks the Studio number with `lane open` and closes it with `lane close`, without Studio's save prompt. One edited since it opened or was last saved stays open until the agent saves it (`lane save`) or closes it with `discard`. Changes made by `run_luau` don't count as edits, so an agent saves first to keep those. An agent whose connection restarted can pick its preview again from the same folder. Hangar can't close a Studio an agent launched itself, so agents do that only if you ask.

- **One agent:** an agent in the game folder uses your Studio of the place, like you would, whether or not its sync runs; file edits reach it only while it does. It opens the place in Studio when you have not, and when you have exactly one of the game's places open, its Studio tools go there without asking first. Agents there share it, and it stays open when they leave. A Protected place gives them a lane instead, and says so.
- **Several agents:** an agent in its own working copy, like a git worktree, gets a **lane**: its own Studio, synced from its copy. It opens shown unless the agent hides it; Settings > Agents > New Studio windows can force shown or hidden. Once it is open, an agent can show it to you (a sign-in, a permission), or hide it unless new ones always show, and one you showed or hid stays as you left it. A lane Studio still loading after 3 minutes stays open as it is, for you to look at; a hidden one is shown only when the agent opens the lane again with `hidden` false. Studio caps how many Studios run at once on a computer, and Roblox names no number: every Studio counts, yours, each lane's, and a multiplayer playtest's server and each of its clients, so agents working side by side share it. When Studio refuses a lane's Studio, Hangar closes it within seconds, unseen, and tells the agent how many run and what to close. Agents in the same folder share a lane and are told so; an agent can ask for a lane of its own instead, even in the game folder. Subagents sharing one agent's connection share its lane unless each passes an `owner` of its own, which gives each owner a lane; a call that names no owner says it ran in the connection's own lane. Before a lane's Studio closes, whoever closes it (an agent, you, idle close, a session ending, quitting Hangar), Hangar saves every instance there that no file holds, made by an agent's tools, its Luau or your hands, as models in `.hangar/unsaved/<time>` in the lane's folder: one model per parent, named after it, for you to insert there again. When Terrain changed (a Terrain tool was used, its cells changed, or anything repainted it), even where a file sets Terrain's properties (no file holds its voxels), the whole Terrain goes there too, as a TerrainRegion named SavedTerrain in `Terrain.rbxm`, or a large one in tiles (`Terrain 1.rbxm` and on, up to 100 MB in all); insert them into Workspace and run `for _, r in workspace:GetChildren() do if r.Name == "SavedTerrain" then local c = r:GetAttribute("Corner") workspace.Terrain:PasteRegion(r, Vector3int16.new(c.X, c.Y, c.Z), true) end end` to put it back where it was. To tell whether anything repainted it (an agent's Luau, the Command Bar, another plugin), Hangar fingerprints Terrain in the background once the Studio connects and compares at close, so Luau that only reads Terrain saves nothing. Luau, an edit or a close that comes before the fingerprint is ready (a moment on a large map) counts Terrain as changed. When the lane's newest save already holds Terrain as it is now, it is not saved again, and the reply says where it is. A Terrain cleared of every cell has nothing to save, which Hangar says. Hangar says what it saved in the reply or a notice and in the agents' activity. The Studio closes only when every edit made there since it opened is accounted for: written to a file by two-way sync, saved this way, or overwritten by Hangar's own write from the files. Anything else keeps it open, and Hangar names the first such edit. A service's own property or attribute changed in the lane's Studio can't be saved (Studio can't copy a service): set that value on the service in the project file (`$properties`, `$attributes`) or its `init.meta.json` so it syncs, or close with `discard` to let it go. A service property changed only in the files is never an edit. An edit to a synced instance that two-way sync didn't write (Hangar refused it and says why, two-way sync was off, or Hangar didn't answer when it was sent) keeps the Studio open the same way, until the files hold its value: Hangar checks each such edit against the files as the lane closes. Turning two-way sync back on sends the edits made while it was off. A lane started from the published place watches that place's own instances: once one is edited, its Studio stays open on close and Hangar says what changed, as no model holds that edit. Keep such work with `instance save` of the changed instances or a copy with File > Save to File As, and bring it into the place in its own Studio; never publish from a lane's Studio, which holds the agent's working copy. A bridge updated while a lane was open did not watch it from the start, so Hangar cannot tell whether every edit there is accounted for, and the Studio stays open the same way. Ctrl+S only saves Hangar's copy of the place, which the next `lane open` builds again. When Hangar cannot save (an older Hangar bridge, Studio not answering, a Studio whose bridge has not answered since it opened shown or since Hangar restarted, a bridge updated while the Studio was open that lost its record of what it opened with, models over 22 MB, or Terrain over 100 MB), the Studio stays open and Hangar says why, and a hidden one no session holds any more, or one idle close could not close, is shown (unless only the bridge update would tell, which leaves it hidden); idle close tries again once an edit is written either way, its bridge reconnects or someone uses it; close it in Studio to let that work go, or an agent closes the lane with `discard` on purpose. A lane synced with Rojo or Argon, or not synced, closes by the same rule: as it closes, Hangar reads its files with that tool's rules, saves what no file holds there, and keeps it open for an edit the files don't hold. Rojo writes no Studio edit back, so Pull that edit or make it in the files; Argon's two-way sync clears one once it writes it. A lane a custom command syncs, whose files Hangar can't read, closes once a copy of its whole place is saved the same way, or saving nothing, which Hangar says, with `discard`; while its Studio doesn't answer, it stays open. A lane's journal and Rojo's Backups outlive it, in the data folder's `journal` and `backups` folders; when its journal keeps a file two-way sync deleted, which may be the only copy, the close reply or a notice says where.
- **Any open Studio:** an agent can also work in a Studio you opened yourself, such as a baseplate or a place file, by its number in `sync status`. Nothing syncs into it.
- **Outside a game:** until it names a game (see Connect), an agent whose folder is in no game works in a Studio connected to Hangar: every Studio with the plugin connects while Hangar runs, synced or not. With one connected, its tools use it; with several, they list each by number, place name, place ID and whether it is yours or a lane, and the agent picks one with `lane open`. It stays there until that Studio closes. A Protected place's Studio stays off limits. In a Studio of one of your games, it joins that game while it works there: it shows under the game with what it does, and you can revert its Studio changes. Subagents sharing its connection work in that one game until its lanes there close.

Lanes show under their place on the Places page, with their changed files. While any Studio is open, the Studios button in the title bar counts them and how many are hidden. It lists every lane Studio to show, hide or close, then your own Studios with their place and whether it syncs, each with Close; it hides only those Hangar opened. Close on a Studio you opened yourself works as its own close button does: Studio comes to the front and asks to save anything unsaved. The tray lists the hidden lanes too. An agent that comes back after Hangar restarts gets its lanes back while their Studios are still open, lanes of its own and its owners' included, and your Studio back; lane Studios no agent claims within two minutes close. Quitting Hangar closes the lane Studios it opened and shows any Studio it hid. When Windows shuts down or signs you out, Hangar does the same, as far as Windows gives it time: a large Studio, or one that hangs, may not be saved. One on a desktop of its own (Labs) can't be shown, so it closes too. Either way a lane's Studio saves what no file holds first, as above. So does a place's own Studio Hangar opened on a place file it built, whatever syncs it, when you close it in the Studios list or its place is removed. One on a published place, or on a place file a custom command syncs, is asked to close as its own close button does (shown first if hidden), so Studio asks to save anything unsaved: Hangar can't save a published place's own edits, nor read a command's files. Saving that place file keeps only Hangar's copy, which the next open builds again from the files. An edit made while Hangar saves isn't lost: just before the Studio ends, Hangar asks it again and saves anew when something changed, and after three tries it stays open and says so.

A lane's Studio is built from the files alone, so anything kept only in the published place, such as a map, is missing there. For a place that keeps much of its content only on Roblox, turn on **Lanes start from the published place** in its menu. Each lane Studio then opens a copy of the published place, its latest version downloaded with Open Cloud, with the lane's files served in the way Rojo serves into an open place: what the files own becomes what the files hold, and the rest (the map, terrain, lighting, UI built in Studio, children of project nodes with `$ignoreUnknownInstances`) stays as it is on Roblox. Instances the files name stay the same instances, so references to them still hold, and a project node with `$ignoreUnknownInstances` also keeps the properties the files do not set, and its attributes and tags unless the files set some, there and as the files change later. The lane connects with nothing to resolve. The copy is a local file that each lane open builds again, so saving in that Studio keeps nothing past the next open (closing such a lane says how to keep its edits, see above). Hangar never publishes a lane, and a lane's playtests still have no DataStores. The download takes a key with the `legacy-asset:manage` scope; without one, or when Roblox refuses, the lane does not open and says why.

**Labs (beta, Windows).** A Studio an agent opens hidden can still flash up and take your focus while it starts. Turn on Open hidden Studios on their own desktop in Settings > Labs and new ones never do, nor move your cursor; renders and playtests work there as before. Windows can't move a window to another desktop, so Show opens that Studio again on yours, which takes as long as opening it did and ends a playtest there. While one runs, Hangar asks you first, and an agent has to stop it first. Hangar saves what no file holds, as above, then puts it back in the new Studio: instances and what they refer to, Terrain and where the camera was. It says so when some could not go back; the saved copy has it all. When Terrain goes back, the new Studio shows once it has, or after 45 seconds when it is still loading or waits for you, such as to sign in; then its Terrain stays as it opened, and the saved one is yours to put back. Agents' calls wait up to 15 seconds for that, then fail without running. An edit it can't save that way is not put back; a copy of the whole place goes under `place` in the same folder: a model of each service's children, the services' own properties in `properties.json` (with their attributes and tags in `services.json`), and Terrain and Workspace's Cameras when Hangar could not save them on their own. Edits to a Camera right under Workspace that was there when the place opened are in no copy. When Hangar can't save everything (Studio hangs, or can't copy something), that Studio stays open and says why; Close then asks whether to end it and lose the rest. A lane a custom command syncs doesn't go on that desktop, as Hangar can't tell what lives only there. A Studio you hide while it is open shows again at once, as without this setting.

Playtests in a hidden Studio never grab your cursor. Keep your cursor in Settings > Agents sets whether agents may ask for the same in a shown Studio. On Windows, hidden Studios are muted until shown; Mute hidden Studios in Settings > Agents turns that off.

Studio draws at full speed whether or not anyone sees it, which costs most of a processor core for each one. So on Windows a lane's hidden Studio rests once nothing was asked of it for 30 seconds, or 5 minutes after Luau ran there: it then takes about a twentieth of a core. The next tool call, file change or Show wakes it first. It never rests while a playtest or a command runs, nor where Rojo, Argon or a custom command syncs, whose plugins hear of changes without Hangar. Other tools and plugins working in a resting Studio run slowly, as Hangar can't see them. Rest every hidden Studio in Settings > Labs lets your other hidden Studios rest too; it is off because one in Team Create may lose its connection.

## Keys and rules

Paste an Open Cloud key and Hangar reads its expiry, scopes and the experiences it reaches, and names its owner (@user or group) and those experiences. Secrets are stored in Windows Credential Manager or the macOS Keychain. Agents never see them. When a key reaches experiences that aren't a game yet, Keys offers to link them to the current game while it lacks a live or test experience, or else to add them as games.

Each game sets a rule per action, separately for live and test:

| Action | Covers |
| --- | --- |
| Read DataStores | Stores, entries, an entry's revisions, ordered data stores, MemoryStore sorted maps |
| Write DataStores | Writing, incrementing and deleting entries, ordered ones included; deleting and undeleting a whole store, and the daily snapshot; MemoryStore sorted maps and queues, and flushing them all |
| Publish places | Building a place from its folder alone and publishing it, and restarting servers that run an older version |
| Execute Luau | Luau in the place on Roblox's servers |
| Manage assets | New assets from files, owned by the key's user or group unless the agent names a group; a model's new version, renaming, rolling back, archiving and restoring; reading an asset and its versions; letting the experience use an asset |
| Read products and settings | Developer products, game passes, badges, the experience's and its places' settings, a place's version history, the names of its secrets, bans and the ban log |
| Edit products, passes and badges | Creating and changing products and passes, prices and icons included; a badge's name, description and whether it can be earned |
| Edit settings and secrets | Name, description, devices, voice chat, private servers, social links, server size; the secrets servers read with `HttpService:GetSecret` |
| Message live servers | MessagingService messages |
| Ban players | Banning a player from the experience, for a time or until lifted, and lifting a ban |

Each rule is one of:

- **Allow**: the agent goes ahead.
- **Ask**: an approval waits in your Inbox. Allow once or for the session.
- **Deny**: refused.

**Default rules** hold for every game, new ones too: open them from a game's Rules page or Settings > Agents. A rule you set on a game's Rules page is that game's own, shown by Use default beside it, which goes back to the default. It stays the game's own when the default changes. Presets sets many at once, on either page: Allow everything, Ask on live and allow on test, Read-only live, or Lock down live.

To begin with, the defaults allow everything on test. On live they allow reading DataStores, products and settings, and ask for the rest, running Luau included. Rules saved before an action existed start it at these defaults. Agents act on the test experience unless they name live. On a game with only a live experience, they must name it for anything but reads and assets, and for letting it use an asset.

Rules cover Open Cloud only. In the place's own Studio, an agent's Luau and playtests run without them, with whatever access Studio has, DataStores included when Studio's API access is on. Protected keeps agents out of that Studio: they get a lane instead. While a live place isn't Protected, the Rules page says so, with a link to its switch.

A publish replaces the whole place with what its files hold, so anything kept only in the published place (a map, terrain, lighting) is removed. Agents must say the files hold everything (`replace`), the approval says what gets replaced, and a protected place's live version is never published. Roblox also skips unions, SurfaceAppearance and Editable instances in such a publish; publish those from Studio. Publishing takes a key with the `universe-places:write` scope.

A DataStore write's approval shows the entry's current value beside the new one, read when the agent asks if the key Hangar uses can read entries. A delete goes through even if the entry changed since the agent read it, since Roblox's delete takes no etag, and its approval says so.

Letting an experience use an asset (`grant_asset`) is for good: Roblox never takes a grant to an experience back, and the approval says so. It works for assets the key's owner may share, such as a group's audio in a game the group doesn't own. A secret's value goes from the agent to Roblox sealed to the experience's own key, so only Roblox can open it; Hangar never shows it in an approval or the activity, and Roblox never sends it back. Badges are read from Roblox's public API, so listing them takes no scope; Hangar doesn't create badges, since a badge past the daily free ones costs Robux.

Allowed actions run in Hangar's background, so a long Luau script or upload never outlasts an agent's tool call: the agent waits for the result instead of asking again.

When several keys reach an experience, Hangar picks, per call, a key with the scopes that call needs there, preferring the one that expires last. A key whose scopes cover every experience also reaches games added later, and a key with only the asset scope uploads for every game. When Roblox refuses a key, Hangar checks it with Roblox again, so a scope or experience added in Creator Hub counts from the next call. Hangar warns when it has not used a key for 50 days, since Roblox expires keys unused for 60. Rules shows that key under each rule, "+N" for other keys (hover to compare them), and "No key" in orange when nothing can do an action you allow. Agents are told the same gaps.

## Workspaces

The title bar's switcher picks a workspace, a group of games, or All games:

- Overview, Inbox and Activity cover every game in it, each row named by its game. Approvals from all of them land in one Inbox.
- Places lists every game's places, so you can start and stop their syncs from one page.
- The sidebar lists its agents and its games. Drag a game to reorder them. A dot shows a game with an agent running (yellow) or waiting on you (orange).
- Clicking a game opens its pages (Game, Places, Rules, Skills). Its Game page holds the setup checklist and its Workspace field.

New workspace and Edit workspace in the switcher pick the games; a game's Workspace field does the same one game at a time. To pick one game at a time instead, set Settings > Appearance > Switch between to Games.

## Studio tools

Hangar MCP gives agents Studio itself:

| Tool | Does |
| --- | --- |
| `tree`, `search`, `inspect` | Look around. Synced instances name their file; `tree` marks a script that is not Enabled `(disabled)` and a GUI a player cannot see `(hidden)`. Search finds instances by a property's value too (text that contains it, or a value as `inspect` shows it), and matches source as exact text, any case, or a Lua pattern; with `files` it lists up to 1000 matching scripts with how many lines match. `inspect game` shows the place's IDs and main settings. |
| `instance` | Create, change, move and delete, in one undo step. Save instances to an .rbxm or .rbxmx file (up to about 22 MB), or load one (up to 32 MB), several in one call. A change refuses a name siblings share; `Door[2]` picks one. A `/` in a name is written `\/` in a path. |
| `script` | Read and edit scripts: whole, by text, by lines (replace, insert, delete), or find and replace across every script. An edit can name the version it read, and is refused if the script changed since; any edit is refused if the script changed while it was made. A script whose file is outside the agent's folder, such as another game's, is never changed. |
| `run_luau` | Run Luau in Edit mode, a playtest's server or one of its clients, with plugin permissions or among the game's own scripts (their required modules, as they are now). Code still running after its `timeout` (60 seconds by default, 600 at most) is stopped, in a client too. Code that never yields freezes Studio for as long as it runs, so longer work starts with `task.spawn` and is read in later calls; what such a thread prints after the call returned goes to Studio's Output, where `studio_output` reads it. An error shows the stack through the agent's own functions and modules. |
| `playtest` | The server only, solo, or 2 to 8 clients. `run` and `start` wait for the players to load; `run` then runs code in the server and each client (with `game`, among the game's own scripts, so `require` reaches its modules), and returns the results, what the playtest ended with and Output. Also stop, status, add players, make a client leave, test args and an end value, and device and network simulation. A playtest you start in Studio works with the tools too. |
| `input` | Keys, typing, mouse clicks, moves and scrolls at positions in a client's render or at the middle of a GUI element by its path (refused while it, an ancestor or its ScreenGui is not showing), and walking its character by holding W, A, S and D, all through Roblox's virtual input. A client that draws no frames (its Studio hidden after a playtest, or minimized) would ignore input, so `input` refuses there and says to show the Studio. Roblox keeps Escape, and the number keys while the default Backpack hotbar is on, for its own UI. |
| `render` | An image of the viewport: in Edit mode a part, a model, a folder of parts, a GUI or the camera; in a playtest, what a player sees. PNG or JPEG, and one image per simulated device, or a storyboard: evenly spaced frames over up to 30 seconds in one image, to show motion. On Windows, an MP4 video with sound: up to 30 seconds in one call, or up to 2 minutes from `record start` to `record stop` while the agent clicks, plays or runs code, and a new storyboard of any span of a saved video. A Studio that stopped drawing is an error rather than an old frame, and a still Studio cannot capture comes from its window when that is shown. The reply says whether Studio had the latest file edits. |
| `profile` | The script profiler in a playtest's server or client, memory by tag, Scene Analysis, and MicroProfiler captures: frame times and the scopes taking the most time, recorded in Studio, a playtest's server or a client, or read from a saved capture or a `.gprx` dump. |
| `breakpoint` | Breakpoints and logpoints through Studio's debugger. A breakpoint pauses the playtest only when asked to. One on a line without code goes on the next line that has some, and the reply says so. |
| `asset` | Search the Creator Store, read an asset's details, see its thumbnail, look inside it (its most common classes and every script, however deep), insert it, or generate a model from a prompt. |
| `studio_output` | New Output lines since the last read, marked edit, server or client once a playtest prints, or only errors or warnings. Warnings and errors are kept longer, so a game that prints a lot never hides its first errors. Lines your other Studio plugins print are left out and counted; `plugins` shows them. `contains` searches the lines for some text without moving where the next read starts. |
| `lane save` | Save the place in the agent's Studio as File > Save does, through Roblox's built-in Studio MCP: a place from Roblox as a new version in its version history, never published, or a place file back to its file. With Hangar sync it saves once that Studio has the latest file edits, and refuses when it can't get them; with Rojo, Argon or a custom command it saves and says the file edits are unverified. It saves only when Hangar sees one Studio with that place and Roblox's list has exactly one match: a place from Roblox by its place and experience IDs, a place file by the file the list names, or by its name when Roblox lists that place by name alone, as it does for a local place, and lists that name once. Neither list can tell two copies apart, so every Studio that joined Roblox's Studio MCP must also run Hangar's bridge, which Hangar checks by process: a copy only Roblox's list sees could be the match. Otherwise it refuses and names what to close. Turn it on once in Studio: Assistant, its ... menu > Manage MCP Servers > Enable Studio as MCP server. A lane's place is built again from the files on every open, so a lane has nothing to save, and a place never saved needs one save by hand first. |
| `docs` | Roblox's engine reference for a class, datatype, enum, library, global or one member, fetched from Roblox's docs and kept a week in the data folder. A name it lacks gets the closest ones it has, typos included. `docs cloud` explains each `cloud` action, so the cloud tool's own description stays short. |
| `check` | Type check with luau-lsp. Listed only when luau-lsp runs in the agent's folder: installed on PATH, or named in the project's `rokit.toml`. |

A change to a synced instance is written to its file. In a Rojo or Argon place the tools name each instance's file too, and `script` edits the Luau file; other changes stay in Studio until that tool's next sync. Every tool waits until Studio has the agent's latest edits; while sync cannot finish (a choice waits in the widget, a patch failed), changes are refused and the tools that only look still answer, with a note.

A call stops waiting on Studio at its time limit. When Studio was still running it (a script that never yields holds Studio until it ends), the error names the command, and `wait` with that `command` collects Studio's answer once it comes, so an agent can see whether its change went in before trying again. Hangar keeps that answer 5 minutes.

`render` shows the Studio the agent works in: its lane's Studio, or in the game folder the place's own Studio, yours. In Edit mode it captures that Studio's viewport; with `context client` it captures a playtest client's screen (in a multiplayer test, `player` picks whose), and that client's input then takes positions in the image. A multiplayer test's clients run in Studios of their own and read their own screens, which Studio lets Hangar's plugin do once you allow it: Studio asks the first time. A client whose window draws nothing, such as a hidden lane's, gives an error rather than a blank image. An image is no wider than that Studio's viewport, and the reply says when it was capped. Roblox's capture leaves out BillboardGuis and SurfaceGuis. Input never moves your cursor. A storyboard (`seconds`, and `frames`, 9 by default) takes its captures the same way, so it works in hidden lanes too; each frame's time is in the reply. It is a few frames a second at most, not video, and needs a solo playtest's client rather than a multiplayer one.

When Studio cannot capture a still itself, on Windows Hangar takes it from Studio's window instead, as long as that window is shown: a multiplayer client you have not allowed screenshots yet, or a Studio build that captures one flat color. The image is the viewport cropped from the window (or the whole window, where Hangar cannot find the viewport), and the reply says it came from the window and why. It shows what the window shows, so BillboardGuis and SurfaceGuis appear, and so do Studio's own overlays, such as the view cube in Edit mode. A multiplayer client's window is found by when its process started, which the client reports, since every client's window has the same title. A hidden or minimized Studio still gives the error, as Windows captures nothing of it. It covers plain stills only, not a framed `instance`, `devices` or a storyboard.

`render` with `video` records real video on Windows: the Studio window's viewport, a solo playtest included (with or without `context client`), for `seconds` (5 by default, 30 at most) at 60 frames a second, to an MP4 in Hangar's data folder under `videos` (the newest 5 are kept). The reply gives the file's path, size and length, with a storyboard of `frames` evenly spaced frames from it, and says when Studio drew too few frames to fill the video. With `record start` instead, the recording runs on between calls, so an agent can start it, play or click through something, and `record stop` returns the same reply; one records at a time in each Studio, and it stops by itself after 2 minutes. Windows records the window itself, with Windows Graphics Capture and Media Foundation's encoders, so it works while Studio sits behind other windows, but not while it is minimized or hidden: a hidden lane's video is refused rather than showing the window, so show the lane or use a storyboard. Where Hangar cannot find the viewport in the window, the video shows all of Studio's window and says so. A video is only as sharp as Studio's viewport on screen, so with Full-screen recordings on in Settings > Agents, agents that connect after can add `fullscreen` (the option is not listed to them while it is off): Studio's window grows, without coming to the front, until its viewport fills the screen Studio is on in that screen's shape, at most 1920 pixels wide (a video's widest, and the size of Studio's default emulated screen, HD 1080, whose frames then land in the video pixel for pixel), with its panels off screen, then goes back where it was once the video ends. Agents are told to use it only for a video meant to show you something, or after one at the usual size lacked detail. On macOS, use a storyboard.

To look at part of a video again, give `video` the path of an MP4 a render saved, or one in the agent's folder, with `from` and `to` in seconds (its start and end by default) and `frames`: Hangar decodes it with Media Foundation and returns a new storyboard of that span, each frame's time into the video in the reply. It needs no Studio, and reads videos only from Hangar's `videos` folder and the agent's folder.

A video has the sound that Studio plays and no other program's. Studio falls silent behind other windows (its setting "Only Play Audio from Window in Focus"), so for the length of a video there, Hangar lifts that setting and turns Studio down in Windows' volume mixer until you can't hear it, and turns the video's sound up by the same amount. Both go back afterwards. If you are in that Studio, you hear it as always. The reply says when the video is silent or has no sound, and why.

`profile microprofiler` records Studio's MicroProfiler for up to 30 seconds, or from `record start` to `record stop` while other calls run (an `input` sequence, a playtest action), stopping by itself after 30 seconds and keeping the frames for `stop`. The reply gives frame times, the scopes that took the most time, and, for up to 3 frames over 1.5 times the median, what each spent its time on. Studio and a solo playtest share one capture; a multiplayer test's server and each client are Studios of their own, so pick one with `context`. The first capture in a Studio loads Roblox's LibMP library from the Creator Store, where Roblox publishes it, and refuses if Roblox's group no longer owns it. Captures, a client's too, are saved in the data folder's `microprofiler` folder, the newest 10 kept, and `dump` reads one again, or a `.gprx` that Studio's MicroProfiler dumped. `compare` names an earlier capture the same way and adds how frame times and each scope's time a frame changed since, so a fix can be measured against the capture before it.

An inserted asset arrives without its scripts or package links unless the agent asks to keep them, and the reply names every script either way, so a model's hidden scripts never run or reach your files unseen, and no package update brings them back. Device and network simulation end with the playtest, and Studio's own network settings are put back.

Profiling with `profile scene` and breakpoints need Studio beta features (Scene Analysis, and the Debugger Luau API); without them the tools say which to turn on. A playtest client runs what its server sends it, so in a playtest the game's own server scripts could do the same; this only happens inside Studio's local playtests.

**Other Studio tools.** Settings > Agents > Studio tools gives agents another Studio MCP server's tools in place of the ones above: Roblox's own Studio MCP (StudioMCP, which Studio installs; turn on Enable Studio as MCP server in Studio's Assistant) or robloxstudio-mcp (run through Node's `npx`, which installs its plugin). Each agent's Hangar MCP starts it in the agent's folder as the agent connects, lists its tools instead of Hangar's Studio tools, and ends it with the session. `lane save`, `docs`, `check` and the tools for tasks, places, lanes, sync, Open Cloud and skills stay. Agents get a new choice when they next connect. Before each of its calls Hangar waits until Studio has the agent's latest file edits, and the call shows in Activity; a lane still saves what no file holds as it closes, whichever tool made it. It reaches Studio its own way, not through Hangar's lanes, so with several Studios open it may need telling which one is the agent's lane. Until it has started, or if it can't, agents have Hangar's own Studio tools and hear why.

## Studio plugin

Install or update it in Settings > Agents. While Hangar runs, every Studio connects to it on its own, so agents can use the Studio tools there; it syncs only a place whose sync is on, and connecting never starts a sync. Each Studio asks once as it opens, then again every few seconds while Hangar is closed. The Hangar button in the Plugins tab shows the connection; Disconnect keeps that Studio out until it closes. For `hangar-sync serve`, click it, then Connect. With Settings > Agents > Open synced scripts in your editor on, a script Hangar syncs from a file opens in your editor (Open files in) when you open it in Studio, as Rojo's Open Scripts Externally does. Hangar carries plugin version 25; when a feature needs a newer plugin than yours, Hangar says so. A plugin another Hangar build installed counts as older, even with the same version. When Hangar installed it, Hangar updates it by itself. Studio reloads a plugin whose file changes in every open Studio, so the update goes in only while each open Studio is at rest (no playtest, no tool call running) and holds nothing its files do not, which closing it would have to save: instances no file holds, Terrain edits, edits two-way sync didn't write. Until then it waits, and Hangar asks again as Studios connect and close and playtests start and stop, or at the next start. A Studio that can't tell keeps it waiting until that Studio closes: your own Studio on a place no file syncs, or one running a bridge before 21 or an older build of it. Settings says when it waits, and a notice says once it went in. Settings offers Update for a plugin Hangar did not install, or to update now, which every open Studio reloads at once. A Studio still running an older build keeps syncing, and its lane still saves and closes on what that build can check: it doesn't report edits two-way sync didn't write (nor, in the oldest builds, services' own edits), so those aren't checked, and the close reply says so. A lane started from the published place that such a build didn't watch from the start stays open. Features the newer build added wait for the update.

## Skills

A skill is a folder with a `SKILL.md`. A game's skills live in its repo's `.agents/skills` and show on its Skills page. Global skills live in `~/.agents/skills`, are shared by every game and have their own page, Global skills, at the bottom of the sidebar. It works before you add a game.

- **Add skill** and **From GitHub** add to the page you're on.
- **Found on this computer** copies skills in: `~/.claude/skills` and `~/.codex/skills` on Global skills, the repo's `.claude/skills` on the game's page.
- **From GitHub** takes a link to a skill or a folder of skills. Private repos use your [GitHub CLI](https://cli.github.com) sign-in.

Linked skills check for updates at most hourly. Update replaces the skill and keeps your edits in `SKILL.md.bak`; Keep local skips that version; Unlink stops checking.

## macOS (unstable)

The macOS build has never run on a real Mac. Expect breakage; Windows is the supported platform.

- Hangar lives in the menu bar.
- Hidden Studios hide like Cmd+H; their Dock icon stays.
- Install tools and GitHub sign-in open in Terminal.
- Clicking a notification doesn't open the Inbox.

## Without the app

The sync and the MCP server also run on their own, on Windows, macOS and Linux.

**Hangar Sync** (`cargo build -p hangar-sync-cli --release`):

```
hangar-sync plugin install   # once, then restart Studio
hangar-sync serve MyGame     # port 34881
```

In Studio, click Hangar in the Plugins tab, then Connect. Also `build` (place or model files, `--plugin`, `--watch`), `sourcemap --watch`, `import`, `run` (Luau in the connected Studio) and `playtest`.

**Hangar MCP** (`cargo build -p hangar-mcp --release`): add `HangarMCP` to your agent as a stdio server. It uses whatever owns the bridge port:

- **the Hangar app:** every tool
- **`hangar-sync serve`:** the Studio tools, with edits written to files
- **nothing:** the Studio tools on the open place, no sync

## Uninstall

1. In Settings > Agents, Remove Hangar from Claude Code and Codex. Later, `claude mcp remove --scope user hangar` and `codex mcp remove hangar` do the same.
2. Turn off Start with Windows (Open at login on macOS) in Settings > About.
3. End your agent sessions, whose Hangar MCP runs from the app folder, then quit Hangar from the tray (the menu bar on macOS). Its lane Studios close, and hidden Studios of your own are shown.
4. Delete the app folder (Hangar.app on macOS).
5. Delete the data folder, `%LOCALAPPDATA%\Hangar` (`~/Library/Application Support/Hangar` on macOS). It holds your games, settings and logs.
6. Delete your keys' secrets: in Credential Manager > Windows Credentials, the entries named `Hangar/key/...`. On macOS, the Keychain items with the service `Hangar`.
7. Delete `HangarBridge.rbxm`, and `HangarRojo.rbxm` if you installed it, from Studio's Plugins folder (Plugins tab > Plugins Folder).

## Privacy

Hangar sends no usage data until setup ends, and then only what you turn on. Update checks go to GitHub from the first launch; Automatic update checks in Settings > About turns them off. Settings > Privacy has the switches, all off until you turn them on: active install counts, usage data and crash reports. Names, IDs, paths, code, keys and anything agents say are never sent. See what's sent opens the log of every event. Details are in the [privacy policy](../PRIVACY.md).
