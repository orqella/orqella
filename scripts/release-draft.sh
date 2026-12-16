#!/usr/bin/env bash
# Run in the tagged checkout. Keep binaries in a single unpublished release;
# only receipts travel between jobs through Actions artifacts.
set -euo pipefail
[[ $DRAFT_ID =~ ^[0-9]+$ && $RELEASE_TAG =~ ^v[0-9]+\.[0-9]+\.[0-9]+([-+][A-Za-z0-9.+-]+)?$ ]]
export VERSION=${RELEASE_TAG#v}
export ORQELLA_UPDATE_PUBLIC_KEY=release/orqella-update.pub
endpoint="repos/$GITHUB_REPOSITORY/releases/$DRAFT_ID"

snapshot() {
  gh api "$endpoint" | jq -ce --arg tag "$RELEASE_TAG" --arg id "$DRAFT_ID" '
    select(.draft == true and .tag_name == $tag and (.id | tostring) == $id) |
    [.assets[] | [.name, .id, .size, .state]] | sort'
}

if [[ $1 == check ]]; then
  snapshot >/dev/null
  exit
fi
dir=${ARCHIVE_DIR:?expected staging directory}
archives=()
for suffix in linux-x86_64.tar.gz macos-x86_64.tar.gz macos-arm64.tar.gz windows-x86_64.zip; do
  archives+=("orqella-$VERSION-$suffix")
done
setup="Orqella-Setup-$VERSION-windows-x86_64.exe"
manifest=ORQELLA_UPDATE.json
payloads=("${archives[@]}" "$setup" install.sh)

download() {
  local names
  names=$(printf '%s\n' "$@" | LC_ALL=C sort)
  before=$(snapshot)
  if [[ $(jq -r '.[] | select(.[3] == "uploaded") | .[0]' <<<"$before") != "$names" ||
        $(jq length <<<"$before") != "$#" ]]; then
    echo "Incomplete or unexpected draft assets. Offline signers: upload the manifest and signature and rerun only the failed publish job." >&2
    exit 1
  fi
  mkdir "$dir"
  gh release download "$RELEASE_TAG" --dir "$dir"
}

unchanged() {
  local after
  after=$(snapshot)
  [[ $after == "$before" ]] || { echo "Draft changed during verification" >&2; exit 1; }
}

inventory() {
  (cd "$dir" && sha256sum "${payloads[@]}")
}

case $1 in
  stage)
    download "${archives[@]}" "$setup"
    for name in "${archives[@]}"; do
      tr -d '\r' < "receipts/$name.sha256" | cmp - <(cd "$dir" && sha256sum "$name")
    done
    test -s "$dir/$setup"
    test "$(sha256sum "$dir/$setup" | cut -d ' ' -f1)" = "$SETUP_DIGEST"
    cp install.sh "$dir/"
    inventory > "$dir/SHA256SUMS.txt"
    for name in "${payloads[@]}"; do
      (cd "$dir" && sha256sum "$name" > "$name.sha256")
    done
    unchanged
    gh release upload "$RELEASE_TAG" "$dir/install.sh" "$dir/SHA256SUMS.txt" "$dir"/*.sha256
    echo "digest=$(sha256sum "$dir/SHA256SUMS.txt" | cut -d ' ' -f1)" >> "$GITHUB_OUTPUT"
    ;;
  sign)
    if [[ -z ${MINISIGN_PRIVATE_KEY:-} ]]; then
      echo "Draft staged for offline signing. See docs/RELEASE.md. Publication requires a verified signature."
      exit 0
    fi
    umask 077
    key=$(mktemp)
    trap 'rm -f "$key"' EXIT
    if [[ $MINISIGN_PRIVATE_KEY == 'untrusted comment:'* ]]; then
      printf '%s\n' "$MINISIGN_PRIVATE_KEY" > "$key"
    else
      printf '%s' "$MINISIGN_PRIVATE_KEY" | base64 -d > "$key"
    fi
    unset MINISIGN_PRIVATE_KEY
    scripts/release-sign.sh "$key"
    unset MINISIGN_PASSWORD
    scripts/release-verify.sh
    snapshot >/dev/null
    gh release upload "$RELEASE_TAG" "$dir/$manifest" "$dir/$manifest.minisig"
    ;;
  publish)
    test "$(git rev-parse HEAD)" = "$COMMIT"
    download "${payloads[@]}" "${payloads[@]/%/.sha256}" SHA256SUMS.txt "$manifest" "$manifest.minisig"
    test "$(sha256sum "$dir/SHA256SUMS.txt" | cut -d ' ' -f1)" = "$EXPECTED"
    inventory | cmp - "$dir/SHA256SUMS.txt"
    for name in "${payloads[@]}"; do
      (cd "$dir" && sha256sum "$name" | cmp - "$name.sha256")
    done
    scripts/release-verify.sh
    unchanged
    gh api --method PATCH "$endpoint" -F draft=false --silent
    ;;
  *) exit 2 ;;
esac
