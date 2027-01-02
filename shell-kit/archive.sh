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
# Copy only reviewed source content. Generated caches and local junk are
# excluded at staging so ignored files cannot change the signed archive bytes.
stage_dir() {
  src=$1
  dst=$2
  mkdir -p "$dst"
  tar --exclude='__pycache__' --exclude='*/__pycache__' \
      --exclude='*.pyc' --exclude='*.pyo' --exclude='.DS_Store' --exclude='*/.DS_Store' \
      --exclude='*.log' --exclude='*/*.log' --exclude='node_modules' --exclude='*/node_modules' \
      --exclude='*.orqella-module.zip' --exclude='*/*.orqella-module.zip' \
      -C "$src" -cf - . | tar -C "$dst" -xf -
}
cp kit.js kit.d.ts surfaces.js surfaces.d.ts broker.js broker.d.ts origins.js origins.d.ts recording.js recording.d.ts \
  apps.js apps.d.ts workspace.js workspace.d.ts admin.js admin.d.ts destinations.js destinations.d.ts \
  recovery-store.js recovery-store.d.ts checkpoints.js checkpoints.d.ts package.json README.md \
   ../docs/MODULE_SPEC.md ../docs/HOST_API.md ../docs/MODULE_REPOS.md ../docs/HOME_APPS.md \
   ../docs/THEME.md ../docs/SIGNING.md ../docs/RECOVERY.md ../docs/WINDOWS_SIGNING.md ../LICENSE ../NOTICE PROVENANCE.md "$tmp/"
stage_dir starter "$tmp/starter"
cp kit.js "$tmp/starter/"
stage_dir conformance "$tmp/conformance"
stage_dir ../docs/shell "$tmp/shell"
# The extracted runtime guide sits beside the canonical reference pages.
for file in SHELL RELEASE; do
  sed 's|([.][.]/shell-kit/README[.]md|(README.md|g' "../docs/$file.md" > "$tmp/$file.md"
done
stage_dir ../examples/atlas "$tmp/examples/atlas"
node ../contracts/shell/compile.mjs "$tmp/contracts"
node "$tmp/conformance/boundaries.mjs" kit
node ../contracts/shell/offline-links.mjs "$tmp"
tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner --mode=u=rwX,go=rX -C "$tmp" -cf "$out/kit.tar" .
gzip -n -c "$out/kit.tar" > "$out/$archive"
rm "$out/kit.tar"
cd "$out"
sha256sum "$archive" > "$archive.sha256"
