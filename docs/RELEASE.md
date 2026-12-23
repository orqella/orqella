# Release checklist

## Publisher migration

Linux CI pins Minisign 2.0.1 by SHA-256. Keep the explicit `-x FILE.minisig`
for both signing and verification: SLH-DSA otherwise uses a different suffix.
Desktop uses the existing base64 `.sig` envelope and exact signed version.
Only SLH-DSA-SHA2-128s publishers are accepted. This cutover requires a
fresh trusted installation; old clients cannot authenticate their successor.
Do not reissue an existing tag or use a bridge signature. Distribute the
new fingerprint independently. Review new dashboard publishers and module
keys explicitly. Re-enroll Home Screen identities without clearing app storage.

Candidate public inventory (2026-12-19; SHA-256 of each complete public file):

| Owner / use | Minisign ID | SHA-256 |
| --- | --- | --- |
| Core, official Dashboard and Kit | `2941C8198FAD6431` | `c880d3424be044d053235543e884217e7402c5d5c69926ef36c48aeb03a1aa1f` |
| Desktop | `423706C678A5C21F` | `be0e325c75f9d162f6659fe4bb729ee8fef5bfa2fef2718141eeba2e60070ea8` |
| Atlas | `7EF4F213CCE8B971` | `db42cf88411b7f93f1814c7c41181adcbdcd3612513e6fbf2d0088b1872f0557` |

The first-party module publisher is a separate ML-DSA-65 identity:
`ml-dsa-65:6fa5f2c2e015c1b052aca3d6eb2910de4b65a0fa00016fb398d3ee3468436a61`.
Verify each clean Git tree before tagging; update the public module index
only after its exact commits or archives are publicly available.

Before promotion, back up each encrypted secret key offline separately
from its passphrase. Record the custodian and recovery location privately,
rehearse restore with a signed test file, then provision the corresponding
protected release environment. Rotate with Minisign 2 `-G` (without `-E`).
Repeat installer and feed verification for each native platform. The
previous Kit 0.1.4 comparison fixture is pinned by archive digest only.

## Release workflows

Release tags are independent:

| Product | Tag | Workflow | Assets |
| --- | --- | --- | --- |
| Daemon / CLI | `v<version>` | `.github/workflows/release.yml` | Linux x86_64, macOS Intel/Apple Silicon, Windows x86_64, Windows combined setup, `install.sh` |
| Desktop | `desktop-v<version>` | `.github/workflows/release-desktop.yml` | Tauri bundles for Linux, macOS, Windows |
| Shell | `shell-v<version>` | `orqella-shell` `.github/workflows/release.yml` | Signed shell bundle, checksum, `ORQELLA_SHELL_V2.json` |
| Shell Kit and runner | `shell-kit-v<version>` | `.github/workflows/release-shell-kit.yml` | Versioned tarball, `.sha256` and `.sha256.minisig` |

In `orqella/orqella`, configure GitHub environment deployment rules with
tag patterns only. Keep the Core and Desktop signing keys separate.

| Environment | Allowed tags | Purpose |
| --- | --- | --- |
| `core-signing` | `v*`, `shell-kit-v*` | Core and Shell Kit publisher |
| `desktop-signing` | `desktop-v*` | Desktop updater publisher |
| `release` | `v*`, `desktop-v*` | Windows signing via Azure OIDC |

Daemon and Desktop workflows can also be dispatched manually with an existing tag. The version
in `Cargo.toml` (daemon) or `client/Cargo.toml` (desktop) must match the tag.
The daemon workflow publishes `SHA256SUMS.txt`; the desktop workflow adds
`SHA256SUMS.txt` after all matrix jobs finish. All daemon downloads stay in
an unpublished draft until the final four archives match a signed schema 2
manifest verified with the tagged `release/orqella-update.pub`. Sign in CI
or [offline](#offline-signing). Missing, incorrect or stale signatures block
the entire release. Never publish a draft manually or replace an existing release.

Desktop releases sign macOS with a Developer ID certificate and notarize with
Apple. Windows desktop bundles and the daemon/CLI Windows assets are signed
with Azure Artifact Signing; see `docs/WINDOWS_SIGNING.md` for the required
release environment secrets and variables. Tauri updater signing is separate
and uses `DESKTOP_MINISIGN_KEY_B64` and `DESKTOP_MINISIGN_PASSWORD`.
Use only `release-desktop.yml` to publish Desktop. Each platform uploads
its final files to one private draft after native checks, with a separate
hash receipt for the publishing job. That job verifies the original tag,
exact inventory, receipts and version-bound signatures using the Desktop
updater public key, then checks the combined `latest.json` and checksums
before publication. Rehearse with `bash tests/desktop-release.sh`. If a
draft fails verification, leave it unpublished. Never sign or replace Mac
archives on a public release. Ship corrections as a new Desktop version.

The shell repository runs its own release workflow. Pin an independently
buildable core commit with its existing embedded recovery copy and a Connect
commit. Use the daemon and SDK from that core revision. Verify the signed kit
and compare its runtime to the vendored files. The workflow verifies the tag
against `package.json`, builds the deterministic bundle, checks all browser
claims including Connect and simulates native clients. It signs
`ORQELLA_SHELL_V2.json` with minisign and publishes the archive, checksum,
and signature. Installed dashboards use their own approved product ID,
repository and key. The embedded update path requires the official binding;
review a fork or a changed binding separately. See [`SHELL.md`](SHELL.md).

The kit workflow checks the version in `shell-kit/package.json`, verifies
the previous stable kit **before extraction**, checks contract migrations,
and runs the no-checkout author job. The publishing job checks the tested
archive digest and signs its exact `sha256sum` line with the official
update key. It requires `MINISIGN_PRIVATE_KEY` and, for an encrypted key,
`MINISIGN_PASSWORD`. Verification uses `release/orqella-update.pub`.
There is no unsigned kit publication path. Run `bash tests/shell-kit-release.sh`
for an offline rehearsal with disposable keys. For a reviewed local build,
`MINISIGN_SECRET_KEY=/absolute/path/to/key bash scripts/shell-kit-sign.sh 0.1.0 target/shell-kit`
signs the same checksum once. Follow the [verification instructions](../shell-kit/README.md#verify-a-release)
against the three downloaded files before advancing any runtime pins.

Website CI, Pages and both mobile release workflows use the public core
commit in each consumer's `.github/platform.json`. In a clean recursive
checkout of that commit run `bash tests/check-client.sh connect ../website`
or `bash tests/check-client.sh mobile ../mobile`. Review the SHA-256 of
the uncompressed kit tar and each exact dashboard manifest when advancing
the pin. The check builds with the locked dependencies, verifies the kit
and package contents, runs the shipped adapters and rejects skipped tests.
These builds do not fetch release binaries.

For release acceptance, independently download the published daemon, kit
and dashboard packages. Verify the signed hashes and package manifests
before extraction or installation. Compare them to the approved candidates,
then repeat the [author walkthrough](shell/AUTHOR.md) without source
checkouts and the [client checks](../shell-kit/README.md#run-a-candidate-offline)
on the minimum and current supported platforms. Record actual Connect and
device results alongside simulations.

Expected secrets:

- Daemon update manifest: `MINISIGN_PRIVATE_KEY` and
  `MINISIGN_PASSWORD` to sign in CI. `MINISIGN_PRIVATE_KEY` is the secret-key
  file content or a base64-encoded copy; the password may be empty when the
  key is unencrypted.
- Shell: `MINISIGN_SECRET_KEY` in the `orqella-shell` repository matching
  `scripts/orqella-update.pub`, checked against core's official public key.
- macOS: `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`,
  `APPLE_SIGNING_IDENTITY`, `APPLE_API_KEY`, `APPLE_API_KEY_P8`,
  `APPLE_API_ISSUER`, `APPLE_TEAM_ID`
- Windows: `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID`
- Desktop updater: `DESKTOP_MINISIGN_KEY_B64`, `DESKTOP_MINISIGN_PASSWORD`

Windows signing also uses the `ARTIFACT_SIGNING_ENDPOINT`,
`ARTIFACT_SIGNING_ACCOUNT`, and `ARTIFACT_SIGNING_PROFILE` environment
variables. Sign final builds in CI or offline. The offline path never gives
CI the minisign secret key. Run the
[Windows signing smoke test](WINDOWS_SIGNING.md#signing-smoke-test) from a
reviewed tag after changing Azure credentials or roles.

## Local checks

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo audit
cargo deny check --hide-inclusion-graph
cargo build --release

# Optional Windows cross-check (requires cargo-xwin and the MSVC target):
cargo xwin clippy --target x86_64-pc-windows-msvc --all-targets -- -D warnings
cargo xwin build --release --target x86_64-pc-windows-msvc
```

macOS and Windows run workspace checks; platform-specific service behavior still
must be exercised on real machines before a release. Mobile release workflows
live in the private mobile repository.

## Dashboard release stop conditions

Before tagging, the release lead records the candidate commits (including
the embedded pin), artifact hashes, trusted public key fingerprints, supported
protocol ranges, suite version, device results, known limits and recovery
build. Keep a private pre-upgrade backup for each rehearsal hub. Run offline
with the update service unavailable as well as with signed releases. Record
the actual client and transport; a simulator cannot sign off a device.

| Stop promotion on | Owner responsible for correction and retest |
| --- | --- |
| Lost edits, changed grants, crossed publisher bindings, failed restore or rollback | Daemon storage and authorization maintainers |
| Credential disclosure, wrong destination, invalid signature or unverified archive | Security and release maintainers |
| Unreachable recovery, broken required client or lost connectivity on resume | Affected client or Connect maintainer and daemon recovery maintainer |
| Undocumented protocol change, missing required scenario, unsupported regression or stale generated file | Contract and Shell Kit maintainers |
| Startup or resource budget exceeded, or growing resources after disposal | Affected dashboard, kit and client maintainers |

Freeze promotion of affected artifacts and notify downstream maintainers.
Record only sanitized reproduction steps and the failing build identifiers.
Pause automatic application on rehearsal hubs, pin a working release or use
[embedded recovery](RECOVERY.md). For a broken client or gateway, return to
the last verified compatible build and reconnect explicitly. For a daemon
failure, stop the service, verify the recovery binary and restore a compatible
pre-upgrade backup on a disposable home first. Never replace the bytes at
an existing version. Re-run the failing case and affected matrix against the
replacement builds, including published-download verification after release.
The release lead records the results and obtains explicit sign-off before
resuming promotion.

## Cutting a release

For a new Windows pair, release Desktop first, [review and commit the
installer pin](WINDOWS_SIGNING.md#review-the-desktop-pair), then tag the
daemon. When reusing an existing Desktop release, test it against the new
daemon and commit a pin for that daemon version. Use the tag formats above
on the exact tested commits. Never reuse or move a published tag.

The website reads published GitHub releases through
`website/scripts/fetch_releases.py`; no version is hard-coded in the marketing site.

## Daemon release updates

Installed daemons update from GitHub Releases. `orqella update check` queries
`[update] repository` (default `orqella/orqella`) for the newest published
non-prerelease `v<version>` release, selects the archive for the current
platform, and compares its version to the running binary.

Review the machine, repository, version, signer and archive checksum. Pass
the returned `review` to `orqella update apply --review <review-id>`. It
rechecks that release, verifies the downloaded archive against the signed
hash, extracts the binary, replaces the running executable, and
restarts the per-user service. When no managed service is installed it starts
the updated daemon. It does not use git, Cargo, a checkout, or an installer
script.

Every update requires `ORQELLA_UPDATE.json` (schema 2) and
`ORQELLA_UPDATE.json.minisig`. The version must match the tag. `archives`
contains one `{name,sha256}` per final daemon archive. A version-only
signature or standalone `SHA256SUMS.txt` cannot authorize installation.
`[update] public_key` overrides `ORQELLA_UPDATE_PUBLIC_KEY` (environment,
then build); the official repository defaults to the embedded key.
Unmanaged daemons may require a manual restart followed by bare
`orqella update apply` to confirm health and finish the pending update.

Set `ORQELLA_GITHUB_TOKEN` in the daemon environment when GitHub API rate
limits are a concern.

Required release assets:

```text
orqella-<version>-linux-x86_64.tar.gz
orqella-<version>-macos-x86_64.tar.gz
orqella-<version>-macos-arm64.tar.gz
orqella-<version>-windows-x86_64.zip
Orqella-Setup-<version>-windows-x86_64.exe
install.sh
SHA256SUMS.txt
ORQELLA_UPDATE.json
ORQELLA_UPDATE.json.minisig
```

Every binary, combined setup and `install.sh` has an individual `.sha256`
file as well. The one-command installer consumes the archive's sidecar.

The Windows setup is a per-user NSIS installer that bundles the daemon with the
reviewed, checksum-pinned Desktop setup. It installs both apps, adds the
CLI to the user PATH, and registers the startup entry. If the exact pair
cannot be verified and bundled, stop publication of the entire daemon
release. The Windows archive binary and the
combined setup are Authenticode-signed with Azure Artifact Signing.

`install.sh` is the Linux/macOS one-command installer served at
`https://orqella.io/install.sh`. It resolves the latest daemon and desktop
releases, verifies both checksums, installs both apps for the current user
and registers the per-user service. Optional integrations belong to the
first authorized dashboard session. Publish the script as a
release asset and copy it into the website build with
`website/scripts/vendor_install.py`.

Unsigned releases are ineligible for daemon updates.

### CI signing

Add these repository secrets once (Settings → Secrets and variables → Actions):

- `MINISIGN_PRIVATE_KEY` — the minisign secret-key file, or its base64
- `MINISIGN_PASSWORD` — the key passphrase; leave empty for an unencrypted key

The private key may remain encrypted. The workflow writes it to a temporary
file, signs on a pseudo-terminal, and never prints the passphrase. Secrets are
available to tag and default-branch workflows, not fork pull requests, but any
workflow with access can read them; restrict who can push tags and edit
workflows. Push the reviewed tag only after the release checks and sign-off.

Build jobs upload binaries only to the draft and send checksum receipts to
the staging job. Staging checks all four builds and the combined installer
against their receipts, then adds the install script and checksums. When
configured, CI signs a fresh manifest over the verified archives. Publication
independently downloads the entire draft and checks the tag, draft ID, exact
asset set, staging digest, individual checksums, signature, signed version
comment, commit and archive hashes. A changed draft stops publication.
Run `bash tests/release-draft.sh` for a local rehearsal with synthetic assets
and disposable keys.

### Offline signing

Without `MINISIGN_PRIVATE_KEY`, staging leaves a draft and **Verify and
publish signed draft** fails until both proof files are present. Inspect
the run, review the staged binaries against their build receipts and transfer
the four final archives to the signing machine. Use a clean checkout of the
tag and the existing official key. Do not sign a downloaded checksum list.

```bash
export ARCHIVE_DIR=/path/to/reviewed-builds
scripts/release-sign.sh /offline/orqella-update.key
ORQELLA_UPDATE_PUBLIC_KEY=release/orqella-update.pub scripts/release-verify.sh
```

Transfer only the manifest and signature back. In the repository's release
editor, confirm the tag and draft ID match the staging run. Attach
`ORQELLA_UPDATE.json` and `ORQELLA_UPDATE.json.minisig` to that **draft**
and save it as a draft. In Actions, rerun only the failed publication job
in the original run. Never rebuild or replace a binary under the signature.
If the run expired or verification failed, stop and investigate before
starting a new candidate.

For the official shell channel, `build.rs` embeds the base64 key
from `release/orqella-update.pub` as `ORQELLA_BUILTIN_UPDATE_PUBLIC_KEY`.
Configuration cannot silently switch an installation to a fork. Approve
the fork as its own product, key and source. Official daemon builds can embed
the daemon update key with `ORQELLA_UPDATE_PUBLIC_KEY=<base64>` at build time.
When a key is configured, a release without a valid manifest is refused.

The daemon records the highest applied release version in
`<data>/update-state.json` and refuses a release that is not newer than that
record or the running version. Never reuse a version number.

## Desktop client

```bash
cd client
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build -p orqella-desktop
```

Installers are built from `client/desktop/src-tauri` with `cargo tauri build`
after installing the Tauri CLI and platform packaging dependencies. The release
workflow runs the pinned CLI with `tauri build --ci` and locked dependencies.
Native jobs stage the final signed files in the private draft. Only the
verified publication job promotes it. Keep signing keys outside the repository.

## Manual smoke test

1. Start with an empty config/data directory.
2. Confirm onboarding appears and persists after completion.
3. Open System and verify live metrics.
4. Open a configured app through its dedicated host.
5. Install `examples/sidecar-module`, grant its `backend` permission, call it,
   and remove it.
6. Update a test module with a new permission; verify RPC is blocked until the
   permission sheet is saved.
7. Run two daemons on the same tailnet; confirm each appears in the other's
   machine selector without pairing, then select one and read metrics.
8. Export/import a module and push one to the fleet machine. Repeat with an
   explicit pairing route to verify the non-Tailscale fallback.
9. Run `orqella backup create`, `orqella support`, and
   `orqella backup restore` against a scratch `ORQELLA_HOME`; inspect the zip
   contents and confirm the restore round-trips.
10. Run `orqella service status` on the target platform.
11. Export a module, verify its signature, import it on a second daemon, and
    confirm an untrusted publisher is rejected until `module trust` is used.
12. Run the platform sidecar policy with a test sidecar (Linux bubblewrap,
    macOS sandbox-exec, Windows Job Object).
13. On Windows with Python 3.9+ and PowerShell, install the System module and
    verify Network Universe reads TCP connections and System services lists
    Windows services. On a host without Python, verify metrics stay live and
    the advanced sections stay hidden. On macOS, verify Network Universe reads
    `netstat` connections and System services lists user launchd jobs.
14. Install two schema 2 dashboards with distinct bindings, switch client
    preferences, update only one, then roll it back. Check shared dashboard
    layouts and module grants. With networking unavailable, break its entry
    script, open recovery and verify the compiled official UI. Repeat with
    a stopped daemon and `orqella shell reset`. Exercise a corrupt registry
    only in a disposable home; verify quarantine survives restore and that
    acknowledgement alone does not approve a publisher.
15. On macOS, verify the shell at `http://127.0.0.1:9477/` and a configured
    app host in Chrome/Firefox with no `/etc/hosts` entries. Optionally run
    `orqella hosts install`, then open the canonical shell, a configured app
    host, and a paired Tailscale app host in Safari. Verify `orqella hosts print`
    includes all three and `orqella hosts remove` leaves unrelated entries.
16. Install a signed module from a git URL (trust its publisher first), edit it,
    run `module checkpoint`, and verify Settings → Modules shows the commit and
    a clean tree.
17. Push a new commit to the module origin, run `module update`, and verify the
    version changes while `data/` survives. Verify an unsigned update requires
    `--allow-unsigned` or the dashboard confirmation.
18. Verify `module update` refuses a dirty checkout and fast-forwards a clean
    checkout from its configured origin.
19. Run `orqella update check` against a published release newer than the
    running build. Confirm it selects the platform archive and reports the
    version. Run `orqella update apply --review <review-id>`, confirm the signed hash verifies, the
    binary is replaced, the service restarts, and `/healthz` returns the new
    version. Verify a release without signed archive hashes is refused.
20. On a clean Linux or macOS VM, run `install.sh --dry-run`, then run the
    installer. Confirm it verifies both checksums, installs the daemon and
    desktop app, installs the per-user service and reaches `/healthz`.
    No agent, workspace, skill or Tailscale setup should run. Try **Find
    System** without Git, install it, and open its page. Repeat the installer
    and verify that settings and installed modules survive.
21. On a clean Windows VM, run `Orqella-Setup-<version>-windows-x86_64.exe`.
    Confirm it installs the daemon and desktop app, adds the CLI to the user
    PATH, creates the startup entry and starts the daemon without prompts
    for optional integrations. Skip first-run setup and verify that it stays
    skipped after restart. Confirm uninstall removes both apps and startup.
22. On a machine with an existing OpenCode, Claude Code, Codex, or Gemini CLI,
    run `orqella setup` and confirm the registry probes it, the default
    conversation opens it, and the headless default agent works. On a machine
    with no coding agent, run `orqella setup --install-opencode` and confirm
    the free model is selected and a session answers a prompt. Change the
    conversation default and startup destination in the Agent Harness
    settings editor. Rerun setup; verify both choices and the independent
    Build configuration survive.
23. With both dashboard products, test a module edit from another device,
    a failed Sync destination and an offline conflict. Compare both layout
    profiles, pins and grants on return. Verify simultaneous Connect tabs
    stay on different hubs and worker replacement requires reconnect.
24. Verify each supported native client on real hardware, including app
    handoff, return navigation, download or explicit refusal, suspend,
    reconnect, module focus and recovery. Confirm each client still opens
    the embedded copy when the update service is down.

## Security review

- [ ] No module assets expose `module.toml`, `sidecar.log`, dotfiles, `.git`,
  or runtime `data/` files.
- [ ] Proxy traversal (`..`, encoded dots, backslashes) is rejected.
- [ ] Only configured app hosts pass the Host allowlist.
- [ ] Sidecar sandbox policy is daemon-owned.
- [ ] Sidecars and module WebSockets do not start or proxy without `backend`.
- [ ] Host-key pinning is mandatory in the native client tunnel core.
- [ ] Peer tokens never reach module pages or WebViews.

## Deferred

- A signed module index and publisher key rotation. The current index pins
  immutable commits and tree digests over HTTPS; the index repository is the
  trust root.
- Full typed API error taxonomy.
- macOS/Windows sidecar containment verification; Windows filesystem isolation.
- Windows 11 module validation.
- Native mobile shells are maintained in a separate private repository.
