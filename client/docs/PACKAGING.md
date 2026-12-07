# Packaging notes

## Linux

Verified on this machine (WebKitGTK 2.54.1):

```bash
cd desktop/src-tauri
cargo tauri build --bundles deb
cargo tauri build --bundles appimage
```

Artifacts:

```text
target/release/bundle/deb/Orqella Desktop_0.2.1_amd64.deb
target/release/bundle/appimage/Orqella Desktop_0.2.1_amd64.AppImage
```

The binary needs WebKitGTK 4.1 and the usual GTK/AppIndicator runtime
libraries. On tiling compositors the in-window menu bar is hidden to preserve
screen space; Settings remains available via `Ctrl+,`, the tray, and
`orqella-desktop --settings`.

On Wayland the client avoids WebKitGTK's DMA-BUF explicit-sync startup failure
without giving up acceleration. On NVIDIA + Hyprland it creates the GL paint
context before the first frame, so GTK never attaches the shared-memory buffer
that Hyprland rejects with `Gdk-Message: Error 71 (Protocol error)`; the DMA-BUF
renderer and NVIDIA explicit sync stay enabled. Other Wayland setups fall back
to the shared-memory transport with `WEBKIT_DMABUF_RENDERER_FORCE_SHM=1`, which
avoids the same protocol error and the WebKitGTK 2.54 web-process abort in
`PlatformDisplay::sharedDisplay()` when a page creates a WebCodecs H.264
decoder. Explicit values for either WebKit variable are respected; avoid
`WEBKIT_DISABLE_DMABUF_RENDERER=1` on 2.54 as it reintroduces the abort. The
client marks pages with `data-orqella-motion="reduce"` when it selects the
shared-memory transport, because that path repaints the full window for every
animation frame; themes use that marker to freeze ambient animation while
keeping their static styling.

The AppImage bundles the build distribution's GTK and WebKitGTK libraries, so
build it on a current distribution. The release workflow uses Ubuntu 24.04; a
source build uses the host's WebKitGTK, which is the better choice on NVIDIA
systems that already have a recent WebKitGTK.

The AppImage also enables `bundleMediaFramework` so the GStreamer plugins
needed for WebKit video and audio are included. If an older or locally built
AppImage has an empty plugin directory, the client appends the host's
GStreamer plugin paths before WebKit starts; media playback then depends on the
host having the standard GStreamer plugins installed.

## macOS

Verified on an Intel Mac running macOS 12.7.6. See
[`MACOS.md`](MACOS.md) for build commands, artifact sizes, app-origin behavior,
and verification evidence.

```text
target/release/bundle/macos/Orqella Desktop.app
target/release/bundle/dmg/Orqella Desktop_0.2.1_x64.dmg
```

The unsigned `.app` builds and runs; the DMG is created with `hdiutil` because
Tauri's Finder-scripted DMG step can block in non-interactive SSH sessions.
`Info.plist` ships `NSMicrophoneUsageDescription`, an audio-input entitlement,
and ATS exceptions for `*.orqella.local`/`*.orqella.localhost`. App origins are
published over unprivileged mDNS (`dns-sd`), not `/etc/hosts`.

Before beta:

- sign with a Developer ID certificate and enable hardened runtime;
- notarize and staple the DMG;
- verify Apple Silicon.

## Windows

Verified in the Windows 11 VM:

```text
target\release\bundle\nsis\Orqella Desktop_0.2.1_x64-setup.exe   9.56 MiB
```

The NSIS per-user installer builds with the Tauri CLI, embeds the WebView2
bootstrapper, and installs under `%LOCALAPPDATA%\Orqella Desktop`. The product
name is deliberately distinct from the daemon's `%LOCALAPPDATA%\orqella` data
directory; installing as plain `Orqella` would place binaries beside the
daemon's `state.json`, modules, and workshop data on case-insensitive Windows.

Silent install (`/S`) created:

```text
%LOCALAPPDATA%\Orqella Desktop\orqella-desktop.exe
%LOCALAPPDATA%\Orqella Desktop\uninstall.exe
Start Menu\Programs\Orqella Desktop.lnk
```

The installed binary launched in the interactive session and rendered the
Orqella shell/disconnected page. Silent uninstall removed the install directory
and shortcut while leaving `%LOCALAPPDATA%\orqella\state.json` and `modules/`
intact.

Before beta:

- sign with an Authenticode certificate;
- verify deep-link registration and Tailscale Serve reachability;
- validate the bootstrapper on a machine without WebView2.

## Updates

The Tauri updater plugin is initialized with a generated public key and the
intended GitHub release endpoint. The private signing key lives outside the
repository. `createUpdaterArtifacts` is intentionally disabled until the
release host, signing key handling, and rollback policy are finalized. Updater
artifacts must be signature-verified and published over HTTPS.
