#!/usr/bin/env bash
# Sign the daemon update manifest for the current release commit.
#
# ARCHIVE_DIR must contain the final, reviewed daemon builds. Never sign a
# checksum list obtained from the release server in place of those builds.
#
# In CI, set MINISIGN_PASSWORD to the secret-key passphrase. The script signs
# on a pseudo-terminal because minisign has no non-interactive password input.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="${VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)}"
COMMIT="${COMMIT:-$(git -C "$ROOT" rev-parse HEAD)}"
CHANNEL="${CHANNEL:-stable}"
ARCHIVE_DIR="${ARCHIVE_DIR:?set ARCHIVE_DIR to the final daemon builds}"
OUT="$ARCHIVE_DIR/ORQELLA_UPDATE.json"
KEY="${MINISIGN_SECRET_KEY:-${1:-}}"

if [[ -z "$VERSION" ]]; then
  echo "could not determine the release version" >&2
  exit 1
fi
if [[ -z "$KEY" ]]; then
  cat >&2 <<'EOF'
Set MINISIGN_SECRET_KEY (or pass the secret-key path as the first argument).

The key must stay offline. Generate it once with:

  minisign -G -p orqella-update.pub -s orqella-update.key

Commit only the public key or publish it with the release notes. Back up the
secret key offline; losing it means users cannot verify future updates.
EOF
  exit 1
fi
if ! command -v minisign >/dev/null 2>&1; then
  echo "minisign was not found; install it before signing a release" >&2
  exit 1
fi
if [[ -e "$OUT" || -e "$OUT.minisig" ]]; then
  echo "refusing to overwrite existing manifest or signature in $ARCHIVE_DIR" >&2
  exit 1
fi

python3 "$ROOT/scripts/update-manifest.py" create "$ARCHIVE_DIR" "$VERSION" "$COMMIT" "$CHANNEL"

trusted="version:$VERSION commit:$COMMIT channel:$CHANNEL"
if [[ -n "${MINISIGN_PASSWORD:-}" ]]; then
  # CI has no controlling terminal; answer minisign's passphrase prompt on a
  # pty. The password stays in the environment and out of the command line.
  MINISIGN_PASSWORD="$MINISIGN_PASSWORD" \
    python3 "$ROOT/scripts/minisign-sign.py" "$KEY" "$OUT" "$trusted"
else
  minisign -S -s "$KEY" -m "$OUT" -x "$OUT.minisig" -t "$trusted"
fi

echo "Signed release $VERSION for commit $COMMIT. Verify before attaching $OUT and $OUT.minisig."
