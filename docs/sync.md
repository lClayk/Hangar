# Hangar Sync

Hangar's own sync engine: it keeps Studio and a game's files in step, both ways, without a separate
server process. It reads Rojo projects unchanged, so a repo can switch between Hangar and Rojo freely.
Rojo, Argon and other tools stay available per place; Hangar then runs their server and their own
plugin connects.

## Pieces

- `crates/sync` (`hangar-sync`): pure engine, no networking. Loads a Rojo project, builds an instance
  tree (rbx-dom `WeakDom`) where every node knows the file that owns it, reloads only what changed and
  turns it into a `Patch`, builds place and model files, writes the sourcemap. It follows Rojo 7's
  rules, including `emitLegacyScripts` defaulting to true (`.client.luau` is a LocalScript unless a
  project sets it to false). Later: turns Studio changes into file writes.
- `crates/places`: runs a target in a sync mode (`SyncMode` per place in core; lanes follow their
  place). In Hangar mode it holds a `hangar_sync::Tree` and a watcher instead of a `rojo serve`
  process, builds the target's place file in process (`place_file` with `HangarToken` and
  `HangarPort`), sends patches to the target's Studios through the bridge poll, tracks the revision
  each Studio applied, and writes `sourcemap.json` beside the project file whenever the tree changes.
  Rojo, Argon and Custom run that tool's serve command in a kill-on-close job; None runs nothing.
- `HangarBridge` plugin: a standalone plugin (no longer a patch of Rojo's plugin), built by Hangar in
  process (`install::bridge_plugin`: the `HangarBridge` Script with its `Sync` ModuleScript). Besides
  Luau, playtests and Output it applies patches, and later watches synced trees and sends changes back.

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
- A Studio that did not open Hangar's build gets a `hydrate` message on its first poll: the synced
  services as `{ id, name, className, children }`. That is a published place, a reloaded plugin (a new
  bridge id from a Studio Hangar knows), a Studio that outlived a restart of Hangar, a Studio of a
  target whose sync restarted, one too far behind for the patches Hangar keeps (256), and one whose
  patch failed. The bridge matches children by name and class in order, reports the counts
  (`hydrated`), and changes nothing in the place: matched instances keep their Studio content until
  their file changes, and missing ones are not added. A hydrate resets the bridge's `synced`.
  (Making files win on hydrate, and removing Studio-only instances after the user accepts, are left
  for later.)

## Bridge messages (Hangar mode)

The poll answer can carry `sync`, applied before any command:

```json
{ "sync": { "revision": 7,
    "removed": ["id"],
    "added":   [{ "parent": "id", "model": "<base64 rbxm, HangarId on every instance>" }],
    "updated": [{ "id": "id", "name": "New", "source": "print(1)",
                  "model": "<base64 rbxm of the instance alone, no children>" }] } }
```

- Order: removed, then added (parents before children, each model a whole subtree), then updated.
- Revisions count the tree's changes since its sync started, from 1. Hangar sends a Studio one patch
  per poll answer, the next it lacks, and answers a held poll as soon as a patch is queued.
- `removed` instances are parented to nil, not destroyed, so undo can bring them back.
- `updated`: `source` when only that changed (`name` is never set yet: a rename is a new id);
  `model` when other properties, attributes or tags changed. The bridge copies writable properties
  (not `Parent`), attributes and tags from the model onto the live instance. Ref properties are not
  copied on update (the model holds the instance alone). When a readable but not writable property
  differs (`MeshId`), it replaces the instance, moving its children and keeping its id.
- One `ChangeHistoryService` recording per patch ("Hangar sync"), so one undo reverts it, except
  script `Source` edits, which Studio keeps out of undo.
- The next poll reports `"synced": 7` (the last revision applied) or `"syncError": "..."`. A failed
  patch was undone whole; Hangar shows the error on the target until a later patch applies, and
  hydrates that Studio again so later patches find their instances.
- A bridge older than 4 cannot sync. Hangar shows its Studio as needing a bridge update instead of
  waiting on it, and sends it no `sync` or `hydrate`.

## Sync barrier

`run_luau` (Edit mode) and starting a playtest first flush the watcher, then wait (10 s at most)
until every Studio of the target reports `synced >= revision`. An agent that edits a file and then
runs Luau always runs against its edit. A Studio with an old bridge or a failed patch fails the
barrier at once with that reason; a timeout names the revision the Studio is at.

## Ownership (writeback, phase 2)

- Script file: its Source and name. `.meta.json`: properties, attributes and tags of the script or
  directory beside it.
- `.model.json`, `.rbxm`, `.rbxmx`: the whole subtree inside. A Studio edit rewrites that file.
- A new instance under a directory-backed folder: a new file (script `.luau`, folder a directory,
  other `.model.json`; `.rbxm` only when JSON cannot hold it).
- Under `$ignoreUnknownInstances`: Studio owns it; never written to files.

## Phases

1. Files to Studio: project loader, tree, diff, build, sourcemap, bridge apply, barrier, sync modes
   (Hangar, Rojo, Argon, Custom, None). Places and lanes sync with Hangar by default. Checked against
   `rojo build` on real projects (built by both, trees compared).
2. Studio to files: bridge watcher, writeback, journal of overwritten files, divergence list on
   connect, Studio edits in the session timeline.
3. Files win on hydrate; protected places; Import place; playtest sync; luau-lsp check;
   render instance; Team Create lock; Terrain.MaterialColors; select in Studio from a file.
