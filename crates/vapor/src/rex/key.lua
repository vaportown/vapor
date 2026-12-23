-- Cmd+J goes to Vapor's screen from anywhere in Rex, and opens it when it is closed.
rex.action{ name = "vapor", title = "Go to Vapor", run = function()
  local file = io.open(os.getenv("HOME") .. "/.local/state/vapor/rex-screen")
  local group, block = (file and file:read() or ""):match("(%S+) (%S+)")
  if not (block and rex.session.focus_block{ session_id = group, block_id = block }) then
    local opened = assert(rex.exec{ "VAPOR", "rex", "open" })
    if not opened.ok then error(opened.stderr, 0) end
    group = opened.stdout:match("%S+")
  end
  rex.client.queue("session.select", { session_id = group })
end }
rex.bind("cmd+j", "vapor")
