#!/usr/bin/env bash
# Run on CI from the core checkout. Compare to the latest stable tag, excluding
# the tag currently being published. Network and missing-asset errors are fatal.
set -euo pipefail
candidate=$1
version=$(node -p 'JSON.parse(require("node:fs").readFileSync(process.argv[1])).version' "$candidate/package.json")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Expected a stable candidate version" >&2; exit 1; }
if [[ ${GITHUB_REF:-} == refs/tags/shell-kit-v* && $GITHUB_REF != "refs/tags/shell-kit-v$version" ]]; then
  echo "Candidate does not match the release tag" >&2
  exit 1
fi
tags=$(git ls-remote --refs --tags origin 'refs/tags/shell-kit-v*')
# Run 50571019595 failed the author walkthrough before signing. Its immutable
# tag has no release. Exclude only that exact pair, never arbitrary fetch errors.
previous=$(awk -v current="${GITHUB_REF:-}" '
  $1 == "3fcba85d35003bd1184901b7b6e0c0b582529d8a" && $2 == "refs/tags/shell-kit-v0.1.6" { next }
  $2 != current && $2 ~ /^refs\/tags\/shell-kit-v[0-9]+\.[0-9]+\.[0-9]+$/ {sub(/^refs\/tags\/shell-kit-v/, "", $2); print $2}' <<<"$tags" | sort -V | tail -1)
if [[ -z "$previous" ]]; then
  echo "No previous stable kit tag. Checking the cutover guide."
  test -s "$candidate/shell/migrations/cutover.md"
  exit
fi
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT
archive="orqella-shell-kit-$previous.tar.gz"
key="$PWD/release/orqella-update.pub"
gh release download "shell-kit-v$previous" --pattern "$archive" --pattern "$archive.sha256" \
  --pattern "$archive.sha256.minisig" --dir "$temp"
(
  cd "$temp"
  if [[ $previous == 0.1.4 ]]; then
    # Immutable, independently reviewed comparison input for the cutover.
    # Never load the retired publisher or install this baseline as a release.
    printf '%s  %s\n' a231c9e2752d47de190fd910056d07e4a77686e64a3ea5132e55ffc0469aac1e "$archive" | cmp - "$archive.sha256"
  else
    [[ $(sed -n '2p' "$key") =~ ^U0[wxyz][A-Za-z0-9+/]{53}$ ]]
    minisign -VHm "$archive.sha256" -x "$archive.sha256.minisig" -p "$key"
  fi
  sha256sum "$archive" | cmp - "$archive.sha256"
  mkdir previous
  tar -xzf "$archive" -C previous --no-same-owner
  test "$(node -p 'JSON.parse(require("node:fs").readFileSync("previous/package.json")).version')" = "$previous"
)
node shell-kit/conformance/compare.mjs "$temp/previous" "$candidate"
