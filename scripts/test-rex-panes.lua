-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: FSL-1.1-MIT

-- Run from the repository root with lua scripts/test-rex-panes.lua.
-- Exercise the shipped script with an in-memory Rex API and no server.
local present = assert(loadfile("crates/vapord/src/rex_panes.lua"))
local unpack_rows = table.unpack or unpack
local orders, interruptions = 0, 0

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

-- A stale registration, an owner-set label, and a lost reply must not
-- create receipts for the recovery recorder.
local function receipts(change)
  local row = {block="pane", pid=777, title="Compare café menus"}
  local block = {block_id=row.block, host_id="local", creator_name="com.superlogical.terminal",
                 label=change == "same" and row.title or "shell"}
  rex = {args={panes={row}}}
  function rex.call(method, p)
    if method == "server.status" then return {host_id="local", api_revision=37} end
    if method == "target.resolve" then
      return {results={{status="resolved",target={block_id=row.block, session_id="s", window_id="w"}}}}
    end
    if method == "session.attach" then return true end
    if method == "session.view" then
      return {revision=3, windows={{layers={{kind="floating", blocks={block}}}}}}
    end
    if method == "block.method" then
      return {foreground={pid=change == "other" and 1 or row.pid, name="vapor"}}
    end
    assert(method == "session.set_block_label" and p.label == row.title and p.block_id == row.block)
    if change == "lost" then return nil end
    return {revision=change == "stale" and 5 or 4}
  end
  return present()
end
local result = receipts("confirmed")
assert(result.labels == 1 and #result.written == 1 and result.written[1] == 0)
local matched = receipts("same")
assert(matched.matched and #matched.matched == 1 and matched.matched[1] == 0, "lost a matching launch label")
for _, change in ipairs({"other", "same", "lost", "stale"}) do
  assert(not receipts(change).written, "claimed an unconfirmed label")
end

-- Breadth-first search gives the minimum number of swaps independently of
-- the production algorithm. Try each position for an unrelated shell across
-- the run, including a slot between two participants in the same cycle.
local scoped_losses = 0
local function exercise(n)
  local desired, rows, blocks, owner, results = {}, {}, {}, {}, {}
  local function register(id, rank, pid)
    rows[#rows + 1] = {block=id, rank=rank, pid=pid, title="Review " .. id}
    blocks[#blocks + 1] = {block_id=id, label="Review " .. id, host_id="local",
                           creator_name="com.superlogical.terminal"}
    results[#results + 1] = {status="resolved",
                            target={block_id=id, session_id="desk", window_id="work"}}
  end
  for i = 1, n do
    desired[i] = "pane" .. i
    owner[desired[i]] = i + 10
    register(desired[i], i - 1, i + 10)
    -- Every permutation includes an existing placement-only pane whose
    -- owner changed its label. Any set_block_label call fails this test.
    if i == 1 then
      rows[i].title = nil
      blocks[i].label = "Keep my label"
    end
  end
  register("shell", n, 999)
  local slots, moves, lose, interrupted, geometry
  local revision = 1
  local function tree(i)
    -- The split tree deliberately visits the slots in reverse reading order.
    local rect = {(i - 1) % 3, math.floor((i - 1) / 3), 1, 1}
    if geometry == "overlap" then rect = {0, 0, 1, 1} end
    if geometry == "empty" then rect[3] = 0 end
    local leaf = {block_id=slots[i], rect=rect}
    if i == #slots then return leaf end
    return {split={before=tree(i + 1), after=leaf}}
  end

  rex = {args={panes=rows}}
  function rex.call(method, p)
    if method == "server.status" then return {host_id="local", api_revision=37} end
    if method == "target.resolve" then return {results=results} end
    if method == "session.attach" then return {} end
    if method == "session.view" then
      local layer = {kind="tiled", blocks=blocks, layout=tree(1)}
      return {revision=revision, windows={{layers={layer}}}}
    end
    if method == "block.method" and p.method == "process" then
      return {foreground={pid=owner[p.block_id] or 555, name="vapor"}}
    end
    assert(method == "session.swap_blocks", "unexpected action " .. method)
    assert(not interrupted, "continued after losing a reply")
    local a, b
    for i, id in ipairs(slots) do
      if id == p.block_id then a = i end
      if id == p.other_block_id then b = i end
    end
    assert(a and b and a ~= b and owner[slots[a]] and owner[slots[b]])
    slots[a], slots[b] = slots[b], slots[a]
    moves, revision = moves + 1, revision + 1
    if moves == lose then interrupted = true; return nil end
    return {revision=revision}
  end

  local function key(v) return table.concat(v, ",") end
  -- A desktop gesture describes just the interval that a single pane crossed.
  -- Local edits, moving a pane to another layer or losing ownership must
  -- invalidate the entire gesture, including the other registered neighbors.
  if n >= 2 then
    local shell = table.remove(rows)
    for _, earlier in ipairs({false, true}) do
      local before = {}
      for i = 1, n do
        local old = earlier and (i - 2) % n or i % n
        rows[i].previous = old
        before[old+1] = rows[i].block
      end
      local function try_move(order, expected, count)
        slots, moves, interrupted, lose = {unpack_rows(order)}, 0, false, 0
        present()
        assert(moves == count and key(slots) == key(expected), "changed a newer desk or missed a gesture")
      end
      local changed = {unpack_rows(before)}
      changed[1], changed[2] = changed[2], changed[1]
      try_move(changed, changed, 0)
      local missing = {unpack_rows(before)}
      table.remove(missing, 2)
      try_move(missing, missing, 0)
      owner[before[2]] = nil
      try_move(before, before, 0)
      owner[before[2]] = rows[tonumber(before[2]:sub(5))].pid
      results[2].status = "missing"
      try_move(before, before, 0)
      results[2].status = "resolved"
      results[2].target.session_id = "other"
      try_move(before, before, 0)
      results[2].target.session_id = "desk"
      local goal = {unpack_rows(desired)}
      table.insert(before, 2, "shell")
      table.insert(goal, 2, "shell")
      try_move(before, goal, n-1)
      try_move(goal, goal, 0)
      for k = 1, n-1 do
        slots, moves, interrupted, lose = {unpack_rows(before)}, 0, false, k
        present()
        assert(interrupted and moves == k and slots[2] == "shell")
        -- The client never retries. A duplicate arriving after the loss
        -- also has to leave the partial desk where the person found it.
        local left = key(slots)
        interrupted, lose = false, 0
        present()
        assert(moves == k and key(slots) == left, "replayed an uncertain move")
        scoped_losses = scoped_losses + 1
      end
      for i = 1, n do rows[i].previous = nil end
    end
    rows[n+1] = shell
  end
  local queue, distance = {desired}, {[key(desired)]=0}
  local head = 1
  while head <= #queue do
    local start = queue[head]
    local minimum = distance[key(start)]
    local fixed = 1 + head % (n + 1)
    local goal = {unpack_rows(desired)}
    table.insert(goal, fixed, "shell")
    for k = 0, minimum do
      slots, moves, lose, interrupted = {unpack_rows(start)}, 0, k, false
      table.insert(slots, fixed, "shell")
      present()
      if k > 0 then
        assert(interrupted and moves == k)
        interrupted = false
        present()
        interruptions = interruptions + 1
      end
      assert(key(slots) == key(goal) and moves == minimum)
      present()
      assert(moves == minimum, "repeated a completed swap")
    end
    for i = 1, n do
      for j = i + 1, n do
        local next_order = {unpack_rows(start)}
        next_order[i], next_order[j] = next_order[j], next_order[i]
        local id = key(next_order)
        if distance[id] == nil then
          distance[id] = minimum + 1
          queue[#queue + 1] = next_order
        end
      end
    end
    head, orders = head + 1, orders + 1
  end
  for _, kind in ipairs({"overlap", "empty"}) do
    slots, geometry, moves, lose = {unpack_rows(desired)}, kind, 0, 0
    table.insert(slots, "shell")
    slots[1], slots[n] = slots[n], slots[1]
    present()
    assert(moves == 0, "moved a pane without a reliable rectangle")
  end
end

for n = 1, 7 do exercise(n) end
assert(scoped_losses == 42)
print(scoped_losses .. " lost gesture replies stopped without a second move")
assert(orders == 5913 and interruptions == 25148)
print(orders .. " orders used the minimum swaps, " .. interruptions .. " lost replies recovered")
