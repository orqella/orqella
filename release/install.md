## Core 0.29.0: first launch, board copies and recovery

Before updating, finish Terminal jobs, save unsent work and run
`orqella backup create`. The update restarts the service. Once you have
Core 0.29.0, check a backup without restoring it with `orqella backup verify FILE`.

On first launch, choose **Find System** for live CPU and memory with
`node.metrics` alone. On an existing hub, use **Home → Add app**.
Check the destination computer before confirming.

Core includes [Dashboard 0.10.2](https://github.com/orqella/orqella-shell/releases/tag/shell-v0.10.2).
If you use a separately installed interface, check its version in Settings.
The embedded interface is available at `/__orqella/ui/embedded`.

The Windows setup includes [Desktop 0.7.2](https://github.com/orqella/orqella/releases/tag/desktop-v0.7.2).
Desktop updates independently. In earlier versions, save drafts before
opening Desktop settings. In 0.7.2, choose **Stay** and close settings
to return to the same page without losing edits.

- Update the serving hub and participating machines for reviewed board
  copies. Create a new board or explicitly replace one and keep a recovery copy.
- Preview a theme before applying it to the whole hub.
- When building a module, preview a card directly, check for conflicting
  edits and review the files to share with `orqella module export ID --preview`.
  See the [platform guide](https://github.com/orqella/orqella/blob/v0.29.0/docs/PLATFORM.md).
- On Linux, sandboxed Python helpers need a system interpreter. A Python
  installation inside your home folder is outside the sandbox.

## Upgrading from before Core 0.26.0 and Desktop 0.6.0

**Install these versions from a trusted source.** Earlier updaters cannot
authenticate the new SLH-DSA publishers. Make a private `orqella backup create`
backup first. Compare the new publisher fingerprints with an independently
trusted copy of the [publisher inventory](https://github.com/orqella/orqella/blob/v0.26.0/docs/RELEASE.md#publisher-migration).

Review dashboard publishers and ML-DSA module keys again. If an older dashboard
registry cannot load, `orqella shell reset` returns to the embedded dashboard
and quarantines the old store. Hub HTTPS and WSS require TLS 1.3 with
X25519MLKEM768. Use a compatible Mobile build and re-enroll Home Screen
shortcuts without clearing browser storage.

## Install

Linux and macOS:

```bash
curl -fsSL https://orqella.io/install.sh | sh
```

The installer verifies checksums, installs the daemon, CLI and Desktop,
registers the per-user service and waits for the dashboard. No sudo or
Rust installation is needed.

Windows: download `Orqella-Setup-<version>-windows-x86_64.exe` from this
release. It installs the daemon, CLI, Desktop and startup entry for the
current user. The setup and Windows daemon are Authenticode-signed.

Launch Desktop or run `orqella open`. You can skip AI tools and Tailscale
on first launch. Manual archives include the README, license, changelog and
SBOM. Compare manual downloads against `SHA256SUMS.txt`.

## Subsequent updates from Core 0.26.0 or later

Review the release first, then use the returned review ID:

```bash
orqella update check
orqella update apply --review <review-id>
```

The updater verifies the signature and the selected archive's SHA-256,
replaces the binary and restarts the daemon.
