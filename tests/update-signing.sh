#!/usr/bin/env bash
# Real, disposable minisign key. No network or installation.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
unset MINISIGN_PASSWORD MINISIGN_SECRET_KEY
export ARCHIVE_DIR="$tmp" ORQELLA_UPDATE_PUBLIC_KEY="$tmp/test.pub"
export VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
export COMMIT="$(git rev-parse HEAD)"
minisign -G -W -s "$tmp/test.key" -p "$tmp/test.pub" >/dev/null
for suffix in linux-x86_64.tar.gz macos-x86_64.tar.gz macos-arm64.tar.gz windows-x86_64.zip; do
  printf '%s\n' "$suffix" > "$tmp/orqella-$VERSION-$suffix"
done
scripts/release-sign.sh "$tmp/test.key"
scripts/release-verify.sh
printf 'changed\n' >> "$tmp/orqella-$VERSION-windows-x86_64.zip"
if scripts/release-verify.sh >"$tmp/result" 2>&1; then
  echo "replaced archive passed signed update verification" >&2
  exit 1
fi
grep -q "archive hashes do not match" "$tmp/result"
