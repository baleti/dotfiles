#!/usr/bin/env bash
# Records the last player to start or pause, however that happened (keys,
# phone, headset button, app), for playerctl-active.sh to resume.
# Event-driven: sleeps on playerctl --follow. Run by playerctl-last-active.service.
set -uo pipefail

last_file="${XDG_RUNTIME_DIR:-/tmp}/playerctl-last-active"
declare -A seen=()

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
