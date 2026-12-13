#!/bin/sh
# Offline installer contract: no network, service manager or deployment.
set -eu
cd "$(dirname "$0")/.."
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
cat > "$fixture/curl" <<'SH'
#!/bin/sh
case "$*" in
  *latest.txt*) printf '%s\n' "$MANIFEST" ;;
  *releases?per_page=100*) printf '%s\n' "$RELEASES" ;;
  *) exit 1 ;;
esac
SH
chmod +x "$fixture/curl"
export PATH="$fixture:$PATH"
unset ORQELLA_NO_DESKTOP ORQELLA_VERSION ORQELLA_DESKTOP_VERSION
export MANIFEST='daemon_version=2.0.0
daemon_tag=v2.0.0-rc.1
desktop_version=2.1.0-beta.2'
export RELEASES
jq -c '.[]' tests/fixtures/stable-releases.json >"$fixture/cases"
while IFS= read -r item; do
  RELEASES=$(printf '%s' "$item" | jq -c .releases)
  daemon=$(printf '%s' "$item" | jq -r .daemon)
  desktop=$(printf '%s' "$item" | jq -r .desktop)
  if [ "$daemon" = null ]; then
    if sh install.sh --dry-run >"$fixture/plan" 2>&1; then
      exit 1
    fi
    grep -q 'no stable daemon release' "$fixture/plan"
    continue
  fi
  plan=$(sh install.sh --dry-run)
  printf '%s\n' "$plan" | grep -Fq "/download/$daemon/orqella-${daemon#v}-"
  if [ "$desktop" = null ]; then
    printf '%s\n' "$plan" | grep -q 'Desktop:  skipped'
  else
    printf '%s\n' "$plan" | grep -Fq "/download/$desktop/"
  fi
done <"$fixture/cases"
sh install.sh --dry-run --version 2.0.0-rc.1 --no-desktop | grep -q '/download/v2.0.0-rc.1/'

# Exercise the Python fallback without exposing jq or a real network client.
if command -v python3 >/dev/null 2>&1; then
  for tool in python3 uname mktemp sed grep sort tail rm; do
    ln -s "$(command -v "$tool")" "$fixture/$tool"
  done
  RELEASES=$(jq -c '.[0].releases' tests/fixtures/stable-releases.json)
  plan=$(PATH="$fixture" /bin/sh install.sh --dry-run)
  printf '%s\n' "$plan" | grep -Fq '/download/v1.0.0/'
  printf '%s\n' "$plan" | grep -Fq '/download/desktop-v1.0.1/'
fi
