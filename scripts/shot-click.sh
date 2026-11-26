#!/usr/bin/env bash
# Like shot.sh but performs xdotool clicks ("x,y" args after --) before capturing.
set -e
OUT=$1; WAIT=$2; shift 2
ENVS=(); while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do ENVS+=("$1"); shift; done; shift || true
export HOME=${FAKEHOME:-/tmp/claude-0/fakehome}
export GSK_RENDERER=cairo GTK_A11Y=none NO_AT_BRIDGE=1
Xvfb :99 -screen 0 1366x880x24 >/dev/null 2>&1 & XP=$!
sleep 1; export DISPLAY=:99
env "${ENVS[@]}" dbus-run-session -- ./target/debug/deduper-gtk >/tmp/claude-0/gtk.log 2>&1 & AP=$!
sleep "$WAIT"
for c in "$@"; do
  if [[ "$c" == sleep* ]]; then sleep "${c#sleep}"; continue; fi
  if [[ "$c" == shot:* ]]; then import -window root "${c#shot:}"; continue; fi
  xdotool mousemove ${c%,*} ${c#*,} click 1; sleep 0.8
done
import -window root "$OUT"
kill $AP 2>/dev/null || true; sleep 0.3; kill $XP 2>/dev/null || true; wait 2>/dev/null || true
