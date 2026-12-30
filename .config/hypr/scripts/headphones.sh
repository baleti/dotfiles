#!/usr/bin/env bash
# Connect the Bluetooth headphones named in ~/.config/hypr/bluetooth-headphones.conf
# (HEADPHONES_ID=<MAC>) to this host or to the phone (PHONE_HOST).
# usage: headphones.sh connect|connect-phone
#
#   connect        this host connects them
#   connect-phone  the phone connects them
#
# Neither disconnects the other device: the headphones hold two connections at
# once (multipoint, "Dual Connections" in the Soundcore app, must be on).
# Only the adb `shell` user may connect/disconnect a single Bluetooth device
# on Android, so this host drives adb; the Companion app on the phone
# (:8788) only lends out Wireless debugging for the duration ("dance"):
#   POST /adb/enable  -> turns Wireless debugging on if it was off, returns port
#   ...adb: run phone-bt/BtDisconnect <MAC> connect as shell...
#   POST /adb/release -> turns it back off, only if /adb/enable turned it on
set -uo pipefail

dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
conf="${XDG_CONFIG_HOME:-$HOME/.config}/hypr/bluetooth-headphones.conf"
action="${1:?usage: headphones.sh connect|connect-phone}"

# shellcheck disable=SC1090
[ -r "$conf" ] && . "$conf"
# shellcheck disable=SC1090
[ -r "${conf%.conf}.local.conf" ] && . "${conf%.conf}.local.conf"
if [ -z "${HEADPHONES_ID:-}" ]; then
    notify-send -u critical "Headphones" "HEADPHONES_ID not set in ${conf%.conf}.local.conf"
    exit 1
fi

case "$action" in
    connect|connect-phone) ;;
    *) echo "usage: headphones.sh connect|connect-phone" >&2; exit 2 ;;
esac

# adb may start its background server from inside the locked section; every adb
# call below closes the lock fd (9>&-) so the server can't inherit it and hold
# the lock forever.
peer() { curl -sf -m "$1" -X POST -H 'X-Peer-Agent: 1' "http://$PHONE_HOST:8788$2"; }

# usage: phone_do disconnect|connect   (what the PHONE should do with the headphones)
phone_do() {
    local op="$1" port serial out
    [ -n "${PHONE_HOST:-}" ] && command -v adb >/dev/null || return 1

    exec 9>"${XDG_RUNTIME_DIR:-/tmp}/headphones-phone.lock"
    flock -w 30 9 || return 1

    port="$(peer 15 /adb/enable)" || return 1     # unreachable / app down: skip
    # Always give Wireless debugging back, however the rest goes.
    trap 'peer 5 /adb/release >/dev/null 2>&1' RETURN

    # adb prints "failed to connect" for a rejected TLS handshake (key no longer
    # trusted) but ALSO when adbd's listener isn't up yet or the port went stale
    # after the toggle. Retry, re-reading the port each time, and only blame the
    # key if it still fails after ~6 s of retries.
    local try
    for try in 1 2 3 4; do
        [[ "$port" =~ ^[0-9]+$ ]] || return 1
        serial="$PHONE_HOST:$port"
        out="$(timeout 8 adb connect "$serial" 2>&1 9>&-)"
        grep -q '^\(already \)\?connected' <<<"$out" && break
        sleep 1.5
        port="$(peer 15 /adb/enable)" || return 1
    done
    if ! grep -q '^\(already \)\?connected' <<<"$out"; then
        if grep -q '^failed to connect' <<<"$out"; then
            notify-send -u critical -t 0 "Headphones: phone needs re-pairing" \
"The phone no longer trusts this computer's adb key, so it can't be told to connect the headphones. They still connect to this computer.
Fix: on the phone open Settings > Developer options > Wireless debugging > 'Pair device with pairing code', then run here:
adb pair $PHONE_HOST:<pair port> <code>"
        fi
        return 1
    fi
    timeout 10 adb -s "$serial" push "$dir/phone-bt/btdisc.dex" /data/local/tmp/btdisc.dex >/dev/null 2>&1 9>&- || return 1
    timeout 15 adb -s "$serial" shell "CLASSPATH=/data/local/tmp/btdisc.dex app_process /system/bin BtDisconnect $HEADPHONES_ID $op" 2>/dev/null 9>&- | grep -E "^$op -> (0|true)" >/dev/null   # 0 = BluetoothStatusCodes.SUCCESS
}

if [ "$action" = connect ]; then
    # Already connected is fine: bluetoothctl reports success again.
    # bluetoothctl colours its output even when piped; strip the ANSI escapes.
    out="$(timeout 15 bluetoothctl connect "$HEADPHONES_ID" 2>&1 | sed 's/\x1b\[[0-9;]*m//g')"
    if ! grep -q "successful" <<<"$out"; then
        notify-send -u critical "Headphones: connect failed" "$(grep -m1 -i 'fail' <<<"$out" || tail -n1 <<<"$out")"
        exit 1
    fi
    notify-send -t 2500 "Headphones" "Connected to this computer"
else
    if ! phone_do connect; then
        notify-send -u critical "Headphones: phone connect failed" "Phone unreachable, or it refused to connect. This computer's connection is unchanged."
        exit 1
    fi
    notify-send -t 2500 "Headphones" "Phone asked to connect"
fi

# Follow the headphones with the playerctl target (what ALT+CTRL+SHIFT+m picks):
# connecting the phone selects pixel6 (remembering the host3 player it replaces);
# connecting here restores that host3 player.
player_file="$HOME/.config/playerctl-current"
last_local="$HOME/.config/playerctl-last-local"
cur="$(cat "$player_file" 2>/dev/null)"
if [ "$action" = connect-phone ]; then
    [ -n "$cur" ] && [ "$cur" != pixel6 ] && printf '%s\n' "$cur" > "$last_local"
    printf 'pixel6\n' > "$player_file"
elif [ "$cur" = pixel6 ] && [ -s "$last_local" ]; then
    cp "$last_local" "$player_file"
fi
exit 0
