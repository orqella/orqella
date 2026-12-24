# Desktop release checklist

## Unsigned native checks

In [CI](../../.github/workflows/ci.yml), select the candidate branch and
enable `desktop_only` to run just the Windows 2022 and macOS 15 jobs. Each
has a 30-minute limit. They build the native Desktop executable, test the
client, gateway and transport, and run the 30-second SSE and WebSocket soak.
Leaving the option off in a manual run checks Desktop on Linux and the
daemon on all three systems.

These checks use no signing credentials and produce no release assets.
Record the commit and each job result separately from the installed-window
and live Tailscale checks in the smoke matrix below.

## Build

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cd desktop/src-tauri
cargo tauri build --bundles deb,rpm,appimage -- --locked
```

Expected Linux artifacts:

```text
target/release/bundle/deb/Orqella Desktop_0.7.3_amd64.deb
target/release/bundle/rpm/Orqella Desktop-0.7.3-1.x86_64.rpm
target/release/bundle/appimage/Orqella Desktop_0.7.3_amd64.AppImage
```

## Signing

- macOS: Developer ID certificate, hardened runtime, notarization, stapling.
- Windows: verify timestamped Authenticode on both NSIS and MSI.
- Linux: sign the AppImage, deb and rpm for the updater.
- Updater: keep the private key outside the repository. Verify each updater
  payload and its signed version with the public key in `tauri.conf.json`.

Use [one release run](../../.github/workflows/release-desktop.yml) for all
four targets. Staple the Mac DMGs before staging. Keep the draft private
until [verification](../../scripts/desktop-release.py) matches every build
receipt, signature and updater entry. A failed run cannot authorize manual
publication. Never replace a published asset; correct it in a new release.
See the [release gates](../../docs/RELEASE.md#dashboard-release-stop-conditions)
and [Windows installer pairing](../../docs/WINDOWS_SIGNING.md#review-the-desktop-pair).

## Smoke matrix

1. Fresh profile -> local daemon -> shell -> Terminal -> app.
2. Tailscale Direct pairing -> paired hub -> shell.
3. OpenCode app (HTTP + SSE) and Home Assistant app (cookies + framing + WS).
4. App-origin isolation: cookie/storage leak test.
5. Sleep/wake and network change.
6. Disconnect, quit cleanup.
7. Deep link `orqella://settings`. On Windows verify that startup stays in
   the main WebView2 window and live settings opens once in its own window
   without opening the browser. From a one-visit Focus page with an unsent
   draft, choose **Reconnect local service → Stay**, close settings and
   check that the same document, draft and startup preference remain.
   Create a module shortcut from Focus. Quit Desktop completely, then open
   the generated `.inetloc`, `.url` or `.desktop` file through the OS.
   Verify the target module and machine, quit and reopen normally, and
   check that the original startup choice remains. With a draft open,
   launch the shortcut again and cancel. Check that the draft survives.
   On macOS, alternate cold launches of a newly written wrong-hub shortcut
   and the created shortcut. Require the Focus warning and no module load
   for each mismatch. Home alone is a failure. The original shortcut must
   open a fresh copy of the intended page each time.
8. Notification permission and test.
9. Microphone/Voice Assistant.
10. Update check and signed update install.
11. Run the same official and Atlas archives. Use native recovery with a
    broken selected UI, then open the embedded copy with no update service.
    Check focus, zoom, reduced motion, fullscreen exit and scoped downloads.
12. Stop the local daemon with a draft focused. Check the draft and the
    Settings shortcut after 40 seconds. Restart the service and choose
    **Reconnect local service**. Check that the dashboard returns in the
    same window. Repeat with a different machine ID and require rejection.
13. At 200% zoom with two long, identical hub names, check that both
    Connect buttons fit and the screen reader distinguishes their addresses.
    Check the offline message, the Settings action and the error read back
    on a failed reconnect in both light and dark mode.

### Offline Linux window check

From the core checkout, run the **release** daemon and the Desktop executable
extracted from the reviewed package. The debug daemon expects `web/` on disk.
On a merged-`/usr` Linux host with Bubblewrap, D-Bus (including dbus-monitor), Sway, wtype, grim, jq,
curl, Node.js, tar, Tesseract (English), a C compiler, Wayland client
headers and the Desktop runtime:

```bash
bash tests/desktop-wayland.sh /path/to/orqella /path/to/orqella-desktop /path/to/orqella-shell-0.1.1.tar.gz
```

Pass a window-aware official archive as a fourth argument to check that
the launching module stays mounted even with an older embedded dashboard.
The window-aware dashboards use the signed Shell Kit 0.1.1 runtime. Run
the Desktop release check with the 0.1.2 or newer runner: 0.1.1 looked
for the original Atlas filename even after the example version changed.

This starts a private, software-rendered Wayland session with only loopback
networking. It reads the actual window pixels, tabs into an Atlas module,
checks Cancel and continued editing, zoom and reduced motion. With an edit
focused, it stops the daemon, checks the offline Settings shortcut, rejects a
different machine ID and reconnects to the original hub. It opens embedded
recovery, reloads Atlas and escapes a failing dashboard. A disposable Node
server exercises two app views on different mounts with the same upstream.
The compositor must retain the original dashboard window and show an
independent top-level for each app. Check simultaneous windows, raising an
existing app without reloading it and closing one via the window manager.
The test covers module launches in Atlas and the embedded dashboard, opening
without a login link, rejected and successful handoffs, HTTP and WebSocket
login, rejection before Open, protocol selection, clean WebSocket closure
initiated by either the app or the server, Back past a multi-step
sign-in, close and recovery. A virtual pointer clicks the native Back and
Close app buttons. Ctrl+, opens Settings while an app is visible, and Escape
returns to the dashboard. The test checks a download byte-for-byte and monitors
the private session bus for app and child-frame notifications. It verifies separate
storage after restarting Desktop with the same temporary profile and
changed peer launch order. The fixture approves
only test packages in a disposable home. Repeat the matrix above on installed
clients for hardware rendering, system integration and remote connections.

## Blocking release items

- Clean-device smoke tests on macOS and Windows.
- Platform WebView validation on macOS and Windows.
- Independent security review.
