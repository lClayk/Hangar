--!strict
-- SPDX-License-Identifier: MPL-2.0
-- Hangar MCP's Studio tools, run by the bridge's `tool` action (bridge 8) in Edit mode or in a
-- playtest's server: look at the place (tree, search, inspect, source, selection) and change it
-- (set, create, delete, clone, move, insert, write). Args come from Hangar's port and are
-- validated here.
--
-- Instances are named by their path of names from the DataModel, "Workspace/Map/Door". Results
-- carry `hangarId` for instances Hangar syncs; the host swaps it for the file they come from.
--
-- In Edit mode a change is one undo step ("Hangar MCP"), undone whole when it fails. With two-way
-- sync on, the edits it makes to synced instances go back to Hangar before the result does
-- (Sync.flushNow), so the host can answer which files they wrote. With two-way sync off, a change
-- to a synced instance is refused: it would only live in Studio, and the files would win later.

local ChangeHistoryService = game:GetService("ChangeHistoryService")
local CollectionService = game:GetService("CollectionService")
local ReflectionService = game:GetService("ReflectionService")
local RunService = game:GetService("RunService")
local ScriptEditorService = game:GetService("ScriptEditorService")
local Selection = game:GetService("Selection")

local Sync = require(script.Parent.Sync)

-- What a tree or search starts from without a path: the services a game keeps its things in.
local SERVICES = {
	"Workspace",
	"Players",
	"Lighting",
	"MaterialService",
	"ReplicatedFirst",
	"ReplicatedStorage",
	"ServerScriptService",
	"ServerStorage",
	"StarterGui",
	"StarterPack",
	"StarterPlayer",
	"SoundService",
	"Teams",
	"TextChatService",
	"LocalizationService",
}
local MAX_NODES, MAX_RESULTS, MAX_LINES = 1000, 200, 5
-- Children named in an error about a path that does not exist.
local NAMED_CHILDREN = 12

local Tools = {}
-- The tools by name; `Tools.run` picks one.
local handlers = {}
-- The tools that change the place.
local CHANGES = { set = true, create = true, delete = true, clone = true, move = true, insert = true, write = true }

-- ------------------------------------------------------------- paths

local function pathOf(instance: Instance): string
	local names = {}
	local at: Instance? = instance
	while at and at ~= game do
		table.insert(names, 1, at.Name)
		at = at.Parent
	end
	return if at == game then table.concat(names, "/") else "(not in the place) " .. table.concat(names, "/")
end

-- The instance at `path`. "game" or "" is the DataModel. Fails naming what is there instead.
local function resolve(path: any): Instance
	if type(path) ~= "string" then
		error("path must be a string such as Workspace/Map/Door", 0)
	end
	local at: Instance = game
	local walked = {}
	for name in string.gmatch(path, "[^/]+") do
		if #walked == 0 and name == "game" then
			continue
		end
		local child = at:FindFirstChild(name)
		if not child then
			local names = {}
			for index, each in at:GetChildren() do
				if index > NAMED_CHILDREN then
					table.insert(names, "...")
					break
				end
				table.insert(names, each.Name)
			end
			local where = if #walked == 0 then "The place" else table.concat(walked, "/")
			local has = if #names == 0 then "nothing" else table.concat(names, ", ")
			error(`{where} has no child named {name}. It has: {has}`, 0)
		end
		table.insert(walked, name)
		at = child
	end
	return at
end

local function brief(instance: Instance): { [string]: any }
	return { path = pathOf(instance), class = instance.ClassName, hangarId = Sync.idOf(instance) }
end

-- ------------------------------------------------------------- values

local function hex(color: Color3): string
	return string.format("#%02X%02X%02X", color.R * 255 + 0.5, color.G * 255 + 0.5, color.B * 255 + 0.5)
end

-- A property or attribute value as JSON carries it, readable and accepted back by `set`: numbers,
-- text and booleans as they are, an Instance as its path, an enum by its name, a Color3 as hex,
-- and anything else as Type(text), "Vector3(1, 2, 3)".
local function encode(value: any): any
	local kind = typeof(value)
	if kind == "nil" or kind == "boolean" or kind == "string" then
		return value
	elseif kind == "number" then
		return if value == value and math.abs(value) ~= math.huge then value else tostring(value)
	elseif kind == "Instance" then
		return pathOf(value)
	elseif kind == "EnumItem" then
		return value.Name
	elseif kind == "Color3" then
		return hex(value)
	elseif kind == "BrickColor" then
		return value.Name
	end
	return `{kind}({tostring(value)})`
end

local function numbers(value: any): { number }
	local found = {}
	if type(value) == "table" then
		for _, each in value do
			if type(each) ~= "number" then
				error("expected numbers", 0)
			end
			table.insert(found, each)
		end
	elseif type(value) == "number" then
		found = { value }
	elseif type(value) == "string" then
		-- "Vector3(1, 2, 3)" as encode writes it: the numbers inside, not the 3 in its name.
		value = string.match(value, "^%a[%w]*%((.*)%)$") or value
		for each in string.gmatch(value, "[-+]?%d*%.?%d+[eE]?[-+]?%d*") do
			local number = tonumber(each)
			if number then
				table.insert(found, number)
			end
		end
	end
	return found
end

local function need(found: { number }, counts: { number }, kind: string): { number }
	for _, count in counts do
		if #found == count then
			return found
		end
	end
	error(`a {kind} takes {table.concat(counts, " or ")} numbers, got {#found}`, 0)
end

-- A value of each type `decode` builds, for text naming its type ("Vector3(1, 2, 3)") where there
-- is no current value to go by.
local SAMPLES = {
	Vector3 = Vector3.zero,
	Vector2 = Vector2.zero,
	CFrame = CFrame.identity,
	UDim2 = UDim2.new(),
	UDim = UDim.new(),
	Color3 = Color3.new(),
	Rect = Rect.new(0, 0, 0, 0),
	NumberRange = NumberRange.new(0),
}

-- `value` (from JSON) as the type of `current`, the property's value now. Accepts what `encode`
-- writes, and plain JSON: [1, 2, 3] for a Vector3, "Neon" for an enum. With `refs`, text where
-- `current` is nil is an Instance's path (a Ref property such as PrimaryPart).
local function decode(value: any, current: any, refs: boolean?): any
	local kind = typeof(current)
	local named = if current == nil and type(value) == "string" then string.match(value, "^(%a[%w]*)%(") else nil
	if value == nil then
		return nil
	elseif named and SAMPLES[named] then
		return decode(value, SAMPLES[named])
	elseif kind == "EnumItem" then
		local name = if type(value) == "string" then string.match(value, "([^%.]+)$") else value
		for _, item in (current :: EnumItem).EnumType:GetEnumItems() do
			if item.Name == name or item.Value == name then
				return item
			end
		end
		error(`{tostring(value)} is not a {tostring((current :: EnumItem).EnumType)}`, 0)
	elseif kind == "Instance" or (refs and current == nil and type(value) == "string") then
		return resolve(value)
	elseif kind == "Color3" then
		if type(value) == "string" and string.match(value, "^#%x%x%x%x%x%x$") then
			return Color3.fromHex(value)
		end
		local rgb = need(numbers(value), { 3 }, "Color3")
		local bytes = rgb[1] > 1 or rgb[2] > 1 or rgb[3] > 1
		return if bytes then Color3.fromRGB(rgb[1], rgb[2], rgb[3]) else Color3.new(rgb[1], rgb[2], rgb[3])
	elseif kind == "BrickColor" then
		return if type(value) == "number" then BrickColor.new(value) else BrickColor.new(tostring(value) :: any)
	elseif kind == "Vector3" then
		local n = need(numbers(value), { 3 }, "Vector3")
		return Vector3.new(n[1], n[2], n[3])
	elseif kind == "Vector2" then
		local n = need(numbers(value), { 2 }, "Vector2")
		return Vector2.new(n[1], n[2])
	elseif kind == "CFrame" then
		local n = need(numbers(value), { 3, 12 }, "CFrame (a position, or 12 numbers)")
		return if #n == 3 then CFrame.new(n[1], n[2], n[3]) else CFrame.new(table.unpack(n))
	elseif kind == "UDim2" then
		local n = need(numbers(value), { 4 }, "UDim2 (xScale, xOffset, yScale, yOffset)")
		return UDim2.new(n[1], n[2], n[3], n[4])
	elseif kind == "UDim" then
		local n = need(numbers(value), { 2 }, "UDim")
		return UDim.new(n[1], n[2])
	elseif kind == "Rect" then
		local n = need(numbers(value), { 4 }, "Rect")
		return Rect.new(n[1], n[2], n[3], n[4])
	elseif kind == "NumberRange" then
		local n = need(numbers(value), { 1, 2 }, "NumberRange")
		return NumberRange.new(n[1], n[2] or n[1])
	elseif kind == "NumberSequence" then
		return NumberSequence.new(need(numbers(value), { 1 }, "NumberSequence (one value)")[1])
	elseif kind == "ColorSequence" then
		return ColorSequence.new(decode(value, Color3.new()))
	elseif kind == "Font" and type(value) == "string" then
		return if string.find(value, "://") then Font.new(value) else Font.fromName(value)
	elseif kind == "number" and type(value) == "string" then
		return tonumber(value) or error(`{value} is not a number`, 0)
	end
	return value
end

-- ------------------------------------------------------------- reading

-- The properties the Properties window shows for a class: readable and writable, not deprecated.
local shown: { [string]: { string } } = {}
local function propertyNames(className: string): { string }
	if shown[className] then
		return shown[className]
	end
	local names = {}
	for _, property in ReflectionService:GetPropertiesOfClass(className) do
		local permits, display = property.Permits, property.Display
		local deprecated = type(display) == "table" and display.DeprecationMessage ~= nil
		local hidden = display == nil
		if
			permits
			and permits.Read ~= nil
			and permits.Write ~= nil
			and not deprecated
			and not hidden
			and property.Name ~= "Parent"
			and property.Name ~= "Source"
		then
			table.insert(names, property.Name)
		end
	end
	table.sort(names)
	shown[className] = names
	return names
end

local function read(instance: Instance, name: string): (boolean, any)
	return pcall(function()
		return (instance :: any)[name]
	end)
end

-- Roots for a tree or search: `path`, or the game's main services.
local function roots(path: any): { Instance }
	if path ~= nil and path ~= "" and path ~= "game" then
		return { resolve(path) }
	end
	local found = {}
	for _, name in SERVICES do
		local service = game:FindFirstChild(name)
		if service then
			table.insert(found, service)
		end
	end
	return found
end

local function bounded(value: any, default: number, most: number): number
	return if type(value) == "number" then math.clamp(math.floor(value), 1, most) else default
end

-- The tree under `path` (the main services without one), `depth` levels down, at most `limit`
-- nodes. A node whose children are not shown counts them in `more`.
function handlers.tree(args)
	local depth = bounded(args.depth, 2, 10)
	local budget = bounded(args.limit, 200, MAX_NODES)
	local function node(instance: Instance, level: number): { [string]: any }
		budget -= 1
		local entry = brief(instance)
		entry.path = nil
		entry.name = instance.Name
		local children = instance:GetChildren()
		if level >= depth or budget <= 0 then
			entry.more = if #children > 0 then #children else nil
			return entry
		end
		local shownChildren = {}
		for index, child in children do
			if budget <= 0 then
				entry.more = #children - index + 1
				break
			end
			table.insert(shownChildren, node(child, level + 1))
		end
		entry.children = if #shownChildren > 0 then shownChildren else nil
		return entry
	end
	local found = {}
	for _, root in roots(args.path) do
		local entry = node(root, if args.path then 0 else 1)
		entry.name = pathOf(root)
		table.insert(found, entry)
	end
	return { roots = found }
end

-- Instances under `under` (the main services without it) whose name contains `name` (any case),
-- that are a `class` (IsA), and, for scripts, whose Source contains `source` (plain text); with
-- `source`, the matching lines. At most `limit`; `total` counts them all.
function handlers.search(args)
	local name = if type(args.name) == "string" then string.lower(args.name) else nil
	local class = if type(args.class) == "string" then args.class else nil
	local source = if type(args.source) == "string" and args.source ~= "" then args.source else nil
	if not name and not class and not source then
		error("search needs name, class or source", 0)
	end
	local limit = bounded(args.limit, 50, MAX_RESULTS)
	local found, total = {}, 0
	local function visit(instance: Instance)
		if name and not string.find(string.lower(instance.Name), name, 1, true) then
			return
		end
		if class and not instance:IsA(class) then
			return
		end
		local lines = nil
		if source then
			if not instance:IsA("LuaSourceContainer") then
				return
			end
			local ok, text = read(instance, "Source")
			if not ok or type(text) ~= "string" or not string.find(text, source, 1, true) then
				return
			end
			lines = {}
			local number, hits = 0, 0
			for line in string.gmatch(text .. "\n", "([^\n]*)\n") do
				number += 1
				if string.find(line, source, 1, true) then
					hits += 1
					if #lines < MAX_LINES then
						table.insert(lines, { line = number, text = string.sub(line, 1, 200) })
					end
				end
			end
			lines = { shown = lines, hits = hits }
		end
		total += 1
		if #found < limit then
			local entry = brief(instance)
			if lines then
				entry.lines, entry.hits = lines.shown, lines.hits
			end
			table.insert(found, entry)
		end
	end
	for _, root in roots(args.under) do
		visit(root)
		for _, each in root:GetDescendants() do
			visit(each)
		end
	end
	return { results = found, total = total }
end

-- One instance: its class, properties (those named, or what the Properties window shows),
-- attributes, tags and how many children it has; for a script, its line count.
function handlers.inspect(args)
	local instance = resolve(args.path)
	local names = propertyNames(instance.ClassName)
	if type(args.properties) == "table" and #args.properties > 0 then
		names = args.properties
	end
	local properties = {}
	for _, name in names do
		if type(name) == "string" then
			local ok, value = read(instance, name)
			properties[name] = if ok then encode(value) else `(cannot read: {value})`
		end
	end
	local attributes = {}
	for key, value in instance:GetAttributes() do
		attributes[key] = encode(value)
	end
	local result = brief(instance)
	result.properties = properties
	result.attributes = if next(attributes) then attributes else nil
	local tags = CollectionService:GetTags(instance)
	result.tags = if #tags > 0 then tags else nil
	result.children = #instance:GetChildren()
	if instance:IsA("LuaSourceContainer") then
		local ok, text = read(instance, "Source")
		result.lines = if ok and type(text) == "string" then select(2, string.gsub(text, "\n", "")) + 1 else nil
	end
	return result
end

-- A script's source: what its editor holds, else its Source.
local function sourceOf(instance: Instance): string
	if not instance:IsA("LuaSourceContainer") then
		error(`{pathOf(instance)} is a {instance.ClassName}, not a script`, 0)
	end
	local ok, text = pcall(ScriptEditorService.GetEditorSource, ScriptEditorService, instance)
	if ok and type(text) == "string" then
		return text
	end
	return (instance :: any).Source
end

function handlers.source(args)
	local instance = resolve(args.path)
	local result = brief(instance)
	result.source = sourceOf(instance)
	return result
end

-- What is selected in Studio; with `paths`, select those first.
function handlers.selection(args)
	if type(args.paths) == "table" then
		local picked = {}
		for _, path in args.paths do
			table.insert(picked, resolve(path))
		end
		Selection:Set(picked)
	end
	local selected = {}
	for index, instance in Selection:Get() do
		if index > MAX_RESULTS then
			break
		end
		table.insert(selected, brief(instance))
	end
	return { selected = selected }
end

-- ------------------------------------------------------------- changing

local edit = RunService:IsEdit()
-- Whether the host syncs this Studio's files (its answers carry a revision).
local hostSyncs = false

function Tools.setHostSyncs(on: boolean)
	hostSyncs = on
end

-- Refuse to change `instance` (or, with `children`, what is under it) when that would only live in
-- Studio: the host syncs it from files and two-way sync is off.
local function changeable(instance: Instance, children: boolean?)
	if not edit or not hostSyncs or Sync.isWatching() then
		return
	end
	local synced = if children then Sync.filesOwnChildren(instance) else Sync.idOf(instance) ~= nil
	if synced then
		error(
			`{pathOf(instance)} comes from the files, and this Studio does not send edits back to them (two-way \z
			sync is off, or another Studio syncs in Team Create), so this change would only live in Studio. Edit \z
			its files instead.`,
			0
		)
	end
end

local function guardRoot(instance: Instance)
	if instance == game or instance.Parent == game then
		error(`{pathOf(instance)} is a service; it cannot be removed or moved`, 0)
	end
end

-- Set properties ({Name = value}), attributes ({name = value}, null removes one) and tags (the
-- whole list) on `instance`.
local function apply(instance: Instance, args): { string }
	local changed = {}
	if type(args.properties) == "table" then
		for name, value in args.properties do
			if type(name) ~= "string" then
				continue
			end
			if name == "Parent" then
				error("Parent is changed with move", 0)
			end
			local readable, current = read(instance, name)
			if not readable then
				error(`{instance.ClassName} has no readable property {name}`, 0)
			end
			local ok, problem = pcall(function()
				(instance :: any)[name] = decode(value, current, true)
			end)
			if not ok then
				error(`Could not set {name}: {problem}`, 0)
			end
			table.insert(changed, name)
		end
	end
	if type(args.attributes) == "table" then
		for name, value in args.attributes do
			local current = instance:GetAttribute(name)
			local ok, problem = pcall(instance.SetAttribute, instance, name, decode(value, current))
			if not ok then
				error(`Could not set attribute {name}: {problem}`, 0)
			end
			table.insert(changed, `attribute {name}`)
		end
	end
	if type(args.tags) == "table" then
		local wanted = {}
		for _, tag in args.tags do
			if type(tag) == "string" then
				wanted[tag] = true
				CollectionService:AddTag(instance, tag)
			end
		end
		for _, tag in CollectionService:GetTags(instance) do
			if not wanted[tag] then
				CollectionService:RemoveTag(instance, tag)
			end
		end
		table.insert(changed, "tags")
	end
	return changed
end

function handlers.set(args)
	local instance = resolve(args.path)
	changeable(instance)
	local changed = apply(instance, args)
	if #changed == 0 then
		error("set needs properties, attributes or tags", 0)
	end
	return function()
		local result = brief(instance)
		result.changed = changed
		return result
	end
end

function handlers.create(args)
	local parent = resolve(args.parent)
	changeable(parent, true)
	if type(args.class) ~= "string" then
		error("create needs class", 0)
	end
	local ok, made = pcall(Instance.new, args.class)
	if not ok then
		error(`Cannot create a {args.class}: {made}`, 0)
	end
	local instance = made :: Instance
	if type(args.name) == "string" then
		instance.Name = args.name
	end
	apply(instance, args)
	if type(args.source) == "string" then
		if not instance:IsA("LuaSourceContainer") then
			error(`A {args.class} has no source`, 0)
		end
		(instance :: any).Source = args.source
	end
	instance.Parent = parent
	return function()
		return brief(instance)
	end
end

local function pathsOf(args): { any }
	return if type(args.paths) == "table" then args.paths else { args.path }
end

-- Removed instances are parented to nil, not destroyed, so undo brings them back.
function handlers.delete(args)
	local removed = {}
	for _, path in pathsOf(args) do
		local instance = resolve(path)
		guardRoot(instance)
		changeable(instance)
		table.insert(removed, pathOf(instance))
		instance.Parent = nil
	end
	return function()
		return { removed = removed }
	end
end

function handlers.clone(args)
	local instance = resolve(args.path)
	local parent = if args.parent then resolve(args.parent) else instance.Parent
	if not parent then
		error(`{pathOf(instance)} has no parent to clone into`, 0)
	end
	changeable(parent, true)
	local copy = instance:Clone()
	if not copy then
		error(`{pathOf(instance)} is not Archivable, so it cannot be cloned`, 0)
	end
	if type(args.name) == "string" then
		copy.Name = args.name
	end
	copy.Parent = parent
	return function()
		return brief(copy)
	end
end

function handlers.move(args)
	local instance = resolve(args.path)
	local parent = resolve(args.parent)
	guardRoot(instance)
	changeable(instance)
	changeable(parent, true)
	if parent == instance or parent:IsDescendantOf(instance) then
		error("An instance cannot move into itself", 0)
	end
	instance.Parent = parent
	return function()
		return brief(instance)
	end
end

-- Insert a Creator Store asset (one Studio may load: free, or the user's own) under `parent`.
function handlers.insert(args)
	local parent = resolve(args.parent or "Workspace")
	changeable(parent, true)
	local asset = tonumber(args.asset)
	if not asset or asset <= 0 or asset % 1 ~= 0 then
		error("insert needs asset, a Creator Store asset id", 0)
	end
	local ok, objects = pcall(function()
		return game:GetObjects(`rbxassetid://{asset}`)
	end)
	if not ok then
		error(`Could not load asset {asset}: {objects}`, 0)
	end
	for _, object in objects do
		object.Parent = parent
	end
	return function()
		local inserted = {}
		for _, object in objects do
			table.insert(inserted, brief(object))
		end
		return { inserted = inserted }
	end
end

-- Replace a script's whole source.
function handlers.write(args)
	local instance = resolve(args.path)
	sourceOf(instance) -- fails for what is not a script
	changeable(instance)
	if type(args.source) ~= "string" then
		error("write needs source", 0)
	end
	local text = args.source
	local ok = pcall(ScriptEditorService.UpdateSourceAsync, ScriptEditorService, instance :: LuaSourceContainer, function()
		return text
	end)
	if not ok then
		(instance :: any).Source = text
	end
	return function()
		return brief(instance)
	end
end

-- ------------------------------------------------------------- running

-- Run the tool `args.tool`. A change is one undo step in Edit mode, cancelled whole when it fails,
-- and its edits reach Hangar (two-way sync) before the result is returned.
function Tools.run(args)
	local tool = args.tool
	local handler = if type(tool) == "string" then handlers[tool] else nil
	if not handler then
		error(`Unknown Studio tool {tostring(tool)}`, 0)
	end
	local recording = if edit and CHANGES[tool] then ChangeHistoryService:TryBeginRecording("Hangar MCP") else nil
	local ok, result = pcall(handler, args)
	if recording then
		local operation = if ok then Enum.FinishRecordingOperation.Commit else Enum.FinishRecordingOperation.Cancel
		ChangeHistoryService:FinishRecording(recording, operation)
	end
	if not ok then
		error(result, 0)
	end
	if type(result) == "function" then
		Sync.flushNow()
		return result()
	end
	return result
end

return Tools
