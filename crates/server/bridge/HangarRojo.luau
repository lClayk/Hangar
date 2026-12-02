-- SPDX-License-Identifier: MPL-2.0
-- Connects Rojo to the Rojo server Hangar runs for a place. Hangar adds this module to the official
-- Rojo plugin on the user's machine (see rojo.rs); Rojo's App calls attach, session and detach.
--
-- It makes no requests. It shares a Folder in CoreGui, which is never saved, with HangarBridge in the
-- same Studio, both writing attributes:
-- - HangarBridge sets Port, Accept (whether to accept the first sync) and then Offer, a text naming
--   one run of one server. No Offer: nothing to connect to.
-- - This module sets Version, Status (NotConnected, Connecting, Confirming, Connected or Error), At
--   (the port Rojo uses) and Error.
-- Each Offer is followed once, so a user who disconnects Rojo stays disconnected, and a session the
-- user started elsewhere is left alone. Without HangarBridge active, Rojo is as it always was.

local CoreGui = game:GetService("CoreGui")
local RunService = game:GetService("RunService")

local VERSION = 2
-- Rojo Manager's bridge shares the same Folder, so HangarBridge connects either.
local FOLDER = "RojoLink"
-- How long a session that is still starting is waited for before it is ended.
local START_WAIT = 30
local MAX_ERROR = 300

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
function Module.session(_app, serveSession)
	current = serveSession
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
