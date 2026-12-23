-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: FSL-1.1-MIT

-- Run from the repository root with lua scripts/test-rex-panes.lua.
-- Exercise the shipped script with an in-memory Rex API and no server.

-- The new wrapper first proves ownership under its recovery label. The
-- desktop can rename the block before the wrapper posts the old tab's link.
local inspect = assert(loadfile("crates/vapor-providers/src/rex_recovery.lua"))
local function recovery(changed)
  local server = {api_revision=26, host_id="local", instance_id="one"}
  local tab = {window_id="tab", session_id="desk", label="Recovered · Project"}
  local old = {session_id="desk", block_id="old", label="Compare café menus"}
  local new = {session_id="desk", block_id="new", window_id="tab", label="New topic"}
  local recorded = {server=server, session="desk", block="old", previous=old.label, title=tab.label}
  local targets = {tab=tab, old=old, new=new}
  if changed == "custom" then old.label = "Keep my label" end
  if changed == "other" then tab.session_id = "other" end
  if changed == "suffix" then tab.window_id = "other-tab" end
  if changed == "renamed" then tab.label = "Unrelated" end
  if changed == "missing" then targets.tab = nil end
  if changed == "original" then new.label = tab.label end
  local sign
  rex = {args={block="new", moved=recorded, pid=40}}
  function rex.call(method, p)
    if method == "server.status" then return server end
    if method == "session.attach" then return true end
    if method == "target.resolve" then
      local t = targets[p.queries[1]]
      if t then assert(p.kinds[1] == (t == tab and "window" or "block")) end
      return {results={{status=t and "resolved" or "not_found", target=t}}}
    end
    if method == "block.method" then
      assert(p.method == "process")
      if p.block_id == "new" then return {foreground={pid=40}} end
      return {child={name="sh", pid=30}, foreground={pid=changed == "busy" and 18 or 30}}
    end
    assert(method == "session.set_block_label" and p.block_id == "old" and not sign)
    sign = p.label
  end
  inspect()
  return sign
end
assert(recovery("original") == "Moved to “Recovered · Project”")
assert(recovery("synced") == "Moved to “Recovered · Project”", "title sync hid the recovery tab")
for _, change in ipairs({"other", "suffix", "renamed", "custom", "missing", "busy"}) do
  assert(not recovery(change), "reused a recovery tab or changed the wrong label")
end
