#!/usr/bin/env bash
# Usage: shot.sh <out.png> <seconds> [env...] — runs the GTK app under Xvfb and captures the screen.
set -e
OUT=$1; WAIT=$2; shift 2
export HOME=${FAKEHOME:-/tmp/claude-0/fakehome}
export GSK_RENDERER=cairo GTK_A11Y=none NO_AT_BRIDGE=1
Xvfb :99 -screen 0 1366x880x24 >/dev/null 2>&1 &
XP=$!
sleep 1
export DISPLAY=:99
env "$@" dbus-run-session -- ./target/debug/deduper-gtk >/tmp/claude-0/gtk.log 2>&1 &
AP=$!
sleep "$WAIT"
import -window root "$OUT"
kill $AP 2>/dev/null || true; sleep 0.3; kill $XP 2>/dev/null || true
wait 2>/dev/null || true
