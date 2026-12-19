--!strict
-- SPDX-License-Identifier: MPL-2.0
-- Hangar bridge: Hangar Sync's Studio plugin, for the Hangar app and the standalone hangar-sync
-- CLI alike (both serve the same bridge port protocol), and for Hangar MCP hosting the port itself.
-- This is the plugin's top-level Script; its child ModuleScripts are Sync, which applies Hangar
-- Sync (Sync.luau), Tools, which runs Hangar MCP's Studio tools (Tools.luau), and Widget, which
-- draws the Hangar Sync widget (Widget.luau).
--
-- An Edit Studio asks the port once as it loads whether to connect (POST /serves). The Hangar app
-- connects every Studio, for its Studio tools, so agents reach a Studio whether or not its place
-- syncs: sync itself runs only for a place whose sync is on, and connecting never starts it. While
-- nothing answers (Hangar is not running) it asks again, further apart each time (up to
-- MAX_RETRY_SECONDS), so the Studio connects once Hangar starts. hangar-sync and Hangar MCP's own
-- host say no: there the widget's Connect activates the bridge on the port it shows (remembered,
-- 34881 by default). Disconnect holds until the Studio closes, a reloaded plugin included.
-- A place file Hangar built for a Studio it opens holds a one-time token (an
-- attribute on ServerStorage); the plugin removes it on load and activates once Hangar confirms it.
-- An active Studio remembers so on CoreGui, which is never saved, so a reloaded plugin (an updated
-- bridge) activates again. A playtest's server is active when its Edit Studio is: it asks the port
-- (POST /serves, context server), which knows the Edit bridges connected there, so nothing about it
-- is written into the place, where a save or publish would keep it. A playtest's client never makes
-- requests.
--
-- Each answer names its host ("Hangar", "hangar-sync 0.1.0"), the project, its revision and the
-- one this Studio applied while it takes file changes, and `pending` divergence counts after a first
-- match that found Studio and the files apart. The widget shows them; while `pending` is there
-- nothing syncs until the user picks Use files or Keep Studio (POST /resolve).
--
-- Once active, the bridge polls Hangar on a fixed local port without pause, backing off the same
-- way while Hangar does not answer. Each poll reports the
-- place, the playtest it runs, the bridge version, the last sync revision applied, and how long
-- this Studio has been idle. An unpublished place (PlaceId 0) is named by its file name, which
-- Studio gives game.Name when it opens the file (see placeName). Hangar holds the poll until it has
-- something for this Studio, or 50 seconds; when what the poll reports changes (a playtest ends, Rojo
-- connects, a player joins), the bridge asks Hangar to end the held poll at once (see wake), so an
-- idle Studio wakes itself and Hangar about once a minute.
--
-- In Edit mode the answer can carry `hydrate` (Hangar's synced tree, to match, with `hydrateKeys`,
-- what its nodes' states cover; see Sync.hydrate), `owned` (the subtrees
-- Studio owns, for a Studio that opened Hangar's place file) and `sync` (a patch), applied in that
-- order before any command; their outcome goes back with the next poll. With playtest sync on, a
-- playtest's server gets `hydrate` and `sync` too, so file edits reach the running game. In Team
-- Create only one Studio syncs a place: the first to take the lock (an unsaved ObjectValue in
-- ServerStorage naming its user, as Rojo does); the others report who holds it. `writeback` says whether to
-- send this Studio's edits back (two-way sync): Sync watches the synced trees and posts the edits to
-- Hangar's /changes, which writes them to files; while it is off, Sync only notes them, so closing a
-- lane never loses them. A command is one of the actions below; its result
-- goes back with the next poll too. Everything in an answer comes from Hangar's port and is
-- validated before use.
--
-- With HangarRojo in the Rojo plugin (HangarRojo.luau), an answer's `rojo` names the Rojo server to
-- connect Rojo to (bridge 13), passed on through attributes on a Folder in CoreGui; each poll reports
-- where Rojo stands. The actions `rojo`, `capture` and `restore` (bridge 15) ask HangarRojo for
-- something, read synced instances for a pull, and put a backup back; copies of what Rojo removes
-- that is only in Studio go to /removed. Each poll also names another tool (Rojo, Argon) that lately wrote to this
-- Studio, so Hangar can warn when two sync one place.
--
-- Hangar MCP's Studio tools (bridge 8) run in the child ModuleScript Tools: the `tool` action, in
-- Edit mode or in a playtest's server, and since bridge 18 in its clients.
--
-- A command runs in a thread of its own. Since bridge 20 one names the seconds Hangar waits for it,
-- and one that runs past them (less a margin) is stopped and answered as such, so code that never
-- returns cannot hold up the poll loop, and with it the Studio and its playtest.
--
-- In Edit mode it posts what is selected (synced instances by id) whenever the selection changes,
-- and large results (an export for Import place, a render of the viewport, a saved model, and
-- since bridge 21 what lives only in this Studio, asked as Hangar closes a lane's Studio) to
-- /upload before answering their command.
--
-- In Edit mode and in a playtest's server it also sends Studio's Output to Hangar in small batches
-- as lines appear. A playtest's server polls too, so Hangar can end the playtest and run Luau there.
-- A playtest's client cannot make HTTP requests, so it sends its Output through a RemoteEvent the
-- server makes, and the server passes it on; since bridge 18 the server also passes Luau, Studio
-- tools and renders on to a client through a RemoteFunction and returns its answer (see
-- CLIENT_REMOTE). Playtests are solo (Play, Run) or multiplayer (a local server and N clients, each
-- a Studio process of its own), all through StudioTestService.
--
-- In a Studio Hangar hides, Studio moves the user's cursor to the hidden game view when a
-- playtest's client starts with mouse lock on (first person, shift lock). So each answer to the
-- playtest's server's poll says whether to keep the cursor (its Studio is hidden, or its agent
-- asked, as the keep cursor setting allows), and while it says so the server flags each player and
-- gives them an invisible modal button, which frees the mouse. The client keeps that button, and
-- undoes every mouse lock, because the button does nothing while the right mouse button is down.
-- A client's plugins load after its camera script first locks the mouse. In a multiplayer playtest
-- the server's button is there before that. In a solo one the server's plugin is late too, so the
-- Edit-mode bridge, which learns from each poll answer (keepCursor) whether a playtest started now
-- keeps the cursor, slips a small script into Studio's copy of the place, which undoes locks until
-- the client's plugin takes over (see EARLY_UNLOCK).

local AssetService = game:GetService("AssetService")
local CaptureService = game:GetService("CaptureService")
local EncodingService = game:GetService("EncodingService")
local HttpService = game:GetService("HttpService")
local LogService = game:GetService("LogService")
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
local ScriptEditorService = game:GetService("ScriptEditorService")
local Selection = game:GetService("Selection")
local SerializationService = game:GetService("SerializationService")
local ServerStorage = game:GetService("ServerStorage")
local StudioTestService = game:GetService("StudioTestService")
local UserInputService = game:GetService("UserInputService")

local Sync = require(script.Sync)
local Tools = require(script.Tools)
local Widget = require(script.Widget)

local VERSION = 25
-- This build's id, which Hangar writes in when it builds the plugin (BRIDGE_BUILD in plugin.rs). Hangar
-- counts another build of this VERSION as the one before it.
local BUILD = ""
-- Hangar's bridge port. A place file Hangar built names its own (HANGAR_BRIDGE_PORT, so a second
-- Hangar can run beside the installed one), which wins over the port the widget remembers.
local DEFAULT_PORT_HANGAR = 34881
local hangarPort = DEFAULT_PORT_HANGAR
-- localhost: Studio refuses HttpService requests to a private IP address such as 127.0.0.1. Hangar
-- listens on [::1] as well as 127.0.0.1, since Studio tries localhost's IPv6 address first and would
-- wait 200 ms for IPv4 on each new connection. Another machine running hangar-sync serve --address
-- goes by its name (devbox.local), with the pairing code serve printed, which Hangar needs from
-- anywhere but its own machine. The code is a plugin setting, never written into the place.
local hangarHost = "localhost"
local hangarCode: string? = nil
local function url(path: string): string
	return `http://{hangarHost}:{hangarPort}/{path}`
end
-- The headers of every request to Hangar.
local function headers(): { [string]: string }
	return { ["Content-Type"] = "application/json", ["Hangar-Code"] = hangarCode :: any }
end
-- Where the widget shows it connects: a port, or another machine's name and port.
local function address(): string
	return if hangarHost == "localhost" then `port {hangarPort}` else `{hangarHost}:{hangarPort}`
end
-- Ask Hangar to end this DataModel's held poll, so the next poll reports what just changed (set below,
-- once the bridge has its id).
local wake: () -> () = function() end
-- Set on each Player in a playtest that keeps the cursor; the client then keeps a ScreenGui of this
-- name in PlayerGui. Both exist only while the playtest runs.
local KEEP_CURSOR_ATTRIBUTE = "HangarKeepCursor"
-- How many unanswered polls in a row (Hangar closed) clear a playtest server's keep cursor flags.
local HIDDEN_RECHECK_MISSES = 3
-- How many mouse locks a playtest's client undoes per frame. A game that locks again each time it is
-- undone would otherwise run into Roblox's event re-entrancy limit and fill the Output with errors.
local MAX_UNLOCKS_PER_FRAME = 4
-- The LocalScript a solo playtest that keeps the cursor gets in ReplicatedFirst, which runs before the
-- camera script. It is in the edited place only while Studio copies it, and does nothing outside Studio.
local EARLY_UNLOCK_NAME = "HangarEarlyUnlock"
local EARLY_UNLOCK_SECONDS = 5
local EARLY_UNLOCK = string.format(
	[[
local RunService = game:GetService("RunService")
if not RunService:IsStudio() then
	return
end
local UserInputService = game:GetService("UserInputService")
local unlocks = 0
local function unlock()
	if UserInputService.MouseBehavior ~= Enum.MouseBehavior.Default and unlocks < %d then
		unlocks += 1
		UserInputService.MouseBehavior = Enum.MouseBehavior.Default
	end
end
UserInputService:GetPropertyChangedSignal("MouseBehavior"):Connect(unlock)
RunService.Heartbeat:Connect(function()
	unlocks = 0
	unlock()
end)
unlock()
]],
	MAX_UNLOCKS_PER_FRAME
)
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
-- How long to wait before trying again when Hangar does not answer, doubling while it stays away up
-- to the most, so an open Studio connects within seconds of Hangar starting.
local RETRY_SECONDS, MAX_RETRY_SECONDS = 5, 10
-- The largest poll Hangar accepts, results included (it takes 32 MB).
local MAX_POLL_BYTES = 30 * 1024 * 1024
-- How long before Hangar stops waiting for a command it is stopped, so its answer still arrives.
local COMMAND_MARGIN = 3
-- The largest batch of edits sent at once; Hangar accepts 32 MB. A larger one goes edit by edit.
local MAX_CHANGES_BYTES = 30 * 1024 * 1024
-- How long a playtest's server waits after answering stop, so the answer reaches Hangar first.
local STOP_DELAY = 0.5
-- The largest upload Hangar accepts (an export); it takes 32 MB.
local MAX_UPLOAD_BYTES = 30 * 1024 * 1024
-- A render's width in pixels: the default, and the most it may be.
local RENDER_WIDTH, MAX_RENDER_WIDTH = 768, 1600
-- A render of several devices: the most devices, and the widest each image may be.
local MAX_DEVICES, MATRIX_WIDTH = 6, 768
-- A storyboard (bridge 21): the most frames, and the longest span in seconds.
local MAX_FRAMES, MAX_SPAN = 16, 30
-- How long a viewport capture may take.
local CAPTURE_TIMEOUT = 10
-- How long Edit mode waits for the user to answer Studio's screenshot permission prompt.
local PERMISSION_WAIT = 20
-- The most base64 text a multiplayer client hands its server per call, in characters.
local CLIENT_PART = 1024 * 1024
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
-- On ServerStorage: the one-time token in a place file Hangar built. On CoreGui: whether this
-- Studio's bridge is active (see activate). Older bridges also put ACTIVE_ATTRIBUTE on
-- ServerStorage, where a save kept it; the bridge removes it as it loads.
local TOKEN_ATTRIBUTE = "HangarToken"
local ACTIVE_ATTRIBUTE = "HangarActive"
-- On ServerStorage in a place file Hangar built, and on CoreGui and ServerStorage while active:
-- Hangar's port.
local PORT_ATTRIBUTE = "HangarPort"
-- Beside it, another machine's name (see hangarHost), for a playtest's server and a reloaded plugin.
local HOST_ATTRIBUTE = "HangarHost"
-- The plugin settings that remember the widget's host and pairing code between Studio sessions.
local HOST_SETTING, CODE_SETTING = "HangarHost", "HangarCode"
-- On ServerStorage beside the token in a place file Hangar built over the published place (a
-- published lane): "published" (see Sync.collect).
local BASE_ATTRIBUTE = "HangarBase"

-- A host name from an attribute or setting, if it is one: letters, digits, dots and dashes.
local function hostIn(value: any): string?
	return if type(value) == "string" and string.match(value, "^[%w%.%-]+$") then value else nil
end

-- The pairing code the widget last connected with, if any.
local function savedCode(): string?
	local code = plugin:GetSetting(CODE_SETTING)
	return if type(code) == "string" and string.match(code, "^%w+$") then code else nil
end

-- A port from an attribute, if it is one. A place file Hangar built holds it as text.
local function portIn(instance: Instance): number?
	local value = instance:GetAttribute(PORT_ATTRIBUTE)
	local port = if type(value) == "string" or type(value) == "number" then tonumber(value) else nil
	return if port and port % 1 == 0 and port > 0 and port < 65536 then port else nil
end

-- Studio puts a plugin's writes made outside a recording into the user's next undo step, so an
-- undo would bring the token or an old HangarActive back into the place, or take HangarPort or
-- HangarPlace away and leave a playtest's server without Hangar. So ServerStorage's markers go
-- through setMarker, which holds what the bridge last wrote to each, and holdMarkers writes them again
-- after every undo and redo (an unrecorded write there keeps the redo), as Sync.unstamp does for
-- the HangarIds Sync.collect removed. Only what the bridge wrote is held, so a Studio that never
-- connected (Hangar was not running) is never touched.
local REMOVED = {}
local held: { [string]: any } = {}

-- Set one of ServerStorage's markers, nil to remove it, and hold it through undo and redo.
local function setMarker(name: string, value: any)
	held[name] = if value == nil then REMOVED else value
	game:GetService("ServerStorage"):SetAttribute(name, value)
end

-- Write the held markers again where an undo or redo changed them.
local function holdMarkers()
	local storage = game:GetService("ServerStorage")
	for name, value in held do
		local wanted = if value == REMOVED then nil else value
		if storage:GetAttribute(name) ~= wanted then
			storage:SetAttribute(name, wanted)
		end
	end
end

-- Remember a Hangar place file's name while game.Name still is it, right after Studio opens the
-- file. Places the user opened themselves are left untouched.
local function keepPlaceName()
	local built = string.match(game.Name, "%-%x%x%x%x%x%x%x%x%.rbxl$") ~= nil
	if game.PlaceId == 0 and built then
		setMarker(PLACE_ATTRIBUTE, game.Name)
	end
end

-- The place's name. Hangar matches an unpublished place's to a place file's name, and shows a
-- published place's.
local function placeName(): string?
	if game.PlaceId ~= 0 then
		return game.Name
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

-- In Edit mode: whether a playtest started now keeps the user's cursor, from the last poll answer.
local keepCursorNext = false

-- The playtest this Studio runs, "play", "run" or "multi", and its clients, while StudioTestService
-- runs it; and why the last one Hangar asked for did not start.
local playing: string? = nil
local players = 0
local playtestError: string? = nil

-- The Folder in CoreGui that HangarRojo keeps, when the Rojo plugin has one.
local ROJO_FOLDER = "RojoLink"
local ROJO_STATES = { NotConnected = true, Connecting = true, Confirming = true, Connected = true, Error = true }
local function rojoFolder(): Instance?
	return game:GetService("CoreGui"):FindFirstChild(ROJO_FOLDER)
end

-- Where Rojo stands, as the folder says. Any plugin can write it, and Hangar refuses a poll it cannot
-- read, so it is checked.
local function rojoStatus(): any?
	local folder = rojoFolder()
	local state = folder and folder:GetAttribute("Status")
	if not folder or type(state) ~= "string" or not ROJO_STATES[state] then
		return nil
	end
	local port, problem = folder:GetAttribute("At"), folder:GetAttribute("Error")
	local pending = folder:GetAttribute("Pending")
	local decoded, summary = pcall(HttpService.JSONDecode, HttpService, pending)
	return {
		state = state,
		port = if type(port) == "number" and port % 1 == 0 and port > 0 and port < 65536 then port else nil,
		error = if type(problem) == "string" then problem else nil,
		pending = if type(pending) == "string" and decoded then summary else nil,
	}
end

-- Ask HangarRojo for one of its actions; errors with why it failed.
local function askRojo(action: string): any
	local folder = rojoFolder()
	local ask = folder and folder:FindFirstChild("Ask")
	if not ask or not ask:IsA("BindableFunction") then
		error(
			"This Studio's Rojo plugin is not Hangar's, or an older one. Install it in Hangar's Settings > Agents, "
				.. "then restart Studio.",
			0
		)
	end
	local ok, value = (ask :: BindableFunction):Invoke(action)
	if not ok then
		error(tostring(value), 0)
	end
	return value
end

-- Tell HangarRojo which server to connect Rojo to; nil for none, which ends a session it started.
local function offerRojo(offer: any)
	local folder = rojoFolder()
	if not folder then
		return
	end
	local valid = type(offer) == "table" and type(offer.port) == "number" and type(offer.id) == "string"
	folder:SetAttribute("Port", if valid then offer.port else nil)
	folder:SetAttribute("Accept", if valid then offer.accept == true else nil)
	-- Last: HangarRojo acts when it changes.
	folder:SetAttribute("Offer", if valid then offer.id else nil)
end

-- The other sync tool that last wrote to this Studio, and when, from the names Rojo and Argon give
-- their steps in the undo history. Reported for OTHER_SYNC_SECONDS.
local OTHER_SYNC_SECONDS = 600
local OTHER_SYNCS = { ["^Rojo: Patch"] = "rojo", ["^Argon: "] = "argon" }
local otherSync: string?, otherSyncAt = nil, 0
local function noteStep(name: string?)
	for pattern, tool in OTHER_SYNCS do
		if name and string.find(name, pattern) then
			if otherSync ~= tool then
				wake()
			end
			otherSync, otherSyncAt = tool, os.clock()
		end
	end
end

-- Argon only sets waypoints, which fire nothing, so each poll looks at the newest undo step. What was
-- there before, or comes back with an undo or redo, is not a write.
local lastStep: string? = nil
local function newestStep(): string?
	local _, name = game:GetService("ChangeHistoryService"):GetCanUndo()
	return if type(name) == "string" then name else nil
end
local function skipStep()
	lastStep = newestStep()
end
local function forgetOther()
	otherSync = nil
	skipStep()
end
local function checkStep()
	local step = newestStep()
	if step ~= lastStep then
		lastStep = step
		noteStep(step)
		Sync.stepped(step)
	end
end

-- What the poll reports in its `status` field (bridges before 4 called it `rojo`). A playtest the
-- user started is "studio": Edit mode is off during a solo one (a multiplayer one shows only through
-- its server, which reports how many players it has now).
local function status()
	local edit = RunService:IsEdit()
	if edit then
		checkStep()
	end
	return {
		bridge = VERSION,
		build = BUILD,
		playtest = playing or (if edit and not StudioTestService.EditModeActive then "studio" else nil),
		players = if playing then players elseif not edit then #Players:GetPlayers() else nil,
		playtestError = if edit then playtestError else nil,
		rojo = if edit then rojoStatus() else nil,
		otherSync = if os.clock() - otherSyncAt < OTHER_SYNC_SECONDS then otherSync else nil,
	}
end

-- `plain(value)`: a value Luau code returned, as JSON can carry it. Tables are walked, MAX_DEPTH deep
-- and MAX_VALUES values in all, and each Roblox value in them is written as Tools' encode writes it
-- (an Instance as its path, an enum by its name, a Color3 as hex, Faces and Axes as lists of names,
-- anything else as Type(text)), so
-- `{pos = part.Position}` does not come back as null. The game runner (GAME_RUNNER) defines it among
-- the game's scripts too, so it is source text.
local PLAIN_SOURCE = [[
local MAX_DEPTH, MAX_VALUES = 8, 5000
local function leaf(value)
	local kind = typeof(value)
	if kind == "nil" or kind == "boolean" or kind == "string" then
		return value
	elseif kind == "number" then
		return if value == value and math.abs(value) ~= math.huge then value else tostring(value)
	elseif kind == "Instance" then
		local names, at = {}, value
		while at and at ~= game do
			table.insert(names, 1, (string.gsub(at.Name, "[\\/]", "\\%0")))
			at = at.Parent
		end
		return table.concat(names, "/")
	elseif kind == "EnumItem" or kind == "BrickColor" then
		return value.Name
	elseif kind == "Color3" then
		return string.format("#%02X%02X%02X", value.R * 255 + 0.5, value.G * 255 + 0.5, value.B * 255 + 0.5)
	elseif kind == "Faces" or kind == "Axes" then
		local out = {}
		for _, name in if kind == "Faces" then { "Right", "Top", "Back", "Left", "Bottom", "Front" } else { "X", "Y", "Z" } do
			if value[name] then
				table.insert(out, name)
			end
		end
		return out
	end
	return kind .. "(" .. tostring(value) .. ")"
end
local function plain(value)
	local count, open = 0, {}
	local function walk(each, depth)
		count += 1
		if type(each) ~= "table" then
			return leaf(each)
		elseif open[each] then
			return "(the table it is in)"
		elseif depth > MAX_DEPTH then
			return "(too deep)"
		end
		-- An array when its keys are 1 to its length; else an object with text keys.
		local length, array = #each, true
		for key in each do
			if type(key) ~= "number" or key % 1 ~= 0 or key < 1 or key > length then
				array = false
				break
			end
		end
		open[each] = true
		local out = {}
		for key, item in each do
			if count >= MAX_VALUES then
				out[if array then #out + 1 else "..."] = "(cut: too many values)"
				break
			end
			out[if array then key else tostring(key)] = walk(item, depth + 1)
		end
		open[each] = nil
		return out
	end
	return walk(value, 1)
end
]]

-- A value as JSON can carry it (see PLAIN_SOURCE). Compiled as agent code is (see compile): Edit mode
-- has loadstring, a playtest requires a ModuleScript.
local encodable: (any) -> any = (function()
	local source = PLAIN_SOURCE .. "\nreturn plain"
	local available, chunk = pcall(loadstring, source)
	if available and chunk then
		return (chunk :: any)()
	end
	local module = Instance.new("ModuleScript")
	module.Name = "HangarPlain"
	module.Source = source
	local made = require(module) :: any
	module:Destroy()
	return made
end)()

-- An error from code run as the HangarLuau ModuleScript, with the code's own line numbers: the
-- module's first line wraps the code.
local function codeLines(message: string): string
	return (
		string.gsub(message, "HangarLuau:(%d+)", function(line)
			return `execute_luau:{(tonumber(line) or 1) - 1}`
		end)
	)
end

-- An xpcall handler for agent code: the error, with the stack that led to it when it passed through
-- more than one function of the agent's code or its modules (`skip` names the runner's frames to
-- leave out, as the bridge's own).
local function stackOf(skip: string): (any) -> any
	return function(problem: any): any
		local frames = {}
		for line in string.gmatch(debug.traceback("", 2), "[^\n]+") do
			if not string.find(line, skip, 1, true) then
				table.insert(frames, line)
			end
		end
		return { message = tostring(problem), stack = if #frames > 1 then table.concat(frames, "\n") else nil }
	end
end

-- An error from `stackOf`, as the agent reads it: the message, then its stack.
local function failure(caught: any): string
	if type(caught) ~= "table" then
		return tostring(caught)
	end
	return if caught.stack then `{caught.message}\nStack:\n{caught.stack}` else tostring(caught.message)
end

-- The newest line of the Output now, to tell later lines from it (see compileFailed).
local function lastLogged(): any
	local history = LogService:GetLogHistory()
	return history[#history]
end

-- Whether two lines of LogService's history are the same line.
local function sameLine(a: any, b: any): boolean
	return a ~= nil and b ~= nil and a.message == b.message and a.timestamp == b.timestamp
end

-- `message`, and when it is Roblox's "Requested module experienced an error while loading" from
-- code that required a ModuleScript that would not load, that module's own error, which reaches the
-- Output a moment later: the first error after `since` (lastLogged before the code ran), looked for
-- over a few frames.
local function withModuleError(message: string, since: any): string
	local generic = "Requested module experienced an error while loading"
	if not string.find(message, generic, 1, true) then
		return message
	end
	for _ = 1, 10 do
		local history = LogService:GetLogHistory()
		local first = nil
		for index = #history, math.max(1, #history - 50), -1 do
			local entry = history[index]
			if sameLine(entry, since) then
				break
			elseif entry.messageType == Enum.MessageType.MessageError and not string.find(entry.message, generic, 1, true) then
				first = entry.message
			end
		end
		if first then
			return `{message}\nThe module's own error: {first}`
		end
		task.wait()
	end
	return message
end

-- Fail with the compile error the Output shows for a HangarLuau module that would not load, or
-- with `problem` when none shows within a few frames. Only lines after `since` (lastLogged before the
-- module loaded) count, so an earlier run's error is never taken for this one's.
local function compileFailed(problem: any, since: any): never
	for _ = 1, 10 do
		local history = LogService:GetLogHistory()
		for index = #history, math.max(1, #history - 20), -1 do
			local entry = history[index]
			if sameLine(entry, since) then
				break
			elseif
				entry.messageType == Enum.MessageType.MessageError
				and string.find(entry.message, "HangarLuau:", 1, true)
			then
				error(codeLines(entry.message), 0)
			end
		end
		task.wait()
	end
	error(tostring(problem), 0)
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
	local since = lastLogged()
	local loaded, result = pcall(require, module)
	module:Destroy()
	if loaded and type(result) == "function" then
		return result
	end
	compileFailed(result, since)
end

-- In a playtest (bridge 18), agent code can run among the game's own scripts instead of the
-- plugin's (run_luau game): `require` then hands back the modules those scripts hold, with the state
-- they have now, but without plugin permissions. A Script (server) or LocalScript (client) the
-- bridge adds while the playtest runs requires each run's ModuleScript and answers through its
-- BindableFunction, values made plain for JSON there. It ends with the playtest.
local GAME_RUNNER = "HangarGameLuau"
local GAME_RUNNER_SOURCE = PLAIN_SOURCE .. [[
local run = Instance.new("BindableFunction")
run.Name = "Run"
run.OnInvoke = function(module)
	if typeof(module) ~= "Instance" or not module:IsA("ModuleScript") then
		return { ok = false, error = "Hangar's runner takes a ModuleScript" }
	end
	local loaded, chunk = pcall(require, module)
	if not loaded or type(chunk) ~= "function" then
		return { ok = false, error = tostring(chunk), compile = true }
	end
	local output = {}
	local returned = false
	local function capture(prefix, after)
		return function(...)
			if returned then
				after(...)
				return
			end
			local parts = {}
			for index = 1, select("#", ...) do
				parts[index] = tostring((select(index, ...)))
			end
			table.insert(output, prefix .. table.concat(parts, " "))
		end
	end
	local function stacked(problem)
		local frames = {}
		for line in string.gmatch(debug.traceback("", 2), "[^\n]+") do
			if not string.find(line, "HangarGameLuau", 1, true) then
				table.insert(frames, line)
			end
		end
		local message = tostring(problem)
		return if #frames > 1 then message .. "\nStack:\n" .. table.concat(frames, "\n") else message
	end
	local results = table.pack(xpcall(chunk, stacked, capture("", print), capture("warning: ", warn)))
	returned = true
	if not results[1] then
		return { ok = false, error = tostring(results[2]), output = output }
	end
	local values = {}
	for index = 2, results.n do
		local value = results[index]
		values[index - 1] = if value == nil and results.n > 2 then "nil" else plain(value)
	end
	return { ok = true, values = values, count = results.n - 1, output = output }
end
run.Parent = script
]]

-- The game-side runner's BindableFunction, added on first use.
local function gameRunner(): BindableFunction
	local server = RunService:IsServer()
	local container: Instance? = if server
		then game:GetService("ServerScriptService")
		else (Players.LocalPlayer :: Player):WaitForChild("PlayerScripts", 5)
	if not container then
		error("This client has no PlayerScripts to run code in", 0)
	end
	local runner = container:FindFirstChild(GAME_RUNNER)
	-- One another command is starting (a playtest's server runs several) makes its Run soon.
	local run = runner and (runner:FindFirstChild("Run") or runner:WaitForChild("Run", 5))
	if run and run:IsA("BindableFunction") then
		return run
	end
	if runner then
		runner:Destroy()
	end
	local made = Instance.new(if server then "Script" else "LocalScript") :: any
	made.Name = GAME_RUNNER
	made.Archivable = false
	made.Source = GAME_RUNNER_SOURCE
	made.Parent = container
	local found = made:WaitForChild("Run", 5)
	if not found then
		error("The game did not start Hangar's runner script", 0)
	end
	return found
end

-- Run args.code among the game's scripts (see GAME_RUNNER), as `luau` answers.
local function gameLuau(args)
	if RunService:IsEdit() then
		error("game runs in a playtest's server or client; Edit mode has no running game", 0)
	end
	local run = gameRunner()
	local module = Instance.new("ModuleScript")
	module.Name = "HangarLuau"
	module.Source = `return function(print, warn)\n{args.code}\nend`
	module.Parent = run.Parent
	local since = lastLogged()
	local ok, reply = pcall(run.Invoke, run, module)
	module:Destroy()
	if not ok or type(reply) ~= "table" then
		error(`Hangar's runner did not answer: {reply}`, 0)
	end
	local output = if type(reply.output) == "table" then reply.output else {}
	if reply.compile then
		compileFailed(reply.error, since)
	elseif not reply.ok then
		local printed = if #output > 0 then "\nOutput:\n" .. table.concat(output, "\n") else ""
		error(withModuleError(codeLines(tostring(reply.error)), since) .. printed, 0)
	end
	local values = if type(reply.values) == "table" then reply.values else {}
	local count = tonumber(reply.count) or 0
	return { success = true, returnValue = if count <= 1 then values[1] else values, output = output }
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

-- Terrain's digest for Sync.collect and Sync.studioOnly, defined after terrainTiles.
local terrainSum: Sync.Digest

-- Make what Luau changed in Edit mode one undo step ("Hangar Luau"). The user can undo it, and a
-- Hangar change that fails later, which Studio cancels back to its last undo step, can no longer
-- take it along (run_luau records nothing as it runs, so a long one never holds Studio's recording).
local function luauStep()
	if RunService:IsEdit() then
		pcall(function()
			game:GetService("ChangeHistoryService"):SetWaypoint("Hangar Luau")
		end)
	end
end

-- Run args.code with plugin permissions (or with args.game among the game's scripts). Returns what
-- it printed and returned.
local function luau(args)
	if args.game then
		return gameLuau(args)
	end
	local chunk = compile(args.code)
	local output = {}
	-- Once the call returned, what a thread it started prints goes to Studio's Output, where
	-- studio_output reads it, instead of a reply that has gone.
	local returned = false
	local function capture(prefix: string, after: (...any) -> ())
		return function(...)
			if returned then
				after(...)
				return
			end
			local parts = {}
			for index = 1, select("#", ...) do
				parts[index] = tostring((select(index, ...)))
			end
			table.insert(output, prefix .. table.concat(parts, " "))
		end
	end
	local env = setmetatable({ print = capture("", print), warn = capture("warning: ", warn) }, { __index = getfenv() })
	if RunService:IsEdit() then
		-- Its Luau may repaint Terrain, which records no undo step: closing compares Terrain with
		-- how it was as the place opened, or counts it changed if that is not known yet.
		Sync.beforeLuau()
		env.require = freshRequire()
	end
	setfenv(chunk, env :: any)
	local since = lastLogged()
	local results = table.pack(xpcall(chunk, stackOf("HangarBridge")))
	returned = true
	luauStep()
	if not results[1] then
		local printed = if #output > 0 then "\nOutput:\n" .. table.concat(output, "\n") else ""
		error(withModuleError(codeLines(failure(results[2])), since) .. printed, 0)
	end
	local values = {}
	for index = 2, results.n do
		values[index - 1] = encodable(results[index])
	end
	-- Its edits to synced instances reach Hangar first, so Hangar can say which files they wrote.
	Sync.flushNow()
	return { success = true, returnValue = if results.n <= 2 then values[1] else values, output = output }
end

-- This bridge's id for Hangar, picked when it loads, and the last sync revision it applied since
-- its last hydrate.
local bridgeId = Random.new():NextInteger(1, 2 ^ 31 - 1)
local synced: number? = nil

-- The command each thread runWithin starts serves: its id, and when runWithin stops it (nil when it
-- names no time). A playtest's server runs several at once (bridge 25), so each knows its own.
local commandOf: { [thread]: { id: number, ends: number? } } = setmetatable({}, { __mode = "k" }) :: any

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
		Headers = headers(),
		Body = json,
	})
	if not ok then
		return false, tostring(response)
	end
	return response.Success, if response.Success then nil else response.StatusMessage
end

-- POST a command's large result to Hangar's /upload, naming the command it belongs to (bridge 25):
-- a playtest's server may run several.
local function upload(body: any): (boolean, string?)
	local current = commandOf[coroutine.running()]
	if current then
		body.command = current.id
	end
	return post(`upload/{bridgeId}`, body)
end

-- Hangar holds each poll until it has something for this Studio, so a change in what the poll
-- reports asks it to end the held poll (POST /wake), and the next poll reports it. Changes in one
-- frame ask once, and nothing is asked before this DataModel polls.
local wakeAsked, polling = false, false
wake = function()
	if wakeAsked or not polling then
		return
	end
	wakeAsked = true
	task.defer(function()
		wakeAsked = false
		post(`wake/{bridgeId}`, {})
	end)
end
-- A Studio that must match the files again says so now.
Sync.onRematch = function()
	wake()
end

-- Tools post large results (a saved model) through it; a client cannot.
if RunService:IsEdit() or RunService:IsServer() then
	Tools.state.upload = upload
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
			table.insert(roots, {
				path = { name },
				className = service.ClassName,
				children = serialized(service, skip, skipped),
				-- Its own properties, which Hangar writes where not at their default (bridge 25).
				properties = Sync.ownProperties(service),
			})
		end
	end
	local ok, problem = upload({ roots = roots })
	if not ok then
		error(`Hangar did not take the place: {problem}`, 0)
	end
	return { containers = #roots, skipped = skipped }
end

-- Marks each copy in a backup with the full name it had, so restore finds its parent.
local BACKUP_PATH_ATTRIBUTE = "HangarPath"

-- Send Hangar the copies HangarRojo made of what Rojo removed. A copy that cannot be sent still sends
-- the names, with why.
local function sendRemovals()
	local folder = rojoFolder()
	if not folder or folder:GetAttribute("Removed") == nil then
		return
	end
	local ok, taken = pcall(askRojo, "removals")
	if not ok or type(taken) ~= "table" then
		return
	end
	for _, removal in taken do
		for index, copy in removal.copies do
			copy:SetAttribute(BACKUP_PATH_ATTRIBUTE, removal.paths[index])
		end
		local report: any = { paths = removal.paths, skipped = removal.skipped }
		if #removal.copies > 0 then
			local made, data = pcall(function()
				return buffer.tostring(
					EncodingService:Base64Encode(SerializationService:SerializeInstancesAsync(removal.copies))
				)
			end)
			report.data, report.error = if made then data else nil, if made then nil else tostring(data)
		end
		for _, copy in removal.copies do
			copy:Destroy()
		end
		local sent, problem = post(`removed/{bridgeId}`, report)
		if not sent then
			report.data, report.error = nil, problem
			post(`removed/{bridgeId}`, report)
		end
	end
end

-- The instance at a full name ("Workspace.Map"), or nil. A name with a dot in it is found only when
-- nothing else matches it better, level by level.
local function findFullName(path: string): Instance?
	local function under(parent: Instance, rest: string): Instance?
		for _, child in parent:GetChildren() do
			if child.Name == rest then
				return child
			elseif string.sub(rest, 1, #child.Name + 1) == `{child.Name}.` then
				local found = under(child, string.sub(rest, #child.Name + 2))
				if found then
					return found
				end
			end
		end
		return nil
	end
	return under(game, path)
end

-- Put a backup's copies (args.data, a base64 binary model) back under their old parents, as one
-- undoable step. Copies whose parent is gone are left out and counted as missing.
local function restoreBackup(args)
	if type(args.data) ~= "string" then
		error("restore needs data", 0)
	end
	local copies = SerializationService:DeserializeInstancesAsync(EncodingService:Base64Decode(buffer.fromstring(args.data)))
	local history = game:GetService("ChangeHistoryService")
	local recording = history:TryBeginRecording("Hangar: Restore backup")
	local restored, missing = 0, 0
	for _, copy in copies do
		local path = copy:GetAttribute(BACKUP_PATH_ATTRIBUTE)
		copy:SetAttribute(BACKUP_PATH_ATTRIBUTE, nil)
		-- The copy has its old name, so what comes before it is the parent, dots and all.
		local above = if type(path) == "string" then string.sub(path, 1, -#copy.Name - 2) else ""
		local parent = if above ~= "" then findFullName(above) else nil
		if parent then
			copy.Parent = parent
			restored += 1
		else
			copy:Destroy()
			missing += 1
		end
	end
	if recording then
		history:FinishRecording(recording, Enum.FinishRecordingOperation.Commit)
	end
	return { restored = restored, missing = missing }
end

-- For a pull: post the instances at args.roots (paths of names under the DataModel) to /upload. A
-- service cannot be serialized, so its children go instead. All of it is serialized at once, so
-- references between the instances survive. `entries` says what was sent, in order.
local function captureRoots(args)
	if type(args.roots) ~= "table" then
		error("capture needs roots", 0)
	end
	local instances, entries, missing = {}, {}, {}
	for _, path in args.roots do
		local target: Instance? = game
		for _, name in path do
			target = target and target:FindFirstChild(name)
		end
		if not target or (target.Parent ~= game and not target.Archivable) then
			table.insert(missing, table.concat(path, "."))
		elseif target.Parent == game then
			local count = 0
			for _, child in target:GetChildren() do
				-- Serializing leaves these out, such as Rojo's session lock.
				if child.Archivable then
					table.insert(instances, child)
					count += 1
				end
			end
			table.insert(entries, { path = path, count = count, children = true })
		else
			table.insert(instances, target)
			table.insert(entries, { path = path, count = 1 })
		end
	end
	local data = ""
	if #instances > 0 then
		data = buffer.tostring(EncodingService:Base64Encode(SerializationService:SerializeInstancesAsync(instances)))
	end
	local ok, problem = upload({ entries = entries, missing = missing, data = data })
	if not ok then
		error(`Hangar did not take the instances: {problem}`, 0)
	end
	return { entries = #entries }
end

-- The most one post of what lives only in this Studio may come to, models and Terrain tiles: base64
-- makes it a third larger, within MAX_UPLOAD_BYTES. Models come to this much at most in all.
local MAX_UNSAVED_BYTES = 22 * 1024 * 1024
-- The most a changed Terrain may come to as TerrainRegions in all, and the most copies saving it
-- may take (see terrainTiles).
local MAX_TERRAIN_BYTES, MAX_TERRAIN_COPIES = 100 * 1024 * 1024, 64
local TERRAIN_TOO_LARGE = "Terrain changed here, and it is too large for Hangar to save (over 100 MB as TerrainRegions, "
	.. "or past 64 tries to copy it), so it was not saved. Keep it with File > Save to File As first."

-- A changed Terrain as tiles: TerrainRegions named SavedTerrain, each with the cell it was copied
-- from as its Corner attribute for PasteRegion, passed to `add` as models of at most
-- MAX_UNSAVED_BYTES. A region too large for one model, or for CopyRegion, is split in half along its
-- longest side, the halves sharing one layer of cells so they cover it whether or not CopyRegion
-- takes Max in. Errors past MAX_TERRAIN_COPIES, and when `capped`, past MAX_TERRAIN_BYTES.
local function terrainTiles(land: Terrain, add: (buffer) -> (), capped: boolean)
	local copies, total = 0, 0
	local function copy(low: { number }, high: { number })
		copies += 1
		if copies > MAX_TERRAIN_COPIES then
			error(TERRAIN_TOO_LARGE, 0)
		end
		local from, to = Vector3int16.new(low[1], low[2], low[3]), Vector3int16.new(high[1], high[2], high[3])
		local copied, region = pcall(land.CopyRegion, land, Region3int16.new(from, to))
		local problem = "it is too large for one model"
		if copied then
			region.Name = "SavedTerrain"
			region:SetAttribute("Corner", Vector3.new(low[1], low[2], low[3]))
			local ok, data = pcall(SerializationService.SerializeInstancesAsync, SerializationService, { region })
			region:Destroy()
			if not ok then
				error(`Terrain could not be saved as a model: {data}`, 0)
			end
			local size = buffer.len(data)
			if size <= MAX_UNSAVED_BYTES then
				total += size
				if capped and total > MAX_TERRAIN_BYTES then
					error(TERRAIN_TOO_LARGE, 0)
				end
				add(data)
				return
			elseif capped and size > MAX_TERRAIN_BYTES then
				error(TERRAIN_TOO_LARGE, 0)
			end
		else
			problem = tostring(region)
		end
		local axis = 1
		for each = 2, 3 do
			if high[each] - low[each] > high[axis] - low[axis] then
				axis = each
			end
		end
		if high[axis] - low[axis] < 2 then
			error(`Terrain could not be copied: {problem}`, 0)
		end
		local middle = (low[axis] + high[axis]) // 2
		local upper, lower = table.clone(high), table.clone(low)
		upper[axis], lower[axis] = middle, middle
		copy(low, upper)
		copy(lower, high)
	end
	local extents = land.MaxExtents
	copy({ extents.Min.X, extents.Min.Y, extents.Min.Z }, { extents.Max.X, extents.Max.Y, extents.Max.Z })
end

-- A model sum (Sync.modelSum) per cube of DIGEST_TILE cells a side across Terrain's extents, so the
-- same extents always split the same way and nothing is copied twice. In the `background`, Studio
-- gets a frame after each DIGEST_SLICE seconds of copying. Nil when a cube cannot be copied. Only a
-- hash per cube stays in memory.
local DIGEST_TILE, DIGEST_SLICE = 64, 0.01
function terrainSum(land: Terrain, background: boolean): string?
	local extents = land.MaxExtents
	local low, high = extents.Min, extents.Max
	local sums, since = {}, os.clock()
	-- Neighbouring cubes share a layer of cells, so they cover the extents whether or not
	-- CopyRegion takes Max in.
	for x = low.X, high.X, DIGEST_TILE do
		for y = low.Y, high.Y, DIGEST_TILE do
			for z = low.Z, high.Z, DIGEST_TILE do
				local from = Vector3int16.new(x, y, z)
				local to = Vector3int16.new(
					math.min(x + DIGEST_TILE, high.X),
					math.min(y + DIGEST_TILE, high.Y),
					math.min(z + DIGEST_TILE, high.Z)
				)
				local copied, region = pcall(land.CopyRegion, land, Region3int16.new(from, to))
				if not copied then
					return nil
				end
				local ok, data = pcall(SerializationService.SerializeInstancesAsync, SerializationService, { region })
				region:Destroy()
				if not ok then
					return nil
				end
				table.insert(sums, Sync.modelSum(data))
				if background and os.clock() - since > DIGEST_SLICE then
					task.wait()
					since = os.clock()
				end
			end
		end
	end
	return table.concat(sums)
end

-- Bridge 21, before Hangar closes a Studio it opened: post what lives only here, which no file holds
-- (Sync.studioOnly, by the files' tree `args.mapped` where Hangar sends it: another tool or nothing
-- syncs this Studio), to /upload as `groups`, each parent's Studio-only children as one base64
-- binary model with the parent's path, and `terrain`, a changed Terrain as base64 tiles (see
-- terrainTiles and unsaved.rs), in as many posts as MAX_UNSAVED_BYTES takes. `groups` and `terrain`
-- in the reply count what was posted, so Hangar can tell it all arrived. Edits on their way to the
-- files go first, so nothing two-way sync takes is saved twice. `known` false: this Studio cannot
-- tell, and nothing is posted. `published`, `changed`, `accounted`, `unwrittenEdits`, `cleared` and
-- `services`: see Sync.studioOnly. `stamp` counts this Studio's edits when
-- the capture began (Sync.edits). Hangar asks again with it as `args.since` just before it ends the
-- Studio: `unchanged` true when no edit came since, or else a new capture, so an edit made while
-- this one serialized and uploaded is not lost. `args.check`: only count `groups` and `terrain`,
-- posting nothing, as Hangar asks before it installs a bridge update (see `holds_studio_only` in
-- engine.rs).
local function unsaved(args)
	-- First: an edit from here on, even one the flush below waits through, moves it.
	local stamp = Sync.edits()
	if type(args.since) == "number" and args.since == stamp then
		return { known = true, unchanged = true, stamp = stamp }
	end
	Sync.flushNow()
	local found = Sync.studioOnly(EXPORTED, terrainSum, args.mapped)
	if not found then
		return { known = false }
	end
	if args.check == true then
		return {
			known = true,
			groups = #found.groups,
			terrain = if found.terrain then 1 else 0,
			published = found.published,
			changed = found.changed,
			accounted = found.accounted,
			unwrittenEdits = found.unwrittenEdits,
			cleared = found.cleared,
			services = found.services,
		}
	end
	-- The next post, and its size before base64.
	local body: { groups: { any }, terrain: { string } }, size = { groups = {}, terrain = {} }, 0
	local function send()
		local ok, problem = upload(body)
		if not ok then
			error(`Hangar did not take the models: {problem}`, 0)
		end
		body, size = { groups = {}, terrain = {} }, 0
	end
	for _, group in found.groups do
		local parent = Tools.pathOf(group.parent)
		local ok, data = pcall(SerializationService.SerializeInstancesAsync, SerializationService, group.children)
		if not ok then
			error(`What lives only under {parent} could not be saved as a model: {data}`, 0)
		end
		size += buffer.len(data)
		if size > MAX_UNSAVED_BYTES then
			error(
				"What lives only in this Studio comes to more than 22 MB as models, more than Hangar takes at "
					.. "once. Save parts of it with instance save, or delete what is not needed, then close again.",
				0
			)
		end
		local encoded = buffer.tostring(EncodingService:Base64Encode(data))
		table.insert(body.groups, { parent = parent, count = #group.children, data = encoded })
	end
	local tiles = 0
	if found.terrain then
		terrainTiles(found.terrain, function(data: buffer)
			if size + buffer.len(data) > MAX_UNSAVED_BYTES then
				send()
			end
			size += buffer.len(data)
			tiles += 1
			table.insert(body.terrain, buffer.tostring(EncodingService:Base64Encode(data)))
		end, true)
	end
	if #body.groups > 0 or #body.terrain > 0 then
		send()
	end
	return {
		known = true,
		groups = #found.groups,
		terrain = tiles,
		published = found.published,
		changed = found.changed,
		accounted = found.accounted,
		unwrittenEdits = found.unwrittenEdits,
		cleared = found.cleared,
		services = found.services,
		stamp = stamp,
	}
end

-- Before Hangar ends a file preview, which nothing syncs: how many edits this Studio made
-- (Sync.edits), and how many of them its place file holds. `args.saved`: that count as Hangar read
-- it before it saved the file.
local savedEdits = 0
local function editCounts(args)
	if type(args.saved) == "number" then
		savedEdits = args.saved
	end
	return { edits = Sync.edits(), saved = savedEdits }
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

-- The instance at a path of names from the DataModel ({"Workspace", "Map", "Door"}), as hosts before
-- bridge 20 name what a render frames.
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

-- Wait until Studio drew a frame or two since now, so a capture shows what just changed (the camera
-- moved, a GUI edited) rather than the frame before. A Studio that draws nothing moves on soon.
local function settle()
	for _ = 1, 2 do
		local drawn = false
		local ok, connection = pcall(function()
			return RunService.RenderStepped:Connect(function()
				drawn = true
			end)
		end)
		local started = os.clock()
		repeat
			task.wait()
		until drawn or not ok or os.clock() - started > 0.25
		if ok then
			connection:Disconnect()
		end
	end
end

-- The viewport captured by CaptureService, as its temporary content id. Only a plugin in Edit mode
-- can read one (see snapshot), but any DataModel in the same Studio can take one: a solo
-- playtest's client captures and its Edit mode reads.
local function capture(): string
	settle()
	local captured: string? = nil
	CaptureService:CaptureScreenshot(function(contentId: string)
		captured = contentId
	end)
	local started = os.clock()
	while not captured and os.clock() - started < CAPTURE_TIMEOUT do
		task.wait(0.05)
	end
	if not captured then
		error("Studio did not capture its viewport (a minimized Studio draws nothing)", 0)
	end
	return captured
end

-- How much a render `wanted` pixels wide (RENDER_WIDTH by default) shrinks a viewport `width` wide.
local function shrink(wanted: any, width: number): number
	local most = if type(wanted) == "number" then wanted else RENDER_WIDTH
	return math.min(1, math.clamp(math.floor(most), 16, MAX_RENDER_WIDTH) / width)
end

-- A capture (the viewport now by default), `wanted` pixels wide at most, as RGBA pixels with its
-- size and `scale`, the viewport pixels per pixel of it.
type Snapshot = { width: number, height: number, pixels: buffer, scale: number, label: string?, at: number? }
local function snapshot(wanted: any, captured: string?): Snapshot
	local content = Content.fromUri(captured or capture())
	local ok, image
	-- One read of a client's capture can fail, which would cost a storyboard all its frames.
	for try = 1, if captured then 3 else 1 do
		if try > 1 then
			task.wait(0.2)
		end
		ok, image = pcall(function()
			return AssetService:CreateEditableImageAsync(content)
		end)
		if ok then
			break
		end
	end
	if not ok then
		error(if captured then `Studio could not read the client's capture: {image}` else image, 0)
	end
	-- Another Studio's capture (a multiplayer client's) reads as a 24 pixel placeholder icon.
	if captured and image.Size.X <= 32 and image.Size.Y <= 32 then
		image:Destroy()
		error("Studio could not read the client's capture; a client renders in a solo playtest only", 0)
	end
	local scale = shrink(wanted, image.Size.X)
	local size = Vector2.new(math.max(1, math.floor(image.Size.X * scale)), math.max(1, math.floor(image.Size.Y * scale)))
	local scaled = AssetService:CreateEditableImage({ Size = size })
	scaled:DrawImageTransformed(Vector2.zero, Vector2.new(scale, scale), 0, image, {
		CombineType = Enum.ImageCombineType.Overwrite,
		PivotPoint = Vector2.zero,
	})
	local viewport = image.Size.X
	image:Destroy()
	local pixels = scaled:ReadPixelsBuffer(Vector2.zero, size)
	scaled:Destroy()
	return { width = size.X, height = size.Y, pixels = pixels, scale = viewport / size.X }
end

-- Bridge 21: a multiplayer playtest client's own viewport, `wanted` pixels wide at most, read with
-- StudioCaptureService, since no other Studio can read its CaptureService captures (see capture).
-- Edit mode asks the user for that service's permission first (see allowScreenshots).
local function ownSnapshot(wanted: any): Snapshot
	local name = (Players.LocalPlayer :: Player).Name
	local found, service = pcall(function()
		return game:GetService("StudioCaptureService")
	end)
	local can = found and select(2, pcall(function()
		return service:CanCaptureScreenshot()
	end)) == true
	if not can then
		error(
			`Studio cannot capture {name}'s view: StudioCaptureService refuses (Studio may not allow Hangar's plugin `
				.. "to take screenshots, or this Studio does not support it). Allow screenshots for the plugin when "
				.. "Studio asks, then start the playtest again.",
			0
		)
	end
	settle()
	local view = workspace.CurrentCamera.ViewportSize
	local scale = shrink(wanted, view.X)
	local size = Vector2.new(math.max(1, math.floor(view.X * scale)), math.max(1, math.floor(view.Y * scale)))
	local ok, result = pcall(function()
		local shot = service:CaptureScreenshot({
			OutputSize = size,
			ResampleMode = Enum.ResamplerMode.Default,
			Format = Enum.StudioCaptureScreenshotFormat.RGBA8,
		})
		local started = os.clock()
		while
			(
				shot.BufferStatus == Enum.StudioCaptureBufferStatus.NotStarted
				or shot.BufferStatus == Enum.StudioCaptureBufferStatus.Pending
			) and os.clock() - started < CAPTURE_TIMEOUT
		do
			task.wait(0.02)
		end
		if shot.BufferStatus ~= Enum.StudioCaptureBufferStatus.Ready then
			local problems = table.concat(shot:GetErrors(), "; ")
			error(if problems ~= "" then problems else "the capture did not finish (a minimized Studio draws nothing)", 0)
		end
		local resolution, pixels = shot.Resolution, shot:GetBuffer()
		if buffer.len(pixels) ~= resolution.X * resolution.Y * 4 then
			error("the capture was not RGBA pixels", 0)
		end
		return { width = resolution.X, height = resolution.Y, pixels = pixels, scale = view.X / resolution.X }
	end)
	if not ok then
		error(`Studio could not capture {name}'s view: {result}`, 0)
	end
	-- A client that does not draw (seen on some Studio builds) captures one flat colour.
	local pixels = result.pixels
	local first, flat = buffer.readu32(pixels, 0), true
	for offset = 0, buffer.len(pixels) - 4, 4 * 97 do
		if buffer.readu32(pixels, offset) ~= first then
			flat = false
			break
		end
	end
	if flat then
		error(
			`Studio captured {name}'s view as one flat colour: its window draws nothing (minimized or hidden), or `
				.. "this Studio cannot capture a multiplayer client. Show the Studio (lane open with hidden false), "
				.. "then render again.",
			0
		)
	end
	return result
end

-- One shot by `take` (a snapshot by default), or with `devices` (at most MAX_DEVICES, each as
-- Tools.setDevice takes it, with an optional `label`) one per device, `settle` seconds after
-- setting it (0.3 by default), at most MATRIX_WIDTH wide; the device simulated before comes back.
local function snapshots(args, take: ((width: any) -> any)?): { any }
	local shoot = take or snapshot
	if type(args.devices) ~= "table" or #args.devices == 0 then
		return { shoot(args.width) }
	end
	if #args.devices > MAX_DEVICES then
		error(`devices takes at most {MAX_DEVICES}`, 0)
	end
	local width = math.min(if type(args.width) == "number" then args.width else MATRIX_WIDTH, MATRIX_WIDTH)
	local settle = if type(args.settle) == "number" then math.clamp(args.settle, 0, 5) else 0.3
	local before = Tools.device()
	local taken = {}
	local ok, problem = pcall(function()
		for index, device in args.devices do
			Tools.setDevice(device)
			task.wait(settle)
			local shot = shoot(width)
			local label = if type(device) == "table" then device.label or device.id else device
			shot.label = if label ~= nil then tostring(label) else `device {index}`
			table.insert(taken, shot)
		end
	end)
	pcall(Tools.setDevice, before)
	task.wait(settle)
	if not ok then
		error(problem, 0)
	end
	return taken
end

-- Bridge 21: `frames` (2 to MAX_FRAMES) taken by `take` spread evenly over `seconds`, each with
-- `at`, its time in seconds after the first. A take that runs late delays the rest, and `at` says so.
local function timed(args, take: () -> { [string]: any }): { any }
	local count = math.clamp(math.floor(tonumber(args.frames) or 2), 2, MAX_FRAMES)
	local span = math.clamp(tonumber(args.seconds) or 0, 0, MAX_SPAN)
	local taken = {}
	local started = os.clock()
	for index = 0, count - 1 do
		local early = span * index / (count - 1) - (os.clock() - started)
		if early > 0 then
			task.wait(early)
		end
		local shot = take()
		shot.at = os.clock() - started
		table.insert(taken, shot)
	end
	local first = taken[1].at
	for _, shot in taken do
		shot.at -= first
	end
	return taken
end

-- A storyboard of Edit mode's viewport (see timed), each frame `args.width` wide at most. Every
-- capture is taken before any is read, so reading one never delays the next.
local function storyboard(args): { any }
	local taken = timed(args, function()
		return { content = capture() }
	end)
	local shots = {}
	for _, each in taken do
		local shot = snapshot(args.width, each.content)
		shot.at = each.at
		table.insert(shots, shot)
	end
	return shots
end

-- A Studio can stop drawing its viewport, as a hidden one was seen to after a playtest; its captures
-- then repeat the last frame. So each source of captures (Edit mode, or a client) keeps a
-- fingerprint of its last one and where its camera was, and a capture that repeats it after the
-- camera moved is refused rather than shown as fresh.
local STALE = "Studio is not redrawing its viewport: this render repeats the last one although the camera moved "
	.. "(a hidden Studio can stop drawing after a playtest). Show the Studio (lane open with hidden false), then "
	.. "render again."
local lastShots: { [string]: { print: number, camera: CFrame } } = {}

local function fingerprint(pixels: buffer): number
	local hash = 0
	for offset = 0, buffer.len(pixels) - 4, 64 do
		hash = (hash * 31 + buffer.readu32(pixels, offset)) % 4294967291
	end
	return hash
end

local function checkFresh(source: string, shot: Snapshot, camera: CFrame)
	local seen = fingerprint(shot.pixels)
	local last = lastShots[source]
	lastShots[source] = { print = seen, camera = camera }
	if last and last.print == seen then
		local moved = (last.camera.Position - camera.Position).Magnitude > 0.05
			or last.camera.LookVector:Dot(camera.LookVector) < 0.9999
		if moved then
			error(STALE, 0)
		end
	end
end

-- Post snapshots to /upload as base64 RGBA, the form the host saves.
local function postSnapshots(shots: { any })
	local images = {}
	for _, shot in shots do
		local rgba = buffer.tostring(EncodingService:Base64Encode(shot.pixels))
		table.insert(images, { width = shot.width, height = shot.height, rgba = rgba, label = shot.label, at = shot.at })
	end
	local posted, problem = upload({ images = images })
	if not posted then
		error(`Hangar did not take the render: {problem}`, 0)
	end
end

-- The box around every part under `target` (a Folder of a map, say), as its center and size; nil
-- when there is none.
local function partsBox(target: Instance): (CFrame?, Vector3?)
	local low: Vector3?, high: Vector3? = nil, nil
	for _, each in target:GetDescendants() do
		if each:IsA("BasePart") then
			local frame, half = each.CFrame, each.Size / 2
			local x, y, z = frame.XVector, frame.YVector, frame.ZVector
			local reach = Vector3.new(
				math.abs(x.X) * half.X + math.abs(y.X) * half.Y + math.abs(z.X) * half.Z,
				math.abs(x.Y) * half.X + math.abs(y.Y) * half.Y + math.abs(z.Y) * half.Z,
				math.abs(x.Z) * half.X + math.abs(y.Z) * half.Y + math.abs(z.Z) * half.Z
			)
			local from, to = frame.Position - reach, frame.Position + reach
			low = if low then low:Min(from) else from
			high = if high then high:Max(to) else to
		end
	end
	if not low or not high then
		return nil, nil
	end
	return CFrame.new((low + high) / 2), high - low
end

-- Render what Studio's camera sees: with args.instance (a path as the Studio tools take it; from
-- hosts before bridge 20, args.path), framed on what is there from the front and above, without the
-- selection outline; the camera and selection come back after. A GUI in StarterGui shows as it is,
-- since Edit mode draws those over the camera's view. With args.captures, a solo playtest client's
-- captures instead (see clientActions.render). Posts the images (see snapshots) to /upload.
local function render(args)
	if type(args.captures) == "table" then
		local shots = {}
		for _, taken in args.captures do
			if type(taken) ~= "table" or type(taken.content) ~= "string" then
				error("A client capture has no content id", 0)
			end
			local shot = snapshot(taken.width or args.width, taken.content)
			shot.label = if type(taken.label) == "string" then taken.label else nil
			shot.at = if type(taken.at) == "number" then taken.at else nil
			table.insert(shots, shot)
		end
		local only = args.captures[1]
		if #shots == 1 and type(only.camera) == "table" and #only.camera == 12 then
			checkFresh(`client {only.player}`, shots[1], CFrame.new(table.unpack(only.camera)))
		end
		postSnapshots(shots)
		return { images = #shots }
	end
	local target: Instance? = nil
	if type(args.instance) == "string" then
		target = Tools.resolve(args.instance)
	elseif type(args.path) == "table" then
		target = instanceAt(args.path)
	end
	if target and target:IsA("GuiBase2d") and target:IsDescendantOf(game:GetService("StarterGui")) then
		target = nil
	end
	local camera = workspace.CurrentCamera
	local saved, selected = camera.CFrame, Selection:Get()
	local savedFocus = camera.Focus
	if target then
		local frame: CFrame?, size: Vector3?
		if target:IsA("Model") then
			frame, size = target:GetBoundingBox()
		elseif target:IsA("BasePart") then
			frame, size = target.CFrame, target.Size
		else
			frame, size = partsBox(target)
		end
		if not frame or not size then
			error(`{Tools.pathOf(target)} holds no parts to frame; render a part, a model, or what holds them`, 0)
		end
		local distance = (size.Magnitude / 2) / math.sin(math.rad(camera.FieldOfView / 2))
		-- From the front and above, or from args.angle (bridge 23): degrees around from the front
		-- (90 the right side) and above.
		local from = Vector3.new(0.6, 0.5, -1)
		local angle = args.angle
		if type(angle) == "table" and type(angle[1]) == "number" and type(angle[2]) == "number" then
			local around, above = math.rad(angle[1]), math.rad(math.clamp(angle[2], -89, 89))
			from = Vector3.new(math.sin(around) * math.cos(above), math.sin(above), -math.cos(around) * math.cos(above))
		end
		local direction = frame:VectorToWorldSpace(from).Unit
		camera.CFrame = CFrame.lookAt(frame.Position + direction * distance, frame.Position)
		camera.Focus = CFrame.new(frame.Position)
		Selection:Set({})
		task.wait(0.2)
	end
	local shotFrom = camera.CFrame
	local ok, shots = pcall(if type(args.frames) == "number" then storyboard else snapshots, args)
	if target then
		camera.CFrame, camera.Focus = saved, savedFocus
		Selection:Set(selected)
	end
	if not ok then
		error(shots, 0)
	end
	if #shots == 1 and type(args.devices) ~= "table" and type(args.frames) ~= "number" then
		checkFresh("edit", shots[1], shotFrom)
	end
	postSnapshots(shots)
	return { images = #shots }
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

-- A synced script the user opened in Studio's editor opens in theirs instead, when Hangar's setting
-- says so (as Rojo's Open Scripts Externally): Hangar opens the file its tree maps the id to and
-- answers 200, and Studio's editor for it closes. With the setting off it answers 404.
local function scriptOpened(document: ScriptDocument)
	if document:IsCommandBar() then
		return
	end
	local id = Sync.idOf(document:GetScript())
	if id and post(`open/{bridgeId}`, { id = id }) then
		pcall(document.CloseAsync, document)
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

-- Bridge 18: a playtest's clients run Luau, Studio tools, renders and input for Hangar too. A client
-- cannot make HTTP requests, so the server's bridge passes commands on through a RemoteFunction
-- (CLIENT_REMOTE) and returns what the client answers. Each client's bridge invokes it once with
-- "ready", and the server marks that Player with CLIENT_ATTRIBUTE, so commands go only to clients
-- that can answer. Only the server can invoke a client, but in a playtest the game's own server
-- scripts could too, as they could the Output remote: the client runs what it is sent.
local CLIENT_REMOTE = "HangarClient"
local CLIENT_ATTRIBUTE = "HangarBridge"
-- How long a command waits for a client to be ready, and for its answer when the command names no
-- time of its own (see commandOf).
local CLIENT_WAIT = 10
local CLIENT_TIMEOUT = 50
-- A client's answer is waited for until CLIENT_MARGIN seconds before runWithin stops its command
-- (see commandOf), so a long run in a client gets the whole time the command has, and a client that
-- takes longer is reported before the command is stopped.
local CLIENT_MARGIN = 1

local clientRemote: RemoteFunction? = nil

-- In a playtest's server: make the remote and note each client that says it is ready.
local function relayClients()
	local remote = Instance.new("RemoteFunction")
	remote.Name = CLIENT_REMOTE
	remote.Archivable = false
	remote.OnServerInvoke = function(player: Player, what: any)
		if what == "ready" then
			player:SetAttribute(CLIENT_ATTRIBUTE, true)
		end
		return true
	end
	remote.Parent = game:GetService("ReplicatedStorage")
	clientRemote = remote
end

-- The player `who` names (any case), or for any other value the first whose client is ready.
-- Waits CLIENT_WAIT seconds for it to be ready, since a client's plugin loads after it joins.
local function clientOf(who: any): Player
	local named = if type(who) == "string" then string.lower(who) else nil
	local deadline = os.clock() + CLIENT_WAIT
	while true do
		local names = {}
		for _, player in Players:GetPlayers() do
			table.insert(names, player.Name)
			if (not named or string.lower(player.Name) == named) and player:GetAttribute(CLIENT_ATTRIBUTE) == true then
				return player
			end
		end
		if os.clock() >= deadline then
			local present = if #names > 0 then table.concat(names, ", ") else "none yet"
			error(
				if named
					then `No ready client is named {who}. Players: {present}`
					else `No client's Hangar bridge answers yet. Players: {present}`,
				0
			)
		end
		task.wait(0.1)
	end
end

-- When each client last said it is there (bridge 24), through the Output remote once a second.
local clientBeats: { [Player]: number } = {}
-- How long a client may go without a beat before calls to it are refused.
local CLIENT_SILENT = 10

-- Run `action` with `args` in `player`'s client and answer its value; errors with the client's.
local function invokeClient(player: Player, action: string, args: any, timeout: number?): any
	local remote = clientRemote
	if not remote then
		error("This bridge does not pass commands to clients", 0)
	end
	-- A client whose window closed keeps its Player a while; its calls would only time out. Only
	-- checked before the call: one this call keeps busy stops beating too.
	local beat = clientBeats[player]
	if beat and os.clock() - beat > CLIENT_SILENT then
		error(
			`{player.Name}'s client has not been heard from for {math.floor(os.clock() - beat)} seconds: its window `
				.. "closed, or a script that never yields froze it.",
			0
		)
	end
	local done, ok, value = false, false, nil :: any
	task.spawn(function()
		local called, reply = pcall(remote.InvokeClient, remote, player, action, args)
		if not called then
			ok, value = false, `{player.Name}'s client did not answer: {reply}`
		elseif type(reply) ~= "table" then
			ok, value = false, `{player.Name}'s client sent no answer`
		else
			ok, value = reply.ok == true, reply.value
		end
		done = true
	end)
	local current = commandOf[coroutine.running()]
	local ends = current and current.ends
	local allowed = timeout or (if ends then math.max(1, ends - CLIENT_MARGIN - os.clock()) else CLIENT_TIMEOUT)
	local deadline = os.clock() + allowed
	while not done and os.clock() < deadline do
		task.wait(0.05)
	end
	if not done then
		local longer = if action == "luau" then "Pass a longer timeout" else "Split long work into shorter calls"
		error(
			`{player.Name}'s client did not answer within {math.floor(allowed)} seconds, so Hangar stopped waiting; `
				.. `it may still run there. {longer}, or start it with task.spawn and read how it goes in later calls.`,
			0
		)
	elseif not ok then
		error(tostring(value), 0)
	end
	return value
end

-- In a playtest's server: run a command in the client `args.client` names (a player's name, or
-- true for the first ready one).
local function toClient(action: string, args: any): any
	local player = clientOf(args.client)
	args.client = nil
	return invokeClient(player, action, args)
end

-- In a playtest's server: put back each client's simulated device and network before it ends.
local function resetClients()
	for _, player in Players:GetPlayers() do
		if player:GetAttribute(CLIENT_ATTRIBUTE) == true then
			pcall(invokeClient, player, "reset", {}, 3)
		end
	end
end

-- In a multiplayer playtest's client: its last own render, each image as base64 RGBA, or its last
-- MicroProfiler capture as base64, until the server has read it (see clientActions.part).
local heldShots: { string } = {}

-- In a playtest's server: the `length` characters `player`'s client holds as its `index`th (see
-- clientActions.part), read in parts, a pause as long as each read between them (back-to-back large
-- reads were seen to drop a client). Takes the pause the last read set, and answers the next one's.
local function readHeld(player: Player, index: number, length: number, what: string, pause: number): (string, number)
	local parts, read = {}, 0
	while read < length do
		task.wait(pause)
		local started = os.clock()
		local part = invokeClient(player, "part", { shot = index, from = read + 1 })
		if type(part) ~= "string" or part == "" then
			error(`{player.Name}'s client stopped sending its {what}`, 0)
		end
		table.insert(parts, part)
		read += #part
		pause = os.clock() - started
	end
	return table.concat(parts), pause
end

-- In a playtest's client: what the server may pass on.
local clientActions = {
	luau = function(args)
		return luau(args)
	end,
	-- With args.hold, a MicroProfiler capture stays here for the server to read in parts (see
	-- serverActions.tool), and the summary says its length.
	tool = function(args)
		local result = Tools.run(args)
		if args.hold == true and type(result) == "table" and type(result.data) == "string" then
			heldShots = { result.data }
			result.length, result.data = #result.data, nil
		end
		return result
	end,
	-- Captures (see snapshots) for Edit mode to read, which a client cannot: their content ids and
	-- the width each is read at. Input then takes positions in it, unless it shows devices. With
	-- args.own (bridge 21, a multiplayer client, whose Studio has no Edit mode), images it read
	-- itself (see ownSnapshot) and holds for the server to read in parts: each one's size and length.
	render = function(args)
		-- A storyboard (bridge 21): its timed captures, as Edit mode reads them.
		if type(args.frames) == "number" then
			local player = (Players.LocalPlayer :: Player).Name
			return {
				captures = timed(args, function()
					return { content = capture(), width = args.width, player = player }
				end),
			}
		end
		local devices = type(args.devices) == "table" and #args.devices > 0
		if args.own == true then
			heldShots = {}
			local shots = snapshots(args, function(width)
				local shot = ownSnapshot(width)
				if not devices then
					checkFresh("own", shot, workspace.CurrentCamera.CFrame)
					Tools.state.viewScale = shot.scale
				end
				local rgba = buffer.tostring(EncodingService:Base64Encode(shot.pixels))
				table.insert(heldShots, rgba)
				return { width = shot.width, height = shot.height, length = #rgba }
			end)
			return { shots = shots }
		end
		local captures = snapshots(args, function(width)
			if not devices then
				Tools.state.viewScale = 1 / shrink(width, workspace.CurrentCamera.ViewportSize.X)
			end
			local content = capture()
			-- Where the camera was, so Edit mode can tell a repeated frame (see checkFresh).
			local camera = { workspace.CurrentCamera.CFrame:GetComponents() }
			return { content = content, width = width, camera = camera, player = (Players.LocalPlayer :: Player).Name }
		end)
		return { captures = captures }
	end,
	-- Bridge 21: CLIENT_PART characters of held image (or capture) args.shot from character args.from
	-- on. The last part lets it go.
	part = function(args)
		local rgba = heldShots[args.shot]
		if type(rgba) ~= "string" or type(args.from) ~= "number" then
			error("No render is held for that part", 0)
		end
		if args.from + CLIENT_PART > #rgba then
			heldShots[args.shot] = ""
		end
		return string.sub(rgba, args.from, args.from + CLIENT_PART - 1)
	end,
	reset = function()
		Tools.resetSimulation()
		return {}
	end,
}

-- `found` with the child of ReplicatedStorage named `name` of class `class` once there, without
-- polling.
local function whenReplicated(name: string, class: string, found: (Instance) -> ())
	local storage = game:GetService("ReplicatedStorage")
	local added: RBXScriptConnection? = nil
	local function check(child: Instance)
		if added == nil or child.Name ~= name or not child:IsA(class) then
			return
		end
		added:Disconnect()
		added = nil
		found(child)
	end
	added = storage.ChildAdded:Connect(check)
	local existing = storage:FindFirstChild(name)
	if existing then
		check(existing)
	end
end

-- In a playtest's client: answer the server's commands once an active server offers its remote.
local function serveServer()
	whenReplicated(CLIENT_REMOTE, "RemoteFunction", function(child)
		local remote = child :: RemoteFunction
		remote.OnClientInvoke = function(action: any, args: any)
			local handler = if type(action) == "string" then (clientActions :: any)[action] else nil
			if not handler then
				return { ok = false, value = `Unknown Hangar client action: {tostring(action)}` }
			end
			local ok, value = pcall(handler, if type(args) == "table" then args else {})
			return { ok = ok, value = if ok then value else tostring(value) }
		end
		pcall(remote.InvokeServer, remote, "ready")
	end)
end

-- Studio's setting that silences it while another window has the focus, on by default.
local FOCUS_SETTING = "Only Play Audio from Window in Focus"
-- When to turn that setting back on, while `hear` has it off.
local heardUntil: number? = nil

-- Turn the focus setting back on, where `hear` turned it off.
local function unhear()
	if heardUntil then
		heardUntil = nil
		(settings().Studio :: any)[FOCUS_SETTING] = true
	end
end

-- Play this Studio's sound for `args.seconds` at most even behind other windows, so a video of it has
-- sound, or without them as the user set it again. One that was off stays off. Studio follows the
-- setting as it next gains or loses the focus, which Hangar sees to.
local function hear(args)
	if not args.seconds then
		unhear()
		return {}
	end
	local studio = settings().Studio :: any
	if not heardUntil and not studio[FOCUS_SETTING] then
		return {}
	end
	heardUntil = math.max(heardUntil or 0, os.clock() + args.seconds)
	studio[FOCUS_SETTING] = false
	task.delay(args.seconds, function()
		if heardUntil and os.clock() >= heardUntil then
			unhear()
		end
	end)
	return {}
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
	-- The viewport's size in pixels, which Hangar crops a video of Studio's window to.
	viewport = function()
		local view = workspace.CurrentCamera.ViewportSize
		return { width = view.X, height = view.Y }
	end,
	hear = hear,
	-- Ask HangarRojo for args.ask: connect, disconnect, accept or abort.
	rojo = function(args)
		if type(args.ask) ~= "string" then
			error("rojo needs ask", 0)
		end
		markActive()
		askRojo(args.ask)
		return {}
	end,
	capture = captureRoots,
	restore = restoreBackup,
	-- Bridge 21: let this plugin take screenshots with StudioCaptureService, which a multiplayer
	-- client's render needs. Studio asks the user once and remembers; a playtest cannot ask. Answers
	-- {"allowed"}: false when the user or Studio's screenshot setting says no, nil when this Studio
	-- cannot ask.
	allowScreenshots = function()
		local found, service = pcall(function()
			return game:GetService("StudioCaptureService")
		end)
		if not found then
			return {}
		end
		local answered, ok, allowed = false, false, nil :: any
		task.spawn(function()
			ok, allowed = pcall(function()
				return service:RequestScreenshotPermissionAsync()
			end)
			answered = true
		end)
		local started = os.clock()
		while not answered and os.clock() - started < PERMISSION_WAIT do
			task.wait(0.1)
		end
		if not answered then
			error(
				"Studio asks in its window whether Hangar's plugin may take screenshots, which a multiplayer "
					.. "client's render needs. Answer there (lane open with hidden false shows a hidden Studio), "
					.. "then render again.",
				0
			)
		end
		return { allowed = if ok then allowed == true else nil }
	end,
	unsaved = unsaved,
	edits = editCounts,
	-- The instances an `unsaved` reply left unhashed, hashed, a page of args.ids at a time
	-- (Sync.unwrittenStates).
	unwrittenOf = function(args)
		return { entries = Sync.unwrittenStates(args.ids) }
	end,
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
		-- Whoever started it; the test args set for this one would stay for the next otherwise.
		if playing or not StudioTestService.EditModeActive then
			Tools.state.testArgs = nil
			error("A playtest already runs in this Studio. End it first with playtest stop.", 0)
		end
		-- Set to run with players, TestService makes Run open a server and client windows of their own,
		-- which this playtest would neither follow nor end.
		local ran, clients = pcall(function()
			local TestService = game:GetService("TestService")
			return if TestService.ExecuteWithStudioRun then TestService.NumberOfPlayers else 0
		end)
		if args.mode == "run" and ran and type(clients) == "number" and clients > 0 then
			Tools.state.testArgs = nil
			error(
				`TestService has ExecuteWithStudioRun on with NumberOfPlayers {clients}, so a server-only playtest would `
					.. `open {clients} client windows Hangar cannot follow or end. Test with players 2 or more instead, or `
					.. "set TestService's NumberOfPlayers to 0 or ExecuteWithStudioRun off.",
				0
			)
		end
		playing, players, playtestError = args.mode, count, nil
		markActive()
		-- Test args the agent set for this playtest (Tools' test), which game scripts read with
		-- GetTestArgs; what the playtest ends with is kept for the agent to read after.
		local testArgs = if Tools.state.testArgs ~= nil then Tools.state.testArgs else {}
		Tools.state.testArgs, Tools.state.lastResult = nil, nil
		task.spawn(function()
			local ok, problem = pcall(function()
				if args.mode == "play" then
					return StudioTestService:ExecutePlayModeAsync(testArgs)
				elseif args.mode == "run" then
					return StudioTestService:ExecuteRunModeAsync(testArgs)
				else
					return StudioTestService:ExecuteMultiplayerTestAsync(count, testArgs)
				end
			end)
			playing, players = nil, 0
			Tools.state.lastResult = if ok then encodable(problem) else nil
			markActive()
			if not ok then
				playtestError = tostring(problem)
				warn(`Hangar could not run the playtest: {problem}`)
			end
			wake()
		end)
		return { started = args.mode }
	end,
}

-- What Hangar can ask of a playtest server's bridge.
local serverActions = {
	-- With args.client, in that client (bridge 18).
	luau = function(args)
		return if args.client ~= nil then toClient("luau", args) else luau(args)
	end,
	-- A client's MicroProfiler recording is read from it in parts and posted to /upload with its
	-- summary, as Edit mode and a server post theirs; starting one posts nothing.
	tool = function(args)
		if args.client == nil then
			return Tools.run(args)
		elseif args.tool ~= "microprofiler" or args.data ~= nil or args.record == "start" then
			return toClient("tool", args)
		end
		local player = clientOf(args.client)
		args.client, args.hold = nil, true
		local result = invokeClient(player, "tool", args)
		if type(result) ~= "table" then
			error(`{player.Name}'s client sent no MicroProfiler summary`, 0)
		end
		if result.length ~= nil then
			if type(result.length) ~= "number" or result.length > MAX_UPLOAD_BYTES then
				error(`{player.Name}'s client sent an unreadable capture`, 0)
			end
			result.data = readHeld(player, 1, result.length, "capture", 0)
			result.length = nil
		end
		local posted, problem = upload(result)
		if not posted then
			error(`Hangar did not take the capture: {problem}`, 0)
		end
		return { posted = true }
	end,
	-- With args.own (bridge 21), a multiplayer client's own images, read from it in parts (see
	-- readHeld), and posted to /upload as Edit mode's render posts them.
	render = function(args)
		if args.own ~= true then
			return toClient("render", args)
		end
		local player = clientOf(args.client)
		args.client = nil
		local taken = invokeClient(player, "render", args)
		if type(taken) ~= "table" or type(taken.shots) ~= "table" then
			error(`{player.Name}'s client sent no images`, 0)
		end
		local images, pause = {}, 0
		for index, shot in taken.shots do
			if type(shot) ~= "table" or type(shot.length) ~= "number" or shot.length > MAX_UPLOAD_BYTES then
				error(`{player.Name}'s client sent an unreadable image`, 0)
			end
			local rgba
			rgba, pause = readHeld(player, index, shot.length, "image", pause)
			local label = if type(shot.label) == "string" then shot.label else nil
			table.insert(images, { width = shot.width, height = shot.height, rgba = rgba, label = label })
		end
		local posted, problem = upload({ images = images })
		if not posted then
			error(`Hangar did not take the render: {problem}`, 0)
		end
		return { images = #images }
	end,
	-- End this playtest, after the answer is on its way, with the value Tools' test set. Clients
	-- put back what they simulated first.
	stop = function()
		resetClients()
		-- EndTest takes no nil: without a value the playtest would not end.
		local value = Tools.state.endValue
		task.delay(STOP_DELAY, function()
			StudioTestService:EndTest(if value == nil then {} else value)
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

-- `run` in a thread of its own, stopped COMMAND_MARGIN before `command.seconds` (how long Hangar
-- waits), when it names them: code that never returns (a WaitForChild on nothing, an InvokeClient
-- nobody answers) then cannot hold up the poll loop. A stopped Studio tool's undo step is undone.
local function runWithin(handlers, command)
	local limit = tonumber(command.seconds)
	local seconds = if limit then math.max(1, limit - COMMAND_MARGIN) else nil
	if not seconds then
		return run(handlers, command)
	end
	local caller = coroutine.running()
	local answer = nil
	local ends = os.clock() + seconds
	local worker = task.spawn(function()
		commandOf[coroutine.running()] = { id = command.id, ends = ends }
		local result = run(handlers, command)
		if answer == nil then
			answer = result
			if coroutine.status(caller) == "suspended" then
				task.spawn(caller)
			end
		end
	end)
	if answer ~= nil then
		return answer
	end
	local timer = task.delay(seconds, function()
		if answer == nil then
			answer = {
				id = command.id,
				ok = false,
				value = `It ran past {seconds} seconds, so Hangar stopped it. `
					.. (
						if command.action == "luau"
							then "Pass a longer timeout, or start long work with task.spawn and read how it goes in later calls."
							else "Split long work into shorter calls."
					),
			}
			pcall(task.cancel, worker)
			pcall(Sync.cancelBatch, worker)
			pcall(Tools.cancel)
			if command.action == "luau" then
				luauStep()
			end
			task.spawn(caller)
		end
	end)
	coroutine.yield()
	pcall(task.cancel, timer)
	return answer
end

-- Whether the bridge is still loaded; the poll loop ends when it unloads.
local loaded = true
-- Counts connections; a poll loop ends when Disconnect starts a new one.
local session = 0
-- Shows a poll's answer (nil: the host did not answer) in the widget, set up once it exists, with
-- who holds the Team Create sync lock.
local showAnswer: (body: any?, lockedBy: string?) -> () = function() end
-- Why the last hydrate or patch failed, for the widget, until a later one works.
local syncProblem: string? = nil

-- Post a batch of this Studio's edits to Hangar and answer its reply: new ids for what was renamed,
-- moved and added, and what was not written. A batch too large to send goes edit by edit, each
-- reply counted back to its place in the batch. nil when Hangar's answer is lost, even to part of
-- the batch: Sync then matches the files again, and counts the batch's edits as not written until
-- closing checks them against the files.
local function sendChanges(changes: { any }): any?
	local encoded, json = pcall(HttpService.JSONEncode, HttpService, { synced = synced, changes = changes })
	if not encoded or #json > MAX_CHANGES_BYTES then
		if #changes == 1 then
			if not encoded then
				return nil
			end
			return { skipped = { "an edit: it is too large to send" }, unwritten = { 1 }, studioOnly = { 1 } }
		end
		local merged = { remap = {}, adopted = {}, skipped = {}, unwritten = {}, studioOnly = {} }
		for index, change in changes do
			local reply = sendChanges({ change })
			if type(reply) ~= "table" then
				return nil
			end
			for _, pair in reply.remap or {} do
				table.insert(merged.remap, pair)
			end
			for _, entry in reply.adopted or {} do
				table.insert(merged.adopted, { change = index, ids = entry.ids })
			end
			for _, line in reply.skipped or {} do
				table.insert(merged.skipped, line)
			end
			-- Its one change is this batch's `index`th.
			if type(reply.unwritten) == "table" and next(reply.unwritten) ~= nil then
				table.insert(merged.unwritten, index)
			end
			if type(reply.studioOnly) == "table" and next(reply.studioOnly) ~= nil then
				table.insert(merged.studioOnly, index)
			end
		end
		return merged
	end
	local ok, response = pcall(HttpService.RequestAsync, HttpService, {
		Url = url(`changes/{bridgeId}`),
		Method = "POST",
		Headers = headers(),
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
-- How many divergences of each kind a poll Hangar refused as too large sends again (see `trimmed`).
local TRIMMED_DIVERGENCES = 100
-- Whether the Output has said a poll was too large, which it says once a session.
local warnedTooLarge = false

-- A hydrate's divergences cut to the first TRIMMED_DIVERGENCES of each kind and marked capped, so
-- Hangar lists the rest once these are resolved. Nil when no list is longer.
local function trimmed(diverged: Sync.Diverged): Sync.Diverged?
	local function first(list: { any }): { any }
		return table.move(list, 1, math.min(#list, TRIMMED_DIVERGENCES), 1, {})
	end
	local longest = math.max(#diverged.differs, #diverged.missing, #diverged.extra)
	if longest <= TRIMMED_DIVERGENCES then
		return nil
	end
	return {
		differs = first(diverged.differs),
		details = if diverged.details then first(diverged.details) else nil,
		missing = first(diverged.missing),
		extra = first(diverged.extra),
		capped = true,
	}
end

-- In a playtest's server: whether it keeps the user's cursor, as Hangar's last answer said (nil
-- before the first), and how a poll hands it each answer's (see keepCursorWhileHidden).
local keepingCursor: boolean? = nil
local takeKeepCursor: (answer: boolean?) -> boolean = function()
	return false
end

-- `answer`, or why it cannot go with a poll when it is too large for one.
local function sendable(answer: any): any
	local encoded, json = pcall(HttpService.JSONEncode, HttpService, answer)
	if encoded and #json <= MAX_POLL_BYTES then
		return answer
	end
	return {
		id = answer.id,
		ok = false,
		value = if encoded
			then `The result is too large to send ({#json} bytes; at most {MAX_POLL_BYTES}). Return less.`
			else `The result could not be sent: {json}`,
	}
end

-- Whether taking the project's IDs failed, so it warns once.
local placeIdsRefused = false

-- Take the project's placeId and gameId as this place's own (hangar-sync serve, as rojo serve
-- gives them), so DataStores and other services answer as in that experience.
local function takePlaceIds(ids: any)
	local ok, problem = pcall(function()
		if type(ids.game) == "number" and ids.game ~= game.GameId then
			game:SetUniverseId(ids.game)
		end
		if type(ids.place) == "number" and ids.place ~= game.PlaceId then
			game:SetPlaceId(ids.place)
		end
	end)
	if not ok and not placeIdsRefused then
		placeIdsRefused = true
		warn(`Hangar could not give this place the project's placeId and gameId: {problem}`)
	end
end

-- Whether the Output has said why a request to Hangar failed, which it says once a session.
local warnedRefused = false
-- Why the last request to Hangar failed, when Studio refused it rather than finding nothing on the
-- port (bridge 24), or Hangar refused a Studio on another machine its pairing code: the widget
-- shows it while it waits for an answer.
local refusedWhy: string? = nil

-- Note why a request to Hangar failed, or that it went through.
local function noteRefusal(ok: boolean, response: any)
	local problem = nil
	if not ok then
		local text = tostring(response)
		-- While Hangar is not running the connection fails, as expected.
		if not string.find(text, "ConnectFail", 1, true) and not string.find(text, "NetFail", 1, true) then
			problem = `Studio refused the request: {text}`
		end
	elseif response.StatusCode == 403 then
		local decoded, reply = pcall(HttpService.JSONDecode, HttpService, response.Body)
		problem = if decoded and type(reply) == "table" and type(reply.error) == "string"
			then reply.error
			else "Hangar refused the request."
	end
	refusedWhy = problem
	if problem and not warnedRefused then
		warnedRefused = true
		warn(`Hangar Sync could not reach Hangar: {problem}`)
	end
end

local function poll(context: string, mine: number)
	polling = true
	local edit = context == "edit"
	-- A playtest's server applies file changes too, when Hangar sends them (playtest sync).
	local syncing = edit or context == "server"
	-- A playtest's server runs several commands at once (bridge 25), each in a thread of its own: a
	-- poll brings the results of those that ended since the last, says which still run, and goes
	-- at once when one ends (wake). Edit mode runs one at a time, since its commands sync.
	local several = context == "server"
	local running: { [number]: boolean } = {}
	local finished: { any } = {}
	-- Whether a poll is out: a command that ends meanwhile wakes it; otherwise the next one says.
	local out = false
	local result = nil
	local syncError: string? = nil
	-- Why this Studio must match the files again (see Sync.takeRematch), until a poll delivers it.
	local rematch: string? = nil
	local hydrated: Sync.Counts? = nil
	local diverged: Sync.Diverged? = nil
	-- Polls in a row Hangar did not answer.
	local misses = 0
	while loaded and session == mine do
		local started = os.clock()
		if edit then
			task.spawn(sendRemovals)
			rematch = rematch or Sync.takeRematch()
		end
		local report = {
			context = context,
			placeId = game.PlaceId,
			placeName = placeName(),
			status = status(),
			result = result,
			idle = math.floor(os.clock() - lastActivity),
			synced = synced,
			syncError = syncError,
			rematch = rematch,
			hydrated = hydrated,
			diverged = diverged,
			gameId = game.GameId,
			lockedBy = if edit then syncLock() else nil,
			keepCursor = if edit then keepCursorNext elseif context == "server" then keepingCursor == true else nil,
		}
		local sending: { any }? = nil
		if several then
			local ids = {}
			for id in running do
				table.insert(ids, id)
			end
			sending, finished = finished, {}
			report.results, report.running = sending, ids
		end
		local encoded, json = pcall(HttpService.JSONEncode, HttpService, report)
		-- Results that ended together go over several polls when one would be too large.
		while sending and #sending > 1 and encoded and #json > MAX_POLL_BYTES do
			table.insert(finished, 1, table.remove(sending))
			encoded, json = pcall(HttpService.JSONEncode, HttpService, report)
		end
		if result and (not encoded or #json > MAX_POLL_BYTES) then
			local problem = if encoded
				then `The result is too large to send ({#json} bytes; at most {MAX_POLL_BYTES}). Return less.`
				else `The result could not be sent: {json}`
			report.result = { id = result.id, ok = false, value = problem }
			json = HttpService:JSONEncode(report)
		end
		out = true
		local ok, response = pcall(HttpService.RequestAsync, HttpService, {
			Url = url(`bridge/{bridgeId}`),
			Method = "POST",
			Headers = headers(),
			Body = json,
		})
		out = false
		local body = nil
		if session ~= mine then
			break -- disconnected while the poll was held
		end
		local delivered = ok and response.Success
		noteRefusal(ok, response)
		if ok and response.Success then
			local decoded, value = pcall(HttpService.JSONDecode, HttpService, response.Body)
			body = if decoded and type(value) == "table" then value else nil
			-- Delivered; a failed poll sends them again.
			result, syncError, rematch, hydrated, diverged = nil, nil, nil, nil, nil
		end
		-- Hangar refused the poll as too large: send it again at once without what made it so (a
		-- command's result, or the most divergences), when there is something to leave out.
		local shrunk = false
		if ok and response.StatusCode == 413 then
			if result and result.ok ~= false then
				result = { id = result.id, ok = false, value = "The result was too large for Hangar to take. Return less." }
				shrunk = true
			end
			for index, sent in sending or {} do
				if sent.ok ~= false then
					sending[index] = { id = sent.id, ok = false, value = "The result was too large for Hangar to take. Return less." }
					shrunk = true
				end
			end
			local fewer = if diverged then trimmed(diverged) else nil
			if fewer then
				diverged, shrunk = fewer, true
			end
			if shrunk and not warnedTooLarge then
				warnedTooLarge = true
				warn("Hangar could not take a poll this large, so it was sent again with less.")
			end
		end
		if sending and not delivered then
			-- They go again with the next poll, before those that ended meanwhile.
			table.move(finished, 1, #finished, #sending + 1, sending)
			finished = sending
		end
		misses = if body or shrunk then 0 else misses + 1
		if syncing and body and body.hydrate ~= nil then
			local matched, counts, found = pcall(Sync.hydrate, body.hydrate, body.hydrateKeys)
			if matched then
				-- A new map: revisions applied before it belong to an earlier tree.
				hydrated, synced, diverged, syncProblem = counts, nil, found, nil
				-- What another tool wrote before Hangar took over, such as in another sync mode.
				forgetOther()
			else
				syncError = `Hydrate failed: {counts}`
				syncProblem = syncError
			end
		end
		if edit and body and body.owned ~= nil then
			Sync.setOwned(body.owned)
		end
		if syncing and body and body.sync ~= nil then
			local applied, revision = pcall(Sync.apply, body.sync)
			if applied then
				synced, syncProblem = revision, nil
			else
				syncError = tostring(revision)
				syncProblem = syncError
			end
		end
		if edit and body and body.writeback == true and Sync.ready() then
			Sync.watch(sendChanges)
		elseif edit and body and body.writeback == false then
			-- Edits are only noted then, so closing a lane never loses them.
			Sync.watch(nil)
		end
		if edit and body then
			offerRojo(body.rojo)
		end
		if edit and body and type(body.placeIds) == "table" then
			takePlaceIds(body.placeIds)
		end
		local keepChanged = false
		if edit then
			showAnswer(body, report.lockedBy)
			-- Only a host that syncs this Studio makes its synced instances the files'.
			Tools.setHostSyncs(body ~= nil and body.revision ~= nil)
			local keep = body ~= nil and body.keepCursor == true
			keepChanged = keep ~= keepCursorNext
			keepCursorNext = keep
		elseif context == "server" then
			-- nil when Hangar did not answer.
			keepChanged = takeKeepCursor(if body then body.keepCursor == true else nil)
		end
		if body and type(body.command) == "table" and several then
			local command = body.command
			running[command.id] = true
			task.spawn(function()
				local answer = sendable(runWithin(serverActions, command))
				running[command.id] = nil
				table.insert(finished, answer)
				if out then
					wake()
				end
			end)
		elseif body and type(body.command) == "table" then
			result = runWithin(if edit then actions else serverActions, body.command)
		elseif body == nil and not shrunk then
			-- Hangar is not running: ask again, further apart the longer it stays away.
			task.wait(math.min(RETRY_SECONDS * 2 ^ (misses - 1), MAX_RETRY_SECONDS))
		elseif
			os.clock() - started < 1
			and body.sync == nil
			and body.hydrate == nil
			and not keepChanged
			and body.woken ~= true
		then
			-- Hangar did not hold the poll. It answers at once when keepCursor changes, and when asked to.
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
			Headers = headers(),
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
		clientBeats[player] = os.clock()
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
		-- So the server can tell a client that is gone from one that is busy (see invokeClient).
		task.spawn(function()
			while remote.Parent do
				remote:FireServer({})
				task.wait(1)
			end
		end)
	end
	added = storage.ChildAdded:Connect(found)
	local existing = storage:FindFirstChild(OUTPUT_REMOTE)
	if existing then
		found(existing)
	end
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

-- In a playtest's server, for as long as it runs: while Hangar says to keep the cursor (its Studio
-- is hidden, or its agent asked, as the keep cursor setting allows), flag each player, as when an
-- agent hides the Studio mid-playtest. Once Hangar says otherwise or is gone, the flags go, or turn
-- false in a playtest with the early unlock script, whose client keeps the mouse free until it is
-- told. The button is there before the flag, so the client adopts it. Hangar's answer comes with
-- each poll (takeKeepCursor), which answers whether it changed.
local function keepCursorWhileHidden()
	local early = game:GetService("ReplicatedFirst"):FindFirstChild(EARLY_UNLOCK_NAME) ~= nil
	local misses = 0
	local function flag(player: Player)
		local keeping = keepingCursor
		local playerGui = player:FindFirstChildOfClass("PlayerGui")
		local screen = playerGui and playerGui:FindFirstChild(KEEP_CURSOR_ATTRIBUTE)
		if keeping and playerGui and not screen then
			modalGui().Parent = playerGui
		end
		player:SetAttribute(KEEP_CURSOR_ATTRIBUTE, if early then keeping else keeping or nil)
		if not keeping and screen then
			screen:Destroy()
		end
	end
	Players.PlayerAdded:Connect(flag)
	takeKeepCursor = function(answer: boolean?): boolean
		misses = if answer == nil then misses + 1 else 0
		local keep = if answer ~= nil then answer elseif misses < HIDDEN_RECHECK_MISSES then keepingCursor else false
		if keep == keepingCursor then
			return false
		end
		keepingCursor = keep
		for _, player in Players:GetPlayers() do
			flag(player)
		end
		return true
	end
end

-- In a playtest's client: while the local player is flagged, keep the modal button in PlayerGui and
-- undo every mouse lock, so Studio leaves the user's cursor alone. The game's own UI code may clear
-- PlayerGui or turn its ScreenGuis off, so a removed button is made again and a disabled one enabled.
local function freeMouseWhileFlagged()
	-- The signal's Wait gives no value, so LocalPlayer is read again after it.
	while not Players.LocalPlayer do
		Players:GetPropertyChangedSignal("LocalPlayer"):Wait()
	end
	local player = Players.LocalPlayer :: Player
	local playerGui = player:WaitForChild("PlayerGui")
	local early = game:GetService("ReplicatedFirst"):FindFirstChild(EARLY_UNLOCK_NAME)
	-- Unflagged means no, except until the server's first answer in a playtest that started unlocked.
	local function keeps(): boolean
		local flag = player:GetAttribute(KEEP_CURSOR_ATTRIBUTE)
		return flag == true or flag == nil and early ~= nil
	end
	local gui: ScreenGui? = nil
	-- On the change itself: a lock set as the right button goes down moves the cursor before the next
	-- frame. The modal button still covers a game that locks again past the cap.
	local unlocks = 0
	local function unlock()
		if
			keeps()
			and UserInputService.MouseBehavior ~= Enum.MouseBehavior.Default
			and unlocks < MAX_UNLOCKS_PER_FRAME
		then
			unlocks += 1
			UserInputService.MouseBehavior = Enum.MouseBehavior.Default
		end
	end
	UserInputService:GetPropertyChangedSignal("MouseBehavior"):Connect(unlock)
	-- A lock left past the cap changes nothing more, so it is undone here.
	RunService.Heartbeat:Connect(function()
		unlocks = 0
		unlock()
	end)
	local function update()
		-- Not while the playtest ends and takes PlayerGui with it.
		if not playerGui:IsDescendantOf(game) then
			return
		end
		unlock()
		local keep = keeps()
		if keep and not gui then
			local screen = (playerGui:FindFirstChild(KEEP_CURSOR_ATTRIBUTE) or modalGui()) :: ScreenGui
			gui = screen
			screen.Enabled = true
			screen:GetPropertyChangedSignal("Enabled"):Connect(function()
				screen.Enabled = true
			end)
			screen.AncestryChanged:Connect(function()
				if gui == screen and screen.Parent ~= playerGui then
					gui = nil
					-- Moved elsewhere by the game: made again, so this one goes.
					task.defer(function()
						screen:Destroy()
						update()
					end)
				end
			end)
			screen.Parent = playerGui
		elseif not keep then
			local screen = gui or playerGui:FindFirstChild(KEEP_CURSOR_ATTRIBUTE)
			gui = nil
			if screen then
				screen:Destroy()
			end
		end
	end
	player:GetAttributeChangedSignal(KEEP_CURSOR_ATTRIBUTE):Connect(update)
	update()
	-- Taken over from here on.
	if early then
		early:Destroy()
	end
end

-- In Edit mode: as a solo playtest starts while a playtest keeps the cursor, put the early unlock
-- script in the place just long enough for Studio to copy it. EditModeActive turns false before Studio
-- makes that copy, and stays true for a multiplayer playtest. Hangar Sync never sees the script, and
-- in Team Create, where collaborators would, it is left out.
local function unlockPlaytestsEarly(): RBXScriptConnection
	local replicatedFirst = game:GetService("ReplicatedFirst")
	local function remove()
		local left = replicatedFirst:FindFirstChild(EARLY_UNLOCK_NAME)
		if left then
			Sync.quietly(function()
				left:Destroy()
			end)
		end
	end
	remove() -- from a Studio that crashed as a playtest started
	return StudioTestService:GetPropertyChangedSignal("EditModeActive"):Connect(function()
		remove()
		if StudioTestService.EditModeActive or not keepCursorNext or #Players:GetPlayers() > 0 then
			return
		end
		local early = Instance.new("LocalScript")
		early.Name = EARLY_UNLOCK_NAME
		early.Source = EARLY_UNLOCK
		Sync.quietly(function()
			early.Parent = replicatedFirst
		end)
		task.delay(EARLY_UNLOCK_SECONDS, function()
			Sync.quietly(function()
				early:Destroy()
			end)
		end)
	end)
end

-- Take the one-time token out of a place file Hangar built, so it is never saved or published.
local function takeToken(): string?
	local storage = game:GetService("ServerStorage")
	local token = storage:GetAttribute(TOKEN_ATTRIBUTE)
	if token == nil then
		return nil
	end
	setMarker(TOKEN_ATTRIBUTE, nil)
	return if type(token) == "string" then token else nil
end

-- Whether this place file was built over the published place, taken out with the token at load.
local overPublished = false


-- POST `body` to Hangar's `path` and answer its JSON reply, or nil when there is none.
local function ask(path: string, body: any): { [string]: any }?
	local ok, response = pcall(HttpService.RequestAsync, HttpService, {
		Url = url(path),
		Method = "POST",
		Headers = headers(),
		Body = HttpService:JSONEncode(body),
	})
	-- A refusal would otherwise leave the bridge asking in silence.
	noteRefusal(ok, response)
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

-- What HangarRojo reports of Rojo, which the poll passes on (see rojoStatus).
local ROJO_REPORTED = { Status = true, At = true, Error = true, Pending = true }

-- Report Rojo's state as HangarRojo changes it, and send what Rojo removed as soon as there is some,
-- rather than with the next poll. HangarRojo makes its folder again when the Rojo plugin reloads.
local function watchRojo()
	local function follow(folder: Instance)
		local seen: { [string]: any } = {}
		table.insert(
			connections,
			folder.AttributeChanged:Connect(function(name: string)
				local value = folder:GetAttribute(name)
				if name == "Removed" then
					task.spawn(sendRemovals)
				elseif ROJO_REPORTED[name] and value ~= seen[name] then
					seen[name] = value
					wake()
				end
			end)
		)
	end
	local folder = rojoFolder()
	if folder then
		follow(folder)
	end
	table.insert(
		connections,
		game:GetService("CoreGui").ChildAdded:Connect(function(child: Instance)
			if child.Name == ROJO_FOLDER then
				follow(child)
				wake()
			end
		end)
	)
end

-- Start an active bridge in Edit mode: take the place's sync ids, then poll and forward Output.
local function startEdit()
	keepPlaceName()
	Sync.collect(overPublished, EXPORTED, terrainSum)
	local history = game:GetService("ChangeHistoryService")
	table.insert(connections, forwardOutput("edit"))
	table.insert(connections, Selection.SelectionChanged:Connect(markActive))
	table.insert(connections, Selection.SelectionChanged:Connect(selectionChanged))
	table.insert(connections, ScriptEditorService.TextDocumentDidOpen:Connect(scriptOpened))
	table.insert(connections, history.OnRecordingFinished:Connect(markActive))
	table.insert(connections, history.OnRecordingFinished:Connect(noteStep))
	table.insert(connections, history.OnUndo:Connect(markActive))
	table.insert(connections, history.OnRedo:Connect(markActive))
	skipStep()
	table.insert(connections, history.OnUndo:Connect(skipStep))
	table.insert(connections, history.OnRedo:Connect(skipStep))
	table.insert(connections, unlockPlaytestsEarly())
	-- What the poll reports: a playtest the user starts or stops, Rojo's state, and in Team Create
	-- who holds the sync lock as collaborators come and go.
	table.insert(connections, StudioTestService:GetPropertyChangedSignal("EditModeActive"):Connect(wake))
	table.insert(connections, Players.PlayerAdded:Connect(wake))
	table.insert(connections, Players.PlayerRemoving:Connect(wake))
	watchRojo()
	task.spawn(poll, "edit", session)
end

-- Whether this is an active playtest's server, which tells Hangar as it ends.
local serving = false

-- Start an active playtest's server: relay its clients' Output and commands, poll, and keep the
-- user's cursor where it is while Hangar says so.
local function startServer()
	serving = true
	relayClientOutput()
	relayClients()
	table.insert(connections, forwardOutput("server"))
	-- How many players it has, which its poll reports.
	table.insert(connections, Players.PlayerAdded:Connect(wake))
	table.insert(connections, Players.PlayerRemoving:Connect(wake))
	keepCursorWhileHidden()
	task.spawn(poll, "server", session)
end

plugin.Unloading:Connect(function()
	loaded = false
	Sync.unwatch()
	pcall(Tools.resetSimulation)
	pcall(unhear)
	-- The playtest ended (Stop in Studio, EndTest, an error): its server is gone at once for Hangar,
	-- and calls waiting on it fail now instead of at their timeout.
	if serving then
		task.spawn(ask, `disconnect/{bridgeId}`, {})
	end
	if RunService:IsEdit() then
		pcall(offerRojo, nil)
		pcall(releaseLock)
	end
	for _, connection in connections do
		connection:Disconnect()
	end
end)

local storage = game:GetService("ServerStorage")
if not RunService:IsEdit() then
	if RunService:IsServer() then
		-- A place saved by an older bridge may still carry ACTIVE_ATTRIBUTE; the host decides.
		hangarPort = portIn(storage) or DEFAULT_PORT_HANGAR
		hangarHost = hostIn(storage:GetAttribute(HOST_ATTRIBUTE)) or "localhost"
		hangarCode = savedCode()
		task.spawn(function()
			local reply = ask("serves", { placeId = game.PlaceId, context = "server" })
			if reply and reply.serves == true and loaded then
				startServer()
			end
		end)
	else
		-- Only listens for what an active playtest's server offers; no requests.
		task.spawn(freeMouseWhileFlagged)
		task.spawn(forwardClientOutput)
		task.spawn(serveServer)
	end
	return
end

local stamped = portIn(storage)
local token = takeToken()
if storage:GetAttribute(BASE_ATTRIBUTE) ~= nil then
	overPublished = storage:GetAttribute(BASE_ATTRIBUTE) == "published"
	setMarker(BASE_ATTRIBUTE, nil)
end
local coreGui = game:GetService("CoreGui")
local remembered = coreGui:GetAttribute(ACTIVE_ATTRIBUTE) == true
-- Kept on CoreGui too, so a reloaded plugin (an updated bridge) still knows a published lane where
-- `shared` lost its record (see Sync.collect).
if overPublished then
	coreGui:SetAttribute(BASE_ATTRIBUTE, "published")
end
overPublished = coreGui:GetAttribute(BASE_ATTRIBUTE) == "published"
-- Left by an older bridge's active Studio whose place was saved.
if storage:GetAttribute(ACTIVE_ATTRIBUTE) ~= nil then
	setMarker(ACTIVE_ATTRIBUTE, nil)
end
if storage:GetAttribute(PORT_ATTRIBUTE) ~= nil then
	setMarker(PORT_ATTRIBUTE, nil)
end
if storage:GetAttribute(HOST_ATTRIBUTE) ~= nil then
	setMarker(HOST_ATTRIBUTE, nil)
end
-- After an undo, a redo, or a cancelled recording (a failed patch or tool change), which also takes
-- back unrecorded writes since the last undo step. For the plugin's whole life, unlike
-- `connections`, which Disconnect drops: removals stay held too.
local history = game:GetService("ChangeHistoryService")
local function restore()
	task.defer(function()
		holdMarkers()
		Sync.unstamp()
	end)
end
history.OnUndo:Connect(restore)
history.OnRedo:Connect(restore)
-- A lane's Terrain is checked after each undo step that may have changed it (see Sync.checkTerrain).
history.OnRecordingFinished:Connect(Sync.stepped)
-- Closing's change stamp counts each undo step, undo and redo as an edit (see Sync.edits).
history.OnRecordingFinished:Connect(Sync.edited)
history.OnUndo:Connect(Sync.edited)
history.OnRedo:Connect(Sync.edited)
-- Typing in a script is no undo step, so it counts by itself.
ScriptEditorService.TextDocumentDidChange:Connect(function(document: ScriptDocument)
	if not document:IsCommandBar() then
		Sync.edited()
	end
end)
history.OnRecordingFinished:Connect(function(_, _, _, operation)
	if operation == Enum.FinishRecordingOperation.Cancel then
		restore()
	end
end)
hangarPort = if remembered then portIn(coreGui) or DEFAULT_PORT_HANGAR else stamped or DEFAULT_PORT_HANGAR
if remembered then
	hangarHost, hangarCode = hostIn(coreGui:GetAttribute(HOST_ATTRIBUTE)) or "localhost", savedCode()
end
-- The port the widget connects to, remembered between Studio sessions.
local PORT_SETTING = "HangarPort"
local function validPort(value: any): boolean
	return type(value) == "number" and value >= 1 and value <= 65535 and value % 1 == 0
end
local function savedPort(): number
	local value = plugin:GetSetting(PORT_SETTING)
	return if validPort(value) then value else DEFAULT_PORT_HANGAR
end
-- On CoreGui after Disconnect, so this Studio stays disconnected, a reloaded plugin too, until it
-- closes or the user connects again.
local OFF_ATTRIBUTE = "HangarOff"

local active = false
-- The last poll's answer (nil until the host answers), who holds the Team Create sync lock,
-- whether a Use files / Keep Studio choice is on its way, the host and project of the last answer
-- (so a host that stops answering is named), and a port that was not one.
local answer: { [string]: any }? = nil
local lockedBy: string? = nil
local choosing = false
local lastHost: string?, lastProject: string? = nil, nil
local portProblem: string? = nil

local function count(value: any): number
	return if type(value) == "number" then value else 0
end

-- The first line of `text`, at most `most` characters.
local function firstLine(text: string, most: number): string
	local line = string.match(text, "^[^\n]*") or text
	local cut = utf8.offset(line, most + 1)
	return if cut then string.sub(line, 1, cut - 1) .. "..." else line
end

-- "3 changed · 1 only in Studio": the first-connect differences, leaving out what is none.
local function differences(pending: { [string]: any }): string
	local parts = {}
	local kinds = {
		{ pending.differs, "changed" },
		{ pending.filesOnly, "only in files" },
		{ pending.studioOnly, "only in Studio" },
	}
	for _, part in kinds do
		if count(part[1]) > 0 then
			table.insert(parts, `{count(part[1])} {part[2]}`)
		end
	end
	-- The first few (bridge 24): where each is, and what differs.
	local lines = { table.concat(parts, " · ") }
	local marks = { differs = "Changed", filesOnly = "Only in files", studioOnly = "Only in Studio" }
	if type(pending.examples) == "table" then
		for _, example in pending.examples do
			if type(example) == "table" and type(example.instance) == "string" then
				local line = `{marks[example.kind] or "Differs"}: {example.instance}`
				if type(example.detail) == "string" then
					line ..= `, {firstLine(example.detail, 80)}`
				end
				table.insert(lines, line)
			end
		end
	end
	return table.concat(lines, "\n")
end

-- What the widget shows for the connection as it is now.
local function view(): Widget.View
	if not active then
		return {
			tone = if portProblem then "error" else "off",
			title = "Not connected",
			state = portProblem or "Hangar connects on its own while it runs. hangar-sync serve needs Connect.",
			controls = "connect",
		}
	end
	if answer == nil then
		if refusedWhy then
			return {
				tone = "error",
				title = lastProject or lastHost or "Connecting",
				state = `{firstLine(refusedWhy, 160)} Retrying.`,
				detail = address(),
				controls = "stop",
			}
		end
		if lastHost then
			return {
				tone = "busy",
				title = lastProject or lastHost,
				state = `{lastHost} stopped answering. Retrying.`,
				detail = address(),
				controls = "stop",
			}
		end
		return {
			tone = "busy",
			title = "Connecting",
			state = "Waiting for Hangar or hangar-sync.",
			detail = address(),
			controls = "stop",
			stop = "Cancel",
		}
	end
	local host = if type(answer.host) == "string" then answer.host else "Hangar"
	local project = if type(answer.project) == "string" then answer.project else nil
	local revision = if type(answer.revision) == "number" then answer.revision else nil
	local applied = if type(answer.applied) == "number" then answer.applied else synced
	local pending = if type(answer.pending) == "table" then answer.pending else nil
	local title = project or host
	local detail = if revision and revision > 0
		then `{host} · {address()} · revision {revision}`
		else `{host} · {address()}`
	if pending then
		return {
			tone = "busy",
			title = title,
			state = if choosing then "Applying your choice." else "Studio and the files differ.",
			detail = differences(pending),
			controls = if choosing then "stop" else "choose",
		}
	elseif syncProblem then
		return {
			tone = "error",
			title = title,
			state = `Sync failed: {firstLine(syncProblem, 140)}`,
			detail = detail,
			controls = "stop",
		}
	elseif lockedBy then
		return {
			tone = "busy",
			title = title,
			state = `{lockedBy} syncs this place in Team Create.`,
			detail = detail,
			controls = "stop",
		}
	elseif revision and applied == revision then
		return {
			tone = "ok",
			title = title,
			state = "Synced with the files.",
			detail = detail,
			controls = "stop",
		}
	elseif revision then
		return {
			tone = "busy",
			title = title,
			state = "Syncing the latest file changes.",
			detail = detail,
			controls = "stop",
		}
	end
	return {
		tone = "ok",
		title = title,
		state = "Connected for Studio tools. No files sync.",
		detail = detail,
		controls = "stop",
	}
end

local activate: () -> ()
local disconnect: () -> ()
local choose: (keep: "files" | "studio") -> ()
local refresh: () -> ()

local widget = Widget.new(plugin, {
	-- A port; or another machine's name and port, then the pairing code hangar-sync serve
	-- --address printed (devbox.local:34872 CODE).
	connect = function(text: string)
		local at, code = string.match(text, "^%s*(%S+)%s*(%w*)%s*$")
		local host, portText = string.match(at or "", "^([%w%.%-]+):(%d+)$")
		host = if host then string.lower(host) else "localhost"
		local port = tonumber(portText or at)
		if not port or port % 1 ~= 0 or port < 1 or port > 65535 then
			portProblem = "Type the port, or a machine's name and port with its code: devbox.local:34872 CODE."
			refresh()
			return
		elseif string.match(host, "^[%d%.]+$") then
			portProblem = "Studio refuses IP addresses: use the machine's name, such as devbox.local."
			refresh()
			return
		end
		portProblem = nil
		local given = if code ~= "" then string.upper(code) else nil
		plugin:SetSetting(PORT_SETTING, port)
		plugin:SetSetting(HOST_SETTING, if host ~= "localhost" then host else nil)
		plugin:SetSetting(CODE_SETTING, given)
		hangarPort, hangarHost, hangarCode = port, host, given
		activate()
	end,
	choose = function(keep)
		choose(keep)
	end,
	stop = function()
		disconnect()
	end,
})

refresh = function()
	widget.show(view())
end

showAnswer = function(body: any?, locked: string?)
	answer, lockedBy = body, locked
	if body then
		lastHost = if type(body.host) == "string" then body.host else "Hangar"
		lastProject = if type(body.project) == "string" then body.project else nil
	end
	refresh()
end

activate = function()
	if active then
		return
	end
	active, answer, lastHost, lastProject = true, nil, nil, nil
	session += 1
	coreGui:SetAttribute(OFF_ATTRIBUTE, nil)
	coreGui:SetAttribute(ACTIVE_ATTRIBUTE, true)
	-- So a reloaded plugin and a playtest's server reach the same host.
	local custom = if hangarPort ~= DEFAULT_PORT_HANGAR then hangarPort else nil
	coreGui:SetAttribute(PORT_ATTRIBUTE, custom)
	setMarker(PORT_ATTRIBUTE, custom)
	local remote = if hangarHost ~= "localhost" then hangarHost else nil
	coreGui:SetAttribute(HOST_ATTRIBUTE, remote)
	setMarker(HOST_ATTRIBUTE, remote)
	startEdit()
	refresh()
end

-- Stop polling and syncing, and tell the host this Studio left.
disconnect = function()
	if not active then
		return
	end
	active, answer, lockedBy, choosing, syncProblem, keepCursorNext = false, nil, nil, false, nil, false
	session += 1
	Sync.unwatch()
	offerRojo(nil)
	pcall(releaseLock)
	for _, connection in connections do
		connection:Disconnect()
	end
	table.clear(connections)
	synced = nil
	coreGui:SetAttribute(OFF_ATTRIBUTE, true)
	coreGui:SetAttribute(ACTIVE_ATTRIBUTE, nil)
	coreGui:SetAttribute(PORT_ATTRIBUTE, nil)
	setMarker(PORT_ATTRIBUTE, nil)
	coreGui:SetAttribute(HOST_ATTRIBUTE, nil)
	setMarker(HOST_ATTRIBUTE, nil)
	task.spawn(ask, `disconnect/{bridgeId}`, {})
	refresh()
end

-- Settle every divergence the first match found, for the files or for Studio. The host answers
-- once Studio has applied it; until then nothing else syncs.
choose = function(keep)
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

local toolbarButton = plugin:CreateToolbar("Hangar"):CreateButton("Hangar", "Show Hangar Sync", "")
toolbarButton.ClickableWhenViewportHidden = true
toolbarButton:SetActive(widget.gui.Enabled)
toolbarButton.Click:Connect(function()
	widget.gui.Enabled = not widget.gui.Enabled
end)
widget.gui:GetPropertyChangedSignal("Enabled"):Connect(function()
	toolbarButton:SetActive(widget.gui.Enabled)
end)

-- Whether to keep asking the port to connect: not once connected, disconnected or unloaded.
local function waiting(): boolean
	return loaded and not active and coreGui:GetAttribute(OFF_ATTRIBUTE) ~= true
end

-- Ask the port whether to connect, then again further apart while nothing answers (Hangar is not
-- running yet). A host that answers decides: the app connects every Studio, others none.
local function probe()
	local pause = RETRY_SECONDS
	while waiting() do
		local reply = ask("serves", { placeId = game.PlaceId })
		if reply then
			if reply.serves == true and waiting() then
				activate()
			end
			return
		end
		task.wait(pause)
		pause = math.min(pause * 2, MAX_RETRY_SECONDS)
	end
end

if remembered or (token and confirmed(token)) then
	activate()
else
	-- A place file Hangar built asks the Hangar that built it, on this machine; any other place
	-- asks where the widget last connected.
	if not stamped then
		hangarPort = savedPort()
		hangarHost, hangarCode = hostIn(plugin:GetSetting(HOST_SETTING)) or "localhost", savedCode()
	end
	task.spawn(probe)
end
widget.setPort(if hangarHost == "localhost" then tostring(hangarPort) else `{hangarHost}:{hangarPort} {hangarCode or ""}`)
refresh()
