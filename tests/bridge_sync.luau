-- SPDX-License-Identifier: MPL-2.0
-- Drives Sync.luau's edit bookkeeping outside Studio, with just enough of Roblox stubbed for it:
-- a batch where Hangar writes one edit and refuses another, file patches that write part of an
-- instance, all of it, or fail, two-way sync off and on again, and a batch Hangar never answers.
-- Closing a lane trusts this record (see `opened` in Sync.luau), and has Hangar check what it
-- lists against the files (the Rust close test). CI runs it: `lune run tests/bridge_sync`.

local fs = require("@lune/fs")
local luau = require("@lune/luau")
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
	Part = { Part = true, BasePart = true, PVInstance = true },
	Workspace = { Workspace = true, Model = true, PVInstance = true },
}

-- What ReflectionService says of a class: saved properties a plugin reads and writes.
local PROPERTIES = { Part = { "Name", "Color", "Transparency" }, Workspace = { "Name" } }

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
	shared = {},
	task = task,
	Enum = { FinishRecordingOperation = { Commit = "Commit", Cancel = "Cancel" } },
	warn = function(...)
		table.insert(warnings, table.concat({ ... }, " "))
	end,
}

-- ------------------------------------------------------------- the place

local a = new("Part", "Door", { Color = "red", Transparency = 0 })
local b = new("Part", "Lamp", { Color = "white", Transparency = 0 })
a.Parent, b.Parent = workspace, workspace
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
	local found = Sync.studioOnly({ "Workspace" })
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

Sync.collect(false, { "Workspace" })
task.wait()
Sync.setOwned({})

-- Hangar refuses every properties change and writes the rest, unless it is down: then it never
-- answers.
local batches, down = 0, false
local function sender(changes)
	batches += 1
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

-- Hangar never answers a batch: its edits count as not written, as far as this Studio can tell,
-- until closing has Hangar check them against the files. This Studio then matches the files again.
down = true
b.Transparency = 1
Sync.flushNow()
check(batches == 3, "the batch went")
check(unwritten() == "Workspace.Lamp3 (Transparency) unanswered", `an unanswered edit stays, got {unwritten()}`)
check(listed()[1].hashes.Transparency == hash("pTransparency=n1000"), "with Studio's value now")
check(Sync.takeRematch() ~= nil, "this Studio matches the files again")

Sync.unwatch()
check(#warnings == 0, `no warnings: {table.concat(warnings, "; ")}`)
print("Sync bookkeeping: ok")
