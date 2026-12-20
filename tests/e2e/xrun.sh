#!/usr/bin/env bash
# Runs a command inside a private Xvfb + D-Bus session with the accessibility bus available.
set -e
DISP=:${XDISPLAY:-97}
Xvfb $DISP -screen 0 1366x880x24 >/dev/null 2>&1 & XP=$!
trap 'kill $XP 2>/dev/null || true' EXIT
sleep 1
# Only the private display: on a Wayland desktop GTK would otherwise open the app there.
unset WAYLAND_DISPLAY
export DISPLAY=$DISP GDK_BACKEND=x11 GSK_RENDERER=cairo
# GTK's own file dialogs: a desktop portal, where one is installed, cannot show them on this display.
export GDK_DEBUG=no-portals
# A runtime folder and home of its own, so services started on the private bus (a keyring, for
# one) cannot reach the desktop session's daemons or the user's files; no gvfs (it starts network
# discovery), as on CI.
RUNTIME=$(mktemp -d)
trap 'kill $XP 2>/dev/null || true; rm -rf "$RUNTIME"' EXIT
mkdir -p "$RUNTIME/home"
export XDG_RUNTIME_DIR=$RUNTIME HOME=$RUNTIME/home GIO_USE_VFS=local
unset XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME
dbus-run-session -- bash -c "$*"
