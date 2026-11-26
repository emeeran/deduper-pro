#!/usr/bin/env bash
# Runs a command inside a private Xvfb + D-Bus session with the accessibility bus available.
set -e
DISP=:${XDISPLAY:-97}
Xvfb $DISP -screen 0 1366x880x24 >/dev/null 2>&1 & XP=$!
trap 'kill $XP 2>/dev/null || true' EXIT
sleep 1
export DISPLAY=$DISP GSK_RENDERER=cairo
dbus-run-session -- bash -c "$*"
