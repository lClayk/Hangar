--!strict
-- SPDX-License-Identifier: MPL-2.0
-- Applies Hangar Sync to an Edit-mode Studio (docs/sync.md). The bridge calls it; nothing here
-- talks to Hangar or runs on its own.
--
-- Hangar names every synced instance by an id. This module keeps the id -> Instance map:
-- - Sync.collect, once on activation: a place file Hangar built stamps each synced instance with
--   the HangarId attribute; record and remove them all, so they are never saved or published.
-- - Sync.hydrate: a Studio that did not open Hangar's build matches Hangar's tree by name and class.
-- - Sync.apply: a patch (removed, added, updated) in one undo step.
-- Patches and trees come from Hangar's poll answer and are validated as untrusted input.

local ChangeHistoryService = game:GetService("ChangeHistoryService")
local CollectionService = game:GetService("CollectionService")
local EncodingService = game:GetService("EncodingService")
local ReflectionService = game:GetService("ReflectionService")
local SerializationService = game:GetService("SerializationService")

local ID_ATTRIBUTE = "HangarId"

export type Counts = { matched: number, missing: number, extra: number }

local Sync = {}

-- The instances Hangar synced, by id.
local ids: { [string]: Instance } = {}

-- Record and remove the HangarId of `root` and everything in it.
local function take(root: Instance)
	local function one(instance: Instance)
		local id = instance:GetAttribute(ID_ATTRIBUTE)
		if id ~= nil then
			instance:SetAttribute(ID_ATTRIBUTE, nil)
			if type(id) == "string" then
				ids[id] = instance
			end
		end
	end
	one(root)
	for _, instance in root:GetDescendants() do
		one(instance)
	end
end

-- Record the HangarIds of a place file Hangar built. Called once, when the bridge activates.
function Sync.collect()
	for _, service in game:GetChildren() do
		pcall(take, service) -- a service a plugin cannot read is skipped, not fatal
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

-- Match Hangar's tree to this Studio, children by name and class in order, and make it the map.
-- `roots` are services as { id, name, className, children }. Counts subtrees, not instances:
-- missing are Hangar's nodes this Studio lacks, extra are Studio-only children of matched
-- instances. Changes nothing in the place.
function Sync.hydrate(roots: any): Counts
	if type(roots) ~= "table" then
		error("hydrate must be a list of services", 0)
	end
	local found: { [string]: Instance } = {}
	local counts = { matched = 0, missing = 0, extra = 0 }
	local function match(nodes: any, children: { Instance }, isRoot: boolean)
		if type(nodes) ~= "table" then
			error("children must be a list", 0)
		end
		local claimed: { [Instance]: boolean } = {}
		for _, node in ipairs(nodes) do
			if type(node) ~= "table" or type(node.id) ~= "string" then
				error("each node needs an id", 0)
			end
			local hit: Instance? = nil
			for _, child in children do
				if not claimed[child] and child.Name == node.name and child.ClassName == node.className then
					hit = child
					break
				end
			end
			if hit then
				claimed[hit] = true
				found[node.id] = hit
				counts.matched += 1
				local ok, inside = pcall(hit.GetChildren, hit)
				match(node.children or {}, if ok then inside else {}, false)
			else
				counts.missing += 1
			end
		end
		-- Services Hangar does not sync are not Studio-only instances.
		if not isRoot then
			for _, child in children do
				if not claimed[child] then
					counts.extra += 1
				end
			end
		end
	end
	match(roots, game:GetChildren(), true)
	ids = found
	return counts
end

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

type Properties = { writable: { string }, fixed: { string } }
local classes: { [string]: Properties } = {}

-- A class's properties: writable ones to copy (not Parent), and saved read-only ones (MeshContent,
-- Script.RunContext) that only a new instance can change. Computed read-only properties
-- (AssemblyMass, AbsoluteSize) are left out: they differ on an unparented copy.
local function propertiesOf(className: string): Properties
	local cached = classes[className]
	if cached then
		return cached
	end
	local properties: Properties = { writable = {}, fixed = {} }
	for _, property in ReflectionService:GetPropertiesOfClass(className) do
		local permits = property.Permits
		if permits and permits.Read ~= nil and property.Name ~= "Parent" then
			if permits.Write ~= nil then
				table.insert(properties.writable, property.Name)
			elseif property.Serialized then
				table.insert(properties.fixed, property.Name)
			end
		end
	end
	classes[className] = properties
	return properties
end

local function read(instance: Instance, name: string): (boolean, any)
	return pcall(function()
		return (instance :: any)[name]
	end)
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

-- Copy writable properties, attributes and tags from `copy` onto `live`, setting only what
-- differs. References to other instances are kept: the copy has none of them.
local function copyOnto(live: Instance, copy: Instance)
	for _, name in propertiesOf(live.ClassName).writable do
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
	local attributes = copy:GetAttributes()
	attributes[ID_ATTRIBUTE] = nil
	for name in live:GetAttributes() do
		if attributes[name] == nil then
			live:SetAttribute(name, nil)
		end
	end
	for name, value in attributes do
		if live:GetAttribute(name) ~= value then
			live:SetAttribute(name, value)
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
	end
	live.Parent = nil -- not Destroy: undo cannot bring a destroyed instance back
	ids[id] = copy
end

local function update(change: any)
	if type(change) ~= "table" then
		error("each update must be a table", 0)
	end
	local live = lookup(change.id)
	if change.model ~= nil then
		local copy = instancesIn(change.model)[1]
		if not copy then
			error(`The model for {change.id} is empty`, 0)
		end
		if needsReplace(live, copy) then
			replace(change.id, live, copy)
			live = copy
		else
			copyOnto(live, copy)
			copy:Destroy()
		end
	end
	if type(change.name) == "string" then
		live.Name = change.name
	end
	if type(change.source) == "string" then
		if not live:IsA("LuaSourceContainer") then
			error(`{change.id} is not a script`, 0)
		end
		(live :: any).Source = change.source
	end
end

local function applyPatch(patch: any): number
	for _, id in ipairs(patch.removed or {}) do
		local instance = if type(id) == "string" then ids[id] else nil
		if instance then -- already gone is fine
			ids[id] = nil
			instance.Parent = nil -- not Destroy, so undo brings it back
		end
	end
	for _, addition in ipairs(patch.added or {}) do
		if type(addition) ~= "table" then
			error("each addition must be a table", 0)
		end
		local parent = lookup(addition.parent)
		for _, root in instancesIn(addition.model) do
			take(root)
			root.Parent = parent
		end
	end
	for _, change in ipairs(patch.updated or {}) do
		update(change)
	end
	return patch.revision
end

-- Apply one patch, removed then added then updated, as one undo step ("Hangar sync"). Studio keeps
-- script Source out of undo, so undo leaves Source edits. A patch that fails is undone whole, the
-- map included, and its error raised. Returns its revision.
function Sync.apply(patch: any): number
	if type(patch) ~= "table" or type(patch.revision) ~= "number" then
		error("sync needs a revision", 0)
	end
	local before = table.clone(ids)
	local recording = ChangeHistoryService:TryBeginRecording("Hangar sync")
	local ok, outcome = pcall(applyPatch, patch)
	if recording then
		ChangeHistoryService:FinishRecording(
			recording,
			if ok then Enum.FinishRecordingOperation.Commit else Enum.FinishRecordingOperation.Cancel
		)
	end
	if not ok then
		ids = before
		error(outcome, 0)
	end
	return outcome
end

-- The instance named `id`, for tests and later writeback.
function Sync.get(id: string): Instance?
	return ids[id]
end

return Sync
