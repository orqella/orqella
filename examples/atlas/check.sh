#!/bin/sh
# One archive, including its optional Connect evidence, for every adapter.
set -eu
kit=$1
archive=$2
driver=$(dirname "$0")/navigation.json
daemon=${ORQELLA:-$(command -v orqella)}
profiles=core,modules,overview,settings,remote,apps,workspace,build,administration
node "$kit/conformance/run.mjs" "$daemon" "$archive" "$profiles${ORQELLA_CONNECT_SITE:+,connect-shared-origin}" "$driver"
for client in desktop android ios; do
  node "$kit/conformance/run.mjs" "$daemon" "$archive" "$profiles" "$driver" "--simulate=$client"
done
