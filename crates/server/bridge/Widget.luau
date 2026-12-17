--!strict
-- SPDX-License-Identifier: MPL-2.0
-- The Hangar Sync widget, drawn in Studio's theme: a status line (a dot for the state, then the
-- project), what the connection is doing, a smaller detail line, and the controls that fit the
-- state: a port with Connect, or Use files and Keep Studio, and below them the button that
-- stops (Cancel or Disconnect) once Connect was pressed. HangarBridge decides what it shows (`show`) and what its controls do.
--
-- It changes only when what it shows changes, or when Studio's theme or the mouse over a button
-- does; nothing animates and nothing polls.

export type Tone = "off" | "ok" | "busy" | "error"
export type View = {
	tone: Tone,
	title: string,
	state: string,
	detail: string?,
	-- connect: the port and Connect. choose: Use files and Keep Studio, then stop. stop: just stop.
	controls: "connect" | "choose" | "stop",
	-- The stop button's label.
	stop: string?,
}
export type Handlers = {
	connect: (port: string) -> (),
	choose: (keep: "files" | "studio") -> (),
	stop: () -> (),
}
export type Widget = {
	gui: DockWidgetPluginGui,
	show: (view: View) -> (),
	setPort: (text: string) -> (),
}

local REGULAR = Font.new("rbxasset://fonts/families/BuilderSans.json")
local BOLD = Font.new("rbxasset://fonts/families/BuilderSans.json", Enum.FontWeight.Bold)
local Color = Enum.StudioStyleGuideColor
local Modifier = Enum.StudioStyleGuideModifier
-- The state dot's green; Studio's theme has no success color.
local GREEN_DARK, GREEN_LIGHT = Color3.fromRGB(63, 185, 80), Color3.fromRGB(26, 127, 55)
-- Text and button sizes, and the gap between rows.
local TITLE_SIZE, TEXT_SIZE, DETAIL_SIZE, BUTTON_HEIGHT, GAP = 16, 14, 13, 26, 10
-- The text lines start where the title does, after the dot.
local INDENT = 16

local Widget = {}

local function themeColor(color: Enum.StudioStyleGuideColor, modifier: Enum.StudioStyleGuideModifier?): Color3
	return settings().Studio.Theme:GetColor(color, modifier or Modifier.Default)
end

local function isDark(): boolean
	local background = themeColor(Color.MainBackground)
	return background.R + background.G + background.B < 1.5
end

function Widget.new(plugin: Plugin, handlers: Handlers): Widget
	local gui = plugin:CreateDockWidgetPluginGuiAsync(
		"HangarSync",
		DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Float, false, false, 300, 170, 220, 120)
	)
	gui.Title = "Hangar Sync"
	gui.ZIndexBehavior = Enum.ZIndexBehavior.Sibling

	-- Everything that takes a theme color repaints from here when Studio's theme changes.
	local painters: { () -> () } = {}
	local function paint(painter: () -> ())
		table.insert(painters, painter)
		painter()
	end

	local root = Instance.new("Frame")
	root.Size = UDim2.fromScale(1, 1)
	root.BorderSizePixel = 0
	root.Parent = gui
	paint(function()
		root.BackgroundColor3 = themeColor(Color.MainBackground)
	end)
	local padding = Instance.new("UIPadding")
	padding.PaddingTop, padding.PaddingBottom = UDim.new(0, 12), UDim.new(0, 12)
	padding.PaddingLeft, padding.PaddingRight = UDim.new(0, 12), UDim.new(0, 12)
	padding.Parent = root
	local rows = Instance.new("UIListLayout")
	rows.Padding = UDim.new(0, GAP)
	rows.SortOrder = Enum.SortOrder.LayoutOrder
	rows.Parent = root

	local function label(parent: Instance, font: Font, size: number, color: Enum.StudioStyleGuideColor): TextLabel
		local item = Instance.new("TextLabel")
		item.BackgroundTransparency = 1
		item.FontFace = font
		item.TextSize = size
		item.TextXAlignment = Enum.TextXAlignment.Left
		item.Parent = parent
		paint(function()
			item.TextColor3 = themeColor(color)
		end)
		return item
	end

	-- The status: the dot and title on one line, then the state and detail, wrapping when narrow.
	local status = Instance.new("Frame")
	status.LayoutOrder = 1
	status.BackgroundTransparency = 1
	status.Size = UDim2.fromScale(1, 0)
	status.AutomaticSize = Enum.AutomaticSize.Y
	status.Parent = root
	local lines = Instance.new("UIListLayout")
	lines.Padding = UDim.new(0, 3)
	lines.SortOrder = Enum.SortOrder.LayoutOrder
	lines.Parent = status

	local head = Instance.new("Frame")
	head.LayoutOrder = 1
	head.BackgroundTransparency = 1
	head.Size = UDim2.new(1, 0, 0, 20)
	head.Parent = status
	local dot = Instance.new("Frame")
	dot.AnchorPoint = Vector2.new(0, 0.5)
	dot.Position = UDim2.fromScale(0, 0.5)
	dot.Size = UDim2.fromOffset(8, 8)
	dot.BorderSizePixel = 0
	dot.Parent = head
	local round = Instance.new("UICorner")
	round.CornerRadius = UDim.new(0.5, 0)
	round.Parent = dot
	local title = label(head, BOLD, TITLE_SIZE, Color.MainText)
	title.Position = UDim2.fromOffset(INDENT, 0)
	title.Size = UDim2.new(1, -INDENT, 1, 0)
	title.TextTruncate = Enum.TextTruncate.AtEnd

	local function textLine(order: number, size: number, color: Enum.StudioStyleGuideColor): TextLabel
		local item = label(status, REGULAR, size, color)
		item.LayoutOrder = order
		item.Size = UDim2.fromScale(1, 0)
		item.AutomaticSize = Enum.AutomaticSize.Y
		item.TextWrapped = true
		local inset = Instance.new("UIPadding")
		inset.PaddingLeft = UDim.new(0, INDENT)
		inset.Parent = item
		return item
	end
	local state = textLine(2, TEXT_SIZE, Color.MainText)
	local detail = textLine(3, DETAIL_SIZE, Color.DimmedText)

	-- A row of buttons; those that fill share its width.
	local function buttonRow(order: number): Frame
		local frame = Instance.new("Frame")
		frame.LayoutOrder = order
		frame.BackgroundTransparency = 1
		frame.Size = UDim2.new(1, 0, 0, BUTTON_HEIGHT)
		frame.Parent = root
		local layout = Instance.new("UIListLayout")
		layout.FillDirection = Enum.FillDirection.Horizontal
		layout.Padding = UDim.new(0, 8)
		layout.SortOrder = Enum.SortOrder.LayoutOrder
		layout.Parent = frame
		return frame
	end
	local controls = buttonRow(2)
	local footer = buttonRow(3)

	local function corner(item: GuiObject)
		local rounded = Instance.new("UICorner")
		rounded.CornerRadius = UDim.new(0, 4)
		rounded.Parent = item
	end

	-- A button in Studio's colors: `main` for the one to pick first. Hover and press shade it.
	local function button(parent: Frame, text: string, order: number, main: boolean, fill: boolean): TextButton
		local item = Instance.new("TextButton")
		item.LayoutOrder = order
		item.Text = text
		item.FontFace = BOLD
		item.TextSize = TEXT_SIZE
		item.AutoButtonColor = false
		item.BorderSizePixel = 0
		item.Size = UDim2.fromScale(0, 1)
		item.AutomaticSize = Enum.AutomaticSize.X
		item.Parent = parent
		corner(item)
		local inset = Instance.new("UIPadding")
		inset.PaddingLeft, inset.PaddingRight = UDim.new(0, 12), UDim.new(0, 12)
		inset.Parent = item
		local stroke = Instance.new("UIStroke")
		stroke.ApplyStrokeMode = Enum.ApplyStrokeMode.Border
		stroke.Parent = item
		if fill then
			local flex = Instance.new("UIFlexItem")
			flex.FlexMode = Enum.UIFlexMode.Fill
			flex.Parent = item
		end
		local hovered, pressed = false, false
		local function repaint()
			local base = themeColor(if main then Color.DialogMainButton else Color.Button)
			local text = themeColor(if main then Color.DialogMainButtonText else Color.ButtonText)
			local shade = if pressed then 0.2 elseif hovered then 0.1 else 0
			item.BackgroundColor3 = base:Lerp(text, shade)
			item.TextColor3 = text
			stroke.Color = if main then base else themeColor(Color.ButtonBorder)
		end
		paint(repaint)
		item.MouseEnter:Connect(function()
			hovered = true
			repaint()
		end)
		item.MouseLeave:Connect(function()
			hovered, pressed = false, false
			repaint()
		end)
		item.MouseButton1Down:Connect(function()
			pressed = true
			repaint()
		end)
		item.MouseButton1Up:Connect(function()
			pressed = false
			repaint()
		end)
		return item
	end

	local port = Instance.new("TextBox")
	port.LayoutOrder = 1
	port.Size = UDim2.new(0, 64, 1, 0)
	-- Wider for another machine's name and code.
	port.AutomaticSize = Enum.AutomaticSize.X
	port.FontFace = REGULAR
	port.TextSize = TEXT_SIZE
	port.ClearTextOnFocus = false
	port.BorderSizePixel = 0
	port.PlaceholderText = "Port"
	port.Parent = controls
	corner(port)
	local portStroke = Instance.new("UIStroke")
	portStroke.ApplyStrokeMode = Enum.ApplyStrokeMode.Border
	portStroke.Parent = port
	local focused = false
	local function paintPort()
		port.BackgroundColor3 = themeColor(Color.InputFieldBackground)
		port.TextColor3 = themeColor(Color.MainText)
		port.PlaceholderColor3 = themeColor(Color.DimmedText)
		portStroke.Color = if focused
			then themeColor(Color.DialogMainButton)
			else themeColor(Color.InputFieldBorder):Lerp(themeColor(Color.MainText), 0.15)
	end
	paint(paintPort)
	port.Focused:Connect(function()
		focused = true
		paintPort()
	end)

	local connect = button(controls, "Connect", 2, true, true)
	local files = button(controls, "Use files", 3, true, true)
	local keep = button(controls, "Keep Studio", 4, false, true)
	local stop = button(footer, "Disconnect", 1, false, false)

	port.FocusLost:Connect(function(enter: boolean)
		focused = false
		paintPort()
		if enter then
			handlers.connect(port.Text)
		end
	end)
	connect.Activated:Connect(function()
		handlers.connect(port.Text)
	end)
	files.Activated:Connect(function()
		handlers.choose("files")
	end)
	keep.Activated:Connect(function()
		handlers.choose("studio")
	end)
	stop.Activated:Connect(handlers.stop)

	local tone: Tone = "off"
	paint(function()
		dot.BackgroundColor3 = if tone == "ok"
			then (if isDark() then GREEN_DARK else GREEN_LIGHT)
			elseif tone == "busy" then themeColor(Color.WarningText)
			elseif tone == "error" then themeColor(Color.ErrorText)
			else themeColor(Color.DimmedText)
	end)
	local paintDot = painters[#painters]

	settings().Studio.ThemeChanged:Connect(function()
		for _, painter in painters do
			painter()
		end
	end)

	local widget = {} :: Widget
	widget.gui = gui
	function widget.show(view: View)
		tone = view.tone
		paintDot()
		title.Text = view.title
		state.Text = view.state
		detail.Text = view.detail or ""
		detail.Visible = view.detail ~= nil
		controls.Visible = view.controls ~= "stop"
		port.Visible = view.controls == "connect"
		connect.Visible = view.controls == "connect"
		files.Visible = view.controls == "choose"
		keep.Visible = view.controls == "choose"
		footer.Visible = view.controls ~= "connect"
		stop.Text = view.stop or "Disconnect"
	end
	function widget.setPort(text: string)
		port.Text = text
	end
	return widget
end

return Widget
