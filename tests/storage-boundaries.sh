#!/usr/bin/env bash
# Run the real CLI against kernel-enforced limits in a private Linux mount
# namespace. The input is a disposable, report-free Atlas fixture.
set -euo pipefail
daemon=$(realpath "$1")
archive=$(realpath "$2")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp" ORQELLA_HOME="$tmp/hub"
store="$ORQELLA_HOME/data/shell"
generations="$store/generations"
shell() { "$daemon" shell "$@"; }
review() {
  shell install "$archive" --activate 2>"$tmp/review" |
    jq -er 'select(.installed == false and .manifest.connect_report == null) | .digest'
}
reject() {
  local reason=$1
  shift
  cp "$store/registry-v2.json" "$tmp/before"
  if bwrap --unshare-all --clearenv --die-with-parent \
    --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib64 /lib64 \
    --dev /dev --proc /proc --tmpfs /tmp --ro-bind /etc/hosts /etc/hosts \
    --ro-bind "$daemon" /daemon --ro-bind "$archive" /atlas.tar.gz \
    --bind "$ORQELLA_HOME" /hub "$@" /hub/data/shell/generations \
    --setenv HOME /tmp --setenv ORQELLA_HOME /hub --setenv PATH /usr/bin \
    --chdir /tmp /daemon shell install /atlas.tar.gz --activate --approve "$digest" \
    > "$tmp/result" 2>&1; then
    echo "Unexpectedly installed on $reason" >&2
    exit 1
  fi
  grep -F "$reason" "$tmp/result" || { cat "$tmp/result" >&2; exit 1; }
  cmp "$tmp/before" "$store/registry-v2.json"
}
shell reset >/dev/null
mkdir -p "$generations"
digest=$(review)
reject 'os error 28' --size 4096 --tmpfs
shell list | jq -e '.default == "embedded" and .products == []' >/dev/null
shell install "$archive" --activate --approve "$digest" | jq -e .installed >/dev/null
digest=$(review)
find "$generations" -type f -exec sha256sum {} + > "$tmp/files"
reject 'os error 30' --ro-bind "$generations"
sha256sum --quiet -c "$tmp/files"
shell list | jq -e '.default == .products[0].key and (.products | length == 1)' >/dev/null
echo "Full store and read-only generation checks passed"
