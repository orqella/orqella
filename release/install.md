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

## Update

Review the release first, then use the returned review ID:

```bash
orqella update check
orqella update apply --review <review-id>
```

The updater verifies the signature and the selected archive's SHA-256,
replaces the binary and restarts the daemon.
