-- SPDX-License-Identifier: MPL-2.0
-- Drives Sync.luau's edit bookkeeping outside Studio, with just enough of Roblox stubbed for it:
-- a batch where Hangar writes one edit and refuses another, file patches that write part of an
-- instance, all of it, or fail, and two-way sync off. Closing a lane trusts this record (see
-- `opened` in Sync.luau), and no Rust test reaches it. CI runs it: `lune run tests/bridge_sync`.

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

-- The edit closing names as not accounted for, nil when every one is.
local function unwritten(): string?
	local found = Sync.studioOnly({ "Workspace" })
	check(found ~= nil and found.accounted, "the record sees every edit")
	return found.unwritten
end

Sync.collect(false, { "Workspace" })
task.wait()
Sync.setOwned({})

-- Hangar refuses every properties change and writes the rest.
local batches = 0
Sync.watch(function(changes)
	batches += 1
	local refused = {}
	for index, change in changes do
		if change.kind == "properties" then
			table.insert(refused, index)
		end
	end
	return { remap = {}, adopted = {}, skipped = {}, unwritten = refused }
end)

-- One batch, one edit written and one refused: the refused one stays for close.
a.Color = "blue"
b.Name = "Lamp2"
Sync.flushNow()
check(batches == 1, "one batch went")
check(unwritten() == "Workspace.Door (Color)", `the refused Color stays, got {unwritten()}`)

-- A patch writing another property of the Door leaves its Color unwritten.
Sync.apply({ revision = 1, updated = { { id = "1", model = "door", keys = { "Transparency" } } } })
task.wait()
check(unwritten() == "Workspace.Door (Color)", "a partial patch keeps the refused Color")

-- A patch that fails is undone whole, and so is what it would clear.
local applied = pcall(Sync.apply, { revision = 2, updated = { { id = "1", model = "door" }, { id = "gone" } } })
task.wait()
check(not applied, "the patch fails")
check(unwritten() == "Workspace.Door (Color)", "a failed patch keeps the refused Color")

-- The files writing all of the Door overwrite Studio's Color.
Sync.apply({ revision = 3, updated = { { id = "1", model = "door" } } })
task.wait()
check(unwritten() == nil, "the whole Door came from the files")

-- Two-way sync off: an edit is noted, never sent.
Sync.watch(nil)
b.Name = "Lamp3"
Sync.flushNow()
check(batches == 1, "nothing is sent with two-way sync off")
check(unwritten() == "Workspace.Lamp3 (Name)", "an edit with two-way sync off stays for close")

-- Closing's change stamp: a patch from the files and Hangar's own sync step leave it, an edit moves
-- it, two-way sync on or off (see Sync.edits).
local stamp = Sync.edits()
Sync.apply({ revision = 4, updated = { { id = "1", model = "door", keys = { "Transparency" } } } })
task.wait()
Sync.edited("Hangar sync")
check(Sync.edits() == stamp, "neither a patch nor Hangar's sync step is an edit")
b.Transparency = 0.25
Sync.flushNow()
check(Sync.edits() > stamp, "an edit moves the stamp")

Sync.unwatch()
check(#warnings == 0, `no warnings: {table.concat(warnings, "; ")}`)
print("Sync bookkeeping: ok")
