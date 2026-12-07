# Orqella desktop client

A native Tauri 2 desktop client for Orqella on macOS, Windows, and Linux.

The client loads your existing Orqella dashboard and modules in a native window.
It does not reimplement the dashboard. Local traffic goes through a loopback
origin gateway; a remote hub is reached directly over your Tailscale tailnet
through the same gateway.

This client lives in the Orqella repository under `client/`. See
[`docs/BLOCKERS.md`](docs/BLOCKERS.md) for items that still need external
signing or hardware.

## What you need

- An Orqella daemon running locally (`orqella serve`) **or** a hub reachable on
  your Tailscale tailnet with a pairing code.
- Linux: WebKitGTK 4.1, GTK 3, and libayatana-appindicator runtime libraries.
- macOS: 11 or newer.
- Windows: 10/11 with WebView2 (the installer embeds the bootstrapper).
- For source builds: Rust 1.92 or newer (Tauri 2.13's minimum; tested with
  1.100) and the platform build tools.

The client does not bundle the daemon.

## Install

The Linux/macOS one-command installer and the Windows setup install the daemon,
CLI, and desktop client together:

```bash
curl -fsSL https://orqella.io/install.sh | sh
```

Desktop releases are published from `desktop-v*` tags on
[GitHub Releases](https://github.com/orqella/orqella/releases?q=desktop-v). For a
manual install, build from source or use a release artifact:

| Platform | Artifact |
| --- | --- |
| Linux (Debian/Ubuntu) | `Orqella Desktop_<version>_amd64.deb` |
| Linux (portable) | `Orqella Desktop_<version>_amd64.AppImage` |
| Windows | `Orqella Desktop_<version>_x64-setup.exe` |
| macOS | `Orqella Desktop_<version>_x64.dmg` |

macOS releases are signed with a Developer ID certificate and notarized by
Apple. Windows releases are Authenticode-signed with Azure Artifact Signing.
The Tauri updater artifacts are signed separately. Local development builds
remain unsigned; see [`docs/RELEASE.md`](docs/RELEASE.md) and
[`../docs/WINDOWS_SIGNING.md`](../docs/WINDOWS_SIGNING.md).

### Build from source

The client is a self-contained Cargo workspace. Keep the repository layout
intact only if you also build the daemon:

```text
orqella/
  client/       (this client)
  src/          (daemon)
```

Install the Tauri CLI once:

```bash
cargo install tauri-cli --version 2.13.0 --locked
```

On Debian/Ubuntu, install the Tauri build dependencies:

```bash
sudo apt-get install -y libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
  librsvg2-dev patchelf build-essential file libssl-dev
```

Then check and build:

```bash
cd client
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build -p orqella-desktop
```

Run the local development build:

```bash
./target/debug/orqella-desktop
```

On Wayland the client avoids WebKitGTK's GTK/EGL explicit-sync startup
failure without giving up hardware acceleration. On NVIDIA + Hyprland it
creates the GL paint context before the window's first frame (the same
technique used by `tauri-plugin-wayland-nvidia-quirk`), so GTK never commits
the shared-memory buffer that Hyprland rejects with `Error 71`; the DMA-BUF
renderer and NVIDIA explicit sync both stay enabled. Other Wayland setups keep
the shared-memory fallback (`WEBKIT_DMABUF_RENDERER_FORCE_SHM=1`). The
shared-memory path repaints the whole window for every animated frame, so the
client marks pages with `data-orqella-motion="reduce"` whenever it selects that
transport; themes such as `cyber` keep their static look without the continuous
backdrop animation. You can override either variable explicitly if needed.

On machines with the NVIDIA driver the client additionally sets
`WEBKIT_GST_DISABLE_GL_SINK=1`: WebKitGTK 2.54's GL video sink renders black
frames there, while disabling only the video sink keeps the DMA-BUF page
renderer active. You can still override that variable explicitly if needed.

Build installers (requires `cargo-tauri` 2.13+):

```bash
cd desktop/src-tauri
cargo tauri build --bundles deb,appimage   # Linux
cargo tauri build --bundles nsis           # Windows
cargo tauri build --bundles app,dmg        # macOS
```

## First run

1. Start the daemon on the same machine:

   ```bash
   orqella serve
   ```

2. Launch Orqella Desktop. It connects to `http://127.0.0.1:9477` by default.
3. If no local daemon is found, the window shows the in-window connection
   screen with **Use Local Service** and **Pair machine** for Tailscale Direct.
   There is no close button until a connection exists.
4. After connecting, open **Settings** from the app menu, with `Ctrl+,`
   (`Cmd+,` on macOS), or from the tray. Settings opens in the main window and
   closes with the X or Escape.
5. To use another machine, pair it under **Direct over Tailscale**. On the hub,
   open **Settings → General → Direct over Tailscale → Pair this machine**, then
   enter the hub's `https://<name>.<tailnet>.ts.net:9443` URL and the pairing
   code on this desktop. Pairing stores a device token in the OS keychain.
6. Paired machines appear in Settings and reconnect automatically on launch
   when the last session used them.

The client remembers the last mode, hub, and shell port. If the preferred shell
port is occupied it falls back to the next free loopback port.

## Using the client

- The dashboard, modules, Terminal, OpenCode, and Home Assistant load through
  the loopback gateway.
- `F5` or `Ctrl+R` (`Cmd+R` on macOS) reloads the current window.
- `Ctrl` + scroll (`Cmd` + scroll on macOS) or `Ctrl`/`Cmd` + `+`/`-` changes
  the page zoom, including inside module and app frames. `Ctrl`/`Cmd` + `0`
  restores 100%.
- Native notifications can come from the dashboard via
  `window.__ORQELLA_NOTIFY(title, body)`; embedded app frames use
  `parent.postMessage({ type: "orqella:notify", title, body }, "*")`.
- Deep links: `orqella://settings`.
- **Settings → Updates** checks the signed release channel and can download,
  install, and relaunch when a release is published.

## Platform notes

- **Linux:** `.deb` and AppImage are built and tested on Arch/WebKitGTK and
  native Wayland. The client avoids WebKitGTK's Wayland explicit-sync startup
  failure without giving up hardware acceleration: on NVIDIA + Hyprland it
  creates the GL paint context before the first frame and keeps the DMA-BUF
  renderer and explicit sync. Other Wayland setups fall back to the
  shared-memory transport (`WEBKIT_DMABUF_RENDERER_FORCE_SHM=1`). Because that
  transport repaints the whole window for every animated frame, the client
  marks pages with `data-orqella-motion="reduce"` whenever it selects it, so
  themes such as `cyber` keep their static look without the continuous
  backdrop animation.
  On NVIDIA systems the client also sets `WEBKIT_GST_DISABLE_GL_SINK=1` so
  video plays instead of rendering black; the DMA-BUF page renderer remains
  enabled. The AppImage bundles its build distribution's GTK/WebKitGTK
  libraries and enables `bundleMediaFramework` for GStreamer video/audio. If an
  older AppImage has no bundled GStreamer plugins, the client adds the host's
  plugin paths before WebKit starts; media playback then needs the host's
  standard GStreamer plugins.
  On tiling compositors (Hyprland, Sway, Niri, River, Wayfire) the in-window
  menu bar is omitted; use `Ctrl+,`, the tray, or bind
  `orqella-desktop --settings` in your compositor. GNOME/KDE keep the in-window
  menu. Ubuntu/Fedora runtime testing is still pending.
- **macOS:** Intel builds are tested on macOS 12. App origins use
  `*.orqella.local` plus unique loopback ports because macOS only has
  `127.0.0.1` on `lo0`. The client registers each app hostname over mDNS with
  `dns-sd`, so the desktop client needs **no `/etc/hosts` change and no sudo**.
  (Core may still offer hosts entries for its Safari/browser dashboard; that is
  separate from this client.) Apple Silicon and signing/notarization are still
  pending.
- **Windows:** NSIS per-user installer with embedded WebView2 bootstrapper;
  installs to `%LOCALAPPDATA%\Orqella Desktop` so it does not collide with the
  daemon's `%LOCALAPPDATA%\orqella` data. Authenticode signing is pending.

## Repository layout

```text
desktop/src-tauri/       Tauri app, native commands, download/update flow
desktop/ui/              Settings, startup, theme assets
crates/orqella-desktop-gateway/   Loopback HTTP/WS/SSE/app-origin gateway
crates/orqella-desktop-transport/ Tailscale pairing, native unlock, and tailnet status
docs/                    Security, packaging, and test notes
```

## Documentation

- [`docs/PACKAGING.md`](docs/PACKAGING.md) — bundle details and platform quirks
- [`docs/MACOS.md`](docs/MACOS.md) — macOS build, app origins, and verification
- [`docs/APP_SURFACES.md`](docs/APP_SURFACES.md) — app origins and limitations
- [`docs/DIAGNOSTICS.md`](docs/DIAGNOSTICS.md) — logs and diagnostics export
- [`docs/UPDATES.md`](docs/UPDATES.md) — updater flow and signing requirements
- [`docs/SECURITY.md`](docs/SECURITY.md) — gateway and WebView security model
- [`docs/BLOCKERS.md`](docs/BLOCKERS.md) — what still needs credentials/hardware

## Remote

`https://github.com/orqella/orqella`
