#!/usr/bin/env bash
# Build and install Orqella for the current user on Linux.
#
#   ./install-linux.sh [--no-agent-harness] [--opencode|--no-opencode]
#
# The Agent Harness module is installed by default. Use --no-agent-harness to
# skip it. When no coding agent is found, the installer offers OpenCode; use
# --opencode for unattended installs, or --no-opencode to skip the offer.
set -euo pipefail
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

install_agent_harness=yes
[ -n "${ORQELLA_NO_AGENT_HARNESS:-}" ] && install_agent_harness=no
opencode_mode="${ORQELLA_OPENCODE:-ask}"
for arg in "$@"; do
  case "$arg" in
    --no-agent-harness) install_agent_harness=no ;;
    --opencode) opencode_mode=install ;;
    --no-opencode) opencode_mode=skip ;;
    *)
      echo "usage: $0 [--no-agent-harness] [--opencode|--no-opencode]" >&2
      exit 2
      ;;
  esac
done
case "$opencode_mode" in
  ask|install|skip) ;;
  1|yes|true) opencode_mode=install ;;
  0|no|false) opencode_mode=skip ;;
  *)
    echo "ORQELLA_OPENCODE must be ask, install, or skip" >&2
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

# Setup stops and restarts an existing managed daemon itself before changing
# the module store and config.
setup_args=()
if [[ "$install_agent_harness" == no ]]; then
  setup_args+=(--no-agent-harness)
fi
if [[ "$opencode_mode" == install ]]; then
  setup_args+=(--install-opencode)
elif [[ "$install_agent_harness" == yes && "$opencode_mode" == ask ]] \
  && "$ORQELLA" setup --needs-opencode >/dev/null 2>&1; then
  answer=
  prompted=no
  if [[ -t 0 ]]; then
    prompted=yes
    echo
    echo "No coding agent was detected."
    read -r -p "Install OpenCode now and use its default free model? [Y/n] " answer
  fi
  if [[ "$prompted" == yes ]]; then
    case "${answer:-y}" in
      y|Y|yes|YES) setup_args+=(--install-opencode) ;;
    esac
  fi
fi

if [[ "$install_agent_harness" == yes || "$opencode_mode" == install ]]; then
  echo "==> Setting up the agent workspace"
  if ! ORQELLA_INSTALLER=1 "$ORQELLA" setup "${setup_args[@]}"; then
    echo "warning: agent workspace setup did not finish; run '$ORQELLA setup' later." >&2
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
    echo "Orqella is running: $ORIGIN"
    echo
    if "$ORQELLA" tailnet check --help >/dev/null 2>&1; then
      "$ORQELLA" tailnet check || true
    fi
    exit 0
  fi
  sleep 0.5
done

echo "The daemon did not become healthy at $HEALTH_URL" >&2
journalctl --user -u orqella.service -n 30 --no-pager >&2 || true
exit 1
