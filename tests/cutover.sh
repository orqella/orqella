#!/usr/bin/env bash
# Linux, offline. Supply the last pre-cutover release and the proposed build.
set -euo pipefail
cd "$(dirname "$0")/.."
previous=$(realpath "${1:?expected v0.20.0 binary}")
candidate=$(realpath "${2:?expected candidate binary}")
official=$(realpath "${3:?expected packaged official dashboard}")
atlas=$(realpath "${4:?expected packaged Atlas dashboard}")
exec bwrap --unshare-all --clearenv --die-with-parent \
  --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib \
  --symlink usr/lib64 /lib64 --ro-bind /etc/hosts /etc/hosts \
  --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/user \
  --ro-bind "$(realpath "$(command -v node)")" /node \
  --ro-bind "$PWD/shell-kit/conformance" /shell-kit/conformance \
  --ro-bind "$PWD/tests/cutover.mjs" /tests/cutover.mjs \
  --ro-bind "$previous" /previous --ro-bind "$candidate" /candidate \
  --ro-bind "$official" /official.tar.gz --ro-bind "$atlas" /atlas.tar.gz \
  --setenv PATH /usr/bin --setenv HOME /tmp/user --setenv LANG C.UTF-8 \
  --setenv ORQELLA_TEST_DAEMON /tmp/current \
  --chdir /tmp /node --test /tests/cutover.mjs
