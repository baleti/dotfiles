#!/bin/sh
# Desktop dictation: host3's own mic -> ai1's GPU whisper-medium (the same
# server + model dictate-android now defaults to on the phone). Toggle:
# SUPER+CTRL+t starts recording, SUPER+CTRL+t again stops it, transcribes,
# copies the result to the clipboard, and types it into whatever window
# currently has real focus. Asked for explicitly 2026-09-20, right after
# confirming the phone flow works reliably ("insert into the current chat
# window... works... let's add transcription also to the host3 desktop").
#
# Host/port hardcoded to host3's own local proxy (10.10.0.2:8792, see
# newsdigest-android/server/server.py's /stt/transcribe) rather than any
# app's own settings -- this is a separate client with nothing to read;
# that address is already confirmed reachable directly from host3 itself.
#
# Types the text directly (wtype "$text"), NOT wl-copy + wtype ctrl+v --
# confirmed live 2026-09-20 that the paste version actually triggered
# "CTRL + escape" (this config's own htop keybind, keybinds.lua:171)
# instead of pasting. Root cause: wtype has no way to send arbitrary
# Unicode through Wayland's virtual-keyboard protocol directly, so even
# a single named key (-k v) works by dynamically remapping a spare
# keycode to that keysym and pressing THAT physical keycode -- while
# holding ctrl as a real modifier, that physical keycode collided with
# whatever keycode Escape normally occupies, and Hyprland matches binds
# by keycode, not by the keysym wtype was actually trying to send. Typing
# plain text holds no modifier down at all, so there's no keybind for a
# remapped keycode to alias -- same mechanism, but only a problem when
# combined with a modifier. ydotool (real evdev keycodes via /dev/uinput,
# no remap trick, no risk of this class of bug at all) was tried first,
# but this system's uinput kernel module isn't loaded and modprobing it
# needs sudo -- switched to plain typing instead of chasing that.
# ydotool.service is disabled again (was enabled+started, then reverted).

STATE_DIR="${XDG_RUNTIME_DIR:-/tmp}/dictate"
PIDFILE="$STATE_DIR/record.pid"
RAWFILE="$STATE_DIR/record.raw"
OUTFILE="$STATE_DIR/live.out"
RCFILE="$STATE_DIR/live.rc"
LIVE_HOST="10.176.54.16"   # ai1 /stt/live, direct (host3 reaches it; the proxy has no live route)
LIVE_PORT="8100"
HOST="10.10.0.2"
PORT="8792"
MODEL="whisper-medium-gpu"

mkdir -p "$STATE_DIR"

if [ -f "$PIDFILE" ] && kill -0 "$(cat "$PIDFILE")" 2>/dev/null; then
    # ---- stop + transcribe ----
    # dictate-live.py has been streaming 0.25s chunks to /stt/live while
    # recording (same protocol as the phone), so most of the text is already
    # transcribed; stopping only waits for the last chunk's final text.
    pid=$(cat "$PIDFILE")
    rm -f "$PIDFILE"
    pkill -TERM -P "$pid" -f dictate-live.py 2>/dev/null
    notify-send -t 4000 -r 9171 "Dictate" "Transcribing…"
    i=0
    while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 400 ]; do
        sleep 0.1
        i=$((i + 1))
    done

    text=""
    if [ "$(cat "$RCFILE" 2>/dev/null)" = "0" ]; then
        text=$(cat "$OUTFILE")
    fi
    if [ -z "$text" ] && [ -s "$RAWFILE" ]; then
        # Live route failed (or heard nothing): fall back to one-shot upload
        # of the audio that was kept on disk meanwhile.
        resp=$(curl -s -m 30 -X POST \
            -H "X-Peer-Agent: 1" -H "Content-Type: application/octet-stream" \
            --data-binary @"$RAWFILE" \
            "http://$HOST:$PORT/stt/transcribe?model=$MODEL")
        text=$(printf '%s' "$resp" | jq -r '.text // empty' 2>/dev/null)
    fi
    rm -f "$RAWFILE" "$OUTFILE" "$RCFILE"

    if [ -z "$text" ]; then
        notify-send -u critical "Dictate" "Transcription failed or heard nothing"
        exit 0
    fi

    printf '%s' "$text" | wl-copy
    wtype -- "$text"

    preview=$(printf '%s' "$text" | cut -c1-80)
    notify-send -t 4000 "Dictate" "Inserted: $preview"
else
    # ---- start recording (live-streamed, audio also kept in $RAWFILE) ----
    rm -f "$OUTFILE" "$RCFILE"
    ( "$(dirname "$0")/dictate-live.py" "$LIVE_HOST" "$LIVE_PORT" "$MODEL" "$RAWFILE" \
        >"$OUTFILE" 2>"$STATE_DIR/live.err"; echo $? >"$RCFILE" ) &
    echo $! > "$PIDFILE"
    # Stays up until dictate-live.py sees real audio and replaces it (same id):
    # a Bluetooth headset needs ~1s to switch to call mode and records
    # silence meanwhile, so anything said before then is lost.
    case "$(pactl get-default-source 2>/dev/null)" in
        bluez_*) what="headset mic" ;;
        *)       what="mic" ;;
    esac
    notify-send -t 0 -u critical -r 9171 "Dictate" "◌ Waiting for $what… don't speak yet"
fi
