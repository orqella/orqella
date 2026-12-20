#!/usr/bin/env bash
# Exercise the CI gate with an isolated tag listing and release directory.
# No network, Git checkout or account is needed for the previous release.
set -euo pipefail
unset MINISIGN_PASSWORD MINISIGN_SECRET_KEY MINISIGN_PRIVATE_KEY
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT
mkdir -p "$temp/bin" "$temp/old/contracts" "$temp/old/shell/migrations"
mkdir -p "$temp/contracts/shell" "$temp/shell-kit/conformance" "$temp/release" "$temp/scripts"
cp contracts/shell/released.sh "$temp/contracts/shell/"
cp shell-kit/conformance/compare.mjs "$temp/shell-kit/conformance/"
cp scripts/shell-kit-sign.sh "$temp/scripts/"
cd "$temp"
minisign -G -W -s test.key -p release/orqella-update.pub >/dev/null
minisign -G -W -s other.key -p other.pub >/dev/null
export PATH="$temp/bin:$PATH" RELEASE_DIR="$temp" GITHUB_REF=refs/tags/shell-kit-v0.2.0
cat > "$temp/bin/git" <<'SH'
#!/bin/sh
test "$1" = ls-remote || exit 1
cat "$RELEASE_DIR/tags"
SH
cat > "$temp/bin/gh" <<'SH'
#!/usr/bin/env bash
set -eu
test "$1 $2 $3" = "release download shell-kit-v0.1.10"
test "$4 $6 $8 ${10}" = "--pattern --pattern --pattern --dir"
cp "$RELEASE_DIR/$5" "$RELEASE_DIR/$7" "$RELEASE_DIR/$9" "${11}/"
SH
chmod +x "$temp/bin/"*
gate() { bash contracts/shell/released.sh "$temp/candidate"; }
reject() {
  if gate > "$temp/output" 2>&1; then
    echo "Expected release comparison to reject $1" >&2
    exit 1
  fi
}
printf '{"name":"orqella-shell-kit","version":"0.1.10"}' > "$temp/old/package.json"
printf '[]' > "$temp/old/contracts/operations.json"
printf '{"paths":{},"components":{"schemas":{}},"info":{"version":"1.1"}}' > "$temp/old/contracts/openapi.json"
printf '{"methods":{}}' > "$temp/old/contracts/host-methods.json"
printf '{}' > "$temp/old/contracts/bundle.schema.json"
printf '{}' > "$temp/old/contracts/protocols.json"
cp -R "$temp/old" "$temp/candidate"
printf '{"name":"orqella-shell-kit","version":"0.2.0"}' > "$temp/candidate/package.json"
reject "missing tag listing"
printf 'a %s\nb refs/tags/shell-kit-v0.3.0-beta\n' "$GITHUB_REF" > "$temp/tags"
reject "missing cutover guide"
printf 'Cutover\n' > "$temp/candidate/shell/migrations/cutover.md"
gate
printf '3fcba85d35003bd1184901b7b6e0c0b582529d8a refs/tags/shell-kit-v0.1.6\n' >> "$temp/tags"
gate
printf 'other refs/tags/shell-kit-v0.1.6\n' >> "$temp/tags"
reject "unknown revision of unpublished tag"
GITHUB_REF=refs/tags/shell-kit-v0.2.1 reject "candidate tag mismatch"
grep -q 'Candidate does not match' "$temp/output"
printf 'c refs/tags/shell-kit-v0.1.10\nd refs/tags/shell-kit-v0.1.9\n' >> "$temp/tags"
reject "missing release"
archive=orqella-shell-kit-0.1.10.tar.gz
pack() {
  (cd "$temp" && tar -czf "$archive" -C old . && sha256sum "$archive" > "$archive.sha256")
  rm -f "$archive.sha256.minisig"
  MINISIGN_SECRET_KEY="$temp/test.key" bash scripts/shell-kit-sign.sh 0.1.10 "$temp"
}
pack
gate
rm "$archive.sha256.minisig"
reject "missing signature"
if MINISIGN_SECRET_KEY="$temp/other.key" bash scripts/shell-kit-sign.sh 0.1.10 "$temp" >output 2>&1; then
  echo "Signed with the wrong key" >&2
  exit 1
fi
reject "foreign key"
rm "$archive.sha256.minisig"
MINISIGN_PRIVATE_KEY=$(base64 test.key) bash scripts/shell-kit-sign.sh 0.1.10 "$temp"
gate
printf 'bad' >> "$temp/$archive"
reject "wrong checksum"
sha256sum "$archive" > "$archive.sha256"
reject "substituted archive and checksum"
rm "$archive.sha256.minisig"
printf 'unexpected\n' >> "$archive.sha256"
if MINISIGN_PRIVATE_KEY=$(cat test.key) bash scripts/shell-kit-sign.sh 0.1.10 "$temp" >output 2>&1; then
  echo "Signed a noncanonical checksum" >&2
  exit 1
fi
test ! -e "$archive.sha256.minisig"
sha256sum "$archive" > "$archive.sha256"
MINISIGN_PRIVATE_KEY=$(cat test.key) bash scripts/shell-kit-sign.sh 0.1.10 "$temp"
minisign -VHm "$archive.sha256" -x "$archive.sha256.minisig" -p release/orqella-update.pub
printf 'export type Removed = string;\n' > "$temp/old/kit.d.ts"
pack
reject "missing migration"
note="$temp/candidate/shell/migrations/0.1.10-to-0.2.0.md"
printf '## Compatibility\nBreaking\n## Migration\nRemove type\n## Verification\nChecked consumers\n' > "$note"
grep '^Reviewed contract: ' "$temp/output" >> "$note"
gate
printf 'export type Another = boolean;\n' >> "$temp/old/kit.d.ts"
pack
reject "stale review"
rm "$temp/old/kit.d.ts"
printf '{"name":"orqella-shell-kit","version":"0.1.9"}' > "$temp/old/package.json"
pack
reject "wrong release version"
