#!/usr/bin/env bash
# From a clean recursive checkout of the core revision pinned by the client.
# Only public sources are required. The client supplies its own test files.
set -euo pipefail
client=$1
source_dir=$(realpath "$2")
cd "$(dirname "$0")/.."
case "$client" in
  connect)
    test -f "$source_dir/tests/connect-shell.test.mjs"
    tests=("$source_dir"/tests/*.test.mjs)
    ;;
  mobile) tests=("$source_dir"/scripts/{adapter.test,atlas-browser}.mjs) ;;
  *) echo 'Expected connect or mobile' >&2; exit 2 ;;
esac
pins="$source_dir/.github/platform.json"
test "$(git rev-parse HEAD)" = "$(jq -er .core "$pins")"
git diff --quiet HEAD
test "$(git -C web rev-parse HEAD)" = "$(git rev-parse HEAD:web)"
git -C web diff --quiet HEAD
node contracts/shell/adapters.mjs "$client" "$source_dir"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export ORQELLA_HOME="$tmp/home"
export ORQELLA_SHELL_KIT="$tmp/kit"
export ORQELLA_OFFICIAL_DRIVER="$PWD/web/tests/navigation.json"

# Pin uncompressed kit bytes and exact schema 2 manifests, so gzip versions
# on different builders cannot change the fixtures. Verify every asset with
# the real daemon and record the machine-specific binary hash separately.
sh shell-kit/archive.sh "$tmp/dist"
(cd "$tmp/dist" && sha256sum -c *.tar.gz.sha256)
kit_hash=$(gzip -dc "$tmp"/dist/*.tar.gz | sha256sum | cut -d ' ' -f1)
test "$kit_hash" = "$(jq -er .kit_tar_sha256 "$pins")"
mkdir "$tmp/kit"
tar -xzf "$tmp"/dist/*.tar.gz -C "$tmp/kit"
# Independently released dashboards can vendor a different verified kit.
# Require an explicit client pin of the complete official runtime lock in
# that case, in addition to the package manifest and current platform kit.
if jq -e 'has("official_kit_lock_sha256")' "$pins" >/dev/null; then
  test "$(sha256sum web/kit.lock.json | cut -d ' ' -f1)" = "$(jq -er .official_kit_lock_sha256 "$pins")"
  while IFS= read -r file; do
    [[ $file =~ ^js/[a-z][a-z-]*\.js$ ]]
    test "$(sha256sum "web/$file" | cut -d ' ' -f1)" = "$(jq -er --arg f "$file" '.files[$f]' web/kit.lock.json)"
  done < <(jq -er '.files | keys[]' web/kit.lock.json)
else
  for file in kit surfaces origins broker recording apps workspace admin destinations checkpoints recovery-store; do
    cmp "web/js/$file.js" "$tmp/kit/$file.js"
  done
fi
target=$(realpath -m "${CARGO_TARGET_DIR:-target}")
export ORQELLA_TEST_DAEMON="$target/release/orqella"
cargo build --locked --release --target-dir "$target"
SOURCE_REVISION=$(git -C web rev-parse HEAD)
SOURCE_DATE_EPOCH=$(git -C web show -s --format=%ct HEAD)
SOURCE_REVISION="$SOURCE_REVISION" SOURCE_DATE_EPOCH="$SOURCE_DATE_EPOCH" \
  ORQELLA_CONNECT_REPORT=web/tests/connect-report.json python3 web/scripts/package.py > "$tmp/package.log"
official=$(jq -er .version web/package.json)
export ORQELLA_OFFICIAL_PACKAGE="$PWD/web/dist/orqella-shell-$official.tar.gz"
ORQELLA="$ORQELLA_TEST_DAEMON" sh "$tmp/kit/examples/atlas/build.sh" "$tmp/kit" "$tmp/atlas" > "$tmp/atlas.log"
atlas=$(jq -er .version "$tmp/kit/examples/atlas/shell.json")
export ORQELLA_ATLAS_PACKAGE="$tmp/atlas/dist/orqella-shell-$atlas.tar.gz"
verify() {
  test "$(tar -xOzf "$1" manifest.json | sha256sum | cut -d ' ' -f1)" = "$2"
  "$ORQELLA_TEST_DAEMON" shell verify "$1" >/dev/null
}
verify "$ORQELLA_OFFICIAL_PACKAGE" "$(jq -er .official_manifest_sha256 "$pins")"
verify "$ORQELLA_ATLAS_PACKAGE" "$(jq -er .atlas_manifest_sha256 "$pins")"
sha256sum "$ORQELLA_TEST_DAEMON" "$ORQELLA_OFFICIAL_PACKAGE" "$ORQELLA_ATLAS_PACKAGE" > "$tmp/inputs"

version=$(jq -er .playwright web/tests/platform.json)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
if [[ -z ${PLAYWRIGHT_MODULE:-} ]]; then
  mkdir "$tmp/browser"
  (
    cd "$tmp/browser"
    npm install --ignore-scripts --save-exact "playwright@$version"
    npm audit --audit-level=high
    node_modules/.bin/playwright install --with-deps chromium
  )
  export PLAYWRIGHT_MODULE="$tmp/browser/node_modules/playwright/index.mjs"
  CHROMIUM_PATH=$(node --input-type=module -e 'console.log((await import(process.env.PLAYWRIGHT_MODULE)).chromium.executablePath())')
  export CHROMIUM_PATH
fi
test "$(jq -er .version "$(dirname "$PLAYWRIGHT_MODULE")/package.json")" = "$version"
test -x "$CHROMIUM_PATH"
if [[ $client == connect ]]; then
  # The worker acceptance uses the real patched runtime, not a skipped source
  # probe. Build it before the browser suite, and reuse it for the site artifact.
  (cd gateway-wasm && npm ci && npm run build && npm test)
  export ORQELLA_GATEWAY_VENDOR="$PWD/gateway-wasm/vendor"
fi
cd "$source_dir"
node --test --test-reporter=tap "${tests[@]}" | tee "$tmp/client.tap"
grep -qx '# skipped 0' "$tmp/client.tap"
grep -qx '# todo 0' "$tmp/client.tap"
grep -Eq '^# pass [1-9][0-9]*$' "$tmp/client.tap"
sha256sum -c "$tmp/inputs"
cut -d ' ' -f1 "$tmp/inputs"
