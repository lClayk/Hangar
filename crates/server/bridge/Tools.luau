--!strict
-- SPDX-License-Identifier: MPL-2.0
-- Hangar MCP's Studio tools, run by the bridge's `tool` action (bridge 8) in Edit mode, in a
-- playtest's server, or since bridge 18 in a playtest's client (the server passes it on): look at
-- the place (tree, search, inspect, source, selection) and change it (set, create, delete, clone,
-- move, insert, write, and since bridge 9 batch: several of those in one undo step). Bridge 18
-- adds models (save, load, preview), script find and replace (gsub), playtests (players,
-- add_players, leave, test), input, device and network simulation, profiling (profile, memory,
-- scene), breakpoints and generate; bridge 21 MicroProfiler captures (microprofiler). Args come
-- from Hangar's port and are validated here.
--
-- Since bridge 12 each change in Edit mode is recorded: its result carries `change` (see
-- hangar_core::changes), what it did with values before and after, and the bridge keeps live
-- references to what it touched (the last MAX_HISTORY changes, for as long as this Studio runs) so
-- `revert` can take changes back. The host's Revert sends `revert`; agents never do.
--
-- Instances are named by their path of names from the DataModel, "Workspace/Map/Door", with "/"
-- and "\" in a name escaped by "\" ("HP\/MP"). Results carry `hangarId` for instances Hangar
-- syncs; the host swaps it for the file they come from.
--
-- In Edit mode a change is one undo step ("Hangar MCP"), undone whole when it fails. With two-way
-- sync on, the edits it makes to synced instances go back to Hangar before the result does
-- (Sync.flushNow), so the host can answer which files they wrote. With two-way sync off, a change
-- to a synced instance is refused: it would only live in Studio, and the files would win later.

local ChangeHistoryService = game:GetService("ChangeHistoryService")
local CollectionService = game:GetService("CollectionService")
local HttpService = game:GetService("HttpService")
local ReflectionService = game:GetService("ReflectionService")
local RunService = game:GetService("RunService")
local ScriptEditorService = game:GetService("ScriptEditorService")
local Selection = game:GetService("Selection")
local Players = game:GetService("Players")
local UserInputService = game:GetService("UserInputService")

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
-- The most scripts a search for source lists with `files` (bridge 24), each a path and a count.
local MAX_FILES = 1000
-- Seconds a search works before it yields a frame.
local SEARCH_SLICE = 0.008
-- Children named in an error about a path that does not exist.
local NAMED_CHILDREN = 12

local Tools = {}
-- What the bridge shares with the tools: how many viewport pixels one pixel of this client's last
-- render is (input takes positions in that render), the test args the next playtest starts with,
-- the value the running one ends with, what the last one returned in Edit mode, and how to post a
-- large result to Hangar's /upload (nil where the bridge cannot).
Tools.state = {
	viewScale = 1,
	testArgs = nil :: any,
	endValue = nil :: any,
	lastResult = nil :: any,
	upload = nil :: ((any) -> (boolean, string?))?,
}
-- The tools by name; `Tools.run` picks one.
local handlers = {}
-- The tools that change the place.
local CHANGES = {
	set = true,
	create = true,
	delete = true,
	clone = true,
	move = true,
	insert = true,
	write = true,
	batch = true,
	load = true,
	generate = true,
	revert = true,
}
-- The changes a batch can hold.
-- What a batch's ops may be. `write` (bridge 23) lets a replace across Studio's scripts change all
-- of them or none.
local BATCHED =
	{ set = true, create = true, delete = true, clone = true, move = true, insert = true, load = true, write = true }

-- ------------------------------------------------------------- paths

-- A name as a path writes it: "/" and "\" escaped by "\", so "HP/MP" is "HP\/MP".
local function escaped(name: string): string
	return (string.gsub(name, "[\\/]", "\\%0"))
end

-- The names in `path` split at each `separator` that "\" does not escape ("\/" is a "/" in a name,
-- "\\" a "\"), empty ones left out, and whether a separator was found.
local function split(path: string, separator: string): ({ string }, boolean)
	local names, name, found = {}, {}, false
	local index = 1
	while index <= #path do
		local char = string.sub(path, index, index)
		if char == "\\" and index < #path then
			index += 1
			table.insert(name, string.sub(path, index, index))
		elseif char == separator then
			found = true
			if #name > 0 then
				table.insert(names, table.concat(name))
			end
			name = {}
		else
			table.insert(name, char)
		end
		index += 1
	end
	if #name > 0 then
		table.insert(names, table.concat(name))
	end
	return names, found
end

local function pathOf(instance: Instance): string
	local names = {}
	local at: Instance? = instance
	while at and at ~= game do
		table.insert(names, 1, escaped(at.Name))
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
			table.insert(names, escaped(each.Name))
		end
	end
	local where = if #walked == 0 then "The place" else table.concat(walked, "/")
	local has = if #names == 0 then "nothing" else table.concat(names, ", ")
	return `{where} has no child named {escaped(name)}. It has: {has}`
end

-- Whether `resolve` refuses a name several siblings share: set while a tool changes the place, or
-- reads what an edit will change (`strict`), so a change never lands on an arbitrary one of them.
local strict = false

-- What a read outside `strict` took the first of several siblings sharing a name for, which the
-- tool's reply says (see `Tools.run`), so an agent knows which one it read.
local ambiguous: { string } = {}

-- The child of `at` that `name` names. "Name[n]" is the nth child named Name, in the order Studio
-- keeps them, unless a child is named so itself. Several sharing `name` refuse it while `strict`,
-- and are noted in `ambiguous` otherwise.
local function childNamed(at: Instance, name: string): Instance?
	local child = at:FindFirstChild(name)
	local base, nth = string.match(name, "^(.+)%[(%d+)%]$")
	if not child and base then
		local count = 0
		for _, each in at:GetChildren() do
			if each.Name == base then
				count += 1
				if count == tonumber(nth) then
					return each
				end
			end
		end
		return nil
	end
	if child then
		local count = 0
		for _, each in at:GetChildren() do
			if each.Name == name then
				count += 1
			end
		end
		if count > 1 then
			local where = if at == game then "The place" else pathOf(at)
			local shown = escaped(name)
			if strict then
				error(
					`{where} has {count} children named {shown}, so a change could land on the wrong one. Name one as `
						.. `{shown}[1] to {shown}[{count}], in the order they are in Studio, or rename them.`,
					0
				)
			end
			local said = `{where} has {count} children named {shown}; this read the first, {shown}[1]. `
				.. `{shown}[2] to {shown}[{count}] name the others, in the order they are in Studio.`
			if not table.find(ambiguous, said) then
				table.insert(ambiguous, said)
			end
		end
	end
	return child
end

-- The instance at `path`, "Workspace/Map/Door", a "/" or "\" in a name escaped by "\" as pathOf
-- writes it. "game" or "" is the DataModel. A path without a slash may use dots as Studio writes
-- them in errors and stacks ("Workspace.Map.Door"), and a service may go by its class name
-- ("RunService"). A name siblings share takes "[n]" (see childNamed). Fails naming what is there
-- instead.
local function resolve(path: any): Instance
	if type(path) ~= "string" then
		error("path must be a string such as Workspace/Map/Door", 0)
	end
	local names, slashed = split(path, "/")
	local dotted = not slashed
	if dotted then
		names = split(path, ".")
	end
	if names[1] == "game" then
		table.remove(names, 1)
	end
	local at: Instance = game
	local walked = {}
	local index = 1
	while index <= #names do
		-- A name may hold dots itself, so a dotted path tries the longest run of names first.
		local child, used, name = nil, 1, names[index]
		for count = if dotted then #names - index + 1 else 1, 1, -1 do
			name = table.concat(names, ".", index, index + count - 1)
			child = childNamed(at, name)
			if child then
				used = count
				break
			end
		end
		if not child and at == game then
			local ok, service = pcall(game.FindService, game, names[index])
			child = if ok then service else nil
			name = if child then child.Name else name
		end
		if not child then
			error(missing(at, walked, names[index]), 0)
		end
		table.insert(walked, escaped(name))
		at = child
		index += used
	end
	return at
end

local function brief(instance: Instance): { [string]: any }
	return { path = pathOf(instance), class = instance.ClassName, hangarId = Sync.idOf(instance) }
end

-- For the bridge: renders name what they frame as the tools do.
Tools.resolve = resolve
Tools.pathOf = pathOf

-- ------------------------------------------------------------- values

local function hex(color: Color3): string
	return string.format("#%02X%02X%02X", color.R * 255 + 0.5, color.G * 255 + 0.5, color.B * 255 + 0.5)
end

-- Faces and Axes as Rojo writes them: the names of those set, in this order.
local FACES = { "Right", "Top", "Back", "Left", "Bottom", "Front" }
local AXES = { "X", "Y", "Z" }

local function namesSet(value: any, names: { string }): { string }
	local out = {}
	for _, name in names do
		if value[name] then
			table.insert(out, name)
		end
	end
	return out
end

-- A property or attribute value as JSON carries it, readable and accepted back by `set`: numbers,
-- text and booleans as they are, an Instance as its path, an enum by its name, a Color3 as hex,
-- Faces and Axes as lists of names (["Top", "Front"]), and anything else as Type(text),
-- "Vector3(1, 2, 3)".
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
	elseif kind == "Faces" then
		return namesSet(value, FACES)
	elseif kind == "Axes" then
		return namesSet(value, AXES)
	end
	return `{kind}({tostring(value)})`
end

-- An encoded value as one line of text, for messages.
local function encodedText(value: any): string
	local shown = encode(value)
	return if type(shown) == "table" then `[{table.concat(shown, ", ")}]` else tostring(shown)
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
	NumberSequence = "one number, [start, end], or keypoints [[time, value], ...] from time 0 to 1",
	ColorSequence = 'a Color3, or keypoints [[time, color], ...] from time 0 to 1, such as [[0, "#FF0000"], [1, "#0000FF"]]',
	PhysicalProperties = "PhysicalProperties(density, friction, elasticity, frictionWeight, elasticityWeight)",
	Vector3int16 = "[x, y, z], whole numbers",
	Faces = 'a list of faces, such as ["Top", "Front"], from Right, Top, Back, Left, Bottom and Front',
	Axes = 'a list of axes, such as ["X", "Z"]',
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
	NumberSequence = NumberSequence.new(0),
	ColorSequence = ColorSequence.new(Color3.new()),
	PhysicalProperties = PhysicalProperties.new(0.7, 0.3, 0.5),
	Vector3int16 = Vector3int16.new(),
	Faces = Faces.new(),
	Axes = Axes.new(),
}

-- Keypoints written as a list of lists ([[0, 1], [1, 0]]), or nil for any other form.
local function keypointList(value: any): { any }?
	return if type(value) == "table" and type(value[1]) == "table" then value else nil
end

-- The enum items of Faces or Axes (`kind`, whose names are `names`, items of `enum`) that `value`
-- names: a list of names in any case, as encode writes them, or text ("Top, Front").
local function namedItems(value: any, kind: string, names: { string }, enum: any): { any }
	local given: { any } = {}
	if type(value) == "string" then
		for name in string.gmatch(string.match(value, "^%a+%((.*)%)$") or value, "%a+") do
			table.insert(given, name)
		end
	elseif type(value) == "table" then
		given = value
	else
		error(`{kind} are {FORMS[kind]}`, 0)
	end
	local items = {}
	for _, each in given do
		local found = nil
		for _, name in names do
			if type(each) == "string" and string.lower(each) == string.lower(name) then
				found = enum[name]
			end
		end
		if not found then
			error(`{kind} are {FORMS[kind]}; {tostring(each)} is not one`, 0)
		end
		table.insert(items, found)
	end
	return items
end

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
	elseif kind == "Instance" then
		return resolve(value)
	elseif refs and current == nil and type(value) == "string" then
		-- Nothing to go by but the text: an instance's path (a reference such as PrimaryPart).
		local ok, found = pcall(resolve, value)
		if not ok then
			error(`{found}. A value that is not an instance is written with its type, such as Vector3(1, 2, 3)`, 0)
		end
		return found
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
		-- [[time, value, envelope], ...], or numbers: one, start and end, or what encode writes, a
		-- time, value and envelope per keypoint.
		local list = keypointList(value)
		local n = if list then {} else numbers(value)
		if list then
			for _, each in list do
				local point = numbers(each)
				table.insert(n, point[1] or 0)
				table.insert(n, point[2] or 0)
				table.insert(n, point[3] or 0)
			end
		end
		if #n == 1 or #n == 2 then
			return NumberSequence.new(n[1], n[2] or n[1])
		elseif #n >= 6 and #n % 3 == 0 then
			local points = {}
			for index = 1, #n, 3 do
				table.insert(points, NumberSequenceKeypoint.new(n[index], n[index + 1], n[index + 2]))
			end
			return NumberSequence.new(points)
		end
		error(`a NumberSequence is {FORMS.NumberSequence}; got {#n} numbers`, 0)
	elseif kind == "ColorSequence" then
		-- [[time, color], ...], a color, or what encode writes: time, r, g, b, envelope per keypoint.
		local list = keypointList(value)
		if list then
			local points = {}
			for _, each in list do
				if type(each[1]) ~= "number" or each[2] == nil then
					error(`a ColorSequence is {FORMS.ColorSequence}`, 0)
				end
				table.insert(points, ColorSequenceKeypoint.new(each[1], decode(each[2], Color3.new())))
			end
			return ColorSequence.new(points)
		end
		local n = if type(value) == "string" and string.find(value, "^#") then {} else numbers(value)
		if #n >= 10 and #n % 5 == 0 then
			local points = {}
			for index = 1, #n, 5 do
				local color = Color3.new(n[index + 1], n[index + 2], n[index + 3])
				table.insert(points, ColorSequenceKeypoint.new(n[index], color))
			end
			return ColorSequence.new(points)
		end
		return ColorSequence.new(decode(value, Color3.new()))
	elseif kind == "PhysicalProperties" then
		local n = numbers(value)
		if #n == 3 then
			return PhysicalProperties.new(n[1], n[2], n[3])
		elseif #n >= 5 then
			return PhysicalProperties.new(n[1], n[2], n[3], n[4], n[5])
		end
		error(`PhysicalProperties are {FORMS.PhysicalProperties}; got {#n} numbers`, 0)
	elseif kind == "Vector3int16" then
		local n = need(numbers(value), { 3 }, "Vector3int16")
		return Vector3int16.new(n[1], n[2], n[3])
	elseif kind == "Faces" then
		return Faces.new(table.unpack(namedItems(value, "Faces", FACES, Enum.NormalId)))
	elseif kind == "Axes" then
		return Axes.new(table.unpack(namedItems(value, "Axes", AXES, Enum.Axis)))
	elseif kind == "Content" and type(value) == "string" then
		return Content.fromUri(string.match(value, "^Content%((.*)%)$") or value)
	elseif kind == "Font" and type(value) == "string" then
		-- "Font(rbxasset://fonts/families/GothamSSm.json, Bold, Normal)" as encode writes it, a
		-- family's asset id, or a name ("Gotham").
		local family, weight, style = string.match(value, "^Font%(%s*([^,]+),%s*(%a+),%s*(%a+)%s*%)$")
		if family then
			return Font.new(family, (Enum.FontWeight :: any)[weight], (Enum.FontStyle :: any)[style])
		end
		return if string.find(value, "://") then Font.new(value) else Font.fromName(value)
	elseif kind == "Font" and type(value) == "table" then
		-- {"Family": "rbxasset://fonts/families/GothamSSm.json", "Weight": "Bold", "Style": "Italic"} as
		-- JSON and Rojo write it, in either case; Family may be a name ("Gotham") too.
		local function field(name: string): any
			return value[name] or value[string.lower(name)]
		end
		local family, weight, style = field("Family"), field("Weight"), field("Style")
		if type(family) ~= "string" then
			error('a Font is "Gotham", a family\'s asset id, or {"Family": ..., "Weight": "Bold", "Style": "Normal"}', 0)
		end
		weight = (Enum.FontWeight :: any)[weight or "Regular"]
		style = (Enum.FontStyle :: any)[style or "Normal"]
		return if string.find(family, "://") then Font.new(family, weight, style) else Font.fromName(family, weight, style)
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
-- first of them anyway. Each group also says how many siblings share its name (`named`, any class)
-- and where its first one is among them (`nth`), as "Name[n]" counts them.
local function grouped(children: { Instance }): { { first: Instance, count: number, named: number, nth: number } }
	local groups, byKey, named = {}, {}, {}
	for _, child in children do
		named[child.Name] = (named[child.Name] or 0) + 1
		local key = child.Name .. "\0" .. child.ClassName
		local group = byKey[key]
		if group then
			group.count += 1
		else
			group = { first = child, count = 1, named = 0, nth = named[child.Name] }
			byKey[key] = group
			table.insert(groups, group)
		end
	end
	for _, group in groups do
		group.named = named[group.first.Name]
	end
	return groups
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

-- Whether `instance` is switched off where it matters to a player: a script not Enabled, a GUI
-- element not Visible, a ScreenGui (or other layer) not Enabled.
local function switchedOff(instance: Instance): boolean
	if instance:IsA("BaseScript") or instance:IsA("LayerCollector") then
		return not (instance :: any).Enabled
	elseif instance:IsA("GuiObject") then
		return not instance.Visible
	end
	return false
end

-- The tree under `path` (the main services without one), `depth` levels down, at most `limit`
-- nodes. A node whose children are not shown counts them in `more`. Siblings of the same name and
-- class show once with their `count`, not opened. Where siblings of other classes share a name, each
-- says where it is among them (`nth`), and a group how many share it (`named`).
function handlers.tree(args)
	local depth = bounded(args.depth, 2, 10)
	local budget = bounded(args.limit, 200, MAX_NODES)
	local function node(instance: Instance, level: number): { [string]: any }
		budget -= 1
		local entry = brief(instance)
		entry.path = nil
		entry.name = escaped(instance.Name)
		entry.off = if switchedOff(instance) then true else nil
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
				local shownGroup = { name = escaped(first.Name), class = first.ClassName, count = group.count, named = group.named }
				table.insert(shownChildren, shownGroup)
			else
				local child = node(group.first, level + 1)
				child.nth = if group.named > 1 then group.nth else nil
				table.insert(shownChildren, child)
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

-- `text` as a Lua pattern that matches it literally, letters in any case with `anyCase`.
local function literal(text: string, anyCase: boolean?): string
	local escaped = string.gsub(text, "[%^%$%(%)%%%.%[%]%*%+%-%?]", "%%%0")
	if not anyCase then
		return escaped
	end
	return (string.gsub(escaped, "%a", function(letter)
		return `[{string.lower(letter)}{string.upper(letter)}]`
	end))
end

-- The Lua pattern a search or replace looks for: `find` as plain text (match "exact"), in any case
-- ("any_case"), or as a Lua pattern ("pattern", checked here so a bad one fails clearly).
local function patternOf(find: any, match: any): string
	if type(find) ~= "string" or find == "" then
		error("Give the text to find", 0)
	end
	if match == nil or match == "exact" then
		return literal(find)
	elseif match == "any_case" then
		return literal(find, true)
	elseif match == "pattern" then
		local ok, problem = pcall(string.find, "", find)
		if not ok then
			error(`Not a valid Lua pattern: {problem}`, 0)
		end
		return find
	end
	error("match is exact, any_case or pattern", 0)
end

-- Whether ReflectionService knows a class named `name`. IsA with a name it does not know is just
-- false, so a misspelled class would find nothing. Where it answers nothing for Part either, every
-- name counts as known.
local function knownClass(name: string): boolean
	local function has(class: string): boolean
		local ok, properties = pcall(ReflectionService.GetPropertiesOfClass, ReflectionService, class)
		return ok and type(properties) == "table" and next(properties) ~= nil
	end
	return has(name) or not has("Part")
end

-- Whether a property's value is `wanted` (bridge 24): text holds it (any case), anything else
-- reads as `wanted` does in the form inspect shows (any case, so "plastic" finds Plastic).
local function valueIs(value: any, wanted: any): boolean
	if wanted == nil then
		return true
	elseif type(value) == "string" and type(wanted) == "string" then
		return string.find(string.lower(value), string.lower(wanted), 1, true) ~= nil
	elseif type(value) == "number" and type(wanted) == "number" then
		return math.abs(value - wanted) < 1e-6
	end
	local wantedText = if type(wanted) == "string" then wanted else encodedText(wanted)
	return string.lower(encodedText(value)) == string.lower(wantedText)
end

-- Instances under `under` (the main services without it) whose name contains `name` (any case),
-- that are a `class` (IsA), have the CollectionService `tag`, have the `attribute`, have the
-- `property` (with `value`, see valueIs; bridge 24) and, for scripts, whose Source has a line
-- matching `source` (see patternOf: plain text unless `match` says otherwise); with `source`, the
-- matching lines, or with `files` only how many (up to MAX_FILES scripts). At most `limit`;
-- `total` counts them all.
function handlers.search(args)
	local name = if type(args.name) == "string" then string.lower(args.name) else nil
	local class = if type(args.class) == "string" then args.class else nil
	local tag = if type(args.tag) == "string" and args.tag ~= "" then args.tag else nil
	local attribute = if type(args.attribute) == "string" and args.attribute ~= "" then args.attribute else nil
	local property = if type(args.property) == "string" and args.property ~= "" then args.property else nil
	local source = if type(args.source) == "string" and args.source ~= "" then patternOf(args.source, args.match) else nil
	if not name and not class and not tag and not attribute and not property and not source then
		error("search needs name, class, tag, attribute, property or source", 0)
	end
	if args.value ~= nil and not property then
		error("value goes with property: the property whose value to match", 0)
	end
	local files = source ~= nil and args.files == true
	local limit = if files then bounded(args.limit, MAX_FILES, MAX_FILES) else bounded(args.limit, 50, MAX_RESULTS)
	local around = if type(args.around) == "number" then math.clamp(math.floor(args.around), 0, 10) else 0
	local found, total = {}, 0
	local function visit(instance: Instance)
		if name and not string.find(string.lower(instance.Name), name, 1, true) then
			return
		end
		if class and not instance:IsA(class) then
			return
		end
		if (tag and not instance:HasTag(tag)) or (attribute and instance:GetAttribute(attribute) == nil) then
			return
		end
		local shown = nil
		if property then
			local ok, value = read(instance, property)
			if not ok or not valueIs(value, args.value) then
				return
			end
			shown = string.sub(encodedText(value), 1, 200)
		end
		local lines = nil
		if source then
			if not instance:IsA("LuaSourceContainer") then
				return
			end
			-- What its editor holds, as script read gives it.
			local ok, text = pcall(sourceOf, instance)
			-- A quick look at the whole text first; a pattern's anchors only mean something per line.
			if not ok or type(text) ~= "string" or (args.match ~= "pattern" and not string.find(text, source)) then
				return
			end
			local all, matched, hits = {}, {}, 0
			for line in string.gmatch(text .. "\n", "([^\n]*)\n") do
				table.insert(all, line)
				if string.find(line, source) then
					hits += 1
					if #matched < MAX_LINES and not files then
						table.insert(matched, #all)
					end
				end
			end
			if hits == 0 then
				return
			end
			-- Each matching line with `around` lines either side (bridge 23), each line once; one
			-- shown only for being near a match is marked context.
			lines = {}
			local shownTo = 0
			for _, number in matched do
				for each = math.max(number - around, shownTo + 1), math.min(number + around, #all) do
					local near = each ~= number and not string.find(all[each], source)
					table.insert(lines, { line = each, text = string.sub(all[each], 1, 200), context = near or nil })
					shownTo = each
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
			entry.value = shown
			table.insert(found, entry)
		end
	end
	-- A big place takes a while: yield after each slice of work, so Studio keeps drawing and a search
	-- past its time can be stopped (the bridge stops only a worker that yields).
	local slice = os.clock()
	for _, root in roots(args.under) do
		visit(root)
		for _, each in root:GetDescendants() do
			visit(each)
			if os.clock() - slice > SEARCH_SLICE then
				task.wait()
				slice = os.clock()
			end
		end
	end
	-- Nothing found may be a misspelled class.
	if total == 0 and class and not knownClass(class) then
		error(`No class is named {class}; class takes a class name, such as BasePart or Script`, 0)
	end
	return { results = found, total = total }
end

-- A class's shown properties as a new instance of it has them, as encodedText writes them; nil
-- for a class Studio cannot create (a service, Terrain).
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
				values[name] = encodedText(value)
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

-- The place's identity and the settings agents ask about most, for inspect of the DataModel.
local function placeInfo(): { [string]: any }
	local info: { [string]: any } = {
		PlaceId = game.PlaceId,
		GameId = game.GameId,
		PlaceVersion = game.PlaceVersion,
		CreatorId = game.CreatorId,
		CreatorType = game.CreatorType.Name,
		Mode = if RunService:IsEdit() then "Edit" elseif RunService:IsServer() then "Server" else "Client",
	}
	local settings = {
		Workspace = { "StreamingEnabled", "Gravity", "FallenPartsDestroyHeight", "SignalBehavior" },
		Players = { "MaxPlayers", "CharacterAutoLoads", "RespawnTime" },
		Lighting = { "Technology", "ClockTime" },
		StarterPlayer = { "CharacterWalkSpeed", "CharacterJumpPower", "CameraMaxZoomDistance" },
	}
	for service, names in settings do
		local found = game:FindService(service)
		for _, name in names do
			local ok, value = if found then read(found, name) else false, nil
			if ok then
				info[`{service}.{name}`] = encode(value)
			end
		end
	end
	return info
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
			if fresh and ok and fresh[name] == encodedText(value) then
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
		local name = escaped(group.first.Name)
		table.insert(childNames, if group.count > 1 then `{name} x{group.count}` else name)
	end
	result.childNames = if #childNames > 0 then childNames else nil
	if instance:IsA("LuaSourceContainer") then
		local ok, text = read(instance, "Source")
		result.lines = if ok and type(text) == "string" then select(2, string.gsub(text, "\n", "")) + 1 else nil
	end
	if instance == game then
		result.place = placeInfo()
	end
	return result
end

function handlers.source(args)
	-- Several at once (bridge 24), as a find and replace reads every script it changes.
	if type(args.paths) == "table" then
		local scripts = {}
		for _, path in args.paths do
			local instance = resolve(path)
			local entry = brief(instance)
			entry.source = sourceOf(instance)
			table.insert(scripts, entry)
		end
		return { scripts = scripts }
	end
	local instance = resolve(args.path)
	local result = brief(instance)
	result.source = sourceOf(instance)
	return result
end

-- What is selected in Studio; with `paths`, select those first, or with `mode` (bridge 23) "add"
-- or "remove", add them to or take them from what is selected.
function handlers.selection(args)
	if type(args.paths) == "table" then
		local picked = {}
		for _, path in args.paths do
			table.insert(picked, resolve(path))
		end
		if args.mode == "add" then
			Selection:Add(picked)
		elseif args.mode == "remove" then
			Selection:Remove(picked)
		else
			Selection:Set(picked)
		end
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

-- ------------------------------------------------------------- recording

-- Changes `revert` can still take back, oldest first, each { id, ops } with the ops holding live
-- references. Removed instances stay alive here (parented to nil) until their change drops off.
local MAX_HISTORY = 100
-- Ops a change's record sends at most; the rest are counted in `more` (revert still has them all).
local MAX_SENT = 100
local history: { { id: string, ops: { any } } } = {}
-- This Studio session's part of every change id, so a change made before a restart is refused.
local SESSION = string.sub(HttpService:GenerateGUID(false), 1, 8)
local changeCount = 0
-- The ops of the change running now, nil when none is recorded (a playtest, a read, a revert).
local recording: { any }? = nil
-- The undo step of the change running now, nil when it has none (a playtest, a read).
local openStep: string? = nil

local function note(op: { [string]: any })
	if recording then
		table.insert(recording, op)
	end
end

-- Text values cut for the record, which only shows them.
local function short(value: any): any
	if type(value) == "string" and #value > 120 then
		return string.sub(value, 1, 117) .. "..."
	end
	return value
end

-- One op as the record carries it (hangar_core::ChangeOp).
local function described(op: any): { [string]: any }
	local kind = op.kind
	if kind == "created" then
		return { op = "created", path = pathOf(op.instance), class = op.instance.ClassName, count = op.count }
	elseif kind == "removed" then
		return { op = "removed", path = pathOf(op.parent) .. "/" .. escaped(op.instance.Name), class = op.instance.ClassName }
	elseif kind == "moved" then
		return { op = "moved", path = pathOf(op.instance), class = op.instance.ClassName, from = pathOf(op.from) }
	elseif kind == "source" then
		return { op = "source", path = pathOf(op.instance) }
	end
	local name = if kind == "attribute" then `attribute {op.name}` elseif kind == "tags" then "tags" else op.name
	local before, after = op.before, op.after
	if kind == "tags" then
		before, after = table.concat(before, ", "), table.concat(after, ", ")
	end
	local path = pathOf(op.instance)
	return { op = "set", path = path, name = name, before = short(encode(before)), after = short(encode(after)) }
end

-- Keep the ops recorded for a change and answer its record.
local function remember(ops: { any }): { [string]: any }
	changeCount += 1
	local id = `{SESSION}:{changeCount}`
	table.insert(history, { id = id, ops = ops })
	if #history > MAX_HISTORY then
		table.remove(history, 1)
	end
	local sent = {}
	for index = 1, math.min(#ops, MAX_SENT) do
		table.insert(sent, described(ops[index]))
	end
	return { id = id, ops = sent, more = if #ops > MAX_SENT then #ops - MAX_SENT else nil }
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
			sync is off, or another Studio holds the sync in Team Create), so this change would only live in \z
			Studio. Edit its file instead; a binary model file (.rbxm) changes only through two-way sync, which \z
			the user turns on in Hangar.`,
			0
		)
	end
end

local function guardRoot(instance: Instance)
	if instance == game or instance.Parent == game then
		error(`{pathOf(instance)} is a service; it cannot be removed or moved`, 0)
	end
end

-- An attribute's value from JSON: a new one given as [x, y, z] or [x, y] is a Vector3 or Vector2,
-- since an attribute cannot hold a table.
local function attributeValue(value: any, current: any): any
	if current == nil and type(value) == "table" and (#value == 2 or #value == 3) then
		local n = numbers(value)
		if #n == #value then
			return if #n == 3 then Vector3.new(n[1], n[2], n[3]) else Vector2.new(n[1], n[2])
		end
	end
	return decode(value, current)
end

-- Set properties ({Name = value}; `clear` names those to set to nil, such as a PrimaryPart),
-- attributes ({name = value}; `unset` names those to remove) and tags (the whole list) on
-- `instance`. JSON null does not survive into a table, so nulls travel as `clear` and `unset`.
local function apply(instance: Instance, args): { string }
	local changed = {}
	if type(args.clear) == "table" then
		for _, name in args.clear do
			local readable, current = read(instance, name)
			if type(name) ~= "string" or not readable then
				error(`{instance.ClassName} has no readable property {tostring(name)}`, 0)
			end
			local ok, problem = pcall(function()
				(instance :: any)[name] = nil
			end)
			if not ok then
				error(`Could not clear {name}: {problem}`, 0)
			end
			note({ kind = "set", instance = instance, name = name, before = current, after = nil })
			table.insert(changed, name)
		end
	end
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
			local _, after = read(instance, name)
			note({ kind = "set", instance = instance, name = name, before = current, after = after })
			table.insert(changed, name)
		end
	end
	if type(args.attributes) == "table" then
		for name, value in args.attributes do
			local current = instance:GetAttribute(name)
			local ok, problem = pcall(function()
				instance:SetAttribute(name, attributeValue(value, current))
			end)
			if not ok then
				error(`Could not set attribute {name}: {problem}`, 0)
			end
			local after = instance:GetAttribute(name)
			note({ kind = "attribute", instance = instance, name = name, before = current, after = after })
			table.insert(changed, `attribute {name}`)
		end
	end
	if type(args.unset) == "table" then
		for _, name in args.unset do
			note({ kind = "attribute", instance = instance, name = name, before = instance:GetAttribute(name) })
			local ok, problem = pcall(instance.SetAttribute, instance, name, nil)
			if not ok then
				error(`Could not remove attribute {name}: {problem}`, 0)
			end
			table.insert(changed, `attribute {name}`)
		end
	end
	if type(args.tags) == "table" then
		local before = CollectionService:GetTags(instance)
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
		note({ kind = "tags", instance = instance, before = before, after = CollectionService:GetTags(instance) })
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
	note({ kind = "created", instance = instance, count = #made })
	-- A new instance's own properties are part of making it, not changes to record.
	local outer = recording
	recording = nil
	for _, each in made do
		local ok, problem = pcall(apply, each.instance, each.spec)
		if not ok then
			recording = outer
			error(if #made > 1 then `{pathOf(each.instance)}: {problem}` else problem, 0)
		end
	end
	recording = outer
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
		note({ kind = "removed", instance = instance, parent = instance.Parent })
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
	note({ kind = "created", instance = copy, count = #copy:GetDescendants() + 1 })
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
		note({ kind = "moved", instance = instance, from = instance.Parent, to = parent })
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

-- A Creator Store asset's instances (one Studio may load: free, or the user's own), loaded but in
-- no place, so nothing in it runs or syncs yet.
local function loadAsset(asset: any): { Instance }
	local id = tonumber(asset)
	if not id or id <= 0 or id % 1 ~= 0 then
		error("Give asset, a Creator Store asset id", 0)
	end
	local ok, objects = pcall(function()
		return game:GetObjects(`rbxassetid://{id}`)
	end)
	if not ok then
		error(
			`Could not load asset {id}: {objects}. Models, meshes and packages insert; audio, images, video and \z
			fonts are used by their id instead, such as a Sound's SoundId.`,
			0
		)
	end
	return objects
end

-- `instance`'s path inside a loaded asset, from its top instance.
local function pathInAsset(instance: Instance): string
	local names = {}
	local at: Instance? = instance
	while at do
		table.insert(names, 1, escaped(at.Name))
		at = at.Parent
	end
	return table.concat(names, "/")
end

-- Every script in `objects` (the objects themselves too), with its path in the asset and lines.
local function scriptsIn(objects: { Instance }): { any }
	local found = {}
	for _, object in objects do
		local all = object:GetDescendants()
		table.insert(all, 1, object)
		for _, each in all do
			if each:IsA("LuaSourceContainer") then
				local ok, text = read(each, "Source")
				local lines = if ok and type(text) == "string" then select(2, string.gsub(text, "\n", "")) + 1 else nil
				table.insert(found, { instance = each, path = pathInAsset(each), class = each.ClassName, lines = lines })
			end
		end
	end
	return found
end

local function scriptList(scripts: { any }): { any }
	local out = {}
	for _, each in scripts do
		table.insert(out, { path = each.path, class = each.class, lines = each.lines })
	end
	return out
end

-- Look inside a Creator Store asset without inserting it: its tree `depth` levels down (default 4)
-- at most MAX_PREVIEW nodes, how many instances it holds, and every script in it. Then it is gone.
local MAX_PREVIEW = 100
function handlers.preview(args)
	local objects = loadAsset(args.asset)
	local depth = bounded(args.depth, 4, 10)
	local budget, total = MAX_PREVIEW, 0
	local function node(instance: Instance, level: number): { [string]: any }
		budget -= 1
		local entry: { [string]: any } = { name = instance.Name, class = instance.ClassName }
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
	local roots = {}
	-- How many of each class, over every instance, not only those the tree shows (bridge 24).
	local classes = {}
	for _, object in objects do
		local all = object:GetDescendants()
		table.insert(all, object)
		total += #all
		for _, each in all do
			classes[each.ClassName] = (classes[each.ClassName] or 0) + 1
		end
		table.insert(roots, node(object, 0))
	end
	local scripts = scriptList(scriptsIn(objects))
	for _, object in objects do
		object:Destroy()
	end
	return { roots = roots, total = total, scripts = scripts, classes = classes }
end

-- Insert a Creator Store asset under `parent` (Workspace by default). Its scripts are taken out
-- before it reaches the place, unless `keep`, and named in the result either way, so a model's
-- hidden scripts never run or sync into the files unseen. `position` ([x, y, z]) pivots it there.
function handlers.insert(args)
	local parent = resolve(args.parent or "Workspace")
	changeable(parent, true)
	local position = if args.position ~= nil then decode(args.position, Vector3.zero) else nil
	local objects = loadAsset(args.asset)
	local scripts = scriptsIn(objects)
	-- Package links go with the scripts: an update to the package would bring them back.
	local links = {}
	if not args.keep then
		local kept = {}
		for _, each in scripts do
			each.instance:Destroy()
		end
		for _, object in objects do
			local all = object:GetDescendants()
			table.insert(all, 1, object)
			for _, each in all do
				if each:IsA("PackageLink") then
					local path = pathInAsset(each)
					if not pcall(each.Destroy, each) then
						error(`Could not take out the package link at {path}, so nothing was inserted`, 0)
					end
					table.insert(links, path)
				end
			end
			if not object:IsA("LuaSourceContainer") and not object:IsA("PackageLink") then
				table.insert(kept, object)
			end
		end
		objects = kept
	end
	if #objects == 0 then
		error(`Asset {args.asset} holds only scripts; pass keep to insert them`, 0)
	end
	for _, object in objects do
		if position and object:IsA("PVInstance") then
			(object :: PVInstance):PivotTo(CFrame.new(position))
		end
		object.Parent = parent
		note({ kind = "created", instance = object, count = #object:GetDescendants() + 1 })
	end
	return function()
		local inserted = {}
		for _, object in objects do
			table.insert(inserted, brief(object))
		end
		local listed = scriptList(scripts)
		return {
			inserted = inserted,
			stripped = if args.keep or #listed == 0 then nil else listed,
			scripts = if args.keep and #listed > 0 then listed else nil,
			links = if #links > 0 then links else nil,
		}
	end
end

-- Set a script's source to `text`, through its editor so an open one keeps its undo history, else
-- its Source. With `expect`, only while the source is still that text, compared inside the update
-- where nothing can change it before `text` lands, so what the user typed meanwhile is never
-- overwritten. Read back after: an update Studio dropped is an error, not a success.
local function writeSource(instance: Instance, text: string, expect: string?)
	local updated = pcall(ScriptEditorService.UpdateSourceAsync, ScriptEditorService, instance :: LuaSourceContainer, function(old)
		-- nil cancels the update.
		return if expect == nil or old == expect then text else nil
	end)
	if updated and sourceOf(instance) == text then
		return
	end
	if expect ~= nil and sourceOf(instance) ~= expect then
		error(`{pathOf(instance)} changed while this edit was made, so nothing was written. Read it again, then edit.`, 0)
	end
	(instance :: any).Source = text
	if sourceOf(instance) ~= text then
		error(`Studio did not take the new source of {pathOf(instance)}`, 0)
	end
end

-- Replace a script's whole source. With `expect`, only while the source is still that text (what
-- the edit started from), so a change made meanwhile is never overwritten.
function handlers.write(args)
	local instance = resolve(args.path)
	local before = sourceOf(instance) -- fails for what is not a script
	changeable(instance)
	if type(args.source) ~= "string" then
		error("write needs source", 0)
	end
	writeSource(instance, args.source, if type(args.expect) == "string" then args.expect else nil)
	note({ kind = "source", instance = instance, before = before, after = sourceOf(instance) })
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
			error(`Op {index}: action must be set, create, delete, clone, move, insert, load or write`, 0)
		end
		local ok, finish = pcall(handlers[action], op)
		if not ok then
			-- Undone with the undo step in Edit mode; a playtest keeps none. Studio keeps script
			-- sources out of undo, so the ones written before it are put back here, newest first.
			if openStep and recording then
				for at = #recording, 1, -1 do
					local done = recording[at]
					if done.kind == "source" then
						pcall(writeSource, done.instance, done.before)
					end
				end
			end
			local outcome = if openStep then "so nothing changed" else "and the ops before it stay applied"
			error(`Op {index} ({action}) failed, {outcome}: {finish}`, 0)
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

-- ------------------------------------------------------------- models and scripts (bridge 18)

local EncodingService = game:GetService("EncodingService")
local SerializationService = game:GetService("SerializationService")

-- The largest model save sends: base64 makes it a third larger, within the bridge's 30 MB upload.
-- Load takes 32 MB, which arrives in a poll answer instead.
local MAX_SAVE_BYTES = 22 * 1024 * 1024

-- Save the instances at `paths` (each with all it holds) as one binary model, posted to /upload as
-- base64 for the host to write to a file. Edit mode or a playtest's server, where the bridge posts.
function handlers.save(args)
	local upload = Tools.state.upload
	if not upload then
		error("save runs in Edit mode or in a playtest's server", 0)
	end
	local instances = {}
	for _, path in pathsOf(args) do
		local instance = resolve(path)
		if instance == game or instance.Parent == game then
			error(`{pathOf(instance)} is a service; save what is inside it`, 0)
		end
		table.insert(instances, instance)
	end
	local data = SerializationService:SerializeInstancesAsync(instances)
	if buffer.len(data) > MAX_SAVE_BYTES then
		local size = math.ceil(buffer.len(data) / (1024 * 1024))
		error(`These come to {size} MB as a model; save takes up to 22 MB (load takes 32). Save them in parts.`, 0)
	end
	local ok, problem = upload({ data = buffer.tostring(EncodingService:Base64Encode(data)), count = #instances })
	if not ok then
		error(`Hangar did not take the model: {problem}`, 0)
	end
	return { count = #instances }
end

-- Put the instances of a binary model (`data`, base64) under `parent`, as they are.
function handlers.load(args)
	local parent = resolve(args.parent)
	changeable(parent, true)
	if type(args.data) ~= "string" then
		error("load needs data", 0)
	end
	local instances = SerializationService:DeserializeInstancesAsync(EncodingService:Base64Decode(buffer.fromstring(args.data)))
	for _, instance in instances do
		instance.Parent = parent
		note({ kind = "created", instance = instance, count = #instance:GetDescendants() + 1 })
	end
	return function()
		local loaded = {}
		for _, instance in instances do
			table.insert(loaded, brief(instance))
		end
		return { loaded = loaded }
	end
end

-- Find and replace in each of `texts`: `find` as search's `source` and `match` read it, `replace`
-- as string.gsub reads it (%1 is a pattern's first capture; plain in the other modes). Changes
-- nothing in Studio: the host edits each script where it lives.
function handlers.gsub(args)
	local pattern = patternOf(args.find, args.match)
	if type(args.replace) ~= "string" or type(args.texts) ~= "table" then
		error("gsub needs replace and texts", 0)
	end
	local replace = if args.match == "pattern" then args.replace else string.gsub(args.replace, "%%", "%%%%")
	local out = {}
	for _, text in args.texts do
		local ok, changed, count = pcall(string.gsub, if type(text) == "string" then text else "", pattern, replace)
		if not ok then
			error(`Could not replace: {changed}`, 0)
		end
		table.insert(out, { text = changed, count = count })
	end
	return { results = out }
end

-- ------------------------------------------------------------- playtests (bridge 18)

-- Set on a Player while its client's bridge answers the server (HangarBridge.luau).
local CLIENT_ATTRIBUTE = "HangarBridge"

local function inPlaytest(where: "server" | "client"): ()
	local here = if edit then nil elseif RunService:IsServer() then "server" else "client"
	if here ~= where then
		error(`This runs in a playtest's {where} (context {where})`, 0)
	end
end

-- The playtest's players: name, whether their character is in the world, whether their client's
-- bridge answers. With `count`, waits (`timeout` seconds, 30 by default) until that many are
-- ready: joined, their bridge answering, and their character spawned unless characters do not
-- load by themselves.
function handlers.players(args)
	inPlaytest("server")
	local want = if type(args.count) == "number" then math.clamp(math.floor(args.count), 0, 8) else 0
	local deadline = os.clock() + (if type(args.timeout) == "number" then math.clamp(args.timeout, 0, 50) else 30)
	local characters = Players.CharacterAutoLoads
	while true do
		local list, ready = {}, 0
		for _, player in Players:GetPlayers() do
			local character = player.Character ~= nil and player.Character.Parent ~= nil
			local bridge = player:GetAttribute(CLIENT_ATTRIBUTE) == true
			table.insert(list, { name = player.Name, character = character, bridge = bridge })
			if bridge and (character or not characters) then
				ready += 1
			end
		end
		if ready >= want or os.clock() >= deadline then
			return { players = list, ready = ready >= want }
		end
		task.wait(0.1)
	end
end

-- Add `count` players to the running multiplayer playtest; answers once they joined (10 s at most).
handlers.add_players = function(args)
	inPlaytest("server")
	local count = if type(args.count) == "number" then math.floor(args.count) else 1
	if count < 1 or count > 8 then
		error("count takes 1 to 8", 0)
	end
	local before = #Players:GetPlayers()
	local service = game:GetService("StudioTestService")
	local added, problem = pcall(service.AddPlayers, service, count)
	if not added then
		-- Roblox adds players only to a playtest started with several (Start with clients).
		if string.find(tostring(problem), "can only be called", 1, true) then
			error("Players join only a playtest started with players 2 to 8. Stop this one, then start it with the players you want.", 0)
		end
		error(problem, 0)
	end
	local deadline = os.clock() + 10
	while #Players:GetPlayers() < before + count and os.clock() < deadline do
		task.wait(0.1)
	end
	return { players = #Players:GetPlayers() }
end

-- This client leaves the multiplayer playtest; the others play on.
function handlers.leave(_args)
	inPlaytest("client")
	local service = game:GetService("StudioTestService")
	if not service:CanLeaveTest() then
		error("This client cannot leave the playtest (a solo playtest ends with stop)", 0)
	end
	-- Half a second on, so this answer reaches the server before the client goes.
	task.delay(0.5, function()
		service:LeaveTest()
	end)
	return { leaving = (Players.LocalPlayer :: Player).Name }
end

-- Test args and the end value: in Edit mode, `args` is what the next playtest starts with (game
-- scripts read it with StudioTestService:GetTestArgs()), and `result` answers what the last one
-- returned; in a playtest's server, `value` is what this one ends with.
function handlers.test(args)
	if edit then
		if args.args ~= nil then
			Tools.state.testArgs = args.args
		end
		return { result = Tools.state.lastResult }
	end
	inPlaytest("server")
	Tools.state.endValue = args.value
	return {}
end

-- ------------------------------------------------------------- input (bridge 18)

local virtualInput: any = nil
local function virtual(): any
	if not virtualInput then
		local ok, made = pcall(function()
			return (UserInputService :: any):CreateVirtualInput()
		end)
		if not ok or made == nil then
			error(`This Studio cannot simulate input: {if ok then "Roblox did not make it" else made}`, 0)
		end
		virtualInput = made
	end
	return virtualInput
end

local BUTTONS = {
	left = Enum.UserInputType.MouseButton1,
	right = Enum.UserInputType.MouseButton2,
	middle = Enum.UserInputType.MouseButton3,
}

local function keyCode(name: any): Enum.KeyCode
	local ok, key = pcall(function()
		return (Enum.KeyCode :: any)[name]
	end)
	if type(name) ~= "string" or not ok or key == nil then
		error(`{tostring(name)} is not a KeyCode name (W, Space, E, LeftShift, One, Return...)`, 0)
	end
	return key
end

-- Roblox's refusal of input `name` (a key or button), with what to do about it.
local function refused(name: string, problem: string): string
	if string.find(problem, "core action", 1, true) then
		return `{name} is bound to Roblox's own UI, so input cannot press it. Roblox keeps Escape, and the `
			.. "number keys One to Zero while the default Backpack hotbar is on (StarterGui:SetCoreGuiEnabled("
			.. "Enum.CoreGuiType.Backpack, false) frees them). Use another key, or call the game's code with run_luau."
	end
	return problem
end

-- Press (`isDown`) or release `name` through `send`. Roblox throws when a key or button is already in
-- that state, so a press of one already down releases it first, and a release of one already up does
-- nothing: presses and releases always pair up.
local function sendState(name: string, isDown: boolean, send: (boolean) -> ())
	local ok, problem = pcall(send, isDown)
	if not ok and string.find(tostring(problem), "duplicate", 1, true) then
		if not isDown then
			return
		end
		ok, problem = pcall(function()
			send(false)
			send(true)
		end)
	end
	if not ok then
		error(refused(name, tostring(problem)), 0)
	end
end

local function sendKey(input: any, key: Enum.KeyCode, isDown: boolean)
	sendState(key.Name, isDown, function(down)
		input:SendKey(down, key)
	end)
end

-- The keys a player holds to walk each of eight ways, clockwise from forward: forward, forward and
-- right, right, and so on round.
local WALK_KEYS = {
	{ Enum.KeyCode.W },
	{ Enum.KeyCode.W, Enum.KeyCode.D },
	{ Enum.KeyCode.D },
	{ Enum.KeyCode.S, Enum.KeyCode.D },
	{ Enum.KeyCode.S },
	{ Enum.KeyCode.S, Enum.KeyCode.A },
	{ Enum.KeyCode.A },
	{ Enum.KeyCode.W, Enum.KeyCode.A },
}
-- Within this many studs of `to`, walk has arrived.
local ARRIVED = 1

-- The walking keys for `direction` (flat, in the world), seen from the camera as the player's
-- controls see them.
local function walkKeys(direction: Vector3): { Enum.KeyCode }
	local view = workspace.CurrentCamera.CFrame
	-- A camera looking straight down walks the way its top points.
	local look = if math.abs(view.LookVector.Y) > 0.99 then view.UpVector else view.LookVector
	local forward = Vector3.new(look.X, 0, look.Z).Unit
	local right = Vector3.new(-forward.Z, 0, forward.X)
	local turn = math.atan2(direction:Dot(right), direction:Dot(forward))
	return WALK_KEYS[math.round(turn / (math.pi / 4)) % 8 + 1]
end

-- Hold the walking keys toward what `toward` answers each frame, until it answers nil (arrived) or
-- `seconds` pass, then let go of every key whatever happened. Whether it arrived.
local function steer(input: any, seconds: number, toward: () -> Vector3?): boolean
	local held: { [Enum.KeyCode]: boolean } = {}
	local deadline = os.clock() + seconds
	local ok, arrived = pcall(function()
		while os.clock() < deadline do
			local direction = toward()
			if not direction then
				return true
			end
			local wanted = {}
			for _, key in walkKeys(direction) do
				wanted[key] = true
			end
			for key in held do
				if not wanted[key] then
					held[key] = nil
					sendKey(input, key, false)
				end
			end
			for key in wanted do
				if not held[key] then
					held[key] = true
					sendKey(input, key, true)
				end
			end
			task.wait()
		end
		return false
	end)
	for key in held do
		pcall(sendKey, input, key, false)
	end
	if not ok then
		error(arrived, 0)
	end
	return arrived
end

-- The whole screen VirtualInput takes positions on, in its pixels: a frame filling a ScreenGui that
-- ignores every inset. Under Device Simulator that is the device's screen, wider or taller than the
-- camera's viewport (its safe area); otherwise the viewport. nil when it never lays out.
local function fullScreen(): Vector2?
	local probe = Instance.new("ScreenGui")
	probe.Name = "HangarScreenProbe"
	probe.IgnoreGuiInset = true
	probe.ScreenInsets = Enum.ScreenInsets.None
	pcall(function()
		probe.SafeAreaCompatibility = Enum.SafeAreaCompatibility.None
	end)
	local frame = Instance.new("Frame")
	frame.Size = UDim2.fromScale(1, 1)
	frame.BackgroundTransparency = 1
	frame.Parent = probe
	probe.Parent = game:GetService("CoreGui")
	local size = frame.AbsoluteSize
	local started = os.clock()
	while (size.X <= 0 or size.Y <= 0) and os.clock() - started < 0.5 do
		task.wait()
		size = frame.AbsoluteSize
	end
	probe:Destroy()
	return if size.X > 0 and size.Y > 0 then size else nil
end

-- A position in the client's last render, in the pixels VirtualInput takes. A render shows the whole
-- screen, so with that render's size (args.image, from hosts since bridge 23) each axis maps on its
-- own: under Device Simulator the screen is wider than the viewport, and a capture keeps neither's
-- shape exactly. Otherwise the viewport pixels per pixel of the render.
local function at(args): Vector2
	if type(args.x) ~= "number" or type(args.y) ~= "number" then
		error("Give x and y, pixels in this client's last render", 0)
	end
	local image = args.image
	if type(image) == "table" and type(image[1]) == "number" and type(image[2]) == "number" and image[1] > 0 and image[2] > 0 then
		local screen = fullScreen()
		if screen then
			return Vector2.new(args.x * screen.X / image[1], args.y * screen.Y / image[2])
		end
	end
	local scale = Tools.state.viewScale
	return Vector2.new(args.x * scale, args.y * scale)
end

-- Wait up to a second for this client to draw a frame: a client that is not drawing (its Studio
-- hidden after a playtest, or minimized) takes virtual input without doing anything with it.
local function drawing()
	local drawn = false
	local connection = RunService.RenderStepped:Connect(function()
		drawn = true
	end)
	local started = os.clock()
	while not drawn and os.clock() - started < 1 do
		task.wait()
	end
	connection:Disconnect()
	if not drawn then
		error(
			"This client is not drawing frames (its Studio is hidden or minimized), so input would do nothing. "
				.. "Show the Studio (lane open with hidden false), then try again.",
			0
		)
	end
end

-- The middle of the GuiObject at `path`, in the pixels VirtualInput takes: a path in the client's
-- PlayerGui, given in full or from PlayerGui ("Shop/Buy"); one in StarterGui means the player's copy.
-- Fails when it, an ancestor or its ScreenGui is not showing.
local function guiCenter(path: string): Vector2
	local playerGui = (Players.LocalPlayer :: Player):FindFirstChildOfClass("PlayerGui")
	local ok, found = pcall(resolve, path)
	if (not ok or not found:IsDescendantOf(playerGui :: any)) and playerGui then
		-- From PlayerGui, or the same names under StarterGui.
		local relative = if ok and found:IsDescendantOf(game:GetService("StarterGui"))
			then string.sub(pathOf(found), #"StarterGui/" + 1)
			else path
		ok, found = pcall(resolve, `{pathOf(playerGui)}/{relative}`)
	end
	if not ok then
		error(`{found} (path names a GUI in this player's PlayerGui)`, 0)
	elseif not found:IsA("GuiObject") then
		error(`{pathOf(found)} is a {found.ClassName}, not a GUI element to click`, 0)
	end
	local layer = found:FindFirstAncestorWhichIsA("LayerCollector")
	local at: Instance? = found
	while at and at ~= layer do
		if at:IsA("GuiObject") and not at.Visible then
			error(`{pathOf(at)} is not Visible, so a player could not click it`, 0)
		end
		at = at.Parent
	end
	if not layer or not layer:IsA("ScreenGui") then
		error(`{pathOf(found)} is not in a ScreenGui; input by path takes screen GUIs`, 0)
	elseif not layer.Enabled then
		error(`{pathOf(layer)} is not Enabled, so a player could not click it`, 0)
	end
	local inset = if layer.IgnoreGuiInset then Vector2.zero else (game:GetService("GuiService"):GetGuiInset())
	return found.AbsolutePosition + found.AbsoluteSize / 2 + inset
end

-- Where input at a position goes: the middle of the GUI at args.path, or x and y in the last render.
local function target(args): Vector2
	return if type(args.path) == "string" then guiCenter(args.path) else at(args)
end

local function character(): (Humanoid, BasePart)
	local player = Players.LocalPlayer
	local model = player and player.Character
	local humanoid = model and model:FindFirstChildOfClass("Humanoid")
	local root = humanoid and humanoid.RootPart
	if not humanoid or not root then
		error("This player has no character to move", 0)
	end
	return humanoid, root
end

-- Where `root` is, to a tenth of a stud.
local function placeOf(root: BasePart): string
	local at = root.Position
	return string.format("%.1f, %.1f, %.1f", at.X, at.Y, at.Z)
end

-- Input in a playtest's client, as if from its keyboard and mouse, through Roblox's virtual input:
-- the user's own cursor never moves. `action`: key (tap `key`, held `hold` seconds, 0.1 by
-- default), key_down, key_up, text (typed into the focused TextBox), click, mouse_down, mouse_up
-- (`button` left, right or middle at x, y, or at the GUI element at `path`, bridge 24), move (the
-- mouse there), scroll (`wheel` notches there), walk (the character to `to` [x, y, z], or along `direction` [x, z] for `seconds`). walk holds
-- W, A, S and D as a player would, steering each frame, so it moves a character the game's own
-- controls drive: Humanoid:MoveTo is overridden by any controller that sets Move every frame.
function handlers.input(args)
	inPlaytest("client")
	local action = args.action
	local input = virtual()
	-- Releasing what is held always goes through.
	if action ~= "key_up" and action ~= "mouse_up" then
		drawing()
	end
	if action == "walk" then
		local _, root = character()
		local seconds = if type(args.seconds) == "number" then math.clamp(args.seconds, 0, 30) else nil
		local function standing()
			if not root.Parent then
				error("The character was removed while it walked", 0)
			end
		end
		if args.to ~= nil then
			local target = decode(args.to, Vector3.zero)
			local reached = steer(input, seconds or 10, function()
				standing()
				local offset = target - root.Position
				local flat = Vector3.new(offset.X, 0, offset.Z)
				return if flat.Magnitude > ARRIVED then flat else nil
			end)
			return { reached = reached, position = placeOf(root) }
		end
		local flat = decode(args.direction, Vector2.zero)
		local direction = Vector3.new(flat.X, 0, flat.Y)
		if direction.Magnitude == 0 then
			error("direction is [x, z], not zero", 0)
		end
		steer(input, seconds or 1, function()
			standing()
			return direction
		end)
		return { position = placeOf(root) }
	end
	if action == "key" or action == "key_down" or action == "key_up" then
		local key = keyCode(args.key)
		if action ~= "key_up" then
			sendKey(input, key, true)
		end
		if action == "key" then
			task.wait(if type(args.hold) == "number" then math.clamp(args.hold, 0, 10) else 0.1)
		end
		if action ~= "key_down" then
			sendKey(input, key, false)
		end
	elseif action == "text" then
		if type(args.text) ~= "string" then
			error("text needs text", 0)
		end
		input:SendTextInput(args.text)
	elseif action == "click" or action == "mouse_down" or action == "mouse_up" then
		local button = BUTTONS[if type(args.button) == "string" then string.lower(args.button) else "left"]
		if not button then
			error("button is left, right or middle", 0)
		end
		local position = target(args)
		local function send(down: boolean)
			input:SendMouseButton(position, button, down)
		end
		if action ~= "mouse_up" then
			sendState(button.Name, true, send)
		end
		if action == "click" then
			task.wait(0.05)
		end
		if action ~= "mouse_down" then
			sendState(button.Name, false, send)
		end
	elseif action == "move" then
		input:SendMousePosition(target(args))
	elseif action == "scroll" then
		local wheel = if type(args.wheel) == "number" then args.wheel else 0
		if wheel == 0 then
			error("scroll needs wheel, notches (negative scrolls down)", 0)
		end
		input:SendPointerAction(target(args), { Wheel = wheel })
	else
		error("action is key, key_down, key_up, text, click, mouse_down, mouse_up, move, scroll or walk", 0)
	end
	return { done = action }
end

-- ------------------------------------------------------------- device and network simulation

local NETWORK_KEYS = {
	"InboundNetworkMinDelayMs",
	"OutboundNetworkMinDelayMs",
	"InboundNetworkJitterMs",
	"OutboundNetworkJitterMs",
	"InboundNetworkLossPercent",
	"OutboundNetworkLossPercent",
}
-- Round-trip delay, jitter and loss each way; Roblox caps simulated loss at 0.5 percent. off (or
-- false) simulates nothing, whatever Studio's own settings hold.
local NETWORK_PROFILES = {
	off = { 0, 0, 0, 0, 0, 0 },
	great = { 15, 15, 0, 0, 0, 0 },
	good = { 50, 50, 10, 10, 0, 0 },
	poor = { 150, 150, 100, 100, 0.5, 0.5 },
}
-- What this DataModel had before the first simulate, so resetSimulation can put it back:
-- network settings are Studio's own, saved with its settings, and outlive the playtest otherwise.
local savedNetwork: { [string]: number }? = nil

local function restoreNetwork()
	if savedNetwork then
		local network = settings():GetService("NetworkSettings") :: any
		for key, value in savedNetwork do
			pcall(function()
				network[key] = value
			end)
		end
		savedNetwork = nil
	end
end
local savedDevice: string? = nil

local function simulator(): any
	return game:GetService("StudioDeviceSimulatorService" :: any)
end

local function networkState(): { [string]: any }
	local network = settings():GetService("NetworkSettings") :: any
	local state = {}
	for _, key in NETWORK_KEYS do
		state[key] = network[key]
	end
	return state
end

local function setNetwork(wanted: any)
	if wanted == false then
		wanted = "off"
	end
	local network = settings():GetService("NetworkSettings") :: any
	savedNetwork = savedNetwork or networkState()
	local values: { [string]: number } = {}
	local profile = if type(wanted) == "string" then NETWORK_PROFILES[wanted] else nil
	if profile then
		for index, key in NETWORK_KEYS do
			values[key] = profile[index]
		end
	elseif type(wanted) == "table" then
		for key, value in wanted do
			if not table.find(NETWORK_KEYS, key) or type(value) ~= "number" or value < 0 then
				error(`network takes {table.concat(NETWORK_KEYS, ", ")}, each a number from 0`, 0)
			end
			values[key] = if string.find(key, "Loss") then math.min(value, 0.5) else value
		end
	else
		error("network is great, good, poor, off (or false), or an object of NetworkSettings values", 0)
	end
	for key, value in values do
		network[key] = value
	end
end

-- The simulator's device ids, as Tools.setDevice takes them.
local function deviceIds(): { string }
	local ids = {}
	for _, entry in simulator():GetDeviceListAsync() do
		local each = if type(entry) == "table" then (entry.DeviceId or entry.Id or entry[1]) else entry
		table.insert(ids, tostring(each))
	end
	return ids
end

-- Devices by the words agents use for them, each a common one of its kind.
local DEVICES = { phone = "iphone_14", tablet = "ipad_10th_generation", desktop = "average_windows", console = "xbox" }

-- Orientations by the words agents use for them.
local ORIENTATIONS = { landscape = "LandscapeLeft", portrait = "Portrait" }

-- Apply a device: a built-in device id (or phone, tablet, desktop, console), "off", or {id,
-- orientation, resolution = [w, h], density, scaling} (enum names for orientation and scaling). An unknown id's error lists them.
function Tools.setDevice(device: any)
	local service = simulator()
	savedDevice = savedDevice or tostring(service:GetDeviceAsync())
	if device == "off" or device == "default" then
		service:StopSimulationAsync()
		return
	end
	local spec = if type(device) == "string" then { id = device } else device
	if type(spec) ~= "table" then
		error("device is a device id, off, or {id, orientation, resolution, density, scaling}", 0)
	end
	if spec.id ~= nil then
		local id = tostring(spec.id)
		id = DEVICES[string.lower(id)] or id
		local ok, problem = pcall(function()
			service:SetDeviceAsync(id)
		end)
		if not ok then
			local listed, ids = pcall(deviceIds)
			if listed and not table.find(ids, id) then
				error(
					`{id} is not a device id. A listed one with resolution [w, h] makes any size. Device ids: `
						.. table.concat(ids, ", "),
					0
				)
			end
			error(problem, 0)
		end
	end
	if spec.orientation ~= nil then
		local orientation = spec.orientation
		if type(orientation) == "string" then
			orientation = ORIENTATIONS[string.lower(orientation)] or orientation
		end
		service:SetOrientationAsync(decode(orientation, Enum.ScreenOrientation.LandscapeLeft))
	end
	if spec.resolution ~= nil then
		local size = decode(spec.resolution, Vector2.zero)
		service:SetResolutionAsync(size.X, size.Y)
	end
	if type(spec.density) == "number" then
		if spec.density < 72 or spec.density > 10000 then
			error(`density is in dots per inch, 72 to 10000, not {spec.density}; leave it out for the default`, 0)
		end
		service:SetPixelDensityAsync(spec.density)
	end
	if spec.scaling ~= nil then
		service:SetScalingModeAsync(decode(spec.scaling, Enum.DeviceSimulatorScalingMode.FitToWindow))
	end
end

-- The device being simulated ("default" for none), as Tools.setDevice takes it back.
function Tools.device(): string
	return tostring(simulator():GetDeviceAsync())
end

local function deviceState(list: boolean?): { [string]: any }
	local service = simulator()
	local id = tostring(service:GetDeviceAsync())
	local state: { [string]: any } = { device = id }
	if id ~= "default" then
		-- Pixel density from bridge 24.
		local reads = {
			resolution = "GetResolutionAsync",
			orientation = "GetOrientationAsync",
			density = "GetPixelDensityAsync",
		}
		for key, read in reads do
			local ok, value = pcall(function()
				return service[read](service)
			end)
			if ok and typeof(value) == "Vector2" then
				state[key] = `{value.X}x{value.Y}`
			elseif ok then
				state[key] = encode(value)
			end
		end
		-- What the device is (bridge 24): its name and form, as the simulator lists them.
		local ok, info = pcall(function()
			return service:GetDeviceInfoAsync(id)
		end)
		if ok and type(info) == "table" then
			state.name = if type(info.Name) == "string" then info.Name else nil
			state.form = if typeof(info.DeviceForm) == "EnumItem" then info.DeviceForm.Name else nil
		end
	end
	if list then
		state.devices = deviceIds()
	end
	return state
end

-- Put back the network settings and device this DataModel had before simulate. The bridge calls it
-- as the playtest stops, and when it unloads.
-- The device before the first simulate, back.
local function restoreDevice()
	if savedDevice then
		local device = savedDevice
		pcall(Tools.setDevice, device)
		savedDevice = nil
	end
end

function Tools.resetSimulation()
	restoreNetwork()
	restoreDevice()
end

-- Simulate a device (Edit mode or a playtest's client) or a network (a client), or with neither,
-- answer what is simulated and the device ids. Stopping the playtest puts both back.
function handlers.simulate(args)
	if not edit and RunService:IsServer() then
		error("simulate runs in Edit mode or in a playtest's client", 0)
	end
	if args.network ~= nil then
		if edit then
			error("Network simulation runs in a playtest's client; Edit mode has no network", 0)
		end
		setNetwork(args.network)
	end
	if args.device == "off" then
		restoreDevice()
	elseif args.device ~= nil then
		Tools.setDevice(args.device)
	end
	local state = deviceState(args.network == nil and args.device == nil)
	if not edit then
		state.network = networkState()
	end
	return state
end

-- ------------------------------------------------------------- profiling and debugging

-- Where in a playtest this runs, for tools that need one.
local function peer(): string
	if edit then
		error("This runs in a playtest's server or client", 0)
	end
	return if RunService:IsServer() then "server" else "client"
end

-- Script sources that are not the game's own: plugins (Studio names them by their file) and
-- Roblox's core scripts. The profiler flags only some plugin frames.
local NOT_THE_GAME = { "^user_", "^sabuiltin_", "^builtin_", "^cloud_", "^CorePackages%.", "^CoreGui%." }
local function notTheGame(source: string): boolean
	for _, prefix in NOT_THE_GAME do
		if string.find(source, prefix) then
			return true
		end
	end
	return false
end

-- Sample Luau for `seconds` (1 by default, 15 at most) at `frequency` per second (1000) with
-- ScriptProfilerService, and answer the `top` functions (20) by time, leaving out native and
-- plugin frames unless asked, only those whose name or source holds `filter` (any case) when
-- given. `raw` also answers the profile's JSON.
function handlers.profile(args)
	local where = peer()
	local service = game:GetService("ScriptProfilerService" :: any) :: any
	local seconds = if type(args.seconds) == "number" then math.clamp(args.seconds, 0.1, 15) else 1
	local frequency = if type(args.frequency) == "number" then math.clamp(math.floor(args.frequency), 1, 10000) else 1000
	local me = Players.LocalPlayer
	local json: string? = nil
	local connection = service.OnNewData:Connect(function(_, data)
		json = json or data
	end)
	local ok, problem = pcall(function()
		if where == "server" then
			service:ServerStart(frequency)
			task.wait(seconds)
			service:ServerStop()
			service:ServerRequestData()
		else
			service:ClientStart(me, frequency)
			task.wait(seconds)
			service:ClientStop(me)
			service:ClientRequestData(me)
		end
	end)
	local deadline = os.clock() + 5
	while ok and not json and os.clock() < deadline do
		task.wait(0.05)
	end
	connection:Disconnect()
	if not ok then
		error(`The script profiler did not run: {problem}`, 0)
	elseif not json then
		error("The script profiler sent no data", 0)
	end
	local profile = HttpService:JSONDecode(json)
	local filter = if type(args.filter) == "string" and args.filter ~= "" then string.lower(args.filter) else nil
	local rows, skipped = {}, 0
	for _, each in profile.Functions or {} do
		local flags = if type(each.Flags) == "number" then each.Flags else 0
		local name = if type(each.Name) == "string" and each.Name ~= "" then each.Name else "(anonymous)"
		local source = if type(each.Source) == "string" then each.Source else ""
		local native = bit32.band(flags, 1) ~= 0
		local fromPlugin = bit32.band(flags, 2) ~= 0 or notTheGame(source)
		local keep = (args.native or not native)
			and (args.plugin or not fromPlugin)
			and (not filter or string.find(string.lower(`{name} {source}`), filter, 1, true) ~= nil)
		if keep then
			table.insert(rows, { name = name, source = source, line = each.Line, us = each.TotalDuration or 0 })
		else
			skipped += 1
		end
	end
	table.sort(rows, function(a, b)
		return a.us > b.us
	end)
	local top = {}
	for index = 1, math.min(#rows, if type(args.top) == "number" then math.clamp(args.top, 1, 100) else 20) do
		table.insert(top, rows[index])
	end
	return { seconds = seconds, functions = top, total = #rows, skipped = skipped, raw = if args.raw then json else nil }
end

-- Bridge 21: a MicroProfiler capture or dump, summed up (MicroProfiler.luau, loaded on first use).
function handlers.microprofiler(args)
	return require(script.Parent.MicroProfiler).run(args, Tools.state.upload)
end

-- Memory by DeveloperMemoryTag in MB, as the Developer Console shows it, `tags` only when given.
function handlers.memory(args)
	local Stats = game:GetService("Stats")
	local wanted = if type(args.tags) == "table" and #args.tags > 0 then args.tags else nil
	local tags, names = {}, {}
	for _, tag in Enum.DeveloperMemoryTag:GetEnumItems() do
		table.insert(names, tag.Name)
		if not wanted or table.find(wanted, tag.Name) then
			local ok, mb = pcall(Stats.GetMemoryUsageMbForTag, Stats, tag)
			-- Tags asked for show even at 0; the full list only those in use.
			if ok and (mb > 0 or wanted) then
				tags[tag.Name] = math.floor(mb * 10 + 0.5) / 10
			end
		end
	end
	for _, name in wanted or {} do
		if not table.find(names, name) then
			error(`No memory tag {name}; tags are {table.concat(names, ", ")}`, 0)
		end
	end
	return { total = math.floor(Stats:GetTotalMemoryUsageMb() + 0.5), tags = tags }
end

local SCENES = {
	instances = "GetInstanceCompositionAsync",
	scripts = "GetScriptMemoryAsync",
	unparented = "GetUnparentedInstancesAsync",
	triangles = "GetTriangleCompositionAsync",
	animations = "GetAnimationMemoryAsync",
	audio = "GetAudioMemoryAsync",
}

-- What a scene report's entry costs: its Size, else its triangles, else the sum of its Sizes.
local function costOf(entry: any): number
	if type(entry) ~= "table" then
		return 0
	elseif type(entry.Size) == "number" then
		return entry.Size
	elseif type(entry.Sizes) ~= "table" then
		return 0
	elseif type(entry.Sizes.Triangles) == "number" then
		return entry.Sizes.Triangles
	end
	local sum = 0
	for _, size in entry.Sizes do
		sum += if type(size) == "number" then size else 0
	end
	return sum
end

-- The `top` costliest entries of each list in `value`, costliest first, to `depth` levels, so a
-- report stays readable and names what costs most.
local function trimmed(value: any, top: number, depth: number): any
	if type(value) ~= "table" then
		return encode(value)
	elseif depth <= 0 then
		return "..."
	end
	local out = {}
	for key, item in value do
		if type(key) ~= "number" then
			out[key] = trimmed(item, top, depth - 1)
		end
	end
	local list = table.move(value, 1, #value, 1, {})
	table.sort(list, function(a, b)
		return costOf(a) > costOf(b)
	end)
	for index = 1, math.min(#list, top) do
		out[index] = trimmed(list[index], top, depth - 1)
	end
	if #list > top then
		out[top + 1] = `... {#list - top} more`
	end
	return out
end

-- What the scene costs, from SceneAnalysisService (a Studio beta): `mode` one of SCENES, or all.
function handlers.scene(args)
	local ok, service = pcall(game.GetService, game, "SceneAnalysisService")
	if not ok or not service then
		error("SceneAnalysisService is not in this Studio; turn on Scene Analysis in Beta Features", 0)
	end
	local top = if type(args.top) == "number" then math.clamp(math.floor(args.top), 1, 100) else 10
	local out = {}
	for mode, method in SCENES do
		if args.mode == nil or args.mode == "all" or args.mode == mode then
			local got, value = pcall(function()
				return (service :: any)[method](service)
			end)
			out[mode] = if got then trimmed(value, top, 6) else `(failed: {value})`
		end
	end
	if next(out) == nil then
		error("mode is all, instances, scripts, unparented, triangles, animations or audio", 0)
	end
	return out
end

-- Breakpoints this DataModel's tools set, by "path:line", for list and clear.
local breakpoints: { [string]: { [string]: any } } = {}

local function debugger(): any
	local ok, service = pcall(game.GetService, game, "ScriptDebuggerService")
	if not ok or not service then
		error("ScriptDebuggerService is not in this Studio; turn on the Debugger Luau API in Beta Features", 0)
	end
	return service
end

-- Breakpoints and logpoints through ScriptDebuggerService: `action` set (script `path`, `line`,
-- optional `condition`; `log` makes it a logpoint that prints and goes on, and `pause` false goes
-- on without one), remove (path, line), clear (the ones set here; `all` also the user's) or list.
function handlers.breakpoint(args)
	local action = args.action
	if action == "list" then
		local out = {}
		for _, entry in breakpoints do
			table.insert(out, entry)
		end
		return { breakpoints = out }
	end
	local service = debugger()
	if action == "clear" then
		if args.all then
			service:ClearBreakpoints()
		else
			for _, entry in breakpoints do
				pcall(function()
					service:RemoveBreakpoint(resolve(entry.path), entry.line)
				end)
			end
		end
		local count = 0
		for _ in breakpoints do
			count += 1
		end
		table.clear(breakpoints)
		return { cleared = count }
	end
	local script = resolve(args.path)
	if not script:IsA("LuaSourceContainer") then
		error(`{pathOf(script)} is a {script.ClassName}, not a script`, 0)
	end
	if type(args.line) ~= "number" or args.line < 1 then
		error("Give line, from 1", 0)
	end
	local line = math.floor(args.line)
	local key = `{pathOf(script)}:{line}`
	if action == "remove" then
		local removed = service:RemoveBreakpoint(script, line)
		breakpoints[key] = nil
		return { removed = removed == true }
	elseif action ~= "set" then
		error("action is set, remove, clear or list", 0)
	end
	local log = if type(args.log) == "string" and args.log ~= "" then args.log else nil
	local spec: { [string]: any } = { Line = line, Enabled = true, ContinueExecution = log ~= nil or args.pause == false }
	if type(args.condition) == "string" and args.condition ~= "" then
		spec.Condition = args.condition
	end
	spec.LogMessage = log
	local made = service:AddBreakpoint(script, spec)
	local at = if type(made) == "table" and type(made.Line) == "number" then made.Line else line
	local entry = {
		path = pathOf(script),
		line = at,
		condition = spec.Condition,
		log = log,
		pause = not spec.ContinueExecution,
		verified = if type(made) == "table" then made.Verified else nil,
		message = if type(made) == "table" then made.Message else nil,
	}
	breakpoints[`{entry.path}:{at}`] = entry
	return entry
end

-- ------------------------------------------------------------- generating

-- A model from `prompt` (or the image asset `image`) through GenerationService, put under
-- `parent` (Workspace by default) as `name`. `schema` Body1 (one mesh, default) or Car5, or `groups`
-- (bridge 23) the names of the parts to make, `size` [x, y, z] studs, `triangles` the most it may
-- have, `textures` false for none.
function handlers.generate(args)
	local parent = resolve(args.parent or "Workspace")
	changeable(parent, true)
	local inputs: { [string]: any } = {}
	if type(args.prompt) == "string" and args.prompt ~= "" then
		inputs.TextPrompt = args.prompt
	end
	if tonumber(args.image) then
		inputs.Image = Content.fromUri(`rbxassetid://{math.floor(tonumber(args.image) :: number)}`)
	end
	if next(inputs) == nil then
		error("generate needs prompt or image", 0)
	end
	if args.size ~= nil then
		inputs.Size = decode(args.size, Vector3.zero)
	end
	if type(args.triangles) == "number" then
		inputs.MaxTriangles = math.floor(args.triangles)
	end
	if type(args.textures) == "boolean" then
		inputs.GenerateTextures = args.textures
	end
	local schema: { [string]: any } = { PredefinedSchema = if args.schema == "Car5" then "Car5" else "Body1" }
	if type(args.groups) == "table" and #args.groups > 0 then
		for _, group in args.groups do
			if type(group) ~= "string" or group == "" then
				error("groups takes the names of the parts to make", 0)
			end
		end
		schema = { SchemaDefinition = { Groups = args.groups } }
	end
	local service = game:GetService("GenerationService" :: any) :: any
	local ok, model = pcall(service.GenerateModelAsync, service, inputs, schema, {})
	if not ok then
		error(`Roblox did not generate it: {model}`, 0)
	elseif typeof(model) ~= "Instance" then
		error("Roblox answered without a model", 0)
	end
	-- Roblox names it by a GUID.
	model.Name = if type(args.name) == "string" and args.name ~= "" then args.name else "Generated"
	model.Parent = parent
	note({ kind = "created", instance = model, count = #model:GetDescendants() + 1 })
	return function()
		return brief(model)
	end
end

-- ------------------------------------------------------------- reverting

local function sameTags(a: { string }, b: { string }): boolean
	if #a ~= #b then
		return false
	end
	local seen = {}
	for _, tag in a do
		seen[tag] = true
	end
	for _, tag in b do
		if not seen[tag] then
			return false
		end
	end
	return true
end

-- Take one op back, refusing with why when what it touched changed since. A revert runs its ops
-- twice: first with `apply` false, which only checks, reading the place as the ops before it would
-- have left it (`state`), so a refusal changes nothing; then with `apply` true.
local function undo(op: any, state: { parents: { [Instance]: any }, values: { [Instance]: any } }, apply: boolean)
	local instance: Instance = op.instance
	local function parentOf(at: Instance): Instance?
		local parent = state.parents[at]
		if parent == nil then
			return at.Parent
		end
		return if parent == false then nil else parent
	end
	local function inPlace(at: Instance?): boolean
		while at and at ~= game do
			at = parentOf(at)
		end
		return at == game
	end
	local function setParent(parent: Instance?)
		if apply then
			instance.Parent = parent
		else
			state.parents[instance] = if parent then parent else false
		end
	end
	-- The value `key` holds now, as `read` gives it, or as an earlier op would have left it.
	local function now(key: string, read: () -> any): any
		local set = state.values[instance]
		if set and set[key] then
			return set[key].value
		end
		return read()
	end
	local function set(key: string, value: any, write: () -> ())
		if apply then
			write()
		else
			state.values[instance] = state.values[instance] or {}
			state.values[instance][key] = { value = value }
		end
	end

	local kind = op.kind
	if kind == "removed" then
		if parentOf(instance) ~= nil then
			error(`{pathOf(instance)} is back in the place already`, 0)
		elseif not inPlace(op.parent) then
			error(`{pathOf(op.parent)}, where {instance.Name} was, is no longer in the place`, 0)
		end
		changeable(op.parent, true)
		setParent(op.parent)
		return
	end
	if not inPlace(instance) then
		error(`{instance.Name} ({instance.ClassName}) is no longer in the place`, 0)
	end
	local path = pathOf(instance)
	changeable(instance)
	if kind == "created" then
		setParent(nil)
	elseif kind == "moved" then
		if parentOf(instance) ~= op.to then
			error(`{path} moved since`, 0)
		elseif not inPlace(op.from) then
			error(`{pathOf(op.from)}, where {path} came from, is no longer in the place`, 0)
		end
		changeable(op.from, true)
		setParent(op.from)
	elseif kind == "source" then
		if now("source", function()
			return sourceOf(instance)
		end) ~= op.after then
			error(`{path}'s source changed since`, 0)
		end
		set("source", op.before, function()
			writeSource(instance, op.before, op.after)
		end)
	elseif kind == "tags" then
		local tags = now("tags", function()
			return CollectionService:GetTags(instance)
		end)
		if not sameTags(tags, op.after) then
			error(`{path}'s tags changed since`, 0)
		end
		set("tags", op.before, function()
			for _, tag in CollectionService:GetTags(instance) do
				CollectionService:RemoveTag(instance, tag)
			end
			for _, tag in op.before do
				CollectionService:AddTag(instance, tag)
			end
		end)
	elseif kind == "attribute" then
		local value = now(`attribute {op.name}`, function()
			return instance:GetAttribute(op.name)
		end)
		if value ~= op.after then
			error(`{path}'s attribute {op.name} changed since ({encodedText(value)} now)`, 0)
		end
		set(`attribute {op.name}`, op.before, function()
			instance:SetAttribute(op.name, op.before)
		end)
	else
		local value = now(op.name, function()
			return select(2, read(instance, op.name))
		end)
		if value ~= op.after then
			error(`{path}'s {op.name} changed since ({encodedText(value)} now)`, 0)
		end
		set(op.name, op.before, function()
			local target: any = instance
			target[op.name] = op.before
		end)
	end
end

-- The history indexes of the changes `ids` names (their records' ids), newest first, once every op
-- in them checks out; else an error saying why not. Tools.run calls it before a revert's undo step
-- begins: cancelling a step also drops edits made outside one (by Luau), and a refused revert must
-- change nothing.
local function checkedRevert(ids: any): { number }
	if type(ids) ~= "table" or #ids == 0 then
		error("revert needs ids", 0)
	end
	local picked = {}
	for _, id in ids do
		local found = nil
		for index, change in history do
			if change.id == id then
				found = index
			end
		end
		if not found then
			local earlier = type(id) ~= "string" or string.sub(id, 1, #SESSION + 1) ~= SESSION .. ":"
			error(
				if earlier
					then "That change was made before this Studio last started, so it can no longer be reverted"
					else `That change is too old to revert; Studio keeps the last {MAX_HISTORY}, or it was reverted already`,
				0
			)
		end
		table.insert(picked, found)
	end
	table.sort(picked, function(a, b)
		return a > b
	end)
	local state = { parents = {}, values = {} }
	for _, index in picked do
		local ops = history[index].ops
		for at = #ops, 1, -1 do
			undo(ops[at], state, false)
		end
	end
	return picked
end

-- Take back the changes Tools.run checked (`picked`), newest first, as one undo step, so Studio's
-- undo brings them back, except instances a revert put back and script sources, which it does not
-- track.
function handlers.revert(args)
	local picked = args.picked
	local state = { parents = {}, values = {} }
	for _, index in picked do
		local ops = history[index].ops
		for at = #ops, 1, -1 do
			undo(ops[at], state, true)
		end
	end
	for _, index in picked do
		table.remove(history, index)
	end
	return function()
		return { reverted = #picked }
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
	if tool == "revert" then
		args.picked = checkedRevert(args.ids)
	end
	local label = if tool == "revert" then "Hangar revert" else "Hangar MCP"
	local undoStep = if edit and CHANGES[tool] then ChangeHistoryService:TryBeginRecording(label) else nil
	-- A batch is all or nothing only as one undo step, which Studio refuses while it records another.
	if edit and tool == "batch" and not undoStep then
		error("Studio is recording another change (a drag, or another plugin), so this batch could not be one undo step. Try again.", 0)
	end
	openStep = undoStep
	recording = if edit and CHANGES[tool] and tool ~= "revert" then {} else nil
	strict = CHANGES[tool] == true or args.strict == true
	table.clear(ambiguous)
	local ok, result = pcall(handler, args)
	strict = false
	local read = if #ambiguous > 0 then table.clone(ambiguous) else nil
	table.clear(ambiguous)
	local ops = recording
	recording = nil
	openStep = nil
	if undoStep then
		local operation = if ok then Enum.FinishRecordingOperation.Commit else Enum.FinishRecordingOperation.Cancel
		ChangeHistoryService:FinishRecording(undoStep, operation)
	end
	if not ok then
		error(result, 0)
	end
	if type(result) == "function" then
		Sync.flushNow()
		local answer = result()
		if ops and #ops > 0 then
			answer.change = remember(ops)
		end
		answer.ambiguous = read
		return answer
	end
	-- Only on a reply that is an object, never a list.
	if read and type(result) == "table" and result[1] == nil then
		result.ambiguous = read
	end
	return result
end

-- The bridge stopped the tool running now, past its time: undo its change, as a failed one is.
function Tools.cancel()
	strict = false
	recording = nil
	local step = openStep
	openStep = nil
	if step then
		ChangeHistoryService:FinishRecording(step, Enum.FinishRecordingOperation.Cancel)
	end
end

return Tools
