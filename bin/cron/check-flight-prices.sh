#!/bin/sh
# Wrapper invoked by check-flight-prices.timer (systemd --user).
set -eu
exec /home/user1/.local/share/flight-price-tracker/track.sh
