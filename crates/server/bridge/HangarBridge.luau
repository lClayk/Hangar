--!strict
-- SPDX-License-Identifier: MPL-2.0
-- Hangar bridge: Hangar Sync's Studio plugin, for the Hangar app and the standalone hangar-sync
-- CLI alike (both serve the same bridge port protocol), and for Hangar MCP hosting the port itself.
-- This is the plugin's top-level Script; its child ModuleScript Sync applies Hangar Sync
-- (Sync.luau), and Tools runs Hangar MCP's Studio tools (Tools.luau).
--
-- The bridge is dormant until activated, so Studios nobody connected are left alone: no requests,
-- no loops, only a Hangar toolbar button that opens the Hangar Sync widget. The widget's Connect
-- activates the bridge on the port it shows (remembered, 34881 by default) until Disconnect or the
-- Studio closes. A place file Hangar built for a Studio it opens holds a one-time token (an
-- attribute on ServerStorage); the plugin removes it on load and activates once Hangar confirms it.
-- An active Studio remembers so on CoreGui, which is never saved, so a reloaded plugin (an updated
-- bridge) activates again. A playtest's server is active when its Edit Studio was: ServerStorage's
-- HangarActive attribute comes along into the playtest.
--
-- Each answer names its host ("Hangar", "hangar-sync 0.1.0"), the project, its revision and the
-- one this Studio applied while it takes file changes, and `pending` divergence counts after a first
-- match that found Studio and the files apart. The widget shows them; while `pending` is there
-- nothing syncs until the user picks Use files or Keep Studio (POST /resolve).
--
-- Once active, the bridge polls Hangar on a fixed local port without pause. Each poll reports the
-- place, the playtest it runs, the bridge version, the last sync revision applied, and how long
-- this Studio has been idle. An unpublished place (PlaceId 0) is named by its file name, which
-- Studio gives game.Name when it opens the file (see placeName). Hangar holds the poll until it has
-- something for this Studio, or a few seconds.
--
-- In Edit mode the answer can carry `hydrate` (Hangar's synced tree, to match), `owned` (the subtrees
-- Studio owns, for a Studio that opened Hangar's place file) and `sync` (a patch), applied in that
-- order before any command; their outcome goes back with the next poll. With playtest sync on, a
-- playtest's server gets `hydrate` and `sync` too, so file edits reach the running game. In Team
-- Create only one Studio syncs a place: the first to take the lock (an unsaved ObjectValue in
-- ServerStorage naming its user, as Rojo does); the others report who holds it. `writeback` says whether to
-- send this Studio's edits back (two-way sync): Sync watches the synced trees and posts the edits to
-- Hangar's /changes, which writes them to files. A command is one of the actions below; its result
-- goes back with the next poll too. Everything in an answer comes from Hangar's port and is
-- validated before use.
--
-- Hangar MCP's Studio tools (bridge 8) run in the child ModuleScript Tools: the `tool` action, in
-- Edit mode or in a playtest's server.
--
-- In Edit mode it posts what is selected (synced instances by id) whenever the selection changes,
-- and large results (an export for Import place, a render of the viewport) to /upload before
-- answering their command.
--
-- In Edit mode and in a playtest's server it also sends Studio's Output to Hangar in small batches
-- as lines appear. A playtest's server polls too, so Hangar can end the playtest and run Luau there.
-- A playtest's client cannot make HTTP requests, so it sends its Output through a RemoteEvent the
-- server makes, and the server passes it on. Playtests are solo (Play, Run) or multiplayer (a local
-- server and N clients, each a Studio process of its own), all through StudioTestService.
--
-- In a Studio Hangar hides, Studio moves the user's cursor to the hidden game view when a
-- playtest's client starts with mouse lock on. So the playtest's server asks Hangar whether its
-- Studio is hidden, and until it is shown flags each player; the client then keeps an invisible
-- modal button, which frees the mouse.

local AssetService = game:GetService("AssetService")
local CaptureService = game:GetService("CaptureService")
local EncodingService = game:GetService("EncodingService")
local HttpService = game:GetService("HttpService")
local LogService = game:GetService("LogService")
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
local Selection = game:GetService("Selection")
local SerializationService = game:GetService("SerializationService")
local ServerStorage = game:GetService("ServerStorage")
local StudioTestService = game:GetService("StudioTestService")

local Sync = require(script.Sync)
local Tools = require(script.Tools)

local VERSION = 8
-- Hangar's bridge port. A place file Hangar built names its own beside the token (HANGAR_BRIDGE_PORT,
-- so a second Hangar can run beside the installed one).
local DEFAULT_PORT_HANGAR = 34881
local hangarPort = DEFAULT_PORT_HANGAR
local function url(path: string): string
	return `http://localhost:{hangarPort}/{path}`
end
-- Set on each Player in a hidden Studio's playtest; the client then keeps a ScreenGui of this name.
local KEEP_CURSOR_ATTRIBUTE = "HangarKeepCursor"
-- How often a hidden playtest's server asks whether its Studio has been shown.
local HIDDEN_RECHECK_SECONDS = 2
-- How long new Output lines wait to be sent together, and how many wait at most.
local OUTPUT_DELAY = 0.5
local MAX_OUTPUT_LINES = 500
-- Characters sent per line; Hangar keeps no more.
local MAX_OUTPUT_TEXT = 2000
-- The RemoteEvent in ReplicatedStorage a playtest's server makes for its clients' Output.
local OUTPUT_REMOTE = "HangarOutput"
-- The most clients a multiplayer playtest takes, as Studio allows.
local MAX_PLAYERS = 8
local OUTPUT_KINDS = {
	[Enum.MessageType.MessageOutput] = "output",
	[Enum.MessageType.MessageInfo] = "info",
	[Enum.MessageType.MessageWarning] = "warning",
	[Enum.MessageType.MessageError] = "error",
}
-- How long to wait before trying again when Hangar does not answer.
local RETRY_SECONDS = 5
-- The largest poll Hangar accepts, results included.
local MAX_POLL_BYTES = 1024 * 1024
-- The largest batch of edits sent at once; Hangar accepts 32 MB. A larger one goes edit by edit.
local MAX_CHANGES_BYTES = 30 * 1024 * 1024
-- How long a playtest's server waits after answering stop, so the answer reaches Hangar first.
local STOP_DELAY = 0.5
-- The largest upload Hangar accepts (an export); it takes 32 MB.
local MAX_UPLOAD_BYTES = 30 * 1024 * 1024
-- A render's width in pixels: the default, and the most it may be.
local RENDER_WIDTH, MAX_RENDER_WIDTH = 768, 1600
-- How long a viewport capture may take.
local CAPTURE_TIMEOUT = 10
-- How long selection changes wait to be reported together, and how many instances are reported.
local SELECTION_DELAY = 0.25
local MAX_SELECTED = 50
-- Team Create's sync lock in ServerStorage, as Rojo's __Rojo_SessionLock.
local LOCK_NAME = "__Hangar_SyncLock"
-- What Import place reads: these services' children, Workspace's but for Terrain and cameras.
-- StarterPlayer's script folders go apart, as Rojo projects declare them.
local EXPORTED = {
	"Workspace",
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
local PLAYER_FOLDERS = { StarterPlayerScripts = true, StarterCharacterScripts = true }

-- A playtest's copy of the place is named "Game" without the DataModel's attributes, and Rojo
-- renames the DataModel on its first sync. So the file name of a place file Hangar built
-- ("Lobby-1a2b3c4d.rbxl") is kept in this attribute on ServerStorage, which goes into the playtest
-- server along with its attributes.
local PLACE_ATTRIBUTE = "HangarPlace"
-- On ServerStorage: the one-time token in a place file Hangar built, and whether this Studio's
-- bridge is active, which tells a playtest's server to start its own. ACTIVE_ATTRIBUTE also goes
-- on CoreGui (see start).
local TOKEN_ATTRIBUTE = "HangarToken"
local ACTIVE_ATTRIBUTE = "HangarActive"
-- On ServerStorage beside the token, and on CoreGui and ServerStorage while active: Hangar's port.
local PORT_ATTRIBUTE = "HangarPort"

-- A port from an attribute, if it is one. A place file Hangar built holds it as text.
local function portIn(instance: Instance): number?
	local value = instance:GetAttribute(PORT_ATTRIBUTE)
	local port = if type(value) == "string" or type(value) == "number" then tonumber(value) else nil
	return if port and port % 1 == 0 and port > 0 and port < 65536 then port else nil
end

-- Remember a Hangar place file's name while game.Name still is it, right after Studio opens the
-- file. Places the user opened themselves are left untouched.
local function keepPlaceName()
	local built = string.match(game.Name, "%-%x%x%x%x%x%x%x%x%.rbxl$") ~= nil
	if game.PlaceId == 0 and built then
		game:GetService("ServerStorage"):SetAttribute(PLACE_ATTRIBUTE, game.Name)
	end
end

-- The name of an unpublished place, which Hangar matches to a place file's name.
local function placeName(): string?
	if game.PlaceId ~= 0 then
		return nil
	end
	local kept = game:GetService("ServerStorage"):GetAttribute(PLACE_ATTRIBUTE)
	return if type(kept) == "string" then kept else game.Name
end

-- When something last happened in this Studio: a selection, an edit, or a sync. Each poll says how
-- long ago, so Hangar can close a Studio nobody uses. It counts Output itself.
local lastActivity = os.clock()
local function markActive()
	lastActivity = os.clock()
end

-- The playtest this Studio runs, "play", "run" or "multi", and its clients, while StudioTestService
-- runs it.
local playing: string? = nil
local players = 0

-- What the poll reports in its `status` field (bridges before 4 called it `rojo`).
local function status()
	return { bridge = VERSION, playtest = playing, players = if playing then players else nil }
end

-- A value as JSON can carry it; an Instance as its full name, and anything else as its text.
local function encodable(value: any): any
	local kind = type(value)
	if kind == "nil" or kind == "boolean" or kind == "number" or kind == "string" then
		return value
	elseif kind == "table" and pcall(HttpService.JSONEncode, HttpService, value) then
		return value
	end
	return if typeof(value) == "Instance" then value:GetFullName() else tostring(value)
end

-- An error from code run as the HangarLuau ModuleScript, with the code's own line numbers: the
-- module's first line wraps the code.
local function codeLines(message: string): string
	return (
		string.gsub(message, "HangarLuau:(%d+):", function(line)
			return `execute_luau:{(tonumber(line) or 1) - 1}:`
		end)
	)
end

-- Compile agent code. Edit mode has loadstring; a playtest's server does not, so there the code
-- becomes a ModuleScript the plugin writes and requires. A compile error there reaches only the
-- Output, a moment later, so it is looked for there for a few frames.
local function compile(code: string): (...any) -> ...any
	local available, chunk, compileError = pcall(loadstring, code, "=execute_luau")
	if available then
		if not chunk then
			error(compileError, 0)
		end
		return chunk
	end
	local module = Instance.new("ModuleScript")
	module.Name = "HangarLuau"
	module.Source = `return function(...)\n{code}\nend`
	local loaded, result = pcall(require, module)
	module:Destroy()
	if loaded and type(result) == "function" then
		return result
	end
	for _ = 1, 10 do
		local history = LogService:GetLogHistory()
		for index = #history, math.max(1, #history - 20), -1 do
			local entry = history[index]
			if
				entry.messageType == Enum.MessageType.MessageError
				and string.find(entry.message, "HangarLuau:", 1, true)
			then
				error(codeLines(entry.message), 0)
			end
		end
		task.wait()
	end
	error(tostring(result), 0)
end

-- A `require` for agent code in Edit mode that runs ModuleScripts from their Source, each once per
-- run: Studio keeps a module's first result for as long as the plugin runs, so Roblox's `require`
-- would miss edits synced since. Anything else (an asset id) goes to Roblox's.
local function freshRequire(): (any) -> any
	local loaded: { [Instance]: any } = {}
	local LOADING = {}
	local function load(module: any): any
		if typeof(module) ~= "Instance" or not module:IsA("ModuleScript") then
			return require(module)
		end
		if loaded[module] == LOADING then
			error(`{module:GetFullName()} requires itself`, 2)
		elseif loaded[module] ~= nil then
			return loaded[module]
		end
		local chunk, problem = loadstring(module.Source, "=" .. module:GetFullName())
		if not chunk then
			error(problem, 2)
		end
		setfenv(chunk, setmetatable({ script = module, require = load }, { __index = getfenv() }) :: any)
		loaded[module] = LOADING
		local results = table.pack(chunk())
		if results.n ~= 1 then
			loaded[module] = nil
			error(`{module:GetFullName()} did not return exactly one value`, 2)
		end
		loaded[module] = results[1]
		return results[1]
	end
	return load
end

-- Run args.code with plugin permissions. Returns what it printed and returned.
local function luau(args)
	local chunk = compile(args.code)
	local output = {}
	local function capture(prefix: string)
		return function(...)
			local parts = {}
			for index = 1, select("#", ...) do
				parts[index] = tostring((select(index, ...)))
			end
			table.insert(output, prefix .. table.concat(parts, " "))
		end
	end
	local env = setmetatable({ print = capture(""), warn = capture("warning: ") }, { __index = getfenv() })
	if RunService:IsEdit() then
		env.require = freshRequire()
	end
	setfenv(chunk, env :: any)
	local results = table.pack(pcall(chunk))
	if not results[1] then
		local printed = if #output > 0 then "\nOutput:\n" .. table.concat(output, "\n") else ""
		error(codeLines(tostring(results[2])) .. printed, 0)
	end
	local returned = {}
	for index = 2, results.n do
		returned[index - 1] = encodable(results[index])
	end
	-- Its edits to synced instances reach Hangar first, so Hangar can say which files they wrote.
	Sync.flushNow()
	return { success = true, returnValue = if results.n <= 2 then returned[1] else returned, output = output }
end

-- This bridge's id for Hangar, picked when it loads, and the last sync revision it applied since
-- its last hydrate.
local bridgeId = Random.new():NextInteger(1, 2 ^ 31 - 1)
local synced: number? = nil

-- POST `body` as JSON to Hangar's `path`. Returns whether Hangar took it, and why not.
local function post(path: string, body: any): (boolean, string?)
	local encoded, json = pcall(HttpService.JSONEncode, HttpService, body)
	if not encoded then
		return false, tostring(json)
	end
	if #json > MAX_UPLOAD_BYTES then
		return false, `it is too large to send ({#json} bytes)`
	end
	local ok, response = pcall(HttpService.RequestAsync, HttpService, {
		Url = url(path),
		Method = "POST",
		Headers = { ["Content-Type"] = "application/json" },
		Body = json,
	})
	if not ok then
		return false, tostring(response)
	end
	return response.Success, if response.Success then nil else response.StatusMessage
end

-- A container's archivable children (but `skip`) as a base64 binary model; "" for none. Children
-- that cannot be serialized are left out and named in `skipped`.
local function serialized(container: Instance, skip: (Instance) -> boolean, skipped: { string }): string
	local children = {}
	for _, child in container:GetChildren() do
		if child.Archivable and not skip(child) then
			table.insert(children, child)
		end
	end
	if #children == 0 then
		return ""
	end
	local ok, data = pcall(SerializationService.SerializeInstancesAsync, SerializationService, children)
	if not ok then
		-- One at a time, to keep what can be kept.
		local kept = {}
		for _, child in children do
			if pcall(SerializationService.SerializeInstancesAsync, SerializationService, { child }) then
				table.insert(kept, child)
			else
				table.insert(skipped, child:GetFullName())
			end
		end
		if #kept == 0 then
			return ""
		end
		data = SerializationService:SerializeInstancesAsync(kept)
	end
	return buffer.tostring(EncodingService:Base64Encode(data))
end

-- Import place: post the place's containers and their children to Hangar's /upload.
local function export()
	local roots: { any } = {}
	local skipped = {}
	local function never(_: Instance): boolean
		return false
	end
	for _, name in EXPORTED do
		local service = game:FindService(name)
		if service then
			local skip = never
			if name == "Workspace" then
				skip = function(child: Instance): boolean
					return child:IsA("Terrain") or child:IsA("Camera")
				end
			elseif name == "StarterPlayer" then
				skip = function(child: Instance): boolean
					return PLAYER_FOLDERS[child.ClassName] == true
				end
				for _, child in service:GetChildren() do
					if PLAYER_FOLDERS[child.ClassName] then
						table.insert(roots, {
							path = { name, child.ClassName },
							className = child.ClassName,
							children = serialized(child, never, skipped),
						})
					end
				end
			end
			table.insert(roots, { path = { name }, className = service.ClassName, children = serialized(service, skip, skipped) })
		end
	end
	local ok, problem = post(`upload/{bridgeId}`, { roots = roots })
	if not ok then
		error(`Hangar did not take the place: {problem}`, 0)
	end
	return { containers = #roots, skipped = skipped }
end

-- Select the synced instances `args.ids` names, as far as this Studio has them.
local function selectIds(args)
	if type(args.ids) ~= "table" then
		error("select needs ids", 0)
	end
	local found = {}
	for _, id in args.ids do
		local instance = if type(id) == "string" then Sync.get(id) else nil
		if instance then
			table.insert(found, instance)
		end
	end
	if #found == 0 then
		error("This Studio does not have those instances", 0)
	end
	Selection:Set(found)
	return { selected = #found }
end

-- The instance at a path of names from the DataModel ({"Workspace", "Map", "Door"}).
local function instanceAt(path: { any }): Instance
	local at: Instance = game
	for _, name in path do
		local child = if type(name) == "string" then at:FindFirstChild(name) else nil
		if not child then
			error(`No instance at {table.concat(path, "/")}`, 0)
		end
		at = child
	end
	return at
end

-- The viewport as an EditableImage, captured by CaptureService.
local function capture(): EditableImage
	local captured: string? = nil
	CaptureService:CaptureScreenshot(function(contentId: string)
		captured = contentId
	end)
	local started = os.clock()
	while not captured and os.clock() - started < CAPTURE_TIMEOUT do
		task.wait(0.05)
	end
	if not captured then
		error("Studio did not capture its viewport", 0)
	end
	return AssetService:CreateEditableImageAsync(Content.fromUri(captured))
end

-- Render what Studio's camera sees: with args.path, framed on that part or model from the front and
-- above, without the selection outline; the camera and selection come back after. Posts the
-- image, args.width wide, to /upload as base64 RGBA.
local function render(args)
	local target = if type(args.path) == "table" then instanceAt(args.path) else nil
	local camera = workspace.CurrentCamera
	local saved, selected = camera.CFrame, Selection:Get()
	local savedFocus = camera.Focus
	if target then
		local frame: CFrame, size: Vector3
		if target:IsA("Model") then
			frame, size = target:GetBoundingBox()
		elseif target:IsA("BasePart") then
			frame, size = target.CFrame, target.Size
		else
			error(`Render frames a part or a model; {target:GetFullName()} is a {target.ClassName}`, 0)
		end
		local distance = (size.Magnitude / 2) / math.sin(math.rad(camera.FieldOfView / 2))
		local direction = frame:VectorToWorldSpace(Vector3.new(0.6, 0.5, -1)).Unit
		camera.CFrame = CFrame.lookAt(frame.Position + direction * distance, frame.Position)
		camera.Focus = CFrame.new(frame.Position)
		Selection:Set({})
		task.wait(0.2)
	end
	local ok, image = pcall(capture)
	if target then
		camera.CFrame, camera.Focus = saved, savedFocus
		Selection:Set(selected)
	end
	if not ok then
		error(image, 0)
	end
	local wanted = if type(args.width) == "number" then args.width else RENDER_WIDTH
	local scale = math.min(1, math.clamp(math.floor(wanted), 16, MAX_RENDER_WIDTH) / image.Size.X)
	local size = Vector2.new(math.max(1, math.floor(image.Size.X * scale)), math.max(1, math.floor(image.Size.Y * scale)))
	local scaled = AssetService:CreateEditableImage({ Size = size })
	scaled:DrawImageTransformed(Vector2.zero, Vector2.new(scale, scale), 0, image, {
		CombineType = Enum.ImageCombineType.Overwrite,
		PivotPoint = Vector2.zero,
	})
	image:Destroy()
	local pixels = scaled:ReadPixelsBuffer(Vector2.zero, size)
	scaled:Destroy()
	local rgba = buffer.tostring(EncodingService:Base64Encode(pixels))
	local posted, problem = post(`upload/{bridgeId}`, { width = size.X, height = size.Y, rgba = rgba })
	if not posted then
		error(`Hangar did not take the render: {problem}`, 0)
	end
	return { width = size.X, height = size.Y }
end

-- Report what is selected to Hangar: synced instances by id, others by their path.
local selectionScheduled = false
local function reportSelection()
	selectionScheduled = false
	local ids, others = {}, {}
	for index, instance in Selection:Get() do
		if index > MAX_SELECTED then
			break
		end
		local id = Sync.idOf(instance)
		if id then
			table.insert(ids, id)
		else
			table.insert(others, (string.gsub(instance:GetFullName(), "%.", "/")))
		end
	end
	post(`selection/{bridgeId}`, { ids = ids, others = others })
end
local function selectionChanged()
	if not selectionScheduled then
		selectionScheduled = true
		task.delay(SELECTION_DELAY, reportSelection)
	end
end

-- Team Create: take or keep the sync lock. Returns the name of the user whose Studio holds it,
-- when that is another Studio; nil when this one syncs (alone, or holding the lock).
local function syncLock(): string?
	local me = Players.LocalPlayer
	if not me or #Players:GetPlayers() == 0 then
		return nil
	end
	local lock = ServerStorage:FindFirstChild(LOCK_NAME)
	if lock and not lock:IsA("ObjectValue") then
		return nil
	end
	local holder = if lock then (lock :: ObjectValue).Value else nil
	if holder and holder ~= me and holder.Parent == Players then
		return holder.Name
	end
	if not lock then
		local created = Instance.new("ObjectValue")
		created.Name = LOCK_NAME
		created.Archivable = false
		created.Parent = ServerStorage
		lock = created
	end
	(lock :: ObjectValue).Value = me
	return nil
end

-- Let the sync lock go, if this Studio holds it.
local function releaseLock()
	local lock = ServerStorage:FindFirstChild(LOCK_NAME)
	if lock and lock:IsA("ObjectValue") and lock.Value == Players.LocalPlayer then
		lock:Destroy()
	end
end

-- What Hangar can ask of the Edit-mode bridge.
local actions = {
	status = status,
	luau = luau,
	-- Hangar MCP's Studio tools (Tools.luau).
	tool = Tools.run,
	export = export,
	select = selectIds,
	render = render,
	-- Settle where this Studio and the files disagree, for the files or for Studio (Sync.resolve).
	resolve = Sync.resolve,
	-- Start a playtest: args.mode "play" (solo, with a player), "run" (the server only) or "multi"
	-- (a server and args.players clients). Returns once it is underway; the playtest's own bridge
	-- ends it.
	playtest = function(args)
		if args.mode ~= "play" and args.mode ~= "run" and args.mode ~= "multi" then
			error("mode must be play, run or multi", 0)
		end
		local count = if args.mode == "multi" then args.players elseif args.mode == "run" then 0 else 1
		if type(count) ~= "number" or count % 1 ~= 0 or count < 0 or count > MAX_PLAYERS then
			error(`players must be a whole number from 1 to {MAX_PLAYERS}`, 0)
		end
		if playing then
			error(`A playtest is already running ({playing})`, 0)
		end
		playing, players = args.mode, count
		markActive()
		task.spawn(function()
			local ok, problem = pcall(function()
				if args.mode == "play" then
					StudioTestService:ExecutePlayModeAsync({})
				elseif args.mode == "run" then
					StudioTestService:ExecuteRunModeAsync({})
				else
					StudioTestService:ExecuteMultiplayerTestAsync(count, {})
				end
			end)
			playing, players = nil, 0
			markActive()
			if not ok then
				warn(`Hangar could not run the playtest: {problem}`)
			end
		end)
		return { started = args.mode }
	end,
}

-- What Hangar can ask of a playtest server's bridge.
local serverActions = {
	luau = luau,
	tool = Tools.run,
	-- End this playtest, after the answer is on its way.
	stop = function()
		task.delay(STOP_DELAY, function()
			StudioTestService:EndTest({})
		end)
		return { stopping = true }
	end,
}

-- Run one command from Hangar; the result travels with the next poll.
local function run(handlers, command)
	local handler = handlers[command.action]
	if not handler then
		return { id = command.id, ok = false, value = `Unknown Hangar bridge action: {command.action}` }
	end
	local ok, value = pcall(handler, if type(command.args) == "table" then command.args else {})
	return { id = command.id, ok = ok, value = if ok then value else tostring(value) }
end

-- Whether the bridge is still loaded; the poll loop ends when it unloads.
local loaded = true
-- Counts connections; a poll loop ends when Disconnect starts a new one.
local session = 0
-- Shows a poll's answer (nil: the host did not answer) in the widget, set up once it exists, with
-- who holds the Team Create sync lock.
local showAnswer: (body: any?, lockedBy: string?) -> () = function() end

-- Post a batch of this Studio's edits to Hangar and answer its reply: new ids for what was renamed,
-- moved and added, and what was not written. A batch too large to send goes edit by edit.
local function sendChanges(changes: { any }): any?
	local encoded, json = pcall(HttpService.JSONEncode, HttpService, { synced = synced, changes = changes })
	if not encoded or #json > MAX_CHANGES_BYTES then
		if #changes == 1 then
			warn("Hangar could not take an edit: it is too large to send")
			return nil
		end
		local merged = { remap = {}, adopted = {}, skipped = {} }
		for index, change in changes do
			local reply = sendChanges({ change })
			if type(reply) == "table" then
				for _, pair in reply.remap or {} do
					table.insert(merged.remap, pair)
				end
				for _, entry in reply.adopted or {} do
					table.insert(merged.adopted, { change = index, ids = entry.ids })
				end
				for _, line in reply.skipped or {} do
					table.insert(merged.skipped, line)
				end
			end
		end
		return merged
	end
	local ok, response = pcall(HttpService.RequestAsync, HttpService, {
		Url = url(`changes/{bridgeId}`),
		Method = "POST",
		Headers = { ["Content-Type"] = "application/json" },
		Body = json,
	})
	if not ok or not response.Success then
		warn(`Hangar did not take this Studio's edits: {if ok then response.StatusMessage else response}`)
		return nil
	end
	local decoded, reply = pcall(HttpService.JSONDecode, HttpService, response.Body)
	return if decoded then reply else nil
end

-- Poll until the plugin unloads. In Edit mode, apply the hydrate and sync an answer carries before
-- its command, and report how they went with the next poll: `hydrated` once, `syncError` once,
-- and `synced` (the last revision applied since the last hydrate) every time.
local function poll(context: string, mine: number)
	local edit = context == "edit"
	-- A playtest's server applies file changes too, when Hangar sends them (playtest sync).
	local syncing = edit or context == "server"
	local result = nil
	local syncError: string? = nil
	local hydrated: Sync.Counts? = nil
	local diverged: Sync.Diverged? = nil
	while loaded and session == mine do
		local started = os.clock()
		local report = {
			context = context,
			placeId = game.PlaceId,
			placeName = placeName(),
			status = status(),
			result = result,
			idle = math.floor(os.clock() - lastActivity),
			synced = synced,
			syncError = syncError,
			hydrated = hydrated,
			diverged = diverged,
			gameId = game.GameId,
			lockedBy = if edit then syncLock() else nil,
		}
		local encoded, json = pcall(HttpService.JSONEncode, HttpService, report)
		if result and (not encoded or #json > MAX_POLL_BYTES) then
			local problem = if encoded
				then `The result is too large to send ({#json} bytes). Return less.`
				else `The result could not be sent: {json}`
			report.result = { id = result.id, ok = false, value = problem }
			json = HttpService:JSONEncode(report)
		end
		local ok, response = pcall(HttpService.RequestAsync, HttpService, {
			Url = url(`bridge/{bridgeId}`),
			Method = "POST",
			Headers = { ["Content-Type"] = "application/json" },
			Body = json,
		})
		local body = nil
		if session ~= mine then
			break -- disconnected while the poll was held
		end
		if ok and response.Success then
			local decoded, value = pcall(HttpService.JSONDecode, HttpService, response.Body)
			body = if decoded and type(value) == "table" then value else nil
			-- Delivered; a failed poll sends them again.
			result, syncError, hydrated, diverged = nil, nil, nil, nil
		end
		if syncing and body and body.hydrate ~= nil then
			local matched, counts, found = pcall(Sync.hydrate, body.hydrate)
			if matched then
				-- A new map: revisions applied before it belong to an earlier tree.
				hydrated, synced, diverged = counts, nil, found
			else
				syncError = `Hydrate failed: {counts}`
			end
		end
		if edit and body and body.owned ~= nil then
			Sync.setOwned(body.owned)
		end
		if syncing and body and body.sync ~= nil then
			local applied, revision = pcall(Sync.apply, body.sync)
			if applied then
				synced = revision
			else
				syncError = tostring(revision)
			end
		end
		if edit and body and body.writeback == true and Sync.ready() then
			Sync.watch(sendChanges)
		elseif edit and body and body.writeback == false then
			Sync.unwatch()
		end
		if edit then
			showAnswer(body, report.lockedBy)
			-- Only a host that syncs this Studio makes its synced instances the files'.
			Tools.setHostSyncs(body ~= nil and body.revision ~= nil)
		end
		if body and type(body.command) == "table" then
			result = run(if edit then actions else serverActions, body.command)
		elseif body == nil or (os.clock() - started < 1 and body.sync == nil and body.hydrate == nil) then
			-- Hangar is not running, or did not hold the poll.
			task.wait(RETRY_SECONDS)
		end
	end
end

-- At most MAX_OUTPUT_TEXT characters of `text`, cut at a character boundary: half a UTF-8 character
-- would make the whole batch fail to encode.
local function clip(text: string): string
	local cut = utf8.offset(text, MAX_OUTPUT_TEXT + 1)
	return if cut then string.sub(text, 1, cut - 1) else text
end

-- Collect this DataModel's Output: what it logged before the plugin loaded, then each new line,
-- handed to `deliver` in batches every OUTPUT_DELAY. Nothing is sent while the Output is quiet.
local function collectOutput(label: string, deliver: ({ any }) -> ()): RBXScriptConnection
	local pending = {}
	local scheduled = false
	local function send()
		scheduled = false
		local lines = pending
		pending = {}
		deliver(lines)
	end
	local function add(text: string, messageType: Enum.MessageType)
		if #pending >= MAX_OUTPUT_LINES then
			table.remove(pending, 1)
		end
		table.insert(pending, { text = clip(text), kind = OUTPUT_KINDS[messageType] or "output" })
		if not scheduled then
			scheduled = true
			task.delay(OUTPUT_DELAY, send)
		end
	end
	add(`{label} started`, Enum.MessageType.MessageInfo)
	-- Only as much history as fits beside that first line.
	local history = LogService:GetLogHistory()
	for index = math.max(1, #history - MAX_OUTPUT_LINES + 2), #history do
		add(history[index].message, history[index].messageType)
	end
	return LogService.MessageOut:Connect(add)
end

-- Send lines of Output from `context` ("edit", "server" or "client") to Hangar.
local function postOutput(context: string, lines: { any })
	local ok, json = pcall(HttpService.JSONEncode, HttpService, {
		placeId = game.PlaceId,
		placeName = placeName(),
		context = context,
		lines = lines,
	})
	if ok then
		pcall(HttpService.RequestAsync, HttpService, {
			Url = url("output"),
			Method = "POST",
			Headers = { ["Content-Type"] = "application/json" },
			Body = json,
		})
	end
end

-- Send this DataModel's Output to Hangar.
local function forwardOutput(context: string): RBXScriptConnection
	return collectOutput(context, function(lines)
		postOutput(context, lines)
	end)
end

-- In a playtest's server: take its clients' Output through a RemoteEvent and pass it on, each
-- line checked and marked with its player's name. Anything in the game can fire it, so it is
-- treated as untrusted.
local function relayClientOutput()
	local kinds = {}
	for _, kind in OUTPUT_KINDS do
		kinds[kind] = true
	end
	local remote = Instance.new("RemoteEvent")
	remote.Name = OUTPUT_REMOTE
	remote.Archivable = false
	remote.OnServerEvent:Connect(function(player: Player, lines: any)
		if type(lines) ~= "table" then
			return
		end
		local checked = {}
		for _, line in ipairs(lines) do
			if #checked >= MAX_OUTPUT_LINES then
				break
			end
			if type(line) == "table" and type(line.text) == "string" and kinds[line.kind] then
				table.insert(checked, { text = clip(`[{player.Name}] {line.text}`), kind = line.kind })
			end
		end
		if #checked > 0 then
			postOutput("client", checked)
		end
	end)
	remote.Parent = game:GetService("ReplicatedStorage")
end

-- In a playtest's client: once an active playtest's server offers its RemoteEvent, send this
-- client's Output through it. Waits on ReplicatedStorage without polling.
local function forwardClientOutput()
	local storage = game:GetService("ReplicatedStorage")
	local added: RBXScriptConnection? = nil
	local function found(child: Instance)
		if added == nil or child.Name ~= OUTPUT_REMOTE or not child:IsA("RemoteEvent") then
			return
		end
		added:Disconnect()
		added = nil
		local remote = child :: RemoteEvent
		collectOutput("client", function(lines)
			remote:FireServer(lines)
		end)
	end
	added = storage.ChildAdded:Connect(found)
	local existing = storage:FindFirstChild(OUTPUT_REMOTE)
	if existing then
		found(existing)
	end
end

-- Whether Hangar says to keep the user's cursor: this Studio's window is hidden. nil when it does
-- not answer.
local function keepCursor(): boolean?
	local ok, response = pcall(HttpService.RequestAsync, HttpService, { Url = url("keep-cursor"), Method = "GET" })
	if not ok or not response.Success then
		return nil
	end
	local decoded, reply = pcall(HttpService.JSONDecode, HttpService, response.Body)
	return decoded and type(reply) == "table" and reply.keep == true
end

-- An invisible modal button: while it is in PlayerGui and enabled, Roblox keeps the mouse free.
local function modalGui(): ScreenGui
	local button = Instance.new("TextButton")
	button.Size = UDim2.fromOffset(0, 0)
	button.BackgroundTransparency = 1
	button.Text = ""
	button.AutoButtonColor = false
	button.Selectable = false
	button.Modal = true
	local screen = Instance.new("ScreenGui")
	screen.Name = KEEP_CURSOR_ATTRIBUTE
	screen.ResetOnSpawn = false
	button.Parent = screen
	return screen
end

-- In a playtest's server: while Hangar says to keep the cursor, flag each player. Asked again every
-- few seconds only while flagged; once the window is shown, the flags go.
local function keepCursorWhileHidden()
	if keepCursor() ~= true then
		return
	end
	local playerService = game:GetService("Players")
	local function flag(player: Player)
		player:SetAttribute(KEEP_CURSOR_ATTRIBUTE, true)
	end
	local added = playerService.PlayerAdded:Connect(flag)
	for _, player in playerService:GetPlayers() do
		flag(player)
	end
	while loaded and keepCursor() ~= false do
		task.wait(HIDDEN_RECHECK_SECONDS)
	end
	added:Disconnect()
	for _, player in playerService:GetPlayers() do
		player:SetAttribute(KEEP_CURSOR_ATTRIBUTE, nil)
	end
end

-- In a playtest's client: while the local player is flagged, keep the modal button in PlayerGui, so
-- mouse lock never starts. A removed button is made again and a disabled one enabled.
local function freeMouseWhileFlagged()
	local playerService = game:GetService("Players")
	local player = playerService.LocalPlayer or playerService:GetPropertyChangedSignal("LocalPlayer"):Wait()
	local playerGui = player:WaitForChild("PlayerGui")
	local gui: ScreenGui? = nil
	local function update()
		local keep = player:GetAttribute(KEEP_CURSOR_ATTRIBUTE) == true
		if keep and not gui then
			local screen = modalGui()
			gui = screen
			screen:GetPropertyChangedSignal("Enabled"):Connect(function()
				screen.Enabled = true
			end)
			screen.AncestryChanged:Connect(function()
				if gui == screen and screen.Parent ~= playerGui then
					gui = nil
					task.defer(update)
				end
			end)
			screen.Parent = playerGui
		elseif not keep and gui then
			local screen = gui
			gui = nil
			screen:Destroy()
		end
	end
	player:GetAttributeChangedSignal(KEEP_CURSOR_ATTRIBUTE):Connect(update)
	update()
end

-- Take the one-time token out of a place file Hangar built, so it is never saved or published.
local function takeToken(): string?
	local storage = game:GetService("ServerStorage")
	local token = storage:GetAttribute(TOKEN_ATTRIBUTE)
	if token == nil then
		return nil
	end
	storage:SetAttribute(TOKEN_ATTRIBUTE, nil)
	return if type(token) == "string" then token else nil
end

-- POST `body` to Hangar's `path` and answer its JSON reply, or nil when there is none.
local function ask(path: string, body: any): { [string]: any }?
	local ok, response = pcall(HttpService.RequestAsync, HttpService, {
		Url = url(path),
		Method = "POST",
		Headers = { ["Content-Type"] = "application/json" },
		Body = HttpService:JSONEncode(body),
	})
	if not ok or not response.Success then
		return nil
	end
	local decoded, reply = pcall(HttpService.JSONDecode, HttpService, response.Body)
	return if decoded and type(reply) == "table" then reply else nil
end

-- Whether Hangar confirms it opened this Studio with `token`. Hangar accepts each token once.
local function confirmed(token: string): boolean
	local reply = ask("activate", { token = token })
	return reply ~= nil and reply.ok == true
end

-- Connections to drop when the plugin unloads.
local connections: { RBXScriptConnection } = {}

-- Start an active bridge in Edit mode: take the place's sync ids, then poll and forward Output.
local function startEdit()
	keepPlaceName()
	Sync.collect()
	local history = game:GetService("ChangeHistoryService")
	table.insert(connections, forwardOutput("edit"))
	table.insert(connections, Selection.SelectionChanged:Connect(markActive))
	table.insert(connections, Selection.SelectionChanged:Connect(selectionChanged))
	table.insert(connections, history.OnRecordingFinished:Connect(markActive))
	table.insert(connections, history.OnUndo:Connect(markActive))
	table.insert(connections, history.OnRedo:Connect(markActive))
	task.spawn(poll, "edit", session)
end

-- Start an active playtest's server: relay its clients' Output, poll, and in a hidden Studio keep
-- the user's cursor where it is.
local function startServer()
	relayClientOutput()
	table.insert(connections, forwardOutput("server"))
	task.spawn(keepCursorWhileHidden)
	task.spawn(poll, "server", session)
end

plugin.Unloading:Connect(function()
	loaded = false
	Sync.unwatch()
	if RunService:IsEdit() then
		pcall(releaseLock)
	end
	for _, connection in connections do
		connection:Disconnect()
	end
end)

local storage = game:GetService("ServerStorage")
if not RunService:IsEdit() then
	if RunService:IsServer() then
		if storage:GetAttribute(ACTIVE_ATTRIBUTE) == true then
			hangarPort = portIn(storage) or DEFAULT_PORT_HANGAR
			startServer()
		end
	else
		-- Only listens for what an active playtest's server offers; no requests.
		task.spawn(freeMouseWhileFlagged)
		task.spawn(forwardClientOutput)
	end
	return
end

local stamped = portIn(storage)
local token = takeToken()
local coreGui = game:GetService("CoreGui")
local remembered = coreGui:GetAttribute(ACTIVE_ATTRIBUTE) == true
-- Left by an active Studio whose place was saved; this one is not active yet.
if not remembered and storage:GetAttribute(ACTIVE_ATTRIBUTE) ~= nil then
	storage:SetAttribute(ACTIVE_ATTRIBUTE, nil)
end
if storage:GetAttribute(PORT_ATTRIBUTE) ~= nil then
	storage:SetAttribute(PORT_ATTRIBUTE, nil)
end
hangarPort = if remembered
	then portIn(coreGui) or DEFAULT_PORT_HANGAR
	elseif token and stamped then stamped
	else DEFAULT_PORT_HANGAR
-- The port the widget connects to, remembered between Studio sessions.
local PORT_SETTING = "HangarPort"
local function savedPort(): number
	local value = plugin:GetSetting(PORT_SETTING)
	local valid = type(value) == "number" and value >= 1 and value <= 65535 and value % 1 == 0
	return if valid then value else DEFAULT_PORT_HANGAR
end

local active = false
-- The last poll's answer (nil until the host answers), who holds the Team Create sync lock, and
-- whether a Use files / Keep Studio choice is on its way.
local answer: { [string]: any }? = nil
local lockedBy: string? = nil
local choosing = false

-- The Hangar Sync widget: Connect with a port, or the connection with Disconnect. Static: it
-- changes only when something it shows does.
local BLACK, WHITE, DIM, FIELD =
	Color3.new(0, 0, 0), Color3.new(1, 1, 1), Color3.fromRGB(150, 150, 150), Color3.fromRGB(38, 38, 38)
local REGULAR = Font.new("rbxasset://fonts/families/BuilderSans.json")
local BOLD = Font.new("rbxasset://fonts/families/BuilderSans.json", Enum.FontWeight.Bold)

local widget = plugin:CreateDockWidgetPluginGuiAsync(
	"HangarSync",
	DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Float, false, false, 300, 170, 240, 140)
)
widget.Title = "Hangar Sync"
widget.ZIndexBehavior = Enum.ZIndexBehavior.Sibling

local root = Instance.new("Frame")
root.Size = UDim2.fromScale(1, 1)
root.BackgroundColor3 = BLACK
root.BorderSizePixel = 0
root.Parent = widget
local padding = Instance.new("UIPadding")
padding.PaddingTop, padding.PaddingBottom = UDim.new(0, 12), UDim.new(0, 12)
padding.PaddingLeft, padding.PaddingRight = UDim.new(0, 12), UDim.new(0, 12)
padding.Parent = root
local list = Instance.new("UIListLayout")
list.Padding = UDim.new(0, 8)
list.SortOrder = Enum.SortOrder.LayoutOrder
list.Parent = root

local function text(class: "TextLabel" | "TextBox" | "TextButton", parent: Instance, font: Font, size: number): any
	local item = Instance.new(class) :: any
	item.BackgroundTransparency = 1
	item.BorderSizePixel = 0
	item.FontFace = font
	item.TextSize = size
	item.TextColor3 = WHITE
	item.Parent = parent
	return item
end

local function line(order: number, font: Font, size: number, color: Color3): TextLabel
	local label = text("TextLabel", root, font, size)
	label.LayoutOrder = order
	label.Size = UDim2.new(1, 0, 0, 0)
	label.AutomaticSize = Enum.AutomaticSize.Y
	label.TextColor3 = color
	label.TextXAlignment = Enum.TextXAlignment.Left
	label.TextWrapped = true
	return label
end

local function row(order: number): Frame
	local frame = Instance.new("Frame")
	frame.LayoutOrder = order
	frame.Size = UDim2.new(1, 0, 0, 28)
	frame.BackgroundTransparency = 1
	frame.Parent = root
	local layout = Instance.new("UIListLayout")
	layout.FillDirection = Enum.FillDirection.Horizontal
	layout.VerticalAlignment = Enum.VerticalAlignment.Center
	layout.Padding = UDim.new(0, 8)
	layout.SortOrder = Enum.SortOrder.LayoutOrder
	layout.Parent = frame
	return frame
end

local title = line(1, BOLD, 18, WHITE)
local detail = line(2, REGULAR, 14, DIM)

local portRow = row(3)
local portLabel = text("TextLabel", portRow, REGULAR, 14)
portLabel.Size = UDim2.new(0, 32, 1, 0)
portLabel.Text = "Port"
portLabel.TextXAlignment = Enum.TextXAlignment.Left
local portBox: TextBox = text("TextBox", portRow, REGULAR, 14)
portBox.Size = UDim2.new(0, 80, 1, 0)
portBox.BackgroundTransparency = 0
portBox.BackgroundColor3 = FIELD
portBox.ClearTextOnFocus = false

local buttons = row(4)
local function button(label: string, order: number): TextButton
	local item: TextButton = text("TextButton", buttons, BOLD, 14)
	item.LayoutOrder = order
	item.Size = UDim2.fromScale(0, 1)
	item.AutomaticSize = Enum.AutomaticSize.X
	item.BackgroundTransparency = 0
	item.BackgroundColor3 = FIELD
	item.AutoButtonColor = true
	item.Text = label
	local inset = Instance.new("UIPadding")
	inset.PaddingLeft, inset.PaddingRight = UDim.new(0, 12), UDim.new(0, 12)
	inset.Parent = item
	return item
end
local connectButton = button("Connect", 1)
local filesButton = button("Use files", 2)
local studioButton = button("Keep Studio", 3)
local disconnectButton = button("Disconnect", 4)

local function count(value: any): number
	return if type(value) == "number" then value else 0
end

local function refresh()
	local pending = if active and answer and type(answer.pending) == "table" then answer.pending else nil
	portRow.Visible = not active
	connectButton.Visible = not active
	disconnectButton.Visible = active
	filesButton.Visible = pending ~= nil and not choosing
	studioButton.Visible = pending ~= nil and not choosing
	if not active then
		title.Text = "Not connected"
		detail.Text = "Run hangar-sync serve in a project folder, or open Hangar, then Connect."
		return
	end
	if answer == nil then
		title.Text = "Connecting"
		detail.Text = `Nothing answers on port {hangarPort} yet. Trying again every few seconds.`
		return
	end
	local host = if type(answer.host) == "string" then answer.host else "Hangar"
	local project = if type(answer.project) == "string" then answer.project else nil
	local revision = if type(answer.revision) == "number" then answer.revision else nil
	local applied = if type(answer.applied) == "number" then answer.applied else synced
	local state
	if pending and choosing then
		state = "Applying your choice."
	elseif pending then
		state = `Studio and the files differ: {count(pending.differs)} changed, {count(pending.filesOnly)} only in files, {count(
			pending.studioOnly
		)} only in Studio. Nothing changes until you pick.`
	elseif lockedBy then
		state = `Team Create: {lockedBy} syncs this place, so this Studio does not.`
	elseif revision and applied == revision then
		state = `Synced at revision {revision}`
	elseif revision then
		state = `Syncing to revision {revision}`
	elseif project then
		state = "Studio tools only, no file sync"
	else
		state = "This place is not one this host serves"
	end
	title.Text = project or "No project"
	detail.Text = `{host} on port {hangarPort}\n{state}`
end

showAnswer = function(body: any?, locked: string?)
	answer, lockedBy = body, locked
	refresh()
end

local function activate()
	if active then
		return
	end
	active, answer = true, nil
	session += 1
	coreGui:SetAttribute(ACTIVE_ATTRIBUTE, true)
	storage:SetAttribute(ACTIVE_ATTRIBUTE, true)
	-- So a reloaded plugin and a playtest's server reach the same host.
	local custom = if hangarPort ~= DEFAULT_PORT_HANGAR then hangarPort else nil
	coreGui:SetAttribute(PORT_ATTRIBUTE, custom)
	storage:SetAttribute(PORT_ATTRIBUTE, custom)
	startEdit()
	refresh()
end

-- Stop polling and syncing, and tell the host this Studio left.
local function disconnect()
	if not active then
		return
	end
	active, answer, lockedBy, choosing = false, nil, nil, false
	session += 1
	Sync.unwatch()
	pcall(releaseLock)
	for _, connection in connections do
		connection:Disconnect()
	end
	table.clear(connections)
	synced = nil
	for _, holder in { coreGui, storage } do
		holder:SetAttribute(ACTIVE_ATTRIBUTE, nil)
		holder:SetAttribute(PORT_ATTRIBUTE, nil)
	end
	task.spawn(ask, `disconnect/{bridgeId}`, {})
	refresh()
end

-- Settle every divergence the first match found, for the files or for Studio. The host answers
-- once Studio has applied it; until then nothing else syncs.
local function choose(keep: string)
	choosing = true
	refresh()
	local mine = session
	task.spawn(function()
		local reply = ask(`resolve/{bridgeId}`, { keep = keep })
		if session ~= mine then
			return
		end
		choosing = false
		if not reply or reply.ok ~= true then
			warn(`Hangar Sync could not apply your choice: {if reply then reply.message else "no answer"}`)
		end
		refresh()
	end)
end

connectButton.Activated:Connect(function()
	local port = tonumber(portBox.Text)
	if not port or port % 1 ~= 0 or port < 1 or port > 65535 then
		detail.Text = "The port is a whole number from 1 to 65535."
		return
	end
	plugin:SetSetting(PORT_SETTING, port)
	hangarPort = port
	activate()
end)
disconnectButton.Activated:Connect(disconnect)
filesButton.Activated:Connect(function()
	choose("files")
end)
studioButton.Activated:Connect(function()
	choose("studio")
end)

local toolbarButton = plugin:CreateToolbar("Hangar"):CreateButton("Hangar", "Show Hangar Sync", "")
toolbarButton.ClickableWhenViewportHidden = true
toolbarButton:SetActive(widget.Enabled)
toolbarButton.Click:Connect(function()
	widget.Enabled = not widget.Enabled
end)
widget:GetPropertyChangedSignal("Enabled"):Connect(function()
	toolbarButton:SetActive(widget.Enabled)
end)

if remembered or (token and confirmed(token)) then
	activate()
else
	hangarPort = savedPort()
end
portBox.Text = tostring(hangarPort)
refresh()
