# Orqella desktop client

Open your Orqella apps in a desktop window on macOS, Windows or Linux.
The computer running the apps is your **hub**.

- **This computer is the hub:** [install Orqella](../README.md#install), then
  launch Desktop. If asked, choose **Use Local Service**. Choose **Find System**
  to try a live CPU and memory dashboard, or **Browse apps** to pick another app.
- **The hub is elsewhere:** [enable Direct on that hub](../README.md#remote-machines-and-tailscale)
  and sign in to Tailscale on this computer. Choose the hub in Desktop settings.
  The standalone client is enough for this computer.

The Tauri client loads the same dashboard as the browser. Local traffic goes through a loopback
origin gateway; a remote hub is reached directly over your Tailscale tailnet
through the same gateway.

This client lives in the Orqella repository under `client/`. See
[`docs/BLOCKERS.md`](docs/BLOCKERS.md) for items that still need external
signing or hardware.

The optional Linux `private-picker` feature adds a supervised browser
launcher to bundled settings. It needs an independently built private Core
client alongside Desktop. See [pairing and Auto](../docs/PRIVATE_ROUTES.md#link-the-same-hub-for-auto-linux-preview)
and [per-launch mailbox and relay options](../docs/PRIVATE_ROUTES.md#desktop-private-route-options).
Existing local and Tailscale dashboard windows keep their saved routes.

## What you need

- An Orqella daemon running locally for the same user (`orqella serve`) **or**
  a hub on your Tailscale tailnet. A local daemon is used automatically; when
  none is running, the client discovers hubs through the system Tailscale
  client and connects to the only one or shows a picker. A pairing code is only
  needed for an explicit advanced pairing.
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

2. Launch Orqella Desktop. If a daemon is running for the same user, it
   connects to `http://127.0.0.1:9477` automatically. The daemon's bootstrap
   token proves the daemon belongs to this user, so another account's daemon is
   never auto-connected.
3. If no local daemon is found, the window shows the in-window connection
   screen with **Use Local Service** and **Log in with Tailscale**. A local
   daemon is already the user's Tailscale node; without one, the client uses
   the system Tailscale client to find hubs. There is no close button until a
   connection exists.
4. After connecting, open **Settings** from the app menu, with `Ctrl+,`
   (`Cmd+,` on macOS), or from the tray. Desktop 0.7.2 keeps your dashboard
   open while you use a separate settings window. Choose **Stay**, then close
   settings with the X or Escape to return to the same draft. Save your work
   before confirming a switch, reconnect, disconnect or update. On earlier
   versions, save your work before opening Desktop settings.
5. To use another machine, choose **Find hubs on your tailnet** (or complete
   **Log in with Tailscale** / **Install Tailscale** when the system client
   needs setup). Orqella reads the tailnet netmap, probes the hubs that answer
   `/healthz`, and opens the only one or shows a picker. The hub authorizes the
   desktop's Tailscale Serve identity; no pairing code is needed.
6. Manual pairing is under **Advanced**. On the hub, open **Settings → General
   → Updates & recovery → Advanced: manual pairing**. Older dashboards call
   this section **Machines & daemon updates**. Choose **Create code on serving
   hub**, then enter the hub's `https://<name>.<tailnet>.ts.net:9443` URL
   and the pairing code in Desktop. Choose **Pair machine**. Pairing stores
   a device token in the OS keychain and grants a privileged native session
   even when browser control is disabled. Check the saved hub's address and
   choose **Connect** to open it.

The client remembers the last mode, hub, and shell port. A local daemon always
wins on launch when one is running for the same user. If the preferred shell
port is occupied it falls back to the next free loopback port.

If the local service stops, Desktop leaves the paused dashboard visible.
Copy any unsaved work before leaving. A very fast restart can instead
report that your sign-in expired before Desktop detects the outage. In
that case the dashboard locks and unsaved drafts can be lost.

Choose **Open Desktop Settings** or press `Ctrl+,` (`Cmd+,` on macOS),
then **Reconnect local service**. Desktop verifies the service and opens
a fresh session in the same window. Signing in with a browser does not
sign Desktop in. If reconnect fails, check that the service is running.
If its machine ID changed, verify the installation before choosing
**Disconnect** and **Use Local Service**.

Desktop retries an unavailable paired hub while it is selected, up to a minute
between attempts. Reopening after verification can replace unsaved edits.
Disconnect, switch hubs or quit to stop retrying. A revoked pairing or a new
installation requires pairing again.

Apps whose old private address could not be verified start at a fresh address.
You may need to sign in again. Desktop remembers up to 253 on-demand app
addresses per hub and refuses to give another app an address already in use.

## Using the client

- The dashboard, modules, Terminal, OpenCode, and Home Assistant load through
  the loopback gateway.
- On Linux, full apps open in separate windows. You can use the dashboard
  and several apps side by side. Reopening the same app on the same machine
  raises its window; a new destination or sign-in opens there. Use **Back**
  (`Alt+Left`) for app history or **Close app** (`Ctrl+W`) to close just
  that app. Reloading the dashboard, opening Desktop Settings or recovery,
  and switching hubs close the app windows.
- `F5` or `Ctrl+R` (`Cmd+R` on macOS) reloads the current window.
- For a blank dashboard, use **Shells and recovery…** in the menu or tray.
  **Open official UI once** bypasses the selected product and development folder.
  From the dashboard, use `Ctrl+Shift+.` (`Cmd+Shift+.` on macOS).
- `Ctrl` + scroll (`Cmd` + scroll on macOS) or `Ctrl`/`Cmd` + `+`/`-` changes
  the page zoom, including inside module and app frames. `Ctrl`/`Cmd` + `0`
  restores 100%.
- Native notifications can come from the dashboard via
  `window.OrqellaClient.notify(title, body)`; registered app frames use
  `parent.postMessage({ type: "orqella:notify", title, body }, "*")`.
- In Focus, select the module's machine tab, then **Shortcuts → Create
  desktop shortcut**. Confirm the destination. Linux also offers **Add to
  app launcher**. **Copy Desktop link** uses the same destination.
- Deep links: `orqella://settings` or, with Focus installed and approved,
  `orqella://module/terminal?hub=desk&node=studio`. Use the configured hub
  machine ID; omit `node` for its local installation. Desktop uses the
  normal connection, never switches hubs from a link and asks before
  replacing an open dashboard. A cold shortcut is consumed once. A running
  client must be showing its main dashboard, not Settings or recovery.
  Save edits first: switching can close app windows owned by that dashboard.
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
  separate from this client.) Verify the signed and notarized candidate on
  both Intel and Apple Silicon before promotion.
- **Windows:** NSIS per-user installer with embedded WebView2 bootstrapper;
  installs to `%LOCALAPPDATA%\Orqella Desktop` so it does not collide with the
  daemon's `%LOCALAPPDATA%\orqella` data. Both setup and MSI require
  timestamped Authenticode signatures.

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
