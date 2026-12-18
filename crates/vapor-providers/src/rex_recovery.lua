-- Inspect one exact pane on one server connection. Never focus it or send input.
local args = rex.args
local status = rex.call("server.status")
if not status or (status.api_revision or 0) < 26 then return {} end
local server = { host_id = status.host_id, instance_id = status.instance_id }

local function find(id, kind)
  kind = kind or "block"
  local results = rex.call("target.resolve", { kinds = { kind }, queries = { id } })
  local result = results and results.results and results.results[1]
  if not result then return nil end
  if result.status == "not_found" then return false end
  local target = result.target
  if result.status == "resolved" and target and target[kind .. "_id"] == id then
    return target
  end
  return nil
end

local target = find(args.block)
if target == false then return { server = server, started = status.started_at, missing = true } end
if not target or not target.session_id then return {} end
local session = target.session_id
if not rex.call("session.attach", { session_id = session }) then return {} end

local function process(id)
  return rex.call("block.method", { session_id = session, block_id = id, method = "process" })
end

local p = process(args.block)
if not p then return {} end
local function idle(proc)
  local shells = { sh = true, bash = true, zsh = true, fish = true, nu = true, ksh = true }
  local shell = proc and proc.child and proc.foreground and
    proc.child.pid == proc.foreground.pid and shells[proc.child.name]
  return shell or (proc and proc.last_exit and not proc.child) or false
end
local foreground = p.foreground and p.foreground.pid
local view = { server = server, started = status.started_at, missing = false, pane = {
  session = session, window = target.window_id, label = target.label or "",
  foreground = foreground, root = p.child and p.child.pid, idle_shell = idle(p),
} }

-- Only a replacement that has opened the original conversation may leave
-- a signpost. Preserve custom labels and never rename a reused terminal.
local old = args.moved
local function destination()
  -- The verified wrapper can receive its session title before its first
  -- checkpoint. The recovery tab keeps the name shown on the old pane.
  if target.label == old.title then return true end
  local tab = target.window_id and find(target.window_id, "window")
  return tab and tab.session_id == session and tab.label == old.title
end
if old and foreground == args.pid and session == old.session
  and old.server.host_id == server.host_id and old.server.instance_id == server.instance_id
  and args.block ~= old.block and destination() then
  local t = find(old.block)
  if t and t.session_id == session and t.label == old.previous then
    if idle(process(old.block)) then
      rex.call("session.set_block_label", {
        session_id = session, block_id = old.block, label = "Moved to “" .. old.title .. "”",
      })
    end
  end
end
return view
