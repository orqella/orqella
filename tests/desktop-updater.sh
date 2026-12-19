#!/usr/bin/env bash
set -euo pipefail
TEST_INSTALLER=$(realpath "${1:?expected a Desktop installer}")
export TEST_INSTALLER
cd "$(dirname "$0")/../client"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
version=$(jq -er .version desktop/src-tauri/tauri.conf.json)
minisign -G -W -s "$tmp/key" -p "$tmp/pub" >/dev/null
minisign -S -s "$tmp/key" -m "$TEST_INSTALLER" -x "$tmp/proof" \
  -t $'timestamp:100\tfile:Orqella Desktop\tversion:'"$version"
test "$(wc -c < "$tmp/proof")" -gt 10000
TEST_SIGNATURE=$(base64 -w0 "$tmp/proof")
TEST_PUBLISHER=$(base64 -w0 "$tmp/pub")
export TEST_SIGNATURE TEST_PUBLISHER
cargo test --locked -p orqella-desktop --test updater -- --ignored
