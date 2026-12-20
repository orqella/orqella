## Core 0.27.2: OpenCode sign-in and Home Screen machine status

Finish any running Terminal jobs before updating. Keep your existing icons
and site data. Reconnecting the same Mobile client now preserves a live
OpenCode editor on the default local mount.

To recover the same sign-in after a hub restart or session expiry, use a
Mobile build that supports OpenCode login recovery. Open OpenCode in Mobile,
choose **Home Screen → Refresh icon login**, open your existing icon and
approve the matching label in Mobile. After a restart, unlock Mobile on
the same hub and reopen the icon.

If Terminal or Files shows **Review changes**, open that module in Mobile
and choose **Add to Home Screen → Manage**. Review the changed installations
and approve the existing icon. Unreachable machines still show **Unavailable**.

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
