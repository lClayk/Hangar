--!strict
-- SPDX-License-Identifier: MPL-2.0
-- Hangar Sync in an Edit-mode Studio, and with playtest sync in a playtest's server (docs/sync.md).
-- The bridge calls it; it reaches Hangar only through the `send` function the bridge hands
-- Sync.watch. A playtest's server only matches and applies; it never watches.
--
-- Hangar names every synced instance by an id. This module keeps the id <-> Instance map:
-- - Sync.collect, once on activation: a place file Hangar built stamps each synced instance with
--   the HangarId attribute; record and remove them all, so they are never saved or published.
-- - Sync.hydrate: a Studio that did not open Hangar's build matches Hangar's tree by name and class,
--   and finds where it and the files disagree: script sources, and the properties, attributes and
--   tags the files set (bridge 20).
-- - Sync.apply: a patch (removed, added, updated) in one undo step.
-- Patches and trees come from Hangar's poll answer and are validated as untrusted input.
--
-- Two-way sync (Sync.watch): edits the user makes to synced instances go back to Hangar, which
-- writes them to files. Watched are the instances in the map, and what is added under those whose
-- children the files own; subtrees Studio owns (ignoreUnknownInstances) are never watched. Each
-- watched instance has a Changed and an AttributeChanged connection, each watched service one
-- DescendantAdded for new children, plus one pair of connections per tag; nothing runs per frame,
-- and a hydrate keeps the connections of instances that stay in the map. Edits are
-- sent once they settle (BATCH seconds without one, MAX_WAIT at most), one batch at a time: Source
-- and Name as text, properties, attributes and tags as a copy of the instance alone, references by
-- the ids they point at, additions and moves as models, removals by id. Hangar answers the new ids
-- of what was renamed, moved and added. Changes Hangar makes here (patches) are never sent back:
-- see quietly. Watching changes nothing in the place, so undo works as always, and an undo is an
-- edit like any other, except an undo of a Hangar sync step: that would write old file versions
-- back, so it is not sent, and this Studio matches the files again (as when an answer is lost).

local ChangeHistoryService = game:GetService("ChangeHistoryService")
local CollectionService = game:GetService("CollectionService")
local RunService = game:GetService("RunService")
local EncodingService = game:GetService("EncodingService")
local ReflectionService = game:GetService("ReflectionService")
local SerializationService = game:GetService("SerializationService")

local ID_ATTRIBUTE = "HangarId"
-- A saved pivot, which Hangar stamps on what it sends: a Model's WorldPivotData, a part's
-- PivotOffset. A place file Studio opens can lose WorldPivotData (every pivot at the bounding box
-- center), so the bridge sets each from it once the instance is in place. A "__" name: older
-- bridges never send it back.
local PIVOT_ATTRIBUTE = "__HangarPivot"
-- Attributes the bridge itself keeps on ServerStorage (see HangarBridge.luau).
local BRIDGE_MARKERS = {
	HangarId = true,
	HangarToken = true,
	HangarActive = true,
	HangarPort = true,
	HangarPlace = true,
	HangarBase = true,
}
-- How long edits wait to be sent together: a batch goes once BATCH passes without an edit, or
-- MAX_WAIT after its first, so dragging a part in a big model file rewrites it every few seconds,
-- not every frame.
local BATCH = 0.3
local MAX_WAIT = 2
-- Instances with at most this many descendants are copied by Clone, which keeps every saved
-- property exactly; larger ones by a new instance, so an edit never clones a whole map.
local CLONE_LIMIT = 64
-- The undo steps Hangar records for its own changes to the place (see `recorded`, Sync.collect).
local SYNC_STEPS = { ["Hangar sync"] = true, ["Hangar: keep files"] = true, ["Hangar pivots"] = true }
-- The most divergences of each kind a hydrate lists (a map of 15,000 loose parts would make a poll
-- too big to send); the rest are only counted.
local MAX_LISTED = 1000

export type Counts = { matched: number, missing: number, extra: number }
-- `capped`: a list stopped at MAX_LISTED, so more divergences remain than it names.
type Difference = { id: string, property: string, studio: string? }
export type Diverged = {
	differs: { string },
	details: { Difference }?,
	missing: { string },
	extra: { any },
	capped: boolean?,
}

local Sync = {}

-- The instances Hangar synced, by id, and each one's id.
local ids: { [string]: Instance } = {}
local idOf: { [Instance]: string } = {}
-- Ids whose Studio-only children Studio owns (ignoreUnknownInstances); nil until Hangar says.
local owned: { [string]: boolean }? = nil
-- Studio-only instances the last hydrate found where files own the children, by key, until resolved.
local extras: { [string]: Instance } = {}
-- First property that differed, or "@" when only attributes or tags differed.
-- Keep Studio sends the copy and only reports a service property if one really differed.
local statesDiffer: { [string]: string } = {}
-- Every own property of a service that differed, by id: Keep Studio sends their values.
local servicesDiffer: { [string]: { [string]: boolean } } = {}
-- A service's own properties and attributes ("@" and its name), by name (see stateOf).
type ServiceState = { [string]: any }
-- What this Studio opened Hangar's build with (bridge 21, Sync.studioOnly), taken once per place by
-- Sync.collect, so that closing a lane's Studio can tell whether every edit made since is accounted
-- for: written to a file by two-way sync, saved as a model or TerrainRegion at close, or overwritten
-- by Hangar's own write from the files. `baseline`: what was in the place outside the map, what
-- Studio makes itself (a Camera, Terrain, chat settings) and, `published`, the published place's own
-- instances (a published lane), never taken for work done here. `cells`: Terrain's non-empty cells
-- then, and `mark`, Terrain as markOf read it then, with `terrainChanged` once it may have changed
-- (see Sync.checkTerrain), and `terrainSum`, Terrain's digest as the place opened, taken in the
-- background (see Sync.collect) and nil until then.
-- `changed`: in a published lane, the first edit seen to the place's own
-- instances, which closing cannot save (see watchOpened). `services`: the exported services' own
-- state then, by name, which Hangar's writes from the files move along (see absorb). `unwritten`:
-- edits to synced instances two-way sync did not write (see Unwritten), by id and what changed
-- (keyed as Dirty's `props`, or "Name", "Source", "Parent"), each as Studio names it, until the
-- files write that much of the instance (see noteWrites and overwritten); closing has Hangar check
-- the rest against the files (see Sync.studioOnly). A record an older bridge left lacks
-- `unwritten` or `services`, so an edit made before the update may have gone unseen: closing says
-- it cannot tell. Kept in `shared` too, which a reloaded plugin (an updated bridge) finds again.
-- Nil when this Studio opened no such build (a published place) or `shared` did not outlive a reload.
type Opened = {
	place: DataModel,
	baseline: { [Instance]: boolean },
	cells: number,
	published: boolean,
	mark: string?,
	terrainChanged: boolean?,
	terrainSum: string?,
	changed: string?,
	services: { [string]: ServiceState }?,
	unwritten: { [string]: { [string]: Unwritten } }?,
}
-- Why an edit two-way sync did not write is in the close record (see Opened): Hangar refused it,
-- two-way sync was off so it was never sent (see keepQueued, and sendUnsent once it is on), or
-- Hangar did not answer the batch it went in or one before it, so it may or may not be in the files.
export type Why = "refused" | "unsent" | "unanswered"
-- An edit in the close record: how closing names it (see described), and why it is there.
export type Unwritten = { what: string, why: Why }
-- Terrain's digest (see Opened): a string that two copies of the same voxels share, nil when Terrain
-- cannot be copied. `background`: yield between tiles, so a large map is read without freezing Studio.
export type Digest = (terrain: Terrain, background: boolean) -> string?
local OPENED_KEY = "HangarOpened"
local opened: Opened? = nil
-- Defined with the properties they read (see propertiesOf).
local watchOpened: (record: Opened) -> ()
local stateOfServices: (containers: { string }) -> { [string]: ServiceState }
-- Ids whose references the last hydrate found pointing elsewhere than the files say, with those
-- properties, until resolved: Keep Studio sends them back.
local refsDiffer: { [string]: { [string]: boolean } } = {}

-- Above zero while Hangar changes the place, and through the deferred events that causes.
local applying = 0

-- Whether an attribute is a marker, not part of what the files hold: the bridge's own, and "__"
-- names, other tools' (robloxstudio-mcp sets and clears __MCPTopologyMode on ReplicatedStorage
-- around every playtest). Markers are never sent as edits nor removed by a patch.
local function isMarker(name: string): boolean
	return BRIDGE_MARKERS[name] == true or string.sub(name, 1, 2) == "__"
end

local function setId(id: string, instance: Instance)
	local before = ids[id]
	if before and before ~= instance then
		idOf[before] = nil
	end
	local old = idOf[instance]
	if old and old ~= id then
		ids[old] = nil
	end
	ids[id] = instance
	idOf[instance] = id
end

local function dropId(id: string)
	local instance = ids[id]
	if instance then
		idOf[instance] = nil
		ids[id] = nil
	end
end

-- Run `f` with Hangar's own changes kept from being sent back. Events it causes may be deferred
-- to the end of the frame (Workspace.SignalBehavior), so the guard lifts in a deferred thread
-- queued after them.
local function quietly(f: () -> ())
	applying += 1
	local ok, problem = pcall(f)
	task.defer(function()
		applying -= 1
	end)
	if not ok then
		error(problem, 0)
	end
end

-- For the bridge's own changes to the place, such as the early unlock script, which are never edits.
Sync.quietly = quietly

-- Remove the pivot Hangar stamped on `instance` (see PIVOT_ATTRIBUTE), answering it for a Model or
-- a part.
local function takePivot(instance: Instance): CFrame?
	local pivot = instance:GetAttribute(PIVOT_ATTRIBUTE)
	if pivot == nil then
		return nil
	end
	instance:SetAttribute(PIVOT_ATTRIBUTE, nil)
	local takes = instance:IsA("Model") or instance:IsA("BasePart")
	return if typeof(pivot) == "CFrame" and takes then pivot else nil
end

-- Give each Model and part its saved pivot, once it and its children are in place. A Model with a
-- PrimaryPart takes its pivot from that part's PivotOffset.
local function setPivots(pivots: { [PVInstance]: CFrame })
	for instance, pivot in pivots do
		if instance:IsA("BasePart") then
			(instance :: BasePart).PivotOffset = pivot
		elseif instance:IsA("Model") and (instance :: Model).PrimaryPart == nil then
			(instance :: Model).WorldPivot = pivot
		end
	end
end

-- Record and remove the HangarId of `root` and everything in it. Answers the pivots stamped in it,
-- for setPivots once the subtree is in place.
local function take(root: Instance): { [PVInstance]: CFrame }
	local pivots: { [PVInstance]: CFrame } = {}
	local function one(instance: Instance)
		local id = instance:GetAttribute(ID_ATTRIBUTE)
		if id ~= nil then
			instance:SetAttribute(ID_ATTRIBUTE, nil)
			if type(id) == "string" then
				setId(id, instance)
			end
		end
		local pivot = takePivot(instance)
		if pivot then
			pivots[instance :: PVInstance] = pivot
		end
	end
	one(root)
	for _, instance in root:GetDescendants() do
		one(instance)
	end
	return pivots
end

-- Terrain's non-empty cells, 0 without Terrain.
local function cellsOf(terrain: Terrain?): number
	if not terrain then
		return 0
	end
	local ok, cells = pcall(terrain.CountCells, terrain)
	return if ok and type(cells) == "number" then cells else 0
end

local function terrainOf(): Terrain?
	return game:GetService("Workspace"):FindFirstChildOfClass("Terrain")
end

-- Terrain as far as it reads cheaply, without its voxels: its non-empty cells and the extents its
-- chunks take. Cells added or cleared change it; a repaint does not (see Sync.stepped).
local function markOf(terrain: Terrain?): string
	if not terrain then
		return ""
	end
	local ok, extents = pcall(function()
		return terrain.MaxExtents
	end)
	local cells = cellsOf(terrain)
	return if ok then `{cells} {extents.Min} {extents.Max}` else tostring(cells)
end

-- What an earlier plugin of this place left in `shared` (see opened), checked: other plugins can
-- write there too.
local function openedBefore(): Opened?
	local store: any = shared
	local kept = store[OPENED_KEY]
	if type(kept) ~= "table" or kept.place ~= game then
		return nil
	end
	if type(kept.baseline) ~= "table" or type(kept.cells) ~= "number" or type(kept.published) ~= "boolean" then
		return nil
	end
	local function either(value: any, kind: string): boolean
		return value == nil or type(value) == kind
	end
	local terrainKept = either(kept.mark, "string")
		and either(kept.terrainChanged, "boolean")
		and either(kept.terrainSum, "string")
	local editsKept = either(kept.changed, "string") and either(kept.unwritten, "table")
	if not (terrainKept and editsKept and either(kept.services, "table")) then
		return nil
	end
	-- An earlier build kept how closing names an edit alone, for one Hangar refused.
	for _, kinds in kept.unwritten or {} do
		for key, entry in if type(kinds) == "table" then kinds else {} do
			if type(entry) == "string" then
				kinds[key] = { what = entry, why = "refused" }
			end
		end
	end
	return kept :: Opened
end

-- Note whether Terrain changed from what the place opened with, as far as markOf tells. Called after
-- each undo step that is not Hangar's sync and at close, so cells added in one step and cleared in
-- another still count. Never polled.
function Sync.checkTerrain()
	local record = opened
	if record and not record.terrainChanged and record.mark ~= nil and markOf(terrainOf()) ~= record.mark then
		record.terrainChanged = true
	end
end

-- An undo step named `name` finished (or came first in the history): unless it is Hangar's sync, it
-- may have changed Terrain. One whose name says Terrain counts as a change outright, since a repaint
-- keeps what markOf reads: Roblox's terrain tools name their steps Terrain and the tool. So does any
-- step but Hangar's own tools' (named Hangar) while Terrain's digest is being taken, since it may
-- repaint cells not yet copied (see Sync.collect).
function Sync.stepped(name: string?)
	if name and SYNC_STEPS[name] then
		return
	end
	local record = opened
	if record and name then
		local named = string.find(string.lower(name), "terrain", 1, true) ~= nil
		local taking = record.terrainSum == nil and string.sub(name, 1, 6) ~= "Hangar"
		if named or taking then
			record.terrainChanged = true
		end
	end
	Sync.checkTerrain()
end

-- Agent Luau is about to run in Edit mode (run_luau). Luau that repaints Terrain records no undo
-- step and keeps what markOf reads, and no event tells, so closing compares Terrain's digest with
-- the one taken as the place opened (see Sync.collect). Luau that runs before that digest is ready
-- counts Terrain as changed, since it may repaint cells not yet copied. Never waits for the digest.
function Sync.beforeLuau()
	local record = opened
	if record and record.terrainSum == nil then
		record.terrainChanged = true
	end
end

-- Take Terrain's `digest` for `record` (see Opened) in the background, once, soon after the place
-- opened. What may repaint Terrain meanwhile counts it as changed (see Sync.stepped and
-- Sync.beforeLuau), and so does a Terrain that cannot be copied.
local function takeDigest(record: Opened, digest: Digest)
	local terrain = terrainOf()
	local ok, sum = pcall(function()
		return if terrain then digest(terrain, true) else nil
	end)
	if ok and type(sum) == "string" then
		record.terrainSum = sum
	else
		record.terrainChanged = true
	end
end

-- The rbx binary format's type of a UniqueId property, which each copy of an instance gets anew.
local UNIQUE_ID = 0x1F
-- The magic a zstd frame starts with, read little-endian; other compressed chunks are LZ4 blocks.
local ZSTD_MAGIC = 0xFD2FB528

-- Up to `want` bytes from the start of the chunk data at `at` in `data`, `size` bytes in all and
-- `compressed` bytes stored (0: stored as is). Errors on data that does not decode.
local function chunkStart(data: buffer, at: number, compressed: number, size: number, want: number): buffer
	local out = buffer.create(math.min(want, size))
	local wanted = buffer.len(out)
	if compressed == 0 then
		buffer.copy(out, 0, data, at, wanted)
		return out
	elseif compressed >= 4 and buffer.readu32(data, at) == ZSTD_MAGIC then
		local packed = buffer.create(compressed)
		buffer.copy(packed, 0, data, at, compressed)
		return EncodingService:DecompressBuffer(packed, Enum.CompressionAlgorithm.Zstd)
	end
	-- An LZ4 block, decoded only as far as `want`.
	local o, i, stop = 0, at, at + compressed
	local function length(n: number): number
		if n == 15 then
			repeat
				local more = buffer.readu8(data, i)
				i += 1
				n += more
			until more ~= 255
		end
		return n
	end
	while o < wanted and i < stop do
		local token = buffer.readu8(data, i)
		i += 1
		local literals = length(bit32.rshift(token, 4))
		buffer.copy(out, o, data, i, math.min(literals, wanted - o))
		o, i = o + literals, i + literals
		if o >= wanted or i >= stop then
			break
		end
		local offset = buffer.readu16(data, i)
		i += 2
		if offset == 0 or offset > o then
			error("bad LZ4 offset")
		end
		for _ = 1, length(bit32.band(token, 15)) + 4 do
			if o >= wanted then
				break
			end
			buffer.writeu8(out, o, buffer.readu8(out, o - offset))
			o += 1
		end
	end
	return out
end

-- A digest of `data`, a binary model, that two copies of the same instances share: every chunk but
-- the UniqueId properties (see UNIQUE_ID), hashed. Data that does not read as a model is hashed
-- whole, which can only take an unchanged copy for a changed one.
function Sync.modelSum(data: buffer): string
	local read, kept = pcall(function(): buffer
		local size = buffer.len(data)
		local out = buffer.create(size)
		-- The header: the magic, the format version, class and instance counts.
		buffer.copy(out, 0, data, 0, 32)
		local at, pos = 32, 32
		while pos < size do
			local name = buffer.readstring(data, pos, 4)
			local compressed, length = buffer.readu32(data, pos + 4), buffer.readu32(data, pos + 8)
			local total = 16 + (if compressed == 0 then length else compressed)
			local identity = false
			if name == "PROP" then
				-- Class id, the name's length, the name (well under 200 bytes) and the type.
				local head = chunkStart(data, pos + 16, compressed, length, 209)
				local named = buffer.readu32(head, 4)
				identity = named < 200 and buffer.readu8(head, 8 + named) == UNIQUE_ID
			end
			if not identity then
				buffer.copy(out, at, data, pos, total)
				at += total
			end
			pos += total
		end
		local trimmed = buffer.create(at)
		buffer.copy(trimmed, 0, out, 0, at)
		return trimmed
	end)
	local hashed = if read then kept else data
	return buffer.tostring(EncodingService:ComputeBufferHash(hashed, Enum.HashAlgorithm.Blake3))
end

-- Record the HangarIds of a place file Hangar built, and set its pivots; with any found, note what
-- the place opened with (see opened), unless an earlier plugin of this place did. `published`: it
-- was built over the published place, whose edits are then watched under the services `containers`
-- names (see watchOpened). Terrain with cells has its `digest` taken in the background (see
-- takeDigest). Called whenever the bridge activates.
function Sync.collect(published: boolean, containers: { string }, digest: Digest)
	local pivots: { [PVInstance]: CFrame } = {}
	quietly(function()
		for _, service in game:GetChildren() do
			-- A service a plugin cannot read is skipped, not fatal.
			pcall(function()
				for model, pivot in take(service) do
					pivots[model] = pivot
				end
			end)
		end
	end)
	-- Taken again later, it would count what was made here since as what the place opened with.
	local before = opened
	opened = openedBefore()
	local kept = opened
	if kept and kept ~= before and kept.terrainSum == nil and not kept.terrainChanged and kept.cells > 0 then
		-- An earlier plugin of this place (an updated bridge) never finished Terrain's digest, so a
		-- repaint since may be in a new one.
		kept.terrainChanged = true
	end
	if not opened and next(ids) ~= nil then
		local found: { [Instance]: boolean } = setmetatable({}, { __mode = "k" }) :: any
		-- Only the services `containers` names, the ones Sync.studioOnly saves from: elsewhere
		-- (PluginGuiService with Hangar's own widget, CoreGui) plugins and Studio change what they
		-- like, and nothing there is the place's.
		for _, name in containers do
			local service = game:FindService(name)
			if service then
				pcall(function()
					for _, instance in service:GetDescendants() do
						if not idOf[instance] then
							found[instance] = true
						end
					end
				end)
			end
		end
		local terrain = terrainOf()
		local cells = cellsOf(terrain)
		local record: Opened = {
			place = game,
			baseline = found,
			cells = cells,
			published = published,
			mark = markOf(terrain),
			terrainChanged = false,
			-- Without cells there is nothing to repaint, only cells to add, which markOf tells.
			terrainSum = if cells == 0 then "" else nil,
			services = stateOfServices(containers),
			unwritten = {},
		}
		opened = record
		local store: any = shared
		store[OPENED_KEY] = record
		if cells > 0 then
			task.defer(takeDigest, record, digest)
		end
	end
	if opened then
		watchOpened(opened)
	end
	if next(pivots) ~= nil then
		-- An undo step of its own: unrecorded, Studio would put it into the user's next one.
		local recording = ChangeHistoryService:TryBeginRecording("Hangar pivots")
		quietly(function()
			setPivots(pivots)
		end)
		if recording then
			ChangeHistoryService:FinishRecording(recording, Enum.FinishRecordingOperation.Commit)
		end
	end
end

-- Remove HangarId again where an undo or redo brought it back: Studio put Sync.collect's removal
-- into the user's next undo step (see holdMarkers in HangarBridge.luau). The map keeps its ids.
function Sync.unstamp()
	for instance in idOf do
		if instance:GetAttribute(ID_ATTRIBUTE) ~= nil then
			instance:SetAttribute(ID_ATTRIBUTE, nil)
		end
	end
end

-- How many instances the map holds.
function Sync.count(): number
	local count = 0
	for _ in ids do
		count += 1
	end
	return count
end

-- A script Source's hash, as Hangar computes it for the files (djb2 over its bytes, mod 2^32).
local function sourceHash(source: string): number
	local hash = 5381
	local length = #source
	for start = 1, length, 4096 do
		for _, byte in { string.byte(source, start, math.min(start + 4095, length)) } do
			hash = (hash * 33 + byte) % 4294967296
		end
	end
	return hash
end

-- ------------------------------------------------------------- watching

-- What changed of an instance. `props` names its properties by name, attributes as "@" and the
-- name, tags as "#" and the tag, and "*" for properties not known by name (see Sync.resolve), so a
-- refusal is kept for exactly what changed (see noteWrites). `refs` names the reference properties
-- (bridge 20), `service` a service's own properties that changed, which Studio cannot copy, so
-- they go as values (bridge 25, see serviceValues).
type Dirty = {
	name: boolean?,
	source: boolean?,
	props: { [string]: boolean }?,
	service: { [string]: boolean }?,
	refs: { [string]: boolean }?,
}

local watching = false
-- Posts a batch to Hangar (see Sync.watch); nil while two-way sync is off, when edits are only noted.
local send: ((changes: { any }) -> any?)? = nil
local connections: { [Instance]: { RBXScriptConnection } } = {}
local tagConnections: { RBXScriptConnection } = {}
-- Each watched instance's parent when last sent, to tell a move from a no-op.
local parentAt: { [Instance]: Instance? } = {}
local dirty: { [Instance]: Dirty } = {}
local relocated: { [Instance]: boolean } = {}
-- New instances under synced ones, not sent yet.
local added: { [Instance]: boolean } = {}
-- New instances Hangar did not write (a name a sibling's file has, say): watched, so a rename or a
-- move sends them again.
local refused: { [Instance]: boolean } = {}
local scheduled = false
-- Serialization yields too. Only the thread building this batch can send it and take its answer.
local sending: thread? = nil
-- The command can be cancelled even after edits have left the queue, before a reply.
local keepSending: (() -> ())? = nil
-- What Hangar wrote from the files while a batch waited for its answer, by id (see noteWrites).
local writtenMeanwhile: { [string]: { [string]: boolean } } = {}
-- When the batch waiting to go saw its first edit, and its last.
local firstEdit, lastEdit = 0, 0
-- How many edits this Studio made: closing's change stamp (see Sync.edits). Moved where an edit
-- is seen (mark, markKey, moved, a new instance), never by batching or sending it again.
local edits = 0
local historyConnections: { RBXScriptConnection } = {}
-- Why this Studio's map can no longer be trusted, for the bridge's next poll (Sync.takeRematch).
local rematchWhy: string? = nil
local flush: (resolving: { [Instance]: boolean }?) -> boolean

local function isOwned(instance: Instance): boolean
	local id = idOf[instance]
	return id ~= nil and owned ~= nil and owned[id] == true
end

-- Flush once edits settle: BATCH without one, or MAX_WAIT after the first.
local function settle()
	local now = os.clock()
	local quiet, waited = now - lastEdit, now - firstEdit
	if quiet < BATCH and waited < MAX_WAIT then
		task.delay(math.min(BATCH - quiet, MAX_WAIT - waited), settle)
	else
		flush()
	end
end

local function schedule()
	lastEdit = os.clock()
	if not scheduled then
		scheduled = true
		firstEdit = lastEdit
		task.delay(BATCH, settle)
	end
end

local function mark(instance: Instance, what: "name" | "source")
	if applying > 0 or not watching then
		return
	end
	local entry = dirty[instance]
	if not entry then
		entry = {}
		dirty[instance] = entry
	end
	(entry :: any)[what] = true
	edits += 1
	schedule()
end

-- A property, attribute or tag changed (`set` "props", `key` as Dirty names it), a service's own
-- property ("service"), or a reference property ("refs"), which a copy of the instance alone
-- cannot carry: Hangar is told its name, so the user hears it was not written.
local function markKey(instance: Instance, set: "props" | "service" | "refs", key: string)
	if applying > 0 or not watching then
		return
	end
	local entry: Dirty = dirty[instance] or {}
	local keys: { [string]: boolean } = (entry :: any)[set] or {}
	keys[key] = true;
	(entry :: any)[set] = keys
	dirty[instance] = entry
	edits += 1
	schedule()
end

-- A class's properties: see propertiesOf. `refs` are the readable ones that hold an Instance,
-- `saved` the ones a save keeps.
type Properties = {
	writable: { string },
	copied: { string },
	fixed: { string },
	tracked: { [string]: boolean },
	refs: { [string]: boolean },
	saved: { [string]: boolean },
}
local classes: { [string]: Properties } = {}

-- A class's properties: writable ones (not Parent), and saved read-only ones (MeshContent,
-- Script.RunContext) that only a new instance can change. Computed read-only properties
-- (AssemblyMass, AbsoluteSize) are left out: they differ on an unparented copy, and their changes
-- are not edits. `copied` are the writable ones an update copies from its unparented copy: not the
-- unsaved world-space ones (an Attachment's WorldCFrame, a Model's WorldPivot), which the copy
-- works out without its parent part or children, and which would move the live instance.
local function propertiesOf(className: string): Properties
	local cached = classes[className]
	if cached then
		return cached
	end
	local properties: Properties = { writable = {}, copied = {}, fixed = {}, tracked = {}, refs = {}, saved = {} }
	for _, property in ReflectionService:GetPropertiesOfClass(className) do
		local permits = property.Permits
		if permits and permits.Read ~= nil and property.Name ~= "Parent" then
			if property.Type and property.Type.InstanceType ~= nil then
				properties.refs[property.Name] = true
			end
			if property.Serialized == true then
				properties.saved[property.Name] = true
			end
			if permits.Write ~= nil then
				table.insert(properties.writable, property.Name)
				if string.sub(property.Name, 1, 5) ~= "World" or property.Serialized == true then
					table.insert(properties.copied, property.Name)
				end
				properties.tracked[property.Name] = true
			elseif property.Serialized then
				table.insert(properties.fixed, property.Name)
				properties.tracked[property.Name] = true
			end
		end
	end
	classes[className] = properties
	return properties
end

-- What watches a published lane's own instances until their first edit (see watchOpened).
local openedConnections: { RBXScriptConnection } = {}

-- In a published lane, note in `record.changed` the first edit to what the place opened with, which
-- closing cannot save: a baseline instance renamed, moved, removed, tagged, or a property or
-- attribute set. The baseline holds only the exported services' instances (see Sync.collect);
-- those services' own state is compared at close in any lane instead (see Sync.studioOnly). Not
-- edits, so not watched:
-- - Hangar's own changes (`applying`) and its markers;
-- - a Camera and what is in it: Studio moves its view;
-- - what is not Archivable (Hangar's sync lock): never saved, so closing loses none of it;
-- - computed and world-space properties, which move with their part, but for a Model's WorldPivot,
--   which the pivot tools set on its own.
-- Event driven: a Changed and an AttributeChanged per instance and two signals per tag, all dropped
-- at the first edit. A record an older bridge left is not watched: Sync.studioOnly says it cannot tell.
watchOpened = function(record: Opened)
	if not record.published or record.unwritten == nil or record.changed ~= nil or #openedConnections > 0 then
		return
	end
	local function note(instance: Instance, what: string)
		if applying > 0 or record.changed ~= nil then
			return
		end
		record.changed = `{instance:GetFullName()} ({what})`
		for _, connection in openedConnections do
			connection:Disconnect()
		end
		table.clear(openedConnections)
	end
	local function on(signal: RBXScriptSignal, handler: (...any) -> ())
		table.insert(openedConnections, signal:Connect(handler))
	end
	local function watch(instance: Instance)
		if instance:IsA("Camera") or instance:FindFirstAncestorOfClass("Camera") then
			return
		end
		if instance:IsA("ValueBase") then
			-- A ValueBase's Changed fires only for Value.
			on(instance.Changed, function()
				note(instance, "Value")
			end)
			for _, property in { "Name", "Parent" } do
				on(instance:GetPropertyChangedSignal(property), function()
					note(instance, property)
				end)
			end
		else
			local tracked = propertiesOf(instance.ClassName).tracked
			on(instance.Changed, function(property: string)
				local world = string.sub(property, 1, 5) == "World" and property ~= "WorldPivot"
				local edit = property == "Parent" or (tracked[property] and not world)
				if edit then
					note(instance, property)
				end
			end)
		end
		on(instance.AttributeChanged, function(name: string)
			if not isMarker(name) then
				note(instance, `attribute {name}`)
			end
		end)
	end
	for instance in record.baseline do
		if instance.Archivable then
			pcall(watch, instance)
		end
	end
	-- Tags fire neither Changed nor AttributeChanged: CollectionService's signals per tag, as the
	-- sync's own watchTag. A tag new to the place fires TagAdded once its first instance has it.
	local function tagged(tag: string, what: string)
		return function(instance: Instance)
			if record.baseline[instance] then
				note(instance, `tag {tag} {what}`)
			end
		end
	end
	local function watchTag(tag: string)
		on(CollectionService:GetInstanceAddedSignal(tag), tagged(tag, "added"))
		on(CollectionService:GetInstanceRemovedSignal(tag), tagged(tag, "removed"))
	end
	for _, tag in CollectionService:GetAllTags() do
		watchTag(tag)
	end
	on(CollectionService.TagAdded, function(tag: string)
		watchTag(tag)
		for _, instance in CollectionService:GetTagged(tag) do
			tagged(tag, "added")(instance)
		end
	end)
end

local function moved(instance: Instance)
	if applying > 0 or not watching then
		return
	end
	relocated[instance] = true
	edits += 1
	schedule()
end

local watchOne: (instance: Instance) -> ()

-- A child appeared under a watched instance whose children the files own: an edit either way. With
-- two-way sync off it is left alone: closing saves what is new (see Sync.studioOnly).
local function childAdded(child: Instance)
	if applying > 0 or not watching or idOf[child] or connections[child] or not child.Archivable then
		return
	end
	edits += 1
	if not send then
		return
	end
	added[child] = true
	watchOne(child)
	for _, descendant in child:GetDescendants() do
		if descendant.Archivable then
			watchOne(descendant)
		end
	end
	schedule()
end

watchOne = function(instance: Instance)
	if connections[instance] then
		return
	end
	local list = {}
	parentAt[instance] = instance.Parent
	if instance:IsA("ValueBase") then
		-- A ValueBase's Changed fires only for Value, a reference on an ObjectValue.
		local ref = propertiesOf(instance.ClassName).refs.Value == true
		table.insert(
			list,
			instance.Changed:Connect(function()
				markKey(instance, if ref then "refs" else "props", "Value")
			end)
		)
		table.insert(
			list,
			instance:GetPropertyChangedSignal("Name"):Connect(function()
				mark(instance, "name")
			end)
		)
		table.insert(
			list,
			instance.AncestryChanged:Connect(function(child)
				if child == instance then
					moved(instance)
				end
			end)
		)
	else
		local properties = propertiesOf(instance.ClassName)
		local tracked, refs = properties.tracked, properties.refs
		table.insert(
			list,
			instance.Changed:Connect(function(property: string)
				if property == "Name" then
					mark(instance, "name")
				elseif property == "Parent" then
					moved(instance)
				elseif property == "Source" then
					mark(instance, "source")
				elseif refs[property] then
					markKey(instance, "refs", property)
				elseif tracked[property] and instance.Parent == game then
					-- Studio cannot copy a service: its own properties go as values (see serviceValues).
					markKey(instance, "service", property)
				elseif tracked[property] then
					markKey(instance, "props", property)
				end
			end)
		)
	end
	table.insert(
		list,
		instance.AttributeChanged:Connect(function(name: string)
			if not isMarker(name) then
				markKey(instance, "props", "@" .. name)
			end
		end)
	)
	-- New children of watched instances, through one DescendantAdded per service rather than a
	-- ChildAdded on each instance: a map of many thousands of parts would hold one per part.
	if instance.Parent == game then
		table.insert(
			list,
			instance.DescendantAdded:Connect(function(descendant: Instance)
				local parent = descendant.Parent
				if parent and connections[parent] and not isOwned(parent) then
					childAdded(descendant)
				elseif applying == 0 and descendant.Archivable and not idOf[descendant] then
					-- Studio-only anywhere else, which closing saves too (see Sync.studioOnly).
					edits += 1
				end
			end)
		)
	end
	connections[instance] = list
end

local function unwatchOne(instance: Instance)
	local list = connections[instance]
	if list then
		for _, connection in list do
			connection:Disconnect()
		end
	end
	connections[instance] = nil
	parentAt[instance] = nil
	dirty[instance] = nil
	relocated[instance] = nil
	added[instance] = nil
	refused[instance] = nil
end

-- Watch `root` and the synced instances in it.
local function watchTree(root: Instance)
	if not watching then
		return
	end
	if idOf[root] then
		watchOne(root)
	end
	for _, instance in root:GetDescendants() do
		if idOf[instance] then
			watchOne(instance)
		end
	end
end

-- Forget `root` and everything in it: unmapped and unwatched.
local function forget(root: Instance)
	local function one(instance: Instance)
		local id = idOf[instance]
		if id then
			dropId(id)
		end
		unwatchOne(instance)
	end
	one(root)
	for _, instance in root:GetDescendants() do
		one(instance)
	end
end

-- An instance and its descendants as a serializer keeps them, depth first: the order Hangar
-- answers new ids in.
local function preorder(root: Instance): { Instance }
	local out = {}
	local function walk(instance: Instance)
		table.insert(out, instance)
		for _, child in instance:GetChildren() do
			if child.Archivable then
				walk(child)
			end
		end
	end
	walk(root)
	return out
end

local function encode(instances: { Instance }): string?
	local ok, result = pcall(function()
		local data = SerializationService:SerializeInstancesAsync(instances)
		return buffer.tostring(EncodingService:Base64Encode(data))
	end)
	return if ok then result else nil
end

local function index(instance: any, name: string): any
	return instance[name]
end

-- Read a property, false where Luau cannot (no closure per read: a hydrate reads many).
local function read(instance: Instance, name: string): (boolean, any)
	return pcall(index, instance, name)
end

-- Properties Studio sets as the user views the place, not edits: View > UI toggles this one.
local VIEW_STATE = { ShowDevelopmentGui = true }

-- Service properties that show another one, by class: a save keeps only what they show, so they
-- count as it (Lighting's ClockTime is its TimeOfDay as a number).
local ALIASES: { [string]: { [string]: string } } = { Lighting = { ClockTime = "TimeOfDay" } }

-- Whether two values read the same: by text too, so NaN, or a datatype that would compare by
-- reference, reads the same.
local function same(a: any, b: any): boolean
	return a == b or (typeof(a) == typeof(b) and tostring(a) == tostring(b))
end

-- Whether a save keeps `property` of a service of `className` as its own state: saved, but not an
-- alias, a reference, a world-space one or VIEW_STATE.
local function ownState(className: string, property: string): boolean
	local properties = propertiesOf(className)
	local aliases = ALIASES[className] or {}
	local world = string.sub(property, 1, 5) == "World"
	local kept = properties.saved[property] and not aliases[property]
	return kept == true and not (properties.refs[property] or VIEW_STATE[property] or world)
end

-- A service's own state as a save keeps it: each property of ownState a plugin can set or read,
-- and each attribute but markers as "@" and its name. Studio cannot copy a service, so closing
-- compares this with the state at open (see Sync.studioOnly) instead of watching: a handful of
-- reads, and no connection at all.
local function stateOf(service: Instance): ServiceState
	local state: ServiceState = {}
	for property in propertiesOf(service.ClassName).tracked do
		if ownState(service.ClassName, property) then
			local ok, value = read(service, property)
			if ok and value ~= nil then
				state[property] = value
			end
		end
	end
	for attribute, value in service:GetAttributes() do
		if not isMarker(attribute) then
			state["@" .. attribute] = value
		end
	end
	return state
end

-- The own state of each service `containers` names, by name (see stateOf).
stateOfServices = function(containers: { string }): { [string]: ServiceState }
	local states: { [string]: ServiceState } = {}
	for _, name in containers do
		local service = game:FindService(name)
		if service then
			states[name] = stateOf(service)
		end
	end
	return states
end

-- `list` when every number in it is finite: JSON holds no NaN or infinity.
local function finite(list: { number }): { number }?
	for _, x in list do
		if x ~= x or x == math.huge or x == -math.huge then
			return nil
		end
	end
	return list
end

-- A value as a project file writes it, in the forms fromJson reads from a patch's `properties`, so
-- a service's own properties go back to Hangar as they come from it (bridge 25). nil for a type
-- with no such form.
local function toJson(value: any): any
	local kind = typeof(value)
	if kind == "boolean" or kind == "string" then
		return value
	elseif kind == "number" then
		local one = finite({ value })
		return if one then one[1] else nil
	elseif kind == "EnumItem" then
		return value.Name
	elseif kind == "Color3" then
		return finite({ value.R, value.G, value.B })
	elseif kind == "Vector3" then
		return finite({ value.X, value.Y, value.Z })
	elseif kind == "Vector2" then
		return finite({ value.X, value.Y })
	elseif kind == "UDim" then
		return finite({ value.Scale, value.Offset })
	elseif kind == "UDim2" then
		local x, y = finite({ value.X.Scale, value.X.Offset }), finite({ value.Y.Scale, value.Y.Offset })
		return if x and y then { x, y } else nil
	elseif kind == "NumberRange" then
		return finite({ value.Min, value.Max })
	elseif kind == "CFrame" then
		return finite({ value:GetComponents() })
	elseif kind == "Font" then
		return { family = value.Family, weight = value.Weight.Name, style = value.Style.Name }
	end
	return nil
end

-- The values of a service's own properties `keys` names (see toJson), and the names of those it
-- cannot send: one a plugin cannot set, or of a type with no JSON form. Hangar answers where those
-- are set. Its name, aliases, references, world-space ones, VIEW_STATE and what a save does not
-- keep are no edits of the service's own, so they go nowhere.
local function serviceValues(service: Instance, keys: { [string]: boolean }): ({ [string]: any }, { string })
	local values, unsent = {}, {}
	local className = service.ClassName
	local properties = propertiesOf(className)
	for key in keys do
		local known = properties.tracked[key] == true
		local aside = key == "Name" or (ALIASES[className] or {})[key] or VIEW_STATE[key] or properties.refs[key]
		if aside or (known and not ownState(className, key)) then
			continue
		end
		local ok, value = read(service, key)
		local json = if ok and known and not table.find(properties.fixed, key) then toJson(value) else nil
		if json ~= nil then
			values[key] = json
		else
			table.insert(unsent, key)
		end
	end
	table.sort(unsent)
	return values, unsent
end

-- A service's own properties a plugin can set, as values (see serviceValues): Import place writes
-- those not at their default as two-way sync writes an edit of one (bridge 25).
function Sync.ownProperties(service: Instance): { [string]: any }
	local keys = {}
	for property in propertiesOf(service.ClassName).tracked do
		keys[property] = true
	end
	return (serviceValues(service, keys))
end

-- What Hangar wrote of an instance, keyed as Dirty's `props` are, with "Name", "Source" and
-- "Parent" for those, and more at once: "*" all a copy of it carries (every property, attribute and
-- tag but its name, Source and references), "@" every attribute, "#" every tag, "!" all of it (the
-- files removed it).
type Written = { [string]: boolean }

-- Whether `written` (see Written) covers the edit `key` (see Opened) of an instance whose reference
-- properties are `refs`.
local function covers(written: Written, key: string, refs: { [string]: boolean }): boolean
	local first = string.sub(key, 1, 1)
	if written[key] or written["!"] or (first == "@" and written["@"]) or (first == "#" and written["#"]) then
		return true
	end
	local whole = key ~= "Name" and key ~= "Source" and key ~= "Parent" and not refs[key]
	return written["*"] == true and whole
end

-- Drop from `kinds`, an instance's unwritten edits (see Opened), what `written` covers. True when
-- none are left.
local function clear(kinds: { [string]: Unwritten }, written: Written, refs: { [string]: boolean }): boolean
	for key in kinds do
		if covers(written, key, refs) then
			kinds[key] = nil
		end
	end
	return next(kinds) == nil
end

-- What the patch being applied changes in the close record (see overwritten and update), done once
-- all of it is in (see recorded): a patch that fails is undone whole, and the record stays as it was.
local afterPatch: { () -> () } = {}

-- Hangar wrote `written` (see Written) of the instance `id`, whose reference properties are `refs`,
-- from the files: what Studio changed there and two-way sync did not write is overwritten, or what
-- the files hold now, so closing loses none of it. What the patch did not write stays unwritten.
local function overwritten(id: string, written: Written, refs: { [string]: boolean })
	table.insert(afterPatch, function()
		local unwritten = if opened then opened.unwritten else nil
		local kinds = if unwritten then unwritten[id] else nil
		if unwritten and kinds and clear(kinds, written, refs) then
			unwritten[id] = nil
		end
		if sending then
			local meanwhile = writtenMeanwhile[id] or {}
			for key in written do
				meanwhile[key] = true
			end
			writtenMeanwhile[id] = meanwhile
		end
	end)
end

-- Hangar wrote the service `live` from the files (`change`, a patch's update), which was in `before`
-- just before: its state at open takes what the write set, as the files name it, and what Studio
-- changed along with it (TimeOfDay as ClockTime is set), so closing does not take Hangar's own write
-- for an edit. Studio's edit to anything else stays one. Attributes come as one set, matched whole.
local function absorb(live: Instance, before: ServiceState, change: any)
	local record = opened
	local was = if record and record.services then record.services[live.Name] else nil
	if not was then
		return
	end
	local set: { [string]: boolean } = {}
	local aliases = ALIASES[live.ClassName] or {}
	for name in if type(change.properties) == "table" then change.properties else {} do
		set[aliases[tostring(name)] or tostring(name)] = true
	end
	local now = stateOf(live)
	local function take(key: string)
		local attribute = string.sub(key, 1, 1) == "@"
		if set[key] or (attribute and change.attributes ~= nil) or not same(before[key], now[key]) then
			was[key] = now[key]
		end
	end
	for key in before do
		take(key)
	end
	for key in now do
		if before[key] == nil then
			take(key)
		end
	end
end

-- Copy `from`'s attributes and tags onto `to`, leaving out markers, which files never hold.
local function copyAttributesAndTags(from: Instance, to: Instance)
	for name, value in from:GetAttributes() do
		if not isMarker(name) then
			to:SetAttribute(name, value)
		end
	end
	for _, tag in CollectionService:GetTags(from) do
		CollectionService:AddTag(to, tag)
	end
end

-- Whether `instance` has at most `limit` descendants, counting no further than that.
local function small(instance: Instance, limit: number): boolean
	local count = 0
	local function within(at: Instance): boolean
		for _, child in at:GetChildren() do
			count += 1
			if count > limit or not within(child) then
				return false
			end
		end
		return true
	end
	return within(instance)
end

-- A model of `instance` alone, with its properties, attributes and tags. For a small subtree, or
-- a class with saved read-only properties (a MeshPart), a clone without its children: it keeps
-- every saved property as it is, those Luau cannot read included, and an Attachment's CFrame is
-- never its WorldCFrame. Else a new instance of its class with the readable properties copied,
-- since cloning a whole map for one edit costs too much. For a service, which neither can copy, a
-- stand-in Folder with its attributes and tags. nil when nothing can be made.
local function propertyModel(instance: Instance): string?
	local properties = propertiesOf(instance.ClassName)
	local service = instance.Parent == game
	local copy: Instance? = nil
	if service then
		copy = Instance.new("Folder")
		copyAttributesAndTags(instance, copy :: Instance)
	elseif #properties.fixed > 0 or small(instance, CLONE_LIMIT) then
		local ok, clone = pcall(instance.Clone, instance)
		if ok and clone then
			for _, child in clone:GetChildren() do
				child:Destroy()
			end
			for name in clone:GetAttributes() do
				if isMarker(name) then
					clone:SetAttribute(name, nil)
				end
			end
			copy = clone
		end
	end
	if not copy and not service and #properties.fixed == 0 then
		local ok, fresh = pcall(Instance.new, instance.ClassName :: any)
		if ok and fresh then
			-- Twice: an alias set later (BrickColor after Color) overwrites what it aliases, and
			-- the second pass sets that back.
			for pass = 1, 2 do
				for _, name in properties.writable do
					local okRead, value = read(instance, name)
					if okRead and typeof(value) ~= "Instance" and value ~= nil then
						local _, now = read(fresh, name)
						if pass == 1 or now ~= value then
							pcall(function()
								(fresh :: any)[name] = value
							end)
						end
					end
				end
			end
			-- A Model's scale has no property Luau can set.
			if fresh:IsA("Model") then
				pcall(function()
					(fresh :: Model):ScaleTo((instance :: Model):GetScale())
				end)
			end
			fresh.Name = instance.Name
			copyAttributesAndTags(instance, fresh)
			copy = fresh
		end
	end
	if not copy then
		return nil
	end
	local model = encode({ copy })
	copy:Destroy()
	return model
end

-- Whether an added instance is inside another one waiting to be sent, so it goes with that.
local function insideAdded(instance: Instance): boolean
	local parent = instance.Parent
	while parent do
		if added[parent] then
			return true
		end
		if idOf[parent] then
			return false
		end
		parent = parent.Parent
	end
	return false
end

-- A new instance as a model, its instances in the order Hangar answers ids in, and whether it
-- holds synced instances moved into it: those are left out, and move on their own once it has an
-- id, so their files move rather than being written new. nil when it cannot be serialized.
local function encodeAdded(root: Instance, held: { [Instance]: boolean }): (string?, { Instance }, boolean)
	local list = {}
	local holds = false
	local function walk(instance: Instance)
		table.insert(list, instance)
		for _, child in instance:GetChildren() do
			if child.Archivable then
				if held[child] then
					holds = true
				else
					walk(child)
				end
			end
		end
	end
	walk(root)
	if not holds then
		return encode({ root }), list, false
	end
	-- A copy without them: Clone keeps the archivable children in order, so both walk together.
	local ok, copy = pcall(root.Clone, root)
	if not ok or not copy then
		return nil, list, true
	end
	local function strip(live: Instance, clone: Instance)
		local liveChildren = {}
		for _, child in live:GetChildren() do
			if child.Archivable then
				table.insert(liveChildren, child)
			end
		end
		for index, child in clone:GetChildren() do
			local original = liveChildren[index]
			if original and held[original] then
				child:Destroy()
			elseif original then
				strip(original, child)
			end
		end
	end
	strip(root, copy)
	local model = encode({ copy })
	copy:Destroy()
	return model, list, true
end

-- Stop sending edits, and drop every connection (Sync.unwatch).
local function stopWatching()
	watching = false
	for instance in connections do
		unwatchOne(instance)
	end
	for _, connection in tagConnections do
		connection:Disconnect()
	end
	for _, connection in historyConnections do
		connection:Disconnect()
	end
	tagConnections, historyConnections = {}, {}
	dirty, relocated, added, refused = {}, {}, {}, {}
end

-- Stop sending edits until this Studio matched the files again: its map can no longer be trusted.
-- The bridge's next poll says why (Sync.takeRematch), and Hangar hands it a hydrate, which also
-- shows where Studio and the files disagree now.
local function rematch(why: string)
	rematchWhy = why
	stopWatching()
	Sync.onRematch()
end

-- New instances Hangar did not write: the root stays watched (see `refused`), what is in it goes
-- again with it.
local function refuse(list: { Instance })
	for index, instance in list do
		if not idOf[instance] then
			if index == 1 then
				refused[instance] = true
			else
				unwatchOne(instance)
			end
		end
	end
end

-- Take in Hangar's answer: new ids for what was renamed and moved, and for what changes brought.
-- An addition with no ids in the answer (`additions`, by change) was not written.
local function adopt(reply: any, instancesOf: { [number]: { Instance } }, additions: { [number]: boolean })
	if type(reply.remap) == "table" then
		local moving: { [string]: Instance } = {}
		-- Edits not written move with their instance's id (see noteWrites).
		local unwritten = if opened then opened.unwritten else nil
		local carried: { [string]: { [string]: Unwritten } } = {}
		for _, pair in reply.remap do
			if type(pair) == "table" and type(pair[1]) == "string" and type(pair[2]) == "string" then
				local instance = ids[pair[1]]
				if instance then
					moving[pair[2]] = instance
					if owned and owned[pair[1]] then
						owned[pair[2]] = true
					end
					dropId(pair[1])
				end
				if unwritten and unwritten[pair[1]] then
					carried[pair[2]], unwritten[pair[1]] = unwritten[pair[1]], nil
				end
			end
		end
		for id, instance in moving do
			setId(id, instance)
			parentAt[instance] = instance.Parent
		end
		if unwritten then
			for id, kinds in carried do
				unwritten[id] = kinds
			end
		end
	end
	local answered: { [number]: boolean } = {}
	if type(reply.adopted) == "table" then
		for _, entry in reply.adopted do
			local list = if type(entry) == "table" then instancesOf[entry.change] else nil
			if list and type(entry.ids) == "table" then
				answered[entry.change] = true
				for index = 1, #list do
					local id = entry.ids[index]
					local instance = list[index]
					if type(id) == "string" then
						setId(id, instance)
						watchOne(instance)
						parentAt[instance] = instance.Parent
					end
				end
				refuse(list)
			end
		end
	end
	for change in additions do
		if not answered[change] then
			refuse(instancesOf[change])
		end
	end
	if type(reply.skipped) == "table" then
		for _, line in reply.skipped do
			if type(line) == "string" then
				warn(`Hangar did not write {line}`)
			end
		end
	end
end

-- What a change was sent for (see noteWrites): its instance, what changed (`keys`, see Opened),
-- what writing it writes (`writes`, see Written) when that is more than `keys`, and a service's
-- state as sent.
type Sent = { instance: Instance, keys: { [string]: boolean }, writes: Written?, state: ServiceState? }

-- An unwritten edit as closing names it: the instance, and what changed (`key`, see Opened) of the
-- change `kind` it went in.
local function described(instance: Instance, key: string, kind: string): string
	local first, rest = string.sub(key, 1, 1), string.sub(key, 2)
	local what = if key == "*" or key == "Parent"
		then kind
		elseif first == "@" then `attribute {rest}`
		elseif first == "#" then `tag {rest}`
		else key
	return `{instance:GetFullName()} ({what})`
end

-- Note in the close record `keys` of `instance` (see Opened), changed in a change `kind`, as not
-- written, for `why`. A service's own state is compared at close instead (see Sync.studioOnly).
local function keepUnwritten(instance: Instance, keys: { [string]: boolean }, kind: string, why: Why, id: string?)
	local unwritten = if opened then opened.unwritten else nil
	id = id or idOf[instance]
	if not unwritten or not id or instance.Parent == game or next(keys) == nil then
		return
	end
	local kinds = unwritten[id] or {}
	for key in keys do
		local entry = kinds[key]
		kinds[key] = { what = if entry then entry.what else described(instance, key, kind), why = why }
	end
	unwritten[id] = kinds
end

-- Note which of `changes`, sent for `sent` by position, Hangar wrote, as its `reply` says
-- (`unwritten`, by position, kept for `why`): what a change two-way sync did not write changed
-- stays in the record until the files write that much of its instance (see overwritten), or
-- Studio's next change that covers it is written. A service's own properties are never written:
-- closing compares them (see Sync.studioOnly), with attributes written taken into its state at
-- open. Additions not written stay Studio-only, saved as models at close, as is an instance that
-- left sync. What the files wrote while the batch waited is theirs already.
local function noteWrites(reply: any, changes: { any }, sent: { [number]: Sent }, why: Why)
	local record = opened
	local unwritten = if record then record.unwritten else nil
	if not record or not unwritten then
		return
	end
	local refused: { [number]: boolean } = {}
	for _, index in if type(reply.unwritten) == "table" then reply.unwritten else {} do
		if type(index) == "number" then
			refused[index] = true
		end
	end
	for index, entry in sent do
		local change, instance = changes[index], entry.instance
		local id = idOf[instance] or change.id
		local meanwhile = writtenMeanwhile[id]
		local refs = propertiesOf(instance.ClassName).refs
		if instance.Parent == game then
			local state = if record.services then record.services[instance.Name] else nil
			if state and entry.state and not refused[index] and not meanwhile then
				for key in state do
					if string.sub(key, 1, 1) == "@" then
						state[key] = nil
					end
				end
				for key, value in entry.state do
					if string.sub(key, 1, 1) == "@" then
						state[key] = value
					end
				end
			end
		elseif refused[index] then
			local keys: { [string]: boolean } = {}
			for key in entry.keys do
				if not (meanwhile and covers(meanwhile, key, refs)) then
					keys[key] = true
				end
			end
			keepUnwritten(instance, keys, change.kind, why, id)
		elseif unwritten[id] and clear(unwritten[id], entry.writes or entry.keys, refs) then
			unwritten[id] = nil
		end
	end
end

local function keepDirty(instance: Instance, what: Dirty, why: Why)
	if what.name then
		keepUnwritten(instance, { Name = true }, "name", why)
	end
	if what.source then
		keepUnwritten(instance, { Source = true }, "source", why)
	end
	keepUnwritten(instance, what.props or {}, "properties", why)
	keepUnwritten(instance, what.refs or {}, "refs", why)
end

-- What changed of synced instances and waits to be sent is noted in the close record as not
-- written, for `why`, and leaves the queue, so closing never loses it: "unsent" with two-way sync
-- off (Sync.watch without a sender), "unanswered" when a batch before it went unanswered and
-- rematch is about to drop the queue. New instances need no note: closing saves what is neither
-- synced nor in the place it opened (see Sync.studioOnly).
local function keepQueued(why: Why)
	for instance, what in dirty do
		keepDirty(instance, what, why)
	end
	for instance in relocated do
		if instance.Parent ~= parentAt[instance] then
			keepUnwritten(instance, { Parent = true }, if instance.Parent then "moved" else "removed", why)
		end
	end
	dirty, relocated, added, refused = {}, {}, {}, {}
end

-- Two-way sync is on (again): what keepQueued noted while it was off goes to Hangar as if just
-- made, and stays in the record, as not answered yet, until Hangar answers for it (see noteWrites).
-- Nothing to do in a lane that never had two-way sync off, so it costs nothing on every poll.
-- Sending them again is no new edit, so the stamp stays (see Sync.edits).
local function sendUnsent()
	local unwritten = if opened then opened.unwritten else nil
	if applying > 0 or not watching then
		return
	end
	local stamp = edits
	for id, kinds in unwritten or {} do
		local instance = ids[id]
		if not instance then
			continue
		end
		for key, entry in kinds do
			if entry.why ~= "unsent" then
				continue
			end
			entry.why = "unanswered"
			if key == "Name" then
				mark(instance, "name")
			elseif key == "Source" then
				mark(instance, "source")
			elseif key == "Parent" then
				moved(instance)
			else
				markKey(instance, if propertiesOf(instance.ClassName).refs[key] then "refs" else "props", key)
			end
		end
	end
	edits = stamp
end

-- Whether a synced instance moved into a new one not sent yet: it moves once that has an id.
local function heldBack(instance: Instance): boolean
	local parent = instance.Parent
	return parent ~= nil and not idOf[parent] and (added[parent] == true or insideAdded(parent))
end

-- Whether edits wait that can go now: on instances with ids, or new ones under them.
local function waiting(): boolean
	for instance in relocated do
		if (idOf[instance] and not heldBack(instance)) or refused[instance] then
			return true
		end
	end
	for instance in added do
		if instance.Parent and idOf[instance.Parent] then
			return true
		end
	end
	for instance in dirty do
		if idOf[instance] or refused[instance] then
			return true
		end
	end
	return false
end

local function sendBatch(sender: (changes: { any }) -> any?, resolving: { [Instance]: boolean }?): boolean
	local changes = {}
	local instancesOf: { [number]: { Instance } } = {}
	local additions: { [number]: boolean } = {}
	local sent: { [number]: Sent } = {}
	local unsynced: { { change: number, target: Instance } } = {}
	local preparing: Instance? = nil
	local edit: Dirty? = nil
	local function keepSent()
		-- Serialization can yield with one move or edit between the queue and `sent`.
		if preparing then
			if edit then
				keepDirty(preparing, edit, "unanswered")
			else
				keepUnwritten(preparing, { Parent = true }, "moved", "unanswered")
			end
		end
		local all = {}
		for index in sent do
			table.insert(all, index)
		end
		noteWrites({ unwritten = all }, changes, sent, "unanswered")
	end
	keepSending = keepSent
	-- Refused new instances that were renamed or moved go again.
	for instance in refused do
		local what = dirty[instance]
		if relocated[instance] or (what and what.name) then
			refused[instance] = nil
			relocated[instance] = nil
			dirty[instance] = nil
			if instance.Parent then
				added[instance] = true
			else
				forget(instance)
			end
		else
			dirty[instance] = nil
		end
	end
	-- Moved into a new instance not sent yet: kept for the batch after it has an id.
	local held: { [Instance]: boolean } = {}
	for instance in relocated do
		local id = idOf[instance]
		local parent = instance.Parent
		if id and heldBack(instance) then
			held[instance] = true
			continue
		end
		relocated[instance] = nil
		if id and parent ~= parentAt[instance] then
			preparing = instance
			local parentId = if parent then idOf[parent] else nil
			local model = if parentId
					and connections[parent :: Instance]
					and not (owned and owned[parentId])
				then encode({ instance })
				else nil
			if parentId and model then
				table.insert(changes, { kind = "moved", id = id, parent = parentId, model = model })
				sent[#changes] = { instance = instance, keys = { Parent = true } }
				instancesOf[#changes] = preorder(instance)
				parentAt[instance] = parent
			elseif parent then
				-- Moved where the files do not own new instances: it leaves sync, its files stay.
				table.insert(changes, { kind = "left", id = id })
				forget(instance)
			else
				table.insert(changes, { kind = "removed", id = id })
				sent[#changes] = { instance = instance, keys = { Parent = true }, writes = { ["!"] = true } }
				forget(instance)
			end
			preparing = nil
		end
	end
	for instance in added do
		if not added[instance] or insideAdded(instance) then
			continue
		end
		local parent = instance.Parent
		local parentId = if parent then idOf[parent] else nil
		if parent == nil or (parentId and owned and owned[parentId]) then
			forget(instance)
		elseif parentId then
			local model, list, holds = encodeAdded(instance, held)
			if model then
				table.insert(changes, { kind = "added", parent = parentId, model = model, holds = holds or nil })
				instancesOf[#changes] = list
				additions[#changes] = true
				for _, each in list do
					added[each] = nil
					dirty[each] = nil
				end
			end
		end
		-- With no parent id yet, it waits for its parent's.
	end
	for instance, what in dirty do
		local id = idOf[instance]
		if id then
			preparing, edit = instance, what
			dirty[instance] = nil
			if what.name then
				table.insert(changes, { kind = "name", id = id, name = instance.Name })
				sent[#changes] = { instance = instance, keys = { Name = true } }
			end
			if what.source and instance:IsA("LuaSourceContainer") then
				table.insert(changes, { kind = "source", id = id, source = (instance :: any).Source })
				sent[#changes] = { instance = instance, keys = { Source = true } }
			end
			if what.props then
				table.insert(changes, { kind = "properties", id = id, model = propertyModel(instance) })
				local state = if instance.Parent == game then stateOf(instance) else nil
				-- The copy carries all of it, so writing it writes what an earlier refusal kept too.
				sent[#changes] = { instance = instance, keys = what.props, writes = { ["*"] = true }, state = state }
			end
			if what.service then
				-- Its own properties as values (bridge 25), since Studio cannot copy a service; one
				-- without a value goes bare, and Hangar answers where it is set. Closing compares a
				-- service's state, so neither is noted as unwritten (see keepUnwritten).
				local values, unsent = serviceValues(instance, what.service)
				if next(values) ~= nil then
					local names: { [string]: boolean } = {}
					for name in values do
						names[name] = true
					end
					table.insert(changes, { kind = "properties", id = id, properties = values })
					-- Named, so Keep Studio retries a write that failed (see Sync.resolve).
					sent[#changes] = { instance = instance, keys = names }
				end
				if #unsent > 0 then
					table.insert(changes, { kind = "properties", id = id })
					sent[#changes] = { instance = instance, keys = {} }
				end
			end
			if what.refs then
				-- Each as the id it points at; one Luau cannot read is left out, not cleared.
				local refs = {}
				for name in what.refs do
					local ok, value = read(instance, name)
					if ok and value == nil then
						table.insert(refs, { name = name })
					elseif ok and typeof(value) == "Instance" then
						local target = idOf[value]
						if not target and resolving and resolving[instance] then
							table.insert(unsynced, { change = #changes + 1, target = value })
						end
						table.insert(refs, { name = name, target = target, unsynced = if target then nil else true })
					end
				end
				if #refs > 0 then
					local names: { [string]: boolean } = {}
					for _, ref in refs do
						names[ref.name] = true
					end
					table.insert(changes, { kind = "refs", id = id, refs = refs })
					sent[#changes] = { instance = instance, keys = names }
				end
			end
			preparing, edit = nil, nil
		end
	end
	if #changes == 0 then
		return true
	end
	local answered, reply = pcall(sender, changes)
	if not answered or type(reply) ~= "table" then
		-- Hangar may have written them and given ids this Studio never heard. Whether it did, closing
		-- has it check against the files (see Sync.studioOnly); until then each counts as not written.
		keepSent()
		-- Edits made while it waited, and those held for its ids, never went: noted the same way
		-- before rematch drops the queue.
		keepQueued("unanswered")
		rematch("Hangar did not answer this Studio's last edits")
		return false
	end
	adopt(reply, instancesOf, additions)
	noteWrites(reply, changes, sent, "refused")
	if resolving then
		-- Keep permanent refusals in the close record. Retrying them cannot help.
		local studioOnly: { [number]: boolean } = {}
		for _, index in if type(reply.studioOnly) == "table" then reply.studioOnly else {} do
			studioOnly[index] = true
		end
		-- An addition in this batch may just have given a reference target its first id.
		-- Rematch so the retry can send that id instead of leaving the old reference in files.
		for _, ref in unsynced do
			if idOf[ref.target] then
				studioOnly[ref.change] = nil
			end
		end
		for _, index in if type(reply.unwritten) == "table" then reply.unwritten else {} do
			local entry, list = sent[index], instancesOf[index]
			if studioOnly[index] then
				if list and resolving[list[1]] then
					resolving[list[1]] = false -- This addition cannot get a file id.
				end
			elseif (entry and resolving[entry.instance] and next(entry.keys) ~= nil) or (list and resolving[list[1]]) then
				-- Other changes in this same batch may have succeeded. Recheck before retrying.
				keepQueued("unanswered")
				rematch("Hangar could not write all the selected Studio edits")
				return false
			end
		end
	end
	-- What waited on an id it now has, or on this batch, goes in the next one.
	if waiting() then
		schedule()
	end
	return true
end

local function finishBatch(interrupted: boolean)
	local keep = keepSending
	sending, keepSending = nil, nil
	if interrupted and keep then
		keep()
	end
end

-- A scheduled flush cannot take half a Keep Studio batch while Studio serializes the rest.
flush = function(resolving: { [Instance]: boolean }?): boolean
	scheduled = false
	local sender = send
	if not watching or sending then
		return true
	elseif not sender then
		keepQueued("unsent")
		return true
	end
	sending = coroutine.running()
	table.clear(writtenMeanwhile)
	local ok, wrote = pcall(sendBatch, sender, resolving)
	finishBatch(not ok)
	if not ok then
		keepQueued("unanswered")
		rematch("Studio failed to prepare its edits")
		error(wrote, 0)
	end
	return wrote
end

-- A cancelled thread cannot release its batch. Its request may already have reached Hangar.
function Sync.cancelBatch(worker: thread)
	if sending == worker then
		finishBatch(true)
		keepQueued("unanswered")
		rematch("Studio timed out sending its edits")
	end
end

local function watchTag(tag: string)
	local function onTag(instance: Instance)
		if connections[instance] then
			markKey(instance, "props", "#" .. tag)
		end
	end
	table.insert(tagConnections, CollectionService:GetInstanceAddedSignal(tag):Connect(onTag))
	table.insert(tagConnections, CollectionService:GetInstanceRemovedSignal(tag):Connect(onTag))
end

-- Whether Hangar has said which subtrees Studio owns, so watching can start.
function Sync.ready(): boolean
	return owned ~= nil
end

-- The ids whose Studio-only children Studio owns, for a Studio that opened Hangar's place file.
function Sync.setOwned(list: any)
	if type(list) ~= "table" then
		return
	end
	local set = {}
	for _, id in list do
		if type(id) == "string" then
			set[id] = true
		end
	end
	owned = set
end

-- Watch this Studio's edits. With `sender`, which posts them to Hangar and answers its reply (or
-- nil), they go back to Hangar (two-way sync). Without, two-way sync is off: they are only noted
-- as not written (see keepQueued), in a Studio that opened Hangar's build (see opened), so closing
-- never loses them; in any other Studio nothing is watched.
function Sync.watch(sender: ((changes: { any }) -> any?)?)
	if not sender and not (opened and opened.unwritten) then
		stopWatching()
		return
	end
	send = sender
	if watching then
		if sender then
			sendUnsent()
		end
		return
	end
	watching = true
	if sender then
		sendUnsent()
	end
	for _, instance in ids do
		watchOne(instance)
	end
	for _, tag in CollectionService:GetAllTags() do
		watchTag(tag)
	end
	table.insert(tagConnections, CollectionService.TagAdded:Connect(watchTag))
	-- Undoing a Hangar sync step puts back what the files had before: never sent as edits.
	local function undone(waypoint: string)
		if SYNC_STEPS[waypoint] then
			rematch(`An undo or redo took back a Hangar sync step ({waypoint})`)
		end
	end
	table.insert(historyConnections, ChangeHistoryService.OnUndo:Connect(undone))
	table.insert(historyConnections, ChangeHistoryService.OnRedo:Connect(undone))
end

-- Stop sending edits, and drop every connection.
function Sync.unwatch()
	stopWatching()
end

-- Called as this Studio must match the files again, so the bridge polls now rather than at the end
-- of its held poll.
function Sync.onRematch() end

-- Why this Studio must match the files again, once: the bridge reports it with its next poll.
function Sync.takeRematch(): string?
	local why = rematchWhy
	rematchWhy = nil
	return why
end

-- ------------------------------------------------------------- hydrate

-- A number as Hangar's state writes it (dom.rs `quantized`): thousandths, rounded half up; "?"
-- when not finite.
local function quantized(x: number): string
	if x ~= x or x == math.huge or x == -math.huge then
		return "?"
	end
	return string.format("%.0f", math.floor(x * 1000 + 0.5))
end

local function numbers(list: { number }): string
	local out = table.create(#list)
	for index, x in list do
		out[index] = quantized(x)
	end
	return table.concat(out, ",")
end

-- A color as bytes, the way a place file keeps a part's Color (dom.rs `bytes`).
local function bytes(color: Color3): string
	local function byte(x: number): number
		return if x ~= x then 0 else math.floor(math.clamp(x, 0, 1) * 255 + 0.5)
	end
	return string.format("c%d,%d,%d", byte(color.R), byte(color.G), byte(color.B))
end

-- A value as Hangar's state writes it (dom.rs `canonical`); "?" for a type it does not compare.
-- dom.rs's `values_are_written_the_way_the_bridge_writes_them` holds the same values, in order, so
-- these can be checked in Studio (run each through canonical):
--   true                                       t
--   -3                                         n-3000
--   5                                          n5000
--   a float property set to 0.3                n300
--   0 / 0                                      n?
--   "hé"                                       s3:hé
--   "rbxassetid://1" (a ContentId property)    s14:rbxassetid://1
--   Content.fromUri("rbxassetid://1")          s14:rbxassetid://1
--   Content.none                               s0:
--   an EnumItem whose Value is 2               e2
--   BrickColor.new(194)                        b194
--   Vector2.new(1.5, -2)                       v1500,-2000
--   Vector3.new(1, 2.5, -0.0004)               v1000,2500,0
--   Vector3int16.new(1, -2, 3)                 v1000,-2000,3000
--   Color3.new(0.5, 0, 1)                      c128,0,255
--   Color3.new(0.50392156839, 0, 0)            c128,0,0
--   Color3.fromRGB(10, 20, 30)                 c10,20,30
--   UDim.new(0.5, 10)                          u500,10000
--   UDim2.new(0.5, 10, 0, -4)                  u500,10000,0,-4000
--   Rect.new(0, 0, 1, 2)                       r0,0,1000,2000
--   NumberRange.new(1, 2)                      r1000,2000
--   CFrame.new(1, 2, 3, 0, 0, 1, 0, 1, 0, -1, 0, 0)   f1000,2000,3000,0,0,1000,0,1000,0,-1000,0,0
--   NumberSequence.new({ NumberSequenceKeypoint.new(0, 1), NumberSequenceKeypoint.new(1, 0, 0.5) })
--                                              q0,1000,0/1000,0,500
--   ColorSequence.new(Color3.new(1, 1, 1), Color3.new(0, 0, 0))   k0c255,255,255/1000c0,0,0
--   Font.new("rbxasset://fonts/families/GothamSSm.json", Enum.FontWeight.Bold, Enum.FontStyle.Italic)
--                                              F40:rbxasset://fonts/families/GothamSSm.json700,1
--   nil, PhysicalProperties, Faces, Axes       ?
local function canonical(value: any): string
	local kind = typeof(value)
	if kind == "boolean" then
		return if value then "t" else "f"
	elseif kind == "number" then
		return "n" .. quantized(value)
	elseif kind == "string" then
		return `s{#value}:` .. value
	elseif kind == "EnumItem" then
		return string.format("e%d", value.Value)
	elseif kind == "BrickColor" then
		return string.format("b%d", value.Number)
	elseif kind == "Vector2" or kind == "Vector2int16" then
		return "v" .. numbers({ value.X, value.Y })
	elseif kind == "Vector3" or kind == "Vector3int16" then
		return "v" .. numbers({ value.X, value.Y, value.Z })
	elseif kind == "Color3" then
		return bytes(value)
	elseif kind == "UDim" then
		return "u" .. numbers({ value.Scale, value.Offset })
	elseif kind == "UDim2" then
		return "u" .. numbers({ value.X.Scale, value.X.Offset, value.Y.Scale, value.Y.Offset })
	elseif kind == "Rect" then
		return "r" .. numbers({ value.Min.X, value.Min.Y, value.Max.X, value.Max.Y })
	elseif kind == "NumberRange" then
		return "r" .. numbers({ value.Min, value.Max })
	elseif kind == "CFrame" then
		return "f" .. numbers({ value:GetComponents() })
	elseif kind == "NumberSequence" then
		local points = {}
		for _, point in value.Keypoints do
			table.insert(points, numbers({ point.Time, point.Value, point.Envelope }))
		end
		return "q" .. table.concat(points, "/")
	elseif kind == "ColorSequence" then
		local points = {}
		for _, point in value.Keypoints do
			table.insert(points, quantized(point.Time) .. bytes(point.Value))
		end
		return "k" .. table.concat(points, "/")
	elseif kind == "Font" then
		return `F{#value.Family}:` .. value.Family .. string.format("%d,%d", value.Weight.Value, value.Style.Value)
	elseif kind == "Content" then
		-- As its URI's text, "" for none; an object is not compared.
		local ok, written = pcall(function(): string
			if value.SourceType == Enum.ContentSourceType.Uri then
				return `s{#value.Uri}:` .. value.Uri
			end
			return if value.SourceType == Enum.ContentSourceType.None then "s0:" else "?"
		end)
		return if ok then written else "?"
	end
	return "?"
end

-- Rojo's reference attributes (Rojo_Id, Rojo_Target_<Property>), which stand for references and
-- are not compared (dom.rs `is_reference_attribute`).
local function isReference(name: string): boolean
	return name == "Rojo_Id" or string.sub(name, 1, 12) == "Rojo_Target_"
end

-- Hashes of the short texts a hydrate hashed: instances alike repeat them (most properties of a
-- model file are at their defaults). Emptied when the hydrate is done.
local hashedTexts: { [string]: number } = {}

local function hashed(text: string): number
	local known = hashedTexts[text]
	if known then
		return known
	end
	local hash = sourceHash(text)
	if #text <= 40 then
		hashedTexts[text] = hash
	end
	return hash
end

-- An instance's hash of each of `keys`, as Hangar hashes the files' (dom.rs `state`): for a
-- property the sourceHash of "p<name>=<value>", for "@" 0 with no attributes or tags, else the
-- sourceHash of one "a<name>=<value>" per attribute (markers and reference attributes aside) and
-- one "t<tag>" per tag, sorted and joined by "\n", by the key's index. None where Studio cannot
-- read the property, or the instance's attributes and tags for "@", or the property's type is one
-- the state does not write, so comparisons skip that key.
local function hashesOf(instance: Instance, keys: { string }): { [number]: number }
	local hashes: { [number]: number } = {}
	for index, key in keys do
		if key == "@" then
			local okAttributes, attributes = pcall(instance.GetAttributes, instance)
			local okTags, tags = pcall(CollectionService.GetTags, CollectionService, instance)
			if okAttributes and okTags then
				local entries = {}
				for name, value in attributes do
					if not isMarker(name) and not isReference(name) then
						table.insert(entries, `a{name}=` .. canonical(value))
					end
				end
				for _, tag in tags do
					table.insert(entries, "t" .. tag)
				end
				-- Luau compares strings by their bytes, as Rust sorts them.
				table.sort(entries)
				hashes[index] = if #entries == 0 then 0 else hashed(table.concat(entries, "\n"))
			end
		else
			local ok, value = read(instance, key)
			local written = if ok then canonical(value) else "?"
			if written ~= "?" then
				hashes[index] = hashed(`p{key}=` .. written)
			end
		end
	end
	return hashes
end

-- The keys both sides compare: Studio's `hashes` where the files' `state` has one too.
local function comparable(hashes: { [number]: number }, state: { [number]: number }): { [number]: number }
	local mask: { [number]: number } = {}
	for index, hash in hashes do
		if type(state[index]) == "number" then
			mask[index] = hash
		end
	end
	return mask
end

-- The sum mod 2^32 of `hashes` over the keys `mask` compares, so Studio's state and the files'
-- cover the same keys. Only for finding candidates fast: swapped values of the same width sum
-- alike, so a match is confirmed with `agrees`.
local function sumOver(hashes: { [number]: number }, mask: { [number]: number }): number
	local sum = 0
	for index in mask do
		local value = hashes[index]
		if type(value) == "number" then
			sum += value
		end
	end
	return sum % 4294967296
end

-- Whether `hashes` and `state` agree on every key `mask` compares, each key alone.
local function agrees(hashes: { [number]: number }, state: { [number]: number }, mask: { [number]: number }): boolean
	for index in mask do
		if hashes[index] ~= state[index] then
			return false
		end
	end
	return true
end

-- Children alike (same class and name) in order, and the first that may not be claimed yet.
type Cursor = { list: { Instance }, at: number }
-- Siblings alike by state, for one key set: the keys every one of them reads, the cursor for each
-- state over those keys, and each one's hashes.
type States = {
	mask: { [number]: number },
	states: { [number]: Cursor },
	hashes: { [Instance]: { [number]: number } },
}
-- A key set: the keys a node's state covers, and the hash each has at its class default.
type KeySet = { keys: { string }, defaults: { [number]: number } }
-- A node of one level, before it is matched: its kind, its state, and its exact match.
type Planned = { kind: string?, state: { [number]: number }?, hit: Instance? }

-- Match Hangar's tree to this Studio, children by name and class in order, and make it the map.
-- `roots` are services as { id, name, className, children, ignoreUnknownInstances?, hash?, state?,
-- keys?, refs? }; `keySets` lists, for each node's `keys` (from 0), the properties its `state`
-- holds a hash of in order, "@" for attributes and tags (see hashesOf), each as [key, hash] with
-- the hash it has at its class default, or alone. A state holds a hash per key, a run of keys at
-- their default as minus its length, and leaves out a run at the end (dom.rs `runs`). Only keys
-- Studio can read are compared, each alone. `refs` names, per reference property, the id of the
-- node it points at ("" for none). Siblings alike are matched by state first, every exact match
-- before any by order, so reordered duplicates pair with the instance that holds their files'
-- state; the rest by order.
-- Counts subtrees, not instances: missing are Hangar's nodes this Studio lacks, extra are
-- Studio-only children of matched instances. Also lists where Studio and the files disagree:
-- scripts whose Source hash differs and instances whose state or references differ (`differs`),
-- missing nodes, and extra children where the files own the children (each extra keyed for
-- resolving), each list at most MAX_LISTED long so the poll carrying them stays small (`capped`
-- when one is cut short; Hangar matches again once the listed ones are resolved). Changes nothing
-- in the place.
function Sync.hydrate(roots: any, keySets: any): (Counts, Diverged)
	if type(roots) ~= "table" then
		error("hydrate must be a list of services", 0)
	end
	table.clear(hashedTexts)
	local sets: { [number]: KeySet } = {}
	if type(keySets) == "table" then
		for index, set in ipairs(keySets) do
			local made: KeySet = { keys = {}, defaults = {} }
			for _, entry in ipairs(if type(set) == "table" then set else {}) do
				local name = if type(entry) == "table" then entry[1] else entry
				if type(name) == "string" then
					table.insert(made.keys, name)
					if type(entry) == "table" and type(entry[2]) == "number" then
						made.defaults[#made.keys] = entry[2]
					end
				end
			end
			sets[index - 1] = made
		end
	end
	-- What a node compares of its instance; nil when it compares nothing.
	local function keysOf(node: any): { string }?
		local set = if type(node.state) == "table" and type(node.keys) == "number" then sets[node.keys] else nil
		return if set then set.keys else nil
	end
	-- A node's state as a hash by key index, its runs of keys at their default filled in; nil when
	-- it compares nothing.
	local function stateOf(node: any): { [number]: number }?
		local set = if type(node.state) == "table" and type(node.keys) == "number" then sets[node.keys] else nil
		if not set then
			return nil
		end
		local count = #set.keys
		local state: { [number]: number } = {}
		local at = 1
		for _, value in ipairs(node.state) do
			if type(value) ~= "number" or at > count then
				break
			elseif value < 0 then
				local stop = math.min(at + math.floor(-value) - 1, count)
				for index = at, stop do
					state[index] = set.defaults[index]
				end
				at = stop + 1
			else
				state[at] = value
				at += 1
			end
		end
		for index = at, count do
			state[index] = set.defaults[index]
		end
		return state
	end
	local found: { [string]: Instance } = {}
	local ownedFound: { [string]: boolean } = {}
	local counts = { matched = 0, missing = 0, extra = 0 }
	local details: { Difference } = {}
	local diverged: Diverged = { differs = {}, details = details, missing = {}, extra = {} }
	-- Give one example per listed instance. Never copy text, asset URLs, script contents
	-- or attributes to the poll. Numeric readings use the same units as the hash.
	local function example(id: string, hit: Instance, property: string)
		local entry: Difference = { id = id, property = property }
		if property ~= "Source" and property ~= "@" then
			local ok, value = read(hit, property)
			local text = if ok then canonical(value) else "?"
			if #text <= 120 and string.match(text, "^[tfnebcvurq][%d,/-]*$") then
				entry.studio = text
			end
		end
		table.insert(details, entry)
	end
	local foundExtras: { [string]: Instance } = {}
	local statesFound: { [string]: string } = {}
	local servicesFound: { [string]: { [string]: boolean } } = {}
	local refsFound: { [string]: { [string]: boolean } } = {}
	-- Matched nodes with references (bridge 21), compared once every id is matched.
	local referrers: { { node: any, instance: Instance } } = {}
	local listedDiffers: { [string]: boolean } = {}
	-- Add `entry` to one of the lists while it is below MAX_LISTED; answers whether it did.
	local function listed(list: { any }, entry: any): boolean
		if #list >= MAX_LISTED then
			diverged.capped = true
			return false
		end
		table.insert(list, entry)
		return true
	end
	local function match(nodes: any, children: { Instance }, parent: any)
		if type(nodes) ~= "table" then
			error("children must be a list", 0)
		end
		local claimed: { [Instance]: boolean } = {}
		local function nextFree(cursor: Cursor): Instance?
			while cursor.list[cursor.at] and claimed[cursor.list[cursor.at]] do
				cursor.at += 1
			end
			return cursor.list[cursor.at]
		end
		-- Children by class and name, in order: each node takes the first of its kind not taken
		-- yet. Scanning every child per node froze Studio for minutes on a model with thousands.
		local byKind: { [string]: Cursor } = {}
		for _, child in children do
			local kind = child.ClassName .. "\0" .. child.Name
			local cursor = byKind[kind]
			if cursor then
				table.insert(cursor.list, child)
			else
				byKind[kind] = { list = { child }, at = 1 }
			end
		end
		-- Among siblings alike, those holding each state, by kind and key set; worked out once,
		-- over the keys every one of them can read.
		local byState: { [string]: States } = {}
		local function statesOf(kind: string, cursor: Cursor, node: any, keys: { string }): States
			local at = kind .. "\0" .. tostring(node.keys)
			local known = byState[at]
			if known then
				return known
			end
			local made: States = { mask = {}, states = {}, hashes = {} }
			for index in keys do
				made.mask[index] = 0
			end
			for _, child in cursor.list do
				local ok, hashes = pcall(hashesOf, child, keys)
				if ok then
					made.hashes[child] = hashes
					for index in made.mask do
						if hashes[index] == nil then
							made.mask[index] = nil
						end
					end
				end
			end
			for _, child in cursor.list do
				local hashes = made.hashes[child]
				if hashes then
					local state = sumOver(hashes, made.mask)
					local same = made.states[state]
					if same then
						table.insert(same.list, child)
					else
						made.states[state] = { list = { child }, at = 1 }
					end
				end
			end
			byState[at] = made
			return made
		end
		-- The sibling alike not claimed yet that holds exactly the files' state of `node`: found by
		-- the sum of its hashes, then checked key by key.
		local function exact(kind: string, node: any, state: { [number]: number }?): Instance?
			local cursor = byKind[kind]
			local keys = keysOf(node)
			if not cursor or not keys or not state or #cursor.list < 2 then
				return nil
			end
			local known = statesOf(kind, cursor, node, keys)
			for index in known.mask do
				if state[index] == nil then
					return nil
				end
			end
			local candidates = known.states[sumOver(state, known.mask)]
			if not candidates or not nextFree(candidates) then
				return nil
			end
			for at = candidates.at, #candidates.list do
				local child = candidates.list[at]
				if not claimed[child] and agrees(known.hashes[child], state, known.mask) then
					return child
				end
			end
			return nil
		end
		-- Exact matches first, so taking by order never claims an instance a later node holds the
		-- state of.
		local planned: { Planned } = table.create(#nodes)
		for index, node in ipairs(nodes) do
			if type(node) ~= "table" or type(node.id) ~= "string" then
				error("each node needs an id", 0)
			end
			local named = type(node.name) == "string" and type(node.className) == "string"
			local kind = if named then node.className .. "\0" .. node.name else nil
			local state = stateOf(node)
			local hit = if kind then exact(kind, node, state) else nil
			if hit then
				claimed[hit] = true
			end
			planned[index] = { kind = kind, state = state, hit = hit }
		end
		-- Studio can migrate legacy enum tokens on load. Match that state through the same
		-- index before falling back to child order, without taking any exact match away.
		for index, node in ipairs(nodes) do
			local plan = planned[index]
			if not plan.hit and plan.kind and plan.state and type(node.also) == "table" then
				local cursor = byKind[plan.kind]
				if cursor and #cursor.list > 1 then
					local migrated = table.clone(plan.state)
					for i, key in sets[node.keys].keys do
						migrated[i] = node.also[key] or migrated[i]
					end
					local hit = exact(plan.kind, node, migrated)
					if hit then
						claimed[hit] = true
						plan.hit = hit
					end
				end
			end
		end
		for index, node in ipairs(nodes) do
			local plan = planned[index]
			local hit = plan.hit
			local cursor = if plan.kind then byKind[plan.kind] else nil
			if not hit and cursor then
				hit = nextFree(cursor)
				if hit then
					claimed[hit] = true
				end
			end
			if hit then
				found[node.id] = hit
				counts.matched += 1
				if node.ignoreUnknownInstances == true then
					ownedFound[node.id] = true
				end
				local difference: string? = nil
				if type(node.hash) == "number" and hit:IsA("LuaSourceContainer") then
					local ok, source = read(hit, "Source")
					if ok and type(source) == "string" and sourceHash(source) ~= node.hash then
						difference = "Source"
					end
				end
				local keys, state = keysOf(node), plan.state
				if keys and state then
					local known = if plan.kind then byState[plan.kind .. "\0" .. tostring(node.keys)] else nil
					local hashes = if known then known.hashes[hit] else nil
					if not hashes then
						local ok, got = pcall(hashesOf, hit, keys)
						hashes = if ok then got else nil
					end
					if hashes then
						-- Exact matches already got first choice of same-named siblings.
						-- Some old model tokens also load as the class default.
						local also = if type(node.also) == "table" then node.also else nil
						for index, key in keys do
							local hash = hashes[index]
							if hash and state[index] and hash ~= state[index] and not (also and hash == also[key]) then
								difference = difference or key
								statesFound[node.id] = statesFound[node.id] or key
								if hit.Parent ~= game then
									break
								elseif key ~= "@" then
									local differ = servicesFound[node.id] or {}
									differ[key] = true
									servicesFound[node.id] = differ
								end
							end
						end
					end
				end
				if difference then
					listedDiffers[node.id] = listed(diverged.differs, node.id)
					if listedDiffers[node.id] then
						example(node.id, hit, difference)
					end
				end
				-- A reference the files set once but no longer do is nil in them: Studio still has the
				-- Rojo_Target_ attribute their build or patch gave it, and they name none there.
				for property in propertiesOf(hit.ClassName).refs do
					local refs = node.refs
					if type(refs) ~= "table" or refs[property] == nil then
						local ok, value = pcall(hit.GetAttribute, hit, `Rojo_Target_{property}`)
						if ok and value ~= nil then
							if type(refs) ~= "table" then
								refs = {}
								node.refs = refs
							end
							refs[property] = ""
						end
					end
				end
				if type(node.refs) == "table" then
					table.insert(referrers, { node = node, instance = hit })
				end
				local ok, inside = pcall(hit.GetChildren, hit)
				match(node.children or {}, if ok then inside else {}, node)
			else
				counts.missing += 1
				listed(diverged.missing, node.id)
			end
		end
		-- Services Hangar does not sync are not Studio-only instances.
		if parent then
			for _, child in children do
				if not claimed[child] then
					counts.extra += 1
					if parent.ignoreUnknownInstances ~= true and child.Archivable then
						local key = `x{#diverged.extra + 1}`
						local entry = { key = key, parent = parent.id, name = child.Name, className = child.ClassName }
						if listed(diverged.extra, entry) then
							foundExtras[key] = child
						end
					end
				end
			end
		end
	end
	match(roots, game:GetChildren(), nil)
	table.clear(hashedTexts)
	-- References: each one Luau reads must point at the instance matched to the id the files name,
	-- or at nothing for "" (a reference the files leave unresolved).
	for _, referrer in referrers do
		local node, instance = referrer.node, referrer.instance
		for property, target in node.refs do
			if type(property) == "string" and type(target) == "string" then
				local ok, value = read(instance, property)
				local wanted = if target == "" then nil else found[target]
				if ok and (value == nil or typeof(value) == "Instance") and value ~= wanted then
					local apart = refsFound[node.id] or {}
					apart[property] = true
					refsFound[node.id] = apart
					if not listedDiffers[node.id] then
						listedDiffers[node.id] = listed(diverged.differs, node.id)
						if listedDiffers[node.id] then
							example(node.id, instance, property)
						end
					end
				end
			end
		end
	end
	-- The map changes, so edits waiting to be sent go. Instances that stay in it keep their
	-- connections: a big place is not unwatched and watched again whole on every hydrate.
	dirty, relocated, added, refused = {}, {}, {}, {}
	ids, idOf, owned, extras, statesDiffer, refsDiffer = {}, {}, ownedFound, foundExtras, statesFound, refsFound
	servicesDiffer = servicesFound
	for id, instance in found do
		setId(id, instance)
	end
	if watching then
		for instance in connections do
			if not idOf[instance] then
				unwatchOne(instance)
			end
		end
		for _, instance in ids do
			watchOne(instance)
			parentAt[instance] = instance.Parent
		end
	end
	return counts, diverged
end

-- ------------------------------------------------------------- applying

-- The instances in a base64 binary model.
local function instancesIn(model: any): { Instance }
	if type(model) ~= "string" then
		error("model must be base64 text", 0)
	end
	return SerializationService:DeserializeInstancesAsync(EncodingService:Base64Decode(buffer.fromstring(model)))
end

local function lookup(id: any): Instance
	local instance = if type(id) == "string" then ids[id] else nil
	if not instance then
		error(`Unknown instance id {id}`, 0)
	end
	return instance
end

-- Whether `copy` has a saved read-only property that differs from `live`, or another class.
local function needsReplace(live: Instance, copy: Instance): boolean
	if live.ClassName ~= copy.ClassName then
		return true
	end
	for _, name in propertiesOf(live.ClassName).fixed do
		local okLive, current = read(live, name)
		local okCopy, wanted = read(copy, name)
		if okLive and okCopy and current ~= wanted then
			return true
		end
	end
	return false
end

-- Give `live` exactly the attributes and tags of `copy`, setting only what differs. Markers stay.
-- An attribute Studio refuses is a warning, never a failed patch.
local function matchAttributesAndTags(live: Instance, copy: Instance)
	local attributes = copy:GetAttributes()
	attributes[ID_ATTRIBUTE] = nil
	local function set(name: string, value: any)
		if not pcall(live.SetAttribute, live, name, value) then
			warn(`[Hangar] Could not set attribute {name} on {live:GetFullName()} from files`)
		end
	end
	for name in live:GetAttributes() do
		if attributes[name] == nil and not isMarker(name) then
			set(name, nil)
		end
	end
	for name, value in attributes do
		if live:GetAttribute(name) ~= value then
			set(name, value)
		end
	end
	local tags = {}
	for _, tag in CollectionService:GetTags(copy) do
		tags[tag] = true
	end
	for _, tag in CollectionService:GetTags(live) do
		if not tags[tag] then
			CollectionService:RemoveTag(live, tag)
		end
		tags[tag] = nil
	end
	for tag in tags do
		CollectionService:AddTag(live, tag)
	end
end

-- Copy writable properties, attributes and tags from `copy` onto `live`, setting only what
-- differs. References to other instances are kept: the copy has none of them (a patch's `refs` set
-- them).
local function copyOnto(live: Instance, copy: Instance)
	for _, name in propertiesOf(live.ClassName).copied do
		local okCopy, wanted = read(copy, name)
		local okLive, current = read(live, name)
		if
			okCopy
			and okLive
			and current ~= wanted
			and typeof(wanted) ~= "Instance"
			and typeof(current) ~= "Instance"
		then
			pcall(function()
				(live :: any)[name] = wanted
			end)
		end
	end
	matchAttributesAndTags(live, copy)
end

-- Put `copy` in place of the instance named `id`, moving its children over.
local function replace(id: string, live: Instance, copy: Instance)
	copy:SetAttribute(ID_ATTRIBUTE, nil)
	for _, child in copy:GetChildren() do
		child:Destroy() -- an updated model holds the instance alone; never keep stray children
	end
	-- Parented first, so undo sees every move inside the place.
	copy.Parent = live.Parent
	for _, child in live:GetChildren() do
		child.Parent = copy
		if parentAt[child] then
			parentAt[child] = copy
		end
	end
	live.Parent = nil -- not Destroy: undo cannot bring a destroyed instance back
	unwatchOne(live)
	setId(id, copy)
	watchTree(copy)
end

-- A project file's JSON value as the type `current` has, or nil when it does not fit.
local function fromJson(current: any, json: any): any
	local kind = typeof(current)
	-- A fully qualified value ({ "UDim2": [[0.5, 10], [0, -4]] }) reads as its inner form.
	if type(json) == "table" and json[kind] ~= nil then
		json = json[kind]
	end
	if kind == typeof(json) and (kind == "boolean" or kind == "number" or kind == "string") then
		return json
	elseif kind == "EnumItem" then
		for _, item in current.EnumType:GetEnumItems() do
			if item.Name == json or item.Value == json then
				return item
			end
		end
		return nil
	elseif type(json) ~= "table" then
		return nil
	end
	local n = table.unpack
	local ok, value = pcall(function(): any
		if kind == "Color3" then
			return Color3.new(n(json))
		elseif kind == "Vector3" then
			return Vector3.new(n(json))
		elseif kind == "Vector2" then
			return Vector2.new(n(json))
		elseif kind == "UDim" then
			return UDim.new(n(json))
		elseif kind == "UDim2" then
			return UDim2.new(json[1][1], json[1][2], json[2][1], json[2][2])
		elseif kind == "NumberRange" then
			return NumberRange.new(n(json))
		elseif kind == "CFrame" then
			return CFrame.new(n(json))
		elseif kind == "Font" then
			return Font.new(json.family, (Enum.FontWeight :: any)[json.weight], (Enum.FontStyle :: any)[json.style])
		end
		return nil
	end)
	return if ok then value else nil
end

-- Set the property `name` the files own to `value`, which the files' value read as when `ok`. One
-- Studio does not take fails the patch, which is undone whole, so Studio never acks a revision it
-- lacks.
local function assign(live: Instance, name: string, ok: boolean, value: any)
	if not ok or not pcall(function()
		(live :: any)[name] = value
	end) then
		error(`Studio could not set {live:GetFullName()}.{name} from the files`, 0)
	end
end

local function update(change: any)
	if type(change) ~= "table" then
		error("each update must be a table", 0)
	end
	local live = lookup(change.id)
	local service = if opened and live.Parent == game then stateOf(live) else nil
	-- What this writes of the instance, for the close record (see overwritten).
	local written: Written = {}
	if change.model ~= nil then
		local copy = instancesIn(change.model)[1]
		if not copy then
			error(`The model for {change.id} is empty`, 0)
		end
		local pivot = takePivot(copy)
		-- `keys`: the files share the instance with the place, so it stays and takes only these
		-- properties from the copy, as a service takes `properties` (bridge 21).
		if type(change.keys) == "table" then
			for _, name in change.keys do
				local key = tostring(name)
				written[key] = true
				local ok, wanted = read(copy, key)
				if not ok or typeof(wanted) ~= "Instance" then
					assign(live, key, ok, wanted)
				end
			end
			copy:Destroy()
		-- `replace`: Hangar saw a saved property Luau cannot read differ (bridge 20).
		elseif change.replace == true or needsReplace(live, copy) then
			replace(change.id, live, copy)
			live = copy
			written["*"], written.Name = true, true
		else
			copyOnto(live, copy)
			copy:Destroy()
			written["*"], written.Name = true, true
		end
		if pivot then
			setPivots({ [live :: PVInstance] = pivot })
		end
	end
	-- A service's or Terrain's properties, written the way a project file holds them (Studio cannot
	-- load a service from a model). Each value is read against the type the property has now.
	if type(change.properties) == "table" then
		for name, json in change.properties do
			local ok, current = read(live, tostring(name))
			local value = if ok then fromJson(current, json) else nil
			assign(live, tostring(name), value ~= nil, value)
			written[tostring(name)] = true
		end
	end
	-- A shared instance's attributes and tags, on a stand-in Folder (bridge 12).
	if change.attributes ~= nil then
		local standIn = instancesIn(change.attributes)[1]
		if not standIn then
			error(`The attributes for {change.id} are empty`, 0)
		end
		matchAttributesAndTags(live, standIn)
		standIn:Destroy()
		written["@"], written["#"] = true, true
	end
	if type(change.name) == "string" then
		live.Name = change.name
		written.Name = true
	end
	if type(change.source) == "string" then
		if not live:IsA("LuaSourceContainer") then
			error(`{change.id} is not a script`, 0)
		end
		(live :: any).Source = change.source
		written.Source = true
	end
	-- Terrain's colors have no property, only SetMaterialColor: { Grass = { r, g, b }, ... }.
	if type(change.materialColors) == "table" and live:IsA("Terrain") then
		for name, rgb in change.materialColors do
			if type(name) == "string" and type(rgb) == "table" then
				pcall(function()
					(live :: Terrain):SetMaterialColor(
						(Enum.Material :: any)[name],
						Color3.fromRGB(tonumber(rgb[1]) or 0, tonumber(rgb[2]) or 0, tonumber(rgb[3]) or 0)
					)
				end)
			end
		end
	end
	overwritten(change.id, written, propertiesOf(live.ClassName).refs)
	if service then
		local before, done = service, live
		table.insert(afterPatch, function()
			absorb(done, before, change)
		end)
	end
end

-- Add a model under the instance named `parent`, recording its ids and the owned ones among them.
-- A service under the root comes as its class (`service`) and `id` instead (bridge 20): Studio
-- cannot load a service from a model, so it is taken as it is, with the files' properties,
-- attributes and tags set on it, and its children come as additions of their own.
local function add(addition: any)
	if type(addition) ~= "table" then
		error("each addition must be a table", 0)
	end
	local parent = if addition.service == nil then lookup(addition.parent) else nil
	if owned and type(addition.owned) == "table" then
		for _, id in addition.owned do
			if type(id) == "string" then
				owned[id] = true
			end
		end
	end
	if addition.service ~= nil then
		local class, id = addition.service, addition.id
		if type(class) ~= "string" or type(id) ~= "string" then
			error("a service addition needs its class and id", 0)
		end
		local ok, service = pcall(function(): Instance
			return game:GetService(class :: any)
		end)
		if not ok or typeof(service) ~= "Instance" then
			error(`Studio has no service {class}`, 0)
		end
		setId(id, service)
		update({ id = id, properties = addition.properties, attributes = addition.attributes })
		if watching then
			watchOne(service)
		end
		return
	end
	for _, root in instancesIn(addition.model) do
		local pivots = take(root)
		root.Parent = parent
		setPivots(pivots)
		watchTree(root)
	end
end

-- Point references where the files say, once the rest of a patch is in place (bridge 20). Each of
-- `refs` is { id, property, target }, no target for none. One that cannot be set is a warning.
local function setRefs(refs: any)
	if type(refs) ~= "table" then
		return
	end
	for _, entry in ipairs(refs) do
		local instance = if type(entry) == "table" and type(entry.id) == "string" then ids[entry.id] else nil
		local property = if instance then entry.property else nil
		if instance and type(property) == "string" then
			local target = if type(entry.target) == "string" then ids[entry.target] else nil
			local ok, current = read(instance, property)
			local function set()
				(instance :: any)[property] = target
			end
			if type(entry.target) == "string" and not target then
				warn(`[Hangar] {instance:GetFullName()}.{property} points at an instance this Studio lacks`)
			elseif (ok and current == target) or pcall(set) then
				overwritten(entry.id, { [property] = true }, propertiesOf(instance.ClassName).refs)
			else
				warn(`[Hangar] Could not set {instance:GetFullName()}.{property} from files`)
			end
		end
	end
end

local function applyPatch(patch: any): number
	for _, id in ipairs(patch.removed or {}) do
		local instance = if type(id) == "string" then ids[id] else nil
		if instance then -- already gone is fine
			forget(instance)
			instance.Parent = nil -- not Destroy, so undo brings it back
		end
		if type(id) == "string" then
			overwritten(id, { ["!"] = true }, {})
		end
	end
	for _, addition in ipairs(patch.added or {}) do
		add(addition)
	end
	for _, change in ipairs(patch.updated or {}) do
		update(change)
	end
	setRefs(patch.refs)
	return patch.revision
end

-- Run `f` as one undo step named `label`, quietly; if it fails, undo it whole, the map and what it
-- would change in the close record included (see afterPatch), and raise its error.
local function recorded(label: string, f: () -> ())
	local before, beforeOf = table.clone(ids), table.clone(idOf)
	-- A playtest has no undo history.
	local recording = if RunService:IsEdit() then ChangeHistoryService:TryBeginRecording(label) else nil
	local ok, problem = pcall(quietly, f)
	if recording then
		ChangeHistoryService:FinishRecording(
			recording,
			if ok then Enum.FinishRecordingOperation.Commit else Enum.FinishRecordingOperation.Cancel
		)
	end
	local commits = table.clone(afterPatch)
	table.clear(afterPatch)
	if not ok then
		ids, idOf = before, beforeOf
		error(problem, 0)
	end
	for _, commit in commits do
		commit()
	end
end

-- Apply one patch, removed then added then updated, as one undo step ("Hangar sync"). Studio keeps
-- script Source out of undo, so undo leaves Source edits. A patch that fails is undone whole, the
-- map included, and its error raised. Returns its revision. An empty patch (the revision of this
-- Studio's own edit, written back) records nothing, so the user's redo stays.
function Sync.apply(patch: any): number
	if type(patch) ~= "table" or type(patch.revision) ~= "number" then
		error("sync needs a revision", 0)
	end
	local empty = next(patch.removed or {}) == nil and next(patch.added or {}) == nil
	if empty and next(patch.updated or {}) == nil and next(patch.refs or {}) == nil then
		return patch.revision
	end
	local revision = 0
	recorded("Hangar sync", function()
		revision = applyPatch(patch)
	end)
	return revision
end

-- Resolve divergences in favor of the files (`args.keep` "files"): give instances the files'
-- version (`updated`, as a patch's), add what Studio lacks (`added`), point references where the
-- files say (`refs`, as a patch's), and remove Studio-only instances by key (`discard`), as one
-- undo step. Or of Studio ("studio"): send instances that differ (`send`, ids: Source, and
-- properties, attributes and tags where those differ) and Studio-only instances (`extra`, keys) to
-- Hangar as edits, now; an error when Hangar does not answer them.
function Sync.resolve(args: any): any
	if type(args) ~= "table" then
		error("resolve needs arguments", 0)
	end
	if args.keep == "files" then
		recorded("Hangar: keep files", function()
			-- References found apart that `refs` does not set are ones the files cleared (see
			-- Sync.hydrate): nil, as the files have them.
			local cleared: { [string]: { [string]: boolean } } = {}
			for _, change in ipairs(if type(args.updated) == "table" then args.updated else {}) do
				cleared[change.id] = refsDiffer[change.id]
				update(change)
				statesDiffer[change.id] = nil
				servicesDiffer[change.id] = nil
				refsDiffer[change.id] = nil
			end
			for _, addition in ipairs(if type(args.added) == "table" then args.added else {}) do
				add(addition)
			end
			setRefs(args.refs)
			for _, entry in ipairs(if type(args.refs) == "table" then args.refs else {}) do
				local apart = if type(entry) == "table" then cleared[entry.id] else nil
				if apart and type(entry.property) == "string" then
					apart[entry.property] = nil
				end
			end
			-- Their Rojo_Target_ attribute goes too: the files name no target, and a shared instance
			-- whose files set no attributes keeps Studio's, the stale one included.
			for id, properties in cleared do
				local instance = ids[id]
				for property in if instance then properties else {} do
					pcall(function()
						(instance :: any)[property] = nil
					end)
					pcall((instance :: Instance).SetAttribute, instance, `Rojo_Target_{property}`, nil)
				end
			end
			for _, key in ipairs(if type(args.discard) == "table" then args.discard else {}) do
				local instance = if type(key) == "string" then extras[key] else nil
				if instance then
					extras[key] = nil
					instance.Parent = nil -- not Destroy, so undo brings it back
				end
			end
		end)
		return { kept = "files" }
	elseif args.keep == "studio" then
		while sending do
			task.wait()
		end
		if not watching or not send then
			error("Two-way sync is not running in this Studio", 0)
		end
		local resolving: { [Instance]: boolean } = {}
		local changed = if type(args.send) == "table" then args.send else {}
		local extra = if type(args.extra) == "table" then args.extra else {}
		for _, id in ipairs(changed) do
			local instance = if type(id) == "string" then ids[id] else nil
			if instance then
				resolving[instance] = true
				local entry: Dirty = dirty[instance] or {}
				local differs = statesDiffer[id]
				entry.source = instance:IsA("LuaSourceContainer")
				if differs then
					local keys = entry.props or {}
					keys["*"] = true
					entry.props = keys
				end
				-- A service's own properties go as values (see serviceValues).
				if servicesDiffer[id] then
					local keys = entry.service or {}
					for key in servicesDiffer[id] do
						keys[key] = true
					end
					entry.service = keys
				end
				if refsDiffer[id] then
					local refs = entry.refs or {}
					for name in refsDiffer[id] do
						refs[name] = true
					end
					entry.refs = refs
				end
				dirty[instance] = entry
			end
		end
		for _, key in ipairs(extra) do
			local instance = if type(key) == "string" then extras[key] else nil
			if instance and instance.Parent then
				resolving[instance] = true
				added[instance] = true
				for _, each in preorder(instance) do
					watchOne(each)
				end
			end
		end
		if not flush(resolving) then
			error("Hangar could not confirm all the selected Studio edits. Check sync status and the sync log.", 0)
		end
		for _, key in ipairs(extra) do
			local instance = extras[key]
			if instance and instance.Parent and resolving[instance] and not idOf[instance] then
				keepQueued("unanswered")
				rematch("Studio could not send a selected addition")
				error("A selected addition did not reach the files. Check sync status and the sync log.", 0)
			end
		end
		for _, id in ipairs(changed) do
			statesDiffer[id] = nil
			servicesDiffer[id] = nil
			refsDiffer[id] = nil
		end
		for _, key in ipairs(extra) do
			extras[key] = nil
		end
		return { kept = "studio" }
	end
	error("keep must be files or studio", 0)
end

-- Whether this Studio's edits go back to Hangar right now (two-way sync on, and matched).
function Sync.isWatching(): boolean
	return watching and send ~= nil
end

-- Whether the files own what is under a synced instance, so a new child there becomes a file.
function Sync.filesOwnChildren(instance: Instance): boolean
	return idOf[instance] ~= nil and not isOwned(instance)
end

-- Send pending edits now rather than after BATCH, for an agent's tool that just changed the place:
-- once the deferred events its change caused have fired, batches go until nothing with an id waits.
function Sync.flushNow()
	if not watching then
		return
	end
	task.wait()
	for _ = 1, 5 do
		-- A batch on its way first: what waits goes after its answer.
		while sending do
			task.wait()
		end
		if not watching or (next(dirty) == nil and next(added) == nil and next(relocated) == nil) then
			return
		end
		flush()
	end
end

-- An undo step named `step` finished, or an undo or redo took one back: an edit, unless it is
-- Hangar's own sync step. The bridge calls it from ChangeHistoryService's events.
function Sync.edited(step: string?)
	if not (step and SYNC_STEPS[step]) then
		edits += 1
	end
end

-- How many edits this Studio made so far: each edit two-way sync noted, two-way sync on or off,
-- each new instance in a watched service, and each undo step but Hangar's own (see Sync.edited).
-- Batching, sending and matching again move it no more. Closing reads it with its capture of what lives only here and
-- asks again before Studio ends, so an edit made in between is not lost (see `unsaved` in
-- HangarBridge.luau).
function Sync.edits(): number
	return edits
end

-- The instance named `id`, if this Studio has it.
function Sync.get(id: string): Instance?
	return ids[id]
end

-- The id of a synced instance.
function Sync.idOf(instance: Instance): string?
	return idOf[instance]
end

export type StudioOnly = { parent: Instance, children: { Instance } }
-- `terrain`: Terrain, when it changed since the place opened (see Sync.checkTerrain, Sync.stepped
-- and Sync.collect) and has cells. No file holds voxels, so this is the only
-- copy, even where a file sets Terrain's properties. `cleared`: it changed to no cells at all.
-- `published` and `changed`: see opened. `accounted`: the record saw every edit since the place
-- opened (see opened). `unwrittenEdits`: each instance with edits two-way sync did not write, for
-- Hangar to check against the files (see UnwrittenOf).
-- `services`: each service property and attribute that differs from its state at open, which
-- Hangar's own writes from the files move along (see absorb): Studio cannot copy a service and two-way
-- sync never writes its properties, so each is an edit closing loses, unless the files hold it (another
-- tool sets a service's values from them too), which Hangar checks.
export type Unsaved = {
	groups: { StudioOnly },
	terrain: Terrain?,
	cleared: boolean,
	published: boolean,
	changed: string?,
	accounted: boolean,
	unwrittenEdits: { UnwrittenOf },
	services: { ServiceEdit },
}
-- A service's property or attribute that changed in this Studio (see Unsaved), with the service's
-- `id` and `hashes` as UnwrittenOf has them, where it is synced, for Hangar to check against the files.
export type ServiceEdit = {
	service: string,
	property: string?,
	attribute: string?,
	id: string?,
	hashes: { [string]: number }?,
}

-- An instance with edits in the close record (see Opened), for Hangar to check against the files
-- as the lane closes (see Unsaved), so an edit the files hold now counts as written however it got
-- there: its id, its edits by key, and the instance as this Studio has it now. `parent`: its
-- parent's id, nil where that is not synced; `removed`: it is out of the place. `source` and
-- `hashes`: its Source's sourceHash, and the hash of each property it reads and of its attributes
-- and tags ("@"), as a hydrate hashes them (see hashesOf); only for the first MAX_HASHED. The
-- rest are `unhashed`, and Hangar asks for them in pages (see Sync.unwrittenStates).
export type UnwrittenOf = {
	id: string,
	edits: { [string]: Unwritten },
	name: string?,
	parent: string?,
	removed: boolean,
	source: number?,
	hashes: { [string]: number }?,
	unhashed: boolean?,
}
-- Most instances one reply hashes (see UnwrittenOf), so it stays small and quick.
local MAX_HASHED = 500

local function unwrittenOf(id: string, edits: { [string]: Unwritten }, hashed: boolean): UnwrittenOf
	local instance = ids[id]
	local found: UnwrittenOf = { id = id, edits = edits, removed = instance == nil or instance.Parent == nil }
	if not instance then
		return found
	end
	found.name = instance.Name
	found.parent = if instance.Parent then idOf[instance.Parent] else nil
	if hashed then
		local keys = { "@" }
		for key in propertiesOf(instance.ClassName).tracked do
			table.insert(keys, key)
		end
		local hashes: { [string]: number } = {}
		for index, hash in hashesOf(instance, keys) do
			hashes[keys[index]] = hash
		end
		found.hashes = hashes
		if instance:IsA("LuaSourceContainer") then
			found.source = sourceHash((instance :: any).Source)
		end
	else
		found.unhashed = true
	end
	return found
end

-- The synced instances `list` names (untrusted: ids, at most MAX_HASHED), each as this Studio has
-- it now, hashed, with no edits: for an `unsaved` reply's entries past the first MAX_HASHED, which
-- Hangar asks for in pages as the lane closes (see `unwritten_edit` in engine.rs).
function Sync.unwrittenStates(list: any): { UnwrittenOf }
	if type(list) ~= "table" then
		error("unwrittenOf needs ids", 0)
	end
	local found: { UnwrittenOf } = {}
	for _, id in list do
		if #found >= MAX_HASHED then
			break
		elseif type(id) == "string" then
			table.insert(found, unwrittenOf(id, {}, true))
		end
	end
	table.clear(hashedTexts)
	return found
end

-- The children of a node of `mapped` (see Sync.studioOnly), by name and class, each list in order.
-- Untrusted: what is not a node is skipped.
local function mappedChildren(node: any): { [string]: { any } }
	local byKey: { [string]: { any } } = {}
	local children = if type(node) == "table" then node[3] else nil
	for _, child in if type(children) == "table" then children else {} do
		if type(child) == "table" and type(child[1]) == "string" and type(child[2]) == "string" then
			local key = child[1] .. "\0" .. child[2]
			local alike = byKey[key] or {}
			table.insert(alike, child)
			byKey[key] = alike
		end
	end
	return byKey
end

-- What lives only in this Studio, which no file holds (bridge 21): under the services `containers`
-- names, each instance neither in the map nor in the baseline, under the nearest one that is, by
-- that parent, and Terrain when it changed. What cannot be saved (not Archivable) is left out. Nil
-- when this Studio cannot tell (see opened). With `mapped`, the files' tree by name and class
-- (`[name, className, children]` per node, from the services down), the map is that instead of
-- the ids: Hangar sends it where another tool (Rojo, Argon) or nothing syncs this Studio, whose
-- ids are only what its build had. Each node takes the first child of its name and class, as a
-- build over a place does. Edits to baseline instances are only noted, in a published lane
-- (`changed`), edits two-way sync did not write listed for Hangar to check (`unwrittenEdits`), and
-- services' own edits listed (`services`). `digest`: as Sync.collect takes it, to tell whether
-- Terrain changed since the place opened.
function Sync.studioOnly(containers: { string }, digest: Digest, mapped: any?): Unsaved?
	local record = opened
	if not record then
		return nil
	end
	local known = record.baseline
	local found: { StudioOnly } = {}
	local byPath = type(mapped) == "table"
	local function visit(parent: Instance, node: any)
		local group: StudioOnly? = nil
		local alike: { [string]: { any } } = if byPath then mappedChildren(node) else {}
		for _, child in parent:GetChildren() do
			local list = alike[child.Name .. "\0" .. child.ClassName]
			local match = if list then table.remove(list, 1) else nil
			if match or (not byPath and idOf[child]) or known[child] then
				visit(child, match)
			elseif child.Archivable then
				if not group then
					group = { parent = parent, children = {} }
					table.insert(found, group :: StudioOnly)
				end
				table.insert((group :: StudioOnly).children, child)
			end
		end
	end
	local services = mappedChildren({ "", "DataModel", mapped })
	for _, name in containers do
		local service = game:FindService(name)
		if service then
			local list = services[service.Name .. "\0" .. service.ClassName]
			visit(service, if list then list[1] else nil)
		end
	end
	local terrain = terrainOf()
	Sync.checkTerrain()
	local cells = cellsOf(terrain)
	local changed = record.terrainChanged == true or cells ~= record.cells
	if not changed and terrain and cells > 0 then
		-- Without a digest yet (still being taken, see Sync.collect), a repaint may be in it: changed.
		local now = if record.terrainSum ~= nil then digest(terrain, false) else nil
		changed = now == nil or now ~= record.terrainSum
		-- Once changed, a later close (one that stayed open) saves it without comparing again.
		record.terrainChanged = changed
	end
	local unwrittenEdits: { UnwrittenOf } = {}
	for id, edits in record.unwritten or {} do
		table.insert(unwrittenEdits, unwrittenOf(id, edits, #unwrittenEdits < MAX_HASHED))
	end
	table.clear(hashedTexts)
	local edits: { ServiceEdit } = {}
	local before, now = record.services or {}, stateOfServices(containers)
	for _, name in containers do
		local was, is = before[name], now[name]
		local service = game:FindService(name)
		local id = if service then idOf[service] else nil
		local hashes: { [string]: number }? = nil
		if was and is then
			local function compare(key: string)
				if not same(was[key], is[key]) then
					local attribute = string.sub(key, 1, 1) == "@"
					if id and not hashes then
						hashes = unwrittenOf(id, {}, true).hashes
					end
					table.insert(edits, {
						service = name,
						property = if attribute then nil else key,
						attribute = if attribute then string.sub(key, 2) else nil,
						id = id,
						hashes = hashes,
					})
				end
			end
			for key in was do
				compare(key)
			end
			for key in is do
				if was[key] == nil then
					compare(key)
				end
			end
		end
	end
	table.clear(hashedTexts)
	return {
		groups = found,
		terrain = if terrain and changed and cells > 0 then terrain else nil,
		cleared = cells == 0 and record.cells > 0,
		published = record.published,
		changed = record.changed,
		accounted = record.unwritten ~= nil and record.services ~= nil,
		unwrittenEdits = unwrittenEdits,
		services = edits,
	}
end

return Sync
