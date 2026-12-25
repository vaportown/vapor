-- Inspect one exact pane on one server connection. Never focus it or send input.
local block = rex.args.block
local status = rex.call("server.status")
if not status or (status.api_revision or 0) < 26 then return {} end
local view = {
  server = { host_id = status.host_id, instance_id = status.instance_id },
  started = status.started_at, missing = false,
}

local results = rex.call("target.resolve", { kinds = { "block" }, queries = { block } })
local found = results and results.results and results.results[1] or {}
if found.status == "not_found" then
  view.missing = true
  return view
end
local target = found.status == "resolved" and found.target or {}
if target.block_id ~= block or not target.session_id then return {} end
local session = target.session_id
if not rex.call("session.attach", { session_id = session }) then return {} end
local p = rex.call("block.method", { session_id = session, block_id = block, method = "process" })
if not p then return {} end

local shells = { sh = true, bash = true, zsh = true, fish = true, nu = true, ksh = true }
local child, front = p.child or {}, p.foreground or {}
-- A Mac runs the shell of a pane under `login`, and its name begins with a dash.
local shell = front.pid and (front.pid == child.pid and shells[child.name]
  or (front.argv0 or ""):sub(1, 1) == "-")
view.pane = {
  session = session, window = target.window_id, foreground = front.pid,
  idle_shell = shell or (p.last_exit and not p.child) or false,
}
return view
