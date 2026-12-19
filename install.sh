#!/bin/sh
# Orqella one-command installer for Linux and macOS.
#
#   curl -fsSL https://orqella.io/install.sh | sh
#
# Installs the daemon and CLI, the desktop app, and the per-user service for the
# current user. Authenticates the daemon manifest and Desktop archive with
# Minisign 2. The installer never uses sudo and does not need Rust, Git, or a
# source checkout.
#
# Options:
#   --version <version>          daemon release to install (default: latest)
#   --desktop-version <version>  desktop release to install (default: latest)
#   --install-dir <dir>          daemon install directory (default: ~/.local/bin)
#   --no-desktop                 skip the desktop app
#   --no-service                 do not install or restart the per-user service
#   --opencode                   explicitly run OpenCode setup for automation
#   --no-agent-harness, --no-opencode  deprecated (both skipped by default)
#   --dry-run                    print the plan without downloading archives
#   -h, --help                   show this help
#
# Environment equivalents:
#   ORQELLA_VERSION, ORQELLA_DESKTOP_VERSION, ORQELLA_INSTALL_DIR,
#   ORQELLA_NO_DESKTOP, ORQELLA_NO_SERVICE, ORQELLA_OPENCODE (install or skip),
#   ORQELLA_BASE_URL, ORQELLA_GITHUB_REPO
#
# Windows uses the combined installer from https://orqella.io/#download.

set -eu

DAEMON_PUBLISHER='U0wxZK2PGchBKZAykV/bUxBLsUK8+F6qUrBSY6DhmQlHDNf8V4i1C+t1'
DESKTOP_PUBLISHER='U0wfwqV4xgY3QqdL/RJSYzPBpYdSYhvomXUtg/r5JAqfsz71tsePq1TA'
BASE_URL="${ORQELLA_BASE_URL:-https://orqella.io}"
REPO="${ORQELLA_GITHUB_REPO:-orqella/orqella}"
INSTALL_DIR="${ORQELLA_INSTALL_DIR:-$HOME/.local/bin}"
DAEMON_VERSION="${ORQELLA_VERSION:-}"
DESKTOP_VERSION="${ORQELLA_DESKTOP_VERSION:-}"

if [ -n "${ORQELLA_NO_DESKTOP:-}" ]; then
  INSTALL_DESKTOP=no
else
  INSTALL_DESKTOP=yes
fi
if [ -n "${ORQELLA_NO_SERVICE:-}" ]; then
  INSTALL_SERVICE=no
else
  INSTALL_SERVICE=yes
fi
OPENCODE_MODE="${ORQELLA_OPENCODE:-skip}"
DRY_RUN=no

say() { printf '==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

usage() {
  cat <<'EOF'
Orqella one-command installer for Linux and macOS.

Usage: install.sh [options]

  --version <version>          daemon release to install (default: latest)
  --desktop-version <version>  desktop release to install (default: latest)
  --install-dir <dir>          daemon install directory (default: ~/.local/bin)
  --no-desktop                 skip the desktop app
  --no-service                 do not install or restart the per-user service
  --opencode                   explicitly run OpenCode setup for automation
  --no-agent-harness           deprecated; Agent Harness is skipped
  --no-opencode                deprecated; override ORQELLA_OPENCODE=install
  --dry-run                    print the plan without downloading archives
  -h, --help                   show this help

Environment: ORQELLA_VERSION, ORQELLA_DESKTOP_VERSION, ORQELLA_INSTALL_DIR,
ORQELLA_NO_DESKTOP, ORQELLA_NO_SERVICE, ORQELLA_OPENCODE (install or skip;
legacy ask means skip), ORQELLA_BASE_URL, ORQELLA_GITHUB_REPO.

By default, choose optional AI tools and Tailscale remote access on first launch.

Windows uses the combined installer from https://orqella.io/#download.
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --version)
      [ $# -ge 2 ] || die "--version needs a value"
      DAEMON_VERSION=$2
      shift 2
      ;;
    --version=*)
      DAEMON_VERSION=${1#*=}
      shift
      ;;
    --desktop-version)
      [ $# -ge 2 ] || die "--desktop-version needs a value"
      DESKTOP_VERSION=$2
      shift 2
      ;;
    --desktop-version=*)
      DESKTOP_VERSION=${1#*=}
      shift
      ;;
    --install-dir)
      [ $# -ge 2 ] || die "--install-dir needs a value"
      INSTALL_DIR=$2
      shift 2
      ;;
    --install-dir=*)
      INSTALL_DIR=${1#*=}
      shift
      ;;
    --no-desktop)
      INSTALL_DESKTOP=no
      shift
      ;;
    --no-service)
      INSTALL_SERVICE=no
      shift
      ;;
    --no-agent-harness)
      # Deprecated: the installer no longer installs the module.
      shift
      ;;
    --opencode)
      OPENCODE_MODE=install
      shift
      ;;
    --no-opencode)
      OPENCODE_MODE=skip
      shift
      ;;
    --dry-run)
      DRY_RUN=yes
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown option: $1 (use --help)"
      ;;
  esac
done

case "$OPENCODE_MODE" in
  install|1|yes|true) OPENCODE_MODE=install ;;
  skip|ask|0|no|false) OPENCODE_MODE=skip ;;
  *) die "ORQELLA_OPENCODE must be install or skip (legacy ask means skip)" ;;
esac

DAEMON_VERSION=${DAEMON_VERSION#v}
DESKTOP_VERSION=${DESKTOP_VERSION#desktop-v}
DESKTOP_VERSION=${DESKTOP_VERSION#v}

os=$(uname -s 2>/dev/null || echo unknown)
arch=$(uname -m 2>/dev/null || echo unknown)
case "$os" in
  Linux)
    case "$arch" in
      x86_64|amd64)
        DAEMON_PLATFORM=linux-x86_64
        DESKTOP_ARCH=amd64
        ;;
      aarch64|arm64)
        DAEMON_PLATFORM=linux-aarch64
        DESKTOP_ARCH=aarch64
        ;;
      *)
        die "unsupported Linux architecture: $arch"
        ;;
    esac
    ;;
  Darwin)
    case "$arch" in
      arm64|aarch64)
        DAEMON_PLATFORM=macos-arm64
        DESKTOP_ARCH=aarch64
        ;;
      x86_64)
        DAEMON_PLATFORM=macos-x86_64
        DESKTOP_ARCH=x64
        ;;
      *)
        die "unsupported macOS architecture: $arch"
        ;;
    esac
    ;;
  *)
    die "this installer supports Linux and macOS; on Windows use the installer at $BASE_URL/#download"
    ;;
esac

if [ "$os" = Linux ] && [ "$arch" != x86_64 ] && [ "$arch" != amd64 ]; then
  die "prebuilt Linux releases are currently x86_64 only; build from source for $arch"
fi

TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/orqella-install.XXXXXX") || die "could not create a temporary directory"
cleanup() { rm -rf "$TMP_DIR"; }
trap cleanup 0 1 2 15

fetch() {
  url=$1
  output=$2
  if command -v curl >/dev/null 2>&1; then
    curl -fL --proto '=https' --proto-redir '=https' --tlsv1.2 --retry 3 --connect-timeout 15 --progress-bar -o "$output" "$url"
  elif command -v wget >/dev/null 2>&1; then
    wget -O "$output" "$url"
  else
    die "curl or wget is required"
  fi
}

fetch_text() {
  url=$1
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --retry 2 --connect-timeout 15 "$url"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO- "$url"
  else
    die "curl or wget is required"
  fi
}

fetch_local() {
  url=$1
  if command -v curl >/dev/null 2>&1; then
    curl -fsS --max-time 2 "$url"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO- --timeout=2 "$url"
  else
    return 1
  fi
}

valid_version() {
  case "$1" in
    ''|*[!0-9A-Za-z.+-]*) return 1 ;;
    *) return 0 ;;
  esac
}

# Keep tag, draft and prerelease on the same JSON object. A redirect or a
# list of tag names alone cannot distinguish a flagged prerelease.
published_tags() {
  if command -v jq >/dev/null 2>&1; then
    jq -r 'arrays[] | objects | select((.draft // false) == false and (.prerelease // false) == false)
      | .tag_name | strings | select(test("[^a-zA-Z0-9.+-]") | not)'
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c '
import json, re, sys
releases = json.load(sys.stdin)
for item in releases if isinstance(releases, list) else []:
    if not isinstance(item, dict) or item.get("draft") or item.get("prerelease"):
        continue
    tag = item.get("tag_name")
    if isinstance(tag, str) and re.fullmatch(r"[a-zA-Z0-9.+-]+", tag):
        print(tag)'
  else
    warn "GitHub release discovery requires jq or python3; pass an explicit version"
    return 1
  fi
}

stable_versions() {
  grep -E '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' \
    | LC_ALL=C sort -t. -k1,1n -k2,2n -k3,3n | tail -1
}

manifest_version() {
  version=$(printf '%s\n' "$versions" | sed -n "s/^${1}_version=//p" | sed -n '1p')
  tag=$(printf '%s\n' "$versions" | sed -n "s/^${1}_tag=//p" | sed -n '1p')
  if [ -z "$tag" ] || [ "$tag" = "${2}${version}" ]; then
    printf '%s\n' "$version" | stable_versions
  fi
}

resolve_versions() {
  versions=
  if [ -z "$DAEMON_VERSION" ] || { [ "$INSTALL_DESKTOP" = yes ] && [ -z "$DESKTOP_VERSION" ]; }; then
    versions=$(fetch_text "$BASE_URL/assets/latest.txt" 2>/dev/null || true)
  fi

  if [ -z "$DAEMON_VERSION" ]; then
    DAEMON_VERSION=$(manifest_version daemon v)
  fi
  if [ "$INSTALL_DESKTOP" = yes ] && [ -z "$DESKTOP_VERSION" ]; then
    DESKTOP_VERSION=$(manifest_version desktop desktop-v)
  fi

  if [ -z "$DAEMON_VERSION" ] || { [ "$INSTALL_DESKTOP" = yes ] && [ -z "$DESKTOP_VERSION" ]; }; then
    tags=$(fetch_text "https://api.github.com/repos/$REPO/releases?per_page=100" 2>/dev/null | published_tags) || tags=
  fi
  if [ -z "$DAEMON_VERSION" ]; then
    DAEMON_VERSION=$(printf '%s\n' "$tags" | sed -n 's/^v//p' | stable_versions)
  fi

  if [ "$INSTALL_DESKTOP" = yes ] && [ -z "$DESKTOP_VERSION" ]; then
    DESKTOP_VERSION=$(printf '%s\n' "$tags" | sed -n 's/^desktop-v//p' | stable_versions)
  fi

  valid_version "$DAEMON_VERSION" || die "no stable daemon release found; pass --version <version>"
  if [ "$INSTALL_DESKTOP" = yes ]; then
    if ! valid_version "$DESKTOP_VERSION"; then
      warn "no stable desktop release found; continuing with the daemon only"
      INSTALL_DESKTOP=no
    fi
  fi

  if [ "$INSTALL_DESKTOP" = yes ] && [ "$os" = Linux ] && [ "$DESKTOP_ARCH" != amd64 ]; then
    warn "no prebuilt desktop app is published for Linux $arch; continuing with the daemon only"
    INSTALL_DESKTOP=no
  fi
}

resolve_versions

daemon_asset="orqella-${DAEMON_VERSION}-${DAEMON_PLATFORM}.tar.gz"
daemon_url="https://github.com/${REPO}/releases/download/v${DAEMON_VERSION}/${daemon_asset}"
manifest_url="${daemon_url%/*}/ORQELLA_UPDATE.json"

if [ "$INSTALL_DESKTOP" = yes ]; then
  if [ "$os" = Darwin ]; then
    desktop_asset="Orqella.Desktop_${DESKTOP_VERSION}_${DESKTOP_ARCH}.app.tar.gz"
  else
    desktop_asset="Orqella.Desktop_${DESKTOP_VERSION}_${DESKTOP_ARCH}.AppImage"
  fi
  desktop_base="https://github.com/${REPO}/releases/download/desktop-v${DESKTOP_VERSION}"
  desktop_url="${desktop_base}/${desktop_asset}"
fi

print_plan() {
  printf 'Platform: %s %s\n' "$os" "$arch"
  printf 'Daemon:   %s\n' "$DAEMON_VERSION"
  printf '          %s\n' "$daemon_url"
  if [ "$INSTALL_DESKTOP" = yes ]; then
    printf 'Desktop:  %s\n' "$DESKTOP_VERSION"
    printf '          %s\n' "$desktop_url"
  else
    printf 'Desktop:  skipped\n'
  fi
  if [ "$OPENCODE_MODE" = install ]; then
    printf 'OpenCode: run agent setup with --install-opencode --no-agent-harness\n'
  fi
  printf 'Install:  %s\n' "$INSTALL_DIR"
  if [ "$INSTALL_SERVICE" = yes ]; then
    printf 'Service:  per-user service\n'
  else
    printf 'Service:  skipped\n'
  fi
}

if [ "$DRY_RUN" = yes ]; then
  print_plan
  exit 0
fi

if [ ! -d "$INSTALL_DIR" ]; then
  mkdir -p "$INSTALL_DIR" || die "could not create $INSTALL_DIR"
fi

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1; exit}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1; exit}'
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$1" | awk '{print $NF; exit}'
  else
    die "no SHA-256 tool found (sha256sum, shasum, or openssl)"
  fi
}

verify_sha256() {
  file=$1
  expected=$2
  [ -n "$expected" ] || die "no checksum is published for $(basename "$file")"
  actual=$(sha256_file "$file")
  if [ "$actual" != "$expected" ]; then
    printf 'expected: %s\nactual:   %s\n' "$expected" "$actual" >&2
    die "checksum mismatch for $(basename "$file")"
  fi
}

# Bootstrap only from bytes pinned in this installer. The two release keys
# are independent of the verifier's distribution and of each other.
prepare_verifier() {
  if [ "$(minisign -v 2>/dev/null || true)" = "minisign 2.0.1" ]; then
    verifier=minisign
    return
  fi
  tool_url=https://github.com/jedisct1/minisign/releases/download/2.0.1/minisign-2.0.1
  verifier="$TMP_DIR/minisign"
  if [ "$os" = Darwin ]; then
    fetch "$tool_url-macos.zip" "$TMP_DIR/tool.zip"
    verify_sha256 "$TMP_DIR/tool.zip" ee31659a00637be255009ebfe056a3cd99d7fce08bc4e48dfdabf7e89c95aea6
    unzip -p "$TMP_DIR/tool.zip" minisign > "$verifier"
  else
    fetch "$tool_url-linux.tar.gz" "$TMP_DIR/tool.tar.gz"
    verify_sha256 "$TMP_DIR/tool.tar.gz" a6e6f0eb5affcd13b730fcd04acc0537c9260ef03eee0b510af2c35255c4273d
    tar -xOzf "$TMP_DIR/tool.tar.gz" minisign-linux/x86_64/minisign > "$verifier"
  fi
  chmod 700 "$verifier"
}

prepare_verifier
say "Authenticating Orqella $DAEMON_VERSION for $DAEMON_PLATFORM"
manifest="$TMP_DIR/ORQELLA_UPDATE.json"
fetch "$manifest_url" "$manifest"
fetch "$manifest_url.minisig" "$manifest.minisig"
comment=$("$verifier" -VHQ -P "$DAEMON_PUBLISHER" -m "$manifest" -x "$manifest.minisig") ||
  die "untrusted daemon manifest"
# Read only the exact, sorted, indented inventory produced by update-manifest.py.
# Reject missing or duplicate bindings and any change to the wire format.
daemon_digest=$(awk -F '"' -v asset="$daemon_asset" -v version="$DAEMON_VERSION" -v proof="$comment" '
  $0 == "  \"schema\": 2," { schema++ }
  $0 == "  \"channel\": \"stable\"," { channel++ }
  $0 == "  \"version\": \"" version "\"" { versions++ }
  $2 == "commit" && length($4) == 40 && $4 ~ /^[0-9a-f]+$/ { commit=$4; commits++ }
  $0 == "      \"name\": \"" asset "\"," {
    if (getline != 1 || $2 != "sha256" || length($4) != 64 || $4 !~ /^[0-9a-f]+$/) exit 1
    digest=$4; matches++
  }
  END {
    if (schema != 1 || channel != 1 || versions != 1 || commits != 1 || matches != 1 ||
        proof != "version:" version " commit:" commit " channel:stable") exit 1
    print digest
  }
' "$manifest") || die "daemon signature or inventory does not match the requested release"
fetch "$daemon_url" "$TMP_DIR/$daemon_asset"
verify_sha256 "$TMP_DIR/$daemon_asset" "$daemon_digest"

if [ "$INSTALL_DESKTOP" = yes ]; then
  say "Downloading Orqella Desktop $DESKTOP_VERSION"
  fetch "$desktop_url" "$TMP_DIR/$desktop_asset"
  fetch "$desktop_url.sig" "$TMP_DIR/desktop.sig"
  if [ "$os" = Darwin ]; then
    base64 -D < "$TMP_DIR/desktop.sig" > "$TMP_DIR/desktop.minisig"
  else
    base64 -d < "$TMP_DIR/desktop.sig" > "$TMP_DIR/desktop.minisig"
  fi
  comment=$("$verifier" -VHQ -P "$DESKTOP_PUBLISHER" -m "$TMP_DIR/$desktop_asset" -x "$TMP_DIR/desktop.minisig") ||
    die "untrusted Desktop archive"
  printf '%s\n' "$comment" | awk -F '\t' -v name="$desktop_asset" -v version="$DESKTOP_VERSION" '
    NR == 1 && NF == 3 && $1 ~ /^timestamp:[0-9]+$/ && $2 == "file:" name && $3 == "version:" version { ok=1 }
    END { exit !(NR == 1 && ok) }
  ' || die "Desktop signature does not match the requested installer and version"
fi

say "Installing the daemon to $INSTALL_DIR"
mkdir -p "$TMP_DIR/extract"
tar -xzf "$TMP_DIR/$daemon_asset" -C "$TMP_DIR/extract" || die "could not extract the daemon archive"
[ -f "$TMP_DIR/extract/orqella" ] || die "the daemon archive did not contain orqella"
cp "$TMP_DIR/extract/orqella" "$INSTALL_DIR/.orqella.$$"
chmod 0755 "$INSTALL_DIR/.orqella.$$"
mv -f "$INSTALL_DIR/.orqella.$$" "$INSTALL_DIR/orqella"

if [ "$INSTALL_DESKTOP" = yes ]; then
  if [ "$os" = Darwin ]; then
    say "Installing Orqella Desktop to ~/Applications"
    mkdir -p "$HOME/Applications" "$TMP_DIR/desktop"
    tar -xzf "$TMP_DIR/$desktop_asset" -C "$TMP_DIR/desktop" || die "could not extract the desktop app"
    app_src=$(find "$TMP_DIR/desktop" -maxdepth 2 -type d -name '*.app' | sed -n '1p')
    [ -n "$app_src" ] || die "the desktop archive did not contain an .app bundle"
    rm -rf "$HOME/Applications/Orqella Desktop.app"
    ditto "$app_src" "$HOME/Applications/Orqella Desktop.app" || die "could not copy Orqella Desktop.app"
    desktop_display="$HOME/Applications/Orqella Desktop.app"
  else
    say "Installing Orqella Desktop"
    data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
    app_dir="$data_home/orqella-desktop"
    app_path="$app_dir/orqella-desktop.AppImage"
    mkdir -p "$app_dir"
    cp "$TMP_DIR/$desktop_asset" "$app_path.new"
    chmod 0755 "$app_path.new"
    mv -f "$app_path.new" "$app_path"
    ln -sf "$app_path" "$INSTALL_DIR/orqella-desktop"

    icon_name=applications-internet
    if fetch "$BASE_URL/assets/icon-512.png" "$app_dir/orqella-desktop.png" 2>/dev/null; then
      icon_name="$app_dir/orqella-desktop.png"
    fi
    applications="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
    mkdir -p "$applications"
    cat > "$applications/orqella-desktop.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Orqella Desktop
Comment=Local-first apps, modules, and machines
Exec="$app_path" %U
Icon=$icon_name
Terminal=false
Categories=Utility;
StartupWMClass=orqella-desktop
EOF
    chmod 0644 "$applications/orqella-desktop.desktop"
    if command -v update-desktop-database >/dev/null 2>&1; then
      update-desktop-database "$applications" >/dev/null 2>&1 || true
    fi
    desktop_display="$app_path"
  fi
fi

DAEMON_BIN="$INSTALL_DIR/orqella"
[ -x "$DAEMON_BIN" ] || die "the daemon binary is missing at $DAEMON_BIN"
installed_version=$("$DAEMON_BIN" --version 2>/dev/null | awk '{print $2; exit}' || true)

# Explicit automation only. Do not infer consent to install the module.
if [ "$OPENCODE_MODE" = install ]; then
  say "Setting up OpenCode"
  set -- setup --install-opencode --no-agent-harness
  if [ "$INSTALL_SERVICE" = no ]; then
    set -- "$@" --no-restart
  fi
  if ! ORQELLA_INSTALLER=1 "$DAEMON_BIN" "$@"; then
    warn "OpenCode setup did not finish; retry with '$DAEMON_BIN $*'"
  fi
fi

service_state=skipped
if [ "$INSTALL_SERVICE" = yes ]; then
  manual_daemon=no
  if fetch_local "http://127.0.0.1:9477/healthz" >/dev/null 2>&1; then
    if [ "$os" = Linux ]; then
      systemctl --user is-active --quiet orqella.service 2>/dev/null || manual_daemon=yes
    else
      launchctl print "gui/$(id -u)/com.orqella.daemon" >/dev/null 2>&1 || manual_daemon=yes
    fi
  fi

  if [ "$manual_daemon" = yes ]; then
    service_state="skipped (another daemon is running)"
    warn "a daemon is already responding on port 9477 outside the per-user service."
    warn "stop it, then run '$DAEMON_BIN service install' to finish the service setup."
  else
    say "Installing the per-user service"
    if [ "$os" = Darwin ]; then
      launchctl bootout "gui/$(id -u)/com.orqella.daemon" 2>/dev/null || true
    fi
    if "$DAEMON_BIN" service install >/dev/null 2>&1; then
      service_state=installed
      if [ "$os" = Linux ] && command -v systemctl >/dev/null 2>&1; then
        systemctl --user restart orqella.service >/dev/null 2>&1 || true
      elif [ "$os" = Darwin ]; then
        launchctl kickstart -k "gui/$(id -u)/com.orqella.daemon" >/dev/null 2>&1 || true
      fi
      say "Waiting for the daemon"
      attempt=0
      healthy=no
      while [ "$attempt" -lt 30 ]; do
        if fetch_local "http://127.0.0.1:9477/healthz" >/dev/null 2>&1; then
          healthy=yes
          break
        fi
        attempt=$((attempt + 1))
        sleep 0.5
      done
      if [ "$healthy" != yes ]; then
        warn "the daemon did not become healthy on port 9477 yet; check '$DAEMON_BIN doctor'"
      fi
    else
      service_state="not installed"
      warn "could not install the per-user service; start it with '$DAEMON_BIN serve'"
    fi
  fi
fi

printf '\n'
printf 'Orqella %s is installed.\n' "${installed_version:-$DAEMON_VERSION}"
printf '  daemon     %s\n' "$DAEMON_BIN"
if [ "$INSTALL_DESKTOP" = yes ]; then
  printf '  desktop    %s\n' "$desktop_display"
fi
if [ "$INSTALL_SERVICE" = yes ]; then
  printf '  service    %s\n' "$service_state"
fi
printf '\n'

case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    printf 'Add %s to PATH to run orqella from a new shell:\n' "$INSTALL_DIR"
    printf '  export PATH="%s:$PATH"\n' "$INSTALL_DIR"
    printf 'Add that line to ~/.profile, ~/.bashrc, or ~/.zshrc to keep it.\n\n'
    ;;
esac

existing=$(command -v orqella 2>/dev/null || true)
if [ -n "$existing" ] && [ "$existing" != "$DAEMON_BIN" ]; then
  warn "another orqella is earlier in PATH: $existing"
  warn "remove it or put $INSTALL_DIR first so the new install is used."
fi

if [ "$service_state" = skipped ] || [ "$service_state" = "not installed" ]; then
  printf 'If the daemon is not running, run "orqella serve" and leave that terminal open.\n'
  printf 'Use a separate terminal for other commands.\n'
fi
if [ "$INSTALL_DESKTOP" = yes ]; then
  printf 'Launch Orqella Desktop or run "orqella open" to open the dashboard.\n'
else
  printf 'Run "orqella open" to open the dashboard.\n'
fi
printf 'On first launch, you can set up AI tools and Tailscale remote access or skip both.\n'
