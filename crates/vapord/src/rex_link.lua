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
say({ up = { socket = socket, started = server.started_at } })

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

-- The app in which the person last used a pane owns it.
local owner_of = {}

-- Nothing when Rex doesn't answer.
local function read_tabs(group)
  local view, why = rex.call("session.view", { session_id = group })
  if not view then return nil, why end
  local tabs = {}
  for _, window in ipairs(view.windows or {}) do
    local panes = {}
    for depth, layer in ipairs(window.layers or {}) do
      local at = {}
      corners(layer.layout, at)
      for _, block in ipairs(layer.blocks or {}) do
        owner_of[block.block_id] = block.owner
        local corner = at[block.block_id] or { 0, 0 }
        panes[#panes + 1] = {
          block = block.block_id, label = block.label, layer = depth, x = corner[1], y = corner[2],
        }
      end
    end
    tabs[#tabs + 1] = { id = window.window_id, name = window.label, panes = list(panes) }
  end
  return tabs, nil, view.session_id == group and view.label
end

-- `fresh` marks the groups that haven't changed since they were read.
local tabs_of, fresh, placed, waiting, last = {}, {}, {}, false, nil

-- Only the IDs that Vapor saved or created here count. A person can have another
-- group with the same name, or give one of ours a name of their own.
local managed = rex.args.groups
local function default_label(group, session)
  if group.previous ~= group.label then
    if session.label == group.previous then
      if not rex.call("session.set_label", { session_id = group.id, label = group.label }) then
        return false
      end
      session.label = group.label
    end
    -- Removing the icon counts as a rename too.
    group.previous = group.label
    say({ labeled = group.id })
  end
  return session.label == group.label
end

local function place_groups(sessions)
  local next_slot = 1
  for _, group in ipairs(managed) do
    for i, session in ipairs(sessions) do
      if session.session_id == group.id and default_label(group, session) then
        -- Use the order after each successful move as the starting point for the next one.
        if i > next_slot and rex.call("session.move", {
          session_id = group.id, before_session_id = sessions[next_slot].session_id,
        }) then
          table.insert(sessions, next_slot, table.remove(sessions, i))
        end
        next_slot = next_slot + 1
        break
      end
    end
  end
end

-- The whole layout, or nothing.
local function read()
  local answer = rex.call("session.list")
  if not answer then return end
  local sessions = answer.sessions or {}
  place_groups(sessions)
  local groups, kept, now = {}, {}, {}
  for _, session in ipairs(sessions) do
    local id = session.session_id
    if not fresh[id] then
      -- A change in the meantime clears this again.
      fresh[id] = true
      local tabs = read_tabs(id)
      if not tabs then
        fresh[id] = nil
        return
      end
      tabs_of[id] = tabs
    end
    kept[id] = tabs_of[id]
    for _, tab in ipairs(kept[id]) do
      for _, pane in ipairs(tab.panes or {}) do now[pane.block] = true end
    end
    groups[#groups + 1] = { id = id, name = session.label, tabs = list(kept[id]) }
  end
  tabs_of = kept
  return groups, now
end

local reports, reported, stamp = 0, {}, nil
local function report()
  waiting = false
  local groups, now = read()
  -- A pane that moved to another group isn't closed, but the group it left may say so first.
  for block in pairs(groups and placed or {}) do
    if not now[block] then
      fresh = {}
      groups, now = read()
      break
    end
  end
  if not groups then
    -- Vapor would call the sessions of a group closed that Rex didn't tell about.
    waiting = true
    rex.after(0.2, report)
    return
  end
  placed = now
  for block in pairs(owner_of) do
    if not now[block] then owner_of[block] = nil end
  end
  local text = rex.json.encode(groups)
  if text ~= last then
    last = text
    reports, reported = reports + 1, groups
    stamp = (rex.args.link or "") .. "/" .. reports
    say({ layout = { groups = list(groups), report = stamp } })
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

-- The app in which the person uses Vapor's screen. Without one, each app on this computer: one
-- on another device would change a screen that nobody here is looking at.
local function apps(from)
  local listed, here = rex.call("client.list", { kinds = { "app" } }), {}
  for _, app in ipairs(listed and listed.clients or {}) do
    if app.client_id == owner_of[from] then return { app.client_id } end
    if app.principal and app.principal.transport == "unix" and app.connection_state ~= "lost" then
      here[#here + 1] = app.client_id
    end
  end
  return here
end

-- Shows a tab in one of these apps, or tells why the first one didn't.
local function show(tab, here, timeout)
  local why
  for _, app in ipairs(here) do
    local shown, refused = rex.call("client.perform", {
      client_id = app, action = "session.select", args = tab, timeout_ms = timeout or 1500,
    })
    if shown then return { shown = true } end
    why = why or refused
  end
  return { shown = false, why = why }
end

-- What somebody types in another terminal may open Rex's app only now. So the last tab waits ten
-- seconds for an app that goes there. One that refuses would do so again, and one that took too
-- long may still go.
local last_tab
local function show_soon(tab, tries)
  last_tab = tab
  local done = show(tab, apps())
  local why = done.why or ""
  if done.shown or why:find("code=refused", 1, true) or why:find("code=timeout", 1, true) then return done end
  if tries > 0 then
    rex.after(0.25, function()
      if last_tab == tab then show_soon(tab, tries - 1) end
    end)
  end
  return { shown = false }
end

-- [queue.first] Check the active pane again when the command reaches Rex.
-- Never fall back to another app or change which pane is active in a group.
local function active(group, block)
  local view = rex.call("session.view", { session_id = group })
  for _, window in ipairs(view and view.windows or {}) do
    if window.window_id == view.active_window_id and window.focused_block_id == block then
      for _, layer in ipairs(window.layers or {}) do
        for _, pane in ipairs(layer.blocks or {}) do
          if pane.block_id == block then return window.window_id, pane.owner end
        end
      end
    end
  end
end

local function process(group, block)
  return rex.call("block.method", { session_id = group, block_id = block, method = "process" })
end

-- [screen.restart] The release installs vapor and vapord as hard links. On macOS
-- Rex can report either name. The shared executable chooses its role from argv0.
local function is_vapor(child)
  if child.name ~= "vapor" and child.name ~= "vapord" then return false end
  local invoked = child.argv0 or child.invoked_path or child.name
  return type(invoked) == "string" and invoked:match("[^/]+$") == "vapor"
end

local function foreground_vapor(pane)
  if pane and pane.child and pane.foreground and is_vapor(pane.child) and
     pane.child.pid == pane.foreground.pid then return pane.child.pid end
end

function run.review(ask)
  -- Rex's clock counts elapsed seconds including time spent waiting for a call.
  -- An optional jump has a short lifetime, including time queued in the pipe.
  if ask.clock then return { at = os.clock() } end
  local listed = rex.call("client.list", { kinds = { "app" } })
  local clients = listed and listed.clients or {}
  local client = clients[1]
  if #clients ~= 1 or client.connection_state ~= "connected" or not client.principal or
     client.principal.transport ~= "unix" or client.principal.pid ~= ask.pid then return {} end
  -- The screen that made the request must itself be in front in its pane.
  local pane = process(ask.screen, ask.block)
  if not ask.screen_pid or foreground_vapor(pane) ~= ask.screen_pid then return {} end
  local tab, owner = active(ask.screen, ask.block)
  local source, here = active(ask.group, ask.from)
  local elapsed = os.clock() - ask.at
  if not tab or not source or owner ~= client.client_id or here ~= client.client_id or
     elapsed < 0 or elapsed > 0.25 then return {} end
  return show({ session_id = ask.screen, window_id = tab }, { client.client_id }, 250)
end

function run.focus(ask)
  local focused, why = rex.call("session.focus_block", { session_id = ask.group, block_id = ask.block })
  if not focused then return nil, why end
  if not ask.show then return {} end
  -- The pane may have moved to another tab a moment ago. The focus made its tab the active one.
  local view = rex.call("session.view", { session_id = ask.group })
  local tab = { session_id = ask.group, window_id = view and view.active_window_id }
  if ask.from then return show(tab, apps(ask.from)) end
  return show_soon(tab, 40)
end

-- The text that a pane shows.
local function shown(group, block)
  local text = rex.call("block.method", {
    session_id = group, block_id = block, method = "format", args = { max_bytes = 4096 },
  })
  return text and not text.id and text.content or nil
end

-- What runs in a pane that Vapor opened: Vapor, the shell that Rex put there after a restart, or
-- another program.
function run.look(ask)
  local was, why = process(ask.group, ask.block)
  if not was then return nil, why end
  local child, front = was.child or {}, was.foreground or {}
  if is_vapor(child) then return { vapor = true } end
  if was.last_exit and not was.child then return { ended = true } end
  -- A Mac runs the shell of a new pane under `login`, and its name begins with a dash.
  if front.pid ~= child.pid and (front.argv0 or ""):sub(1, 1) ~= "-" then
    return { program = front.pid }
  end
  -- Most shells read each key themselves while they wait at their prompt.
  local keys = rex.call("block.method", { session_id = ask.group, block_id = ask.block, method = "input_mode" })
  return {
    shell = front.pid, folder = front.cwd, text = shown(ask.group, ask.block),
    ready = keys and keys.canonical == false or false,
  }
end

-- Presses Control+D in a shell, if it still shows the same. A shell ends then only while nothing
-- stands at its prompt.
function run.leave(ask)
  local front = (process(ask.group, ask.block) or {}).foreground
  if front and front.pid == ask.shell and shown(ask.group, ask.block) == ask.text then
    rex.call("block.method", {
      session_id = ask.group, block_id = ask.block, method = "write", args = { data = "\4" },
    })
  end
  return {}
end

-- The name in a daemon request identifies a role, never a label read from Rex.
local function by_name(name)
  for _, group in ipairs(managed) do
    if group.name == name then return group end
  end
end

-- [sessions.rex-untouched] Keep the longest run already in relative order
-- between each pair of fixed tabs. A single status change needs one move.
local function keep_tabs(want)
  local keep, start = {}, 1
  while start <= #want do
    local stop = start
    while want[stop] and want[stop] ~= stop do stop = stop + 1 end
    local ends, previous = {}, {}
    for i = start, stop - 1 do
      local old = want[i]
      if old >= start and old < stop then
        local n = 1
        while ends[n] and want[ends[n]] < old do n = n + 1 end
        previous[i], ends[n] = ends[n - 1], i
      end
    end
    local at = ends[#ends]
    while at do keep[at], at = true, previous[at] end
    keep[stop], start = true, stop + 1
  end
  return keep
end

-- A slot counts panes, including every pane in a split. Only a tab
-- with one pane can take another tab's slot. Others keep their places.
local function tab_order(tabs, slots)
  local at, want, n = {}, {}, 0
  for i, tab in ipairs(tabs) do
    local count = #(tab.panes or {})
    if count == 1 then at[n] = i end
    n = n + count
    want[i] = i
  end
  local eligible = {}
  for _, slot in ipairs(slots) do
    local i = at[slot]
    if not i or eligible[i] then return end
    eligible[i] = true
  end
  local next_slot = 1
  for i = 1, #tabs do
    if eligible[i] then
      want[i] = at[slots[next_slot]]
      next_slot = next_slot + 1
    end
  end
  return want
end

-- Check the layout before each move, including its inverse. Use tab IDs
-- for anchors so only the single-pane tabs in the request ever move.
local function move_tab(group, current, tab, before)
  local live, _, name = read_tabs(group.id)
  if name ~= group.label or not live or #live ~= #current then return end
  local from
  for j, old in ipairs(current) do
    local panes, seen = old.panes or {}, live[j].panes or {}
    if old.id ~= live[j].id or #panes ~= #seen then return end
    for k, pane in ipairs(panes) do
      if pane.block ~= seen[k].block then return end
    end
    if old == tab then from = j end
  end
  local ok, why = rex.call("session.move_window", {
    session_id = group.id, window_id = tab.id, before_window_id = before,
  })
  if not ok then return nil, why end
  local following = current[from + 1]
  table.remove(current, from)
  local pos = #current + 1
  for j, other in ipairs(current) do if other.id == before then pos = j break end end
  table.insert(current, pos, tab)
  return {tab = tab, before = following and following.id}
end

function run.tabs(ask)
  local group = by_name("Sessions")
  if not group or not group.id or ask.group ~= group.id or ask.report ~= stamp then return {} end
  local tabs
  for _, known in ipairs(reported) do
    if known.id == group.id and known.name == group.label then tabs = known.tabs end
  end
  if not tabs or type(ask.slots) ~= "table" then return {} end
  local want = tab_order(tabs, ask.slots)
  if not want then return {} end
  local keep = keep_tabs(want)
  local current, undo = {}, {}
  for i, tab in ipairs(tabs) do current[i] = tab end
  local before
  for i = #tabs, 1, -1 do
    local tab = tabs[want[i]]
    if not keep[i] then
      local reverse, why = move_tab(group, current, tab, before)
      if not reverse then
        -- A partial move can put our tabs in order while shifting a personal
        -- tab or a split. Undo our moves only while Rex confirms each step.
        for j = #undo, 1, -1 do
          local move = undo[j]
          if not move_tab(group, current, move.tab, move.before) then break end
        end
        if (why or ""):find("code=method_not_found", 1, true) then
          -- Older servers can answer every other command.
          run.tabs = function() return {} end
          return {}
        end
        return { again = true }
      end
      if #ask.slots < #tabs then undo[#undo + 1] = reverse end
    end
    before = tab.id
  end
  return {}
end

-- An empty group. Its tabs come one by one, so that a repeated key can't bring back a tab that
-- belongs to another session.
function run.group(ask)
  local group = by_name(ask.name)
  if not group then return nil, "unknown group" end
  local made, why = rex.call("session.create", { label = ask.label, idempotency_key = ask.key })
  if made then
    group.id = made.session_id
    group.previous = ask.label
  end
  return made and { group = made.session_id }, why
end

-- This connection owns each pane that it makes. The app sets the size of a pane only when it
-- owns it, or when nobody does.
local function opened(group, made, ask)
  local pane = { group = group, block = made.block_ids[1] }
  -- Remember the block even if disowning it or returning the reply fails.
  if ask.closes == "never" then say({ session_pane = pane }) end
  rex.call("session.disown_block", { session_id = group, block_ids = made.block_ids })
  return pane
end

-- An exit belongs to the last program. If Rex has started another one, or
-- cannot say what happened, the pane stays.
local function ended(was)
  if type(was) ~= "table" or was.child ~= nil or was.foreground ~= nil then return false end
  local code = type(was.last_exit) == "table" and was.last_exit.exit_code
  return type(code) == "number" and code % 1 == 0
end

-- Rex keeps a pane whose program failed quickly. With the longest time that Rex takes, 49 days,
-- every failure of a sign-in is a quick one.
local exits = {
  never = { on_completion = false },
  after_success = { on_completion = true, quick_exit_threshold_ms = 4294967295 },
  always = { on_completion = true },
}

function run.open(ask)
  -- The daemon can recover the ID after a lost reply to session.create.
  local group = by_name(ask.kind)
  if group and group.id ~= ask.group then
    group.id = ask.group
    changed(nil, { session_id = ask.group })
  end
  -- An older daemon could forget a running screen. Check Vapor's group again
  -- before creating a tab. A title alone could belong to somebody's shell.
  if ask.screens then
    local tabs, why = read_tabs(ask.group)
    if not tabs then return nil, why end
    local connected, candidates, timeout = {}, {}, nil
    for _, pid in ipairs(ask.screens) do connected[pid] = true end
    for _, tab in ipairs(tabs) do
      for _, pane in ipairs(tab.panes or {}) do
        local info, err = process(ask.group, pane.block)
        if err and err:find("code=timeout", 1, true) then timeout = err end
        local pid = foreground_vapor(info)
        if connected[pid] then return { group = ask.group, block = pane.block } end
        if pid then candidates[#candidates + 1] = pid end
      end
    end
    if timeout then return nil, timeout end
    if #candidates > 0 and not ask.recheck then return { waiting = candidates } end
  end
  -- What the person typed gets its title later, from Vapor. Until then Rex names the tab.
  local title = ask.title ~= "" and ask.title or nil
  local layout = { block = {
    flavor = "com.superlogical.terminal.shell",
    label = title,
    options = { cwd = ask.folder, command = ask.command, exit = exits[ask.closes] },
  } }
  local old = ask.instead
  if old then
    -- A pane makes room when its program has ended.
    local was = process(old.group, old.block)
    local made = ended(was) and rex.call("session.new_split", {
      session_id = old.group, anchor_id = old.block, direction = "horizontal", side = "after",
      layout = layout, focus = false, idempotency_key = ask.key,
    })
    if made then
      local pane = opened(old.group, made, ask)
      if ended(process(old.group, old.block)) then
        rex.call("block.close", { session_id = old.group, block_id = old.block })
      end
      return pane
    end
  end
  local made, why = rex.call("session.new_window", {
    session_id = ask.group, window_label = title, layout = layout, focus = false,
    idempotency_key = ask.key,
  })
  if not made then return nil, why end
  return opened(ask.group, made, ask)
end

function run.close(ask)
  local was, unknown = process(ask.group, ask.block)
  if not was then return nil, unknown end
  if ask.ended_only and not ended(was) then return { stays = true } end
  -- After a restart, Rex has a shell in the pane, and the person may use it.
  if was.child and was.child.name ~= "env" and not is_vapor(was.child) then return { stays = true } end
  local closed, why = rex.call("block.close", { session_id = ask.group, block_id = ask.block })
  if closed and ask.tidy and not ask.ended_only then
    local view = rex.call("session.view", { session_id = ask.group })
    if view and #(view.windows or {}) == 0 then
      rex.call("session.destroy", { session_id = ask.group })
    end
  end
  return closed and {}, why
end

-- A program that was started in a pane can register from somewhere else, such as tmux. So the
-- pane gets the title only while the session's own process is in front.
function run.label(ask)
  local front = (process(ask.group, ask.block) or {}).foreground
  if not front or front.pid ~= ask.pid then return {} end
  local written, why = rex.call("session.set_block_label", {
    session_id = ask.group, block_id = ask.block, label = ask.label,
  })
  if written and ask.tab then
    rex.call("session.set_window_label", { session_id = ask.group, window_id = ask.tab, label = ask.label })
  end
  return written and { written = true }, why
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
