#!/usr/bin/env bash
# Build and install Orqella for the current user on Linux.
#
#   ./install-linux.sh [--opencode]
#
# AI and remote access are optional first-launch choices. Only explicit
# --opencode or ORQELLA_OPENCODE=install requests OpenCode during installation.
set -euo pipefail
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

opencode_mode="${ORQELLA_OPENCODE:-skip}"
for arg in "$@"; do
  case "$arg" in
    --no-agent-harness) ;; # Deprecated: already skipped.
    --opencode) opencode_mode=install ;;
    --no-opencode) opencode_mode=skip ;; # Deprecated environment override.
    *)
      echo "usage: $0 [--opencode]" >&2
      exit 2
      ;;
  esac
done
case "$opencode_mode" in
  install|1|yes|true) opencode_mode=install ;;
  skip|ask|0|no|false) opencode_mode=skip ;;
  *)
    echo "ORQELLA_OPENCODE must be install or skip (legacy ask means skip)" >&2
    exit 2
    ;;
esac

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "install-linux.sh supports Linux only." >&2
  exit 1
fi
if ! command -v cargo >/dev/null 2>&1; then
  echo "cargo was not found. Install Rust from https://rustup.rs and try again." >&2
  exit 1
fi

echo "==> Installing orqella into ${CARGO_HOME:-$HOME/.cargo}/bin"
cargo install --path . --locked --force

ORQELLA="${CARGO_HOME:-$HOME/.cargo}/bin/orqella"
if [[ ! -x "$ORQELLA" ]]; then
  echo "expected the installed binary at $ORQELLA but it is missing." >&2
  exit 1
fi

if [[ "$opencode_mode" == install ]]; then
  echo "==> Setting up OpenCode"
  if ! ORQELLA_INSTALLER=1 "$ORQELLA" setup --install-opencode --no-agent-harness; then
    echo "warning: OpenCode setup did not finish; run '$ORQELLA setup --install-opencode --no-agent-harness' later." >&2
  fi
fi

ORIGIN="$("$ORQELLA" open --no-open 2>/dev/null || true)"
ORIGIN="${ORIGIN:-http://orqella.localhost:9477}"
HEALTH_URL="${ORIGIN%/}/healthz"

echo "==> Installing orqella.service"
"$ORQELLA" service install
systemctl --user restart orqella.service

echo "==> Waiting for $HEALTH_URL"
for ((attempt = 0; attempt < 30; attempt++)); do
  if curl -fsS --max-time 2 "$HEALTH_URL" >/dev/null 2>&1; then
    echo
    echo "Orqella is running. Run 'orqella open' to open the dashboard."
    echo "On first launch, you can set up AI tools and Tailscale remote access or skip both."
    exit 0
  fi
  sleep 0.5
done

echo "The daemon did not become healthy at $HEALTH_URL" >&2
journalctl --user -u orqella.service -n 30 --no-pager >&2 || true
exit 1
