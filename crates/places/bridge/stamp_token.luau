-- SPDX-License-Identifier: MPL-2.0
-- Writes the one-time token a Hangar bridge activates with into a place file Hangar built, with
-- the port of the Hangar that issued it.
-- Usage: lune run stamp_token.luau <place.rbxl> <token> <port>

local fs = require("@lune/fs")
local process = require("@lune/process")
local roblox = require("@lune/roblox")

local path, token, port = process.args[1], process.args[2], tonumber(process.args[3])
if not (path and token and port) then
	error("Usage: lune run stamp_token.luau <place.rbxl> <token> <port>", 0)
end

local game = roblox.deserializePlace(fs.readFile(path))
game:GetService("ServerStorage"):SetAttribute("HangarToken", token)
game:GetService("ServerStorage"):SetAttribute("HangarPort", port)
fs.writeFile(path, roblox.serializePlace(game))
