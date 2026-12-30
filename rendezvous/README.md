# Freenet mailbox adapter

This standalone executable speaks the native WebSocket protocol to a local
Freenet Core node. Build instructions and enrollment: [Private routes](../docs/PRIVATE_ROUTES.md).
The helper and the contract each have their own lockfile. Neither is part of
the Core or Desktop Cargo dependency graph. The build creates `register.wasm`
locally and embeds it only in `orqella-freenet`. The contract bytes **must**
match across installations: the code participates in the mailbox address.
Changing the compiler, contract or dependencies requires checking the digest
and coordinating a protocol cutover.

**Preview upgrade:** The old `0cb8a295…` build embedded local paths.
`build-contract` now remaps registry and toolchain paths and verifies
`25f1455ec2c94cb61f3295dfbbebf6032dcc13bc92930f05f5fc3f8c327ce94f`.
Update all helpers used for a pair together, including the one beside
`oq-mailbox`. Mixed builds use different registers and will time out.
Keep the pairing, counters and credentials. Let pending negotiations
finish first. No change is needed to the node or the relay.

## Adapter protocol

After starting a Freenet **network** node on demand, run
`orqella-freenet wait-peer 7509` with the actual loopback API port. It
waits up to 25 seconds for the node to report a connected peer. Exit 0
means at least one connection was reported; any other exit means stop
and check the node before login. It reads no input, writes no contract,
prints no addresses and does not start a node. It cannot establish that
the other device is reachable. Skip this optional check for local-only
nodes. Never use it to decide whether to repeat a previous publication.

`orqella-freenet check-ring 7509` takes one additional diagnostic sample
on the local network node. It compares `ConnectedPeers` with the ring
connections in `NodeDiagnostics`. It requests network information only,
with a fixed unrelated contract filter because an empty filter would
enumerate hosted contracts. It reads no stdin, emits no peer data, and
has a two-second timeout.

| Exit | Meaning |
| --- | --- |
| 0 | At least one peer ID and socket address appear together in both local views. |
| 2 | The queries succeeded but had no matching connection, including empty views. |
| 1 | Invalid arguments, timeout or an unusable response. |

The samples are successive and can differ during a connection change.
A match can be for a different neighbor than the one you need. It says
nothing about the freshness of a particular register. Use the check
manually during maintenance; regular GETs and PUTs never run it.

With no arguments the helper implements the normal register protocol:

One operation per process, binary stdin/stdout, integers big-endian. Read
through EOF: ASCII `OQR2`, local API port (u16), ML-DSA-65 verification key
(1,952 bytes), selector (32 bytes), then optionally one sealed register value
(at most 16,384 bytes). No state means GET with subscription. Otherwise PUT
the supplied state. Each reply is a u16 size followed by that many bytes.
PUT succeeds on exactly one empty frame, EOF and successful exit. A subscription can yield
several frames, including a notification before its GET result. Core independently
authenticates and decrypts each record. For GET only, length `0xffff` with
no payload, EOF and successful exit indicates an explicit `NotFound` for
the requested instance. No other error implies absence. Older readers
already reject lengths above 16,384 and will resubscribe. The separate
[restricted mailbox](mailbox/WIRE.md) translates a miss into HTTP 204.
An empty update delta carries no change and emits no frame. An empty GET
state is invalid. EOF or timeout means the operation ended;
the caller decides when to subscribe again. Never log raw frames or SDP.

The contract accepts signed full records both as state and as deltas. It
checks the selector, framing, signature and size, and orders records by
sequence with a bytewise tie break. It cannot enforce expiry or secrecy.
Core saves the high-water mark before acting on a new offer. An offer uses
the zero selector; an answer uses SHA-256 of the fresh encrypted offer nonce.
Stale, duplicate, misdirected or expired data cannot authorize a session.

## Distribution boundary

The adapter and contract source here are MIT. Both use `freenet-stdlib`
and its macros (LGPL-3.0-only). Keep these independent builds out of the
standard Core/desktop packages. Review licensing, notices, corresponding
source and rebuild/relink requirements before distributing either executable
or WASM, including deployment to a public overlay. The local build script
does not authorize redistribution or change the project's license policy.

### Prepare an offline source review

On Linux, with Git, GNU tools, Python 3.11+, the Rust toolchain from
`docs/PRIVATE_ROUTES.md` and the locked dependencies cached, run from
the repository root. Use two new directories outside the checkout:

```sh
bash rendezvous/review-source /path/to/review /path/to/spdx
bash /path/to/review/rebuild-review /path/to/build
# Optional: check optimized Linux binaries in a different, new directory.
bash /path/to/review/rebuild-review /path/to/optimized release
```

Provide the standard `Apache-2.0.txt`, `GPL-3.0-only.txt` and `LGPL-3.0-only.txt` texts in
the second argument to `review-source` (default `/usr/share/licenses/spdx`).
If the local Cargo cache lacks a target-specific crate, fetch all three
locked dependency sets first with `cargo fetch --locked --manifest-path`
and each of `rendezvous/Cargo.toml`, `rendezvous/contract/Cargo.toml` and
`rendezvous/mailbox/Cargo.toml`. The review scripts do not fetch dependencies.

The first script exports the committed adapter, contract and mailbox
sources, their lockfiles, vendored dependencies, license texts, toolchain
versions and checksums. `REVIEW.json` indexes manifest declarations and
possible notice files, including those nested inside crates. For crates
without notice files it also lists Rust files with a copyright line in
the first 4 KiB. Inspect
license exceptions, copyright headers and missing notices manually. The
lockfiles include optional dependencies and other target platforms.

`rendezvous/notices/index.toml` records upstream supplements for files
absent from the locked packages. The source review checks the crate
revisions against `.cargo_vcs_info.json`, checks the supplemental file
digests and verifies the AWS-LC parent license and its references. The
FlatBuffers, Freenet macros and Valuable texts come from the roots of
their respective repositories. Four more come from the exact AWS-LC
submodule revision; AWS-LC places GoogleTest and Wycheproof under testing
and build tooling. On updates, check the gitlink and source paths again
and preserve the upstream bytes. Keep the vendored crates unchanged.

The second script verifies the files and builds from a separate copy with
an empty Cargo home. It checks the exact release contract digest before
embedding that contract in the helper. Both native builds default to debug.
They remap Rust source, vendor, target and toolchain paths to avoid embedding
local directory names in diagnostics. To check reproducibility, rebuild two
copies of the same export in different directories using the same toolchain,
platform and `release` mode. Compare `operator-review/SHA256SUMS` and check
each directory separately. Only the register digest is a protocol requirement.
`COMPILED.json` in the build directory adds the Cargo target kinds observed
for each package in those three builds. An empty `compiled` object means
the package did not appear in their compiler output. Build scripts and
procedural macros are included. This inventory cannot establish which
code was linked, account for nested native dependencies or cover other
platforms and features. Keep the raw `.jsonl` files local: they contain
absolute paths.

Each rebuild creates a private `operator-review/` directory under its output.
It stages the exact helper and mailbox reported by Cargo, the checked contract,
wire instructions, a loopback-only nginx example, the optional offline
[phone setup script](mailbox/WIRE.md#prepare-one-phone-offline), source revision, build toolchain, license texts and
`COMPILED.json`. `NOTICE-REVIEW.txt` gathers candidate notices from the
compiled packages and flags missing files for manual review. It includes
Rust copyright lines for packages without notice files and checks explicit
`See third_party/…/LICENSE.` references. Supplemental texts appear separately
with pinned source URLs for compiled packages. The source review also
retains supplements for packages absent from compiler output. Inspect
`REVIEW:` lines and compare the inventory with the matching source and
upstream licenses. Even a report without warnings cannot establish that all
transitive notices, corresponding source and relinking obligations are met.

From `operator-review/`, run `sha256sum -c SHA256SUMS`. Compare
`SOURCE-MANIFEST.sha256` with the digest of `SHA256SUMS` in the original
source review directory. Retain that full directory separately for rebuilding.
The staged files are for local validation only. They contain no active
configuration or generated credentials. The `release` argument selects
optimization only; it does not sign, publish or install anything.

Use a trusted local review directory. The checksum list detects accidental
changes and does not authenticate a downloaded source bundle. No Freenet
node, Core, relay, system compiler or installed service is included. This
is a local rebuild check; distribution review is still required.

### Rebuild with locally modified Freenet libraries

For a replacement build, first verify the original export as above. Keep it
intact. From its root, open a fresh Bash session for these steps:

```bash
set -euo pipefail
umask 077
work=$(mktemp -d)
work=$(realpath "$work")
echo "$work"
mkdir "$work"/{local,source,cargo}
cp -R rendezvous "$work/source/"
cp -R vendor/{freenet-macros-0.3.2,freenet-stdlib-0.12.4} "$work/local/"
export CARGO_HOME="$work/cargo" CARGO_TARGET_DIR="$work/target" CARGO_NET_OFFLINE=true
src="$work/source/rendezvous"
for dir in "$src" "$src/contract"; do
  cat >> "$dir/Cargo.toml" <<TOML

[patch.crates-io]
freenet-macros = { path = "$work/local/freenet-macros-0.3.2" }
freenet-stdlib = { path = "$work/local/freenet-stdlib-0.12.4" }
TOML
done
```

Make the library changes in `"$work/local"` and keep both versions compatible
with the manifests. Stay in the export root so its `.cargo/config.toml` selects
the offline vendor tree. Resolve each modified manifest once:

```bash
for dir in "$src" "$src/contract"; do
  cargo metadata --offline --format-version 1 --manifest-path "$dir/Cargo.toml" >/dev/null
done
```

Compare each new `Cargo.lock` with its exported counterpart. For a change
without new dependencies, expect only the two local packages to lose their
registry source and checksum. Review any other differences before building.
Normalize both library paths as in `build-contract`:

```bash
flags=("--remap-path-prefix=$work/local=/crates" "--remap-path-prefix=$PWD/vendor=/crates"
       "--remap-path-prefix=$(rustc --print sysroot)=/toolchain")
CARGO_ENCODED_RUSTFLAGS=$(IFS=$'\x1f'; echo "${flags[*]}") \
  cargo build --frozen --release --target wasm32-unknown-unknown --manifest-path "$src/contract/Cargo.toml"
wasm="$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/orqella_contact_contract.wasm"
sha256sum "$wasm"
```

Compare the digest with `build-contract`. Different contract bytes select
different mailboxes. A changed contract requires a separately coordinated
protocol and matching helpers on both ends. Keep it isolated from existing
pairings. After reviewing the result, embed that local contract and rebuild:

```bash
install -m 600 "$wasm" "$src/register.wasm"
cargo build --frozen --manifest-path "$src/Cargo.toml"
cargo test --frozen --manifest-path "$src/contract/Cargo.toml"
cargo test --frozen --manifest-path "$src/Cargo.toml"
```

The modified helper is `"$CARGO_TARGET_DIR/debug/orqella-freenet"`. Test it
in a fresh environment. The original checksums and compiled-package report
apply only to the original build. Record the changes and review the modified
source, outputs and notices separately.
