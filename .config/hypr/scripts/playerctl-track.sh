#!/usr/bin/env bash
# mod+ctrl+x/z: next/previous track on the player that is actually playing.
# The picked player (~/.config/playerctl-current) wins when it is playing too,
# or when nothing is playing. usage: playerctl-track.sh next|previous
set -uo pipefail

case "${1:-}" in next|previous) ;; *) echo "usage: playerctl-track.sh next|previous" >&2; exit 2 ;; esac

picked="$(cat "$HOME/.config/playerctl-current" 2>/dev/null)"
target="$picked"
if [ -z "$picked" ] || [ "$(playerctl -p "$picked" status 2>/dev/null)" != "Playing" ]; then
    while IFS= read -r p; do
        if [ "$(playerctl -p "$p" status 2>/dev/null)" = "Playing" ]; then
            target="$p"
            break
        fi
    done < <(playerctl -l 2>/dev/null)
fi
[ -n "$target" ] && exec playerctl -p "$target" "$1"
