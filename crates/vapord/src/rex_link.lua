-- Vapor's one open connection to Rex. The daemon keeps this script running with
-- `rex do --all`. It prints one JSON object per line: the server that answers, the layout at
-- the start and after each change, and a reply to each command.
--
-- Commands come through a named pipe that `cat` reads, one JSON object per line. Reading
-- standard input here would stop everything else. When the daemon goes away, `cat` ends and
-- so does this script, so nothing is left behind.

io.stdout:setvbuf("no")

local function say(message)
  io.write(assert(rex.json.encode(message)), "\n")
end

-- An empty table would arrive as an object, so an empty list is left out.
local function list(rows)
  if #rows > 0 then return rows end
end

local server = assert(rex.call("server.status"))
if (server.api_revision or 0) < rex.args.oldest then
  say({ too_old = true })
  rex.stop()
  return
end
local socket
for _, listener in ipairs(server.listeners or {}) do
  if listener.transport == "unix" and (listener.primary or not socket) then
    socket = (listener.addresses or {})[1]
  end
end
say({ up = { instance = server.instance_id, socket = socket } })

-- Where each pane of a layer starts, so that Vapor lists a tab's panes in reading order.
local function corners(node, at)
  if not node then return end
  if node.split then
    corners(node.split.before, at)
    corners(node.split.after, at)
  elseif node.block_id and node.rect then
    at[node.block_id] = node.rect
  end
end

local function read_tabs(group)
  local view, tabs = rex.call("session.view", { session_id = group }), {}
  for _, window in ipairs(view and view.windows or {}) do
    local panes = {}
    for depth, layer in ipairs(window.layers or {}) do
      local at = {}
      corners(layer.layout, at)
      for _, block in ipairs(layer.blocks or {}) do
        local corner = at[block.block_id] or { 0, 0 }
        panes[#panes + 1] = {
          block = block.block_id, label = block.label, layer = depth, x = corner[1], y = corner[2],
        }
      end
    end
    tabs[#tabs + 1] = { id = window.window_id, name = window.label, panes = list(panes) }
  end
  return tabs
end

-- `fresh` marks the groups that haven't changed since they were read.
local tabs_of, fresh, waiting, last = {}, {}, false, nil

local function report()
  waiting = false
  local answer = rex.call("session.list")
  if not answer then return end
  local groups, kept = {}, {}
  for _, session in ipairs(answer.sessions or {}) do
    local id = session.session_id
    if not fresh[id] then
      fresh[id] = true
      tabs_of[id] = read_tabs(id)
    end
    kept[id] = tabs_of[id]
    groups[#groups + 1] = { id = id, name = session.label, tabs = list(kept[id]) }
  end
  tabs_of = kept
  local text = rex.json.encode(groups)
  if text ~= last then
    last = text
    say({ layout = { groups = list(groups) } })
  end
end

-- One change often comes as several events, and a restarted server sends hundreds.
local function changed(_, event)
  if event.session_id then fresh[event.session_id] = nil end
  if not waiting then
    waiting = true
    rex.after(0.02, report)
  end
end
for _, event in ipairs({ "session_view_changed", "session_created", "session_destroyed", "session_moved" }) do
  rex.on(event, changed)
end
rex.after(0, report)

local run = {}

function run.focus(ask)
  local focused, why = rex.call("session.focus_block", { session_id = ask.group, block_id = ask.block })
  if not focused then return nil, why end
  if not ask.show then return {} end
  -- Only an app on this computer. One on another device would change a screen that nobody
  -- here is looking at. One app can hold several connections, so ask each.
  local apps, refused = rex.call("client.list", { kinds = { "app" } }), nil
  for _, app in ipairs(apps and apps.clients or {}) do
    if app.principal and app.principal.transport == "unix" and app.connection_state ~= "lost" then
      local shown, reason = rex.call("client.perform", {
        client_id = app.client_id,
        action = "session.select",
        args = { session_id = ask.group, window_id = ask.tab },
        timeout_ms = 1500,
      })
      if shown then return { shown = true } end
      refused = refused or reason
    end
  end
  return { shown = false, why = refused }
end

function run.open(ask)
  local tab = {
    window_label = ask.title,
    layout = { block = {
      flavor = "com.superlogical.terminal.shell",
      label = ask.title,
      -- An error that ends the client stays readable.
      options = { cwd = ask.folder, command = ask.command, exit = { on_completion = false } },
    } },
  }
  if ask.group then
    tab.session_id, tab.focus, tab.idempotency_key = ask.group, false, ask.key
    local made, why = rex.call("session.new_window", tab)
    return made and { group = ask.group, block = made.block_ids[1] }, why
  end
  local made, why = rex.call("session.create", {
    label = ask.name, initial_windows = { tab }, idempotency_key = ask.key,
  })
  return made and { group = made.session_id, block = made.initial_windows[1].block_ids[1] }, why
end

function run.close(ask)
  local closed, why = rex.call("block.close", { session_id = ask.group, block_id = ask.block })
  return closed and {}, why
end

local text = ""
assert(rex.exec.start({ "/bin/sh", "-c", 'cat "$1"; echo; echo bye', "sh", rex.args.pipe }, {
  stdout = function(piece)
    text = text .. piece
    while true do
      local line, rest = text:match("^([^\n]*)\n(.*)$")
      if not line then return end
      text = rest
      if line == "bye" then return rex.stop() end
      local ask = rex.json.decode(line)
      if ask then
        local done, why = run[ask.run](ask)
        say({ to = ask.id, done = done or nil, no = not done and (why or "no reason") or nil })
      end
    end
  end,
}))
