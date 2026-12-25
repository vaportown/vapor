-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: FSL-1.1-MIT

-- Run from the repository root with lua scripts/test-rex-panes.lua.
-- Exercise the script that looks at a lost session's pane with an in-memory Rex and no server.

local look = assert(loadfile("crates/vapor-providers/src/rex_recovery.lua"))

-- `answers` holds what this Rex says to each call. It has the pane `old`, unless they differ.
local function see(process, answers)
  local target = { block_id = "old", session_id = "desk", window_id = "tab" }
  local all = {
    ["server.status"] = { api_revision = 26, host_id = "local", instance_id = "one", started_at = "today" },
    ["target.resolve"] = { results = { { status = "resolved", target = target } } },
    ["session.attach"] = {},
    ["block.method"] = process,
  }
  for method, answer in pairs(answers or {}) do all[method] = answer end
  rex = { args = { block = "old" }, call = function(method) return all[method] or nil end }
  return look()
end

local view = see({ child = { name = "sh", pid = 30 }, foreground = { pid = 30 } })
assert(view.server.host_id == "local" and view.server.instance_id == "one" and view.started == "today")
assert(view.pane.session == "desk" and view.pane.window == "tab" and view.pane.foreground == 30)
assert(view.pane.idle_shell and not view.missing)
local login = { child = { name = "login", pid = 30 }, foreground = { pid = 31, argv0 = "-zsh" } }
assert(see(login).pane.idle_shell, "it doesn't know a shell under login")
assert(see({ last_exit = {} }).pane.idle_shell, "a program that ended blocks its pane")
local works = { child = { name = "sh", pid = 30 }, foreground = { pid = 40, argv0 = "vapor" } }
assert(not see(works).pane.idle_shell, "it took a program for a shell")

assert(see(login, { ["target.resolve"] = { results = { { status = "not_found" } } } }).missing)
-- Only that answer says that the pane is gone.
local other = { status = "resolved", target = { block_id = "other", session_id = "desk" } }
for _, method in ipairs({ "server.status", "target.resolve", "session.attach", "block.method" }) do
  assert(not next(see(login, { [method] = false })), "it made something of a lost answer")
end
assert(not next(see(login, { ["target.resolve"] = { results = {} } })))
assert(not next(see(login, { ["target.resolve"] = { results = { { status = "ambiguous" } } } })))
assert(not next(see(login, { ["target.resolve"] = { results = { other } } })), "it took another pane")
assert(not next(see(login, { ["server.status"] = { api_revision = 25 } })), "it trusted an old Rex")
