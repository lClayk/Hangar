-- Builds one demo place from build.py's data, in an empty baseplate. Everything is a real part, terrain or avatar.
local Http, Lighting, Players, Storage = game:GetService("HttpService"), game:GetService("Lighting"), game:GetService("Players"), game:GetService("ServerStorage")
local Terrain = workspace.Terrain
local Build = {}

local function folder(path)
	local at = workspace
	for i, name in string.split(path, "/") do
		local next = at:FindFirstChild(name)
		if not next then
			next = Instance.new(if name == "Map" or name == "Spawns" or (name == "Obby" and i == 1) then "Folder" else "Model")
			next.Name, next.Parent = name, at
		end
		at = next
	end
	return at
end

-- Outfits by Roblox. A player without a shirt wears the classic plain colors.
local people = {
	bacon = { HairAccessory = "63690008", Shirt = 144076358, Pants = 144076760, skin = "#eab892" },
	short = { HairAccessory = "62234425", Shirt = 382538059, Pants = 398633812, skin = "#7c5c46" },
	blonde = { HairAccessory = "376526888", Pants = 382537950, skin = "#ffcc99", torso = "#c4281c" },
	bun = { HairAccessory = "48474294", Shirt = 607785314, Pants = 129458426, skin = "#cc8e69" },
}
local anims = { idle = 180435571, run = 180426354, jump = 125750702, fall = 180436148, wave = 128777973 }

-- A classic avatar, standing with its feet at `at` and turned by `turn` degrees (0 faces the camera).
function Build.person(who, name, at, turn, parent)
	local d = Instance.new("HumanoidDescription")
	for _, k in { "HeadColor", "TorsoColor", "LeftArmColor", "RightArmColor", "LeftLegColor", "RightLegColor" } do d[k] = Color3.fromHex(people[who].skin) end
	if people[who].torso then d.TorsoColor = Color3.fromHex(people[who].torso) end
	for k, v in people[who] do if k ~= "skin" and k ~= "torso" then d[k] = v end end
	d.Face = 144075659
	local m = Players:CreateHumanoidModelFromDescription(d, Enum.HumanoidRigType.R6)
	m.Name, m.Humanoid.DisplayDistanceType = name, Enum.HumanoidDisplayDistanceType.None
	m.HumanoidRootPart.Anchored = true
	m.Parent = parent or workspace
	Build.place(m, at, turn)
	return m
end
function Build.place(m, at, turn)
	m.HumanoidRootPart.CFrame = CFrame.new(at + Vector3.new(0, 3, 0)) * CFrame.Angles(0, math.rad(180 + turn), 0)
end
-- Holds one moment of one of Roblox's own animations.
function Build.pose(m, name, time)
	local animator = m.Humanoid:FindFirstChildOfClass("Animator") or Instance.new("Animator", m.Humanoid)
	for _, t in animator:GetPlayingAnimationTracks() do t:Stop(0) end
	local a = Instance.new("Animation")
	a.AnimationId = "rbxassetid://" .. anims[name]
	local t = animator:LoadAnimation(a)
	local waited = 0
	while t.Length == 0 and waited < 4 do waited += task.wait() end
	t:Play(0, 1, 0)
	t.TimePosition = time % math.max(t.Length, 0.01)
	pcall(function() animator:StepAnimations(0) end)
	return t.Length
end

-- Trees and bushes come from the Synty Nature Pack that Roblox publishes (asset 6933438443), kept in ServerStorage.
local kinds = { leafy = { "Tree_03", "Tree_Round_02", "Tree_Round_03", "Tree_Round_04" }, pine = { "PolyPine_02", "PolyPine_03", "PolyPine_Sparse_02", "PolyPine_Sparse_03" }, bush = { "Hedge_Bush" } }
local sorted = {}
for kind, names in kinds do
	sorted[kind] = {}
	for _, d in if Storage:FindFirstChild("Synty") then Storage.Synty:GetDescendants() else {} do
		for _, n in names do if d:IsA("BasePart") and d.Name:find(n, 1, true) then table.insert(sorted[kind], d) end end
	end
	table.sort(sorted[kind], function(x, y) return x.Name < y.Name end)
end
Build.kinds = sorted
local function tree(t, kind, tall)
	local from = sorted[kind][1 + math.floor(math.abs(t[1] * 3 + t[2])) % #sorted[kind]]
	local o = from:Clone()
	o.Name, o.Anchored = if kind == "bush" then "Bush" else "Tree", true
	o.Size *= tall * t[4] / from.Size.Y
	o.CFrame = CFrame.new(t[1], t[3] + o.Size.Y / 2 - 0.25, -t[2]) * CFrame.Angles(0, t[1] + t[2], 0)
	o.Parent = folder(if kind == "bush" then "Map/Bushes" else "Map/Trees")
end

local function fill(x0, y0, x1, y1, top, deep, material)
	-- A full voxel shows about 2 studs above its top.
	Terrain:FillBlock(CFrame.new((x0 + x1) / 2, top - 2 - deep / 2, -(y0 + y1) / 2), Vector3.new(x1 - x0, deep, y1 - y0), material)
end

function Build.scene(name)
	local text = {}
	local source = Storage[name]
	for i = 0, #source:GetChildren() - 1 do table.insert(text, source[tostring(i)].Value) end
	local data = Http:JSONDecode(table.concat(text))
	for _, c in workspace:GetChildren() do if c ~= Terrain and not c:IsA("Camera") then c:Destroy() end end
	Terrain:Clear()

	for _, p in data.parts do
		local o = Instance.new(if p.spawn then "SpawnLocation" else "Part")
		if p.sh then o.Shape = Enum.PartType[p.sh] end
		o.Name, o.Anchored, o.Size, o.Color, o.Material = p.n, true, Vector3.new(unpack(p.s)), Color3.fromHex(p.c), Enum.Material[p.m]
		o.TopSurface, o.BottomSurface = Enum.SurfaceType.Smooth, Enum.SurfaceType.Smooth
		o.CFrame, o.Transparency = CFrame.new(p.p[1], p.p[2], p.p[3], unpack(p.r)), p.t or 0
		if p.spawn then
			local d = Instance.new("Decal", o)
			d.Texture, d.Face = "rbxasset://textures/SpawnLocation.png", Enum.NormalId.Top
		end
		if p.light then
			local l = Instance.new("PointLight", o)
			l.Brightness, l.Range, l.Color, l.Shadows = p.light[1], p.light[2], Color3.fromHex(p.light[3]), true
		end
		if p.text then
			local g = Instance.new("SurfaceGui", o)
			g.Face, g.SizingMode, g.PixelsPerStud, g.LightInfluence = Enum.NormalId.Back, Enum.SurfaceGuiSizingMode.PixelsPerStud, p.px, if p.glow then 0 else 1
			local l = Instance.new("TextLabel", g)
			l.Size, l.Position, l.BackgroundTransparency, l.Text, l.TextScaled = UDim2.fromScale(0.9, 0.86), UDim2.fromScale(0.05, 0.07), 1, p.text, true
			l.TextColor3, l.Font = Color3.fromHex(p.tc), Enum.Font[p.font]
		end
		if p.price then
			local g = Instance.new("BillboardGui", o)
			g.Name, g.Size, g.StudsOffset, g.AlwaysOnTop, g.LightInfluence = "PriceTag", UDim2.fromScale(3.4, 1.1), Vector3.new(0, 1.7, 0), true, 0
			local l = Instance.new("TextLabel", g)
			l.Name, l.Size, l.BackgroundTransparency, l.Text, l.TextScaled, l.TextColor3, l.Font = "Price", UDim2.fromScale(1, 1), 1, "R$ " .. p.price, true, Color3.new(1, 1, 1), Enum.Font.FredokaOne
			local s = Instance.new("UIStroke", l)
			s.Thickness, s.Color = 2.5, Color3.fromRGB(20, 22, 28)
		end
		o.Parent = folder(p.g)
	end
	for _, l in data.lights do
		local o = Instance.new("Part")
		o.Name, o.Anchored, o.Transparency, o.CanCollide, o.Size, o.Position = "RoomLight", true, 1, false, Vector3.one, Vector3.new(l[1], l[3], -l[2])
		local p = Instance.new("PointLight", o)
		p.Brightness, p.Range, p.Color, p.Shadows = l[4], l[5], Color3.fromHex(l[6]), true
		o.Parent = folder("Map/Lights")
	end
	if data.grass then fill(data.grass[1], data.grass[2], data.grass[3], data.grass[4], 0, 8, Enum.Material.Grass) end
	if data.sand then
		fill(data.sand[1], data.sand[2], data.sand[3], data.sand[4], 0, 8, Enum.Material.Sand)
		for _, d in { { -60, 95, 26 }, { 46, 110, 34 }, { 90, 80, 24 }, { -100, 120, 36 } } do Terrain:FillBall(Vector3.new(d[1], -d[3] * 0.55, -d[2]), d[3], Enum.Material.Sand) end
	end
	for _, r in data.path do
		local o = Instance.new("Part")
		-- No grass grows under a path.
		Terrain:FillBlock(CFrame.new((r[1] + r[3]) / 2, 0, -(r[2] + r[4]) / 2), Vector3.new(r[3] - r[1], 24, r[4] - r[2]), Enum.Material.Air)
		fill(r[1] - 1, r[2] - 1, r[3] + 1, r[4] + 1, -4, 8, Enum.Material.Slate)
		o.Name, o.Anchored, o.Material, o.Color = "Path", true, Enum.Material.Cobblestone, Color3.fromHex("#b5aca0")
		o.Size, o.Position = Vector3.new(r[3] - r[1] + 4, 6, r[4] - r[2] + 4), Vector3.new((r[1] + r[3]) / 2, -2.82, -(r[2] + r[4]) / 2)
		o.Parent = folder("Map")
	end
	for _, i in data.islands or {} do
		local x, y, w, z = i[1], i[2], i[3], i[4]
		fill(x - w / 2, y - w * 0.4, x + w / 2, y + w * 0.4, z, 110, Enum.Material.Rock)
		fill(x - w / 2 - 1, y - w * 0.4 - 1, x + w / 2 + 1, y + w * 0.4 + 1, z, 5, Enum.Material.Grass)
	end
	if data.canyon then fill(-500, -160, 500, 500, -58, 12, Enum.Material.Water) end
	for _, t in data.trees do tree(t, if data.pine then "pine" else "leafy", if data.pine then 19 else 17) end
	for _, t in data.bushes or {} do tree(t, "bush", 2.6) end

	Lighting:ClearAllChildren()
	Lighting.LightingStyle, Lighting.PrioritizeLightingQuality = Enum.LightingStyle.Realistic, true
	Terrain.GrassLength = 0.25
	Terrain:SetMaterialColor(Enum.Material.Grass, Color3.fromHex("#6d9a47"))
	Terrain:SetMaterialColor(Enum.Material.Sand, Color3.fromHex("#c9a172"))
	Lighting.ClockTime, Lighting.GeographicLatitude = data.clock, data.lat or 60
	Lighting.Brightness, Lighting.ExposureCompensation, Lighting.GlobalShadows, Lighting.EnvironmentDiffuseScale, Lighting.EnvironmentSpecularScale = if data.night then 2 else 2.4, 0, true, 1, 1
	Lighting.OutdoorAmbient, Lighting.Ambient = if data.night then Color3.fromRGB(70, 78, 116) else Color3.fromRGB(150, 150, 150), if data.night then Color3.fromRGB(44, 48, 70) else Color3.fromRGB(112, 110, 106)
	Instance.new("Sky", Lighting)
	local a = Instance.new("Atmosphere", Lighting)
	a.Density, a.Offset, a.Haze, a.Glare = if data.canyon then 0.2 else 0.28, if data.canyon then 0.1 else 0.2, if data.canyon then 0.5 else 1, 0
	if data.canyon then
		-- Clear air and deep water, so the pads stand out against the cliffs.
		Lighting.Brightness, Lighting.OutdoorAmbient = 2.9, Color3.fromRGB(120, 124, 132)
		Terrain.WaterColor, Terrain.WaterTransparency, Terrain.WaterReflectance, Terrain.WaterWaveSize = Color3.fromRGB(18, 74, 98), 0.2, 0.35, 0.1
		Instance.new("ColorCorrectionEffect", Lighting).Contrast = 0.08
	end
	a.Color = Color3.fromRGB(199, 210, 224)
	local b = Instance.new("BloomEffect", Lighting)
	b.Intensity, b.Size, b.Threshold = 0.4, 20, 1.8
	Instance.new("SunRaysEffect", Lighting).Intensity = 0.05
	local at, look = data.cam[1], data.cam[2]
	local cam = workspace.CurrentCamera
	cam.FieldOfView = data.fov
	cam.CFrame = CFrame.lookAt(Vector3.new(at[1], at[3], -at[2]), Vector3.new(look[1], look[3], -look[2]))
	cam.Focus = CFrame.new(Vector3.new(look[1], look[3], -look[2]))
	game:GetService("Selection"):Set({})
	return #data.parts
end

local Selection = game:GetService("Selection")
local function simple(parent, name, size, at, color, material)
	local p = Instance.new("Part")
	p.Name, p.Anchored, p.Size, p.Position, p.Color, p.Material, p.Parent = name, true, size, at, Color3.fromHex(color), Enum.Material[material], parent
	return p
end

-- The lobby's door and doorway, 8 or 10 studs tall, and the lamp over it.
function Build.door(tall, lit, open)
	local lobby = folder("Lobby")
	for _, n in { "Door", "Doorway", "Lamp" } do local o = lobby:FindFirstChild(n) if o then o:Destroy() end end
	local h, trim = if tall then 10 else 8, "#efeae0"
	local way = Instance.new("Model", lobby)
	way.Name = "Doorway"
	simple(way, "Wall", Vector3.new(4.8, 16.4 - h - 0.1, 1.2), Vector3.new(0, h + 0.1 + (16.4 - h - 0.1) / 2, -0.6), "#93a3bd", "Plaster")
	for _, x in { -2.4, 2.4 } do simple(way, "Frame", Vector3.new(0.6, h + 0.1, 1.8), Vector3.new(x, (h + 0.1) / 2, -0.5), trim, "Wood") end
	simple(way, "Frame", Vector3.new(5.4, 0.7, 1.8), Vector3.new(0, h + 0.35, -0.5), trim, "Wood")
	local d = simple(lobby, "Door", Vector3.new(4.1, h, 0.4), Vector3.new(0, h / 2, -0.2), "#e07a31", "WoodPlanks")
	if open then d.CFrame = CFrame.new(-2.05, h / 2, -0.4) * CFrame.Angles(0, math.rad(100), 0) * CFrame.new(2.05, 0, 0) end
	if lit then
		local l, y = Instance.new("Model"), h + 2.6
		l.Name = "Lamp"
		simple(l, "Mount", Vector3.new(0.5, 1, 0.3), Vector3.new(0, y + 0.5, 0.15), "#2a2d36", "Metal"); simple(l, "Arm", Vector3.new(0.22, 0.22, 1.5), Vector3.new(0, y + 0.8, 0.8), "#2a2d36", "Metal")
		simple(l, "Top", Vector3.new(1.3, 0.3, 1.3), Vector3.new(0, y + 0.35, 1.4), "#2a2d36", "Metal"); simple(l, "Base", Vector3.new(1.2, 0.18, 1.2), Vector3.new(0, y - 0.95, 1.4), "#2a2d36", "Metal")
		local g = simple(l, "Light", Vector3.new(0.95, 1.1, 0.95), Vector3.new(0, y - 0.35, 1.4), "#ff9a3d", "Neon")
		local p = Instance.new("PointLight", g)
		p.Brightness, p.Range, p.Color, p.Shadows = 2.2, 22, Color3.fromHex("#ffa254"), true
		l.Parent = lobby
	end
	return d, lobby:FindFirstChild("Lamp")
end

-- The shoots. Each step shows a marker that watch.py waits for before it takes the picture.
local marker
local function mark(n)
	if not marker then
		local g = Instance.new("ScreenGui")
		g.Name, g.IgnoreGuiInset, g.DisplayOrder = "HangarMarker", true, 1000
		marker = Instance.new("Frame", g)
		marker.AnchorPoint, marker.Position, marker.Size, marker.BorderSizePixel = Vector2.new(0, 1), UDim2.fromScale(0, 1), UDim2.fromOffset(16, 16), 0
		local core = game:GetService("CoreGui")
		while core:FindFirstChild("HangarMarker") do core.HangarMarker:Destroy() end
		g.Parent = core
	end
	marker.Visible = n ~= "off"
	if n ~= "off" then marker.BackgroundColor3 = if n == "end" then Color3.new(0, 0, 1) else Color3.fromRGB(200, n // 16 * 16 + 8, n % 16 * 16 + 8) end
end
Build.mark = mark
local function script(class, name, parent, source)
	local o = parent:FindFirstChild(name) or Instance.new(class)
	o.Name, o.Source, o.Parent = name, source, parent
	return o
end

-- One path through the obby at Roblox's walk speed, jump power and gravity: x, height, animation and its time.
function Build.run(pad3, fails)
	local G, V, SPEED, dt = 196.2, 50, 16, 1 / 14
	local pads = { { 0, 4, 0.25 }, { 12, 2.5, 0.6 }, { 22.5, 2.5, 1.2 }, { pad3, 2.5, 1.7 }, { 46.5, 4.5, 2.2 } }
	local out, x, z, clock = {}, -1.2, pads[1][3], 0
	for i, pad in pads do
		z = pad[3]
		local edge = if i == 5 then 47 else pad[1] + pad[2] - 0.35
		while x < edge do table.insert(out, { x, z, "run", clock }); x += SPEED * dt; clock += dt end
		local next = pads[i + 1]
		if not next then break end
		local air = 0
		while true do
			air += dt; x += SPEED * dt
			local y, front = z + V * air - G / 2 * air * air, next[1] - next[2]
			if y <= next[3] and V - G * air < 0 then
				if x > front - 0.4 and not (fails and i == 3) then break end
				if y < -24 then return out end
				x = math.min(x, front - 0.6)
			end
			table.insert(out, { x, y, if y > next[3] - 1 then "jump" else "fall", air })
		end
	end
	for i = 0, 5 do table.insert(out, { 47, 2.2, "wave", 0.3 + i * 0.18 }) end
	return out
end

function Build.shoot(what, from)
	local n = from or 0
	-- The picture is taken once the marker is gone again.
	local function drawn(k) for _ = 1, k do game:GetService("RunService").RenderStepped:Wait() end end
	local function snap(wait) task.wait(wait or 0.05); drawn(4); mark(n); n += 1; drawn(4); task.wait(0.2); mark("off"); drawn(4); task.wait(0.4) end
	local function tool(name) if not plugin then return end plugin:SelectRibbonTool(Enum.RibbonTool[name], UDim2.new()) end
	tool("Select")
	if what == "stills" then
		script("ModuleScript", "Products", game.ReplicatedStorage, "return {}"); script("Script", "Shop", game.ServerScriptService, "")
		Build.scene("lobby")
		Build.pose(Build.person("bun", "Player1", Vector3.new(3.4, 0.2, 8.4), 160, folder("Map")), "wave", 0.5); Build.pose(Build.person("short", "Player2", Vector3.new(-2.8, 0.2, 5.6), 200, folder("Map")), "idle", 0.2)
		Selection:Set({ workspace.Lobby.LampLeft, workspace.Lobby.LampRight }); snap(4)
		Build.scene("arena")
		for _, p in { { "bacon", 1, -13, 1.2, 4.5, 24, "idle", 0.1 }, { "blonde", 2, 0.5, 1.2, 1, 5, "idle", 0.5 }, { "short", 3, 13.5, 1.2, 6, -20, "idle", 0.7 }, { "bun", 4, 5.5, 0.4, -7, 130, "run", 0.2 } } do
			Build.pose(Build.person(p[1], "Player" .. p[2], Vector3.new(p[3], p[4], p[5]), p[6], folder("Map")), p[7], p[8])
		end
		Selection:Set({ workspace.Spawns.Spawn1, workspace.Spawns.Spawn2, workspace.Spawns.Spawn3 }); snap(4)
	elseif what == "shop" then
		local products = script("ModuleScript", "Products", game.ReplicatedStorage, "return {}")
		script("Script", "Shop", game.ServerScriptService, "")
		Build.scene("shop")
		Build.pose(Build.person("bacon", "Player1", Vector3.new(-7.6, 0.2, 8.6), 150, folder("Map")), "idle", 0.3)
		local crate = workspace.Shop.Crate
		Selection:Set({ crate }); snap(4)
		Selection:Set({ products }); snap(0.8)
		crate.PriceTag.Price.Text, crate.PriceTag.Price.TextColor3 = "R$ 149", Color3.fromRGB(255, 209, 92); snap(0.4)
		tool("Move"); Selection:Set({ crate })
		for i = 0, 12 do crate.Position = Vector3.new(-0.6 + 0.3 * i, crate.Position.Y, crate.Position.Z); snap(if i == 0 then 1 else 0.3) end
	elseif what == "door" then
		Build.scene("door")
		Build.door(false, false, false)
		task.wait(3)
		for _, tall in { false, true } do for _, lit in { false, true } do
			local d, l = Build.door(tall, lit, false)
			Selection:Set({ d }); snap(0.9)
			Selection:Set({}); snap(0.5)
			if l then Selection:Set({ l }); snap(0.7) end
			Build.door(tall, lit, true); Selection:Set({})
			local a, b = Build.person("bacon", "Player1", Vector3.new(-0.4, 0, 1.9), 174, workspace), Build.person("short", "Player2", Vector3.new(3.4, 0, 5.4), 146, workspace)
			Build.pose(a, "run", 0.2); Build.pose(b, "run", 0.55); snap(1.2)
			a:Destroy(); b:Destroy()
		end end
	elseif what == "obby" then
		Build.scene("obby")
		local pad = workspace.Obby.Jump3
		Selection:Set({ pad }); task.wait(4); Selection:Set({}); snap(0.5)
		tool("Move"); Selection:Set({ pad }); snap(0.8)
		for i = 1, 6 do pad.Position = Vector3.new(36.4 - 2 * i / 6, pad.Position.Y, 0); snap(0.3) end
		tool("Select"); Selection:Set({}); snap(0.5)
	elseif what == "fail" or what == "win" then
		-- Once in a playtest's client, for Studio's play controls and the game's top bar, then in Edit mode, which draws at full quality without focus.
		local pad, cam = workspace.Obby.Jump3, workspace.CurrentCamera
		pad.Position = Vector3.new(if what == "fail" then 36.4 else 34.4, pad.Position.Y, 0)
		if game:GetService("RunService"):IsRunning() then
			local me = Players.LocalPlayer.Character
			if me then me:Destroy() end
			cam.CameraType = Enum.CameraType.Scriptable
			for _, gui in { "PlayerList", "Chat", "Backpack", "Health", "EmotesMenu" } do game:GetService("StarterGui"):SetCoreGuiEnabled(Enum.CoreGuiType[gui], false) end
		end
		cam.FieldOfView, cam.CFrame = 40, CFrame.lookAt(Vector3.new(15, 11, 44), Vector3.new(23.2, 1.6, 0))
		local p = workspace:FindFirstChild("Player1") or game.ReplicatedStorage.Player1
		p.Parent = workspace
		task.wait(1.5); snap(0.5)
		for _, f in Build.run(pad.Position.X, what == "fail") do
			Build.place(p, Vector3.new(f[1], f[2], 0), if f[3] == "wave" then 25 else 90)
			Build.pose(p, f[3], f[4]); snap(0.05)
		end
	end
	mark("end")
	return n
end

return Build
