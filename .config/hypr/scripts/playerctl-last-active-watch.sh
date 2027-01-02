#!/usr/bin/env bash
# Records the last player to start or pause, however that happened (keys,
# phone, headset button, app), for playerctl-active.sh to resume.
# Event-driven: sleeps on playerctl --follow. Run by playerctl-last-active.service.
set -uo pipefail

last_file="${XDG_RUNTIME_DIR:-/tmp}/playerctl-last-active"
declare -A seen=()

# --follow prints only one player at startup, so read every state first; else
# the pause of a player that was already playing goes unnoticed.
while IFS= read -r p; do
    [ -n "$p" ] || continue
    seen[$p]="$(playerctl -p "$p" status 2>/dev/null)"
    [ "${seen[$p]}" = Playing ] && printf '%s\n' "$p" >"$last_file"
done < <(playerctl -l 2>/dev/null)

while read -r player status; do
    [ -n "$player" ] && [ -n "$status" ] || continue
    prev="${seen[$player]:-}"
    [ "$status" = "$prev" ] && continue
    seen[$player]="$status"
    # Playing->Stopped is ignored: it is also what an unreachable phone looks like.
    if [ "$status" = Playing ] || { [ "$status" = Paused ] && [ "$prev" = Playing ]; }; then
        printf '%s\n' "$player" >"$last_file"
    fi
done < <(exec playerctl --all-players --follow status --format '{{playerInstance}} {{status}}' 2>/dev/null)
exit 1  # follow ended: let systemd restart it
