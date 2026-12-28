#!/bin/sh
# Build with GNU tar from the core checkout. No runtime package manager.
set -eu
cd "$(dirname "$0")"
version=$(node -p 'require("./package.json").version')
node --input-type=module -e 'import { version } from "./kit.js"; if (version !== process.argv[1]) process.exit(1)' "$version"
out=${1:-../target/shell-kit}
mkdir -p "$out"
archive="orqella-shell-kit-$version.tar.gz"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp -R kit.js kit.d.ts surfaces.js surfaces.d.ts broker.js broker.d.ts origins.js origins.d.ts recording.js recording.d.ts \
  apps.js apps.d.ts workspace.js workspace.d.ts admin.js admin.d.ts package.json README.md starter conformance \
   ../docs/MODULE_SPEC.md ../docs/HOST_API.md ../docs/MODULE_REPOS.md ../docs/HOME_APPS.md \
  ../docs/THEME.md ../docs/SIGNING.md ../docs/RECOVERY.md ../docs/WINDOWS_SIGNING.md ../LICENSE ../NOTICE PROVENANCE.md "$tmp/"
cp kit.js "$tmp/starter/"
cp -R ../docs/shell "$tmp/shell"
# Recovery includes operator instructions. Keep the cross-links usable
# offline and identify checkout-only scripts without shipping executables.
mkdir -p "$tmp/rendezvous/mailbox" "$tmp/rendezvous/relay"
sed -e 's|(\.\./rendezvous/|(rendezvous/|g' \
    -e 's|\[\([^]]*\)\](\.\./\(tests/private/[^)]*\))|\1 (Core: \2)|g' \
    -e 's|\[workflow\](\.\./\.github/workflows/private.yml)|workflow (Core: .github/workflows/private.yml)|g' \
    ../docs/PRIVATE_ROUTES.md > "$tmp/PRIVATE_ROUTES.md"
for file in README.md mailbox/WIRE.md relay/README.md; do
  sed 's|/docs/PRIVATE_ROUTES.md|/PRIVATE_ROUTES.md|g' "../rendezvous/$file" > "$tmp/rendezvous/$file"
done
# The extracted runtime guide sits beside the canonical reference pages.
for file in SHELL RELEASE; do
  sed 's|([.][.]/shell-kit/README[.]md|(README.md|g' "../docs/$file.md" > "$tmp/$file.md"
done
mkdir "$tmp/examples"
cp -R ../examples/atlas "$tmp/examples/"
node ../contracts/shell/compile.mjs "$tmp/contracts"
node "$tmp/conformance/boundaries.mjs" kit
node ../contracts/shell/offline-links.mjs "$tmp"
tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner --mode=u=rwX,go=rX -C "$tmp" -cf "$out/kit.tar" .
gzip -n -c "$out/kit.tar" > "$out/$archive"
rm "$out/kit.tar"
cd "$out"
sha256sum "$archive" > "$archive.sha256"
