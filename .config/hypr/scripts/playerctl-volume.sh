#!/usr/bin/env bash
# mod+F11/F12: volume up/down, then flashes the side OSD
# (~/.config/quickshell/osd/VolumeOsd.qml) via VolumeOsdSvc, a
# process-wide singleton every screen's OSD instance listens to; only the
# one on Hyprland's currently focused monitor actually draws (same
# mouse-follows-focus behaviour as notification cards). Monitor selection
# used to be done here (active window's monitor via hyprctl, deliberately
# avoiding "focused" because of follow_mouse=1), but that was in service of
# a per-screen IPC target that only ever reliably mapped on one output -
# see VolumeOsd.qml's history. Now the OSD picks its own monitor the same
# way notifications do, so this script no longer needs to.
#
# The phone's level goes through pixel6-mpris-bridge.py (STREAM_MUSIC on the
# phone); host3's is the default sink. See below for which one is adjusted.
set -uo pipefail

dir="${1:?usage: playerctl-volume.sh +|-}"
muted=false

# Volume follows what is actually playing, not the picked player. Multipoint
# headphones hold host3 and the phone at once:
#   host3 streaming to Bluetooth, phone not playing -> host3
#   phone playing, host3 silent                     -> phone
#   both                -> both (neither side can tell which one the headset plays)
#   neither, or host3 playing on a non-Bluetooth sink -> the picked player
local_volume() {
    if [ "$dir" = "+" ]; then
        wpctl set-volume -l 1.5 @DEFAULT_AUDIO_SINK@ 5%+
    else
        wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%-
    fi
}

sink="$(pactl get-default-sink 2>/dev/null)"
host_streaming=false
LC_ALL=C pactl list short sinks 2>/dev/null |
    awk -F'\t' -v s="$sink" '$2 == s && $NF == "RUNNING" { f = 1 } END { exit !f }' &&
    host_streaming=true
# Cached by the bridge (<= 4s old), so no round trip to the phone.
phone_playing=false
[ "$(playerctl -p pixel6 status 2>/dev/null)" = "Playing" ] && phone_playing=true

to_phone=false
to_local=false
case "$host_streaming,$phone_playing,$sink" in
    true,true,bluez_output.*) to_phone=true; to_local=true ;;
    true,false,bluez_output.*) to_local=true ;;
    false,true,*) to_phone=true ;;
    *) if [ "$(cat "$HOME/.config/playerctl-current" 2>/dev/null)" = "pixel6" ]; then
           to_phone=true
       else
           to_local=true
       fi ;;
esac

$to_local && local_volume

if $to_phone; then
    # Not `playerctl volume 0.05+`: that reads then writes an absolute level,
    # so quick presses over a slow WireGuard link overwrote each other.
    # AdjustVolume is atomic and returns at once with the new level.
    frac="$(busctl --user call org.mpris.MediaPlayer2.pixel6 /org/mpris/MediaPlayer2 \
        local.Pixel6Bridge AdjustVolume d -- "${dir}0.05" 2>/dev/null | awk '{print $2}')"
    case "$frac" in -*) exit 0 ;; esac
else
    out="$(wpctl get-volume @DEFAULT_AUDIO_SINK@)"
    frac="$(printf '%s' "$out" | awk '{print $2}')"
    case "$out" in *MUTED*) muted=true ;; esac
fi

[ -z "${frac:-}" ] && exit 0
percent=$(awk -v f="$frac" 'BEGIN { printf "%d", f * 100 + 0.5 }')

qs ipc call volume-osd display "$percent" "$muted"
