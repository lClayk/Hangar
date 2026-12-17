-- SPDX-License-Identifier: MPL-2.0
-- Drives Sync.luau's edit bookkeeping outside Studio, with just enough of Roblox stubbed for it:
-- a batch where Hangar writes one edit and refuses another, file patches that write part of an
-- instance, all of it, or fail, two-way sync off and on again, closing's change stamp, a batch
-- Hangar never answers and edits made while it waited, Terrain's digest as the place opened, and what
-- lives only in a Studio another tool syncs, by the files' paths.
-- Closing a lane trusts this record (see `opened` in Sync.luau), and has Hangar check what it
-- lists against the files (the Rust close test). CI runs it: `lune run tests/bridge_sync`.

local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local task = require("@lune/task")

-- ------------------------------------------------------------- a small Roblox

local function signal()
	local handlers = {}
	local self = {}
	function self:Connect(handler)
		handlers[handler] = true
		return {
			Disconnect = function()
				handlers[handler] = nil
			end,
		}
	end
	function self:Fire(...)
		for handler in handlers do
			handler(...)
		end
	end
	return self
end

local IS_A = {
	ModuleScript = { LuaSourceContainer = true },
	Part = { Part = true, BasePart = true, PVInstance = true },
	Workspace = { Workspace = true, Model = true, PVInstance = true },
}

-- What ReflectionService says of a class: saved properties a plugin reads and writes.
local PROPERTIES = { Part = { "Name", "Color", "Transparency" }, Workspace = { "Name", "Gravity" } }

local Instance = {}
local methods = {}

local function new(className: string, name: string, props: { [string]: any }?)
	local events = {
		Changed = signal(),
		AttributeChanged = signal(),
		DescendantAdded = signal(),
		AncestryChanged = signal(),
	}
	-- Name and Parent stay off the table itself, so setting them goes through __newindex.
	local all = props or {}
	all.Name = name
	local state =
		{ ClassName = className, Archivable = true, attributes = {}, children = {}, props = all, events = events }
	return setmetatable(state, Instance)
end

function Instance.__index(self, key)
	if key == "Parent" then
		return rawget(self, "parent")
	end
	return methods[key] or rawget(self, "events")[key] or rawget(self, "props")[key]
end

function Instance.__newindex(self, key, value)
	if key == "Parent" then
		local before = rawget(self, "parent")
		if before then
			table.remove(before.children, table.find(before.children, self))
		end
		rawset(self, "parent", value)
		if value then
			table.insert(value.children, self)
		end
	else
		self.props[key] = value
	end
	self.events.Changed:Fire(key)
end

function methods:IsA(className)
	return self.ClassName == className or className == "Instance" or (IS_A[self.ClassName] or {})[className] == true
end
function methods:GetChildren()
	return table.clone(self.children)
end
function methods:GetDescendants()
	local out = {}
	for _, child in self.children do
		table.insert(out, child)
		for _, descendant in child:GetDescendants() do
			table.insert(out, descendant)
		end
	end
	return out
end
function methods:FindFirstChildOfClass(className)
	for _, child in self.children do
		if child.ClassName == className then
			return child
		end
	end
	return nil
end
function methods:FindFirstAncestorOfClass(_className)
	return nil
end
function methods:GetAttribute(name)
	return self.attributes[name]
end
function methods:GetAttributes()
	return table.clone(self.attributes)
end
function methods:SetAttribute(name, value)
	self.attributes[name] = value
	self.events.AttributeChanged:Fire(name)
end
function methods:GetPropertyChangedSignal(_property)
	return signal()
end
function methods:GetFullName()
	local parent = self.Parent
	if parent == nil or parent.ClassName == "DataModel" then
		return self.Name
	end
	return `{parent:GetFullName()}.{self.Name}`
end
function methods:Clone()
	return new(self.ClassName, self.Name, table.clone(self.props))
end
function methods:Destroy() end

local game = new("DataModel", "Game")
local workspace = new("Workspace", "Workspace")
workspace.Parent = game

-- Models a patch carries, by their text: DeserializeInstancesAsync hands back a fresh copy.
local models: { [string]: () -> any } = {}

local services = {
	ChangeHistoryService = {
		OnUndo = signal(),
		OnRedo = signal(),
		TryBeginRecording = function()
			return "step"
		end,
		FinishRecording = function() end,
	},
	CollectionService = {
		TagAdded = signal(),
		GetAllTags = function()
			return {}
		end,
		GetTags = function()
			return {}
		end,
		GetInstanceAddedSignal = signal,
		GetInstanceRemovedSignal = signal,
	},
	RunService = {
		IsEdit = function()
			return true
		end,
	},
	EncodingService = {
		Base64Encode = function(_, data)
			return data
		end,
		Base64Decode = function(_, data)
			return data
		end,
		-- What is hashed, as is, so a test sees which bytes count.
		ComputeBufferHash = function(_, data)
			local copy = buffer.create(buffer.len(data))
			buffer.copy(copy, 0, data)
			return copy
		end,
	},
	ReflectionService = {
		GetPropertiesOfClass = function(_, className)
			local out = {}
			for _, name in PROPERTIES[className] or {} do
				table.insert(
					out,
					{ Name = name, Serialized = true, Permits = { Read = "None", Write = "None" }, Type = {} }
				)
			end
			return out
		end,
	},
	SerializationService = {
		SerializeInstancesAsync = function()
			return buffer.fromstring("model")
		end,
		DeserializeInstancesAsync = function(_, data)
			return { models[buffer.tostring(data)]() }
		end,
	},
	Workspace = workspace,
}
function methods:GetService(name)
	return services[name]
end
function methods:FindService(name)
	return services[name]
end

local warnings = {}
local env = {
	game = game,
	typeof = function(value)
		return if getmetatable(value) == Instance then "Instance" else typeof(value)
	end,
	Instance = { new = function(className)
		return new(className, className)
	end },
	shared = {},
	task = task,
	Enum = {
		FinishRecordingOperation = { Commit = "Commit", Cancel = "Cancel" },
		HashAlgorithm = { Blake3 = "Blake3" },
		CompressionAlgorithm = { Zstd = "Zstd" },
	},
	warn = function(...)
		table.insert(warnings, table.concat({ ... }, " "))
	end,
}

-- ------------------------------------------------------------- the place

local a = new("Part", "Door", { Color = "red", Transparency = 0 })
local b = new("Part", "Lamp", { Color = "white", Transparency = 0 })
a.Parent, b.Parent = workspace, workspace
-- Terrain with cells, as the place opened.
local terrain = new("Terrain", "Terrain", {
	CountCells = function()
		return 100
	end,
	MaxExtents = { Min = "0", Max = "9" },
})
terrain.Parent = workspace
-- Terrain's digest (see Sync.Digest): what the stub says, counting each copy.
local digest, copies, backgrounds = "before", 0, 0
local function digestOf(_land, background: boolean): string?
	copies += 1
	backgrounds += if background then 1 else 0
	return digest
end
a:SetAttribute("HangarId", "1")
b:SetAttribute("HangarId", "2")
models.door = function()
	return new("Part", "Door", { Color = "green", Transparency = 0.5 })
end

local path = "crates/server/bridge/Sync.luau"
local Sync = luau.load(fs.readFile(path), { debugName = path, environment = env })()

local function check(ok: boolean, what: string)
	if not ok then
		error(what, 2)
	end
end

-- What closing lists for Hangar to check against the files (see UnwrittenOf in Sync.luau).
local function listed(): { any }
	local found = Sync.studioOnly({ "Workspace" }, digestOf)
	check(found ~= nil and found.accounted, "the record sees every edit")
	return found.unwrittenEdits
end

-- The edits closing lists, as it names each and why, sorted: "" when there are none.
local function unwritten(): string
	local out = {}
	for _, of in listed() do
		for _, edit in of.edits do
			table.insert(out, `{edit.what} {edit.why}`)
		end
	end
	table.sort(out)
	return table.concat(out, ", ")
end

-- A text's hash, as Sync.luau's sourceHash and dom.rs's source_hash work it out.
local function hash(text: string): number
	local out = 5381
	for index = 1, #text do
		out = (out * 33 + string.byte(text, index)) % 4294967296
	end
	return out
end

Sync.collect(false, { "Workspace" }, digestOf)
task.wait()
Sync.setOwned({})

-- Hangar refuses every properties change and writes the rest, unless it is down: then it never
-- answers. `during` runs once while a batch waits for the answer.
local batches, down = 0, false
local during: (() -> ())? = nil
local function sender(changes)
	batches += 1
	local meanwhile = during
	during = nil
	if meanwhile then
		meanwhile()
	end
	if down then
		return nil
	end
	local refused = {}
	for index, change in changes do
		if change.kind == "properties" then
			table.insert(refused, index)
		end
	end
	return { remap = {}, adopted = {}, skipped = {}, unwritten = refused }
end
Sync.watch(sender)

-- One batch, one edit written and one refused: the refused one stays for close.
a.Color = "blue"
b.Name = "Lamp2"
Sync.flushNow()
check(batches == 1, "one batch went")
check(unwritten() == "Workspace.Door (Color) refused", `the refused Color stays, got {unwritten()}`)

-- A patch writing another property of the Door leaves its Color unwritten.
Sync.apply({ revision = 1, updated = { { id = "1", model = "door", keys = { "Transparency" } } } })
task.wait()
check(unwritten() == "Workspace.Door (Color) refused", "a partial patch keeps the refused Color")

-- A patch that fails is undone whole, and so is what it would clear.
local applied = pcall(Sync.apply, { revision = 2, updated = { { id = "1", model = "door" }, { id = "gone" } } })
task.wait()
check(not applied, "the patch fails")
check(unwritten() == "Workspace.Door (Color) refused", "a failed patch keeps the refused Color")

-- The files writing all of the Door overwrite Studio's Color.
Sync.apply({ revision = 3, updated = { { id = "1", model = "door" } } })
task.wait()
check(unwritten() == "", "the whole Door came from the files")

-- Two-way sync off: an edit is noted, never sent.
Sync.watch(nil)
b.Name = "Lamp3"
Sync.flushNow()
check(batches == 1, "nothing is sent with two-way sync off")
check(unwritten() == "Workspace.Lamp3 (Name) unsent", "an edit with two-way sync off stays for close")

-- Closing lists the Lamp as Studio has it now, hashed the way dom.rs hashes the files' state, so
-- Hangar counts an edit as written once the files hold it, an undone one too.
local lamp = listed()[1]
check(lamp.id == "2" and lamp.name == "Lamp3" and not lamp.removed, "the Lamp as Studio has it")
check(lamp.hashes.Color == hash("pColor=s5:white"), "a property hashed as the files' state is")
check(lamp.hashes.Transparency == hash("pTransparency=n0"), "a number in thousandths")
check(lamp.hashes["@"] ~= nil, "its attributes and tags")

-- Two-way sync on again: what was noted while it was off goes to Hangar, which writes it.
Sync.watch(sender)
Sync.flushNow()
check(batches == 2, "the noted edit is sent once two-way sync is on")
check(unwritten() == "", "Hangar wrote the Lamp's name")

-- Closing's change stamp: a patch from the files and Hangar's own sync step leave it, an edit moves
-- it, two-way sync on or off, and sending an edit again does not (see Sync.edits).
local stamp = Sync.edits()
Sync.apply({ revision = 4, updated = { { id = "1", model = "door", keys = { "Transparency" } } } })
task.wait()
Sync.edited("Hangar sync")
check(Sync.edits() == stamp, "neither a patch nor Hangar's sync step is an edit")
b.Transparency = 0.25
Sync.flushNow()
check(Sync.edits() > stamp, "an edit moves the stamp")
Sync.watch(nil)
b.Transparency = 0.5
Sync.flushNow()
check(Sync.edits() > stamp + 1, "an edit with two-way sync off moves it too")
stamp = Sync.edits()
Sync.watch(sender)
Sync.flushNow()
check(batches == 4 and Sync.edits() == stamp, "sending a noted edit once two-way sync is on is no edit")

-- Hangar never answers a batch: its edits count as not written, as far as this Studio can tell,
-- until closing has Hangar check them against the files. This Studio then matches the files again.
down = true
local sent = batches
b.Transparency = 1
Sync.flushNow()
check(batches == sent + 1, "the batch went")
check(unwritten() == "Workspace.Lamp3 (Transparency) unanswered", `an unanswered edit stays, got {unwritten()}`)
check(listed()[1].hashes.Transparency == hash("pTransparency=n1000"), "with Studio's value now")
check(Sync.takeRematch() ~= nil, "this Studio matches the files again")

-- Edits made while that batch waited stay too, before matching again drops them: the Door's Color
-- goes, and is put back while Hangar does not answer, and the Lamp's Color changes meanwhile.
Sync.watch(sender)
during = function()
	a.Color = "green"
	b.Color = "black"
end
a.Color = "orange"
Sync.flushNow()
local after = unwritten()
check(string.find(after, "Workspace.Door (Color) unanswered", 1, true) ~= nil, `the sent edit stays, got {after}`)
check(string.find(after, "Workspace.Lamp3 (Color) unanswered", 1, true) ~= nil, `a queued edit stays, got {after}`)
check(Sync.takeRematch() ~= nil, "this Studio matches the files again")

-- A command deadline can cancel the coroutine after the edits left the queue.
local waitingForReply = false
Sync.watch(function()
	waitingForReply = true
	coroutine.yield()
end)
a.Transparency = 0.75
local interrupted = coroutine.create(function()
	Sync.resolve({ keep = "studio", send = { "1" } })
end)
check(coroutine.resume(interrupted) and waitingForReply, "the write is waiting")
coroutine.close(interrupted)
Sync.cancelBatch(interrupted)
check(string.find(unwritten(), "Workspace.Door (Transparency) unanswered", 1, true) ~= nil,
	"closing still checks edits from the cancelled batch")
Sync.unwatch()
check(#warnings == 0, `no warnings: {table.concat(warnings, "; ")}`)
print("Sync bookkeeping: ok")

-- ------------------------------------------------------------- Terrain

-- A model's digest leaves out each copy's UniqueIds and keeps the rest. A real model from rbx-dom,
-- with an extra PROP chunk (classId 8, a name and its type) before its END chunk, stored as is or
-- as an LZ4 block that reaches the name through a match.
local model = roblox.serializeModel({ roblox.Instance.new("Part") })
check(string.sub(model, -25, -22) == "END" .. string.char(0), "a model ends with its END chunk")
local function prop(name: string, kind: number, value: string, lz4: boolean): string
	local head = string.pack("<I4I4", 8, #name)
	local data = head .. name .. string.char(kind) .. value
	local stored = data
	if lz4 then
		-- The class id as literals, the name's length as a 4-byte match of them, then the rest.
		local rest = name .. string.char(kind) .. value
		stored = string.char(0x40) .. string.pack("<I4I2", 8, 4) .. string.char(0xF0, #rest - 15) .. rest
	end
	local compressed = if lz4 then #stored else 0
	local chunk = "PROP" .. string.pack("<I4I4I4", compressed, #data, 0) .. stored
	return string.sub(model, 1, -26) .. chunk .. string.sub(model, -25)
end
local function sum(data: string): string
	return Sync.modelSum(buffer.fromstring(data))
end
for _, lz4 in { false, true } do
	local first = prop("UniqueId", 0x1F, string.rep("a", 16), lz4)
	local second = prop("UniqueId", 0x1F, string.rep("b", 16), lz4)
	check(first ~= second and sum(first) == sum(second), `copies differing in UniqueId are the same (lz4 {lz4})`)
	local named, renamed = prop("Tag", 0x01, string.rep("a", 16), lz4), prop("Tag", 0x01, string.rep("b", 16), lz4)
	check(sum(named) ~= sum(renamed), `other properties count (lz4 {lz4})`)
end

-- Closing compares Terrain with its digest as the place opened, taken once in the background, and
-- only a different digest saves it.
local function savedBy(sync): boolean
	local found = sync.studioOnly({ "Workspace" }, digestOf)
	return found ~= nil and found.terrain == terrain
end
check(backgrounds == 1, "Terrain is copied once in the background, as the place opens")
Sync.beforeLuau()
Sync.stepped("Move")
local copied = copies
check(not savedBy(Sync), "Luau and edits that left Terrain as it was save nothing")
check(copies == copied + 1 and backgrounds == 1, "close copies it again, without yielding")
digest = "repainted"
check(savedBy(Sync), "a repaint, however it was made, saves Terrain")
digest = "before"
check(savedBy(Sync), "a close tried again saves it without comparing")

-- Before the digest is ready, Luau, an undo step but Hangar's own tools' and a close count Terrain
-- as changed: each may repaint cells not yet copied. Nothing waits for the digest.
local function opening(meanwhile: (any) -> ())
	local crate = new("Part", "Crate", { Color = "red", Transparency = 0 })
	crate.Parent = workspace
	crate:SetAttribute("HangarId", "9")
	local fresh = table.clone(env)
	fresh.shared = {}
	local again = luau.load(fs.readFile(path), { debugName = path, environment = fresh })()
	local taking = true
	again.collect(false, { "Workspace" }, function(_land, _background)
		task.wait()
		taking = false
		return digest
	end)
	meanwhile(again)
	while taking do
		task.wait()
	end
	return savedBy(again)
end
check(not opening(function(sync)
	sync.stepped("Hangar MCP")
end), "Hangar's own tools cannot repaint Terrain")
check(opening(function(sync)
	sync.beforeLuau()
end), "Luau before the digest")
check(opening(function(sync)
	sync.stepped("Paint")
end), "an undo step before the digest")
check(opening(function(sync)
	check(savedBy(sync), "a close before the digest")
end), "and it stays changed")
print("Terrain digest: ok")

-- ------------------------------------------------------------- another tool's Studio

-- Where another tool (Rojo, Argon) or nothing syncs a Studio, Hangar sends the files' tree, and what
-- lives only there goes by its paths and classes: the ids are only what the build had, so an
-- instance the tool added from a new file since is the files', and what was made in it is not.
local shop = new("Part", "Shop", { Color = "red", Transparency = 0 })
shop.Parent = workspace
shop:SetAttribute("HangarId", "s")
workspace:SetAttribute("HangarId", "w")
local fresh = table.clone(env)
fresh.shared = {}
local other = luau.load(fs.readFile(path), { debugName = path, environment = fresh })()
other.collect(false, { "Workspace" }, digestOf)
task.wait()
local sign = new("Part", "Sign", { Color = "red", Transparency = 0 })
sign.Parent = workspace
new("Part", "Bolt", { Color = "red", Transparency = 0 }).Parent = sign
new("Part", "Crate2", { Color = "red", Transparency = 0 }).Parent = workspace
local function groups(mapped: any): string
	local out = {}
	for _, group in other.studioOnly({ "Workspace" }, digestOf, mapped).groups do
		for _, child in group.children do
			table.insert(out, `{group.parent.Name}/{child.Name}`)
		end
	end
	table.sort(out)
	return table.concat(out, ", ")
end
local byIds = groups(nil)
check(byIds == "Workspace/Crate2, Workspace/Sign", `by the build's ids, got {byIds}`)
local files = { { "Workspace", "Workspace", { { "Shop", "Part", {} }, { "Sign", "Part", {} } } } }
local byPaths = groups(files)
check(byPaths == "Sign/Bolt, Workspace/Crate2", `by the files' paths, got {byPaths}`)

-- A service's own edit carries the service's id and state, so Hangar can tell when the files hold
-- it: another tool sets a service's values from them too.
workspace:SetAttribute("Mood", "calm")
local edit = other.studioOnly({ "Workspace" }, digestOf, files).services[1]
check(edit.attribute == "Mood" and edit.id == "w", "the service's edit, with its id")
check(edit.hashes["@"] == hash("aMood=s4:calm"), "and its attributes hashed as the files' state is")
print("Another tool's Studio: ok")

-- A migrated enum on a model is not a reason to rewrite it. Another property on the
-- same instance can still differ, and a failed Keep Studio must send that property again.
local stroke = new("UIStroke", "Outline", { StrokeSizingMode = roblox.Enum.StrokeSizingMode.FixedSize, Thickness = 1 })
stroke.Parent = workspace
local outline = {
	id = "outline",
	name = "Outline",
	className = "UIStroke",
	keys = 0,
	state = { hash("pStrokeSizingMode=e-1"), hash("pThickness=n1000") },
	also = { StrokeSizingMode = hash("pStrokeSizingMode=e0") },
}
local function match(children)
	local root = { id = "w", name = "Workspace", className = "Workspace", ignoreUnknownInstances = true, children = children or { outline } }
	local _, found = other.hydrate({ root }, { { "StrokeSizingMode", "Thickness" } })
	return found
end
check(#match().differs == 0, "an old UIStroke token reads as the default")
-- Edit mode can reconnect after play with same-named children in a different order.
local thick = new("UIStroke", "Outline", { StrokeSizingMode = roblox.Enum.StrokeSizingMode.FixedSize, Thickness = 3 })
thick.Parent = workspace
local second = table.clone(outline)
second.id = "thick"
second.state = { outline.state[1], hash("pThickness=n3000") }
check(#match({ second, outline }).differs == 0, "migrated siblings match by the remaining properties on reconnect")
thick.Parent = nil
stroke.Thickness = 2
local apart = match()
check(#apart.differs == 1 and apart.details[1].property == "Thickness" and apart.details[1].studio == "n2000",
	"the real difference names the property and its reading")
local function keep()
	other.resolve({ keep = "studio", send = { "outline" } })
end
-- The command deadline can interrupt a yielding send. It must release the batch
-- so the next attempt can run, even though the cancelled worker never returns.
other.watch(function()
	coroutine.yield()
end)
local worker = coroutine.create(keep)
check(coroutine.resume(worker) and coroutine.status(worker) == "suspended", "waiting for the write")
coroutine.close(worker)
other.cancelBatch(worker)
check(other.takeRematch() ~= nil and not other.isWatching(), "a timed-out batch matches again")
match()
local batchesSent = 0
local function write(changes)
	check(#changes == 1 and changes[1].id == "outline" and changes[1].model == "model", "sent the changed properties")
	batchesSent += 1
	return { unwritten = if batchesSent == 1 then { 1 } else {} }
end
other.watch(write)
check(not pcall(keep) and other.takeRematch() ~= nil, "a refused write needs a fresh comparison")
match()
other.watch(write)
keep()
check(batchesSent == 2, "the retry includes the property model")
other.unwatch()

-- Studio cannot copy a service, so its own properties go as their values (bridge 25), as a patch's
-- `properties` carries them: Keep Studio sends the one the files have apart, which Hangar writes,
-- and a project override Hangar refuses stays in Studio without restarting the choice.
workspace.Gravity = 150
local service = {
	id = "w", name = "Workspace", className = "Workspace", ignoreUnknownInstances = true,
	keys = 1, state = { hash("pGravity=n196200") }, children = { outline },
}
local _, pending = other.hydrate({ service }, { { "StrokeSizingMode", "Thickness" }, { "Gravity" } })
check(#pending.differs == 2, "the service and a project property differ")
local values = nil
other.watch(function(changes)
	local refused = {}
	for index, change in changes do
		if change.id == "outline" then
			table.insert(refused, index)
		elseif change.id == "w" and change.kind == "properties" and change.model == nil then
			values = change.properties
		end
	end
	return { unwritten = refused, studioOnly = refused }
end)
other.resolve({ keep = "studio", send = { "w", "outline" } })
check(values ~= nil and values.Gravity == 150, "Keep Studio sends the service's Gravity as its value")
check(other.isWatching() and other.takeRematch() == nil, "permanent refusals do not restart the choice")

-- A live edit goes the same way; a value with no JSON form goes bare, for Hangar to say where it is set.
local sentService = {}
other.watch(function(changes)
	for _, change in changes do
		if change.id == "w" then
			table.insert(sentService, change)
		end
	end
	return { unwritten = {} }
end)
workspace.Gravity = 100
other.flushNow()
check(#sentService == 1 and sentService[1].properties.Gravity == 100, "an edit sends the service's new value")
workspace.Gravity = {}
other.flushNow()
check(#sentService == 2 and sentService[2].properties == nil, "a value JSON cannot hold goes bare")
workspace.Gravity = 150
other.unwatch()

-- A JSON module's Source and an addition in compiler output have no writable
-- counterpart. The addition will never get an id, but an unexplained missing id must retry.
local output = new("Folder", "Output")
output.Parent = workspace
new("ModuleScript", "Data", { Source = "return 2" }).Parent = output
new("ModuleScript", "Old", { Source = "return true" }).Parent = output
local folder = { id = "output", name = "Output", className = "Folder", children = {
	{ id = "data", name = "Data", className = "ModuleScript", hash = hash("return 1") },
} }
local differences = match({ folder })
check(differences.differs[1] == "data" and #differences.extra == 1, "the module and extra are both listed")
local function keepOutput()
	other.resolve({ keep = "studio", send = { "data" }, extra = { differences.extra[1].key } })
end
other.watch(function(changes)
	for index, change in changes do
		if change.kind == "source" then
			-- No ids and no refusal for the addition.
			return { unwritten = { index }, studioOnly = { index } }
		end
	end
end)
check(not pcall(keepOutput) and other.takeRematch() ~= nil, "an unexplained missing id still rematches")
differences = match({ folder })
other.watch(function(changes)
	local studioOnly = {}
	for index, change in changes do
		if (change.kind == "source" and change.id == "data") or (change.kind == "added" and change.parent == "output") then
			table.insert(studioOnly, index)
		end
	end
	check(#studioOnly == 2, "sent the generated module and the addition")
	return { unwritten = studioOnly, studioOnly = studioOnly }
end)
keepOutput()
check(other.isWatching() and other.takeRematch() == nil, "a generated module and a refused addition stay in Studio")
other.unwatch()

-- A target outside sync stays in Studio. One added by the same batch can now be written.
local vehicle = new("Model", "Vehicle")
vehicle.Parent = workspace
local wheel = new("Part", "Wheel")
local vehicleNode = { id = "vehicle", name = "Vehicle", className = "Model", refs = { PrimaryPart = "" } }
vehicle.PrimaryPart = wheel
local function keepVehicle()
	local found = match({ vehicleNode })
	check(found.differs[1] == "vehicle", "the reference differs from files")
	other.watch(function(changes)
		local reply = { adopted = {}, unwritten = {}, studioOnly = {} }
		for i, change in changes do
			if change.kind == "added" then
				table.insert(reply.adopted, { change = i, ids = { "wheel" } })
			elseif change.kind == "refs" and change.refs[1].unsynced then
				table.insert(reply.unwritten, i)
				table.insert(reply.studioOnly, i)
			elseif change.kind == "refs" then
				check(change.refs[1].target == "wheel", "the reference names the adopted target")
				vehicleNode.refs.PrimaryPart = "wheel"
			end
		end
		return reply
	end)
	other.resolve({ keep = "studio", send = { "vehicle" }, extra = if found.extra[1] then { found.extra[1].key } else {} })
end
keepVehicle()
check(other.isWatching() and other.takeRematch() == nil, "a target outside sync does not restart the choice")
other.unwatch()
wheel.Parent = vehicle
check(not pcall(keepVehicle) and other.takeRematch() ~= nil, "a newly adopted target makes the reference retryable")
vehicleNode.children = { { id = "wheel", name = "Wheel", className = "Part" } }
keepVehicle()
check(vehicleNode.refs.PrimaryPart == "wheel", "the next write saved the reference")
other.unwatch()
print("Initial comparison and Keep Studio: ok")
