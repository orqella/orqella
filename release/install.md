## Core 0.27.1: machine tabs on the Home Screen

Finish any running Terminal jobs before updating. Update the hub and
install Terminal 0.3.9 on each participating machine. In Mobile, select
**Add to Home Screen → Choose machines** and review the installations.
On that icon, **＋** opens a shell on the machine you choose.

For an existing group, use **Manage** to review changed installations.
Single-machine icons keep their original scope. Keep existing icons and
site data. Dashboard 0.8.3 provides shared tabs in the full dashboard.
This update also improves same-device Tailscale bookmarks and OpenCode pairing.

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
