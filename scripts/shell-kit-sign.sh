#!/usr/bin/env bash
# Sign only the canonical checksum of a locally built, versioned kit.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
version=${1:?expected kit version}
cd "${2:?expected archive directory}"
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || exit 1
archive="orqella-shell-kit-$version.tar.gz"
checksum="$archive.sha256"
[[ -f $archive && ! -L $archive && -f $checksum && ! -L $checksum ]]
[[ ! -e $checksum.minisig && ! -L $checksum.minisig ]]
sha256sum "$archive" | cmp - "$checksum"

key=${MINISIGN_SECRET_KEY:-}
if [[ -n ${MINISIGN_PRIVATE_KEY:-} ]]; then
  [[ -z $key ]] || exit 1
  umask 077
  key=$(mktemp)
  trap 'rm -f "$key"' EXIT
  if [[ $MINISIGN_PRIVATE_KEY == 'untrusted comment:'* ]]; then
    printf '%s\n' "$MINISIGN_PRIVATE_KEY" > "$key"
  else
    printf '%s' "$MINISIGN_PRIVATE_KEY" | base64 -d > "$key"
  fi
  unset MINISIGN_PRIVATE_KEY
fi
comment="Orqella Shell Kit $version"
: "${key:?set MINISIGN_SECRET_KEY to a key path or configure MINISIGN_PRIVATE_KEY in CI}"
if [[ -n ${MINISIGN_PASSWORD:-} ]]; then
  python3 "$root/scripts/minisign-sign.py" "$key" "$checksum" "$comment"
else
  minisign -S -s "$key" -m "$checksum" -x "$checksum.minisig" -t "$comment"
fi
[[ $(sed -n '2p' "$root/release/orqella-update.pub") =~ ^U0[wxyz][A-Za-z0-9+/]{53}$ ]] || { echo "expected a Minisign 2 SLH-DSA key" >&2; exit 1; }
minisign -VHm "$checksum" -x "$checksum.minisig" -p "$root/release/orqella-update.pub"
sha256sum "$archive" | cmp - "$checksum"
