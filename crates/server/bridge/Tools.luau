--!strict
-- SPDX-License-Identifier: MPL-2.0
-- Hangar MCP's Studio tools, run by the bridge's `tool` action (bridge 8) in Edit mode or in a
-- playtest's server: look at the place (tree, search, inspect, source, selection) and change it
-- (set, create, delete, clone, move, insert, write, and since bridge 9 batch: several of those
-- in one undo step). Args come from Hangar's port and are validated here.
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
local CHANGES =
	{ set = true, create = true, delete = true, clone = true, move = true, insert = true, write = true, batch = true }
-- The changes a batch can hold.
local BATCHED = { set = true, create = true, delete = true, clone = true, move = true, insert = true }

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

-- The error for a path whose next name `name` is not a child of `at`: what is there instead (the
-- main services at the top).
local function missing(at: Instance, walked: { string }, name: string): string
	local names = {}
	if at == game then
		for _, service in SERVICES do
			if game:FindFirstChild(service) then
				table.insert(names, service)
			end
		end
	else
		for index, each in at:GetChildren() do
			if index > NAMED_CHILDREN then
				table.insert(names, "...")
				break
			end
			table.insert(names, each.Name)
		end
	end
	local where = if #walked == 0 then "The place" else table.concat(walked, "/")
	local has = if #names == 0 then "nothing" else table.concat(names, ", ")
	return `{where} has no child named {name}. It has: {has}`
end

-- The instance at `path`, "Workspace/Map/Door". "game" or "" is the DataModel. A path without a
-- slash may use dots as Studio writes them in errors and stacks ("Workspace.Map.Door"), and a
-- service may go by its class name ("RunService"). Fails naming what is there instead.
local function resolve(path: any): Instance
	if type(path) ~= "string" then
		error("path must be a string such as Workspace/Map/Door", 0)
	end
	local dotted = not string.find(path, "/", 1, true)
	local names = {}
	for name in string.gmatch(path, if dotted then "[^%.]+" else "[^/]+") do
		table.insert(names, name)
	end
	if names[1] == "game" then
		table.remove(names, 1)
	end
	local at: Instance = game
	local walked = {}
	local index = 1
	while index <= #names do
		-- A name may hold dots itself, so a dotted path tries the longest run of names first.
		local child, used = nil, 1
		for count = if dotted then #names - index + 1 else 1, 1, -1 do
			child = at:FindFirstChild(table.concat(names, ".", index, index + count - 1))
			if child then
				used = count
				break
			end
		end
		if not child and at == game then
			local ok, service = pcall(game.FindService, game, names[index])
			child = if ok then service else nil
		end
		if not child then
			error(missing(at, walked, names[index]), 0)
		end
		table.insert(walked, child.Name)
		at = child
		index += used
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
	elseif kind == "Font" then
		return `Font({value.Family}, {value.Weight.Name}, {value.Style.Name})`
	end
	return `{kind}({tostring(value)})`
end

-- The fields of a value written as an object, in the order its numbers go: {"X": 0.5, "Y": 0},
-- {"X": {"Scale": 0.5, "Offset": 0}, "Y": ...} for a UDim2, {"Position": [0, 4, 20]} for a CFrame.
local FIELDS = { "Position", "X", "Y", "Z", "Scale", "Offset", "R", "G", "B", "Min", "Max" }

-- The numbers in `value`, in order: a number, an array of numbers (nested too, as Rojo writes a
-- UDim2: [[0.5, 0], [0.5, 0]]), an object with FIELDS, or text ("Vector3(1, 2, 3)", "1, 2, 3").
local function numbers(value: any): { number }
	local found = {}
	local function add(each: any)
		if type(each) == "number" then
			table.insert(found, each)
		elseif type(each) == "table" and each[1] ~= nil then
			for _, item in ipairs(each) do
				add(item)
			end
		elseif type(each) == "table" then
			for _, field in FIELDS do
				local item = if each[field] ~= nil then each[field] else each[string.lower(field)]
				if item ~= nil then
					add(item)
				end
			end
		elseif type(each) == "string" then
			-- "Vector3(1, 2, 3)" as encode writes it: the numbers inside, not the 3 in its name.
			local inside = string.match(each, "^%a[%w]*%((.*)%)$") or each
			for text in string.gmatch(inside, "[-+]?%d*%.?%d+[eE]?[-+]?%d*") do
				local number = tonumber(text)
				if number then
					table.insert(found, number)
				end
			end
		end
	end
	add(value)
	return found
end

-- How each type is written, for errors.
local FORMS = {
	Vector3 = "[x, y, z], such as [4, 1, 2]",
	Vector2 = "[x, y], such as [0.5, 0.5]",
	CFrame = "a position [x, y, z], or 12 numbers (position, then the rotation matrix)",
	UDim2 = "[xScale, xOffset, yScale, yOffset], such as [0.5, 0, 0, 40]",
	UDim = "[scale, offset], such as [0, 8]",
	Color3 = '"#FF8800", or [r, g, b] from 0 to 1 or 0 to 255',
	Rect = "[minX, minY, maxX, maxY]",
	NumberRange = "[min, max], or one number",
	NumberSequence = "one number",
}

local function need(found: { number }, counts: { number }, kind: string): { number }
	for _, count in counts do
		if #found == count then
			return found
		end
	end
	error(`a {kind} is {FORMS[kind]}; got {#found} numbers`, 0)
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
		-- "Neon", "Enum.Material.Neon", any case, or the item's number.
		local name = if type(value) == "string" then string.lower(string.match(value, "([^%.]+)$") or value) else value
		local items = (current :: EnumItem).EnumType:GetEnumItems()
		local names = {}
		for _, item in items do
			if string.lower(item.Name) == name or item.Value == name then
				return item
			end
			table.insert(names, item.Name)
		end
		error(`{tostring(value)} is not a {tostring((current :: EnumItem).EnumType)}; it takes {table.concat(names, ", ")}`, 0)
	elseif kind == "Instance" or (refs and current == nil and type(value) == "string") then
		return resolve(value)
	elseif kind == "Color3" then
		if type(value) == "string" and string.match(value, "^#?%x%x%x%x%x%x$") then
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
		local n = need(numbers(value), { 3, 12 }, "CFrame")
		return if #n == 3 then CFrame.new(n[1], n[2], n[3]) else CFrame.new(table.unpack(n))
	elseif kind == "UDim2" then
		local n = need(numbers(value), { 4 }, "UDim2")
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
		return NumberSequence.new(need(numbers(value), { 1 }, "NumberSequence")[1])
	elseif kind == "ColorSequence" then
		return ColorSequence.new(decode(value, Color3.new()))
	elseif kind == "Font" and type(value) == "string" then
		-- "Font(rbxasset://fonts/families/GothamSSm.json, Bold, Normal)" as encode writes it, a
		-- family's asset id, or a name ("Gotham").
		local family, weight, style = string.match(value, "^Font%(%s*([^,]+),%s*(%a+),%s*(%a+)%s*%)$")
		if family then
			return Font.new(family, (Enum.FontWeight :: any)[weight], (Enum.FontStyle :: any)[style])
		end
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

-- `children` with siblings of the same name and class together, in order: a path names only the
-- first of them anyway.
local function grouped(children: { Instance }): { { first: Instance, count: number } }
	local groups, byKey = {}, {}
	for _, child in children do
		local key = child.Name .. "\0" .. child.ClassName
		local group = byKey[key]
		if group then
			group.count += 1
		else
			group = { first = child, count = 1 }
			byKey[key] = group
			table.insert(groups, group)
		end
	end
	return groups
end

-- The tree under `path` (the main services without one), `depth` levels down, at most `limit`
-- nodes. A node whose children are not shown counts them in `more`. Siblings of the same name and
-- class show once with their `count`, not opened.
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
		local groups = grouped(children)
		for index, group in groups do
			if budget <= 0 then
				local left = 0
				for rest = index, #groups do
					left += groups[rest].count
				end
				entry.more = left
				break
			end
			if group.count > 1 then
				budget -= 1
				local first = group.first
				table.insert(shownChildren, { name = first.Name, class = first.ClassName, count = group.count })
			else
				table.insert(shownChildren, node(group.first, level + 1))
			end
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

-- A class's shown properties as a new instance of it has them, encoded; nil for a class Studio
-- cannot create (a service, Terrain).
local defaults: { [string]: { [string]: any } | false } = {}
local function defaultsOf(className: string): { [string]: any }?
	local known = defaults[className]
	if type(known) == "table" then
		return known
	elseif known == false then
		return nil
	end
	local found: { [string]: any } | false = false
	local ok, fresh = pcall(Instance.new, className)
	if ok then
		local values = {}
		for _, name in propertyNames(className) do
			local readable, value = read(fresh, name)
			if readable then
				values[name] = encode(value)
			end
		end
		fresh:Destroy()
		found = values
	end
	defaults[className] = found
	return if type(found) == "table" then found else nil
end

-- Properties that repeat another one shown beside them: the legacy BrickColor and Font forms, and
-- the name, which the path holds.
local MIRRORS = {
	BrickColor = "Color",
	BackgroundColor = "BackgroundColor3",
	BorderColor = "BorderColor3",
	TextColor = "TextColor3",
	FontFace = "Font",
}

-- Whether `name` repeats what inspect shows anyway. FontFace shows instead of Font when Font
-- cannot name it.
local function mirrored(instance: Instance, name: string): boolean
	if name == "Name" then
		return true
	elseif name == "Font" then
		local ok, value = read(instance, name)
		return ok and value == Enum.Font.Unknown
	end
	local twin = MIRRORS[name]
	if not twin then
		return false
	end
	local ok, value = read(instance, twin)
	return ok and value ~= Enum.Font.Unknown
end

-- One instance: its class, properties, attributes, tags and how many children it has; for a
-- script, its line count. Properties are those named, else those the Properties window shows that
-- differ from a new instance's (`defaults` counts the rest), or all of them for a class Studio
-- cannot create, leaving out the mirrored ones.
function handlers.inspect(args)
	local instance = resolve(args.path)
	local names = propertyNames(instance.ClassName)
	local named = type(args.properties) == "table" and #args.properties > 0
	if named then
		names = args.properties
	end
	local fresh = if named then nil else defaultsOf(instance.ClassName)
	local properties, hidden = {}, 0
	for _, name in names do
		if type(name) == "string" and (named or not mirrored(instance, name)) then
			local ok, value = read(instance, name)
			local shown = if ok then encode(value) else `(cannot read: {value})`
			if fresh and ok and fresh[name] == shown then
				hidden += 1
			else
				properties[name] = shown
			end
		end
	end
	local attributes = {}
	for key, value in instance:GetAttributes() do
		attributes[key] = encode(value)
	end
	local result = brief(instance)
	result.properties = properties
	result.defaults = if hidden > 0 then hidden else nil
	result.attributes = if next(attributes) then attributes else nil
	local tags = CollectionService:GetTags(instance)
	result.tags = if #tags > 0 then tags else nil
	local children = instance:GetChildren()
	result.children = #children
	-- Their names, same-named siblings once with a count, so a look inside needs no tree.
	local childNames = {}
	for index, group in grouped(children) do
		if index > NAMED_CHILDREN then
			table.insert(childNames, "...")
			break
		end
		table.insert(childNames, if group.count > 1 then `{group.first.Name} x{group.count}` else group.first.Name)
	end
	result.childNames = if #childNames > 0 then childNames else nil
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

-- Set properties ({Name = value}), attributes ({name = value}; `unset` names those to remove, as
-- JSON null does not survive into a table) and tags (the whole list) on `instance`.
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
	if type(args.unset) == "table" then
		for _, name in args.unset do
			local ok, problem = pcall(instance.SetAttribute, instance, name, nil)
			if not ok then
				error(`Could not remove attribute {name}: {problem}`, 0)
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

local function pathsOf(args): { any }
	return if type(args.paths) == "table" then args.paths else { args.path }
end

-- Set the same properties, attributes and tags on `path`, or on each of `paths`.
function handlers.set(args)
	local instances = {}
	for _, path in pathsOf(args) do
		local instance = resolve(path)
		changeable(instance)
		table.insert(instances, instance)
	end
	local changed = {}
	for _, instance in instances do
		changed = apply(instance, args)
	end
	if #changed == 0 then
		error("set needs properties, attributes or tags", 0)
	end
	return function()
		if #instances > 1 then
			return { changed = changed, count = #instances }
		end
		local result = brief(instances[1])
		result.changed = changed
		return result
	end
end

-- Make the instance `spec` describes ({class, name, source, children}) with its children, not yet
-- parented, and add each with its spec to `made`, parents first.
local function build(spec: any, made: { { instance: Instance, spec: any } }): Instance
	if type(spec) ~= "table" or type(spec.class) ~= "string" then
		error("create needs class (and each child too)", 0)
	end
	local ok, created = pcall(Instance.new, spec.class)
	if not ok then
		error(`Cannot create a {spec.class}: {created}`, 0)
	end
	local instance = created :: Instance
	if type(spec.name) == "string" then
		instance.Name = spec.name
	end
	if type(spec.source) == "string" then
		if not instance:IsA("LuaSourceContainer") then
			error(`A {spec.class} has no source`, 0)
		end
		(instance :: any).Source = spec.source
	end
	table.insert(made, { instance = instance, spec = spec })
	if type(spec.children) == "table" then
		for _, child in spec.children do
			build(child, made).Parent = instance
		end
	end
	return instance
end

-- Create an instance under `parent`, with `children` (each a spec like this one) inside it.
-- Properties are set once the whole subtree is in place, so a ref can name an instance in it.
function handlers.create(args)
	local parent = resolve(args.parent)
	changeable(parent, true)
	local made = {}
	local instance = build(args, made)
	instance.Parent = parent
	for _, each in made do
		local ok, problem = pcall(apply, each.instance, each.spec)
		if not ok then
			error(if #made > 1 then `{pathOf(each.instance)}: {problem}` else problem, 0)
		end
	end
	return function()
		local result = brief(instance)
		result.count = if #made > 1 then #made else nil
		return result
	end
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

-- Move `path`, or each of `paths`, into `parent`.
function handlers.move(args)
	local parent = resolve(args.parent)
	changeable(parent, true)
	local moved = {}
	for _, path in pathsOf(args) do
		local instance = resolve(path)
		guardRoot(instance)
		changeable(instance)
		if parent == instance or parent:IsDescendantOf(instance) then
			error("An instance cannot move into itself", 0)
		end
		table.insert(moved, instance)
	end
	for _, instance in moved do
		instance.Parent = parent
	end
	return function()
		if #moved > 1 then
			local result = brief(parent)
			result.count = #moved
			return result
		end
		return brief(moved[1])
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

-- Several changes in one undo step: `ops`, each {action, ...} with the args its own tool takes,
-- applied in order (a later op can name what an earlier one made). All or nothing: when one fails,
-- the whole step is undone.
function handlers.batch(args)
	if type(args.ops) ~= "table" or #args.ops == 0 then
		error("batch needs ops", 0)
	end
	local finishers = {}
	for index, op: any in args.ops do
		local action = if type(op) == "table" then op.action else nil
		if type(action) ~= "string" or not BATCHED[action] then
			error(`Op {index}: action must be set, create, delete, clone, move or insert`, 0)
		end
		local ok, finish = pcall(handlers[action], op)
		if not ok then
			error(`Op {index} ({action}) failed, so nothing changed: {finish}`, 0)
		end
		table.insert(finishers, finish)
	end
	return function()
		local results = {}
		for _, finish in finishers do
			table.insert(results, finish())
		end
		return { results = results }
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
