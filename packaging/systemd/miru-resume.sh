#!/bin/bash
# Staged for /usr/lib/systemd/system-sleep/miru-prewarm
# Pre-warms /dev/video0 on kernel resume so camera sensor initialization
# overlaps with display modeset. Strictly non-blocking/timeout-bounded so
# suspend/resume never hangs; mirud fails closed if locked != true.

set -u

PHASE="${1:-}"
BIN="${MIRU_BIN:-/usr/bin/miru}"
CFG="${MIRU_CONFIG:-/etc/miru/config.toml}"

if [[ "$PHASE" == "post" ]] && [[ -x "$BIN" ]]; then
  timeout 0.5 "$BIN" --config "$CFG" prewarm --reason resume >/dev/null 2>&1 &
fi

exit 0
