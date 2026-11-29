-- SPDX-License-Identifier: MPL-2.0
-- Adds the Hangar bridge to an official Rojo plugin model downloaded from Rojo's releases, and
-- makes the plugin mount Rojo only once the bridge is activated.
-- Usage: lune run patch_rojo_plugin.luau <Rojo.rbxm> <HangarBridge.luau> <output.rbxm>
-- Fails without writing anything when the plugin layout is not the one this patch expects.

local fs = require("@lune/fs")
local process = require("@lune/process")
local roblox = require("@lune/roblox")

local input, bridgePath, output = process.args[1], process.args[2], process.args[3]
if not (input and bridgePath and output) then
	error("Usage: lune run patch_rojo_plugin.luau <Rojo.rbxm> <HangarBridge.luau> <output.rbxm>", 0)
end

local roots = roblox.deserializeModel(fs.readFile(input))
local plugin = roots[1] and roots[1]:FindFirstChild("Plugin")
local app = plugin and plugin:FindFirstChild("App")
if not (plugin and plugin:IsA("Script") and app and app:IsA("ModuleScript")) then
	error("Unsupported Rojo plugin: Plugin.App was not found", 0)
end
if plugin:FindFirstChild("HangarBridge") then
	error("This Rojo plugin already contains the Hangar bridge", 0)
end

-- Where `anchor` occurs in `source`, which must be exactly once.
local function find(source: string, anchor: string): (number, number)
	local first, last = string.find(source, anchor, 1, true)
	if not first or string.find(source, anchor, last + 1, true) then
		error(`Unsupported Rojo version: expected exactly one "{anchor}"`, 0)
	end
	return first, last
end

local function replace(source: string, old: string, new: string): string
	local first, last = find(source, old)
	return string.sub(source, 1, first - 1) .. new .. string.sub(source, last + 1)
end

local function insertAfter(source: string, anchor: string, line: string): string
	local _, last = find(source, anchor)
	return string.sub(source, 1, last) .. "\n" .. line .. string.sub(source, last + 1)
end

local function insertBefore(source: string, anchor: string, line: string): string
	local first = find(source, anchor)
	return string.sub(source, 1, first - 1) .. line .. "\n\t" .. string.sub(source, first)
end

local source = app.Source
source = insertAfter(source, "function App:init()", "\trequire(script.Parent.HangarBridge).attach(self)")
source = insertAfter(source, "function App:willUnmount()", "\trequire(script.Parent.HangarBridge).detach(self)")
-- In App:startSession, before the session starts, so the bridge knows of it at once.
source = insertBefore(source, "serveSession:start()", "require(script.Parent.HangarBridge).session(self, serveSession)")
app.Source = source

-- The plugin's main script mounts Rojo only once the bridge is activated (see Bridge.start).
plugin.Source = replace(
	plugin.Source,
	[[local app = Roact.createElement(App, {
	plugin = plugin,
})
local tree = Roact.mount(app, game:GetService("CoreGui"), "Rojo UI")

plugin.Unloading:Connect(function()
	Roact.unmount(tree)
end)]],
	[[require(script.HangarBridge).start(plugin, function()
	local tree = Roact.mount(Roact.createElement(App, { plugin = plugin }), game:GetService("CoreGui"), "Rojo UI")
	return function()
		Roact.unmount(tree)
	end
end)]]
)

local bridge = roblox.Instance.new("ModuleScript")
bridge.Name = "HangarBridge"
bridge.Source = fs.readFile(bridgePath)
bridge.Parent = plugin

fs.writeFile(output, roblox.serializeModel(roots))
print(`Added the Hangar bridge to {output}`)
