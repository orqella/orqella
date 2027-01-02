#!/usr/bin/env bash
# Disposable real WebKit/Sway probe for the trusted scoped Surface Host.
# Usage: ORQELLA_TEST_SYSROOT=/path/to/webkit/sysroot tests/scoped-surface-host/run.sh [OUTPUT_DIR]
set -euo pipefail
here=$(realpath "$(dirname "$0")")
repo=$(realpath "$here/../..")
sysroot=${ORQELLA_TEST_SYSROOT:?Set ORQELLA_TEST_SYSROOT to the unpacked WebKitGTK/GTK development sysroot}
out=${1:-/tmp/opencode/scoped-surface-host-artifacts}
mkdir -p "$out"
PKG_CONFIG_PATH="$sysroot/usr/lib/pkgconfig" gcc -O2 -Wall -Wextra \
  -o "$out/probe-multi" "$here/probe.c" \
  $(PKG_CONFIG_PATH="$sysroot/usr/lib/pkgconfig" pkg-config --cflags --libs webkit2gtk-4.1)
rm -rf "$out/results" "$out/profiles"
timeout 300 bwrap --die-with-parent --unshare-all --clearenv \
  --overlay-src "$sysroot/usr" --overlay-src /usr --ro-overlay /usr \
  --symlink usr/lib /lib --symlink usr/lib64 /lib64 --symlink usr/bin /bin \
  --ro-bind /etc/hosts /etc/hosts --ro-bind /etc/passwd /etc/passwd --ro-bind /etc/group /etc/group \
  --ro-bind /etc/fonts /etc/fonts --ro-bind /etc/machine-id /etc/machine-id --ro-bind /etc/nsswitch.conf /etc/nsswitch.conf \
  --ro-bind /etc/dbus-1 /etc/dbus-1 --ro-bind /var/cache/fontconfig /var/cache/fontconfig \
  --tmpfs /tmp --dir /tmp/user --tmpfs /run --dev /dev --proc /proc \
  --ro-bind "$here" /probe --ro-bind "$repo" /core --bind "$out" /test-artifacts \
  --setenv PATH /usr/bin --setenv HOME /tmp/user --setenv LANG C.UTF-8 --setenv PROBE_REPO /core --chdir /tmp \
  ${PROBE_ONLY:+--setenv PROBE_ONLY "$PROBE_ONLY"} \
  dbus-run-session -- bash /probe/inside.sh
