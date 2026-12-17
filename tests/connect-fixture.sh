#!/usr/bin/env bash
# Export only the files served by shell-kit/conformance/connect.mjs.
set -euo pipefail
site=$(realpath "${1:?website checkout}")
revision=${2:?full website commit}
out=${3:?new output directory}
[[ $revision =~ ^[a-f0-9]{40}$ ]]
test "$(git -C "$site" rev-parse "$revision^{commit}")" = "$revision"
mkdir "$out"
cd "$out"
mkdir connect
files=(LICENSE NOTICE connect-sw.js connect/{connect.css,core.js,gateway-app-resolver.js,gateway-controller.js,gateway-core.js,gateway-ws-shim.js,index.html})
for file in "${files[@]}"; do
  test "$(git -C "$site" ls-tree "$revision" -- "$file" | cut -d' ' -f1)" = 100644
  git -C "$site" show "$revision:$file" > "$file"
done
printf '%s\n' "$revision" > SOURCE
sha256sum SOURCE "${files[@]}" > SHA256SUMS
