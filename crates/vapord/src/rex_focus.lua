-- Shows one Vapor session in Rex, in a single `rex do` call.
--
-- Arguments (rex.args): `block`, `session`, and `window` as the session's record has them.
-- Any of the three may be missing or stale, so every step goes by what Rex has now.
-- The result is a table that `rex do` prints as JSON; `vapor_focus` marks it as this
-- script's answer.
--
-- Only `rex.call` is used: it sends server API methods by name, so the script does not
-- depend on which Lua helpers a copy of `rex` ships.

local args = rex.args or {}

local function text(value)
  if type(value) == "string" and value ~= "" then
    return value
  end
  return nil
end

local out = { vapor_focus = 1, focused_block = false, selected = false, app_clients = 0 }

-- One lookup. Returns the target only when Rex names exactly one, and the status otherwise.
local function resolve(kind, query, scope)
  local answer = rex.call("target.resolve", { kinds = { kind }, queries = { query }, scope = scope })
  local first = answer and answer.results and answer.results[1]
  if first and first.status == "resolved" and first.target then
    return first.target
  end
  return nil, first and first.status
end

local block, session, window = text(args.block), text(args.session), text(args.window)
local session_id, window_id, block_id

-- The pane is the most exact thing a session knows. A full ID is looked up in every
-- session, so a pane moved to another tab or session is found where it is now. A lookup
-- can also match a label or the end of an ID, so only an exact ID counts.
if block then
  local target = resolve("block", block)
  if target and target.block_id == block and text(target.session_id) then
    session_id = target.session_id
    -- A detached pane is in no tab: its session can be shown, the pane cannot.
    if text(target.window_id) then
      window_id, block_id = target.window_id, target.block_id
    end
  end
end

-- A terminal row requests one exact pane. A detached or missing pane must
-- not make a different tab or session active.
if args.exact and not block_id then
  return out
end

-- Without the pane, the recorded session: by ID, or by a label only one session has.
-- Two sessions with the same label are not told apart by guessing.
if session_id then
  local target = resolve("session", session_id)
  if target and target.session_id == session_id then
    out.session_label = text(target.label)
  end
elseif session then
  local target, status = resolve("session", session)
  if target and (target.session_id == session or target.label == session) then
    session_id = target.session_id
    out.session_label = text(target.label)
  elseif status == "ambiguous" then
    out.ambiguous_session = true
  end
end

if not session_id then
  return out
end

-- With the pane gone, its tab is the closest thing left: by ID, or by a label only one
-- tab of the session has.
if not window_id and window then
  local target = resolve("window", window, { session = session_id })
  if target and target.session_id == session_id
    and (target.window_id == window or target.label == window) then
    window_id = target.window_id
  end
end

out.session_id, out.window_id, out.block_id = session_id, window_id, block_id

-- Session methods need this connection attached to the session.
local attached, attach_error = rex.call("session.attach", { session_id = session_id })
if attached then
  if block_id then
    -- Focusing a pane also makes its tab the session's active one.
    local focused, focus_error = rex.call("session.focus_block", { session_id = session_id, block_id = block_id })
    out.focused_block = focused ~= nil and focused ~= false
    out.focus_error = focus_error
  elseif window_id then
    local _, focus_error = rex.call("session.focus_window", { session_id = session_id, window_id = window_id })
    out.focus_error = focus_error
  end
else
  out.focus_error = attach_error
end

if args.exact and not out.focused_block then
  return out
end

-- Ask a Rex app to show the session and tab. An app on this machine (a Unix socket peer)
-- goes first: an app on another device would switch a screen nobody here is looking at.
-- The app refuses unless Remote Control is on in its settings; the caller then falls
-- back to bringing Rex forward itself.
local listed = rex.call("client.list")
local here, elsewhere = {}, {}
for _, client in ipairs(listed and listed.clients or {}) do
  if client.info and client.info.kind == "app" and text(client.client_id) then
    local principal = client.principal or {}
    if principal.transport == "unix" then
      here[#here + 1] = client.client_id
    else
      elsewhere[#elsewhere + 1] = client.client_id
    end
  end
end
for _, id in ipairs(elsewhere) do
  here[#here + 1] = id
end
out.app_clients = #here

local select_args = { session_id = session_id, window_id = window_id }
for index, client_id in ipairs(here) do
  -- An app that does not answer costs its whole wait, so only a few are asked.
  if index > 3 then
    break
  end
  local performed, select_error = rex.call("client.perform", {
    client_id = client_id,
    action = "session.select",
    args = select_args,
    origin = "cli",
    timeout_ms = 1500,
  })
  if performed then
    out.selected = true
    out.select_error = nil
    break
  end
  out.select_error = select_error
end

return out
