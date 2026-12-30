-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: MIT

-- Run from the repository root with lua scripts/test-rex-link.lua.
-- Exercise the shipped script with an in-memory Rex and no server.

-- Lua's own notation stands in for JSON.
local function encode(value)
  if type(value) ~= "table" then return ("%q"):format(value) end
  local rows = {}
  for key, inner in pairs(value) do rows[#rows + 1] = ("[%q]=%s"):format(key, encode(inner)) end
  table.sort(rows)
  return "{" .. table.concat(rows, ",") .. "}"
end
local function decode(text) return load("return " .. text)() end

-- One group with a tab for each pane. `rex` answers from this table.
local function start(panes, groups, sessions)
  local server = { panes = panes, calls = {}, said = {}, tabs = {} }
  server.sessions = sessions or { { session_id = "g", label = "Work" } }
  local timers, heard, feed = {}, {}, nil
  for block in pairs(panes) do server.tabs[block] = "tab of " .. block end
  local answer = {}
  answer["server.status"] = function()
    return { api_revision = 31, started_at = "2001-09-09T01:46:40Z" }
  end
  answer["session.list"] = function() return { sessions = decode(encode(server.sessions)) } end
  answer["session.create"] = function(p)
    local id = "made-" .. p.idempotency_key
    table.insert(server.sessions, { session_id = id, label = p.label })
    heard.session_created(nil, { session_id = id })
    return { session_id = id }
  end
  answer["session.set_label"] = function(p)
    for _, s in ipairs(server.sessions) do
      if s.session_id == p.session_id then
        s.label = p.label
        heard.session_view_changed(nil, p)
        return {}
      end
    end
    error("renamed an absent group")
  end
  answer["session.move"] = function(p)
    if server.refuses then return nil, server.refuses end
    local moved
    for i, s in ipairs(server.sessions) do
      if s.session_id == p.session_id then moved = table.remove(server.sessions, i) break end
    end
    for i, s in ipairs(server.sessions) do
      if s.session_id == p.before_session_id then
        table.insert(server.sessions, i, assert(moved))
        heard.session_moved(nil, p)
        return {}
      end
    end
    error("moved before an absent group")
  end
  answer["session.view"] = function(p)
    if server.views then return server.views[p.session_id] end
    if server.silent then return nil, "code=timeout" end
    local windows = {}
    for block in pairs(server.panes) do
      windows[#windows + 1] = {
        window_id = server.tabs[block], label = "main", layers = { { blocks = { { block_id = block, label = block } } } },
      }
    end
    return { session_id = p.session_id, windows = windows, active_window_id = server.active }
  end
  answer["session.focus_block"] = function(p)
    server.active = server.tabs[p.block_id]
    return {}
  end
  answer["client.list"] = function()
    if server.apps then return { clients = server.apps } end
    return { clients = { not server.closed and { client_id = "app", principal = { transport = "unix" } } or nil } }
  end
  answer["client.perform"] = function()
    if server.refuses then return nil, server.refuses end
    return {}
  end
  answer["block.method"] = function(p)
    local pane = server.panes[p.block_id]
    if not pane then return nil, "code=not_found" end
    if server.timeout == p.block_id then return nil, "code=timeout" end
    if p.method == "process" then return pane end
    return p.method == "format" and { content = pane.text } or {}
  end
  answer["session.new_window"] = function()
    if server.open_error then return nil, server.open_error end
    return { block_ids = { "new tab" } }
  end
  answer["session.new_split"] = function()
    if server.open_error then return nil, server.open_error end
    return { block_ids = { "in its place" } }
  end
  answer["session.disown_block"] = function()
    if server.lose_open_reply then error("connection lost after the pane opened") end
    return {}
  end
  rex = {
    args = { oldest = 26, pipe = "pipe", groups = groups or {} }, json = { encode = encode, decode = decode },
    on = function(event, run) heard[event] = run end,
    after = function(_, run) timers[#timers + 1] = run end,
    exec = { start = function(_, to)
      feed = to.stdout
      return true
    end },
    call = function(method, p)
      server.calls[#server.calls + 1] = { method = method, p = p }
      if answer[method] then return answer[method](p) end
      return {}
    end,
  }
  local write = io.write
  io.write = function(text) server.said[#server.said + 1] = decode(text) end
  assert(loadfile("crates/vapord/src/rex_link.lua"))()
  -- Runs what waits for its time.
  function server.pass()
    local due = timers
    timers = {}
    for _, run in ipairs(due) do run() end
  end
  function server.changed() heard.session_view_changed(nil, { session_id = "g" }) end
  function server.moved(id) heard.session_moved(nil, { session_id = id }) end
  function server.ask(ask)
    ask.id = 1
    server.calls = {}
    feed(encode(ask) .. "\n")
    return table.remove(server.said)
  end
  function server.did(method)
    for _, call in ipairs(server.calls) do
      if call.method == method then return call.p end
    end
  end
  function server.stop() io.write = write end
  assert(table.remove(server.said, 1).up.started == "2001-09-09T01:46:40Z")
  server.pass()
  return server
end
local function panes(said)
  local count = 0
  for _, group in ipairs(said.layout.groups or {}) do count = count + #(group.tabs or {}) end
  return count
end
local vapor = { child = { name = "vapor", pid = 5 }, foreground = { pid = 5 } }
local installed = {
  child = { name = "vapord", path = "/bin/vapord", argv0 = "/bin/vapor", invoked_path = "/bin/vapor", pid = 5 },
  foreground = { name = "vapord", pid = 5 },
}
local ended = { last_exit = { exit_code = 0 } }
local function shell(text) return { child = { name = "login", pid = 6 }, foreground = { pid = 7, argv0 = "-zsh" }, text = text } end

-- [screen.restart] Rex can report either hard link after a daemon restart.
-- Losing the screen here makes the next open create a second tab.
local reconnect = start({ screen = installed })
local function recognizes(pane)
  reconnect.panes.screen = pane
  return reconnect.ask({ run = "look", group = "g", block = "screen" }).done.vapor
end
assert(recognizes(installed), "the installed screen was mistaken for a shell")
assert(#reconnect.calls == 1, "it read the screen as a shell prompt")
assert(recognizes(vapor))
assert(recognizes({ child = { name = "vapord", argv0 = "vapor" } }))
assert(recognizes({ child = { name = "vapord", invoked_path = "/bin/vapor" } }))
assert(not recognizes({ child = { name = "vapord" } }))
assert(not recognizes({ child = { name = "vapord", argv0 = 5 } }))
assert(not recognizes({ child = { name = "vapord", argv0 = "/bin/other-vapor" } }))
assert(not recognizes({ child = { name = "vapor", argv0 = "/bin/vapord" } }))
assert(not recognizes({ child = { name = "sh", argv0 = "vapor" }, foreground = installed.child }))
reconnect.stop()

-- [screen.restart] An earlier build forgot the pane. Reuse only a foreground
-- screen connected to this daemon, even if a different tab has its name.
local previous = start({ renamed = installed, Vapor = shell("$ ") })
local function reopen(screens, recheck)
  return previous.ask({ run = "open", group = "g", kind = "Vapor", screens = screens, recheck = recheck })
end
-- The request can arrive before the old screen reconnects to the daemon.
assert(reopen({}).done.waiting[1] == 5 and not previous.did("session.new_window"))
assert(reopen({ 3 }).done.waiting[1] == 5 and not previous.did("session.new_window"))
local found = reopen({ 3, 5 }, true)
assert(found.done.group == "g" and found.done.block == "renamed", "it opened a second screen")
assert(not previous.did("session.new_window") and not previous.did("session.disown_block"))
assert(not previous.did("block.close"))
assert(reopen({ 9 }, true).done.block == "new tab", "another Vapor command took the screen")
previous.panes.renamed = { child = installed.child, foreground = { pid = 6 } }
assert(reopen({ 5 }).done.block == "new tab", "it took a pane with another program in front")
previous.panes.renamed = installed
previous.timeout = "renamed"
assert(reopen({ 5 }).no and not previous.did("session.new_window"), "it guessed the screen had closed")
previous.timeout = nil
previous.silent = true
assert(reopen({ 5 }).no and not previous.did("session.new_window"), "it guessed the group was empty")
previous.stop()

-- A group that Rex can't tell about isn't empty.
local rex_1 = start({ one = vapor, two = vapor })
assert(panes(table.remove(rex_1.said)) == 2)
rex_1.silent, rex_1.panes.three, rex_1.tabs.three = true, vapor, "tab of three"
rex_1.changed()
for _ = 1, 3 do rex_1.pass() end
assert(#rex_1.said == 0, "it reported a layout without its panes")
rex_1.silent = false
rex_1.pass()
assert(panes(table.remove(rex_1.said)) == 3, "it never asked again")

-- The app goes to the tab that has the pane at that moment.
rex_1.tabs.two = "another tab"
assert(rex_1.ask({ run = "focus", group = "g", block = "two", show = true }).done.shown)
assert(rex_1.did("client.perform").args.window_id == "another tab")

-- What somebody types in another terminal waits for Rex's app, when that is closed.
local function type_in(block, from)
  return rex_1.ask({ run = "focus", group = "g", block = block, show = true, from = from }).done
end
local function goes()
  rex_1.calls = {}
  rex_1.pass()
  local went = rex_1.did("client.perform")
  return went and went.args.window_id
end
rex_1.closed = true
assert(not type_in("one").shown and not type_in("three").shown and not goes())
rex_1.closed, rex_1.refuses = false, "code=client_unavailable"
assert(goes() == "tab of three", "it didn't ask the app that opened")
rex_1.refuses = nil
assert(goes() == "tab of three", "it didn't ask again while the app starts")
assert(not goes(), "it goes there again and again")
-- The app is open by the time of the second command.
rex_1.closed = true
type_in("one")
rex_1.closed = false
assert(type_in("three").shown and not goes(), "it left the last tab")
-- Nobody opens the app.
rex_1.closed = true
type_in("one")
for _ = 1, 40 do rex_1.pass() end
rex_1.closed = false
assert(not goes(), "it waits for ever")
-- The app refuses, or may still go there.
for _, why in ipairs({ "code=refused", "code=timeout" }) do
  rex_1.refuses = why
  assert(type_in("one").why == why and not goes(), "it asks an app again that said " .. why)
end
-- Somebody clicks in Vapor's screen, and Rex doesn't know the app.
rex_1.closed, rex_1.refuses = true, nil
type_in("one", "two")
rex_1.closed = false
assert(not goes(), "a click moves an app that opens later")
rex_1.stop()

-- Vapor presses Control+D in a shell that shows the same, and closes no shell itself.
local rex_2 = start({ used = shell("$ git commit "), over = ended, runs = vapor, packaged = installed,
                      daemon = { child = { name = "vapor", argv0 = "/bin/vapord" } } })
local function typed(pid, text)
  rex_2.ask({ run = "leave", group = "g", block = "used", shell = pid, text = text })
  local last = rex_2.calls[#rex_2.calls].p
  return last.method == "write" and last.args.data
end
assert(typed(7, "$ git commit ") == "\4")
assert(not typed(7, "$ ") and not typed(8, "$ git commit "), "somebody is typing there")
local function open(old)
  return rex_2.ask({ run = "open", group = "g", instead = { group = "g", block = old } }).done.block
end
assert(open("used") == "new tab" and not rex_2.did("block.close"), "it closed a shell")
assert(open("gone") == "new tab" and not rex_2.did("block.close"))
assert(open("over") == "in its place" and rex_2.did("block.close").block_id == "over")
local function close(block) return rex_2.ask({ run = "close", group = "g", block = block }) end
assert(close("used").done.stays and not rex_2.did("block.close"), "it closed a shell")
assert(close("gone").no and not rex_2.did("block.close"), "it closed a pane that it can't see into")
assert(not close("runs").done.stays and rex_2.did("block.close").block_id == "runs")
assert(not close("packaged").done.stays and rex_2.did("block.close").block_id == "packaged")
assert(close("daemon").done.stays and not rex_2.did("block.close"))
assert(not close("over").done.stays and rex_2.did("block.close").block_id == "over")
-- [sessions.rex-untouched] A sweep can race a restart, including in a pane
-- whose previous program left an exit code. Never send the new program input.
local function collect(info)
  rex_2.panes.old = info
  local reply = rex_2.ask({ run = "close", group = "g", block = "old", ended_only = true })
  assert(not rex_2.did("session.destroy"))
  for _, call in ipairs(rex_2.calls) do
    assert(call.method ~= "block.method" or call.p.method == "process")
  end
  return rex_2.did("block.close"), reply
end
for _, info in ipairs({
  vapor, installed, shell("$ "), { child = { name = "env" } }, {}, { last_exit = {} },
  { last_exit = "unknown" }, { last_exit = { exit_code = "0" } },
  { last_exit = { exit_code = 0.5 } }, { last_exit = ended.last_exit, child = false },
  { last_exit = ended.last_exit, child = vapor.child },
  { last_exit = ended.last_exit, foreground = vapor.foreground },
}) do
  assert(not collect(info), "collected a live or unconfirmed pane")
end
rex_2.timeout = "old"
assert(not collect(ended))
rex_2.timeout = nil
assert(collect(ended).block_id == "old")
assert(collect({ last_exit = { exit_code = -1 } }).block_id == "old")
rex_2.stop()

local rex_3 = start({})
-- Rex closes a pane whose program has ended, unless the program failed quickly.
local function stays(closes, code)
  rex_3.ask({ run = "open", group = "g", closes = closes })
  local exit = rex_3.did("session.new_window").layout.block.options.exit
  local ran = 600000
  return not exit.on_completion or code ~= 0 and ran <= (exit.quick_exit_threshold_ms or 250)
end
assert(not stays("after_success", 0), "nobody needs the tab of a finished sign-in")
assert(stays("after_success", 1), "nobody can read why the sign-in failed")
assert(stays("never", 0) and stays("never", 1) and not stays("always", 1))
-- A lost open reply must not make us forget a session pane. Screens and
-- sign-ins have their own lifetime and never enter this list.
local recorded = {}
for _, message in ipairs(rex_3.said) do
  if message.session_pane then recorded[#recorded + 1] = message.session_pane end
end
assert(#recorded == 2 and recorded[1].group == "g" and recorded[1].block == "new tab")
-- [missions.recover] Both a fresh window and a follow-up split can appear
-- before the reply is lost. A failed retry carries its own key.
rex_3.panes["old"] = ended
for _, follow_up in ipairs({ false, true }) do
  local prefix = follow_up and "follow-up" or "fresh"
  local first, retry = prefix .. "-first", prefix .. "-retry"
  local method = follow_up and "session.new_split" or "session.new_window"
  local block = follow_up and "in its place" or "new tab"
  local function ask(key)
    return {
      run = "open", group = "g", kind = "Missions", closes = "never", key = key,
      instead = follow_up and { group = "g", block = "old" } or nil,
    }
  end
  rex_3.lose_open_reply = true
  assert(not pcall(rex_3.ask, ask(first)), prefix)
  local notice = table.remove(rex_3.said)
  assert(not notice.to and notice.session_pane.block == block and notice.opening_key == first, prefix)
  assert(rex_3.did(method).idempotency_key == first, prefix)

  rex_3.lose_open_reply = false
  rex_3.open_error = "request timed out"
  local before = #rex_3.said
  local missed = rex_3.ask(ask(retry))
  assert(missed.no and not missed.done and #rex_3.said == before, prefix)
  assert(rex_3.did(method).idempotency_key == retry, prefix)
  assert(rex_3.did("session.new_window").idempotency_key == retry, prefix)
  assert(not rex_3.did("block.close"), prefix)
  rex_3.open_error = nil
end
-- A label from Vapor would count as the person's own, so a tab without a title gets none.
for title, label in pairs({ ["Fix it"] = "Fix it", [""] = false }) do
  rex_3.ask({ run = "open", group = "g", closes = "never", title = title })
  local made = rex_3.did("session.new_window")
  assert((made.window_label or false) == label and (made.layout.block.label or false) == label)
end
-- After a restart, Rex has a shell in that tab.
rex_3.panes["new tab"] = shell("$ git commit ")
local left = rex_3.ask({ run = "close", group = "g", block = "new tab" })
assert(left.done.stays and not rex_3.did("block.close"), "somebody is typing in the tab of the sign-in")
rex_3.stop()

-- [sessions.rex-untouched] Older groups, a lookalike, and a name the person chose.
local function ours()
  return {
    { name = "Vapor", label = "♨︎ Vapor", id = "v", previous = "Vapor" },
    { name = "Sessions", label = "◎ Sessions", id = "s", previous = "Sessions" },
    { name = "Missions", label = "❖ Missions", id = "m", previous = "Missions" },
  }
end
local function group(id, name) return { session_id = id, label = name } end
local function titles(server)
  local rows = {}
  for _, s in ipairs(server.sessions) do rows[#rows + 1] = s.session_id .. ":" .. s.label end
  return table.concat(rows, ", ")
end
-- [sessions.rex-untouched] A late request to sort the tabs leaves them in place.
do
  local name = "◎ Sessions"
  local server = start({}, ours(), { group("s", name) })
  local function window(tab, ...)
    local blocks = {}
    for _, block in ipairs({...}) do blocks[#blocks + 1] = { block_id = block } end
    return { window_id = tab, layers = { { blocks = blocks } } }
  end
  local view = { session_id = "s", label = name, active_window_id = "b", windows = {
    window("a", "one"), window("x", "user"), window("b", "two"),
    window("y", "three", "four"), window("c", "five"),
  } }
  server.views = { s = view }
  server.moved("s")
  server.pass()
  local snapshot = server.said[#server.said].layout
  local before = encode(view)
  local answer = server.ask({run = "tabs", group = "s", slots = {5, 0, 2}, report = snapshot.report})
  assert(not server.did("session.move_window"), "a request in one session displaced the active tab")
  assert(answer.no and encode(view) == before and not server.did("session.focus_block"))
  assert(server.ask({ run = "focus", group = "s", block = "two" }).done)
  assert(server.did("session.focus_block") and not server.did("session.move_window"))
  server.stop()
end

local old = start({}, ours(), {
  group("a", "vapor"), group("v", "Vapor"), group("m", "Missions"), group("b", "Sessions"), group("s", "Sessions"),
})
local wanted = "v:♨︎ Vapor, s:◎ Sessions, m:❖ Missions, a:vapor, b:Sessions"
assert(titles(old) == wanted, titles(old))
assert(old.said[1].labeled == "v" and old.said[2].labeled == "s" and old.said[3].labeled == "m")
old.calls = {}
old.pass()
assert(not old.did("session.set_label") and not old.did("session.move"), "a change made itself again")
table.insert(old.sessions, 1, table.remove(old.sessions, 5))
old.moved("b")
old.pass()
assert(titles(old) == "v:♨︎ Vapor, s:◎ Sessions, m:❖ Missions, b:Sessions, a:vapor", titles(old))
-- Removing only the icon counts as a rename, even on a group that once needed it.
local renamed = table.remove(old.sessions, 2)
renamed.label = "Sessions"
table.insert(old.sessions, renamed)
old.moved("s")
old.pass()
assert(titles(old) == "v:♨︎ Vapor, m:❖ Missions, b:Sessions, a:vapor, s:Sessions", titles(old))
old.stop()

-- A previous build had icons of its own. Only its defaults get the new ones.
local prior = ours()
prior[1].previous, prior[2].previous, prior[3].previous = "≋ Vapor", "◎ Sessions", "△ Missions"
local upgrade = start({}, prior, {
  group("a", "≋ Vapor"), group("m", "△ Missions"), group("s", "Sessions"), group("v", "≋ Vapor"),
})
assert(titles(upgrade) == "v:♨︎ Vapor, m:❖ Missions, a:≋ Vapor, s:Sessions", titles(upgrade))
upgrade.calls = {}
upgrade.sessions[2].label = "△ Missions"
upgrade.changed()
upgrade.pass()
assert(not upgrade.did("session.set_label"), "a rename back to a previous icon was undone")
upgrade.stop()

local mine = start({}, ours(), { group("a", "Vapor"), group("s", "Agent work"), group("b", "❖ Missions") })
assert(not mine.did("session.set_label") and not mine.did("session.move"), titles(mine))
assert(mine.ask({ run = "group", name = "Work" }).no and not mine.did("session.create"))
mine.stop()

-- The connection ended after Rex made the group. Only the daemon has recovered its ID.
local recovered = start({}, ours(), { group("a", "Sessions"), group("late", "Sessions") })
recovered.ask({ run = "open", kind = "Sessions", group = "late", title = "", closes = "never" })
recovered.pass()
assert(titles(recovered) == "late:◎ Sessions, a:Sessions", titles(recovered))
recovered.stop()

-- A mission can arrive first. A refused move must leave the group usable.
local new = start({}, ours(), { group("a", "Work") })
new.refuses = "code=conflict"
local function make(name, label)
  local done = new.ask({ run = "group", name = name, key = name, label = label }).done
  assert(done.group == "made-" .. name)
  new.pass()
end
make("Missions", "❖ Missions")
assert(titles(new) == "a:Work, made-Missions:❖ Missions", titles(new))
assert(new.said[#new.said].layout.groups[1].id == "a", "it reported a move that Rex refused")
new.refuses = nil
make("Vapor", "♨︎ Vapor")
make("Sessions", "◎ Sessions")
assert(titles(new) == "made-Vapor:♨︎ Vapor, made-Sessions:◎ Sessions, made-Missions:❖ Missions, a:Work", titles(new))
new.sessions[2].label = "Sessions"
new.changed()
new.pass()
assert(titles(new) == "made-Vapor:♨︎ Vapor, made-Missions:❖ Missions, made-Sessions:Sessions, a:Work", titles(new))
new.stop()
-- [queue.first] A switch is confined to the foreground client's active pane.
local idle = start({screen=vapor})
local function group(block, owner)
  local pane = { block_id = block, owner = owner }
  local win = { window_id = "tab", focused_block_id = block, layers = { { blocks = { pane } } } }
  return { active_window_id = "tab", windows = { win } }
end
idle.views = { work = group("chat", "local"), home = group("screen", "local") }
local app = { client_id = "local", connection_state = "connected", principal = { transport = "unix", pid = 42 } }
idle.apps = { app }
local clock = os.clock
local elapsed = 10
os.clock = function() return elapsed end
local tick = idle.ask({run="review",clock=true})
assert(tick.done.at == 10)
local review = { run = "review", from = "chat", group = "work", block = "screen", screen = "home",
                 pid = 42, screen_pid = 5, at = tick.done.at }
local function check(expected)
  idle.ask(review)
  assert(not idle.did("session.focus_block"))
  local jump = idle.did("client.perform")
  assert((jump ~= nil) == expected)
  if jump then assert(jump.client_id == "local" and jump.args.session_id == "home") end
end
check(true)
idle.panes.screen = installed
check(true)
review.screen_pid = 9
check(false)
review.screen_pid = 5
idle.panes.screen = { child = vapor.child, foreground = { pid = 6 } }
check(false)
idle.panes.screen = nil
check(false)
idle.panes.screen = vapor
app.connection_state = "lost"
check(false)
app.connection_state = "connected"
app.principal.transport = "paired_device"
check(false)
app.principal.transport = "unix"
idle.apps[2] = app
check(false)
idle.apps[2] = nil
idle.views.work = group("chat", "another")
check(false)
idle.views.work = group("other", "local")
check(false)
idle.views.work = group("chat", "local")
review.pid = 43
check(false)
review.pid = 42
elapsed = 10.251
check(false)
elapsed = 9
check(false)
os.clock = clock
idle.stop()

-- [sessions.open] Only an idle wrapper in another tab may go. A shell,
-- an uncertain view, or somebody else in front leaves everything in place.
local done = start({ work = installed, here = shell("$ ") })
done.active = done.tabs.here
local call, effect = rex.call, "close"
rex.call = function(method, p)
  local answer, why = call(method, p)
  if effect == "changed" and method == "session.view" then done.changed() end
  if effect == "wrong group" and method == "session.view" and done.did("block.close") then
    return { session_id = "other", active_window_id = "other-tab", windows = { { window_id = "other-tab" } } }
  end
  if method == "block.close" then
    assert(p.session_id == "g" and p.block_id == "work" and not p.force)
    if effect == "timeout" then return nil, "code=timeout" end
    if effect == "close" then done.panes.work = nil end
  end
  return answer, why
end
elapsed = 10
os.clock = function() return elapsed end
local stamp = done.ask({ run = "finish", clock = true }).done
assert(stamp.at == elapsed and not done.did("block.close"))
local finish = { run = "finish", group = "g", tab = done.tabs.work, block = "work", pid = 5, at = stamp.at }
local function completes(expected, attempted)
  local response = done.ask(finish)
  assert((response.done and response.done.closed == true or false) == expected)
  assert((done.did("block.close") ~= nil) == (attempted or expected))
  for _, request in ipairs(done.calls) do
    assert(request.method == "session.view" or request.method == "block.close" or
           (request.method == "block.method" and request.p.method == "process"))
  end
end
for _, pane in ipairs({
  shell("$ "), ended, {}, { child = { name = "env", pid = 5 }, foreground = vapor.foreground },
  { child = vapor.child }, { child = vapor.child, foreground = { pid = 7 } },
  { child = { name = "vapord", argv0 = "/bin/vapord", pid = 5 }, foreground = vapor.foreground },
}) do
  done.panes.work = pane
  completes(false)
end
done.panes.work = installed
finish.pid = 6
completes(false)
finish.pid = 5
done.timeout = "work"
completes(false)
done.timeout = nil
done.silent = true
completes(false)
done.silent = nil
for _, active_tab in ipairs({ done.tabs.work, "missing", "" }) do
  done.active = active_tab
  completes(false)
end
done.active = nil
completes(false)
done.active = done.tabs.here
done.tabs.work = "moved"
completes(false)
done.tabs.work = finish.tab
local view = call("session.view", { session_id = "g" })
done.views = { g = view }
view.session_id = "other"
completes(false)
view.session_id = "g"
table.insert(view.windows, view.windows[1])
completes(false)
done.views = nil
elapsed = 10.251
completes(false)
elapsed = 9
completes(false)
elapsed = 10
done.changed()
completes(false)
done.pass()
-- The layout can change while Rex reads the active tab.
effect = "changed"
completes(false)
assert(done.did("session.view"))
effect = "timeout"
done.pass()
completes(false, true)
effect = "kept"
completes(false, true)
effect = "wrong group"
completes(false, true)
effect = "close"
completes(true)
completes(false)
os.clock = clock
done.stop()
