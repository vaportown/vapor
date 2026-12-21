-- Mirror one host's session titles and desktop order. Nothing here focuses a pane,
-- sends input, or changes a split. Arguments come from a private pipe.
local rows = rex.args.panes
local counts = { labels = 0, swaps = 0 }
local server = rex.call("server.status")
if not server or not server.host_id or (server.api_revision or 0) < 26 then return counts end

-- A wrapper started from the shell may only know its pane. A lookup can
-- resolve a label or an ID suffix. Only a full ID in a window counts.
local queries, sessions, scoped = {}, {}, false
for i, row in ipairs(rows) do
  queries[i], row.index = row.block, i - 1
  if row.previous ~= nil then scoped = true end
end
local reply = rex.call("target.resolve", { kinds = { "block" }, queries = queries })
if not reply or not reply.results then return counts end
for i, result in ipairs(reply.results) do
  local row, target = rows[i], result.target
  if row and result.status == "resolved" and target and target.block_id == row.block
      and target.session_id and target.window_id then
    local group = sessions[target.session_id] or {}
    group[row.block] = row
    sessions[target.session_id] = group
  end
end

-- Split-tree traversal interleaves columns. Compare the top left corners
-- of tiled slots to get the same reading order as the Sessions grid.
local function collect(node, eligible, slots, depth)
  if not node or depth > 64 then return false end
  if node.split then
    return collect(node.split.before, eligible, slots, depth + 1)
       and collect(node.split.after, eligible, slots, depth + 1)
  end
  local row = eligible[node.block_id]
  if row and row.rank then
    if not node.rect then return false end
    for i = 1, 4 do
      if type(node.rect[i]) ~= "number" then return false end
    end
    if node.rect[3] <= 0 or node.rect[4] <= 0 then return false end
    slots[#slots + 1] = { x = node.rect[1], y = node.rect[2], row = row }
  end
  return true
end

local function needs_move(slots)
  -- A scoped move is valid only in the original order, entirely in one
  -- tiled layer. Count against the input, including unresolved blocks.
  if scoped then
    if #slots ~= #rows then return false end
    for i, slot in ipairs(slots) do
      if slot.row.previous ~= i - 1 then return false end
    end
  end
  local inverted = false
  for i = 2, #slots do
    local a, b = slots[i-1], slots[i]
    -- An incomplete view has no reliable order. Keep the labels and wait.
    if a.x == b.x and a.y == b.y then return false end
    if a.row.rank > b.row.rank then inverted = true end
  end
  return inverted
end

local function sync(session, group)
  if not rex.call("session.attach", { session_id = session }) then return end
  local function view() return rex.call("session.view", { session_id = session }) end
  local current = view()
  if not current or not current.windows or not current.revision then return end
  local revision = current.revision
  local function owns(row)
    local p = rex.call("block.method", { session_id = session, block_id = row.block, method = "process" })
    local fg = p and p.foreground
    -- Both names of the installed runtime can appear for the same executable.
    return fg and fg.pid == row.pid and (fg.name == "vapor" or fg.name == "vapord" or fg.name == "vapor-runtime")
  end
  for _, window in ipairs(current.windows) do
    for _, layer in ipairs(window.layers or {}) do
      local eligible = {}
      for _, block in ipairs(layer.blocks or {}) do
        local row = group[block.block_id]
        if row and block.host_id == server.host_id and block.creator_name == "com.superlogical.terminal"
           and (not row.title or block.label == row.title or owns(row)) then
          eligible[row.block] = row
          if row.title and block.label == row.title then
            -- Launch may already have set this label. Suppress retries but
            -- never use an observed match as a write receipt for recovery.
            counts.matched = counts.matched or {}
            counts.matched[#counts.matched + 1] = row.index
          elseif row.title then
            local result = rex.call("session.set_block_label", {
              session_id = session, block_id = row.block, label = row.title,
            })
            if not result or result.revision ~= revision + 1 then return end
            revision, counts.labels = result.revision, counts.labels + 1
            -- Only an acknowledged write can identify a previous session label
            -- during recovery. Echo a row number, never the label.
            counts.written = counts.written or {}
            counts.written[counts.labels] = row.index
          end
        end
      end
      local candidates = {}
      if layer.kind == "tiled" and collect(layer.layout, eligible, candidates, 0) and #candidates > 1 then
        table.sort(candidates, function(a, b)
          if a.y ~= b.y then return a.y < b.y end
          return a.x < b.x
        end)
        -- Removing a stale registration cannot unsort an ordered sequence.
        -- An unchanged window needs no process probes. For an inversion,
        -- keep every unowned slot in place before computing the permutation.
        local slots = {}
        if needs_move(candidates) then
          for _, slot in ipairs(candidates) do
            if owns(slot.row) then slots[#slots + 1] = slot end
          end
          if scoped and #slots ~= #rows then return counts end
        end
        local wanted, at = {}, {}
        for i, slot in ipairs(slots) do
          wanted[i] = slot.row
          at[slot.row.block] = i
        end
        table.sort(wanted, function(a, b) return a.rank < b.rank end)
        -- Fix one slot per swap, using exactly k - 1 swaps for a cycle of k.
        -- Never replay an interrupted list of swaps. Each run starts from Rex.
        for i, to in ipairs(wanted) do
          local from, j = slots[i].row, at[to.block]
          if j ~= i then
            if not owns(from) or not owns(to) then return end
            local fresh = view()
            if not fresh or fresh.revision ~= revision then return end
            local result = rex.call("session.swap_blocks", {
              session_id = session, block_id = from.block, other_block_id = to.block,
            })
            if not result or result.revision ~= revision + 1 then return end
            revision, counts.swaps = result.revision, counts.swaps + 1
            slots[i].row, slots[j].row = to, from
            at[to.block], at[from.block] = i, j
          end
        end
      end
    end
  end
end
for session, group in pairs(sessions) do sync(session, group) end
return counts
