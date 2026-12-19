#!/usr/bin/env bash
# Local draft, real hashes and disposable keys. No network or release access.
set -euo pipefail
cd "$(dirname "$0")/.."
unset MINISIGN_PASSWORD MINISIGN_PRIVATE_KEY MINISIGN_SECRET_KEY GH_TOKEN
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp"/{bin,draft,receipts,release,scripts}
cp scripts/{release-draft.sh,release-sign.sh,release-verify.sh,update-manifest.py} "$tmp/scripts/"
cp install.sh Cargo.toml "$tmp/"
cd "$tmp"
git init -q
git add Cargo.toml
git -c user.name=Fixture -c user.email=test@example.invalid commit -qm "Release"
COMMIT=$(git rev-parse HEAD)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
export PATH="$tmp/bin:$PATH" GITHUB_REPOSITORY=test/drafts GITHUB_OUTPUT="$tmp/output"
export DRAFT_ID=47 RELEASE_TAG="v$version" COMMIT
cat > bin/gh <<'SH'
#!/usr/bin/env bash
set -euo pipefail
case "$*" in
  "api repos/test/drafts/releases/47")
    printf '%s\n' draft/* | jq -Rn --arg tag "$RELEASE_TAG" --argjson draft "${PRIVATE:-true}" '
      {draft:$draft,tag_name:$tag,id:47,assets:[inputs|{name:split("/")[1],state:"uploaded",id:1,size:77}]}'
    ;;
  "release download $RELEASE_TAG --dir $ARCHIVE_DIR")
    cp draft/* "$ARCHIVE_DIR/"
    if [[ ${RACE:-} ]]; then touch draft/late; fi
    ;;
  "release upload $RELEASE_TAG "*)
    shift 3
    for f; do test ! -e "draft/${f##*/}"; cp "$f" draft/; done
    ;;
  "api --method PATCH repos/test/drafts/releases/47 -F draft=false --silent")
    touch published
    ;;
  *) echo "Unexpected invocation: $*" >&2; exit 1 ;;
esac
SH
chmod +x bin/gh
minisign -G -W -s test.key -p release/orqella-update.pub >/dev/null
minisign -G -W -s other.key -p other.pub >/dev/null
for suffix in linux-x86_64.tar.gz macos-x86_64.tar.gz macos-arm64.tar.gz windows-x86_64.zip; do
  file="orqella-$version-$suffix"
  echo "$suffix" > "draft/$file"
  (cd draft && sha256sum "$file") > "receipts/$file.sha256"
done
setup="Orqella-Setup-$version-windows-x86_64.exe"
echo "signed setup" > "draft/$setup"
SETUP_DIGEST=$(sha256sum "draft/$setup" | cut -d ' ' -f1)
export SETUP_DIGEST ARCHIVE_DIR=staged
run() { bash scripts/release-draft.sh "$@"; }
reject() {
  if run "$@" >rejected.log 2>&1 || test -e published; then
    echo "Release should have stopped: $*" >&2
    exit 1
  fi
  rm -rf "$ARCHIVE_DIR"
}
PRIVATE=false reject check
SETUP_DIGEST=wrong reject stage
cp "draft/$file" original
echo "changed" >> "draft/$file"
reject stage
mv original "draft/$file"
run stage
EXPECTED=$(cut -d= -f2 output)
export EXPECTED
run sign
ARCHIVE_DIR=download
reject publish
manifest=ORQELLA_UPDATE.json
ARCHIVE_DIR=staged scripts/release-sign.sh other.key
cp staged/"$manifest"* draft/
reject publish
rm draft/"$manifest"* staged/"$manifest"*
ARCHIVE_DIR=staged scripts/release-sign.sh test.key
cp staged/"$manifest"* draft/
cp "draft/$manifest.minisig" valid
minisign -S -s test.key -m "draft/$manifest" -x "draft/$manifest.minisig" -t 'wrong comment'
reject publish
mv valid "draft/$manifest.minisig"
echo extra > draft/unreviewed
reject publish
rm draft/unreviewed
RACE=1 reject publish
rm draft/late
echo changed >> "draft/$file.sha256"
reject publish
cp "staged/$file.sha256" draft/
echo changed >> "draft/$setup"
reject publish
cp "staged/$setup" draft/
EXPECTED=changed reject publish
COMMIT=changed reject publish
run publish
test -f published
rm published draft/"$manifest"* staged/"$manifest"*
ARCHIVE_DIR=staged MINISIGN_PRIVATE_KEY=$(base64 -w0 test.key) run sign
ARCHIVE_DIR=online run publish
test -f published
echo "Offline and CI-signed draft publication checks passed"
