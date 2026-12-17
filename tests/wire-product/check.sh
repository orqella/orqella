#!/usr/bin/env bash
# Linux: build the independent parent as an installed product. The only
# shared source is the public sample broker, not the kit's runtime.
# Usage: bash tests/wire-product/check.sh DAEMON EXTRACTED_KIT NODE_MODULES
set -euo pipefail
daemon=$(realpath "$1")
kit=$(realpath "$2")
dependencies=$(realpath "$3")
fixture=$(realpath "$(dirname "$0")")
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage"/{src/web,runner/conformance,runner/contracts,out}
cp "$fixture/shell.json" "$stage/src/"
cp "$fixture/web/"{index.html,start.js} "$kit/conformance/probe/isolated.js" "$stage/src/web/"
cp "$kit/package.json" "$stage/runner/"
cp "$kit/contracts/"{operations,protocols}.json "$stage/runner/contracts/"
cp "$kit/conformance/"{boundaries,connect,fleet,fixture-owner,matrix,run,traffic}.mjs "$stage/runner/conformance/"

sandbox=(bwrap --unshare-all --clearenv --ro-bind /usr /usr --symlink usr/bin /bin
  --symlink usr/lib /lib --symlink usr/lib64 /lib64 --dev /dev --proc /proc
  --tmpfs /tmp --dir /tmp/user --setenv HOME /tmp/user --setenv PATH /usr/bin
  --setenv LANG C.UTF-8 --ro-bind "$daemon" /daemon)
"${sandbox[@]}" --ro-bind "$stage/src" /src --bind "$stage/out" /out \
  --setenv ORQELLA_HOME /tmp/home --chdir /tmp /bin/bash -eu -c '
    /daemon shell pack /src --output /out >/dev/null
    /daemon shell pack /src --output /tmp/second >/dev/null
    cmp /out/*.tar.gz /tmp/second/*.tar.gz
  '

# Run the actual distribution's checks with no source directory or checkout.
# Only the installed archive supplies dashboard assets.
"${sandbox[@]}" --ro-bind /etc/fonts /etc/fonts --ro-bind /etc/hosts /etc/hosts \
  --ro-bind "$stage/out" /out --ro-bind "$stage/runner" /runner \
  --ro-bind "$dependencies" /node_modules --setenv CHROMIUM_PATH /usr/bin/chromium \
  --chdir /runner /bin/bash -eu -c '
    set -- /out/*.tar.gz
    test "$#" = 1
    bundle=$1
    tar -xzf "$bundle" --no-same-owner -C /tmp
    node conformance/boundaries.mjs product /tmp/web >&2
    rm -r /tmp/web /tmp/manifest.json
    for client in browser desktop android ios; do
      args=()
      if [[ $client != browser ]]; then args+=("--simulate=$client"); fi
      node conformance/run.mjs /daemon "$bundle" core,modules,remote "${args[@]}" > /tmp/result || {
        cat /tmp/result >&2
        exit 1
      }
      cat /tmp/result >> /tmp/runs
    done
    node conformance/matrix.mjs /daemon "$bundle" /tmp/runs
  '
