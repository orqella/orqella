#!/usr/bin/env bash
# Real disposable Core daemon + real scoped-page cookie/revision enforcement.
# Usage: ORQELLA_TEST_SYSROOT=... ORQELLA_DAEMON_BIN=... tests/scoped-surface-host/run-real.sh [OUTPUT_DIR]
set -euo pipefail
here=$(realpath "$(dirname "$0")")
repo=$(realpath "$here/../..")
sysroot=${ORQELLA_TEST_SYSROOT:?Set ORQELLA_TEST_SYSROOT to the unpacked WebKitGTK/GTK development sysroot}
daemon=$(realpath "${ORQELLA_DAEMON_BIN:-/tmp/opencode/platform-demulsification-target/debug/orqella}")
out=${1:-/tmp/opencode/scoped-surface-host-real}
mkdir -p "$out"
PKG_CONFIG_PATH="$sysroot/usr/lib/pkgconfig" gcc -O2 -Wall -Wextra \
  -o "$out/probe-multi" "$here/probe.c" \
  $(PKG_CONFIG_PATH="$sysroot/usr/lib/pkgconfig" pkg-config --cflags --libs webkit2gtk-4.1)
rm -rf "$out/results" "$out/profiles" "$out/real-hub" "$out/real-user" "$out/real-module"
timeout 300 bwrap --die-with-parent --unshare-all --clearenv \
  --overlay-src "$sysroot/usr" --overlay-src /usr --ro-overlay /usr \
  --symlink usr/lib /lib --symlink usr/lib64 /lib64 --symlink usr/bin /bin \
  --ro-bind /etc/hosts /etc/hosts --ro-bind /etc/passwd /etc/passwd --ro-bind /etc/group /etc/group \
  --ro-bind /etc/fonts /etc/fonts --ro-bind /etc/machine-id /etc/machine-id --ro-bind /etc/nsswitch.conf /etc/nsswitch.conf \
  --ro-bind /etc/dbus-1 /etc/dbus-1 --ro-bind /var/cache/fontconfig /var/cache/fontconfig \
  --tmpfs /tmp --dir /tmp/user --tmpfs /run --dev /dev --proc /proc \
  --ro-bind "$here" /probe --ro-bind "$repo" /core --ro-bind "$daemon" /orqella --bind "$out" /test-artifacts \
  --setenv PATH /usr/bin --setenv HOME /tmp/user --setenv LANG C.UTF-8 \
  --setenv PROBE_REPO /core --setenv ORQELLA_DAEMON /orqella --chdir /tmp \
  dbus-run-session -- bash /probe/real-inside.sh
