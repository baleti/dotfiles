#!/bin/sh
# Checks LinkedIn (job-search leads) every ~2-3 days.
# Fired daily by cron; self-gates on a local timestamp so it only actually
# runs every 60+ hours, rather than fighting cron's day-of-month arithmetic.
set -eu

WORKDIR="$HOME/.local/share/architect-job-search"
STAMP="$WORKDIR/state/last_run"
MIN_GAP_SECONDS=$((60 * 60 * 60))  # 60 hours

mkdir -p "$WORKDIR/state"

# Weekdays only (1=Mon ... 7=Sun) - no weekend digests or applications.
dow=$(date +%u)
if [ "$dow" -ge 6 ]; then
  exit 0
fi

now=$(date +%s)
if [ -f "$STAMP" ]; then
  last=$(cat "$STAMP")
  elapsed=$((now - last))
  if [ "$elapsed" -lt "$MIN_GAP_SECONDS" ]; then
    exit 0
  fi
fi

echo "$now" > "$STAMP"
cd "$WORKDIR"
/usr/bin/node check-all-leads.js
