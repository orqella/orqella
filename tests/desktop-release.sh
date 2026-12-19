#!/usr/bin/env bash
# Disposable updater keys, native-shaped files and a local draft. No credentials.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
unset GH_TOKEN GITHUB_TOKEN TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD
export PATH="$tmp/bin:$PATH" GITHUB_REPOSITORY=test/desktop DRAFT_ID=91 RELEASE_TAG=desktop-v1.2.3
mkdir -p "$tmp"/{bin,draft,client/desktop/src-tauri}
cp scripts/desktop-release.py "$tmp/"
cd "$tmp"
minisign -G -W -s fixture.key -p fixture.pub >/dev/null
minisign -G -W -s foreign.key -p foreign.pub >/dev/null
jq -n --arg key "$(base64 -w0 fixture.pub)" \
  '{version:"1.2.3",plugins:{updater:{requireSignedVersion:true,allowDowngrades:false,pubkey:$key}}}' \
  > client/desktop/src-tauri/tauri.conf.json
git init -q
git add client/desktop/src-tauri/tauri.conf.json
git -c user.name=Fixture -c user.email=test@example.invalid commit -qm "Desktop"
COMMIT=$(git rev-parse HEAD)
export COMMIT
cat > bin/gh <<'SH'
#!/usr/bin/env bash
set -euo pipefail
case "$*" in
  "api repos/test/desktop/releases/91")
    find draft -type f -printf '%f\n' | jq -Rn --arg tag "$RELEASE_TAG" --argjson draft "${PRIVATE:-true}" '
      {draft:$draft,tag_name:$tag,id:91,assets:[inputs|{name:.,state:"uploaded",id:5,size:10}]}'
    ;;
  "release upload $RELEASE_TAG "*)
    shift 3
    while [[ $1 != --repo ]]; do
      test ! -e "draft/${1##*/}"
      cp "$1" draft/
      shift
    done
    if [[ ${BAD_METADATA:-} ]]; then echo altered >> draft/latest.json; fi
    ;;
  "release download $RELEASE_TAG --dir "*)
    cp draft/* "$5/"
    if [[ ${RACE:-} ]]; then touch draft/unreviewed; fi
    ;;
  "release download $RELEASE_TAG --pattern "*)
    cat "draft/$5"
    ;;
  "api --method PATCH repos/test/desktop/releases/91 -F draft=false --silent")
    touch published
    ;;
  *) exit 1 ;;
esac
SH
chmod +x bin/gh
sign() {
  minisign -S -s "$2" -m "$1" -x proof -t $'timestamp:100\tfile:Orqella Desktop\tversion:'"$3"
  base64 -w0 proof > "$1.sig"
}
for platform in linux-x86_64 macos-arm64 macos-x86_64 windows-x86_64; do
  root=client/target
  case $platform in
    linux-*) files=(deb/a.deb rpm/a.rpm appimage/a.AppImage) ;;
    windows-*) files=(msi/a.msi nsis/a-setup.exe) ;;
    macos-*)
      cpu=${platform#macos-}
      root="$root/${cpu/arm64/aarch64}-apple-darwin"
      files=("macos/Orqella Desktop.app.tar.gz" "dmg/Orqella Desktop.dmg")
      ;;
  esac
  for file in "${files[@]}"; do
    path="$root/release/bundle/$file"
    mkdir -p "$(dirname "$path")"
    echo "$platform $file" > "$path"
    if [[ $file != *.dmg ]]; then sign "$path" fixture.key 1.2.3; fi
  done
  python3 desktop-release.py stage "$platform"
done
cp -r draft pristine
reject() {
  if python3 desktop-release.py "$@" >rejection.log 2>&1 || test -e published; then
    echo "Unexpected Desktop acceptance: $*" >&2
    exit 1
  fi
  rm -rf draft
  cp -r pristine draft
}
reject stage linux-x86_64
PRIVATE=false reject publish
COMMIT=wrong reject publish
DRAFT_ID=92 reject publish
RELEASE_TAG=desktop-v1.2.4 reject publish
RACE=1 reject publish
BAD_METADATA=1 reject publish
touch draft/unreviewed
reject publish
rm draft/*x64.app.tar.gz.sig
reject publish
echo altered >> draft/Orqella.Desktop_1.2.3_x64.dmg
reject publish
file=draft/Orqella.Desktop_1.2.3_x64-setup.exe
echo altered >> "$file"
reject publish
sign "$file" foreign.key 1.2.3
reject publish
sign "$file" fixture.key 1.2.30
reject publish
grep -q 'Wrong signed Desktop version' rejection.log
echo replaced >> "$file"
sign "$file" fixture.key 1.2.3
reject publish
grep -q 'receipt mismatch' rejection.log
python3 desktop-release.py publish
test -f published
cd draft
jq -e '.version == "1.2.3" and (.platforms | length == 11) and
  (.platforms["darwin-aarch64"].url | endswith("_aarch64.app.tar.gz")) and
  (.platforms["windows-x86_64-nsis"].url | endswith("_x64-setup.exe"))' latest.json
sha256sum -c --quiet SHA256SUMS.txt
test "$(wc -l < SHA256SUMS.txt)" = 17
echo "Verified Desktop private draft and rejection cases"
cd ..
if [[ $(python3 desktop-release.py signer) == DESKTOP_SLH_DSA=1 ]]; then
  rm -f published
  rm -r draft pristine receipts
  mkdir draft
  export DESKTOP_SLH_DSA=1
  for platform in linux-x86_64 macos-arm64 macos-x86_64 windows-x86_64; do
    python3 desktop-release.py stage "$platform"
  done
  cp -r draft pristine
  echo replaced >> "$file"
  reject publish
  grep -q 'receipt mismatch' rejection.log
  DESKTOP_MINISIGN_KEY_B64=$(base64 -w0 foreign.key) reject publish
  DESKTOP_MINISIGN_KEY_B64=$(base64 -w0 fixture.key) python3 desktop-release.py publish
  test -f published
  (cd draft && sha256sum -c --quiet SHA256SUMS.txt)
  test "$(wc -l < draft/SHA256SUMS.txt)" = 17
  echo "Verified SLH-DSA signing after native receipts"
fi
