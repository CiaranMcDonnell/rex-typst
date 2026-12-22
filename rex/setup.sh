#!/bin/sh
# Adds rex-typst to your Rex config: links the Lua module beside this script
# into Rex's config folder, adds two lines to init.lua, and reloads Rex. Run it
# on the machine your Rex server runs on, or with --uninstall to undo it.
#
# Homebrew installs it as rex-typst-setup. From a clone, run rex/setup.sh.

set -eu

CONFIG_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/rex
CONFIG_FILE=$CONFIG_DIR/init.lua
MODULE=$CONFIG_DIR/rex-typst.lua

MARKER='-- rex-typst'
SETUP_LINE='require("rex-typst").setup{}'
BIND_LINE='rex.bind("ctrl+space>t", "typst_toggle")'

say() { printf '%s\n' "$*"; }
fail() { printf 'rex-typst: %s\n' "$*" >&2; exit 1; }

# Remove an earlier install, but never a file that isn't this module.
remove_module() {
  if [ -L "$MODULE" ]; then
    rm "$MODULE"
  elif [ -e "$MODULE" ]; then
    grep -q '^-- rex-typst for Rex' "$MODULE" 2>/dev/null ||
      fail "$MODULE exists and isn't rex-typst, so it was left alone."
    rm "$MODULE"
  fi
}

link_module() {
  source=$(cd "$(dirname "$0")" && pwd)/rex-typst.lua
  [ -f "$source" ] || fail "$source is missing."
  mkdir -p "$CONFIG_DIR"
  remove_module
  ln -s "$source" "$MODULE"
  say "Linked $MODULE to $source"
}

# Whether init.lua loads the module, other than in a comment.
in_config() {
  grep -Eq "^[^-]*require *\(? *[\"']rex-typst[\"']" "$CONFIG_FILE" 2>/dev/null
}

add_to_config() {
  if in_config; then return; fi
  # The blank line also ends a last line that has no line break.
  printf '\n%s\n%s\n%s\n' "$MARKER" "$SETUP_LINE" "$BIND_LINE" >>"$CONFIG_FILE"
  say "Added rex-typst to $CONFIG_FILE"
}

# Removes only the lines add_to_config writes, not ones changed since.
remove_from_config() {
  [ -f "$CONFIG_FILE" ] || return 0
  # A blank line is held back until the next line shows whether it's the one
  # that add_to_config put before the marker.
  LC_ALL=C awk -v marker="$MARKER" -v setup="$SETUP_LINE" -v bind="$BIND_LINE" '
    $0 == marker { blank = 0; next }
    blank { print ""; blank = 0 }
    $0 == "" { blank = 1; next }
    $0 != setup && $0 != bind { print }
    END { if (blank) print "" }
  ' "$CONFIG_FILE" >"$TEMP/init.lua"
  # Write into the file, in case it's a link to somewhere else.
  cat "$TEMP/init.lua" >"$CONFIG_FILE"
}

# Fails, having said why, when Rex is left without the change.
reload_rex() {
  if ! command -v rex >/dev/null; then
    say "Rex isn't on this machine's PATH. Once it is, run: rex config reload"
    return 1
  elif ! rex config reload; then
    say "Rex didn't reload. Fix any problem above, then run: rex config reload"
    return 1
  fi
}

[ -z "${REX_CONFIG:-}" ] || say "REX_CONFIG is set, so Rex may not read $CONFIG_FILE."
TEMP=$(mktemp -d)
trap 'rm -rf "$TEMP"' EXIT

case "${1:-}" in
  '')
    link_module
    add_to_config
    if reload_rex; then
      say "Done. Open a .typ file in Rex and press ctrl+space then t, or the key you've bound."
    fi ;;
  --uninstall)
    remove_from_config
    if in_config; then
      fail "$CONFIG_FILE still loads rex-typst. Remove your rex-typst lines from it, then run this again."
    fi
    remove_module
    reload_rex || true
    say "Removed rex-typst from your Rex config." ;;
  *)
    fail "unknown option $1. The only one is --uninstall." ;;
esac
