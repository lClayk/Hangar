--!strict
-- SPDX-License-Identifier: MPL-2.0
-- Hangar bridge for the Rojo Studio plugin (https://github.com/rojo-rbx/rojo), ported from the
-- Rojo Manager bridge.
--
-- patch_rojo_plugin.luau adds this module to the official Rojo plugin on the user's machine, and
-- makes the plugin call Bridge.start instead of mounting Rojo itself.
--
-- The bridge is dormant until activated, so Studios Hangar did not open are left alone: no Rojo,
-- no requests, no loops, only a Hangar toolbar button. Clicking it activates the bridge in that
-- Studio until it closes (Studio will not let Rojo make its toolbar button twice, so Rojo cannot be
-- unmounted and mounted again). A place file Hangar built for a Studio it opens holds
-- a one-time token (an attribute on ServerStorage); the plugin removes it on load and activates once
-- Hangar confirms it. An active Studio remembers so on CoreGui, which is never saved, so a reloaded
-- plugin (an updated bridge) activates again. A playtest's server is active when its Edit Studio
-- was: ServerStorage's HangarActive attribute comes along into the playtest.
--
-- Once active, Rojo mounts. In Edit mode the bridge polls Hangar on a fixed local port without pause. Each poll reports the place,
-- the server Rojo is connected to, Rojo's status, the playtest it runs, and how long this Studio has
-- been idle. An unpublished place (PlaceId 0) is named by its file name, which Studio gives game.Name
-- when it opens the file (see placeName). Hangar holds the poll until it has a command for this
-- Studio, or a few seconds.
--
-- The answer names the Rojo server of the place or lane this Studio has open; the bridge connects
-- when that offer appears, accepting Rojo's first sync when Hangar says to. A command is one of the
-- actions below; its result goes back with the next poll. Commands only come from Hangar.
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

local HttpService = game:GetService("HttpService")
local LogService = game:GetService("LogService")
local RunService = game:GetService("RunService")
local StudioTestService = game:GetService("StudioTestService")

local VERSION = 3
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
-- Rojo's port when its port field is empty.
local DEFAULT_PORT = 34872
-- How long connect waits for Rojo to connect, ask to confirm, or fail.
local CONNECT_WAIT = 30
local SETTLED = { Connected = true, Confirming = true, Error = true }
-- How long ending a session waits for Rojo to finish starting it.
local START_WAIT = 10
-- How long a playtest's server waits after answering stop, so the answer reaches Hangar first.
local STOP_DELAY = 0.5

-- Rojo renames the DataModel to the project's name on its first sync, and a playtest's copy of the
-- place is named "Game" without the DataModel's attributes. So the file name of a place file Hangar
-- built ("Lobby-1a2b3c4d.rbxl") is kept in this attribute on ServerStorage, which goes into the
-- playtest server along with its attributes.
local PLACE_ATTRIBUTE = "HangarPlace"
-- On ServerStorage: the one-time token in a place file Hangar built, and whether this Studio's
-- bridge is active, which tells a playtest's server to start its own. ACTIVE_ATTRIBUTE also goes
-- on CoreGui (see Bridge.start).
local TOKEN_ATTRIBUTE = "HangarToken"
local ACTIVE_ATTRIBUTE = "HangarActive"
-- On ServerStorage beside the token, and on CoreGui and ServerStorage while active: Hangar's port.
local PORT_ATTRIBUTE = "HangarPort"

-- A port from an attribute, if it is one.
local function portIn(instance: Instance): number?
	local port = instance:GetAttribute(PORT_ATTRIBUTE)
	return if type(port) == "number" and port % 1 == 0 and port > 0 and port < 65536 then port else nil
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

-- When something last happened in this Studio: a selection, an edit, or a sync from Rojo. Each
-- poll says how long ago, so Hangar can close a Studio nobody uses. It counts Output itself.
local lastActivity = os.clock()
local function markActive()
	lastActivity = os.clock()
end

-- The playtest this Studio runs, "play", "run" or "multi", and its clients, while StudioTestService
-- runs it.
local playing: string? = nil
local players = 0
-- Auto-connect sessions whose sync prompt is still to be accepted.
local accepting = 0

-- The attached app's current poll loop, so a detached or reattached app's loop stops.
local attached: { [any]: {} } = {}
-- The attached app's Output connection.
local outputs: { [any]: RBXScriptConnection } = {}
-- The attached app's connections that mark activity.
local watching: { [any]: { RBXScriptConnection } } = {}
-- The session Rojo last started, from Bridge.session. Rojo sets its own serveSession only once
-- starting has returned, which can take seconds while Studio is still loading.
local sessions: { [any]: any } = {}

-- Whether Rojo is in a session, or starting one.
local function inSession(app): boolean
	local session = sessions[app]
	return session ~= nil and session:getStatus() ~= "Disconnected"
end

-- Rojo's live session, if any.
local function connected(app): boolean
	local session = sessions[app]
	return session ~= nil and session:getStatus() == "Connected"
end

local function status(app)
	local state = app.state or {}
	-- appStatus is the page Rojo shows; its Settings page can sit over a session.
	local appStatus = state.appStatus
	if appStatus == "Settings" then
		appStatus = if connected(app) then "Connected" else "NotConnected"
	end
	return {
		bridge = VERSION,
		status = appStatus,
		port = app.port:getValue(),
		projectName = state.projectName,
		-- Rojo keeps the last error message after reconnecting; only report a current one.
		error = if state.appStatus == "Error" then state.errorMessage else nil,
		playtest = playing,
		players = if playing then players else nil,
	}
end

local function answer(app, choice: string)
	if (app.state or {}).appStatus ~= "Confirming" then
		error("Rojo is not waiting for a sync confirmation", 0)
	end
	app.confirmationBindable:Fire(choice)
	-- Answer with what came of it, not the prompt that was just answered. Hangar waits 15 s.
	local deadline = os.clock() + 10
	while (app.state or {}).appStatus == "Confirming" and os.clock() < deadline do
		task.wait(0.1)
	end
	return status(app)
end

-- End the current session. Rojo ends only a session it has finished starting (see sessions), so
-- one that is still starting is waited for. A session waiting for its sync confirmation is aborted
-- first, so its waiting thread does not apply its sync when a later session is accepted.
local function endSession(app)
	local deadline = os.clock() + START_WAIT
	while inSession(app) and app.serveSession ~= sessions[app] and os.clock() < deadline do
		task.wait(0.1)
	end
	if (app.state or {}).appStatus == "Confirming" then
		app.confirmationBindable:Fire("Abort")
	end
	local session = app.serveSession
	if session ~= nil then
		app:endSession()
		-- A stopped session's request to the server is still open, so a server stopped right after
		-- would fail it and put Rojo in Error. Nothing should hear from this session any more.
		session:onStatusChanged(function() end)
	end
	sessions[app] = nil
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
			return `execute_luau:{tonumber(line) - 1}:`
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

-- Run args.code with plugin permissions. Returns what it printed and returned.
local function luau(_app, args)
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
	setfenv(chunk, setmetatable({ print = capture(""), warn = capture("warning: ") }, { __index = getfenv() }))
	local results = table.pack(pcall(chunk))
	if not results[1] then
		local printed = if #output > 0 then "\nOutput:\n" .. table.concat(output, "\n") else ""
		error(codeLines(tostring(results[2])) .. printed, 0)
	end
	local returned = {}
	for index = 2, results.n do
		returned[index - 1] = encodable(results[index])
	end
	return { success = true, returnValue = if results.n <= 2 then returned[1] else returned, output = output }
end

-- What Hangar can ask of the Edit-mode bridge.
local actions = {
	status = status,
	-- Connect Rojo to the Rojo server on this computer at args.port, keeping a session it already
	-- has with that server. With args.wait, return once Rojo connects, asks to confirm, or fails.
	connect = function(app, args)
		local deadline = os.clock() + CONNECT_WAIT
		local port = tonumber(app.port:getValue()) or DEFAULT_PORT
		if not inSession(app) or port ~= args.port then
			endSession(app)
			-- A stale error would read as this attempt's outcome; clear it as Rojo's Okay button does.
			if (app.state or {}).appStatus == "Error" then
				app:setState({ appStatus = "NotConnected" })
			end
			app.setHost("localhost")
			app.setPort(tostring(args.port))
			-- Starting can yield on the sync lock, so it runs on its own thread.
			task.spawn(app.startSession, app)
		end
		while args.wait == true and (accepting > 0 or not SETTLED[status(app).status]) and os.clock() < deadline do
			task.wait(0.1)
		end
		return status(app)
	end,
	disconnect = function(app)
		endSession(app)
		return status(app)
	end,
	accept = function(app)
		return answer(app, "Accept")
	end,
	abort = function(app)
		return answer(app, "Abort")
	end,
	luau = luau,
	-- Start a playtest: args.mode "play" (solo, with a player), "run" (the server only) or "multi"
	-- (a server and args.players clients). Returns once it is underway; the playtest's own bridge
	-- ends it.
	playtest = function(_app, args)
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
	-- End this playtest, after the answer is on its way.
	stop = function()
		task.delay(STOP_DELAY, function()
			StudioTestService:EndTest({})
		end)
		return { stopping = true }
	end,
}

-- Run one command from Hangar; the result travels with the next poll.
local function run(handlers, app, command)
	local handler = handlers[command.action]
	if not handler then
		return { id = command.id, ok = false, value = `Unknown Hangar bridge action: {command.action}` }
	end
	local ok, value = pcall(handler, app, command.args or {})
	return { id = command.id, ok = ok, value = if ok then value else tostring(value) }
end

-- The server Rojo has a live session with, or 0.
local function connectedPort(app): number
	if not connected(app) then
		return 0
	end
	return tonumber(app.port:getValue()) or DEFAULT_PORT
end

-- Answer the sync prompt of the session auto-connect just started, once Rojo asks.
local function acceptPrompt(app)
	accepting += 1
	local deadline = os.clock() + 30
	while os.clock() < deadline do
		local state = (app.state or {}).appStatus
		if state == "Confirming" then
			answer(app, "Accept")
			break
		elseif connected(app) or state == "Error" then
			break -- no prompt this time, or the connection failed
		end
		task.wait(0.2)
	end
	accepting -= 1
end

-- Poll until the plugin unloads. In Edit mode, an offered server connects only when the offer
-- appears (the place opened or its server started), so disconnecting by hand sticks.
local function poll(app, token: {}, context: string)
	local id = Random.new():NextInteger(1, 2 ^ 31 - 1)
	local edit = context == "edit"
	local offered: number? = nil
	local result = nil
	while attached[app] == token do
		local started = os.clock()
		local report = {
			context = context,
			placeId = game.PlaceId,
			placeName = placeName(),
			port = if edit then connectedPort(app) else 0,
			rojo = if edit then status(app) else { bridge = VERSION },
			result = result,
			idle = math.floor(os.clock() - lastActivity),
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
			Url = url(`bridge/{id}`),
			Method = "POST",
			Headers = { ["Content-Type"] = "application/json" },
			Body = json,
		})
		result = nil
		local body = nil
		if ok and response.Success then
			local decoded, value = pcall(HttpService.JSONDecode, HttpService, response.Body)
			body = if decoded and type(value) == "table" then value else nil
		end
		local offer: number? = if edit and body and type(body.port) == "number" then body.port else nil
		-- No session, whatever page Rojo shows (Error after a lost connection, or Settings).
		if offer ~= nil and offer ~= offered and not inSession(app) then
			actions.connect(app, { port = offer })
			if body and body.accept == true then
				task.spawn(acceptPrompt, app)
			end
		end
		offered = offer
		if body and type(body.command) == "table" then
			result = run(if edit then actions else serverActions, app, body.command)
		elseif os.clock() - started < 1 then
			-- Hangar is not running, or did not hold the poll.
			task.wait(RETRY_SECONDS)
		end
	end
end

-- Close Rojo's reminders to connect, the notifications with a Connect button. A state update given
-- as a function also sees notifications Rojo still holds back.
local function closeReminders(app)
	app:setState(function(state)
		if type(state.notifications) ~= "table" then
			return nil
		end
		local notifications = table.clone(state.notifications)
		local closed = false
		for id, notification in notifications do
			if type(notification.actions) == "table" and notification.actions.Connect then
				notifications[id] = nil
				closed = true
			end
		end
		return if closed then { notifications = notifications } else nil
	end)
	app.dismissSyncReminder = nil
end

-- Rojo 7.6 and later remind the user to connect to a serving server every 30 seconds. The reminder
-- is skipped during a session, and closed when a session started while it was being shown.
local function skipRemindersWhileSyncing(app)
	local send = app.sendSyncReminder
	if type(send) ~= "function" then
		return
	end
	app.sendSyncReminder = function(self, ...)
		if inSession(self) then
			return
		end
		send(self, ...)
		if inSession(self) then
			closeReminders(self)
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
local function forwardOutput(app, context: string)
	outputs[app] = collectOutput(context, function(lines)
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
	local players = game:GetService("Players")
	local function flag(player: Player)
		player:SetAttribute(KEEP_CURSOR_ATTRIBUTE, true)
	end
	local added = players.PlayerAdded:Connect(flag)
	for _, player in players:GetPlayers() do
		flag(player)
	end
	while keepCursor() ~= false do
		task.wait(HIDDEN_RECHECK_SECONDS)
	end
	added:Disconnect()
	for _, player in players:GetPlayers() do
		player:SetAttribute(KEEP_CURSOR_ATTRIBUTE, nil)
	end
end

-- In a playtest's client: while the local player is flagged, keep the modal button in PlayerGui, so
-- mouse lock never starts. A removed button is made again and a disabled one enabled.
local function freeMouseWhileFlagged()
	local players = game:GetService("Players")
	local player = players.LocalPlayer or players:GetPropertyChangedSignal("LocalPlayer"):Wait()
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

-- Whether Hangar confirms it opened this Studio with `token`. Hangar accepts each token once.
local function confirmed(token: string): boolean
	local ok, response = pcall(HttpService.RequestAsync, HttpService, {
		Url = url("activate"),
		Method = "POST",
		Headers = { ["Content-Type"] = "application/json" },
		Body = HttpService:JSONEncode({ token = token }),
	})
	if not ok or not response.Success then
		return false
	end
	local decoded, reply = pcall(HttpService.JSONDecode, HttpService, response.Body)
	return decoded and type(reply) == "table" and reply.ok == true
end

local Bridge = {}

-- Called by the plugin's main script instead of mounting Rojo. `mount` mounts Rojo's app, which
-- attaches the bridge, and returns a function that unmounts it.
function Bridge.start(plugin: Plugin, mount: () -> () -> ())
	local storage = game:GetService("ServerStorage")
	if not RunService:IsEdit() then
		if RunService:IsServer() then
			if storage:GetAttribute(ACTIVE_ATTRIBUTE) == true then
				hangarPort = portIn(storage) or DEFAULT_PORT_HANGAR
				relayClientOutput()
				plugin.Unloading:Connect(mount())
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
	local button = plugin:CreateToolbar("Hangar"):CreateButton("Hangar", "Connect this Studio to Hangar", "")
	button.ClickableWhenViewportHidden = true
	local active = false
	local function activate()
		button:SetActive(true)
		if active then
			return
		end
		active = true
		coreGui:SetAttribute(ACTIVE_ATTRIBUTE, true)
		storage:SetAttribute(ACTIVE_ATTRIBUTE, true)
		-- So a reloaded plugin and a playtest's server reach the same Hangar.
		local custom = if hangarPort ~= DEFAULT_PORT_HANGAR then hangarPort else nil
		coreGui:SetAttribute(PORT_ATTRIBUTE, custom)
		storage:SetAttribute(PORT_ATTRIBUTE, custom)
		plugin.Unloading:Connect(mount())
	end
	button.Click:Connect(activate)
	if remembered or (token and confirmed(token)) then
		activate()
	else
		hangarPort = DEFAULT_PORT_HANGAR -- the Hangar button reaches the installed Hangar
	end
end

-- Called from App:init, so only in an active bridge. The Edit-mode plugin and a playtest's server
-- poll and forward Output; in a hidden Studio, a playtest also keeps the user's cursor where it is.
function Bridge.attach(app)
	local token = {}
	if not RunService:IsEdit() then
		task.spawn(keepCursorWhileHidden)
		forwardOutput(app, "server")
		attached[app] = token
		task.defer(poll, app, token, "server")
		return
	end
	keepPlaceName()
	skipRemindersWhileSyncing(app)
	forwardOutput(app, "edit")
	local history = game:GetService("ChangeHistoryService")
	watching[app] = {
		game:GetService("Selection").SelectionChanged:Connect(markActive),
		history.OnRecordingFinished:Connect(markActive),
		history.OnUndo:Connect(markActive),
		history.OnRedo:Connect(markActive),
	}
	attached[app] = token
	-- Deferred until App:init has finished, so the port the poll reports is set.
	task.defer(poll, app, token, "edit")
end

-- Called from App:startSession just before a session starts.
function Bridge.session(app, serveSession)
	sessions[app] = serveSession
	closeReminders(app)
	serveSession:hookPrecommit(function()
		markActive()
	end)
end

-- Called from App:willUnmount when the plugin unloads.
function Bridge.detach(app)
	attached[app] = nil
	sessions[app] = nil
	if outputs[app] then
		outputs[app]:Disconnect()
		outputs[app] = nil
	end
	for _, connection in watching[app] or {} do
		connection:Disconnect()
	end
	watching[app] = nil
end

return Bridge
