#!/usr/bin/env bash
# Run with candidate daemon, packaged official and Atlas archives. Both
# baseline Git objects must already be available (see CI's previous SDK step).
set -euo pipefail
cd "$(dirname "$0")/.."
test "$#" = 3
previous=beaa946fbbf6fc87bfff338119f8594059a7561b
web=$(git rev-parse "$previous:web")
test "$web" = 530ecc08a1558c0684dd64605031712f9f661ee4
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git archive "$previous" | tar -x -C "$tmp"
git -C web archive "$web" | tar -x -C "$tmp/web"
ORQELLA_BUILD_COMMIT="$previous" cargo build --locked --release \
  --manifest-path "$tmp/Cargo.toml" --target-dir "$tmp/target"
run() { bash tests/cutover.sh "$tmp/target/release/orqella" "$@"; }
run "$@" > "$tmp/first.tap" 2>&1 &
first=$!
result=0
run "$@" || result=1
wait "$first" || result=1
cat "$tmp/first.tap"
if [[ -n ${PLAYWRIGHT_MODULE:-} ]]; then
  node tests/dashboard-skew.mjs "$tmp/target/release/orqella" "$@" || result=1
  node tests/dashboard-budget.mjs "$tmp/target/release/orqella" "$1" || result=1
fi
exit "$result"
