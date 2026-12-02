-- SPDX-License-Identifier: MPL-2.0
-- Connects Rojo to the Rojo server Hangar runs for a place. Hangar adds this module to the official
-- Rojo plugin on the user's machine (see rojo.rs); Rojo's App calls attach, session and detach.
--
-- It makes no requests. It shares a Folder in CoreGui, which is never saved, with HangarBridge in the
-- same Studio, both writing attributes:
-- - HangarBridge sets Port, Accept (whether to accept the first sync) and then Offer, a text naming
--   one run of one server. No Offer: nothing to connect to.
-- - This module sets Version, Status (NotConnected, Connecting, Confirming, Connected or Error), At
--   (the port Rojo uses), Error, Pending (JSON: what accepting the first sync would do) and Removed
--   (how many backups wait to be taken).
-- - The Folder's BindableFunction Ask takes one of `actions` below and answers whether it worked, and
--   what came of it.
-- Each Offer is followed once, so a user who disconnects Rojo stays disconnected, and a session the
-- user started elsewhere is left alone. Without HangarBridge active, Rojo is as it always was.

local CoreGui = game:GetService("CoreGui")
local HttpService = game:GetService("HttpService")
local RunService = game:GetService("RunService")

local VERSION = 3
local FOLDER = "RojoLink"
-- How long a session that is still starting is waited for before it is ended.
local START_WAIT = 30
local MAX_ERROR = 300
-- How long Ask's connect waits for Rojo to connect, ask or fail, and an answer for Rojo to act on it.
local ASK_WAIT = 30
-- Paths of a pending sync listed per kind of change, and characters of each.
local MAX_PENDING_PATHS = 20
local MAX_PENDING_PATH = 200

-- Rojo's pages that are a state of its session; others (Settings) can sit over one.
local STATES = { NotConnected = true, Connecting = true, Confirming = true, Connected = true, Error = true }

local Module = {}

local folder: Folder? = nil
-- The session Rojo last started. Rojo sets its own serveSession only once starting has returned,
-- which can take seconds while Studio is still loading.
local current: any = nil
-- The session started for an Offer, and the Offer last followed.
local ours: any = nil
local followed: string? = nil
local following = false

local function inSession(): boolean
	return current ~= nil and current:getStatus() ~= "Disconnected"
end

-- An instance's path as Hangar shows it: "Workspace.Map", or "game" for the DataModel.
local function fullName(instance: Instance): string
	return if instance == game then "game" else instance:GetFullName()
end

local function count(changes, path: string?)
	changes.count += 1
	if path and #changes.paths < MAX_PENDING_PATHS then
		-- Whole characters only; a name that is not UTF-8 is left out.
		local length = utf8.len(path)
		if length then
			local stop = if length > MAX_PENDING_PATH then utf8.offset(path, MAX_PENDING_PATH + 1) else nil
			table.insert(changes.paths, if stop then string.sub(path, 1, stop - 1) else path)
		end
	end
end

-- Rojo 7.6 and later: the PatchTree Rojo builds for its diff view, walked as plain tables. Only the
-- top of an added subtree is listed; everything under it is counted.
local function summarizeTree(children, parentPath: string?, parentAdded: boolean, summary)
	for _, node in children do
		if type(node) ~= "table" then
			continue
		end
		local path = if typeof(node.instance) == "Instance"
			then fullName(node.instance)
			elseif parentPath and parentPath ~= "game" then `{parentPath}.{node.name}`
			else tostring(node.name)
		if node.patchType == "Add" then
			count(summary.added, if parentAdded then nil else path)
		elseif node.patchType == "Edit" then
			count(summary.changed, path)
		elseif node.patchType == "Remove" then
			count(summary.removed, path)
		end
		if type(node.children) == "table" then
			summarizeTree(node.children, path, node.patchType == "Add", summary)
		end
	end
end

-- Rojo 7.5 and earlier: the PatchSet itself, with the instance map it refers to.
local function summarizePatch(patch, instanceMap, summary)
	local function addedPath(id): string
		local added = patch.added[id]
		local parent = instanceMap.fromIds[added.Parent]
		local parentPath = if patch.added[added.Parent]
			then addedPath(added.Parent)
			elseif parent then fullName(parent)
			else nil
		return if parentPath and parentPath ~= "game" then `{parentPath}.{added.Name}` else tostring(added.Name)
	end
	for id, added in patch.added do
		count(summary.added, if patch.added[added.Parent] then nil else addedPath(id))
	end
	for _, change in patch.updated do
		local instance = instanceMap.fromIds[change.id]
		count(summary.changed, if instance then fullName(instance) else nil)
	end
	for _, removed in patch.removed do
		local instance = if typeof(removed) == "Instance" then removed else instanceMap.fromIds[removed]
		count(summary.removed, if instance then fullName(instance) else nil)
	end
end

-- The patch last summarized, and its summary as JSON.
local summarized: any, summaryJson: string? = nil, nil

-- What accepting Rojo's first sync would do in Studio, as JSON: instances added, changed and removed,
-- each counted with its first paths. Rojo's first diff removes only what the project lacks, so every
-- removal is an instance that is only in Studio. nil when Rojo is not asking, or its state has a
-- shape this module does not know.
local function pendingSync(state): string?
	local confirm = if type(state.confirmData) == "table" then state.confirmData else {}
	local tree = if confirm.patch == nil and type(state.patchTree) == "table" then state.patchTree else nil
	local source = confirm.patch or tree
	if state.appStatus ~= "Confirming" or type(source) ~= "table" then
		summarized, summaryJson = nil, nil
		return nil
	end
	if summarized ~= source then
		local summary = {}
		for _, kind in { "added", "changed", "removed" } do
			summary[kind] = { count = 0, paths = {} }
		end
		local ok = pcall(function()
			if tree then
				summarizeTree(tree.ROOT.children, nil, false, summary)
			else
				summarizePatch(confirm.patch, confirm.instanceMap, summary)
			end
			for _, changes in summary do
				table.sort(changes.paths)
			end
			summaryJson = HttpService:JSONEncode(summary)
		end)
		summarized, summaryJson = source, if ok then summaryJson else nil
	end
	return summaryJson
end

-- Copies of what Rojo removed that was only in Studio, until HangarBridge takes them.
local removals: { { copies: { Instance }, paths: { string }, skipped: { string } } } = {}

-- Whether Rojo's session is with the server HangarBridge offers, so Hangar runs and takes backups.
local function offered(app): boolean
	return folder ~= nil
		and folder:GetAttribute("Offer") ~= nil
		and tonumber(app.port:getValue()) == folder:GetAttribute("Port")
end

-- Before Rojo applies a patch, copy what it removes that is only in Studio: instances Rojo does not
-- track, which arrive as Instances rather than ids. (The instance map cannot tell them apart: Rojo's
-- own precommit hook runs first and gives them ids for its diff view.)
local function backUp(app, patch)
	if not offered(app) then
		return
	end
	local copies, paths, skipped = {}, {}, {}
	for _, removed in patch.removed do
		if typeof(removed) ~= "Instance" then
			continue
		end
		local ok, copy = pcall(removed.Clone, removed)
		if ok and copy then
			table.insert(copies, copy)
			table.insert(paths, removed:GetFullName())
		else
			-- Terrain, or anything not Archivable.
			table.insert(skipped, removed:GetFullName())
		end
	end
	if #paths > 0 or #skipped > 0 then
		table.insert(removals, { copies = copies, paths = paths, skipped = skipped })
		if folder then
			folder:SetAttribute("Removed", #removals)
		end
	end
end

-- Where Rojo stands, for HangarBridge to report.
local function publish(app)
	if not folder then
		return
	end
	local state = app.state or {}
	local status = state.appStatus
	if not STATES[status] then
		status = if current and current:getStatus() == "Connected" then "Connected" else "NotConnected"
	end
	local problem: string? = nil
	if status == "Error" then
		-- Plain ASCII, so cutting it never leaves half a character.
		problem = (string.gsub(tostring(state.errorMessage), "[^%g ]+", "?"))
		problem = string.sub(problem :: string, 1, MAX_ERROR)
	end
	folder:SetAttribute("Error", problem)
	folder:SetAttribute("Pending", pendingSync(state))
	folder:SetAttribute("At", if inSession() then tonumber(app.port:getValue()) else nil)
	folder:SetAttribute("Status", status)
end

-- End Rojo's session. One waiting for its confirmation is aborted first, so its thread does not
-- apply the sync when a later session is accepted.
local function endSession(app)
	local deadline = os.clock() + START_WAIT
	while inSession() and app.serveSession ~= current and os.clock() < deadline do
		if (app.state or {}).appStatus == "Confirming" then
			app.confirmationBindable:Fire("Abort")
		end
		task.wait(0.1)
	end
	if (app.state or {}).appStatus == "Confirming" then
		app.confirmationBindable:Fire("Abort")
	end
	local session = app.serveSession
	if session then
		app:endSession()
		-- Its request to the server is still open; its failing must not put Rojo in Error.
		session:onStatusChanged(function() end)
	end
	current, ours = nil, nil
end

-- Follow the latest Offer, one at a time: connect to it, or end our session when there is none.
local function follow(app)
	if following then
		return
	end
	following = true
	while folder and folder:GetAttribute("Offer") ~= followed do
		followed = folder:GetAttribute("Offer")
		local port = folder:GetAttribute("Port")
		local connect = followed ~= nil and type(port) == "number"
		if ours and ours == current then
			endSession(app)
		end
		-- As Rojo's Okay button does: a server Hangar stopped is no error, and an old one is not this
		-- attempt's.
		if not inSession() and (app.state or {}).appStatus == "Error" then
			app:setState({ appStatus = "NotConnected" })
		end
		if connect and not inSession() then
			app.setHost("localhost")
			app.setPort(tostring(port))
			ours = "starting"
			-- Starting can wait, so it runs on its own thread.
			task.spawn(function()
				app:startSession()
				-- No session came of it, such as when another user holds Rojo's sync lock.
				if ours == "starting" then
					ours = nil
				end
			end)
		end
	end
	following = false
	publish(app)
end

-- Answer Rojo's question whether to make its first sync.
local function answer(app, choice: string)
	if (app.state or {}).appStatus ~= "Confirming" then
		error("Rojo is not waiting for its first sync to be accepted", 0)
	elseif not offered(app) then
		error("Rojo waits for the first sync of another server", 0)
	end
	app.confirmationBindable:Fire(choice)
	-- Until it has acted, so Hangar's next poll reports what came of it.
	local deadline = os.clock() + ASK_WAIT
	while (app.state or {}).appStatus == "Confirming" and os.clock() < deadline do
		task.wait(0.1)
	end
	publish(app)
end

-- What HangarBridge can ask of Rojo.
local actions = {
	-- Connect to the offered server, also after the user disconnected, or instead of another server.
	connect = function(app)
		local port = folder and folder:GetAttribute("Port")
		if not folder or folder:GetAttribute("Offer") == nil or type(port) ~= "number" then
			error("Hangar offers this Studio no Rojo server. Start the place's sync first.", 0)
		end
		local deadline = os.clock() + ASK_WAIT
		while following and os.clock() < deadline do
			task.wait(0.1)
		end
		if not (inSession() and tonumber(app.port:getValue()) == port) then
			endSession(app)
			followed = nil
			follow(app)
		end
		local state = app.state or {}
		while os.clock() < deadline do
			state = app.state or {}
			local settled = state.appStatus == "Connected" or state.appStatus == "Confirming" or state.appStatus == "Error"
			if settled or not (inSession() or ours == "starting") then
				break
			end
			task.wait(0.1)
		end
		publish(app)
		if state.appStatus == "Error" then
			error(tostring(state.errorMessage), 0)
		elseif not inSession() then
			error("Rojo did not start a session", 0)
		end
	end,
	disconnect = function(app)
		endSession(app)
		publish(app)
	end,
	accept = function(app)
		answer(app, "Accept")
	end,
	-- Rojo calls that an error; asked for, it is none, so it is cleared as Rojo's Okay button does.
	abort = function(app)
		answer(app, "Abort")
		local deadline = os.clock() + 2
		while (app.state or {}).appStatus ~= "Error" and os.clock() < deadline do
			task.wait(0.1)
		end
		if not inSession() and (app.state or {}).appStatus == "Error" then
			app:setState({ appStatus = "NotConnected" })
		end
		publish(app)
	end,
	-- Hand over the copies of removed instances; the taker destroys them.
	removals = function(_app)
		local taken = removals
		removals = {}
		if folder then
			folder:SetAttribute("Removed", nil)
		end
		return taken
	end,
}

-- From the start of App:init.
function Module.attach(app)
	if not RunService:IsEdit() then
		return
	end
	local stale = CoreGui:FindFirstChild(FOLDER)
	if stale then
		stale:Destroy()
	end
	local shared = Instance.new("Folder")
	shared.Name = FOLDER
	shared.Archivable = false
	shared:SetAttribute("Version", VERSION)
	folder = shared
	-- Every change of Rojo's state goes through setState, so nothing has to poll it.
	local setState = app.setState
	app.setState = function(self, ...)
		setState(self, ...)
		task.defer(publish, app)
	end
	local ask = Instance.new("BindableFunction")
	ask.Name = "Ask"
	ask.OnInvoke = function(action)
		local run = if type(action) == "string" then actions[action] else nil
		if not run then
			return false, `This Rojo plugin does not know {action}. Update it in Hangar's Settings > Agents.`
		end
		local ok, value = pcall(run, app)
		return ok, if ok then value else tostring(value)
	end
	ask.Parent = shared
	shared:GetAttributeChangedSignal("Offer"):Connect(function()
		follow(app)
	end)
	-- Once App:init has finished, so an Offer finds Rojo ready.
	task.defer(function()
		publish(app)
		shared.Parent = CoreGui
	end)
end

-- From App:startSession, just before a session starts.
function Module.session(app, serveSession)
	current = serveSession
	serveSession:hookPrecommit(function(patch)
		backUp(app, patch)
	end)
	if ours ~= "starting" then
		return
	end
	ours = serveSession
	-- Rojo asks this before its first sync, even where it would not ask the user. A stopped session
	-- whose requests are still open would go on to sync, so one withdrawn or ended aborts here.
	local offer, ask = followed, serveSession.__userConfirmCallback
	local accept = folder ~= nil and folder:GetAttribute("Accept") == true
	local function wanted(): boolean
		return folder ~= nil and folder:GetAttribute("Offer") == offer and current == serveSession and inSession()
	end
	serveSession:setConfirmCallback(function(...)
		if not wanted() then
			return "Abort"
		elseif accept or not ask then
			return "Accept"
		end
		local choice = ask(...)
		-- Over while the prompt was up: the answer may be for a later session's.
		return if wanted() then choice else "Abort"
	end)
end

-- From App:willUnmount, when the plugin unloads.
function Module.detach(_app)
	if folder then
		folder:Destroy()
		folder = nil
	end
end

return Module
