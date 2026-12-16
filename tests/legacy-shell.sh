#!/usr/bin/env bash
# Exercise the actual last schema 1 package layout, without running its UI.
set -euo pipefail
cd "$(dirname "$0")/.."
daemon=$(realpath "${ORQELLA_TEST_DAEMON:-target/release/orqella}")
previous=530ecc08a1558c0684dd64605031712f9f661ee4
git -C web cat-file -e "$previous^{commit}"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git -C web archive "$previous" | tar -xf - -C "$tmp"
export ORQELLA_HOME="$tmp/home" SOURCE_DATE_EPOCH=1
cd "$tmp"
shell() { "$daemon" shell "$@"; }
pack() {
  python3 -I scripts/package.py >/dev/null
  mkdir -p "$1"
  tar -xzf dist/orqella-shell-0.5.0.tar.gz -C "$1"
}
review() {
  shell import "$@" > review.json 2> review.log
  jq -e '.installed == false and .activate == false and .manifest.schema == 2
    and .manifest.product.profiles == ["core"] and .manifest.product.clients == ["browser"]' \
    review.json >/dev/null
  shell import "$@" --approve "$(jq -er .digest review.json)" | jq -e '.installed' >/dev/null
}
store="$ORQELLA_HOME/data/shell"
generation=12345678-1234-4123-8123-123456789abc
pack "$store/bundles/0.5.0"
cp dist/*.tar.gz official.tar.gz
echo '// local fork' >> app.js
pack "$store/bundles/0.5.0~$generation"
echo '// private edits' >> app.js
pack local
echo "{\"version\":\"0.5.0\",\"generation\":\"$generation\"}" > "$store/current.json"
find "$store" local official.tar.gz -type f -exec sha256sum {} + > originals
shell list | jq -e '.default == "embedded" and .products == []' >/dev/null
if shell install official.tar.gz >/dev/null 2>&1; then exit 1; fi
review official.tar.gz --id io.orqella.shell --name Official
test "$(jq -er .manifest.tree_sha256 review.json)" = b202b310697e200be112e94671dc0ae02aa1a546ddabfa678457c0f741da4256
review --id example.fork --name Fork
first=$(jq -er .manifest.tree_sha256 review.json)
if shell import local --id example.fork --name Fork --approve "$(jq -er .digest review.json)" >/dev/null 2>&1; then
  exit 1
fi
review local --id example.fork --name Fork
second=$(jq -er .manifest.tree_sha256 review.json)
test "$first" != "$second"
shell list | jq -e --arg first "$first" --arg second "$second" '
  .default == "embedded" and (.products | length == 2) and
  (.official_key as $official | all(.products[];
    .origin.kind == "local" and .key != $official and .signer == null and
    .auto_apply == false and .highest_installed == null)) and
  (all(.products[].releases[]; .approved and .version == "0.5.0" and .connect_attested == false)) and
  ([.products[] | select(.releases[0].product.id == "example.fork") | .releases[].digest] == [$second,$first])
' >/dev/null
shell reset >/dev/null
sha256sum --quiet -c originals
echo "Schema 1 official, fork, generation pointer and same-version local import passed"
