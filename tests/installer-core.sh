#!/usr/bin/env bash
# Offline Linux CI: run the installers against a local release and record all
# daemon, service and optional integration calls. No real cargo or network.
set -euo pipefail
cd "$(dirname "$0")/.."
export POWERSHELL_TELEMETRY_OPTOUT=1 POWERSHELL_UPDATECHECK=Off
# Resolve shims before isolating HOME and PATH. PowerShell is required in CI.
pwsh_home=$(pwsh -NoProfile -NonInteractive -Command '$PSHOME' 2>/dev/null) || pwsh_home=
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
export HOME="$root/test user" TMPDIR="$root" XDG_DATA_HOME="$root/data"
export CARGO_HOME="$HOME/.cargo" USERPROFILE="$HOME" CALLS="$root/calls"
unset ORQELLA_INSTALL_DIR ORQELLA_NO_DESKTOP ORQELLA_NO_SERVICE ORQELLA_INSTALLER \
  ORQELLA_NO_AGENT_HARNESS ORQELLA_OPENCODE
export ORQELLA_VERSION=1.2.3 ORQELLA_DESKTOP_VERSION=4.5.6
mkdir -p "$root/bin" "$CARGO_HOME/bin" "$root/assets"
grep -Fxq "DAEMON_PUBLISHER='$(sed -n '2p' release/orqella-update.pub)'" install.sh
desktop_pin=$(jq -r .plugins.updater.pubkey client/desktop/src-tauri/tauri.conf.json | base64 -d | sed -n '2p')
grep -Fxq "DESKTOP_PUBLISHER='$desktop_pin'" install.sh
for product in daemon desktop; do
  minisign -G -W -s "$root/$product.key" -p "$root/$product.pub" >/dev/null
done
# Substitute only the public pins in a disposable installer, never via an
# environment override in the real installer.
sed -e "s|^DAEMON_PUBLISHER=.*|DAEMON_PUBLISHER='$(sed -n '2p' "$root/daemon.pub")'|" \
    -e "s|^DESKTOP_PUBLISHER=.*|DESKTOP_PUBLISHER='$(sed -n '2p' "$root/desktop.pub")'|" \
    install.sh > "$root/install.sh"
python=$(command -v python3)
for tool in awk base64 bash basename cat chmod cp diff dirname grep gzip id ln minisign mkdir mktemp mv rm sed sh sha256sum tar; do
  ln -s "$(command -v "$tool")" "$root/bin/$tool"
done
export PATH="$root/bin"

cat > "$root/orqella" <<'SH'
#!/bin/sh
echo "orqella $*${ORQELLA_INSTALLER:+ (installer)}" >> "$CALLS"
case "$*" in
  --version) echo 'orqella 1.2.3' ;;
  'open --no-open') echo 'http://orqella.localhost:9789' ;;
  'service install') [ "${DAEMON:-}" != failed ] ;;
esac
SH
cat > "$root/bin/uname" <<'SH'
#!/bin/sh
case "$1" in
  -s) echo "${PLATFORM:-Linux}" ;;
  -m) echo x86_64 ;;
esac
SH
cat > "$root/bin/curl" <<'SH'
#!/bin/sh
case "$*" in
  *127.0.0.1:9477/healthz)
    [ "${DAEMON:-}" = manual ] || [ "${DAEMON:-}" = managed ] || grep -q 'service install' "$CALLS"
    exit ;;
  *:9789/healthz) exit 0 ;;
esac
while [ "$#" -gt 0 ] && [ "$1" != -o ]; do shift; done
[ "$#" = 3 ] || exit 1
cp "$TMPDIR/assets/${3##*/}" "$2"
SH
cat > "$root/bin/systemctl" <<'SH'
#!/bin/sh
echo "${0##*/} $*" >> "$CALLS"
case "$*" in *is-active*) [ "${DAEMON:-}" = managed ] ;; esac
SH
for tool in launchctl opencode tailscale; do
  ln -s systemctl "$root/bin/$tool"
done
chmod +x "$root/orqella" "$root/bin/"{systemctl,curl,uname}
ln -s "$root/orqella" "$CARGO_HOME/bin/orqella"
ln -s "$root/orqella" "$CARGO_HOME/bin/orqella.exe"
ln -s systemctl "$root/bin/cargo"
asset=orqella-1.2.3-linux-x86_64.tar.gz
desktop=Orqella.Desktop_4.5.6_amd64.AppImage
tar -czf "$root/assets/$asset" -C "$root" ./orqella
echo desktop > "$root/assets/$desktop"
for suffix in macos-arm64.tar.gz macos-x86_64.tar.gz windows-x86_64.zip; do
  echo fixture > "$root/assets/orqella-1.2.3-$suffix"
done
commit=0123456789abcdef0123456789abcdef01234567
"$python" scripts/update-manifest.py create "$root/assets" 1.2.3 "$commit" stable
manifest="$root/assets/ORQELLA_UPDATE.json"
minisign -S -s "$root/daemon.key" -m "$manifest" -x "$manifest.minisig" \
  -t "version:1.2.3 commit:$commit channel:stable"
sign_desktop() {
  minisign -S -s "$root/desktop.key" -m "$root/assets/$desktop" -x "$root/proof" \
    -t "timestamp:100"$'\t'"file:$desktop"$'\t'"version:$1"
  base64 -w0 "$root/proof" > "$root/assets/$desktop.sig"
}

run() {
  : > "$CALLS"
  if [[ $1 == sh && $2 == install.sh ]]; then
    shift 2
    set -- sh "$root/install.sh" "$@"
  fi
  "$@" > "$root/output" </dev/null
}
first_start() {
  grep -q 'orqella open' "$root/output"
  grep -q 'first launch.*AI.*Tailscale.*skip' "$root/output"
}
run sh install.sh --dry-run
grep -q 'Daemon:   1.2.3' "$root/output"
grep -q 'Desktop:  4.5.6' "$root/output"
grep -q 'Service:  per-user service' "$root/output"
if grep -E 'Harness|Agent|OpenCode|Tailscale|tailnet' "$root/output"; then exit 1; fi
[[ ! -s "$CALLS" && ! -d "$HOME/.local" ]]
run sh install.sh --dry-run --opencode
grep -q 'OpenCode:.*--install-opencode' "$root/output"

sign_desktop 4.5.5
if run sh install.sh 2>"$root/err"; then exit 1; fi
grep -q 'Desktop signature does not match' "$root/err"
[[ ! -s "$CALLS" && ! -e "$HOME/.local/bin/orqella" ]]
sign_desktop 4.5.6
cp "$root/assets/$asset" "$root/good"
echo changed >> "$root/assets/$asset"
if run sh install.sh 2>"$root/err"; then exit 1; fi
grep -q 'checksum mismatch' "$root/err"
[[ ! -s "$CALLS" && ! -e "$HOME/.local/bin/orqella" ]]
mv "$root/good" "$root/assets/$asset"
run sh install.sh
[[ -x "$HOME/.local/bin/orqella-desktop" && -f "$XDG_DATA_HOME/applications/orqella-desktop.desktop" ]]
first_start
grep -q 'Launch Orqella Desktop' "$root/output"
diff -u - "$CALLS" <<'EOF'
orqella --version
orqella service install
systemctl --user restart orqella.service
EOF

shell_dir="$XDG_DATA_HOME/orqella/shell"
mkdir -p "$shell_dir/generations/existing/web"
echo '{"default":"independent","pinned":true}' > "$shell_dir/registry-v2.json"
echo 'alternate dashboard' > "$shell_dir/generations/existing/web/index.html"
sha256sum "$shell_dir/registry-v2.json" "$shell_dir/generations/existing/web/index.html" > "$root/selection.sha256"
DAEMON=managed ORQELLA_OPENCODE=ask run sh install.sh --no-agent-harness
sha256sum -c "$root/selection.sha256"
diff -u - "$CALLS" <<'EOF'
orqella --version
systemctl --user is-active --quiet orqella.service
orqella service install
systemctl --user restart orqella.service
EOF
DAEMON=manual run sh install.sh --no-desktop
first_start
grep -q 'another daemon is running' "$root/output"
diff -u - "$CALLS" <<'EOF'
orqella --version
systemctl --user is-active --quiet orqella.service
EOF

for mode in skipped failed; do
  if [[ $mode == skipped ]]; then
    ORQELLA_OPENCODE=install run sh install.sh --no-desktop --no-service --no-opencode
    [[ $(cat "$CALLS") == 'orqella --version' ]]
  else
    DAEMON=failed run sh install.sh --no-desktop
  fi
  first_start
  grep -q 'orqella serve' "$root/output"
  if grep -q 'Orqella Desktop' "$root/output"; then exit 1; fi
done
run sh install.sh --no-service --no-desktop --opencode
diff -u - "$CALLS" <<'EOF'
orqella --version
orqella setup --install-opencode --no-agent-harness --no-restart (installer)
EOF

for platform in Linux Darwin; do
  script=install-linux.sh
  [[ $platform != Darwin ]] || script=install-macos.sh
  PLATFORM=$platform run bash "$script"
  first_start
  if [[ $platform == Linux ]]; then
    diff -u - "$CALLS" <<'EOF'
cargo install --path . --locked --force
orqella open --no-open
orqella service install
systemctl --user restart orqella.service
EOF
  else
    diff -u - "$CALLS" <<EOF
cargo install --path . --locked --force
orqella open --no-open
launchctl bootout gui/$UID/com.orqella.daemon
orqella service install
launchctl kickstart -k gui/$UID/com.orqella.daemon
EOF
  fi
  PLATFORM=$platform ORQELLA_OPENCODE=yes run bash "$script" --no-agent-harness
  sha256sum -c "$root/selection.sha256"
  grep -Fxq 'orqella setup --install-opencode --no-agent-harness (installer)' "$CALLS"
done

# Exercise the Windows source script in PowerShell on Linux with a fake .exe.
if [[ -z $pwsh_home ]]; then
  echo "PowerShell unavailable for Windows installer tests" >&2
  [[ -z ${CI:-} ]] || exit 1
  exit 0
fi
cat > "$root/windows.ps1" <<'PS'
$ErrorActionPreference = 'Stop'
function Get-Process {}
function Stop-Process { throw 'unexpected process termination' }
function Start-Process {
    param($FilePath, $ArgumentList, $WindowStyle)
    Add-Content $env:CALLS "start $ArgumentList $WindowStyle"
}
function Invoke-WebRequest {
    param([switch]$UseBasicParsing, $TimeoutSec, $Uri)
    Add-Content $env:CALLS "health $Uri"
}
if ($env:OPT_IN -eq 'legacy') {
    $env:ORQELLA_OPENCODE = 'install'
    & ./install-windows.ps1 -NoAgentHarness -NoOpenCode
} else {
    & ./install-windows.ps1 -InstallOpenCode:($env:OPT_IN -eq 'yes')
}
PS
for opt in no legacy yes; do
  OPT_IN=$opt run "$pwsh_home/pwsh" -NoLogo -NoProfile -NonInteractive -File "$root/windows.ps1"
  sha256sum -c "$root/selection.sha256"
  first_start
  {
    echo 'cargo install --path . --locked --force'
    if [[ $opt == yes ]]; then
      echo 'orqella setup --install-opencode --no-agent-harness (installer)'
    fi
    echo 'orqella open --no-open'
    echo 'orqella service install'
    echo 'start serve Hidden'
    echo 'health http://orqella.localhost:9789/healthz'
  } | diff -u - "$CALLS"
done
