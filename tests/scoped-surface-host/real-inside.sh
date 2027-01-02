#!/usr/bin/env bash
set -euo pipefail
export XDG_RUNTIME_DIR=/tmp/run
export GDK_BACKEND=wayland
export WEBKIT_DISABLE_DMABUF_RENDERER=1
export WEBKIT_DMABUF_RENDERER_FORCE_SHM=1
export LD_LIBRARY_PATH=/usr/lib:/usr/lib/x86_64-linux-gnu
mkdir -m700 -p "$XDG_RUNTIME_DIR" /tmp/user
printf 'output * mode 1280x900\nxwayland disable\ndefault_border none\n' >/tmp/sway.conf
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c /tmp/sway.conf >/tmp/sway.log 2>&1 &
sway=$!
cleanup() { kill "$sway" 2>/dev/null || true; wait "$sway" 2>/dev/null || true; }
trap cleanup EXIT
export WAYLAND_DISPLAY=wayland-1
for _ in {1..100}; do [[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]] && break; sleep .1; done
[[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]] || { cat /tmp/sway.log >&2; exit 1; }
node /probe/real-driver.mjs
