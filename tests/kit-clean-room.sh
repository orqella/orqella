#!/usr/bin/env bash
# Linux: only system tools, browser dependencies and staged public artifacts
# are mounted. No checkout, inherited environment, user home or external NIC.
set -euo pipefail
daemon=$(realpath "$1")
kit=$(realpath "$2")
dependencies=$(realpath "$3")
test -x "$daemon"
test -f "$kit/contracts/operations.json"
test -f "$dependencies/playwright/index.mjs"
exec bwrap --unshare-all --clearenv \
  --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib \
  --symlink usr/lib64 /lib64 --ro-bind /etc/fonts /etc/fonts --ro-bind /etc/hosts /etc/hosts \
  --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/user \
  --ro-bind "$kit" /kit --ro-bind "$daemon" /bin-orqella --ro-bind "$dependencies" /node_modules \
  --setenv PATH /usr/bin --setenv HOME /tmp/user --setenv LANG C.UTF-8 \
  --setenv ORQELLA_TEST_DAEMON /bin-orqella --setenv CHROMIUM_PATH /usr/bin/chromium \
  --chdir /kit /bin/bash -eu -c '
    node --test --test-concurrency=1 conformance/{atlas,reader,wire,runner}.test.mjs
    ORQELLA=/bin-orqella sh examples/atlas/build.sh . /tmp/atlas >/dev/null
    ORQELLA=/bin-orqella sh examples/atlas/check.sh . /tmp/atlas/dist/*.tar.gz
  '
