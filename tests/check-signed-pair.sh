#!/usr/bin/env bash
# Use disposable publishers on loopback; production trust is never modified.
set -euo pipefail
test "$#" = 2
pair=$(mktemp -d)
trap 'rm -rf "$pair"' EXIT
export ORQELLA_TEST_RELEASE_PAIR="$pair"
for name in official atlas; do
  dest="$pair/$name"
  mkdir "$dest"
  cp "$1" "$1.sha256" "$(dirname "$1")/ORQELLA_SHELL_V2.json" "$dest/"
  shift
  manifest="$dest/ORQELLA_SHELL_V2.json"
  version=$(jq -er .version "$manifest")
  [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
  minisign -G -W -s "$pair/$name.key" -p "$dest/publisher.pub" >/dev/null
  minisign -S -s "$pair/$name.key" -m "$manifest" -x "$manifest.minisig" -t "version:$version"
done
cargo test --locked --lib -- shells::tests::feeds::signed_pair_survives_feed_outage_switch_and_offline_restore \
  --exact | tee "$pair/test.log"
grep -q '^test result: ok. 1 passed;' "$pair/test.log"
