#!/bin/sh
# Inputs: a verified, extracted Shell Kit and a new output directory.
set -eu
kit=$1
out=$2
src=$(dirname "$0")
test "$(node -p 'require(process.argv[1]).version' "$(realpath "$kit/package.json")")" = 0.1.11
mkdir "$out"
mkdir -p "$out/web/runtime"
cp "$src/shell.json" "$out/"
cp -R "$src/site/." "$out/web/"
cp "$kit/kit.js" "$kit/surfaces.js" "$kit/broker.js" "$kit/origins.js" "$kit/recording.js" "$kit/apps.js" "$kit/workspace.js" "$kit/admin.js" "$out/web/runtime/"
"${ORQELLA:-orqella}" shell pack "$out"
