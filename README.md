# rex-typst

A live Typst preview in a [Rex](https://www.superlogical.com/rex) pane beside your editor.
The pages are drawn in the pane with the kitty graphics protocol, so there's no browser,
no Quick Look, and nothing to serve over the network. It works the same when the Rex
server is on another machine.

- **Live as you type** in Neovim: unsaved changes compile straight from the buffer.
  Other editors update on save.
- **Click to jump**: click anything in the preview and the editor jumps to its source,
  and takes the focus.
- **Whole documents**: open it from any chapter and it previews the document that
  includes it, found from your `#include`s without any setup.
- **Go to errors**: `e` jumps the editor to each compile error in turn.
- **Follows your cursor** in Neovim, optionally keeping it centered in the preview.
- **Zoom** in and out, and scroll sideways when the page is wider than the pane.
- **Search** the rendered document with `/`: matches are highlighted on the pages as you
  type, and `n` `N` step through them. Or search from Rex's command palette and pick a
  match from the list.
- **Incremental**: the Typst compiler (0.15) is built in and keeps running, so a change
  recompiles only what it touched, and only redrawn pages are sent to the terminal.
- Compile errors show under the preview and in Rex's status.

## Install

Do this on the machine your Rex server runs on. If that's a remote machine, install it
there; the preview is drawn by your Rex app over the same connection as everything else.

### With Homebrew (Mac and Linux)

```sh
brew tap CiaranMcDonnell/rex-typst https://github.com/CiaranMcDonnell/rex-typst
brew install CiaranMcDonnell/rex-typst/rex-typst
rex-typst-setup
```

It's built from source, so the install takes a few minutes. Homebrew gets Rust for the
build if you don't have its copy.

`rex-typst-setup` links the Lua module into Rex's config folder, adds these lines to your
`init.lua` unless it already loads rex-typst, and reloads Rex. Change the key or add
[options](#options) there if you like.

```lua
require("rex-typst").setup{}
rex.bind("ctrl+space>t", "typst_toggle")
```

**Updating:**

```sh
brew update && brew upgrade rex-typst && rex config reload
```

then close and reopen any open preview.

**Removing:**

```sh
rex-typst-setup --uninstall && brew uninstall rex-typst
```

**Switching from a clone:** install as above, and `rex-typst-setup` points Rex at
Homebrew's copy. Then remove the old binary with
`cargo uninstall --root ~/.local rex-typst`.

### From source

With Rust 1.92 or newer (`rustc --version`), clone it wherever you keep code and build it:

```sh
git clone https://github.com/CiaranMcDonnell/rex-typst.git
cd rex-typst
cargo install --path . --root ~/.local     # installs ~/.local/bin/rex-typst
rex/setup.sh                               # the same setup as above
```

`~/.local/bin` has to be on your login shell's `PATH`; check with `which rex-typst`. If it
isn't, add `export PATH="$HOME/.local/bin:$PATH"` to your login profile (`~/.zprofile`
for zsh, `~/.bash_profile` for bash), or set `bin` (below) to the binary's full path.

To update, from inside the clone:

```sh
git pull && cargo install --path . --root ~/.local && rex config reload
```

To remove it, run `rex/setup.sh --uninstall`, then
`cargo uninstall --root ~/.local rex-typst`.

## Use

Open a `.typ` file in a Rex pane and press your key. The preview opens on the right
without taking focus. It previews the file open in the editor, or with another editor
the `.typ` file it was started with, else `main.typ` or the only `.typ` file in the
directory. Pass `file=` to choose: `rex do typst_toggle file=chapters/intro.typ`.

Open it from a chapter and it previews the whole document: rex-typst reads the
`#include`s and `#import`s in the project to find the file at the top, and following the
cursor and clicking still work in every file it includes. Includes built from computed
paths can't be followed, so pass `file=` for those.

Actions, also in the command palette under **Typst**:

| Action | |
| --- | --- |
| `typst_toggle` | open or close the preview (a floating one hides and shows) |
| `typst_open`, `typst_close` | |
| `typst_next_page`, `typst_prev_page` | scroll the preview from the editor |
| `typst_fit` | fit the page width, or whole pages |
| `typst_dark` | invert the colors |
| `typst_dark_images` | invert images too in the dark preview, or let them keep their colors |
| `typst_follow` | follow the cursor on or off |
| `typst_center` | keep the cursor centered in the preview, on or off |
| `typst_timings` | show where the preview's time goes, on or off |
| `typst_goto_error` | jump the editor to the next error, or warning when there are none |
| `typst_zoom_in`, `typst_zoom_out`, `typst_zoom_reset` | zoom the preview |
| `typst_search` | search the preview from the command palette and pick a match (see below) |
| `typst_next_match`, `typst_prev_match` | go to the next, previous match of the search, from any pane |

To drive the preview from the editor, bind the actions you use, for example:

```lua
rex.bind("ctrl+space>=", "typst_zoom_in")
rex.bind("ctrl+space>-", "typst_zoom_out")
rex.bind("ctrl+space>0", "typst_zoom_reset")
rex.bind("ctrl+space>c", "typst_center")
rex.bind("ctrl+space>e", "typst_goto_error")
rex.bind("ctrl+space>/", "typst_search")
rex.bind("ctrl+space>n", "typst_next_match")
rex.bind("ctrl+space>p", "typst_prev_match")
```

Keys in the preview pane:

| Key | |
| --- | --- |
| `j` `k`, `↑` `↓`, mouse wheel | scroll |
| `h` `l`, shift-wheel, trackpad | scroll sideways when zoomed (`←` `→` too, else they turn pages) |
| `+` `-`, ctrl-wheel | zoom in, out |
| `0` | reset the zoom |
| `ctrl-d` `ctrl-u`, `space` `b` | half page, page |
| `n` `p`, `J` `K` | next, previous page |
| `/` | search: type to find and highlight, `enter` to keep it and take the editor's cursor to the match, `esc` to cancel |
| `n` `N` | with a search on: next, previous match, taking the editor's cursor along (`J` `K` still turn pages) |
| `esc` | turn the search off |
| `g` `G` | first, last page |
| click | jump the editor to that spot |
| `e` | jump the editor to the next error (or warning) |
| `w` | fit width / whole pages (resets the zoom) |
| `i` | dark (inverted) preview |
| `I` | invert images too, or let them keep their colors |
| `f` | follow the cursor on or off |
| `c` | keep the cursor centered on or off |
| `r` | recompile everything and redraw every page |
| `t` | show where the time goes: compile, then render, convert, encode and write for the pages last drawn |
| `q` | close |

## Options

```lua
require("rex-typst").setup{
  bin = "rex-typst",          -- path to the binary on the session's machine
  placement = "split",        -- "split", "float" or "tab"
  width = 0.45,               -- share of the editor's width, for "split"
  bounds = { 0.5, 0.04, 0.48, 0.92 },  -- for "float"
  invert = false,             -- start dark
  invert_images = false,      -- invert images too when dark; by default they keep their colors
  fit_page = false,           -- start fitting whole pages
  follow = true,              -- scroll with the editor's cursor
  center = false,             -- keep the cursor in the middle of the preview
  focus_editor = true,        -- focus the editor after a click or `e` jumps it
  search_jump = true,         -- move the editor's cursor to the search match you go to
  image_mb = 40,              -- megabytes of rendered pages to keep in the pane
  args = {},                  -- extra arguments, such as { "--root", "/path" }
}
```

The project root is `$TYPST_ROOT`, else the nearest directory above the file with
`typst.toml` or `.git` (but not your home directory), else the file's directory.

The document a file belongs to is the one that includes or imports it, directly or
through other files, and that nothing else includes. When several do, `main.typ` wins,
then the one nearest the root. Finding it parses only the files that mention `include`
or `import`, and compiles nothing; projects with more than 5,000 Typst files are left
alone.

## Without Rex

`rex-typst FILE` runs in any terminal with kitty graphics (kitty, Ghostty, WezTerm).
Pass `--nvim SOCKET` to link it to a Neovim started with `nvim --listen SOCKET`.

## How it works

The binary embeds the Typst compiler through `typst`, `typst-kit` (files, fonts,
packages) and `typst-ide` (click and cursor mapping). It watches the directories of the
files the last compile read. Each page is rendered at the pane's pixel size, padded to
whole cells, compressed, and uploaded once; scrolling only moves placements, showing the
visible part of each page. Pages are kept in the terminal up to `image_mb`; past that the
ones furthest from the view are freed and rendered again when they come back, since
terminals (Rex's iPad app among them) limit how much image data a pane can hold.

`typst_search` asks for the text in the command palette, highlights the matches in the
preview, and lists them with their page and the text around them; pick one to go there,
and the editor's cursor goes to its source too, or press escape to put the preview back
and leave the cursor alone. `rex do typst_search query=…` searches without
asking. Palette questions need a Rex app that can show them (Rex for Mac 0.1.0-preview.32
or later, with a server at API revision 17 or later); where the app can't, such as Rex for
Windows for now, the action opens the preview's `/` search instead. The action talks to
the running preview over a socket in `/tmp/rex-typst-UID/`, with `rex-typst --remote PID
REQUEST`.

Search reads the text and glyph positions from the laid-out pages, so it finds what the
document shows (headings, math text, generated content) rather than the source. Case is
ignored unless the query has a capital, and line breaks match spaces. Matches are tinted
into the page images, so only pages whose highlights change are sent again.

Going to a match, with `enter`, `n`, `N` or the palette's list, moves the editor's cursor
to where that text is in the source, without taking the focus. This needs the Neovim
link; other editors are left alone. The cursor doesn't move while you type the query or
look through the palette's list. Text with no source behind it, such as a page number,
leaves the cursor where it is, and so does text inside a link, such as an outline entry,
and rotated text. Turn it off with `search_jump = false`, or `--no-search-jump` on the
command line.

With Neovim, rex-typst keeps one msgpack-RPC connection to its socket and installs
autocmds that push the cursor, the unsaved text of `.typ` buffers, and saves as they
happen, so nothing polls while you work. It reconnects if Neovim restarts.

## Releasing

Set the new version in `Cargo.toml` and `Cargo.lock`, and the matching `tag` in
`Formula/rex-typst.rb`, in one commit on `main`. Then tag that commit and push both:

```sh
git tag v0.2.0 && git push --atomic origin main v0.2.0
```

`brew upgrade` offers the new version once that's pushed.
