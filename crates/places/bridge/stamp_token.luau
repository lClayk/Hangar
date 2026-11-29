-- SPDX-License-Identifier: MPL-2.0
-- Writes the one-time token a Hangar bridge activates with into a place file Hangar built.
-- Usage: lune run stamp_token.luau <place.rbxl> <token>

local fs = require("@lune/fs")
local process = require("@lune/process")
local roblox = require("@lune/roblox")

local path, token = process.args[1], process.args[2]
if not (path and token) then
	error("Usage: lune run stamp_token.luau <place.rbxl> <token>", 0)
end

local game = roblox.deserializePlace(fs.readFile(path))
game:GetService("ServerStorage"):SetAttribute("HangarToken", token)
fs.writeFile(path, roblox.serializePlace(game))
