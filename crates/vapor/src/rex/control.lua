-- Whether Rex's app on this computer takes requests. The app only reports its own state here.
local listed = assert(rex.call("client.list", { kinds = { "app" } }))
for _, app in ipairs(listed.clients or {}) do
  if app.principal and app.principal.transport == "unix" then
    local on, why = rex.call("client.perform", {
      client_id = app.client_id, action = "client.update.status", timeout_ms = 1500,
    })
    if on or why:find("code=refused", 1, true) then return { remote_control = on ~= nil } end
  end
end
