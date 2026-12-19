#!/usr/bin/env bash
# Verify the signed update manifest for the revision being released.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ARCHIVE_DIR="${ARCHIVE_DIR:?set ARCHIVE_DIR to the final daemon builds}"
MANIFEST="$ARCHIVE_DIR/ORQELLA_UPDATE.json"
SIGNATURE="$MANIFEST.minisig"
PUBLIC_KEY="${ORQELLA_UPDATE_PUBLIC_KEY:-${MINISIGN_PUBLIC_KEY:-}}"

if [[ ! -f "$MANIFEST" || ! -f "$SIGNATURE" ]]; then
  echo "missing $MANIFEST or $SIGNATURE; run scripts/release-sign.sh first" >&2
  exit 1
fi
if [[ -z "$PUBLIC_KEY" ]]; then
  echo "set ORQELLA_UPDATE_PUBLIC_KEY to the minisign public key (or a .pub path)" >&2
  exit 1
fi
if ! command -v minisign >/dev/null 2>&1; then
  echo "minisign was not found; install it before verifying a release" >&2
  exit 1
fi

key_file=""
cleanup() {
  if [[ -n "$key_file" ]]; then rm -f "$key_file"; fi
}
trap cleanup EXIT

if [[ -f "$PUBLIC_KEY" ]]; then
  key_file="$(mktemp)"
  cp "$PUBLIC_KEY" "$key_file"
elif [[ "$PUBLIC_KEY" == untrusted\ comment:* ]]; then
  key_file="$(mktemp)"
  printf '%s\n' "$PUBLIC_KEY" >"$key_file"
else
  key_file="$(mktemp)"
  printf 'untrusted comment: Orqella update key\n%s\n' "$PUBLIC_KEY" >"$key_file"
fi

[[ $(sed -n '2p' "$key_file") =~ ^U0[wxyz][A-Za-z0-9+/]{53}$ ]] || { echo "expected a Minisign 2 SLH-DSA key" >&2; exit 1; }
minisign -VHm "$MANIFEST" -x "$SIGNATURE" -p "$key_file"

commit="$(git -C "$ROOT" rev-parse "${COMMIT:-HEAD}^{commit}")"
declared="$(git -C "$ROOT" show "$commit:Cargo.toml" | sed -n 's/^version = "\(.*\)"/\1/p' | head -1)"
if [[ "${VERSION:-$declared}" != "$declared" ]]; then
  echo "tag version differs from the release commit" >&2
  exit 1
fi
for path in "$MANIFEST" "$SIGNATURE"; do
  [[ ! -L $path && $(wc -c < "$path") -le 262144 ]] || exit 1
done
# The updater checks the signed comment as well as the JSON version.
test "$(sed -n '3p' "$SIGNATURE")" = "trusted comment: version:$declared commit:$commit channel:${CHANNEL:-stable}"
python3 "$ROOT/scripts/update-manifest.py" verify "$ARCHIVE_DIR" "$declared" "$commit" "${CHANNEL:-stable}"
