--- mmux.nvim (N4, design §9): buffer / cursor / diagnostics notifications from an
--- nvim pane back to the mmux daemon.
---
--- Discovery contract (daemon side):
---   The daemon's nvim broker connects to `nvim --listen <runtime>/mmux/nvim-<pane>.sock`
---   and identifies itself with
---       nvim_set_client_info("mmux", {}, "remote", {}, {})
---   This plugin sends `vim.rpcnotify(chan, ...)` only to channels whose client name is
---   "mmux" (found with nvim_list_chans(), refreshed on the ChanInfo / ChanOpen autocmds).
---   A broker can also register explicitly: `nvim_exec_lua("require('mmux').attach(...)", {chan})`.
---   With no mmux channel (nvim not under mmux) every hook is a cheap no-op.
---   On (re)attach the plugin sends a full snapshot (buffer, cursor, diagnostics).
---
--- Notifications (msgpack-rpc `[2, method, [payload]]`, payload is a map):
---   mmux_buffer      {event="enter"|"write"|"delete", buf, path, modified, filetype}
---   mmux_cursor      {buf, path, line, col}              (1-based line, 1-based col; debounced)
---   mmux_diagnostics {buf, path, counts={error,warn,info,hint}, items=[{line,col,severity,message,source}]}
---                    (items: top `max_diagnostics`, most severe first)
---
--- Setup:  require('mmux').setup{ cursor_debounce_ms = 100, max_diagnostics = 20, enabled = true }
local M = {}

M.config = { cursor_debounce_ms = 100, max_diagnostics = 20, enabled = true, client_name = "mmux" }

local chans = {} -- explicit attach() channels
local cached = nil -- discovered channels (nil = rescan)
local group = nil
local cursor_timer = nil
local sev_name = { "error", "warn", "info", "hint" }

local function scan()
  local out = {}
  for _, c in ipairs(vim.api.nvim_list_chans()) do
    if c.client and c.client.name == M.config.client_name then
      out[c.id] = true
    end
  end
  for id in pairs(chans) do
    out[id] = true
  end
  return out
end

--- Channels that receive notifications.
function M.channels()
  if not cached then
    cached = scan()
  end
  local ids = {}
  for id in pairs(cached) do
    ids[#ids + 1] = id
  end
  table.sort(ids)
  return ids
end

local function send(method, payload)
  if not M.config.enabled then
    return
  end
  for _, id in ipairs(M.channels()) do
    local ok = pcall(vim.rpcnotify, id, method, payload)
    if not ok then
      chans[id] = nil
      cached = nil
    end
  end
end

local function bufpath(buf)
  local n = vim.api.nvim_buf_get_name(buf)
  if n == "" then
    return vim.NIL
  end
  return vim.fn.fnamemodify(n, ":p")
end

local function real(buf)
  return vim.api.nvim_buf_is_valid(buf) and vim.bo[buf].buftype == ""
end

function M.buffer(event, buf)
  buf = buf or vim.api.nvim_get_current_buf()
  if not vim.api.nvim_buf_is_valid(buf) then
    return
  end
  if event ~= "delete" and not real(buf) then
    return
  end
  send("mmux_buffer", {
    event = event,
    buf = buf,
    path = bufpath(buf),
    modified = vim.bo[buf].modified,
    filetype = vim.bo[buf].filetype,
  })
end

function M.cursor()
  local buf = vim.api.nvim_get_current_buf()
  if not real(buf) then
    return
  end
  local pos = vim.api.nvim_win_get_cursor(0)
  send("mmux_cursor", { buf = buf, path = bufpath(buf), line = pos[1], col = pos[2] + 1 })
end

local function cursor_debounced()
  if #M.channels() == 0 then
    return
  end
  if cursor_timer then
    cursor_timer:stop()
  else
    cursor_timer = vim.uv.new_timer()
  end
  cursor_timer:start(M.config.cursor_debounce_ms, 0, vim.schedule_wrap(M.cursor))
end

function M.diagnostics(buf)
  buf = buf or vim.api.nvim_get_current_buf()
  if not vim.api.nvim_buf_is_valid(buf) then
    return
  end
  local diags = vim.diagnostic.get(buf)
  local counts = { error = 0, warn = 0, info = 0, hint = 0 }
  for _, d in ipairs(diags) do
    local k = sev_name[d.severity] or "hint"
    counts[k] = counts[k] + 1
  end
  table.sort(diags, function(a, b)
    if a.severity ~= b.severity then
      return a.severity < b.severity
    end
    if a.lnum ~= b.lnum then
      return a.lnum < b.lnum
    end
    return a.col < b.col
  end)
  local items = {}
  for i = 1, math.min(#diags, M.config.max_diagnostics) do
    local d = diags[i]
    items[i] = {
      line = d.lnum + 1,
      col = d.col + 1,
      severity = sev_name[d.severity] or "hint",
      message = d.message,
      source = d.source or vim.NIL,
    }
  end
  send("mmux_diagnostics", { buf = buf, path = bufpath(buf), counts = counts, items = items })
end

--- Full state for a newly attached broker.
function M.snapshot()
  M.buffer("enter")
  M.cursor()
  M.diagnostics()
end

--- Explicit registration (alternative to client info name "mmux").
function M.attach(chan)
  chans[chan] = true
  cached = nil
  M.snapshot()
  return true
end

function M.detach(chan)
  chans[chan] = nil
  cached = nil
end

function M.setup(opts)
  M.config = vim.tbl_extend("force", M.config, opts or {})
  if group then
    return M
  end
  group = vim.api.nvim_create_augroup("mmux", { clear = true })
  local au = function(ev, fn)
    vim.api.nvim_create_autocmd(ev, { group = group, callback = fn })
  end
  au({ "ChanInfo", "ChanOpen" }, function()
    local before = cached or {}
    cached = scan()
    for id in pairs(cached) do
      if not before[id] then
        vim.schedule(M.snapshot) -- new broker: send current state
        break
      end
    end
  end)
  au("BufEnter", function(a)
    M.buffer("enter", a.buf)
  end)
  au("BufWritePost", function(a)
    M.buffer("write", a.buf)
  end)
  au({ "BufDelete", "BufWipeout" }, function(a)
    M.buffer("delete", a.buf)
  end)
  au({ "CursorMoved", "CursorMovedI" }, cursor_debounced)
  au("CursorHold", M.cursor)
  au("DiagnosticChanged", function(a)
    M.diagnostics(a.buf)
  end)
  return M
end

return M
