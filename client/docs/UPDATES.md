# Updates

## Flow

**Settings → Updates** checks the Tauri updater feed configured in
`tauri.conf.json`. The commands are gated by the compile-time
`ORQELLA_DESKTOP_UPDATER` environment variable: preview builds leave it unset
and show "Release updates are not configured in this preview build." instead of
calling a dead endpoint. Release builds set it to `1`. When a newer version is available the client shows its
version and release notes and reveals **Install <version>**.

Installing:

1. The updater re-checks the manifest.
2. The artifact downloads with signature verification.
3. Progress is emitted to the settings page as
   `orqella-update-progress` (`downloaded`, optional `total` bytes).
4. The artifact is installed and the app emits `orqella-update-installed`.
5. The app relaunches into the new version.

On Windows the installer performs the relaunch; on macOS and Linux the client
calls `AppHandle::restart()` after installation.

## Verification

Check both the startup screen and the separate live settings window:

- **Check for updates** in a preview build returns the explicit
  "Release updates are not configured" message instead of calling a dead
  endpoint or crashing.
- The update panel serializes version, release notes, and publish date.
- With a draft open, choose Install, then Stay. Check that the download
  never starts and the original document is still open.
- The install command compiles behind the same updater plugin and emits
  progress/installed events.

A full download/install/relaunch run requires a hosted manifest and signed
payloads. The private key is needed only for signing. The signatures cover
the downloaded bytes and version, not the JSON release notes.

## Requirements

- Keep the updater private key outside the repository.
- Publish `latest.json` with the platform artifacts in the [single verified
  release](RELEASE.md). The website copies the newest stable `desktop-v*`
  manifest to `https://orqella.io/desktop/latest.json`.
- Build release binaries with `ORQELLA_DESKTOP_UPDATER=1`.
- Validate the signature before shipping a beta.

## SLH-DSA releases

The updater requires a pinned Minisign 2 SLH-DSA public key. The public key is base64 of the complete
two-line Minisign public file. Keep signed versions required and downgrades off.
For an SLH-DSA pin, provision `DESKTOP_MINISIGN_KEY_B64` (base64 secret-key
file) and `DESKTOP_MINISIGN_PASSWORD` in the protected signing environment.
The native jobs build and check the platform-signed payloads. The Linux job
checks their receipts, signs those exact bytes with pinned Minisign 2, and
verifies every signature and version before publishing. Do not use the Tauri
2.13.0 CLI's built-in signer for an SLH-DSA pin. The published `.sig` is
still base64 of the detached signature; `latest.json` retains the same shape.
Install the first build with the new trust anchor independently of the retired feed.
