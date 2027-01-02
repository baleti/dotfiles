#!/usr/bin/env bash
# Run a playerctl command on the player that is actually playing.
# usage: playerctl-active.sh next|previous|play-pause|position 5+|...
#
# Target, first match wins:
#   1. the picked player (~/.config/playerctl-current), if playing
#   2. any other playing player
#   3. nothing playing: the last player to play, however it was paused (kept by
#      playerctl-last-active-watch.sh) - unless the picker was used since
#   4. the picked player
set -uo pipefail

[ $# -ge 1 ] || { echo "usage: playerctl-active.sh <playerctl command...>" >&2; exit 2; }

picked_file="$HOME/.config/playerctl-current"
last_file="${XDG_RUNTIME_DIR:-/tmp}/playerctl-last-active"
picked="$(cat "$picked_file" 2>/dev/null)"
playing() { [ "$(playerctl -p "$1" status 2>/dev/null)" = "Playing" ]; }

players="$(playerctl -l 2>/dev/null)"
target=""
if [ -n "$picked" ] && playing "$picked"; then
    target="$picked"
else
    while IFS= read -r p; do
        if [ -n "$p" ] && playing "$p"; then target="$p"; break; fi
    done <<<"$players"
fi

if [ -n "$target" ]; then
    printf '%s\n' "$target" >"$last_file"
else
    target="$picked"
    last="$(cat "$last_file" 2>/dev/null)"
    if [ -n "$last" ] && [ ! "$picked_file" -nt "$last_file" ] && grep -qxF -- "$last" <<<"$players"; then
        target="$last"
    fi
fi
[ -n "$target" ] && exec playerctl -p "$target" "$@"
