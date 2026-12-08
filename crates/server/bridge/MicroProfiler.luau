--!strict
-- SPDX-License-Identifier: MPL-2.0
-- MicroProfiler captures for Hangar MCP's `profile action microprofiler` (bridge 21), run as the
-- `microprofiler` Studio tool in Edit mode, in a playtest's server or in a client: record the
-- engine's CPU timings for `seconds`, or read a dump Hangar sends (`data`, base64), and answer the
-- frame times and the scopes that took the most time. Nothing runs until a call asks.
--
-- MicroProfilerService speaks only to Roblox's LibMP library, which Hangar does not ship: the first
-- capture in a Studio loads it from the Creator Store, where Roblox publishes it (LibMP's readme
-- links the asset), and keeps it while the Studio runs. It runs with the bridge's powers, so it is
-- loaded only while Roblox's group still owns the asset.
--
-- A capture records into a LibMP memory stream, which keeps every frame; Studio's live history
-- keeps only what fits its memory, as few as a dozen frames when busy. Without a stream it falls
-- back to that history and says so. The capture is read after it ends, so reading never slows the
-- frames it measures; reading stops after READ_BUDGET seconds and says how far it got.

local EncodingService = game:GetService("EncodingService")
local InsertService = game:GetService("InsertService")
local MarketplaceService = game:GetService("MarketplaceService")

local MicroProfiler = {}

-- Roblox's LibMP on the Creator Store, and the group that publishes it (Roblox Resources).
local LIBMP_ASSET, LIBMP_GROUP = 109009378620272, 3529469
-- A capture's length in seconds: the default and the most.
local SECONDS, MAX_SECONDS = 1, 10
-- The user slot (1 to 4) a stream finalizes into; it is cleared after.
local STREAM_SLOT = 4
-- How long a stream may take to start, to write its last frames, and to finalize; and how many
-- frames its data trails the one being drawn.
local STREAM_WAIT, STREAM_TAIL = 2, 8
-- How long a playtest that has just started may take to ready its MicroProfiler.
local READY_WAIT = 2
-- How long reading a capture may take, and the longest it holds Studio between frames.
local READ_BUDGET, READ_SLICE = 25, 0.03
-- The largest capture posted to Hangar, which takes 32 MB of base64.
local MAX_POSTED = 22 * 1024 * 1024
-- Scopes listed by default and at most.
local TOP, MAX_TOP = 20, 100
local NO_FRAMES = "MicroProfiler recorded no frames. Studio draws frames only while its window can show: not "
	.. "minimized, with the display on."

local libmp: any = nil

-- Roblox's LibMP, loaded from the Creator Store on first use once its owner is checked.
local function loadLibMP(): any
	if libmp then
		return libmp
	end
	local okInfo, info = pcall(function()
		return MarketplaceService:GetProductInfo(LIBMP_ASSET, Enum.InfoType.Asset)
	end)
	local creator = if okInfo and type(info) == "table" and type(info.Creator) == "table" then info.Creator else nil
	if not creator then
		local why = if okInfo then "its details name no creator" else tostring(info)
		error(`Could not check who publishes LibMP (Creator Store asset {LIBMP_ASSET}): {why}`, 0)
	end
	if creator.CreatorType ~= "Group" or creator.CreatorTargetId ~= LIBMP_GROUP then
		error(
			`Hangar did not load LibMP: Creator Store asset {LIBMP_ASSET} belongs to {tostring(creator.Name)}, not `
				.. `Roblox Resources (group {LIBMP_GROUP}), so its code may not be Roblox's`,
			0
		)
	end
	local objects: { Instance } = {}
	local ok, problem = pcall(function()
		objects = (game :: any):GetObjects(`rbxassetid://{LIBMP_ASSET}`)
	end)
	if not ok then
		-- LoadAsset takes Roblox's own assets as well.
		ok, problem = pcall(function()
			objects = { InsertService:LoadAsset(LIBMP_ASSET) }
		end)
	end
	local module: ModuleScript? = nil
	for _, object in objects do
		local found = if object.Name == "LibMP" then object else object:FindFirstChild("LibMP", true)
		if found and found:IsA("ModuleScript") then
			module = found
			break
		end
	end
	if not module then
		local why = if ok then "it holds no LibMP module" else tostring(problem)
		error(`Could not load Roblox's LibMP (Creator Store asset {LIBMP_ASSET}): {why}`, 0)
	end
	module.Parent = script
	local loaded = require(module) :: any
	local deadline = os.clock() + READY_WAIT
	while not loaded.Control:IsBackendReady() do
		if os.clock() > deadline then
			error("This Studio's MicroProfiler does not answer LibMP (it may be older than LibMP needs)", 0)
		end
		task.wait(0.1)
	end
	libmp = loaded
	return loaded
end

-- The stream status of a LibMP stream started here, or nil without the stream API.
local function streamStatus(stream: any): any
	local ok, status = pcall(stream.GetStreamStatus)
	return if ok and type(status) == "table" then status else nil
end

-- Record `seconds` of frames. Answers the capture; the absolute ids of its first and last frames
-- when a stream recorded it (nil for the live history); and a note when it fell back. Capture is
-- paused again after, as Studio starts.
local function record(LibMP: any, seconds: number): (buffer, number?, number?, string?)
	local control = LibMP.Control
	control:SetFrameLimit(256)
	control:EnableProfiler(true)
	control:EnableCapture(true)
	local ok, data, first, last = pcall(function(): (buffer?, number?, number?)
		local stream = LibMP.Experimental and LibMP.Experimental.V1
		local status = stream and streamStatus(stream)
		local accepted = false
		if status and not status.Active then
			local called, answer = pcall(stream.StartMemoryStream, STREAM_SLOT)
			accepted = called and answer == true
		end
		local started: number? = nil
		if accepted then
			local deadline = os.clock() + STREAM_WAIT
			repeat
				task.wait()
				local now = streamStatus(stream)
				if now and now.Active and now.AbsoluteFrameId > 0 then
					started = now.AbsoluteFrameId
				end
			until started or os.clock() > deadline
			if not started then
				pcall(stream.StopStream)
			end
		end
		task.wait(seconds)
		if not started then
			return control:CaptureToBufferSync({ ContainerFormat = LibMP.Enums.ContainerFormat.Compressed }), nil, nil
		end
		-- Let the stream write the frames drawn until now, then finalize it into the slot, which
		-- reads a frame after.
		local stopped = (streamStatus(stream) or {}).AbsoluteFrameId or started
		local deadline = os.clock() + STREAM_WAIT
		repeat
			task.wait()
			local now = streamStatus(stream)
		until not now or not now.Active or now.AbsoluteFrameId >= stopped + STREAM_TAIL or os.clock() > deadline
		pcall(stream.StopStream)
		deadline = os.clock() + STREAM_WAIT
		repeat
			task.wait()
			local now = streamStatus(stream)
		until not now or not now.Active or os.clock() > deadline
		task.wait()
		local saved, slot = pcall(control.SaveSlotToBuffer, control, STREAM_SLOT)
		pcall(control.ResetSlot, control, STREAM_SLOT)
		if saved and type(slot) == "buffer" and buffer.len(slot) > 0 then
			return slot, started, stopped
		end
		return control:CaptureToBufferSync({ ContainerFormat = LibMP.Enums.ContainerFormat.Compressed }), nil, nil
	end)
	pcall(control.EnableCapture, control, false)
	if not ok then
		error(`MicroProfiler did not record: {data}`, 0)
	elseif type(data) ~= "buffer" or buffer.len(data) == 0 then
		error(NO_FRAMES, 0)
	end
	local note = if first
		then nil
		else "MicroProfiler could not stream here, so this reads the frames Studio kept, which can be fewer than asked."
	return data, first, last, note
end

local function round(value: number): number
	return math.floor(value * 100 + 0.5) / 100
end

-- Idle scopes (Idle, Sleep) are threads waiting, not working.
local function idle(name: string): boolean
	local lower = string.lower(name)
	return lower == "idle" or string.find(lower, "sleep", 1, true) ~= nil
end

-- Sum up an open capture: frame times over the frames in the window (absolute ids `first` to
-- `last`; else the newest `seconds` of them; else all), and the scopes that took the most time in
-- them by self time (their own, without the scopes they entered), summed over every CPU thread. A
-- stream holds segments, each read with its own frame ids.
local function summarize(session: any, args: any, window: { first: number?, last: number?, seconds: number? })
	local toMs = session:FetchGlobalDesc().TickToMsCpu
	local segments: { { index: number?, from: number, to: number } } = {}
	if session:GetTrackCount() > 0 and session:SelectTrack(0) then
		for index, segment in session:FetchSegments(0) do
			table.insert(segments, { index = index - 1, from = segment.FrameIdBegin, to = segment.FrameIdEnd })
		end
	end
	if #segments == 0 then
		segments = { { index = nil, from = session:GetFrameIdMin(), to = session:GetFrameIdMax() } }
	end
	type Frame = { segment: number, id: number, absolute: number, ms: number, ends: number }
	local frames: { Frame } = {}
	for at, segment in segments do
		if segment.index == nil or session:SelectSegment(segment.index) then
			local low, high =
				math.max(segment.from, session:GetFrameIdMin()), math.min(segment.to, session:GetFrameIdMax())
			for id = math.max(low, 1), high do
				-- A view: read its fields before the next call on the session.
				local desc = session:GetFrameDesc(id)
				if desc and not desc:IsPaused() and not desc:IsIncomplete() then
					local starts, ends = desc:TickStartCpu(), desc:TickEndCpu()
					local absolute = desc:FrameAbsoluteId()
					table.insert(
						frames,
						{ segment = at, id = id, absolute = absolute, ms = (ends - starts) * toMs, ends = ends }
					)
				end
			end
		end
	end
	local newest = if #frames > 0 then frames[#frames].ends else 0
	-- The frames in the window: by absolute id, else (or when the ids match none) by time.
	local function pick(byId: boolean): { Frame }
		local kept = {}
		for _, frame in frames do
			local inside = if byId and window.first
				then frame.absolute >= window.first and frame.absolute <= (window.last or math.huge)
				elseif window.seconds then (newest - frame.ends) * toMs < window.seconds * 1000
				else true
			if inside then
				table.insert(kept, frame)
			end
		end
		return kept
	end
	local kept = pick(true)
	if #kept == 0 and window.first then
		kept = pick(false)
	end
	if #kept == 0 then
		error(NO_FRAMES, 0)
	end

	-- Self time per timer: each thread keeps, per stack level, the time of the scopes that ended
	-- there since their parent entered, which is what the parent spent in them. One iterator reads
	-- the segments in turn, so scopes that span two keep their stacks.
	local iterator = session:CreateLogIterator()
	iterator:Configure({ SkipGpuThreads = true, SkipEvents = true, SkipPausedFrames = true, SkipFrameBoundaries = true })
	local state = iterator:GetState()
	local timers: { [number]: { own: number, total: number, count: number } } = {}
	local levels: { [number]: { [number]: number } } = {}
	local began, sliced, steps = os.clock(), os.clock(), 0
	local reached: { segment: number, id: number }? = nil
	for at, segment in segments do
		local from, to = math.huge, 0
		for _, frame in kept do
			if frame.segment == at then
				from, to = math.min(from, frame.id), math.max(to, frame.id)
			end
		end
		if to > 0 and (segment.index == nil or session:SelectSegment(segment.index)) then
			iterator:RewindTo(from, to)
			while iterator:Step() do
				steps += 1
				if steps % 256 == 0 and os.clock() - sliced > READ_SLICE then
					if os.clock() - began > READ_BUDGET then
						reached = { segment = at, id = state:FrameId() }
						break
					end
					task.wait()
					sliced = os.clock()
				end
				if state:IsExit() and not state:ThreadStackIsUnderflowed() and not state:ThreadStackWasOverflowed() then
					local level = state:ThreadStackDepth()
					local element = iterator:GetCurrentThreadStackElement(level)
					if element then
						local ticks = state:Timestamp() - element:EnterTimestamp()
						local thread = levels[state:ThreadId()]
						if not thread then
							thread = {}
							levels[state:ThreadId()] = thread
						end
						local inner = thread[level + 1] or 0
						thread[level + 1] = 0
						thread[level] = (thread[level] or 0) + ticks
						local timer = timers[state:TimerId()]
						if not timer then
							timer = { own = 0, total = 0, count = 0 }
							timers[state:TimerId()] = timer
						end
						timer.own += math.max(0, ticks - inner)
						timer.total += ticks
						timer.count += 1
					end
				end
			end
		end
		if reached then
			break
		end
	end
	iterator:Dispose()

	-- Frame times, over every kept frame.
	local times, sum, worst = {}, 0, kept[1]
	for _, frame in kept do
		table.insert(times, frame.ms)
		sum += frame.ms
		if frame.ms > worst.ms then
			worst = frame
		end
	end
	table.sort(times)
	local read = #kept
	if reached then
		read = 0
		for _, frame in kept do
			local before = frame.segment < reached.segment
				or (frame.segment == reached.segment and frame.id < reached.id)
			read += if before then 1 else 0
		end
	end

	local filter = if type(args.filter) == "string" and args.filter ~= "" then string.lower(args.filter) else nil
	local groups: { [number]: string } = {}
	local rows, skipped = {}, 0
	for id, timer in timers do
		local desc = session:FetchTimerDesc(id)
		local name = if desc then desc.TimerName else `timer {id}`
		local groupId = if desc then desc.GroupId else 0
		if groups[groupId] == nil then
			local group = groupId > 0 and session:FetchGroupDesc(groupId)
			groups[groupId] = if group then group.GroupName else ""
		end
		local group = groups[groupId]
		local wanted = not filter or string.find(string.lower(`{group} {name}`), filter, 1, true) ~= nil
		if wanted and not idle(name) then
			table.insert(
				rows,
				{ name = name, group = group, own = timer.own, total = timer.total, count = timer.count }
			)
		else
			skipped += 1
		end
	end
	table.sort(rows, function(a, b)
		return a.own > b.own
	end)
	local top = if type(args.top) == "number" then math.clamp(math.floor(args.top), 1, MAX_TOP) else TOP
	local scopes = {}
	for index = 1, math.min(#rows, top) do
		local row = rows[index]
		table.insert(scopes, {
			name = row.name,
			group = row.group,
			self = round(row.own * toMs),
			total = round(row.total * toMs),
			count = row.count,
		})
	end
	return {
		frames = #kept,
		read = read,
		seconds = round(sum / 1000),
		mean = round(sum / #kept),
		median = round(times[math.ceil(#times / 2)]),
		p95 = round(times[math.ceil(#times * 0.95)]),
		max = round(worst.ms),
		worst = worst.absolute,
		scopes = scopes,
		listed = #rows,
		skipped = skipped,
	}
end

-- Open a capture or dump and sum it up (see summarize).
local function summary(LibMP: any, data: buffer, args: any, window: { first: number?, last: number?, seconds: number? })
	local session = LibMP.Session.OpenFromBuffer(data)
	if not session or not session:IsValid() then
		if session then
			session:Dispose()
		end
		error("LibMP could not read this as a MicroProfiler capture", 0)
	end
	local ok, result = pcall(summarize, session, args, window)
	session:Dispose()
	if not ok then
		error(result, 0)
	end
	return result
end

-- The `microprofiler` tool. With `data` (a dump, base64) it sums that up; else it records
-- `seconds` (SECONDS by default, MAX_SECONDS at most) and, where `upload` posts to Hangar (Edit
-- mode, a server), posts the summary with the capture as `data` (base64) when it fits. A
-- multiplayer client cannot post: with `args.hold` its summary carries the capture as `data` for
-- its server to read in parts and post (see HangarBridge's serverActions.tool).
function MicroProfiler.run(args: any, upload: ((any) -> (boolean, string?))?): any
	local LibMP = loadLibMP()
	if type(args.data) == "string" then
		local data = EncodingService:Base64Decode(buffer.fromstring(args.data))
		return summary(LibMP, data, args, {})
	end
	local seconds = if type(args.seconds) == "number" then math.clamp(args.seconds, 0.1, MAX_SECONDS) else SECONDS
	local data, first, last, note = record(LibMP, seconds)
	local result = summary(LibMP, data, args, { first = first, last = last, seconds = seconds })
	result.recorded = seconds
	result.note = note
	if not upload and args.hold ~= true then
		return result
	end
	if buffer.len(data) <= MAX_POSTED then
		result.data = buffer.tostring(EncodingService:Base64Encode(data))
	else
		result.unsaved =
			`The capture came to {math.ceil(buffer.len(data) / (1024 * 1024))} MB, more than Hangar keeps (22 MB)`
	end
	if not upload then
		return result
	end
	local posted, problem = upload(result)
	if not posted then
		error(`Hangar did not take the capture: {problem}`, 0)
	end
	return { posted = true }
end

return MicroProfiler
