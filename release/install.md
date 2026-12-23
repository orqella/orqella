## Core 0.28.1: OpenCode sign-in

Finish Terminal jobs before restarting. Update Core on the machine running
OpenCode, then open the OpenCode workspace again from Agent Harness.
This fixes launches that stopped at **Connect to a server** with OpenCode
2.6.6. You can leave OpenCode running.

If your Home Screen icon still asks for a server, open the workspace in
Orqella Mobile and approve the existing icon again. Keep the icon and
its browser data in place.

## Also in Core 0.28: choose where your modules come from

Update the serving hub and the
machines you want to share between, then install
[Dashboard 0.9.0](https://github.com/orqella/orqella-shell/releases/tag/shell-v0.9.0)
on the serving hub. The embedded recovery dashboard remains available
at `/__orqella/ui/embedded`.

Select the destination machine. Under **Settings → General → Install module**,
choose an index or add a Git repository over HTTPS or an HTTPS JSON endpoint.
Updates stay with the original source. Removing an index keeps installed code.

**Local modules** automatically includes installed local builds and edits.
To copy one, choose the development machine's index on the destination,
verify the signing key and review the exact code. Settings, data and grants
stay behind. See [sharing instructions](https://github.com/orqella/orqella/blob/v0.28.0/docs/MODULE_REPOS.md#share-a-development-module-between-machines).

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
