-- rex-typst for Rex: a live Typst preview in a pane beside your editor.
--
-- The rex-typst binary does the work: it compiles the document, draws the
-- pages with kitty graphics, follows Neovim's cursor, and jumps the editor to
-- whatever you click. This module only adds the actions and opens its pane.
--
-- In init.lua:
--
--   require("rex-typst").setup{}
--   rex.bind("ctrl+space>t", "typst_toggle")
--
-- setup options:
--   bin        the rex-typst binary on the machine the session runs on
--              (default "rex-typst", found on your login shell's PATH)
--   placement  "split" (beside the editor, default), "float", or "tab"
--   width      the preview's share of the editor's width, for "split"
--   bounds     { x, y, w, h } as fractions of the window, for "float"
--   invert     start with a dark (inverted) preview
--   invert_images  invert images too in the dark preview (default false)
--   fit_page   start fitting whole pages instead of the width
--   follow     scroll to the editor's cursor (default true)
--   center     keep the editor's cursor in the middle of the preview
--   focus_editor  focus the editor after a click jumps it (default true)
--   search_jump   move the editor's cursor to the search match you go to
--              (default true)
--   image_mb   megabytes of rendered pages to keep in the pane (default 40)
--   args       extra arguments for rex-typst, such as { "--root", "~/thesis" }

local M = {}

M.options = {
  bin = "rex-typst",
  placement = "split",
  width = 0.45,
  bounds = { 0.5, 0.04, 0.48, 0.92 },
  invert = false,
  invert_images = false,
  fit_page = false,
  follow = true,
  center = false,
  focus_editor = true,
  search_jump = true,
  image_mb = 40,
  args = {},
}

local SHELL = "com.superlogical.terminal.shell"
local TERMINAL = "com.superlogical.terminal"
local LABEL = "rex-typst"

local function fail(message)
  error("rex-typst: " .. message, 0)
end

local function check(result, err)
  if result == nil then fail(tostring(err)) end
  return result
end

-- The preview that belongs with the focused pane: the focused pane itself if
-- it's a preview, else one in the same tab, else any. Also returns the
-- focused block.
local function locate(ctx)
  local list = check(rex.session.list_blocks{})
  local focused
  for _, b in ipairs(list.blocks or {}) do
    if b.block_id == ctx.block_id then focused = b end
  end
  if focused and focused.label == LABEL then return focused, nil end
  local any
  for _, b in ipairs(list.blocks or {}) do
    if b.label == LABEL then
      if focused and b.window_id == focused.window_id then return b, focused end
      any = any or b
    end
  end
  return any, focused
end

-- The floating layer a block is in, or nil.
local function layer_of(block_id)
  local view = check(rex.session.view{})
  for _, w in ipairs(view.windows or {}) do
    for _, layer in ipairs(w.layers or {}) do
      if layer.kind == "floating" then
        for _, b in ipairs(layer.blocks or {}) do
          if b.block_id == block_id then return layer end
        end
      end
    end
  end
end

local function cwd_of(block_id)
  local p = rex.block.call(TERMINAL, "process", { block_id = block_id })
  local fg = p and (p.foreground or p.child)
  return fg and fg.cwd
end

local function press(block_id, keys)
  check(rex.block.call(TERMINAL, "write", { block_id = block_id, data = keys }))
end

local function command(editor_id, args)
  local o = M.options
  local cmd = { o.bin, "--editor-block", editor_id }
  if o.invert then cmd[#cmd + 1] = "--invert" end
  if o.invert_images then cmd[#cmd + 1] = "--invert-images" end
  if o.fit_page then cmd[#cmd + 1] = "--fit-page" end
  if not o.follow then cmd[#cmd + 1] = "--no-follow" end
  if o.center then cmd[#cmd + 1] = "--center" end
  if not o.focus_editor then cmd[#cmd + 1] = "--no-focus-editor" end
  if not o.search_jump then cmd[#cmd + 1] = "--no-search-jump" end
  if o.image_mb then
    cmd[#cmd + 1] = "--image-mb"
    cmd[#cmd + 1] = tostring(o.image_mb)
  end
  for _, a in ipairs(o.args or {}) do cmd[#cmd + 1] = a end
  if args and args.file then cmd[#cmd + 1] = args.file end
  return cmd
end

function M.open(ctx, args)
  args = args or {}
  local o = M.options
  if not ctx.block_id then fail("focus the editor pane first") end
  local block = {
    flavor = SHELL,
    label = LABEL,
    options = { command = command(ctx.block_id, args), cwd = cwd_of(ctx.block_id) },
  }
  local placement = args.placement or o.placement
  local result, err
  if placement == "split" then
    result, err = rex.session.new_split{
      anchor_id = ctx.block_id,
      direction = "horizontal",
      side = "after",
      ratio = 1 - o.width,
      focus = false,
      layout = { block = block },
    }
  elseif placement == "float" then
    result, err = rex.session.new_layer{ bounds = o.bounds, focus = false, layout = { block = block } }
  elseif placement == "tab" then
    result, err = rex.session.new_window{ layout = { block = block }, focus = false, window_label = "Typst" }
  else
    fail('placement must be "split", "float" or "tab"')
  end
  check(result, err)
  return { block_id = result.block_ids and result.block_ids[1] }
end

-- Close the pane itself rather than pressing q, so a preview that failed to
-- start, and is showing why, closes too.
function M.close(ctx)
  local preview = locate(ctx)
  if not preview then return { closed = false } end
  check(rex.call("block.close", { session_id = ctx.session_id, block_id = preview.block_id }))
  return { closed = true, block_id = preview.block_id }
end

-- Open the preview, or close it. A floating preview is hidden and shown
-- instead, so it keeps its place in the document.
function M.toggle(ctx, args)
  local preview = locate(ctx)
  if not preview then return M.open(ctx, args) end
  local layer = layer_of(preview.block_id)
  if layer then
    local state = layer.state == "minimized" and "normal" or "minimized"
    check(rex.call("session.set_layer_state", {
      session_id = ctx.session_id, layer_id = layer.layer_id, state = state, focus = false,
    }))
    return { block_id = preview.block_id, state = state }
  end
  return M.close(ctx)
end

-- Send one of the preview's keys from wherever you are.
local function key_action(keys)
  return function(ctx)
    local preview = locate(ctx)
    if not preview then fail("no preview is open") end
    press(preview.block_id, keys)
    return { block_id = preview.block_id }
  end
end

-- Send a request to the running preview and return its decoded reply, or nil
-- and why. It runs the preview's own binary, which Rex reports for the pane,
-- so it doesn't depend on the server's PATH.
local function remote(preview_id, request)
  local p = rex.block.call(TERMINAL, "process", { block_id = preview_id })
  local fg = p and (p.foreground or p.child)
  if not (fg and fg.pid and fg.path) then return nil, "the preview isn't running" end
  local r, err = rex.exec({ fg.path, "--remote", tostring(fg.pid), rex.json.encode(request) }, { timeout = 20 })
  if not r then return nil, err end
  if not r.ok then return nil, (r.stderr ~= "" and r.stderr) or ("exit " .. tostring(r.code)) end
  local ok, reply = pcall(rex.json.decode, r.stdout)
  if not ok or type(reply) ~= "table" then return nil, "unreadable reply" end
  if reply.error then return nil, reply.error end
  return reply
end

-- Go to the next or previous match of the preview's search from wherever you
-- are. It asks the preview rather than typing n or N, which turn the page
-- when no search is on.
local function step_action(back)
  return function(ctx)
    local preview = locate(ctx)
    if not preview then fail("no preview is open") end
    local reply, err = remote(preview.block_id, { op = "step", back = back })
    if not reply then fail("the preview didn't answer: " .. tostring(err)) end
    if (reply.total or 0) == 0 then fail("no search is on in the preview") end
    return { block_id = preview.block_id, matches = reply.total, index = reply.current }
  end
end

-- The reasons rex.ui gives when no app could ask, rather than the person
-- saying no.
local function cant_ask(why)
  return why ~= "cancelled" and why ~= "timeout"
end

-- Search the preview from the command palette: ask for the text, highlight
-- the matches in the preview, list them to pick from, and show the one
-- picked. Escape on the list puts the preview back as it was.
--
-- Where the palette can't ask (an app without prompts, such as Rex for
-- Windows for now), the search is typed in the preview instead: with a
-- query it searches for it, and without one it opens the preview's / prompt.
function M.search(ctx, args)
  args = args or {}
  local preview = locate(ctx)
  if not preview then fail("no preview is open") end
  local id = preview.block_id
  local ui = rex.ui

  local query = args.query
  if query == nil then
    if not (ui and ui.input) then
      press(id, "/")
      return { block_id = id, typed = true }
    end
    local state = remote(id, { op = "state" })
    local q, why = ui.input{
      title = "Search the preview",
      placeholder = "Text in the document",
      value = state and state.query or nil,
      confirm = "Search",
    }
    if q == nil then
      if cant_ask(why) then
        press(id, "/")
        return { block_id = id, typed = true, reason = why }
      end
      return { block_id = id, cancelled = true }
    end
    query = q
  end
  if query == "" then return { block_id = id, cancelled = true } end

  local found, err = remote(id, { op = "search", query = query, limit = 2000 })
  if not found then
    -- A preview from before the palette search, or one that can't listen:
    -- type the search into it.
    rex.log("info", "rex-typst: typing the search, the preview didn't answer: " .. tostring(err))
    press(id, "/" .. query .. "\r")
    return { block_id = id, typed = true }
  end
  local total = found.total or 0
  if total == 0 then return { block_id = id, matches = 0 } end
  if total == 1 or not (ui and ui.pick) then
    remote(id, { op = "goto", index = found.current or 0 })
    return { block_id = id, matches = total }
  end

  local items = {}
  for i, m in ipairs(found.matches) do
    items[i] = {
      id = tostring(i - 1),
      title = m.text,
      subtitle = "page " .. tostring(m.page),
      detail = tostring(i) .. "/" .. tostring(total),
      icon = "document",
    }
  end
  local shown = #items < total and (" (the first " .. #items .. ")") or ""
  local pick, why = ui.pick{
    title = tostring(total) .. " matches for “" .. query .. "”" .. shown,
    placeholder = "Filter the matches",
    confirm = "Go to match",
    items = items,
  }
  if pick == nil then
    -- No app could show the list: keep the search, at its first match, for
    -- n and N in the preview.
    if cant_ask(why) then
      remote(id, { op = "goto", index = found.current or 0 })
      return { block_id = id, matches = total, reason = why }
    end
    remote(id, { op = "cancel" })
    return { block_id = id, cancelled = true }
  end
  remote(id, { op = "goto", index = tonumber(pick) })
  return { block_id = id, matches = total, index = tonumber(pick) }
end

function M.setup(opts)
  for k, v in pairs(opts or {}) do
    if M.options[k] == nil then
      rex.log("warn", "rex-typst: ignoring unknown option " .. tostring(k))
    else
      M.options[k] = v
    end
  end

  local function action(name, title, description, run, args)
    rex.action{
      name = name, title = title, description = description, category = "Typst",
      keywords = "typst preview pdf document", args = args, run = run,
    }
  end

  action("typst_toggle", "Typst: Toggle Preview",
    "Open a live preview of the Typst file in the focused editor pane, or close it.",
    function(ctx, args) return M.toggle(ctx, args) end, { file = "string?", placement = "string?" })
  action("typst_open", "Typst: Open Preview",
    "Open a live preview beside the focused pane. Defaults to the file open in it, else main.typ.",
    function(ctx, args) return M.open(ctx, args) end, { file = "string?", placement = "string?" })
  action("typst_close", "Typst: Close Preview", "Close the preview.",
    function(ctx) return M.close(ctx) end)
  action("typst_next_page", "Typst: Next Page", "Scroll the preview to the next page.", key_action("J"))
  action("typst_prev_page", "Typst: Previous Page", "Scroll the preview to the previous page.", key_action("K"))
  action("typst_fit", "Typst: Toggle Fit Width / Page", "Fit the page width, or whole pages.", key_action("w"))
  action("typst_dark", "Typst: Toggle Dark Preview", "Invert the preview's colors.", key_action("i"))
  action("typst_dark_images", "Typst: Toggle Dark Images",
    "Invert images in the dark preview too, or let them keep their colors.", key_action("I"))
  action("typst_follow", "Typst: Toggle Follow Cursor", "Scroll the preview with the editor's cursor, or stop.", key_action("f"))
  action("typst_center", "Typst: Toggle Center Cursor", "Keep the editor's cursor in the middle of the preview, or stop.", key_action("c"))
  action("typst_zoom_in", "Typst: Zoom In", "Zoom the preview in.", key_action("+"))
  action("typst_zoom_out", "Typst: Zoom Out", "Zoom the preview out.", key_action("-"))
  action("typst_goto_error", "Typst: Go to Error",
    "Jump the editor to the next compile error, or warning when there are none.", key_action("e"))
  action("typst_zoom_reset", "Typst: Reset Zoom", "Zoom the preview back to the fit.", key_action("0"))
  action("typst_search", "Typst: Search Preview…",
    "Find text in the preview and pick a match to go to. Then n and N in the preview step through them.",
    function(ctx, args) return M.search(ctx, args) end, { query = "string?" })
  action("typst_next_match", "Typst: Next Match", "Go to the next match of the preview's search.", step_action(false))
  action("typst_prev_match", "Typst: Previous Match", "Go to the previous match of the preview's search.", step_action(true))
  action("typst_timings", "Typst: Toggle Timings",
    "Show where the preview's time goes: compile, render, encode and write.", key_action("t"))
  return M
end

return M
