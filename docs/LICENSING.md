# Licensing

Orqella core and the native desktop client are open source.

## Core — MIT

The Orqella core and the native desktop client are licensed under the MIT
License. See [`LICENSE`](../LICENSE) and [`client/LICENSE`](../client/LICENSE).

This covers the daemon, dashboard, desktop client, CLI tools, module runtime,
Tailscale browser gateway, local installers, packaging, and core documentation.

Native iOS and Android application shells are maintained in a separate private
repository and are not covered by the core MIT license. The public website
source and deployment pipeline are maintained separately and have their own
license. First-party modules are separate repositories and carry their own
licenses.

## Optional private connectivity builds

The separate Freenet helper and WASM contract use LGPL-3.0-only dependencies.
See the [distribution boundary](../rendezvous/README.md#distribution-boundary)
before packaging. The [offline source review](../rendezvous/README.md#prepare-an-offline-source-review)
collects the helper, contract and mailbox dependency sources for inspection
and a separate rebuild. The independent [one-pair relay](../rendezvous/relay/README.md)
uses Go and Pion. Its build collects dependency licenses, notices and patents
from the selected modules alongside the project license. Review the resulting
bundle and any nested licensing obligations before distribution. None of
these preview builds are included in the standard installer.

### Private Linux release rehearsal

Use a clean, trusted Core checkout and the toolchains from
[Private routes](PRIVATE_ROUTES.md#check-compatibility-before-sharing-a-build).
Cache all three Rust dependency sets and the relay's Go modules first.
Use the checksum-pinned Minisign 2.0.1 from `scripts/ci-minisign.sh`
and the three SPDX v3.25.0 texts from the read-only
[private workflow](../.github/workflows/private.yml). As an unprivileged user:

```sh
python3 tests/private/test_review.py
bash tests/private/review /absolute/new-review-directory /absolute/spdx-directory
```

The rehearsal rebuilds two source exports in separate directories and
compares the file inventories, optimized packages and relay. It checks
the fixed register, compiled dependency lists, license texts and notices.
It rejects extra package files, changed files, symlinks, missing notices,
and Freenet crates in Core, Desktop or the mailbox lockfile. Set
`OQ_TEST_NGINX` to check the generated proxy templates with a trusted
test executable. The review consumes local builds only.

`review.json` records the exact Core revision, client pins, package
manifest hashes, compiled counts and relay modules. `test.pub` verifies
the disposable test signature only. Anyone can make another such pair;
never add it to trusted keys or use it as publisher evidence. The
workflow cannot publish, request signing secrets, or lift the hold.

Before redistribution, independent reviewers must assess the complete
source and notices, nested licenses, installation and library replacement
instructions, and any changed contract address. Security review must
cover grant scope, credential handling, revocation, uncertain publication,
reconnect without replay, untrusted operators and browser isolation.
Record reviewer identity, findings and disposition against the exact
revision and package hashes outside the package. Recheck advisories,
supported device behavior, signed upgrades and rollback before a release.
Use only the existing protected tag workflows for release signing.
