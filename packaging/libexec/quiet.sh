#!/usr/bin/env bash
# When is this computer quiet, and is it on mains power? The one place that decides: watch.sh sources it, and automatic
# updates run it. Run by itself it answers with its exit status: 0 quiet and plugged in, 3 on battery, 4 busy.
# (pressure stall info: the share of the last 10 s anything waited)
psi="${HESTIA_PSI_DIR:-/proc/pressure}"; power="${HESTIA_POWER_DIR:-/sys/class/power_supply}"
pressed() { awk -v max="$2" '/^some/ {split($2,a,"="); exit !(a[2] > max)}' "$psi/$1" 2>/dev/null; }
computer_busy() { pressed cpu 25 || pressed io 25; }
on_battery() { local ac on=1; for ac in "$power"/A*/online; do [ -r "$ac" ] && on=$(cat "$ac"); done; [ "$on" = 0 ]; }
battery_low() { local cap; cap=$(cat "$power"/BAT*/capacity 2>/dev/null | head -1); on_battery && [ "${cap:-100}" -lt 25 ]; }

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  if on_battery; then exit 3; fi
  if computer_busy; then exit 4; fi
  exit 0
fi
