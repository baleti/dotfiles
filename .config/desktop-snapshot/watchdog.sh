#!/bin/sh
# Keeps desktop-snapshot.service alive. A restore script stops it on purpose
# (and normally restarts it); on 2026-11-22 that stop was never undone and no
# snapshots were taken for three weeks. Runs from desktop-snapshot-watchdog.timer.
if pgrep -f 'restore_desktop_session.py|restore_plan.py' >/dev/null; then exit 0; fi
if ! systemctl --user is-active --quiet desktop-snapshot.service; then
	systemctl --user start desktop-snapshot.service
	notify-send -u normal "desktop-snapshot was stopped" "watchdog restarted it" 2>/dev/null
	exit 0
fi
# alive but not even touching latest.json (it touches it every cycle) -> wedged
f="$HOME/.local/share/desktop-snapshot/latest.json"
age=$(( $(date +%s) - $(stat -c %Y "$f" 2>/dev/null || echo 0) ))
if [ "$age" -gt 1800 ] && [ "$(systemctl --user show desktop-snapshot.service -p ActiveEnterTimestampMonotonic --value)" != "" ]; then
	up=$(( $(cut -d. -f1 /proc/uptime) ))
	[ "$up" -gt 1800 ] && systemctl --user restart desktop-snapshot.service && notify-send -u normal "desktop-snapshot was stale ${age}s" "watchdog restarted it" 2>/dev/null
fi
