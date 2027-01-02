# Hangar Sync

Hangar's own sync engine: it keeps Studio and a game's files in step, both ways. It reads Rojo
projects unchanged, so a repo can switch between Hangar and Rojo freely. It runs inside the Hangar
app, or on its own as `hangar-sync`, with the same server, plugin and protocol. In the app, Rojo,
Argon and other tools stay available per place; Hangar then runs their server and their own plugin
connects.

## Pieces

- `crates/sync` (`hangar-sync`): pure engine, no networking. Loads a Rojo project, builds an instance
  tree (rbx-dom `WeakDom`) where every node knows the file that owns it, reloads only what changed and
  turns it into a `Patch`, builds place and model files, writes the sourcemap. It follows Rojo 7's
  rules, including `emitLegacyScripts` defaulting to true (`.client.luau` is a LocalScript unless a
  project sets it to false), a nested project starting from its own `syncRules` and
  `emitLegacyScripts` rather than its parent's, the script `use` values of `syncRules`
  (`legacyServerScript`, `legacyClientScript`, `runContextServerScript`, `runContextClientScript`,
  whatever `emitLegacyScripts` says), Rojo 7.7's `.jsonc` files (project, model, meta and data files), and a
  project without `name` taking its folder's (a default project) or file's name. A `.model.json`,
  `.json` or meta file holding no JSON value (empty, whitespace or comments only) makes no instance
  or sets nothing, rather than failing. A YAML data file's mapping keys keep their type (`1:` is
  the key `[1]`, not `["1"]`), and `.inf`, `-.inf` and `.nan` read as those numbers. `.rbxmx` files keep
  properties newer than its reflection database, and binary models keep an `AssetContentMap` (Terrain's
  `VoxelGridAssetContentMap` with Expanded Terrain) as they hold it; JSON never holds one. A property place files never save is kept as the
  one that holds it (`Position`, `Orientation` and `Rotation` in `CFrame`, `Enabled` as `Disabled`,
  `WorldPivot` as `WorldPivotData`, `Transparency` as `BackgroundTransparency`, `TextColor` as
  `TextColor3`, `Pitch` as `PlaybackSpeed`, `Health` as `Health_XML`), and a key Roblox replaced
  as its replacement (`Image` as `ImageContent`, `Font` as `FontFace`; the new key wins when a file
  sets both); any other is a file error, as are attribute names and types Roblox refuses. A service's properties are kept as they are, since
  the bridge sets them one by one. Turns Studio's edits into file writes
  (`Tree::write_back`), journaling what they overwrite, and a place or model file's differences the
  same way without Studio (`Tree::syncback`). Its watcher never loses a burst: when the OS
  reports it dropped changes (a `git checkout`, `wally install`) or a watch fails, the next batch is
  every root, so everything under them is read again, a failed watch is made again, and a line is
  logged.
- `crates/server` (`hangar-server`): Hangar Sync's server, shared by its two hosts, the Hangar app
  and the standalone `hangar-sync` CLI. It serves the bridge port, holds a `hangar_sync::Tree` and a
  watcher per syncing target, builds a target's place file in process (`build_for_studio`, with
  `HangarPort` for Studios the app opens, `HangarToken` for those it opens to sync, and
  `HangarBase` for a lane built over the published place), sends patches to the target's Studios
  through the bridge poll, tracks the revision each Studio applied, and keeps `sourcemap.json` beside
  the project file. The tree tracks its layout separately from Studio's patch revision. Editing
  script source reuses the map and lookup indexes. Changing which file supplies an instance
  refreshes them even when Studio already has the right content. With two-way sync on (per target, on by default) it
  writes Studio's edits to files and lists where a Studio and the files disagree. It also runs the
  Studio tools (Luau, playtests, Output, import, select, render) and answers the control API for one
  target (`Attach`). A `Host` (name, label, events, which target a poll belongs to, token activation)
  is all that differs between the two hosts. A target without a project file never syncs; its
  Studios still run Luau, playtests and Output (see Attach).
- `crates/places`: the app's layer over the server: places and lanes, their sync modes (`SyncMode`
  per place in core; lanes follow their place), the Studio windows Hangar opens (hidden, muted, idle
  close), one-time tokens, and tool servers: Rojo, Argon and Custom run that tool's serve command in a
  kill-on-close job; None runs nothing. Every mode first looks for the folder and its project
  (`Server::find_project`), so a missing one reads the same in each.
- `crates/cli` (`hangar-sync`): the standalone host, for macOS, Linux and Windows. See hangar-sync.
- `HangarBridge` plugin: a standalone plugin (no longer a patch of Rojo's plugin), built in process
  (`plugin::bridge_plugin`: the `HangarBridge` Script with its `Sync` ModuleScript). Besides Luau,
  playtests and Output it applies patches, (bridge 5) watches synced trees and sends Studio's edits
  back, and (bridge 7) shows the Hangar Sync widget.

## Findings from the spike (Studio, Nov 2026)

- `SerializationService:SerializeInstancesAsync({inst})` returns a `buffer` holding a binary model
  (`<roblox!`), and `DeserializeInstancesAsync(buffer)` gives the instances back with every property,
  attribute, tag and script Source intact. 1000 parts: about 3.5 ms each way.
- `ReflectionService:GetPropertiesOfClass(class)` lists properties with `Permits` (`Read`, `Write`
  security; a missing `Write` means not writable, as for `MeshPart.MeshId`) and `Serialized`. Script
  `Source` is not listed, and neither are attributes or tags.
- Copying changed writable properties from a deserialized copy onto live instances: 1000 parts in
  about 30 ms. `Parent` must be excluded.
- `EncodingService:Base64Encode/Base64Decode(buffer)` and `CompressBuffer` (zstd) exist in plugins.

So nothing encodes property types by hand: instances travel as binary models (rbx_binary on the host,
SerializationService in Studio), base64 inside the bridge's JSON.

## Identity

The host gives every node an id (a string, unique within a target, stable while the node exists).
An id derives from the parent's id, the name, the class and the position among same-named siblings of
that class, so the same project gives the same ids in every run, and a rename is a removal plus an
addition. Studio maps ids to instances:

- A place file Hangar builds stamps each synced instance with the attribute `HangarId`. On load the
  bridge records and removes them.
- Instances in an `added` model carry `HangarId` the same way.
- A lane of a place with Lanes start from the published place (`Place::published_lanes`) builds
  its place file over the published place (`Tree::place_file_over`), which the host downloads
  with Open Cloud's asset-delivery-api (`Engine::on_lane_base`), as Rojo serves into an open place:
  each node takes the instance of its name and class there (siblings alike in order), so a
  reference from the rest of the place into what the files hold still points at it. An instance
  the files own takes exactly the node's properties, attributes and tags. One they share
  (`Node::shared`: a service, Terrain, and a node with `$ignoreUnknownInstances`, the default for a
  node without `$path`) keeps the properties the files do not set, and its attributes and tags where
  they set neither, as live sync treats it (see Bridge messages). A node with
  `$ignoreUnknownInstances` keeps its other children, as the DataModel keeps its other services;
  elsewhere they go, apart from Workspace's Terrain and Camera. Old
  `HangarId`, `HangarToken`, `HangarPort` and `HangarBase` attributes in the download go first. The build matches
  the tree, so its Studio starts at the tree's revision with no hydrate. A later hydrate finds
  Studio-only instances only where the files do not own them, and compares only what the files set
  of a shared instance (see Divergence).
- A Studio that did not open Hangar's build gets a `hydrate` message on its first poll: the synced
  services as `{ id, name, className, children }`, scripts with `hash` (djb2 of their Source, mod
  2^32), `state` with `keys` where the files set properties, attributes or tags (see Divergence;
  `hydrateKeys` beside it lists what each `keys` covers), and `refs` where they set references. That is a published place, a reloaded plugin (a new bridge id from a Studio Hangar knows),
  a Studio that outlived a restart of Hangar, a Studio of a target whose sync restarted, one too
  far behind for the patches Hangar keeps (256, holding 64 MB of models and sources at most), and
  one whose patch failed. The bridge matches children by name and class in order (bridge 20: siblings
  alike by `state` first, every exact match before any by order, so reordered duplicates pair
  right), reports the counts
  (`hydrated`), and changes nothing in the place: matched instances keep their Studio content until
  their file changes, and missing ones are not added. A hydrate resets the bridge's `synced`. Bridge 5
  also reports where they differ (`diverged`, see Divergence). Instances that stay in the map keep
  their writeback connections, so a hydrate of a big place does not watch it all again.

Beside `HangarId`, a place file Hangar builds and the models of `added` and `updated` carry saved
pivots as the CFrame attribute `__HangarPivot`: a Model's `WorldPivotData`, a part's `PivotOffset`
when it is not the identity. Studio opening a place file built from `.rbxm` files dropped
`WorldPivotData`, which put every Model's pivot at its bounding box center. Bridge 20 sets
`WorldPivot` (on a Model without a PrimaryPart) or `PivotOffset` from it once the instance is in
place, and removes it; a place file's pivots get an undo step of their own. Older bridges keep the
attribute and, as a `__` name, never send it back. `hangar-sync build` writes no such attribute.

Every Model Hangar writes (place files, `added` and `updated` models) also carries
`NeedsPivotMigration` false, as Studio saves it: Studio ignores the saved pivot of a Model loaded
without it (rojo-rbx/rojo#628), and rbx_binary writes the property only where some instance of the
class has it. The attribute stays, since a plugin cannot set `WorldPivotData` on a live Model.

## Connecting

An Edit Studio's bridge posts `/serves` as it loads and connects when the answer is `{ "serves":
true }` (`Host::connects_studios`). The app answers true for every Studio, so agents reach the
user's Studio of a place whether or not it syncs: the Studio belongs to the place whose place ID it
reports (a place file by its file name), and that place's sync decides whether it gets `hydrate`
and patches. Connecting never starts a sync. `hangar-sync serve` and Hangar MCP's own host answer
true only for a Studio on a place a served project lists in `servePlaceIds` (and does not block), as
Argon connects to its project's places; every other Studio connects from the widget. While nothing answers, the bridge asks again after
5 s, then 10 s apart, and a connected bridge's polls back off the same way while Hangar is closed.
A connected bridge polls `/bridge/<id>` again as soon as each poll is answered. Hangar holds a poll
until it has a command or a patch for that Studio, or 50 s (5 s for a bridge older than its own
build of 21). When what the poll reports changes (a playtest starts or ends, Rojo's state, the
players in a playtest's server, Team Create collaborators, a rematch), the bridge posts
`/wake/<id>` and Hangar ends the held poll with `"woken": true`, so the next poll reports it. A
bridge has one poll at a time: a newer one ends the one held before (answered `{}`), and a command
whose answer never reached the bridge is handed again. An Edit Studio runs one command at a time
and brings its `result` with the next poll. A playtest's server (bridge 25) runs up to 4 at once,
each in a thread of its own: it polls again as soon as it takes one, each poll bringing `results`
(every one that ended since the last) and `running` (the ids it still runs), and it wakes Hangar
as one ends. Luau, reads and input run side by side; a change, a render, a MicroProfiler recording
or `stop` runs alone. A command it
neither answered nor runs was lost on the way and is handed again; one it said it ran and then
dropped (the bridge reloaded) fails. A playtest's server takes `keepCursor` from
its poll answers; older bridges ask `GET /keep-cursor` every 2 s. A bridge with no poll held, no
command running and nothing heard for 15 s has gone, or for 2 minutes after it was handed a hydrate
or a patch it has not said it applied (Studio freezes while it applies one), unless a new bridge
of its Studio came since (a reloaded plugin).
Disconnect keeps that Studio out until it closes (`HangarOff` on CoreGui). A place file Hangar
builds names the port of the Hangar that built it (`HangarPort`), which its bridge asks on this
machine rather than where the widget last connected, so a second Hangar on another port reaches
the Studios it opens whether or not their place syncs. One it opens to sync also carries a
one-time token (`/activate`).

A playtest's server posts `/serves` with `"context": "server"` and starts its bridge when an Edit
bridge of the same place ID (any unpublished one, for an unpublished place) is connected to that
host. Nothing about it goes into the place, so a save or publish keeps no marker; older bridges
marked ServerStorage with `HangarActive`, which the bridge removes as it loads. The app routes each
playtest bridge and Output batch to the Edit Studio process that runs the playtest
(`Route::studio`: its own for a solo playtest, the parent for a multiplayer one's processes), so a
call aimed at one of two Studios sharing a target reaches that Studio's playtest server and reads
that Studio's Output, and two playtests on one target never cross.

`places open` of one of the game's places, and `lane open`, answer once that Studio's bridge
reports, never waiting for sync: the Studio tools pass the sync barrier themselves (Hangar sync's;
see Sync barrier for Rojo, Argon and custom tools). In the game
folder `lane open` gives the place's own Studio (lane 0), opening it when the user has not,
unless the place is protected or the agent passes `separate`; a lane given while the user has the
place open says why. A Studio tool called before any `lane open` in the game folder goes to the
place's own Studio the same way when the user has exactly one of the game's places open. Sessions
in one working copy share its lane; `separate` gives a session a lane of its own, and `lane open`
with `studio` (a number from `sync status`) puts it in any open Studio, a baseplate or place file
included.

## Bridge messages (Hangar mode)

The poll answer can carry `sync`, applied before any command:

```json
{ "sync": { "revision": 7,
    "removed": ["id"],
    "added":   [{ "parent": "id", "model": "<base64 rbxm, HangarId on every instance>" }],
    "updated": [{ "id": "id", "name": "New", "source": "print(1)",
                  "model": "<base64 rbxm of the instance alone, no children>", "replace": true }],
    "refs":    [{ "id": "id", "property": "Part0", "target": "id" }] } }
```

- Order: removed, then added (parents before children, each model a whole subtree), then updated,
  then refs.
- Revisions count the tree's changes since its sync started, from 1. Hangar sends a Studio one patch
  per poll answer, the next it lacks, and answers a held poll as soon as a patch is queued.
- `removed` instances are parented to nil, not destroyed, so undo can bring them back.
- `updated`: `source` when only that changed (`name` is never set yet: a rename is a new id);
  `model` when other properties, attributes or tags changed. The bridge copies writable properties
  (not `Parent`, nor unsaved world-space ones such as an Attachment's `WorldCFrame` or a Model's
  `WorldPivot`, which the unparented copy works out wrong), attributes and tags from the model onto
  the live instance. An attribute Studio refuses is a warning, never a failed patch. When a readable
  but not writable property differs (`MeshId`), or Hangar marks the update `replace` (bridge 20: a
  saved property Luau cannot read differs, such as a union's geometry or `Model.Scale`), it replaces
  the instance, moving its children and keeping its id.
- An instance the files share with the place (`Node::shared`) takes updates by property, as Rojo
  serves it: the properties the files set win, the rest stay as Studio has them, and a property the
  files stop setting stays too, Terrain's `MaterialColors` included. A service's and Terrain's travel
  as `properties` (bridge 11); another's as its `model` with `keys` (bridge 21), the properties whose
  files' value changed, the only ones the bridge copies from it, never replacing the instance (a
  changed saved pivot sends the model with no keys). One Luau cannot write is a file error, as for a
  service. One Studio does not take (it cannot read it from the model, or refuses it, as a MeshPart's
  `MeshId`) fails the patch with a sync error naming it, and so does a service's property. Its
  attributes and tags travel as `attributes` (bridge 12), the whole set, only while the files set
  either.
- `refs` (bridge 20): reference properties to set once the rest is applied, `target` left out for
  nil. A model carries no references out of itself, so Hangar lists those that changed (in a model
  file, or a `Rojo_Target_<Property>` attribute), those an added subtree points at outside itself,
  those pointing into it, and those of and into an instance whose model was sent, which Studio may
  have replaced. One that cannot be set is a warning.
- One `ChangeHistoryService` recording per patch ("Hangar sync"), so one undo reverts it, except
  script `Source` edits, which Studio keeps out of undo. An empty patch (the revision of the
  Studio's own edit, written back) records nothing, so the user's redo stays.
- The next poll reports `"synced": 7` (the last revision applied) or `"syncError": "..."`. A failed
  patch was undone whole; Hangar shows the error on the target until a later patch applies, and
  hydrates that Studio again so later patches find their instances.
- A bridge older than 4 cannot sync. Hangar shows its Studio as needing a bridge update instead of
  waiting on it, and sends it no `sync` or `hydrate`. Bridge 4 syncs one way.

Bridge 5 adds:

- `"owned": ["id"]` in an answer, once per Studio Hangar opened (others get `hydrate` instead): the
  ids whose Studio-only children Studio owns (`$ignoreUnknownInstances`). The bridge never watches
  inside them.
- `"writeback": true | false` in every Edit-mode answer: whether to watch and send edits. It is
  false while the target does not sync, two-way sync is off, the Studio chooses a side, or Hangar
  has no target for the Studio (a removed place, a restarted Hangar). Off, the bridge sends
  nothing; in a Studio that opened Hangar's build it keeps watching synced instances and notes
  each edit as unwritten for close (below), and sends what it noted once it is true again; else it
  disconnects its watchers.
- `"diverged": { "differs": ["id"], "missing": ["id"], "extra": [{ "key": "x1", "parent": "id",
  "name": "Spare", "className": "Script" }] }` in the poll after a hydrate. `key` names a
  Studio-only instance until the next hydrate.
- `POST /changes/<bridgeId>` with `{ "synced": 7, "changes": [...] }`, 32 MB at most (the bridge
  splits bigger batches). Changes, in the order the bridge found them:

  ```json
  { "kind": "source", "id": "id", "source": "print(1)" }
  { "kind": "name", "id": "id", "name": "New" }
  { "kind": "properties", "id": "id", "model": "<base64 rbxm of the instance alone>" }
  { "kind": "added", "parent": "id", "model": "<base64 rbxm of the new subtree>", "holds": true }
  { "kind": "removed", "id": "id" }
  { "kind": "moved", "id": "id", "parent": "id", "model": "<base64 rbxm of the subtree>" }
  { "kind": "refs", "id": "id", "refs": [{ "name": "PrimaryPart", "target": "id" }, { "name": "Value", "unsynced": true }] }
  { "kind": "left", "id": "id" }
  ```

  `refs` (bridge 20) gives reference properties Studio changed, which a copy of the instance alone
  cannot carry: each target's id, none for nil, or `unsynced` for an instance outside sync. `holds`
  on `added` says the instance was a container of other instances (a Ctrl+G Model or Folder), so
  it may become a directory. `left` says a synced instance moved under a parent sync does not own;
  its files stay and it comes back in `skipped`. Studio cannot copy a service, so a service's
  properties change carries its attributes and tags on a stand-in Folder as its `model`, and
  (bridge 25) its own changed properties as `{ "kind": "properties", "id", "properties":
  {"Gravity": 150} }`, values as a patch's `properties` holds them. A properties change with
  neither names own properties Studio could not send (one a plugin cannot set, or with no JSON
  form; every one from an older bridge), and Hangar answers where they are set. One batch is in
  flight at a time; when a reply is lost the next poll carries `"rematch": "why"` and Hangar
  hydrates that Studio again.

  The reply is `{ "revision": 8, "remap": [["old", "new"]], "adopted": [{ "change": 3, "ids":
  ["id", ...] }], "skipped": ["Workspace/Baseplate: it is declared in default.project.json; change
  it there"], "unwritten": [1], "studioOnly": [1] }`. `remap` gives renamed and moved instances their new ids; `adopted`
  gives the instances of an `added` change (1-based) their ids, root first, depth first. `unwritten`
  lists the changes (1-based) not written whole: refused, partly left out, or every change when a
  file failed. `studioOnly` lists the subset the project or file format cannot accept, including
  generated sources, references outside sync and additions under compiled output.
  Keep Studio can finish with those edits still in Studio. A failed
  write instead causes a fresh comparison. The bridge warns in Output, and in a lane keeps each
  such edit to a synced instance until the files write that instance (see Unsaved).

## Sync barrier

`run_luau` (Edit mode) and starting a playtest first flush the watcher, then wait (10 s at most)
until the Studio the call uses (the one picked by its number, else the target's first) reports
`synced >= revision`; the target's other Studios show in sync status. An agent that edits a file
and then runs Luau always runs against its edit. A Studio handed a hydrate counts once its next poll says how
the hydrate went, so nothing runs before it matched or before it has to choose a side (Bridge 7). A
Studio with an old bridge or a failed patch fails the barrier at once with that reason; a timeout
names the revision the Studio is at. A barrier that fails stops a Studio tool that changes the place
and a playtest; `run_luau` and the tools that only read run anyway, their reply carrying why
(`unsynced`), so an agent can look into a sync that is stuck. A Studio that takes no file changes
(Team Create's lock is another Studio's, or the place rules refuse it) fails the barrier at once
with that reason, while tools and playtests still run there, saying it does not sync. A render
waits for the barrier but never fails on it: it reports synced only when its Studio applied the
latest revision, else why not. With Rojo, Argon or a custom command syncing the place, Hangar
hears nothing back, so `sync barrier` answers `{ unverified }` with why, and Edit-mode Studio tools,
run_luau and a playtest an agent starts say so too.

A property scripts can neither read nor set (`Workspace.RejectCharacterDeletions`) that the files
set on an instance they share with the place reaches a Studio only through Hangar's build of the
files. A Studio that did not open one (on the published place, or the user's own) keeps its own
value, so sync status warns, naming the properties, and `sync barrier` says so in its `note` once
per Studio; `sync build` or a lane built from the files has the files' values.

## Studio to files (writeback)

The bridge watches the synced trees in Edit mode: `Changed`, `AttributeChanged` and tag signals on
synced instances, and one `DescendantAdded` per service for children new to a synced instance,
nothing per frame. Changes the bridge makes itself (a patch,
a resolve) are not sent: a counter is raised while it applies and lowered in `task.defer`. Edits are
sent once Studio has been quiet for a moment (2 s at most after the first). Undo and redo in Studio
are edits like any other, except undoing a step Hangar made (a sync, a resolve): the bridge asks to
be hydrated again instead of sending it.

Who owns what, and so where an edit goes:

- Script file: its Source and name. `.meta.json` (or a folder's `init.meta.json`): properties,
  attributes and tags of the instance beside it. An edit goes to the meta file the instance was
  read from, a `.meta.jsonc` or an Argon InstanceData file included. Attributes go under its
  `attributes` key, and ones it kept as a `properties.Attributes` value move there, so one Studio
  deleted stays deleted. A project node with a `$path` keeps its properties
  in that path's meta file too, except the keys its `$properties` or `$attributes` set. A directory
  that is not a Folder (a service's `$path` folder) gets `"className"` in its `init.meta.json`, since
  Rojo, and Hangar with it, reads one without it as a Folder's. A service's own properties go the
  same way, as Argon writes them: its `$path` folder's `init.meta.json`, or (below) its node's
  `$properties` when it has no `$path`. Bridge 25 sends them as values (see Bridge 25).
- Project file: the properties, attributes and tags of a node without `$path`, in that node's
  `$properties`, `$attributes` (Rojo's reference attributes kept as the file has them; Argon's
  `Attributes` property folded in) and Argon's `$tags` where it has them, in the project file that
  declares it (a nested project's own file). The file is edited in place, through jsonc-parser's
  CST: its other keys, their order, its comments and its layout stay. Each value written goes on
  one line, a property back at its default loses its key, and an emptied `$properties` or
  `$attributes` goes. Under Rojo's rules and Argon's alike.
- `.model.json`, `.rbxm`, `.rbxmx`: the whole subtree inside. A `.model.json` is patched in place,
  keeping keys Hangar does not read; a binary model is rewritten as it was, with only Studio's
  edit changed (refs between its instances kept, no pivots added). A model file is rewritten only
  when Studio sends an edit inside it, so one whose instances Studio never changed keeps its bytes,
  even where Studio would save it differently.
- A new instance under a folder the files own: a new file, named by the rules the tree is read
  with (Rojo's or Argon's) so it reads back as what it is. Scripts get `.luau` (`.lua` where the
  scripts beside them are all `.lua`, or in a new folder those of the nearest folder above that has
  any) with the suffix
  their class, `RunContext` and the `emitLegacyScripts` of the project that reads the folder call for (a
  `.server` or `.client` script moved into a project with another setting is written new there, and
  a folder holding one is not moved); a `RunContext` no suffix gives goes in the meta file: Legacy
  beside `.server.luau` where `emitLegacyScripts` is off, Plugin under Argon's rules, which have no
  `.plugin` file. Where it is off a LocalScript has no script file, so it goes to a `.model.json`.
  A name that would read back as another instance (a ModuleScript named `Door.server`, or
  `Door.local` under Rojo's rules) is refused. A name a file can't hold (one of `< > : " / \ | ? *`
  or a control character, a name Windows reserves such as `CON`, `init`, or a trailing dot or space)
  is refused under Rojo's rules, which read no `originalName`. Under Argon's it goes under the name
  Argon's `rename_instances` gives it, those characters removed (trailing dots and spaces too, `_`
  after a reserved name, `_` for nothing left), with its own name as `originalName` in its meta file
  (a folder's `init.meta.json`); one that would need a model file, which takes no meta file, is a
  directory naming its class when JSON holds it, and is refused otherwise. A rename does the same,
  and edits, renames and removals find its files by the name they carry. A Folder, or a container (such as a Ctrl+G
  Model) holding scripts or other instances whose properties fit an `init.meta.json`, becomes a
  directory with `"className"`; anything else a `.model.json`, or `.rbxm` when JSON cannot hold a
  value (an `AssetContentMap` included), the subtree has refs inside it, or two children share a name. A script file that gains a
  child becomes a directory with an init file. A new instance is written whole or not at all, and
  without markers (`HangarId`, `__` attributes). One added back where writeback deleted one of the
  same name and class (an undo, a cut and paste) takes the deleted one's form: a `.lua` script
  stays `.lua`, a directory stays a directory, an `.rbxmx` stays one. Hangar remembers the last 4096
  such forms per target while it runs.
- Removals delete what owned the instance; renames and moves rename or move its files (renaming
  changes ids, given back in `remap`, with the same-named siblings that shift).
- References (`PrimaryPart`, `ObjectValue.Value`, a weld's parts) go as Rojo keeps them: between
  instances of one binary model file, the file's own; any other as a `Rojo_Target_<Property>`
  attribute in the referring instance's model or meta file, naming the target's id (`$id`, a meta
  `id` or a `Rojo_Id` attribute). A target without one gets a new `Rojo_Id` in its files, made as
  Rojo's syncback makes one; a reference set to nil loses its attribute. Studio's copies never hold
  these attributes, so writeback keeps them as the files have them and a hydrate leaves them out.
- Not written, and listed with why: what else the project file declares (names, removals, moves,
  additions under a node without `$path`, the keys a node with `$path` sets itself, and the root of
  a project another node mounts with `$path`, which that node names), roblox-ts output (the `outDir` of the tsconfig.json beside the project
  file, when its package.json names roblox-ts or `@rbxts/` packages: rbxtsc overwrites it, so the
  reason points at the .ts sources, and Studio tools give its instances no `file`), anything under
  `$ignoreUnknownInstances` (Studio owns it, as in Rojo: an instance added
  or moved there stays in Studio only, and the files of one moved there stay), a new instance, rename
  or move whose file or folder the `globIgnorePaths` of the project reading that folder leave out
  (it would not read back, so it stays in Studio, whole, as other Studio-only edits), instances made
  from non-script files (`.json`, `.csv`, ...) except a `.txt` StringValue's `Value`, and values JSON
  cannot hold in a `.meta.json`. The first two hold until the project changes, so the log and the
  Studio hear each once per Studio session, but the agent call whose edit it was hears it every
  time. A service's own property Studio could not send (see Bridge 25) is among them, and the
  reason names the `init.meta.json` to set it in. So is a reference to an instance outside sync, or to one that cannot take a
  `Rojo_Id` (declared in the project file without `$id`, or sharing its id with another). Terrain voxels and a
  LocalizationTable's entries are not written either; save them into a model file by hand.
- Left to Studio, and heard like what the project declares: what the root project's syncback
  settings leave there, as Rojo's and Argon's syncback do (`Syncback` in `project.rs`). Rojo's
  `syncbackRules` take `ignoreTrees` (instance paths from below the root, with what is in them),
  `ignorePaths` (globs on file paths from the project's folder; `!` re-includes, the last match
  wins) and `ignoreProperties` (by class, subclasses included); Argon's `syncback` takes
  `ignoreGlobs` (or `excludeGlobs`), `ignoreNames` (or `skipInstanceNames`), `ignoreClasses` and
  `ignoreProperties` (of every class). A glob `X/**` matches `X` too. An edit, rename, move or
  removal of such an instance is refused, and a new one is not written; one inside a new subtree is
  left out, and Studio learns it is not synced. Properties they name are left out of what is
  written, the rest of the same copy still is. Use files still sets them from the files, as in
  both tools, and a hydrate and closing a lane count them like any unwritten edit.

Values go in the implicit form where Rojo 7 reads one (`[1, 2, 3]` for a Vector3, none for a UDim,
UDim2 or NumberRange), else fully qualified; each is read back with the same rules the loader uses,
and only kept if it reads back as the same value. Only changed properties are written; one that returns to its default loses its key.

Each write is marked with `Watcher::ignore_next_write` (for 2 s), and the tree refreshes from the
files at once. The originating Studio gets an empty patch with the new revision; the target's other
Studios get the whole patch. Files win over pending patches: an edit to an instance a patch newer
than the Studio's `synced` touched is skipped.

### Journal

Before a file is overwritten or deleted, its old content is copied to
`<data>/journal/<target>-<hash>/<UTC timestamp>/` at its path relative to the target's folder, with
a `changes.txt` of what the batch did. The newest 200 entries per target are kept, and older ones
holding a deletion (the journal is the only copy of a deleted file), up to 1 GB, oldest dropped
first (always the newest). A file over 1 MB that writeback itself wrote last is journaled once, not again
on every rewrite. A lane's journal outlives the lane, within the same limits, and the same lane
(place, name and folder) takes it up again; when it holds a deletion, closing the lane names it in the
reply and a notice. Lanes keep their Rojo Backups the same way. A journal or Backups folder no place
or lane Hangar has uses is deleted 30 days after its last change, and the oldest such go first while
together they pass 1 GB; Hangar sweeps them two minutes after it starts, once sessions took up their
lanes again, and as a lane goes. One a place or lane uses is never swept. `hangar-sync serve` keeps
its journals in the data folder's `cli` folder, which the sweep never reads.

### Divergence

After a hydrate, a bridge 5 reports scripts whose Source hash differs from their file's, Hangar's
instances Studio lacks, and Studio-only instances where the files own the children. A bridge 21 also
reports, as `differs`, instances whose `state` differs in any key: a djb2 hash per property the
files set (`p<name>=<value>`), and one for attributes and tags (0 for none), of one entry per
attribute but markers and Rojo's reference attributes (`a<name>=<value>`) and one per tag
(`t<tag>`), sorted by bytes and joined by newlines, values written alike on both sides
(`dom::canonical`, Sync.luau's `canonical`). It also reports instances whose references point
elsewhere than the files say: `refs` names, for each reference property Luau can read, the id of
the node the files point it at (a model file's own refs and `Rojo_Target_<Property>` attributes, as
a build resolves them), "" for none (a model file's nil ref, or one left unresolved), compared once
every id is matched. A reference whose `Rojo_Target_<Property>` attribute Studio still has from the
files, though they no longer name one, compares as nil: the files cleared it, and Use files sets it
to nil and removes the attribute (an instance the files set nothing of still gets an update holding
its id). The bridge compares only the properties it can read in that Studio. An instance from a model file (.rbxm, .rbxmx) holds every
property: those place files save count (not aliases or migrated ones), but those Studio sets on
its own (`Velocity`, `RotVelocity`, `CollisionGroupId`, a sound's `TimePosition`, a scrolling
frame's `CanvasPosition`), ids writeback never writes (`UniqueId`, ...) and a PackageLink's,
plus a Model's pivot (`WorldPivot`, from `WorldPivotData`) when it has no PrimaryPart. Properties
Luau cannot read and types neither side writes are left out, and a shared instance's attributes
and tags (a service's, Terrain's, or a node's with `$ignoreUnknownInstances`) count only where the
files set them. `hydrateKeys` lists each key set, per class: each key as
`[key, hash]` with the hash it has at the class default, or alone when it has none. A `state` holds
a hash per key, a run of keys at their default as minus the run's length, and leaves out a run at
the end, since most of a model file's properties sit at their defaults.

String attributes stored as binary strings hash as Luau strings, with the original byte count and
bytes. Enum tokens use their signed Luau values. Bridge 22 first pairs same-named siblings by exact
state, then accepts a second hash in a model node's `also` for two legacy encodings that Studio
loads as defaults. These are Part.FormFactor 0 read as 1, and UIStroke.BorderStrokePosition or
UIStroke.StrokeSizingMode -1 read as 0. Keep Studio preserves these original tokens. Other enum
values and explicit project settings still compare normally. `also` covers a text object with
TextScaled on and TextWrapped off too: Studio never holds both, and keeps whichever was set last,
so either reading counts as the files'.

Bridge 22 includes one example per listed difference in `details`. Each entry names the node
and property (`@` for attributes or tags), with a short numeric Studio reading when available.
The host pairs that with the file reading. Text, script sources and attribute contents stay out
of these diagnostics.

Each list holds 1000 at most, so the poll stays small; the rest are only counted, and the poll says
`capped`. Once a capped Studio's listed divergences are resolved (files-only ones aside), Hangar
matches it again, which lists the rest. A poll Hangar refuses as too large (413) is sent again with
100 of each kind, capped, or without its command result, and the Output says so once. Use files
waits 2 s longer per MB it sends. Keep Studio allows another second per pair of instances to
serialize, up to 105 s across all Studios, including each bridge's 3 s margin for the reply. The server lists
them in `Status::diverged` (`Divergence { key, kind, instance, file, detail }`, kind `Differs`, `FilesOnly`
or `StudioOnly`, key `<bridge>:<id or extra key>`), and holds back Studio's edits to those
instances until they are resolved. `Server::resolve(target, keys, Keep::Files | Keep::Studio)`
sends Studio the files' version (each differing instance whole, as a patch's update with its
Source, properties, attributes and tags, of a shared instance only what the files set; missing instances; references of and into what it
updated, and into and out of what it added, as a patch's `refs`; removing Studio-only ones), or
sends Studio's version as edits and then deletes files-only instances' files (none when Hangar
does not answer Studio's edits: the resolve fails). Keeping Studio for every
item leaves files-only items listed, so their files are deleted only when resolved by key. Keeping
the files first saves Studio's differing scripts (bridge 15 or newer) as `studio-scripts.rbxm` in
the journal, and changes nothing if it cannot. Keeping Studio is refused
while two-way sync is off. On failure the host restores the list and the choice. A cancelled or
partially refused batch may already have written some files. The bridge matches again to find
what still differs before retrying. The next hydrate replaces the list, as does disconnecting.

### Two-way switch

`Server::set_writeback(place, on)` turns writeback on or off for a place and its lanes (new lanes
take the place's setting); `Status::writeback` shows it. Off, bridges stop watching and Hangar
skips anything sent.

## Bridge 6

Polls also report `gameId` (the universe, for Import place) and `lockedBy` (see Team Create). New:

- `updated` entries can carry `materialColors` (`{"Grass": [r, g, b], ...}`, every material) for
  Terrain, when the files set them; the bridge applies it with `Terrain:SetMaterialColor`. `Terrain` under Workspace in a
  project file is a Terrain without `$className`, so its `MaterialColors` property reaches builds
  and patches. Terrain's other properties travel as `properties`, as a service's do.
- `POST /selection/<bridgeId>` with `{ "ids": ["id"], "others": ["Workspace/Spare"] }`, sent 0.25 s
  after Studio's selection changes (50 instances at most). Hangar keeps it with the file each synced
  instance comes from (`SyncStatus::selection`). The `select` action (`{ "ids": [...] }`) selects
  synced instances; `Server::select(target, file)` picks the outermost instances the file or folder
  makes (`Tree::made_from`).
- `POST /upload/<bridgeId>` (32 MB at most) carries a command's large result before the command
  answers. Bridge 25 names it (`"command": id`), since a playtest's server runs several; for an
  older one Hangar keeps it for the only command that bridge runs, while someone waits on it, so
  two agents rendering in one Studio never swap results: the `export` action posts `{ "roots": [{ "path": ["Workspace"], "className", "children":
  "<base64 rbxm>" }] }` (each exported service's children, serialized one child at a time when the
  whole fails; Terrain, Camera and StarterPlayer's script folders apart), and `render` posts `{
  "width", "height", "rgba": "<base64>" }` (bridge 18: `{ "images": [{ "width", "height", "rgba",
  "label" }] }`, one per device).

### Playtest sync

An Edit Studio keeps syncing while its playtest runs: file edits reach it, its edits (the agent's
`instance`, `script` and `run_luau` in edit too) reach the files, and both stay after the playtest
ends. The playtest's own copy of the place takes none of it unless playtest sync is on.

Per place, off by default (`Place::playtest_sync`, lanes follow their place). On, a playtest's
server bridge (bridge 6) gets `hydrate` and `sync` like an Edit Studio, so file edits reach the
running game. Patches apply without undo recordings. A running script does not restart when its
Source changes. Writeback stays Edit-only.

### Protected places

`Place::protected`, off by default (Settings > Places can turn it on for new places), takes effect
when the place opens its live place (its published place is the live experience's): Hangar never
sends that Studio files (no `sync`, resolve keeping files refused), and its barrier passes at once. Studio's edits still come back as file changes,
since they only change files and the journal keeps what they overwrite. Lanes open local place
files, so they are never protected. Agents cannot sync places or change place settings.

### Team Create

Only one Studio syncs a place in Team Create: the first to take the lock, an unsaved ObjectValue
`__Hangar_SyncLock` in ServerStorage naming its user (as Rojo does with `__Rojo_SessionLock`).
Others report `lockedBy` and get no patches and no writeback; `SyncStatus::locked_by` shows who
syncs. The lock goes when its Studio closes.

### Place rules

A project's `servePlaceIds` (or Argon's `placeIds`, where an empty list limits nothing) and
`blockedPlaceIds` hold as in Rojo: a Studio on a published place
the first leaves out or the second lists stays connected, so Studio tools, run_luau and playtests
reach it, but it gets no hydrate, no patches and no writeback, and is not one of the target's
Studios (`SyncStatus::studios`); a barrier for a call there fails with the refusal. The target's
log says why once. An unpublished place
(PlaceId 0, such as a place file Hangar built) always syncs. An edit to the rules takes effect on
each Studio's next poll. Under `hangar-sync serve`, a Studio that syncs the project, matched the
files and picked its side takes the project's `placeId` and `gameId` as its own (`placeIds` in the
poll answer; the bridge calls `game:SetUniverseId` and `SetPlaceId`), as `rojo serve` gives them, so
DataStores and other services answer there as in that experience. List the `placeId` in
`servePlaceIds` when you set both. The app never does (`Host::sets_place_ids`): a lane's Studio
would then reach a live game's data.

### Import place

`Server::import(bridge, folder, name)` asks a Studio's bridge to `export`, then
`hangar_sync::import` writes a project in `folder`, which must be missing or empty: a
`default.project.json` declaring each exported service (`$path: "src/<name>"` when it has
children, Workspace with `$ignoreUnknownInstances`) and the children as files, by the writeback
rules. A service's own properties a plugin can set travel as its root's `properties` (bridge 25)
and go as writeback writes Studio's edit of one: those not at their default, in its folder's
`init.meta.json`, or its node's `$properties` without one. Terrain stays in Studio. Rules do not
gate it: it reads a Studio and writes only inside the session's working directory, like build.

### Syncback

`Tree::syncback` (`crates/sync/src/syncback.rs`, `hangar-sync syncback`) takes a place or model
file (`read_syncback_input`, a WeakDom) where Keep Studio takes a Studio. It matches the file
against the tree as a hydrate matches a Studio: children by name and class, siblings alike paired
by an exact state first (the hydrate's keys and hashes, `dom::compared` and `dom::state`), the
rest in order. Then it sends `Tree::write_back` the differences, as Keep Studio sends them:

- removals of what the files hold and the file lacks (never a service: Studio makes them all);
- additions of what only the file holds, where the files own the children (not under
  `$ignoreUnknownInstances`, nor Workspace's Terrain and Camera);
- each matched script's Source where it differs, and each matched instance's properties where
  `write_back` would find one changed, as a copy of the instance alone; of a service or Terrain only
  what a plugin can set (saved and scriptable, not `ShowDevelopmentGui`), with attributes and tags,
  as bridge 25 sends a service's, so voxels and inner state never reach files;
- references that differ from what the files resolve, or that the file sets to a synced instance
  where the files set none. One into an instance this adds waits for a second batch, once it has
  an id.

So ownership, the project's syncback rules (`ignoreTrees`, `ignorePaths`, `ignoreProperties`,
Argon's `syncback`) and the journal hold as for an edit in Studio, and what cannot be written is
listed with why. A place the files built syncs back to nothing. `Tree::plan_back` plans the same
batch without writing (`--dry-run`): each file it would write, create or delete.

### Check

Hangar MCP's `check` (`crates/mcp/src/check.rs`) runs the luau-lsp that Rokit or PATH finds
(`luau-lsp analyze --formatter=plain`) in the session's own process, in the target's folder, with its
live `sourcemap.json` (or one built into `<data>/luau-lsp/`), Roblox's definitions (luau-lsp's
`globalTypes.d.luau`, fetched weekly with curl into `<data>/luau-lsp/`) and Wally packages ignored.
Hangar never bundles luau-lsp, and the tool is only listed when one runs in the session's folder
(Rokit's shim runs there only when a rokit.toml it sees names a version). Diagnostics come back as
`file:line:column kind: message`, 200 at most.

### Render

`Server::render(target, &Render)` asks the Edit Studio to `render`: it frames the camera
on the part or model at `instance` (from the front and above, selection cleared), captures the
viewport with `CaptureService:CaptureScreenshot`, reads it with an `EditableImage`, scales it to
`width` (768 by default), and puts the camera and selection back. Hangar saves a PNG (or a JPEG) in
`<data>/renders/` and keeps the newest 20. It works in hidden Studios too. Bridge 18 also renders a
playtest client's screen (`Context::Client`) and one image per simulated device (`devices`). A
client captures but cannot read its capture (a running game may not make an `EditableImage` from a
temporary texture), so the server's bridge returns the client's content ids and Hangar has the Edit
Studio read them. Only the window that captured can read, so a multiplayer test's clients, which
run in Studios of their own, read their own view instead (bridge 21): the Edit bridge first asks
Studio for the plugin's screenshot permission (`allowScreenshots`, `RequestScreenshotPermissionAsync`,
which a playtest cannot ask), then the client captures RGBA pixels with
`StudioCaptureService:CaptureScreenshot` and holds them, the server's bridge reads them in 1 MB
parts through the client remote and posts them to `/upload` as Edit mode's render does. A flat
one-colour capture (a client window that draws nothing) is an error. Any failure once Studio was
asked is `RenderError::Studio`: Hangar's app then takes a plain still (no `instance`, `devices` or
`seconds`) from that Studio's window instead, while it is shown (places' `Engine::render`, with
Windows Graphics Capture), and says so in `Rendered::window`; hangar-sync serve answers the error.

With `seconds` (bridge 21, `PROFILER_BRIDGE`) a render is a storyboard: the bridge takes `frames`
captures (9 by default, 16 at most) spread evenly over that long (30 s at most), all before reading
any, and posts each with `at`, its time after the first. Each is as wide as one column of `width`
(1200 by default), and Hangar tiles them into one image, left to right then top to bottom, answering
`storyboard: { columns, at, same }` (`at` in milliseconds, `same` when every frame came out alike).

### MicroProfiler

The `microprofiler` Studio tool (bridge 21, `PROFILER_BRIDGE`; MicroProfiler.luau) records Studio's
MicroProfiler through Roblox's LibMP, the only thing `MicroProfilerService` answers. Hangar does not
ship LibMP: the bridge loads it with `GetObjects` from the Creator Store asset Roblox publishes, on
the first capture, and keeps it while that Studio runs. It first checks with `GetProductInfo` that
the asset still belongs to the Roblox Resources group (`LIBMP_GROUP`), and refuses otherwise. A capture streams into user slot 4 for
`seconds` (10 at most) and keeps the frames between the stream's first and its stop, or without a
stream reads the frames Studio's history kept. Capture is paused again after. The bridge then reads
the capture with a log iterator, at most 25 s and a frame's slice at a time, and answers frame times
and each scope's self time over every CPU thread, without idle scopes. In Edit mode and a server it
posts that with the capture (`data`, base64, up to 22 MB) to `/upload`, and Hangar MCP saves it as
`<data>/microprofiler/<ms>-<context>.gprx`, keeping the newest 10. A multiplayer client cannot
post, so with `hold` it keeps the capture and answers its length; its server reads it in parts of
`CLIENT_PART`, as a client's render, and posts it with the summary. With `data` (a dump the agent
names) it reads that instead, in Edit mode.

## Bridge 7: the widget

The Hangar button in the Plugins tab opens the Hangar Sync widget. Not connected, it shows a port
(remembered in the plugin's settings, 34881 by default, the app's) and Connect. Connected, it shows
the project, the host (`Hangar` or `hangar-sync 0.1.0`), the port, and the sync state (synced,
syncing, the Team Create holder, or Studio tools only), with Disconnect (bridge 9 draws it in
Studio's theme, see below). It changes only when what it shows changes; nothing animates. A Studio the app opened
with a token still connects on its own; for every other Studio see Connecting below.

Every poll answer now carries `host`, `project` (the host's label for the target), and while the
Studio takes file changes `revision` and `applied` (the target's revision and the one this Studio
applied). `POST /disconnect/<bridgeId>` (Disconnect) forgets the bridge at once; its poll loop ends.

### First connect

After a hydrate that found Studio and the files apart, a bridge 7 Studio waits for the user instead
of syncing (`Applied::choosing`): the answer carries `"pending": { "differs": 1, "filesOnly": 0,
"studioOnly": 2, "examples": [...] }` (from bridge 24 the first 6 divergences, each `kind`, `instance`
and `detail`), the widget shows the counts and those with Use files and Keep Studio, and until one is
picked no patch is sent, no edit is written back, and the barrier fails at once naming the choice.
Either button posts `POST /resolve/<bridgeId>` with `{ "keep": "files" | "studio" }`, which resolves
every divergence of that Studio (as `Server::resolve`) and answers `{ "ok", "message" }` once
Studio has applied it. With no divergence it just connects. A protected place never chooses: its
divergences are listed as before. Older bridges keep the list-and-resolve behavior, and a bridge 7
talking to an older Hangar shows `Hangar` with no choice.

## Bridge 8: Studio tools

`Tools.luau` (a module beside `Sync`) answers the `tool` action, `{ "tool", ...args }`, in Edit Studios
and a playtest's server: `tree`, `search`, `inspect`, `source`, `selection`, and the changes `set`,
`create`, `delete` (parented to nil, so undo brings it back), `clone`, `move`, `insert` (an asset id,
through `game:GetObjects`) and `write` (a script's Source). Instances are named by their path of
names, `Workspace/Map/Door`; a wrong path answers with the children that are there. Values come back
encoded so `set` takes them as they are (`"#FF8800"`, enum item names, `"Vector3(1, 2, 3)"`).
Results carry `hangarId` for synced instances, which the host swaps for the file they come from
(`file`, relative to the project).

Each change is one ChangeHistory recording, so undo takes it back in one step. Before answering, the
bridge flushes its watcher (`Sync.flushNow`), so the writeback of the change happens during the
command: `Server::studio` collects what was written for that Studio while the command ran and
answers `{ result, wrote: { files, skipped } }`. `run_luau` does the same. When the host syncs this
Studio but two-way sync is off, a change to a synced instance is refused rather than left only in
Studio; a host that does not sync (Hangar MCP on its own) never refuses. In Edit mode, `require` in
`run_luau` runs ModuleScripts from their Source, once per run, so it sees files synced since Studio
first required them.

`Server::studio` needs bridge 8 and passes the barrier first, like `run_luau` (see Sync barrier); an
older bridge gets "This Studio tool needs Hangar bridge 8; this Studio runs bridge N. Update the Hangar
plugin ...".

## Bridge 9: batches and a themed widget

- The widget (`Widget.luau`, a module beside `Sync` and `Tools`) draws in Studio's theme
  (`settings().Studio.Theme`, repainted on `ThemeChanged`): a status dot (green synced or tools
  only, amber connecting, syncing, a lost host or a choice, red a failed patch or a bad port, gray
  not connected), the project, what the connection is doing, and the host, port and revision. The
  first-connect choice names its counts ("2 changed · 1 only in Studio") and the first few
  differences ("Changed: Workspace/Door, Color") above Use files and Keep Studio. Hover and press shade buttons; nothing animates.
- `batch` (`{ "ops": [{ "action": "set", ... }] }`) runs `set`, `create`, `delete`, `clone`, `move`
  and `insert` in order in one ChangeHistory recording; a later op can name what an earlier one
  made. When an op fails the recording is cancelled, so nothing changed, and the error names the op.
  The result is `{ results: [...] }`, one per op. The bridge flushes its watcher once, so the
  writeback of the whole batch lands in one `/changes` post.
- `create` takes `children`, each a spec of the same shape (`class`, `name`, `properties`,
  `attributes`, `tags`, `source`, `children`). The subtree is built, parented, then given its
  properties, so a ref can name an instance inside it (`PrimaryPart`). It reaches the files as one
  `added` change.
- `set` and `move` take `paths` (the same change to each); `unset` lists attributes to remove, since
  a JSON null does not survive into a Luau table (Hangar MCP turns `"Name": null` into it).
- `inspect` without `properties` leaves out properties equal to a new instance's of the class
  (`defaults` counts them); a class Studio cannot create shows them all. `tree` shows siblings with
  the same name and class once with their `count`, not opened: a path names only the first anyway.
- Bridge 20: `Door[2]` names the second child named Door, in Studio's order, and a change (or a
  read with `strict`, as `script` edits do) refuses a name siblings share without one. A `/` or `\`
  in a name is escaped with `\` in every path the tools take and write (`StarterGui/Hud/HP\/MP`),
  and so in `Tree::instance_path`. Faces and Axes are lists of names, as Rojo writes them
  (`["Top", "Front"]`, `["X", "Z"]`).

`Server::studio` needed bridge 9 for `batch`, `children`, `unset`, and `paths` on set and move, since a
bridge 8 would ignore them and answer as if it had made the whole change. Every change but a revert
now needs bridge 20 (`LOAD_OPS_BRIDGE`), which covers them.

## Bridge 10: what agents try first

Cold agents (no prior look at the code) wrote paths and values in forms the tools did not take.
Bridge 10 takes them, and nothing new needs gating: an older bridge still takes the forms it did.

- A path without a slash may use Studio's dots (`Workspace.Map.Door`, as errors and stack traces
  print it); a name holding dots still resolves, the longest run of names first. A service may go
  by its class name (`RunService` for `Run Service`). A wrong first name lists the main services,
  not the DataModel's first children.
- Values: nested arrays and objects flatten in order, so a UDim2 may be `[0.5, 0, 0.5, 0]`,
  `[[0.5, 0], [0.5, 0]]` (Rojo's form) or `{"X": [0.5, 0], "Y": [0.5, 0]}`, and a CFrame
  `{"Position": [0, 4, 20]}`. Hex colors may skip the `#`, enum names any case. An error names
  the form with an example ("a UDim2 is [xScale, xOffset, yScale, yOffset], such as [0.5, 0, 0,
  40]"), and a wrong enum item lists the items.
- `inspect` leaves out `Name` (the path has it) and the legacy mirrors (`BrickColor` beside
  `Color`, `BackgroundColor`, `BorderColor`, `TextColor`; `FontFace` while `Font` names the face,
  else `Font`), and names the children (`childNames`, same-named siblings once with a count). A
  Font comes back as `Font(<family>, <weight>, <style>)`, which `set` takes.
- `render` of a GUI in StarterGui shows the camera's view as it is, since Edit mode draws those
  GUIs over it, instead of failing for not being a part or model.

## Bridge 11: services, moves into new instances

- A service's properties travel as `properties` on its `updated` entry (`{"ShowDevelopmentGui":
  false}`, values as a project file writes them; a key the files stop setting stays as Studio has
  it) instead of a `model`, since Studio cannot load a service from a model. The bridge reads each value against
  the type the property has now. An older bridge skips the key and applies the rest; the target
  warns "Update the Hangar plugin" (`PROPERTIES_BRIDGE`), and the barrier still passes. Attributes and tags travel apart
  (bridge 12).
- A synced instance moved into a new one in the same flush (a batch that creates `Gear` and moves
  `IronSword` into it) is held until the new instance has its id, then sent as a move, so its file
  moves and the journal and an undo treat it as one. Before, it went out inside the new instance's
  model and came back as a new file plus a deletion.
- Attributes whose names start with `__` are other tools' markers and not edits: robloxstudio-mcp
  sets `__MCPTopology*` on ReplicatedStorage around every playtest, which used to end in "Hangar did
  not write ReplicatedStorage".

## Bridge 12: service attributes, markers through undo

- A service's attributes and tags (`$attributes`, `Attributes` and `Tags` in `$properties`, or its
  folder's `init.meta.json`) travel as `attributes` on its `updated` entry: a binary model of a
  Folder holding the whole set, whose attributes and tags the bridge gives the service, replacing
  the set as Rojo does. Where the files set neither, Studio's stay. Markers stay: the bridge's own (`HangarId`, `HangarToken`, `HangarActive`,
  `HangarPort`, `HangarPlace`, `HangarBase`) and other tools' `__` names, which are never sent as
  edits either. An
  older bridge ignores the field; the target warns "Update the Hangar plugin"
  (`SERVICE_ATTRIBUTES_BRIDGE`).
- Studio puts a plugin's writes made outside a recording into the user's next undo step, so an undo
  took `HangarActive`, `HangarPort` or `HangarPlace` off ServerStorage (a playtest's server then
  found no Hangar, or the wrong one) and brought a place file's token and the `HangarId`s back. The
  bridge now holds what it last wrote to each and writes it again after every undo, redo and
  cancelled recording (a failed patch also takes back unrecorded writes), and removes the
  `HangarId`s again; an unrecorded write there keeps the redo. It holds only what it wrote, so a
  place nobody connected is never touched.

## Bridge 13: Rojo by itself, two tools on one Studio

- Rojo mode: a poll answer's `rojo` (`{"id", "port", "accept"}`) names the Rojo server the Edit-mode
  Studio's Rojo should connect to, while it answers. `id` names one run of it, so a restarted server
  is connected to again; a protected place is never offered one. `accept` (a Studio Hangar opened on
  a place file it built) accepts Rojo's first sync; in any other Studio Rojo asks the user.
- Rojo follows it only with `HangarRojo.rbxm`: the official `Rojo.rbxm` of the installed Rojo's
  version, downloaded on the user's machine, with `bridge/HangarRojo.luau` added and three calls put
  in `Plugin.App` (`hangar_server::rojo`; nothing is written when the plugin is laid out otherwise).
  It replaces `rojo plugin install`'s copy, and is refused while Rojo Manager's Rojo plugin is there,
  unless the user confirmed replacing it: then that file is removed first. Its bridge goes with it.
- The module makes no requests. It and the bridge talk through attributes on a `RojoLink` Folder in
  CoreGui (bridge 14): the bridge writes `Port`, `Accept`, then `Offer`; the module writes `Status`,
  `At`, `Error` and `Version`. Each offer is followed once, so a user who disconnects Rojo stays disconnected, and
  a session the user started elsewhere is left alone. Without an offer, a session of ours ends.
- Bridge 15 and module 3: the Folder's BindableFunction `Ask` takes `connect`, `disconnect`, `accept`,
  `abort` and `removals`, which the bridge's `rojo` action passes on. `Pending` (JSON) says what
  accepting Rojo's first sync would add, change and remove; the poll carries it in `status.rojo`.
- Backups: before Rojo applies a patch, the module copies what it removes that only Studio has. The
  bridge takes the copies as the module counts them (`Removed`) and posts them to `/removed/<id>`; the app keeps the last
  20 per place in `backups/` (`crates/places/src/backups.rs`). `restore` puts one back where it was.
- Pull (`crates/places/src/pull.rs`): `capture` uploads the instances at the project's topmost `$path`
  nodes, the app puts them into a place built from the project, and `rojo syncback` (7.7 or later)
  writes the difference. Rojo is disconnected and its server stopped while files are written. Studio
  wins: files of instances it lacks go. `HangarId`s are stripped first.
- While a Rojo or Argon server runs the app keeps the project's tree (`hangar_server::Sourcemap`),
  read by Hangar itself without running the tool: for Rojo it writes `sourcemap.json`, and for both
  the Studio tools name each instance's file by its path (`Tree::owner_of_names`), so `script` edits
  a script's Luau file. A name siblings share maps to no file. When Hangar can't read the project,
  the place's sync status warns and names what goes without the tree. Argon's `syncRules` entries
  map their `type` to the Rojo middleware it matches (`ServerScript` to `serverScript`, `StringValue`
  to `text`, and so on), with `exclude` as a list. Argon's types Rojo lacks make what Argon makes:
  `MsgpackModule` a ModuleScript returning the file's MessagePack value, `RichStringValue` a
  StringValue whose Value is the Markdown file as rich text, and `InstanceData` a meta file like
  `.meta.json`: its `pattern` with the instance's name for `*` beside a file, its `childPattern` in a
  folder, with `tags`, `keepUnknowns` and `originalName` (the instance's name, where a file name
  can't hold it) read too. A project's InstanceData rules come before Rojo's meta files, and one
  meta file applies. A type Hangar does not know is skipped and logged. A `childPattern` makes the
  file in a folder whose name it matches that folder's init, as `init.server.luau` is; under Rojo's
  rules a model type has no init file, so a rule with both is skipped the same way. Project nodes
  take Argon's `$tags` and `$keepUnknowns` (`$ignoreUnknownInstances`) in every mode.
- An Argon place's tree is read with Argon's rules (`Tree::open_as` with `Dialect::Argon`), and so is
  a Hangar place's whose toolchain (rokit, aftman or foreman) lists Argon, as the app would pick
  Argon mode for it (`hangar_server::hangar_dialect`): Hangar sync, its writeback and a publish
  read it as Argon does, and so do `hangar-sync build` and `sourcemap`. Rojo places, and Hangar
  ones without Argon, keep Rojo's (`hangar_server::dialect`). That goes for every tree Hangar reads
  for a place: the map above, a local build Studio opens, `sync build`, a publish and `check`'s
  sourcemap (which reads a Hangar place by Rojo's rules still).
  Pull builds with Rojo's, as `rojo syncback` reads the project that way. A project without `syncRules` gets Argon's built-ins, in Argon's
  order (`ARGON_RULES` in `snapshot.rs`, from `default_sync_rules` in Argon's `constants.rs`):
  `*.data.json` and `*.meta.json` meta files (`.data.json` and `init.meta.json` in a folder), Luau
  and Lua scripts with `init.*` and legacy `.src.*` inits, `.txt`, `.md` (rich text), `.csv`,
  `.json`, `.toml`, `.yaml`/`.yml`, `.msgpack`, `.model.json`, `.rbxm` and `.rbxmx`, each with an
  `init.<ext>` that makes its folder that instance (a model's holding the folder's other files).
  Argon has no `.jsonc`, `.plugin`, `.local` or `.legacy` forms, so `Door.local.luau` is a
  ModuleScript named `Door.local`. A `.model.json` value that does not read is left out and listed
  while the rest of the file loads, as Argon reads it; under Rojo's rules it fails the file, as
  `rojo build` does. Under Argon's rules a `.model.json` also takes `tags`, `Attributes` as well as
  `attributes`, and no `className` for a Folder; writeback drops `tags` and `Attributes` once it
  writes that instance's tags or attributes, so they never read back over Studio's. Every project also reads the implicit values Argon writes: keypoint lists for
  sequences, `"Default"` or an object for PhysicalProperties, a BrickColor's name or number, Faces
  and Axes as lists of names, a part's `Color` as 0-255 bytes (when a channel is over 1), Ray and
  Region3 as nested lists, `"null"` for an empty OptionalCFrame, and a SharedString as text. A project with `syncRules` uses those alone, and a nested project
  starts afresh from its own rules (or the built-ins), `ignoreGlobs` and `legacyScripts`.
  A Rojo or Argon server that had come up and stops by itself starts again, at most 3
  times a minute.
- The poll's `status.rojo` (`{"state", "port", "error"}`) says where Rojo stands: the place reads
  Connected, or says what to do (accept the first sync, disconnect it from another server).
  `open_studio` returns once the bridge reports and never waits for Rojo; the Studio tools say when
  Rojo's sync is unverified.
- The poll's `status.otherSync` (`rojo`, `argon`) names a tool that wrote to the Studio in the last 10
  minutes, from the names of its undo steps: Rojo's recordings ("Rojo: Patch ...") and Argon's
  waypoints ("Argon: ...", which fire no event, so each poll reads the newest step's name). A hydrate
  clears it. Hangar warns when that tool is not the place's own; None warns about nothing.

## Bridge 18: clients, models and the rest of Studio

- **Clients.** A playtest's server makes a RemoteFunction, `HangarClient`, in ReplicatedStorage. Each
  client's bridge sets its `OnClientInvoke` and invokes it once with `"ready"`; the server marks that
  Player with the `HangarBridge` attribute. A `luau` or `tool` command with `client` (a player's name,
  or `true` for the first ready client) and the server-only `render` go through it: the server
  invokes the client (until a second before the command's own time ends, 50 s for one that names
  none) and answers with what it returned; for `render` that is the
  client's captures, which Edit mode then reads (see Render). `Server::studio` and `run_luau` with `Context::Client` go to the server's bridge and
  need bridge 18; `args.player` becomes `client`. As the playtest stops, the server asks each client
  to `reset` what it simulated. Only the server can invoke a client, but in a local playtest the
  game's server scripts could too.
- **Game Luau.** `luau` with `game` (server or client) adds a Script to ServerScriptService, or a
  LocalScript to the client's PlayerScripts, that answers through a BindableFunction by requiring
  each run's ModuleScript, so `require` shares the game's modules.
- **Tools.** `preview` (an asset's tree and scripts, never parented), `insert` (scripts taken out
  unless `keep`, `stripped` or `scripts` naming them, `position` to pivot), `save` (posts `{ "data":
  "<base64 rbxm>", "count" }` to `/upload`; the host hands it to the agent), `load`, `gsub` (Lua's
  gsub over texts, for find and replace across scripts), `players` (waits for `count` ready players),
  `add_players`, `leave`, `test` (test args for the next playtest, which `playtest` passes to
  StudioTestService, its end value, and what the last one returned), `input` (`CreateVirtualInput`,
  positions scaled from the client's last render, walking by held W, A, S and D steered from the
  camera), `simulate` (StudioDeviceSimulatorService, and
  NetworkSettings in a client, both put back by `reset` and on unload, a device by `off` too, while
  network `off` simulates nothing; Studio saves its NetworkSettings with its own settings, so they
  must go back), `profile`
  (ScriptProfilerService), `memory` (Stats by DeveloperMemoryTag), `scene` (SceneAnalysisService),
  `breakpoint` (ScriptDebuggerService) and `generate` (GenerationService). `search` takes `match`
  (`exact`, `any_case`, `pattern`) for source; `inspect` of the DataModel adds `place`.
- **Gates.** `insert` (alone or in a batch) and a `search` with `match` need bridge 18, since an
  older bridge would keep an asset's scripts or ignore `match`; tools it added answer an older
  bridge's "Unknown Studio tool" as "update the bridge".

## Bridge 19

- Each viewport capture waits for its own screenshot. Before, every render after a Studio's first
  (and every device of a `devices` render after the first) handed back the first capture, so
  render needs bridge 19 (`RENDER_BRIDGE`).

## Bridge 20: commands that end, and playtests Studio started

- **Deadlines.** A command carries `seconds`, how long the host waits for it. The bridge runs it in a
  thread of its own and stops it 3 s before then, answering why, so code that never returns cannot
  hold up the poll loop; a stopped Studio tool's undo step is cancelled. `run_luau` waits its own
  `timeout` (60 s by default, 600 at most), and Luau a server passes on to a client gets the time its
  command has left. The host counts a bridge busy
  while it runs a command it was handed, even after its caller gave up, so a long command never makes
  its Studio look closed.
- **Playtests.** An Edit bridge reports `playtest: "studio"` while Studio runs a solo playtest the
  user started (`StudioTestService.EditModeActive` is false), and `playtestError` when one Hangar
  asked for did not start; a playtest's server reports its live `players`. The host's playtest is the
  Edit bridge's, else, while a playtest server reports, one with that server's players. When the
  Edit bridge reports its playtest over, the host drops its playtest's server bridges, and a server
  bridge posts `/disconnect` as it unloads. A start refuses while a playtest runs, ignores server
  bridges from before it, and ends early on `playtestError`.
- **Values.** Luau's return values are walked (8 deep, 5000 values), Roblox values written as `set`
  takes them, so a table of Vector3s does not come back as nulls.
- **Tools.** `batch` takes `load`; `set` takes `clear` (properties to set to nil, from Hangar MCP's
  nulls); `search` takes `tag` and `attribute` and refuses a class name Studio does not know. These
  need bridge 20 (`LOAD_OPS_BRIDGE`). `render` takes `instance`, a path as the tools take it, and
  frames a folder by its parts; a capture that repeats the last one after the camera moved is refused
  as stale. Polls carry up to 32 MB.
- **Strict changes.** Every change refuses a path whose name several siblings share (`Door[2]` picks
  one), and the strict `source` read an edit starts from does too; `write` takes `expect`, the source
  the edit started from, and refuses when the script holds anything else (bridge 21: some bridge 20
  builds ignored it, so a write with `expect` needs 21). So every change tool but `revert` needs
  bridge 20; an older bridge would change an arbitrary sibling. `save` refuses a model
  over 22 MB, which base64 would push past the 30 MB upload.
- **Open scripts.** In Edit mode, a synced script the user opens in Studio's editor posts
  `POST /open/<bridgeId>` with `{ "id" }`. A host that opens it in the user's editor
  (`Host::open_script`; the app, with Settings > Agents > Open synced scripts in your editor on)
  answers 200 and the bridge closes Studio's editor for it; otherwise 404. Only a Luau file the
  bridge's tree maps that id to opens (a folder's init file for a folder), never a path from the
  request.
- **Services.** A service the project file gains while Studio is open is added at the root as
  `{ parent, service: "<class>", id, owned, properties?, attributes? }` (the bridge's `GetService`),
  its children as additions of their own. A service property a plugin cannot set
  (`Lighting.Technology`, `ServerScriptService.LoadStringEnabled`) is a target error saying it
  applies when Hangar builds the place, instead of a patch the bridge fails.

## Bridge 21

Bridge 20 shipped twice, before and after its hydrate format changed, so Hangar cannot tell the two
apart and treats both as old. So that it never happens again, bridge 21 reports `build` in its
status, a hash of its Luau sources that Hangar writes into the plugin as it builds it
(`BRIDGE_BUILD`). Only the build this Hangar carries counts as 21. Any other build of 21, and one
from before builds were reported, counts as 20: Settings offers Update, and every version gate below
but Unsaved treats it as 20. Every build of 21 answers `unsaved`, so a lane Studio left open across a
Hangar update still saves and closes. Messages name it "an older build of bridge 21", never 20. The
same goes for the build recorded in `bridge.json` at install. As the app starts, it reinstalls the
plugin when `bridge.json` says Hangar wrote the file there (its size matches) and its build is older
(`Engine::update_bridge`); a plugin Hangar did not write, or a newer bridge, is left alone. Studio
reloads a changed plugin in every open Studio, so while Studios run it goes in only once each is at
rest and holds nothing its files do not (`studios_at_rest`): every running Studio process has a live
Edit-mode bridge (past BRIDGE_TTL after the port began serving, only those Hangar opened must; another
with none holds nothing of Hangar's, such as Studio's start page), none runs a playtest or a command
(`Server::bridges_at_rest`), and each answers
`unsaved` with `check` (counting, posting nothing; `Server::holds_studio_only`) with no models, no
Terrain, no cleared Terrain, no unaccounted edit and nothing unchecked. A bridge that cannot answer
(before 21, no record) keeps it waiting. The reloaded bridge finds its record in `shared`, or starts a
fresh one with nothing lost; a published lane's mark is kept on CoreGui for that case. Until then the
update waits, as Settings' bridge row says, and is tried again on a thread of its own whenever a bridge
connects or leaves (`Host::bridges_changed`), and once BRIDGE_TTL after the port began serving, never
on a timer; a notice and that row say once it went in.

- **Hydrate.** Each key is compared alone, attributes and tags hash their sorted entries, and
  `refs` are compared (see Divergence). Siblings alike are still found by the sum of their hashes,
  then confirmed key by key: swapped values of the same width (a Frame's Position and Size offsets)
  sum alike. An older bridge gets a hydrate without `state`, `keys` or `refs` and an empty
  `hydrateKeys`, so it compares names, classes and sources only, and its target shows a warning to
  update it.
- **Resolve.** Use files sets references, and Keep Studio fails when Hangar did not take Studio's
  side. Both need bridge 21 (`STATE_BRIDGE`); an older bridge's resolve is refused with the update
  hint.
- **Write.** `expect` needs bridge 21 (see Strict changes).
- **Shared instances.** An update's `keys` names the properties the bridge copies from its `model`
  onto an instance the files share with the place (see Bridge messages). An older bridge would copy
  the whole model over it, so it is sent the patch without those updates, and its target warns to
  update it (`SHARED_BRIDGE`).
- **Unsaved.** Before Hangar closes a lane's Studio (`Engine::close_studio`, and on quit or after a
  restart for lanes no session claimed), it sends `unsaved`. The bridge first sends edits waiting for
  two-way sync, then posts `{ "groups": [{ "parent", "count", "data": "<base64 rbxm>" }], "terrain":
  ["<base64 rbxm>"] }` to `/upload`, in as many posts of 22 MB as it takes:
  under Workspace and the other exported services, each Archivable instance that is
  neither synced (in the id map) nor in the baseline, grouped under the nearest parent that is, and
  `terrain`, all of Terrain as TerrainRegions named SavedTerrain, each with the cell it was copied
  from as its `Corner` attribute, when Terrain changed and has cells: `MaxExtents` halved
  along its longest side (the halves share a layer of cells) until each tile is 22 MB at most as a
  model. Models come to 22 MB at most and Terrain to 100 MB, past which close stays open and says so.
  Terrain changed after an undo step whose name holds "terrain" (Roblox's terrain tools name theirs
  after the tool), when its mark (`CountCells` and `MaxExtents`) differed from the one at open after
  any other undo step that is not Hangar's sync, or at close, or when its digest differs at close.
  Luau (`run_luau`, the Command Bar, a plugin) can repaint it without changing what is cheap to read,
  and no event tells, so once the bridge opens a build whose Terrain has cells (`Sync.collect`), it
  copies Terrain once in the background, in cubes of 64 cells a side across `MaxExtents` (neighbours
  share a layer), with a frame for Studio after each 10 ms of copying, and keeps a Blake3 hash of
  each cube's model with its UniqueId properties left out (`Sync.modelSum`: each copy gets new
  ones); close copies it again the same way, without yielding, and compares. Until that digest is
  ready, an Edit `run_luau` (`Sync.beforeLuau`), any undo step but Hangar's own tools' (named
  `Hangar`) and a close count Terrain as changed, since each may repaint cubes not yet copied;
  `run_luau` never waits for it. Only the hashes stay in memory. A Terrain that cannot be copied
  counts as changed, and so does one whose digest a reloaded bridge never finished. Files never hold
  voxels, so this holds even where a file sets Terrain's properties. The baseline
  is what was outside the map in the exported services when the Studio opened Hangar's build: a
  Camera, Terrain, chat settings and, in a lane built over the published place, that place's own
  instances. Never other services: plugin widgets (Hangar's own in PluginGuiService) and CoreGui
  change by themselves. In a published lane the bridge watches the baseline (`Changed`,
  `AttributeChanged` and CollectionService's tag signals, dropped at the first edit; not a Camera
  or what is in it, what is not Archivable, computed or world-space properties but a Model's
  `WorldPivot`, markers or Hangar's own changes) and records the first edit. In any lane the record
  also keeps the edits to synced instances that two-way sync did not write, by id and by what
  changed (each property, attribute and tag, the name, Source, or the parent), with why: refused
  (`unwritten` in the reply to their batch), unsent (made while two-way sync is off; sent once it
  is on again), or unanswered (a batch Hangar did not answer, which it may have written, and the
  edits queued behind it). Each
  stays until a patch or Use files writes that much of the instance from the files, or Studio's
  next change covering it is written; a patch that fails changes none of it. At close Hangar checks
  what is left against the files (`Tree::holds`), so an edit the files hold now counts as written
  however it got there (set back with two-way sync off, a lost answer, an alias the files keep
  under its saved name, such as `Position` in `CFrame`). The record also keeps the exported
  services' own state at open: each property a
  service saves and a plugin can set, but aliases (Lighting's `ClockTime` counts as its
  `TimeOfDay`), references, world-space ones and `ShowDevelopmentGui` (View > UI toggles it), and
  each attribute but markers. Studio cannot copy a service, so close compares that state instead
  of watching it, and an edit there counts once the files hold it (two-way sync writes one from
  bridge 25). Hangar's own writes to a service
  from the files move that state along: each property the write set, and each one that changed with
  it (`TimeOfDay` as `ClockTime` is set); attributes it matches whole, or two-way sync wrote. So the
  rule is one: the Studio closes only when every edit made since it opened is written to a file,
  saved as a model or TerrainRegion, or overwritten by Hangar's write from the files.
  `Sync.collect` takes the baseline and that state once per place and keeps them, with what it
  noted, in Luau's `shared` table, which a reloaded bridge finds again. A place file built
  over the published place carries `HangarBase = "published"` on ServerStorage beside the token,
  which the bridge removes. It answers `{ "known", "groups", "terrain", "published", "changed",
  "accounted", "unwrittenEdits", "cleared", "services" }`; `groups` and `terrain` count the models and
  tiles it posted, and close stays open when fewer arrived;
  `known` is false without a baseline (a
  reload that `shared` did not outlive), `changed` names a published lane's first edit,
  `accounted` says the record saw every edit since the Studio opened (a record an older bridge left
  in `shared` lacks the unwritten edits or the services' state, so Hangar cannot tell),
  `unwrittenEdits` lists each instance with edits two-way sync did not write as `{ "id", "edits":
  { "<key>": { "what", "why" } }, "name", "parent", "removed", "source", "hashes" }`: its edits by
  key, and the instance now (its parent's id, its Source's hash, and each property's hash and "@"
  for its attributes and tags, as a hydrate hashes them; hashes for the first 500, the rest marked
  `"unhashed": true` and asked for with `unwrittenOf` `{ "ids" }`, 500 at a time, answered
  `{ "entries" }`; one Studio does not answer for counts as unwritten). Hangar first flushes its
  file watcher, so a file saved just before counts, then compares those with the files and names
  the first edit they do not hold, saying why it went unwritten. `cleared` says Terrain lost every cell, and `services` lists each service property and
  attribute that differs from the state at open, as `{ "service", "property" }` or `{ "service",
  "attribute" }`, with the service's `id` and `hashes` (as for an unwritten edit) where it is synced,
  each an edit closing loses unless the files hold it now. Where Hangar does not sync the Studio
  (Rojo, Argon, or no sync), it reads the target's files as the Studio closes, with the place's rules
  (`Server::studio_only`), and sends their tree with `unsaved` as `mapped`, `[name, className,
  children]` per node from the services down. The bridge then counts an instance as synced when the
  files hold its path and class (each node takes the first sibling of its name and class, as a build
  over a place does) instead of by its ids, which are only what its build had: the tool has added
  and replaced instances since. The unwritten edits (each edit there is unsent, as no edit is sent
  to Hangar) and service edits are checked against that tree. The app
  writes each group to `.hangar/unsaved/<time>/<parent>.rbxm` and Terrain to `Terrain.rbxm` there
  (tiles to `Terrain 1.rbxm` and on),
  in the lane's folder (`crates/places/src/unsaved.rs`), but not when the newest save there that
  holds a Terrain has the same tiles (the same bytes, or the same instances apart from UniqueIds),
  which the reply names instead. When the bridge is older, does not answer,
  answers `known` false, `changed`, `accounted` false, an edit the files do not hold, a service edit, or the write fails, the
  Studio stays open, unless the agent's `lane close` passed `discard` (which still saves the rest). No answer from a Studio that never
  reported closes it only when Hangar opened it hidden since it last started; studios.json keeps
  each lane's sync mode, so a lane a custom command syncs, whose files Hangar cannot read, says it
  cannot tell and closes with a copy of the whole place (`place/`, below), after a restart too, and
  stays open while its bridge does not answer. A hidden
  Studio kept open that no session holds is shown.
- **Studios on Hangar's own desktop.** With Open hidden Studios on their own desktop on (Settings >
  Labs, Windows), one opened hidden runs on a desktop called `HangarStudios`, which nothing can
  show, so it is never left open for the user to look after. Whoever closes it but an agent (the
  window, idle close, a session ending, a restart's leftovers, quitting) saves the edits above that
  would keep it open as a copy of the whole place, `place/` beside the models: the containers an
  Import place exports, each one's children as `<container>.rbxm`, and the services' own properties
  in `properties.json`, with all Studio shows of each, its attributes and tags too, in
  `services.json` (`Unwritten::Copy`, `unsaved::save_place`). An agent's `lane close` still
  names the edit and leaves the Studio open, as it can write it to the files. Showing one
  (`Engine::reopen`) closes it so, opens it again shown, and puts back what was saved (`putback.rs`):
  each model is loaded into a folder in CoreGui and moved to its parent by Luau, as the `load` tool
  refuses a parent the files own while two-way sync is off; Terrain is cleared only once all its tiles
  loaded there, in a Studio that stays hidden until then (one that does not connect within HELD shows, and keeps the
  Terrain it opened with); then the camera. A model holds no
  reference out of itself, so before it closes Studio's `search` tells where those of the saved models
  lead (`Engine::references`, kept in `references.json`), and they are set again at the end. What Studio makes in every place by itself (`unsaved::STUDIOS_OWN`:
  the Camera, Terrain, the chat settings, the StarterPlayer folders) can come after the baseline is
  taken and so arrive as a model. Compared with copies from an untouched place, one that is unchanged
  is not saved, a Camera that only moved is saved but goes back as where the camera is, what someone put inside goes into the new Studio's, and a changed property is saved
  and named, as it cannot go back by itself. Agents' calls wait for that up to ATTEND, less than their
  own side waits (`Engine::attend`). While a playtest runs it takes the user's word
  (`Command::Studio`'s `confirmed`). One Hangar could not save stays open (`Target::kept`,
  `LaneStudio::stuck`), and ends only once the user agrees to lose that (`Engine::close_for_user`).
  A lane a custom command syncs is hidden the plain way instead.
- **Close handshake.** `unsaved` reads `Sync.edits()` first, a count of the edits the Studio made
  (each edit to a synced instance, two-way sync on or off, each new instance in a synced service,
  each undo step but Hangar's sync steps, each undo and redo; never batching or sending an edit
  again), and replies with it as `stamp`. Just before ending the Studio, Hangar sends `unsaved` again with
  `since` set to it: the bridge answers `{ "known": true, "unchanged": true }` when no edit came
  since, or captures and posts anew, checked as the first was (unwritten edits against the files
  too), so an edit made while the first capture serialized and uploaded is saved too. Each capture saved
  is asked about so, three at most: an edit made while the third saved keeps the Studio open. A reply
  without `stamp` (an older build) closes on its one capture. A place's own Studio Hangar opened
  goes the same way on a place file Hangar built, whatever syncs it (`Ending::Saved`); on a
  published place, or a place file a custom command syncs, Hangar asks Studio to close as its close
  button does (`WM_CLOSE`, Quit on macOS), so Studio's own save prompt guards it (`Ending::Asked`).
- **File previews.** Studio shows that prompt for every place file, an untouched one too, and no agent
  can answer it. So a preview an agent opened (`places open` with `file` or `baseplate`) is never asked
  to close: Hangar sends `edits`, which answers `{ "edits", "saved" }`, the same count and the count
  as `lane save` last saved the file (Hangar sends it back as `saved`), and ends the Studio when the
  two match, or with `discard`.
- **Recovery files.** A Studio ended by force leaves the recovery files it saved, and asks about them
  the next time that file opens, which blocks it. Once a Studio Hangar ended is gone, Hangar deletes
  the ones that Studio's own log says it saved. Another Studio's, or one from before a crash, stay. So
  do those of a lane a custom command syncs, where Hangar cannot tell what lived only there.
- **Older builds of 21.** A lane opened while a bridge update waits for every Studio to close runs
  the previous build, whose reply lacks `accounted` (and its unwritten edits; the oldest lack `services`
  too). Closing then goes by what that build reports, as it did (`Unchecked`): its models, Terrain
  and any services it lists, and in a published lane `changed`, where a reply without `tracked`
  cannot tell (`Edited::Older`). The close reply says which checks it could not make. Idle close
  leaves a hidden lane kept open that way hidden, since only the update would help.

## Bridge 25: a service's own properties

Studio cannot copy a service, so before bridge 25 a Studio edit to a service's own property
(`Lighting.Ambient`, `Workspace.Gravity`) was named as not written. Bridge 25 sends them as values,
in the forms a patch's `properties` carries (`fromJson` read backwards, Sync.luau's `toJson`):

- A live edit marks the property by name and sends its value (`Change::ServiceProperties`) when it
  is the service's own state as close compares it (saved, not an alias, a reference, world-space
  or `ShowDevelopmentGui`) and a plugin can set it. One a plugin cannot set, or with no JSON form,
  goes in a properties change with no values, which Hangar answers with where to set it.
- Keep Studio sends every own property a hydrate found apart, not only the first.
- Import place's export carries each service's own properties as its root's `properties`.

Hangar reads each value against the service's class as a project file's, keeps the ones that
differ from the files (or the class default), and writes them as any property: the `$path`
folder's `init.meta.json` with `"className"`, or the node's `$properties` through the CST edit,
leaving out what the root project's syncback rules leave to Studio (`ignoreProperties`) and the
keys a `$path` node's own `$properties` set. Nothing is gated: an older bridge's properties change
still comes without values and is refused as before.

## Attach

Whichever process owns a bridge port, the Hangar app or `hangar-sync serve`, answers the control API
(`crates/control`) for it, so another process (an agent tool such as Hangar MCP) can run commands in
the connected Studio without hosting the bridge itself.

Finding the owner: `Client::for_bridge(port)` reads `<data>/control-<port>.json` (written by
`hangar-sync serve`, removed on Ctrl+C), else the app's `<data>/control.json` when its `bridge` field
is that port. Both hold `{ "port", "token", "pid", "bridge" }`. A file left by a host that crashed
answers `NotRunning`. `<data>` is `HANGAR_DATA_DIR`, else `%LOCALAPPDATA%\Hangar`,
`~/Library/Application Support/Hangar` or `$XDG_DATA_HOME/Hangar` (`~/.local/share/Hangar`).

Calls: `POST http://127.0.0.1:<port>/call` with `Authorization: Bearer <token>` and `{ "op",
"session", "args" }`; the reply is the call's JSON, or `{ "error" }` with a status. A body holds
about 44 MB at most (`MAX_BODY`), room for a 32 MB model (`MAX_MODEL`) that `instance load` sends
base64; Hangar MCP refuses a larger model file before sending it. Start with
`register` (`{ client: { name, version }, cwd, pid }`), which answers `{ session, workspace, host }`
(`app`, `sync`, or `studio` for a host with nothing to sync), then:

| op | args | reply |
| --- | --- | --- |
| `run_luau` | `{ "code", "context": "edit" \| "server", "timeout" }` | `{ ok, value, output }`; Edit Luau runs after the barrier, stopped after `timeout` seconds (60 by default, 600 at most) |
| `sync` | `{ "action": "barrier" }` | `{ synced, note }` once every Studio applied the latest file change (10 s at most); `note`, once per Studio, names properties it keeps as its own (see Sync barrier) |
| `sync` | `{ "action": "status" }` | `{ targets: [{ state, revision, studios, diverged, journal, ... }], studios }` |
| `sync` | `{ "action": "resolve", "keys": [], "keep": "files" \| "studio" }` | `{ resolved }`; no keys resolves every divergence |
| `sync` | `import` (`studio`, `path`, `name`), `select` (`path`), `build` (`path`) | as in the app |
| `studio` | `{ "tool": "tree" \| "set" \| ..., "args", "context" }` | `{ result, wrote }`, see Bridge 8 |
| `playtest` | `{ "action": "start", "players": 1 }` or `{ "action": "stop" }` | `{ running, players }` |
| `output` | `{ "after", "limit", "level", "oldest" }` | `{ lines: [{ seq, level, context, text, plugin }] }`, the newest `limit` unless `oldest`; `plugin` marks a line another Studio plugin printed (its stack, or HttpService naming a plugin id); warnings and errors outlast other lines (500 beyond the 2000 kept); Hangar MCP's `studio_output` keeps `after` per session |
| `render` | `{ "instance", "width", "context", "player", "format", "quality", "devices", "seconds", "frames" }` | `{ images: [{ path, width, height, label }], storyboard }` |

The app answers these for the session's lane and everything else it offers; `hangar-sync serve`
answers them for its one project (`Attach`) and refuses the app's other calls (the task, Open Cloud,
lanes, skills) with 404 "This host does not offer ...". Rust callers use `Client::call` with
the typed calls (`RunLuau`, `SyncCall::Barrier`, ...).

When no process owns the port, Hangar MCP hosts the bridge itself with sync off: a `Server` with
its own `Host`, `listen(port)`, and a target added with no project file
(`add_target(&id, folder, None)`), answered by `Attach::new(server, id)` behind its own control API
(`control-<port>.json`), which the session then calls like any other host. Other sessions on that
port register with it; when it ends, the next call of another session finds no host and hosts the
port itself. Its Studios connect with the widget and get the Studio tools, Luau, playtests, Output
and import; there is nothing to sync, so the barrier passes at once. A machine with the app
(`account.json` in the data folder) never hosts this way: the session waits for the app.

## hangar-sync

`hangar-sync` is Hangar Sync without the app: one binary (`crates/cli`) on Windows, macOS and Linux,
with no `windows` crate in its tree.

- `serve [project] [--port N] [--one-way] [--open-scripts] [--address IP]`: serve a Rojo project (a folder with a
  `*.project.json`, or the file) on the bridge port, 34881 by default, so pick another while the
  app runs. Two-way sync, the journal, the live `sourcemap.json`, the barrier, playtest sync off,
  Team Create lock, first-connect choice, all as in the app; every Studio that connects syncs this project, unless the project's
  place rules refuse its place (see Place rules; that Studio stays connected for import). It prints what it
  serves, the port, the journal folder, Studios connecting and leaving, sync errors and Studio edits
  written back; nothing else. It serves the control API (Attach) and sleeps between changes.
  `--one-way` turns two-way sync off (see Two-way switch): files reach Studio, Studio's edits stay
  there, as with Rojo's default, and Keep Studio is refused. `--open-scripts` opens a synced script
  you open in Studio in the program the system opens its file with, and closes Studio's editor for
  it, as Rojo's Open Scripts Externally does. A model project (its tree not a DataModel) is refused,
  since there is no place to sync; build it instead. `--address` also listens at that IPv4 address
  (0.0.0.0 for all of them), as `rojo serve --address` does, for Studio in a VM, on another computer
  or outside a container (`bridge::Opened`). A bridge's requests read and write the project, so one
  from anywhere but this machine needs the pairing code serve prints (10 letters, new each run) in
  its `Hangar-Code` header, or gets 403. Only the flag opens the port: a project file never does,
  so a cloned repository cannot. Studio refuses private IP addresses, so the widget's port box
  takes the machine's name with the port and code (`devbox.local:34872 CODE`), or the port and code
  through a port forwarded to localhost; the bridge keeps the host on CoreGui and ServerStorage
  (`HangarHost`, for its playtest's server) and the code in a plugin setting, never in the place.
- `build [project] -o FILE [--watch]`: `.rbxl` or `.rbxlx` for a project rooted at a DataModel,
  `.rbxm` or `.rbxmx` for any other, as `rojo build` writes them (no `HangarId`s). A file error
  (any `Tree::errors`) fails it with nothing written, each listed as `path: message`, as `rojo
  build` fails, so a build never silently lacks a file. `--plugin NAME` (an `.rbxm` or `.rbxmx`
  file name) builds into Studio's Plugins folder (`HANGAR_PLUGINS_DIR` overrides it) instead of
  `-o`, written beside it first so Studio never loads half of it. `--watch` builds again whenever
  the tree or its errors change, until Ctrl+C; while a file has an error the last build stays.
- `sourcemap [project] [-o FILE] [--watch] [--include-non-scripts] [--absolute]`: Rojo's sourcemap
  shape, to stdout without `-o`, paths from the project's folder (full with `--absolute`); `--watch`
  rewrites it whenever it changes. File errors are listed on stderr
  but the map is still written, since luau-lsp is better served by most of one; without `--watch`
  they then fail the command.
- `init [folder]`: a project file with a baseplate, server, client and shared folders, a script in
  each, and a `.gitignore` that also leaves out Studio's place lock files.
- `import [folder] [--port N] [--name NAME] [--studio PLACE]`: a project from the place open in
  Studio, through the port's owner when one runs (the app imports into any empty folder, in a game
  or not), else hosting the bridge until a Studio connects. With several Studios connected,
  `--studio` names one by its place name or bridge id; without it the import is refused.
- `run CODE|FILE [--port N] [--context edit|server|client] [--timeout S]`: runs Luau (a file's,
  when the argument is one) in the Studio of whatever serves the port, `hangar-sync serve` or the
  app, through its control API (Attach, a session in the current folder): Edit mode after the
  barrier, or a running playtest's server or first client. Prints what it printed, then what it
  returned (a string as it is, else JSON) on stdout, and files two-way sync wrote for its edits on
  stderr; fails with its error.
- `playtest start|stop [--players N]`: starts (0 players the server only, 1 solo, 2 to 8 clients;
  1 by default) or stops a playtest there. `playtest run [CODE|FILE] [--players N] [--timeout S]`
  is one playtest: start, wait for the players to spawn, run the code in its server, stop whatever
  happened, then print how it ended, its Output since the start (`[server]` and `[client]` lines,
  other plugins' left out) and the code's result. It fails when the playtest does not start or
  stop or the code fails; a game that ends the playtest itself (StudioTestService:EndTest) is fine.
- `syncback [project] --input FILE [--dry-run]`: write what a place or model file holds that the
  files do not, without Studio, as Rojo 7.7's `rojo syncback` does (see Syncback). `.rbxl` or
  `.rbxlx` for a project rooted at a DataModel, `.rbxm` or `.rbxmx` (one instance at its root) for
  any other. It prints each file it wrote, created or deleted, what it left out and why, and the
  journal folder (`serve`'s for that project). `--dry-run` prints what it would write and writes
  nothing. A project with load errors is refused, since what it fails to read would look missing;
  a file that could not be written exits nonzero.
- `upload PLACE --replace [--env live|test] [--saved]`: builds a place of the game the current
  folder is in from its files alone and publishes it (`--saved`: a new version, unpublished), as
  `rojo upload` does, but through the Hangar app: a session of its own sends the same gated
  `ActionRequest` (`CloudCall::Publish`) an agent's publish sends, so the Open Cloud key stays in
  the app and the game's Publish rule decides; Ask waits for the user in the window, and Deny or
  no key fails with why. `--replace` is the confirm an agent passes as `replace`: the place
  becomes only what the files hold. Without the app running it fails; `hangar-sync serve` holds no
  keys.
- `plugin install`: writes `HangarBridge.rbxm` into Studio's Plugins folder (`HANGAR_PLUGINS_DIR`
  overrides it). Open Studios reload it.

## Phases

1. Files to Studio: project loader, tree, diff, build, sourcemap, bridge apply, barrier, sync modes
   (Hangar, Rojo, Argon, Custom, None). Places and lanes sync with Hangar by default. Checked against
   `rojo build` on real projects (built by both, trees compared).
2. Studio to files: bridge watcher, writeback, journal of overwritten files, divergence list on
   connect, Studio edits in the session timeline. Engine, bridge 5, core and MCP done; the window
   is next.
3. Protected places, Import place, playtest sync, luau-lsp check, render, Team Create lock,
   Terrain.MaterialColors, select in Studio from a file and the Studio selection. Engine, bridge 6,
   core and MCP done; the window is next.
4. Standalone: the server split out of places (`crates/server`), `hangar-sync`, the bridge 7 widget
   with the first-connect choice (the files no longer silently lose on hydrate), and Attach.
5. Hangar MCP: Studio tools in bridge 8 with their writes landing in files, one MCP binary for the
   app, `hangar-sync serve` or no host, luau-lsp check in the MCP.
6. Smaller agent context: batches, subtrees and multi-path changes in bridge 9, non-default
   inspect, collapsed trees, an Output cursor, one-call playtest runs, inline renders, shorter tool
   schemas; the widget in Studio's theme.
7. Tested on cold agents: bridge 10 takes the paths and values they write first, and a playtest
   run returns what its code printed.
