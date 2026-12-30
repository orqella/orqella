# Changelog

All notable changes to the open-source Orqella core, dashboard, browser client,
and desktop client are recorded here.

## Unreleased — private access preview

- Opt in to [private access](docs/PRIVATE_ROUTES.md) alongside Tailscale.
  Review enrollment on the local hub, grant devices independently and
  revoke them in Settings. The default build keeps its existing transports.
- Shell Kit 0.1.12 adds optional owner settings and lists the separate
  operator and transport routes. See the [migration guide](docs/shell/migrations/0.1.11-to-0.1.12.md).
- Linux Desktop's optional private picker opens a supervised browser
  session and keeps the current Desktop connection available.

## 0.29.0 — 2026-12-24

- Dashboard 0.10.2 is included for first launch and recovery. Try System
  with metrics alone, find cards by name and review the destination and
  permissions before installing an app. Keyboard focus stays on the relevant
  control after an install review, a board copy or an update check.
- Review a board copy on each destination, keep the previous layouts when
  replacing a board and preview a theme before applying it to the hub.
  See the [Shell Kit 0.1.11 migration guide](docs/shell/migrations/0.1.10-to-0.1.11.md).
- Check a backup without restoring it with `orqella backup verify FILE`.
  New backups and pre-restore safety copies are read back after creation.
- Choose a card, page or both in `module new`. Inspect the installed files
  with `module export ID --preview` before sharing. `module dev` checks for
  conflicting edits before replacing the installed copy.
- Local browser sign-in keeps the requested bookmark in place. The optional
  Focus setup shows the publisher for review before approval.
- On Linux, sandboxed Python helpers look for an interpreter in the mounted
  system directories. Install a system Python if you only use a version manager.

## Desktop 0.7.3

- Fixed a startup race that could open Home when launching a Focus
  shortcut. Desktop keeps the requested destination until the first
  navigation so the hub can check it, including on macOS.

## Desktop 0.7.2

- Desktop keeps the current page and app windows open while you review
  connection settings. Choose **Stay** and close settings to resume editing.
  Save drafts before confirming a switch, reconnect, disconnect or update.
  In older versions, save your work before opening Desktop settings.

## Desktop 0.7.1

- Desktop explains which connection will close before switching hubs.
  Cancelling keeps the connection but opening settings can lose unsent edits.
  Update to 0.7.2 for draft preservation.

## Desktop 0.7.0 and Shell Kit 0.1.10

- With Focus 0.2.0, use **Shortcuts** on a module page to create a
  Desktop shortcut for the selected machine. Linux can also add the
  module to the app launcher. Browser and Connect bookmarks follow the
  active machine tab.
- Shell Kit 0.1.10 describes the optional [shortcut operations](docs/shell/migrations/0.1.9-to-0.1.10.md).

## 0.28.1 — 2026-12-23

- Fix **Connect to a server** appearing when Agent Harness opens the
  OpenCode Rune workspace. The serving machine completes sign-in before
  opening the workspace. Existing cookie-based launches still work.
- The same sign-in works with a reviewed OpenCode Home Screen icon. If an
  icon needs a new login, renew its approval from the signed-in Mobile view.

## 0.28.0 — 2026-12-21

- With Dashboard 0.9.0, add Git repositories and HTTPS module indexes
  per machine in **Settings → General → Install module**. Updates follow
  the installation's source. Switching sources requires a separate review.
- Browse a machine's installed local builds and edits from another hub.
  The destination checks the signed code, publisher and reviewed digest.
  Runtime data, settings and permissions stay on the source.
- `orqella module guide` explains how to prepare code for sharing.

## 0.27.3 — 2026-12-20

- Open one module on a specific machine with `orqella open --focus files`
  or `orqella open --focus terminal --node studio`. Add `--no-open` to
  print a bookmark. Install and approve [Orqella Focus](https://github.com/orqella/orqella-focus)
  on the serving hub first.
- A Focus shortcut applies to one visit. An unavailable or changed target
  needs your attention before opening. Focus can distinguish a tab reload
  from a new visit and recognize the same local installation after a restart.
- [Dashboard 0.8.5](https://github.com/orqella/orqella-shell/releases/tag/shell-v0.8.5)
  adds **Open in Focus** to compatible module pages.

## Desktop 0.6.2 — 2026-12-20

- On Windows, keep the startup and Settings pages inside Desktop. Opening
  them in the default browser could leave the main window unresponsive.

## Desktop 0.6.1 and Shell Kit 0.1.9 — 2026-12-20

- Desktop opens `orqella://module/files?hub=desk` in an approved Focus
  installation on a matching hub. Add `&node=studio` for a peer. A running
  dashboard asks before leaving your work.
- Shell Kit adds optional machine tabs and per-installation Mobile startup
  preferences. See the [migration guide](docs/shell/migrations/0.1.7-to-0.1.9.md).

## 0.27.2 — 2026-12-20

- Keep an active OpenCode Home Screen editor connected when the same
  Mobile client unlocks a new dashboard session. With a compatible Mobile
  build, a fresh grant can restore the same approved OpenCode sign-in after
  expiry or a hub restart. Use **Refresh icon login** once to enable it.
- Home Screen machine pickers now distinguish **Review changes** from
  **Unavailable**. Renew changed installations through **Manage** in Mobile.

## 0.27.1 — 2026-12-20

- On a multi-machine Home Screen icon, Terminal 0.3.9 can open a new tab
  on a reviewed machine without disconnecting shells on other machines.
  Each installation keeps its own document, permissions and sockets.
- Open same-device Tailscale dashboard bookmarks on the verified local
  dashboard when available. Use `?direct=1` to stay on the Serve origin.
- Confirm OpenCode pairing independently of the cached app landing page.

## 0.27.0 — 2026-12-19

- Switch between independent copies of Files from Dashboard 0.8.2 or
  [Atlas 0.1.7](https://github.com/orqella/orqella-atlas/releases/tag/shell-v0.1.7).
  Each machine keeps its own folder, storage and grants.
- With a compatible Mobile build, choose **Add to Home Screen → Choose
  machines** to review installations for one icon. Existing single-machine
  icons keep their original scope. An offline machine stays in the chooser.
- Compare storage in System with separately reviewed query and export
  permissions. Shell Kit 0.1.7 adds opt-in navigation, custom selectors,
  typed reads and user-confirmed actions for module authors.
- Fix OpenCode sign-in when opening a signed Home Screen app.

## 0.26.0 — 2026-12-19

- Install Core 0.26.0 and Desktop 0.6.0 from independently verified
  downloads. Their update feeds, Dashboard 0.8.1 and Shell Kit 0.1.5
  require new Minisign 2 SLH-DSA publishers. Review dashboard publishers
  again and re-sign Git modules with ML-DSA-65.
- Hub HTTPS and WSS require TLS 1.3 with X25519MLKEM768. Update Mobile
  and re-enroll Home Screen installations without clearing browser data.
  Direct settings report the WireGuard protocol when Tailscale provides it.
- Startup and backup restore retire old Tailscale pairings that lack a
  verified node ID. This lets fleet discovery reconnect to verified hubs
  without a pairing code. Clients that relied on an old pairing need a new
  code. LAN and node-bound pairings keep working.

## 0.25.0 — 2026-12-18

- Use cards from several machines side by side, including multiple copies
  of the same module. In Dashboard 0.8.0, choose **Edit** to search by
  machine or module. Open a card on its own machine and return to the board.
- **Sync** keeps the source machines, dashboard icon and both layouts. Update
  both hubs to 0.25.0 for this option. Choose **Use local modules** for the
  previous behavior. Missing machines keep their places on the dashboard.
- Sync leaves installations, permissions and Home Screen approvals on their
  original machines. Remote Home Screen cards still need a verified Tailscale
  fleet route. See [Home Screen setup](docs/HOME_APPS.md).

## 0.24.0 — 2026-12-18

- Install a saved dashboard from Mobile 0.10.0 with **Add to Home Screen**.
  The embedded Dashboard 0.7.0 lets you draw a custom icon in Settings →
  Dashboards and review each card's machine and permissions before setup.
- Interact with cards, tap a title to open its module page, and return to
  the dashboard. Saved layout changes appear without losing in-progress
  edits in retained cards.
- Include explicitly selected cards from verified Tailscale fleet machines.
  Removing a card cuts off its access. New cards, replacement installations
  and changed permissions require another review. See [Home Screen setup](docs/HOME_APPS.md).

## 0.23.0 — 2026-12-18

- Mobile 0.9.0 can use one Home Screen icon for a module or supported
  forwarded app. Eligible icons automatically choose between verified
  system Tailscale and the unlocked Mobile bridge without changing browser
  storage or resending interrupted requests. No per-app HTTPS setup is needed.
- Approved direct access can continue when Mobile locks or closes, up to
  the original session expiry (at most 24 hours). Use **Disconnect web app**
  to revoke access. See [Home Screen setup](docs/HOME_APPS.md).
- Standalone module pages can open external links and better accommodate
  phone safe areas and the on-screen keyboard.

## 0.22.0 — 2026-12-18

- Open an enabled module page on its own from Mobile 0.8.0. The embedded
  official dashboard 0.6.2 offers **Add to Home Screen** on supported
  clients. Each launch is limited to the selected machine and module.
- Optionally pair a local module or forwarded web app with a dedicated
  HTTPS service over system Tailscale. Independent access can outlive a
  Mobile lock or exit. See [setup, revocation and preview limitations](docs/HOME_APPS.md).
- Pair the Windows installer with the existing Desktop 0.5.2 release.

## 0.21.0 — 2026-12-17

- Choose an approved dashboard for this visit, this client or the whole
  hub. Use **Shells and recovery** or Ctrl/⌘+Shift+Period to return to the
  embedded UI, inspect updates or repair a damaged copy.
- Introduce schema 2 packages and the independently versioned Shell Kit
  0.1.0. Back up before upgrading and follow the
  [cutover guide](docs/shell/migrations/cutover.md). Legacy packages need
  explicit import and approval. Update native clients and Connect together.
- Keep module grants separate from dashboard approval. Preserve dashboard
  layouts across products and check revisions before applying shared edits.
  Manual updates now require the exact review returned by the update check.

## Desktop 0.5.0 — unreleased

- Use adapter 1 for dashboard startup, module and app frames, native
  controls, and downloads. Open recovery from the native menu even when
  the selected dashboard fails to start.

## 0.20.0 — 2026-12-14

- Add best-effort dashboard sync. Each dashboard in **Settings → Dashboards**
  has a **Sync** button that pushes its card selection and desktop/mobile
  layouts to every paired or discovered machine. Each machine includes only
  modules it has installed; offline machines and older daemons are reported
  without blocking the rest. Update the hub and target machines to use it.
- Bundle [Shell 0.5.0](https://github.com/orqella/orqella-shell/releases/tag/shell-v0.5.0)
  with the dashboard Sync action.
- HTTP API 1.1 and module protocol 1 remain compatible.

## 0.19.0 — 2026-12-14

- Bundle [Shell 0.4.0](https://github.com/orqella/orqella-shell/releases/tag/shell-v0.4.0)
  with one Build workspace for new modules and edits, separate drafts per
  machine and target, searchable sessions and progress on desktop and mobile.
- Choose **Review before install** to inspect files and permissions before
  applying a build. Approval is tied to the reviewed source. Automatic
  installation remains the default; sensitive permissions still need approval.
- Fix a failed workshop with an agent on a separate copy, recover interrupted
  work, and compare edits against the latest installed source. Update both
  the hub and the target machine to use the new workshop features.
- Open the result, add a card to a shared dashboard or continue editing.
  Stay in Build by default or follow the conversation in the configured viewer.
- Fix opening a remote module whose HTML omits an explicit document head.
  HTTP API 1.1 and module protocol 1 remain compatible.

## Desktop 0.4.9 — 2026-12-14

- Restore Terminal and other WebSocket connections when Desktop connects
  directly to an HTTPS hub. The gateway now verifies the hub's TLS certificate
  and omits the upstream URL from WebSocket connection errors.

## 0.18.3 — 2026-12-14

- Fix Terminal repeatedly showing “Connection lost” after switching machines.
  The hub now uses certificate-verified WebSockets for modules and apps on
  HTTPS peers. Update the hub serving the dashboard to get this fix.
- Bundle [Shell 0.3.2](https://github.com/orqella/orqella-shell/releases/tag/shell-v0.3.2)
  so external links from Feed and other modules open in the system browser
  on Desktop even when popups are blocked.

## Desktop 0.4.8 — 2026-12-13

- Fix desktop-client external links in Linux AppImage builds by running
  `xdg-open` with the host library path instead of the AppImage's bundled
  libraries, and log helper spawn failures instead of discarding them.

## 0.18.2 — 2026-12-13

- Add `external.open` to the host API. The SDK now routes `target="_blank"`
  links with `rel="noopener"` or `rel="noreferrer"` through the trusted shell,
  so sandboxed module frames can open Google, YouTube, and other providers
  that refuse to render in a sandboxed popup.
- Serve the selected dashboard theme to sandboxed module frames without a shell
  session. Modules opened from `orqella open` now follow the selected theme
  instead of falling back to Nocturne.
- Bundle [Shell 0.3.1](https://github.com/orqella/orqella-shell/releases/tag/shell-v0.3.1)
  with the `external.open` handler.

## Desktop 0.4.7 — 2026-12-13

- Restore automatic connection to local and saved hubs running Orqella
  0.18.x. Desktop now accepts HTTP API `1.1` and other numeric `1.x`
  versions as well as `1`, instead of returning to the connection screen.

## 0.18.1 — 2026-12-13

- Bundles [Shell 0.3.0](https://github.com/orqella/orqella-shell/releases/tag/shell-v0.3.0)
  for new installations and offline fallback. Welcome and Home offer Feed,
  Files and System through the catalog, with permission review before use.
- Home replaces the Ecosystem launcher. Resume recent apps, dashboards and
  builds across devices connected to the same hub. See pinned apps first,
  filter by machine or switch to **By machine**. Expand **Offline machines**
  to find cached apps and wake supported machines.
- Restores the child process import needed for clean browser gateway builds.

## 0.18.0 — 2026-12-13

- Default installers now set up only Orqella and startup at login. New hubs
  start without a Build agent. Choose a coding agent, review Agent Harness in
  the catalog, or enable Direct over Tailscale at first launch or in Settings.
  Existing configurations are preserved. Updates refresh only installed skills.
- `orqella setup --install-opencode --no-agent-harness` now sets up only
  OpenCode, without provisioning skills or checking Tailscale.
- Shell 0.2.0 adds hub search, machine-specific pins, recent apps, dashboard
  recipes and change history. Dashboard edits check for concurrent changes
  and keep unsaved work available for recovery.
- Preview module changes before applying them. Recover prior code, retained
  module data and interrupted builds from the dashboard.
- Faster startup and machine switching, fewer repeated inventory checks and
  better caching of verified shell assets. Hidden dashboards release their frames.
- Improved backup restore, update rollback and session checks. HTTP API 1.1
  and module protocol 1 remain supported.

## Desktop 0.4.6 — 2026-12-13

- Clarify how to use a local service or connect to another hub, and update
  manual pairing instructions. Tighten gateway isolation for app surfaces.

## 0.17.4 — 2026-12-13

- Remote app proxies forward the raw percent-encoded path too, so an encoded
  path segment (such as ComfyUI's `workflows%2F<file>`) works on a peer machine
  as well as on the local hub.

## 0.17.3 — 2026-12-13

- The proxy forwards the raw, percent-encoded path instead of the decoded
  wildcard capture. APIs that encode a path inside one segment, such as
  ComfyUI's `/api/userdata/workflows%2F<file>`, no longer 404 through an app
  surface. Trailing slashes and `..` validation are unchanged.

## 0.17.2 — 2026-12-13

- Proxy mounts with `rewrite_origin` also present `Sec-Fetch-Site: same-origin`
  upstream. ComfyUI rejects every cross-site request before its app loads, and
  the desktop client serves each app on its own loopback IP, which browsers
  classify as a different site. The app rendered a blank page there; same-site
  browser app origins were unaffected.

## 0.17.1 — 2026-12-13

- The proxy preserves a trailing slash on the forwarded path. Upstreams that
  route `/dir` and `/dir/` differently, such as ComfyUI's CueForge app at
  `/mobile/`, no longer redirect into a loop behind an app surface.

## 0.17.0 — 2026-12-12

- Proxy mounts can present the upstream's own Origin instead of the browser's.
  `rewrite_origin` is available on `[[proxy]]` and through `proxy.configure`, so
  a loopback app that rejects a foreign Host/Origin pair, such as ComfyUI,
  works behind an Orqella app surface without disabling its CSRF guard. Off by
  default; existing mounts and their Origin handling are unchanged.
- The proxy no longer forwards a duplicate Origin header when it synthesizes
  one, and the Origin substitution is covered by the proxy conformance tests.

## 0.16.1 — 2026-12-12

- Shell updates work without any signing-key setup. The daemon embeds the
  official release public key from `release/orqella-update.pub` at build time
  and uses it when `[shell] public_key` and `[update] public_key` are empty.
  Previously a machine with no configured key reported an available update but
  every apply failed with `no shell signing key is configured`.
- Shell checks and applies now share one signature policy. A bundle that apply
  would refuse is no longer advertised as an available update, and a missing or
  invalid signature fails the check with a visible error.
- Fleet shell updates log the machine and reason when a peer fails, and report
  the action as failed instead of installed when the peer returns `ok: false`.
- The daemon release workflow can sign the update manifest in CI from
  `MINISIGN_PRIVATE_KEY` and `MINISIGN_PASSWORD`, including a passphrase-protected
  key. Offline signing with `scripts/release-sign.sh` still works.

## 0.16.0 — 2026-12-12

- The dashboard shell moved to the public
  [`orqella-shell`](https://github.com/orqella/orqella-shell) repository and is
  pinned as the `web/` submodule. The daemon still embeds that copy as a
  fallback.
- Shell bundles: the daemon can install a signed, versioned dashboard shell
  under `<data>/shell/` and serve it from its own origin, with no daemon
  rebuild, binary replacement, or restart. `orqella shell
  status|check|update|install` manages bundles locally; incompatible bundles
  are refused and the embedded shell is served.
- Remote bundles are minisign-signed and require both an archive checksum and a
  verified `tree_sha256`. The updater selects the newest release compatible
  with the daemon's API range and aborts on a signature failure instead of
  silently downgrading.
- `GET /api/v1/info` now reports `api`, `shell` (version, source, supported API
  range, bundled fallback), `sdk_protocol`, `broker_protocol`,
  `dashboard_document`, and `config_version`; `/healthz` reports
  `api_version`, `shell_version`, and `shell_source`. `api_version` remains
  `"1"`, so desktop, mobile, and browser clients need no changes.
- Settings → General → Shell shows the active shell and provides Check,
  Update this machine, and Update all machines. Fleet updates fan out over the
  existing peer routes.
- MCP: `orqella_shell` (read) and `orqella_shell_update` (dev, apply requires
  `confirm: true`).
- `orqella backup` includes installed shell bundles and restores them.
- `sdk.js` is owned by the daemon (`src/assets/sdk.js`) and injected into every
  module document, so a shell bundle cannot replace the module compatibility
  anchor.

## Desktop 0.4.4 — 2026-12-10

- Auto-connect to the local Orqella daemon on launch when it is running for the
  same user. The daemon's bootstrap token verifies ownership, so another
  account's daemon is never opened automatically.
- Direct over Tailscale now finds hubs instead of asking for a Serve URL. A
  local daemon's tailnet peer list is the preferred source; without one, the
  desktop uses the system Tailscale netmap, probes candidates at `/healthz`, and
  opens the only hub or shows a picker.
- Discovered hubs connect through their Tailscale Serve identity without a
  pairing code. Manual Serve URL and pairing-code pairing moved under
  **Advanced** and still grants a privileged native session.

## 0.15.0 — 2026-12-09

- Update serde_json to 1.0.157 for RUSTSEC-2026-0649, RUSTSEC-2026-0650, and
  RUSTSEC-2026-0659, which affect parsing untrusted JSON.
- Modules may declare exact HTTPS embed origins with `[ui] frame_origins`.
  The daemon adds them to the module document's CSP `frame-src`, including
  per-module browser origins and relayed module documents, without changing
  the shell CSP or the module iframe sandbox. Entries are validated as origins
  (no paths, credentials, or wildcards) and capped at eight per module.
- A module that declares `frame_origins` uses a unique per-module browser
  origin on the default local host, so provider scripts and storage have a real
  origin. Modules without the declaration keep the opaque-origin fallback;
  Safari-style clients and `moduleOrigins=0` keep it too.
- Close floating dialogs only when the press started on the backdrop.
  Dragging from inside a dialog and releasing outside no longer closes it.
- Ecosystem home: show every module link on each machine and every pinned
  module; the `+N more` overflow buttons are gone. Tiles drop the description
  line, allow the title to wrap to two lines, and use a consistent height.
- Ecosystem pins are stored in the daemon's shared dashboard document instead
  of only this browser's localStorage, so favorites survive a new origin or an
  embedded proxy port and follow the user across clients.
- Ecosystem home on desktop: hosts are compact vertical columns sized to the
  longest module name, balanced across rows when they do not fit. Row splitting
  stops before a host drops below its header and three module rows; further
  hosts scroll below. Mobile keeps the existing card layout.
- The README publishes the minisign release key and a command for verifying
  release manifests.

## Desktop 0.4.3 — 2026-12-07

- Linux AppImage: point GStreamer's scanner variables at the bundled plugin
  scanner. The linuxdeploy GStreamer hook writes a scanner path that does not
  exist, which can still abort video playback even when the plugin set is
  bundled.

## Desktop 0.4.2 — 2026-12-07

- Linux AppImage: bundle the GStreamer media framework, and fall back to the
  host's GStreamer plugins and plugin scanner when the bundle has none. This
  fixes the `appsink`/`autoaudiosink` missing errors that aborted the web
  process when the Files preview opened a video.

## Desktop 0.4.1 — 2026-12-07

- Linux desktop: on NVIDIA + Hyprland, keep WebKitGTK's DMA-BUF renderer and
  NVIDIA explicit sync by creating the GL paint context before the first frame.
  This removes the previous explicit-sync-off workaround, which avoided the
  `Error 71` startup failure but made scrolling on static pages sluggish.
- Linux desktop: build the AppImage on Ubuntu 24.04 so it bundles a current
  GTK/WebKitGTK stack instead of the Ubuntu 22.04 libraries.

## 0.14.1 — 2026-12-07

- Dashboard: keep the read-only session banner above the fixed mobile shell so
  narrow Android WebViews show the full notice instead of a clipped yellow
  strip.

## 0.14.0 — 2026-12-06

- Tailnet fleet: every Orqella hub on the tailnet is discovered automatically
  over its Serve endpoint and appears in the machine selector without a pairing
  code. Fleet requests are authorized by a verified Tailscale Serve identity
  (`tailscale whois` plus the forwarded source address), so Tailscale ACLs are
  the boundary. Pairing remains available for non-Tailscale/direct routes.
- Install and setup now check whether Tailscale is installed, connected, and
  ready for Direct, and print the install or sign-in step when it is not. The
  check runs at the end of every installer and is available later as
  `orqella tailnet check`.

## 0.13.0 — 2026-12-06

- Browser gateway: interactive Tailscale login discovers Orqella hubs from the
  netmap, auto-connects when one hub responds, and only shows the machine list
  or Advanced Serve URL when discovery needs a choice.
- Tailnet: the hub owner can control its dashboard without a `browser_users`
  entry, and `browser_control` defaults on.
- Browser gateway modules now share the gateway origin so the root service
  worker proxies their assets, APIs, SSE, and WebSockets. Public node state is
  memory-only and the IPN/auth key are not exposed.
- Hardened hub discovery: rerun scans after netmap updates, tear down the old
  hub when switching, and clear auth-key/control fields before loading a shell.
- App proxy: strip Tailscale and forwarded-identity headers before forwarding
  to an upstream app, so apps such as Home Assistant do not reject Serve
  requests through their trusted-proxy checks.
- Public browser gateway: forwarded apps such as Home Assistant now load on
  the gateway origin and proxy their assets, APIs, navigations, and WebSockets
  to the hub app host.

## 0.12.0 — 2026-12-06

- Orqella is now Tailscale-native. Remote access uses the user's existing
  tailnet: Tailscale supplies identity, ACLs, NAT traversal, DERP, and DNS,
  while Orqella supplies the local app platform.
- Added Direct over Tailscale: Serve lifecycle on a dedicated HTTPS port,
  `tailscale whois` browser identity verification, explicit `browser_users`
  allowlisting, tailnet peer routes, and pairing/native unlock.
- Added the browser WASM gateway and transport for HTTP, WebSocket, SSE,
  uploads, downloads, app origins, and privileged Serve sessions.
- Removed Orqella Link and its cloud dependencies: Link runtime and SSH server,
  Iroh/WebRTC browser bridge, Link and tunnel crates, Link APIs/settings, the old
  browser client, Link installer/firewall steps, and Link documentation.
- Desktop 0.4.0 is Tailscale-only and keeps pairing, native unlock, and the
  loopback gateway.
- Mobile apps are Tailscale-only and no longer include Link accounts, passkeys,
  Link tunnels, or UniFFI/JNI native bindings.
- Hardened the gateway and daemon: explicit browser-control allowlists, safer
  forwarded-address handling, Serve retry, paired-device backup/restore,
  reverse pairing tokens, peer-token rotation, and single-controller gateway
  routing.

## 0.11.3 — 2026-12-03

- Fixed full apps opened through Link. Link forwards dashboard traffic over the
  daemon's Unix socket, and that listener skipped the Host-header rewrite used
  by the TCP listener, so app paths such as `/lovelace/0` fell through to the
  shell router and returned 404. Both listeners now share the same app-host
  routing.
- App origins now accept a one-time `__orqella_tunnel` query token and answer
  it with a redirect that strips the token and sets a cookie. Native shells
  preserve the token when they append the app path or handoff, so the first
  navigation unlocks the app listener even when the WebView withholds
  cross-port cookies. Bumped the shell `frames.js` asset version so cached
  clients fetch the token-preserving script.
- The app proxy strips `x-orqella-bootstrap` before forwarding, so proxied
  apps never receive the hub's privileged shell capability.
- Updated the Orqella skill documentation for the current dashboard and module
  model.

## 0.11.2 — 2026-12-02

- Reduced Link control-plane traffic. Daemons heartbeat every 60 seconds (the
  interval is advertised by Link and tunable server-side), device lists and
  tickets use compact payloads, peer authorization uses a single-device lookup,
  offline peers are skipped when building local forwards, and peers refresh
  every five minutes.
- Desktop 0.3.8 upgrades the desktop client to Tauri 2.13.0 and
  `tauri-build` 2.8.0. This moves the Linux build to the current GTK/WebKit
  bindings (clearing the unsound `glib` 0.18 advisory), picks up patched
  `cookie` handling, and requires Rust 1.92 or newer to build.
- Refreshed the daemon lockfile to `russh` 0.65.4, `rsa` 0.10.0, and
  `ssh-key` 0.7.0-rc.12, clearing RUSTSEC-2023-0071. The documented
  `curve25519-dalek` 4.1 ignore remains because `ed25519-dalek` 2.2 has no
  patched 4.x release.
- Fixed blank full-app surfaces in the iOS shell. iOS only binds `127.0.0.1`
  on `lo0`, and iOS 26 WebKit stalls WebSocket handshakes on literal IP
  origins, so the tunnel now gives each iOS app a stable `localhost` port
  instead of a `127.0.0.x` address. The iOS app partitions cookies and origin
  storage with a per-app `WKWebsiteDataStore`.
- A native shell with an app-origin resolver now refuses to fall back to the
  canonical app host when resolution fails, showing an error instead of a
  blank frame. OpenCode session routes now derive their server key from the
  resolved app origin, so the native workspace connects to the origin it is
  actually loaded from.
- Allowed the browser client's production shell origins in the app-client
  `frame-ancestors` CSP, fixing blank full-app surfaces in the hosted browser
  client.
- Pinned `wmi` to 0.18.1 so the Windows daemon resolves a single
  `windows-core` version. The previous lockfile mixed `windows-core` 0.61 and
  0.62 and failed the Windows build.

## 0.11.0 — 2026-11-30

- The home view is now the Ecosystem launcher built into the shell. It lists
  every online machine and the module pages installed there, keeps per-machine
  pins and an offline snapshot cache in local storage, and opens a page on its
  machine through the existing wake flow. The Ecosystem module is no longer
  required and has been removed from the module index.
- Removed the protected Overview dashboard. Custom dashboards are now purely
  additional card grids created in **Settings → Dashboards**; the daemon no
  longer stores an `overview` visibility map or reserves the `overview`
  dashboard id. Existing dashboard records keep their custom dashboards, and
  stale overview data is ignored.
- Fresh daemons seed one deletable **Dashboard** containing the installed
  modules that provide an overview card. Modules installed later appear there
  automatically when they set `overview_default = true`; hiding a card keeps
  that choice, and deleting the dashboard stops the automatic population.
- Build sessions now have durable history controls: refresh the list, remove a
  finished session, clear all finished sessions, and recover an interrupted
  job from its workshop copy. The same actions work for jobs on Link machines.
- The browser client now runs module surfaces on per-module isolated origins
  and no longer shows the old opaque-origin warning.
- Updated `curve25519-dalek` to 5.1.0 where the graph permits and documented
  the remaining AVX-512 advisory ignore for the stable-baseline release build.
- Native mobile shells can expose a **Keep connection alive in the background**
  switch in the Mobile settings card; the shell shows it only when the native
  bridge supports the feature.
- Unsandboxed sidecars no longer require bubblewrap. The sandbox tool is
  checked only when both the global policy and the module manifest request
  sandboxing, and the error names the module.

## 0.10.2 — 2026-11-28

- Added on-demand machine probing. `POST /api/v1/nodes/refresh` probes every
  configured peer and `POST /api/v1/nodes/{node}/probe` probes one machine;
  node responses and `orqella_nodes` now include `checked_at`, and the
  dashboard shows how long ago an offline machine was checked. Wake-on-LAN
  polling uses the targeted probe instead of refreshing the whole list.
- Waking a sleeping peer now also opens a short TCP connection to its LAN SSH
  port to trigger a macOS Bonjour Sleep Proxy, the same way an SSH client wakes
  a Mac. Magic packets are sent to the peer's unicast address, the subnet
  broadcast, and the limited broadcast (`255.255.255.255`) because Wi-Fi access
  points often drop the subnet broadcast for sleeping clients. User-driven
  requests for an offline peer trigger the same best-effort wake, and the
  explicit wake action retries the peer for up to 45 seconds.
- Added **Settings → Fleet**, a machine × module version matrix across every
  reachable machine. It shows installed versions, missing modules, disabled
  modules, and update availability from the module index or a git upstream,
  with per-cell, per-module, and per-machine update actions. Per-module
  settings, permissions, and sidecar controls stay on the existing Modules tab.
- Added `wake: true` to the `modules.open` host action. When the target is
  offline, the shell runs its normal cancellable wake flow and opens the module
  after the machine comes online.
- Reworked the Ecosystem module into a launcher: online machines and their
  usable app pages, per-machine pins, in-card overflow sheets, and a collapsed
  offline footer that wakes machines on demand. Versions, drift, install counts,
  and metrics were removed from the card; version maintenance now lives in
  Settings → Fleet.
- Dashboard card drops now push displaced cards into the next free slots
  instead of rejecting a drop over multiple cards. This makes it possible to
  move a full-width card above a row of smaller cards. Layout edits are marked
  in local storage before the layout write is acknowledged, retried on
  `pagehide`, and resumed on the next load if a reload or failed request
  interrupts the write, so an older server layout cannot overwrite a newer
  local arrangement.
- Added the `modules.read` host permission and `modules.list` host API for
  cross-machine module inventory, plus the permission-free `modules.open`
  shell navigation action. Together they let an overview card list the modules
  installed on every online machine and jump directly to a module page on its
  machine. The inventory response strips config, permissions, git state,
  sidecar output, and WebSocket tokens, and reports per-node failures so one
  stale peer does not hide the rest of the ecosystem. `nodes.list` exposes the
  local hub's `link_id` alias, and `modules.open` accepts it plus a unique-name
  fallback, so a card rendered from a peer can navigate back to the hub.
- Added Windows Authenticode signing for release artifacts with Azure Artifact
  Signing. The Windows daemon, combined NSIS setup, and desktop bundles are
  signed and verified in CI; local Tauri builds stay unsigned. See
  `docs/WINDOWS_SIGNING.md`.
- Desktop 0.3.7 rebuilds the desktop bundles with Windows Authenticode signing;
  there are no desktop behavior changes in this release.
- Unsandboxed sidecars now show the warning inside the `backend` permission
  description. Checking `backend` accepts it, so the separate acknowledgment
  checkbox is gone.

## 0.10.1 — 2026-11-28

- Fixed **Restart Link** and Link re-sign-in failing with `Failed to bind
  sockets: Address already in use (os error 98)`. The browser WebRTC bridge held
  a strong reference to the previous Link manager, so its fixed UDP port was
  never released. The bridge now holds a weak reference, Link restarts clear it,
  and binding retries briefly while an old endpoint finishes closing.
- Desktop 0.3.5 rebuilds the shared Link transport with this fix.

## 0.10.0 — 2026-11-27

- Added the Orqella MCP gateway. `orqella mcp` serves the running daemon over
  stdio with read-only, dev, and admin profiles; status, nodes, metrics, module
  detail/logs, catalog, builds, dashboards, resources, and prompts. Writes are
  audited and destructive administration remains in Settings. Modules can
  contribute namespaced tools with the `mcp` permission and a `[mcp]` manifest
  section; the daemon validates schemas, keeps tools hidden until consent, and
  proxies calls to the module sidecar. Added `GET /api/v1/mcp/tools`,
  `POST /api/v1/mcp/module-tools/{module}/{tool}`, and
  `GET /api/v1/nodes/{node}/system` for peer metrics.
- The daemon can serve the same MCP gateway over Streamable HTTP at `/mcp`
  when `[mcp] enabled = true`. It uses a dedicated `<data>/mcp.token` bearer
  capability, supports the stateless 2026-07-28 lifecycle and legacy sessions,
  and reuses the stdio tool/resource/prompt implementation. Added
  `orqella mcp --print-http-config`.
- Agent Harness sessions now receive the local Orqella MCP server. ACP
  harnesses get it through `session/new`, `session/load`, and
  `session/resume`; OpenCode's managed service gets a service-wide
  `orqella-harness` entry through its dynamic MCP registry. The harness settings
  can disable it or choose the `read`/`dev` profile; the sidecar uses the
  daemon's `ORQELLA_BIN` and host `HOME`.
- Added `download.prepare` and the `downloads` host permission. A module can
  stream a file from its sidecar to the browser through the daemon with native
  download progress, correct filenames, and range/resume support. The shell
  starts the download; module code never receives the ticket URL.
- The desktop client now percent-decodes the URL filename before saving, so
  spaces and Unicode names are preserved.
- Prepared downloads now navigate a hidden child frame instead of the shell.
  A WebView without a download handler cannot replace the dashboard with the
  file; the iOS and Android shells show a clear unsupported message.
- Added the first-party Files module: a read-only file browser with root
  switching, search, in-page image/text previews, and single-file or zip
  downloads.
- Files now streams browser-playable video and audio and displays images
  through the same-origin `media.capability` route. Tapping a file on mobile or
  double-clicking it on desktop opens the viewer; long-press or right-click
  opens the context menu with Download. Remote module media capabilities are
  rewritten to a node-scoped prefix and proxied to the peer.
- Files transcodes video with ffmpeg: native HLS with on-demand segments on
  Safari/iOS, fragmented MP4 over the module WebSocket and Media Source
  Extensions on Chrome/Firefox and the desktop app, and direct playback as the
  fallback. HLS sessions are cached under the module's `data/hls/` with a
  bounded LRU.
- The desktop client exposes a native window fullscreen bridge for module viewers;
  the shell hides its rail while native fullscreen is active. Android WebViews
  now implement `onShowCustomView`/`onHideCustomView` for video fullscreen.

## 0.9.5 — 2026-11-26

- Added pull-to-refresh to the iOS and Android apps. The dashboard reports
  whether its main scroller is at the top and the native shell owns the
  gesture, spinner, and reload; desktop and browser behavior is unchanged.
- Fixed mobile module cards losing scripts, styles, and WebSocket connections
  after a full reload. Sandboxed module frames may fetch static `/m/` and
  `/assets/` files and module WebSockets without the tunnel cookie; shell
  documents, API routes, app proxies, and peer routes remain behind the tunnel
  token, and module WebSockets still validate their per-frame token.
- Fixed the Android dashboard's first load when the WebView is wrapped for
  pull-to-refresh.
- Added the Night City built-in theme: btop++'s Default palette, monospace
  type, and cycling green/olive/violet/rose card accents over Foundry's clean,
  geometric chrome.
- Retired the first-party Catppuccin themes. The `catppuccin-mocha` and
  `catppuccin-latte` ids remain legacy aliases for Nocturne and Daybreak, so
  saved `theme` selections keep working.
- Added `orqella skill --install`, and `orqella setup` now installs the bundled
  skill into `~/.agents/skills/orqella` plus `~/.claude/skills/orqella` when
  present. `orqella update apply` refreshes it. The skill now maps every public
  doc and explains how to fetch it without a source checkout.
- Build and edit prompts no longer wrap `AGENTS.md`/`TASK.md` in
  untrusted-project guidance; the module workspace and the installed Orqella
  skill provide the task context.

## 0.9.4 — 2026-11-25

- Improved the dashboard shell's mobile responsiveness and app-frame layout.
- Kept the screen awake while a full app surface is open, with a setting to
  disable it.
- Cached the browser client's Link browser-device token across reconnects, so a
  dropped transport no longer requires another interactive sign-in.
- Fixed the btop theme mapping.

## 0.9.3 — 2026-11-25

- Fixed Link forwards bridging the wrong halves of a stream. The target wrote
  responses back into its local socket instead of the iroh stream, while the
  source wrote requests back to the local client. SSH, peer API, and app proxy
  traffic now reach the target service, and the regression test verifies a
  distinct response instead of an echo.
- Stopped propagating an HTTP client's request-side half-close to the peer's
  local server. That half-close made the peer's HTTP server drop the response,
  which broke every peer probe and forwarded app request.
- Added a first-response timeout for peer forwards so a peer that restarted
  cannot leave a cached QUIC connection that looks open but never answers.
- Desktop 0.3.2 and mobile 0.2.2 rebuild the shared tunnel with the corrected
  source bridge.

## 0.9.2 — 2026-11-25

- Fixed a critical updater bug that could install a zero-byte `orqella` binary.
  The extractor treated the `skills/orqella/` directory as the executable, so
  `orqella update apply` broke installs that used an archive containing that
  directory. The extractor now requires a regular file, and release archives
  place the daemon binary first so older updaters also pick the right entry.
- Added regression coverage for tar and zip archives that contain a directory
  named like the binary, and a release-packaging check that the binary is the
  first archive entry.

## 0.9.1 — 2026-11-25

- Restored managed relay credentials for NAT traversal and signaling. Relay
  traffic is used to establish a direct path; application data (SSH, peer API,
  module/app proxy traffic, and browser WebRTC) remains direct-only and a
  connection that selects a relay path for data is closed. This corrects the
  0.9.0 over-correction that disabled relay-assisted hole punching.
- Restored the browser client's managed-relay bootstrap path and corrected its
  asset cache versions. The browser still rejects relayed application data.
- Restored the mobile and desktop tunnel relay setup so clients behind ordinary
  NAT can hole-punch a direct path. The tunnel still closes a relay-only SSH
  stream.
- Kept the 0.9.0 forward half-close, idle-timeout, connection-reuse, probe
  backoff, metrics, pool-bound, and firewalld-detection fixes.

## 0.9.0 — 2026-11-25

- Relay mode is disabled for Link, the browser WebRTC bridge, and the native
  tunnel. Application data, SSH, the peer API, module/app proxy traffic, and
  browser WebRTC only use direct paths; connections that select a relay path
  are closed. The daemon no longer fetches or installs managed relay
  credentials, and the browser client no longer requests them.
- Fixed half-closed Link forwards pinning sockets and iroh connections forever.
  Forwards now propagate half-close, have an idle timeout, cap concurrent
  streams, and stop their per-connection tasks when the listener stops. Peer
  forwards reuse one direct iroh connection per peer and open a stream per local
  request.
- Peer health probes back off for offline devices and use a five-second timeout.
  Peer forwards reuse one direct iroh connection per peer, so a probe no longer
  creates a new connection.
- Metrics now refresh CPU and memory only, count processes cheaply, and coalesce
  concurrent `/api/v1/system` requests onto one blocking refresh. This removes
  the thousands of `/proc/*/stat` file descriptors and most of the ~110 ms call
  cost.
- Bounded HTTP idle pools and tightened Link QUIC stream/window limits so a
  single connection cannot retain unbounded memory.
- Firewall detection no longer treats an installed-but-unauthorized
  `firewall-cmd` as absent. A host running firewalld now reports it as active
  and warns when the Link UDP port cannot be inspected without elevation.

## 0.8.4 — 2026-11-25

- The Link heartbeat now carries the current entitlement, so a running daemon
  sees a trial start, conversion, or expiry without a restart. Settings shows
  the trial end date when the account is trialing.

## 0.8.3 — 2026-11-24

- Link device sign-in now shows one 8-character code. The redundant 6-digit
  confirmation code was removed from the daemon API, web settings, desktop
  transport and settings UI, and docs. The approval page now closes itself
  after the device is approved, with the existing success fallback when the
  browser owns the tab.
- The Link API already accepts and ignores the old confirmation field; this
  release aligns the clients and removes the misleading second code.

## 0.8.2 — 2026-11-24

- The shell now unloads hidden full-app and module iframes when you navigate
  back to a dashboard or another page. Previously a full app such as OpenCode
  kept running behind the visible page, including its timers, WebSockets,
  media, and animations; on WebKitGTK that could pin a web process at a full
  core and eventually abort it. Frame documents reload cleanly when reopened.
- Agent Harness 0.1.2 is the current first-party module. It coalesces streamed
  markdown rendering instead of rebuilding a whole message for every delta,
  groups discovered history under a collapsed rail section, reads live session
  status from the OpenCode service, defaults new-session folders to the current
  or last workspace, and exposes the composer hotkeys as tappable actions.

## 0.8.1 — 2026-11-24

- Fixed Settings → General → Install module reporting "Module index
  unavailable" with `HTTP 404` on every machine. The module index and both
  install actions requested a node-scoped path that repeated `/api/v1`, so the
  request matched no daemon route. The page now uses
  `GET /api/v1/nodes/<node>/module-index` and
  `POST /api/v1/nodes/<node>/modules/install`, restoring index, URL, and
  local-path installs on the local machine and linked peers. Regression in
  0.8.0.

## 0.8.0 — 2026-11-24

- Settings → General → Install module now follows the machine selector. The
  module index shows installed status for the selected machine, and index,
  URL, and local-path installs run on that machine. A hub forwards these
  requests to a linked peer with its peer token.
- Settings → Modules now manages the selected machine. Enable/disable,
  permissions, generated settings, custom settings frames, remove, export,
  sidecar restart and log, and git update/checkpoint run on that machine,
  including a linked peer.
- Fixed Link peer requests failing with `invalid peer token` after the first
  request on a reused HTTP connection. Peer forwards now disable keep-alive for
  ordinary HTTP requests on both ends, while preserving WebSocket upgrades, so
  every request goes through target credential injection.

## 0.7.0 — 2026-11-23

- Added the `node.proxy.manage:<mount>` permission and `proxy.configure` host
  API. A module can create or update its own proxy mount from its settings UI
  without editing `config.toml` or restarting the daemon. The module must hold
  both `node.proxy:<mount>` and the sensitive `node.proxy.manage:<mount>`
  grant; the public host is fixed to `<mount>.<canonical-host>`, upstream URLs
  cannot embed credentials or include a query/fragment, and every change is
  audited.
- Moved the module settings URL/local-path installer above the curated module
  index so it is available before the index finishes loading.
- Release hardening: a daemon release now fails closed when
  `ORQELLA_UPDATE_PUBLIC_KEY` is configured but the tag has no signed update
  manifest. Added `scripts/attach-update-manifest.sh` for attaching a manifest
  to an already-published release, pinned NSIS 3.10 and Tauri CLI 2.12.6, and
  limited workflow write permissions to the jobs that publish.
- The macOS installer no longer removes the Gatekeeper quarantine attribute
  from the desktop app.
- Updated `url` to 2.5.9 to address RUSTSEC-2026-0592, a stack overflow when
  parsing origins from deeply nested `blob:` URLs.
- Rotated the daemon update signing key after the original key could not be
  recovered. The new public key is published in `release/orqella-update.pub`;
  daemons that pin the old key must update `[update] public_key` before
  installing updates from this release onward.

## 0.6.0 — 2026-11-23

- Release builds no longer include the staging module/app origins in the shell
  or per-module-origin CSP. Staging origins remain available in debug builds.
- Desktop releases now require a Tauri updater signing key, publish
  `latest.json` plus signatures, and poll the stable
  `https://orqella.io/desktop/latest.json` endpoint. The website build copies
  the newest published desktop manifest.
- The Linux/macOS installer and the Windows setup now install the first-party
  Agent Harness workspace by default. Both detect an existing OpenCode, Claude
  Code, Codex, or Gemini CLI and configure it immediately; when no coding agent
  is present, the Linux/macOS installer offers OpenCode and the Windows
  components page preselects it. OpenCode installs select a free default model
  from its live model catalog. Opt out with `--no-agent-harness` or the Windows
  component checkbox; control the OpenCode offer with `--opencode` and
  `--no-opencode`.
- Added `orqella setup`, `orqella setup --status --json`, and
  `orqella setup --install-opencode`. Setup installs Agent Harness from the
  curated module index, grants only that module's declared first-party access,
  detects coding agents, enables the npx adapter fallback when Node is present,
  sets the default conversation and headless agent, and adds the OpenCode app
  surface. It restarts a managed per-user service automatically after changing
  its config. Settings → Agents also has an **Install OpenCode** action for
  machines that skipped the offer during installation.
- Archive-backed module index installs no longer require Git. Module installs
  still initialize a git checkout when Git is available; without it the module
  runs as a plain directory and updates/checkpoints explain that Git is needed.
  When an index entry is a GitHub git distribution and Git is missing, setup
  downloads the pinned commit archive and verifies the index tree digest.
- Added a Gemini CLI headless-agent preset.

## 0.5.0 — 2026-11-22

- Added a one-command installer for Linux and macOS. `curl -fsSL
  https://orqella.io/install.sh | sh` resolves the latest daemon and desktop
  releases, verifies their SHA-256 checksums, installs both apps for the
  current user, installs the per-user service, and waits for the dashboard.
  The installer needs no Rust, Git, sudo, or source checkout, and supports
  version pinning, `--dry-run`, `--no-desktop`, and `--no-service`. It detects
  an already-running manual daemon and leaves the service setup to the user
  instead of starting a conflicting unit.
- Added a combined per-user Windows setup that bundles the daemon with the
  latest published Orqella Desktop setup. It installs the CLI and desktop app,
  adds the CLI to the user PATH, registers the startup entry, stops a running
  daemon before replacing it, and removes both apps on uninstall.
- Reworked the website install and download flow around the one-command
  installer: a copyable command in the hero, a platform-aware install panel,
  Windows setup detection, clearer manual archive cards, and generated release
  metadata for the installer.

## 0.4.0 — 2026-11-22

- Made Link connection state visible and recoverable. Settings now reports the
  live device name, entitlement, and any startup error, offers **Sign In Again**
  when Link rejects a saved credential, and no longer treats a stored token as
  proof that the machine is connected. A 401 during startup clears the stale
  credential and stops the retry loop instead of leaving the machine silently
  unregistered. `orqella doctor` prints the live Link state and next action.
  The read-only dashboard banner now says when the machine is not linked, and
  local unlock requires a running Link instance with a clearer error. Desktop
  local-mode Link controls authenticate with the local bootstrap token.
- Reworked daemon updates to use GitHub Releases instead of a git checkout.
  `orqella update check` finds the newest published stable `v<version>`
  release, selects the archive for the host platform, and reports the version.
  `orqella update apply` downloads it, verifies the matching `SHA256SUMS.txt`
  entry (and a signed `ORQELLA_UPDATE.json` when an update key is configured),
  replaces the running binary, and restarts the per-user service. The updater
  no longer uses `git`, Cargo, an installer script, `[update] repo/branch/
  remote/installer`, `allow_unsigned`, or `orqella update configure`.
- Moved the dashboard **Edit** control below the overview cards, aligned to the
  left edge, so the top of the dashboard stays free for content. The edit bar
  and card picker also render below the grid while editing.
- Added a fast reconnect path for mobile Link tunnels. The core now pings the
  live SSH transport instead of using an HTTP health request, reuses SSH
  certificates and relay credentials for their short TTLs, skips redundant
  device-token exchange, and uses one fewer ticket fetch when the certificate
  is cached. The mobile shells keep the dashboard WebView and open app surfaces
  mounted through a reconnect, show a non-blocking status banner, and replace
  failed connection attempts with a “Waiting for network…” state when the
  device is offline. The loopback listener is now owned by a durable core
  gateway: it stays bound while the SSH transport is replaced, app origins
  survive the swap, and requests accepted during the gap wait briefly for the
  new transport instead of failing with connection refused.
- Added browser-style page zoom to the desktop client. `Ctrl` + scroll (`Cmd` +
  scroll on macOS), `Ctrl`/`Cmd` + `+`/`-`, and `Ctrl`/`Cmd` + `0` now change
  and reset the native webview zoom, including content inside module and app
  frames. The dashboard receives only a narrowly scoped `zoom_page` capability.
- Restored `orqella firewall status|install|uninstall` for the Link direct UDP
  port. `status --check` exits non-zero when the rule is missing. The platform
  installers now ask once and install the LAN-scoped rule automatically, with
  `--firewall`/`--no-firewall` overrides for unattended installs. Link uses UDP
  7843 by default so the rule stays valid across restarts; set `[link] port = 0`
  for an ephemeral port. The helper detects UFW, firewalld, the macOS
  application firewall, or Windows Defender and never opens the port to the
  public internet. Link still attempts NAT hole punching when no LAN path is
  available, and SSH remains direct-only.
- Split backups into `orqella backup create` and `orqella backup restore`.
  Backups now include the theme override, custom themes, module signing key, and
  Link identity keys. Restore stages and validates the archive before replacing
  live files, refuses support bundles, unsafe paths, symlinks, and duplicate
  entries, and writes a pre-restore safety backup by default. `orqella backup`
  without a subcommand prints help, and restore works even when the current
  config is invalid.
- Fixed desktop-client external links doing nothing. `target="_blank"` and
  `window.open` requests now open in the system browser instead of silently
  creating no window. New-window requests to an allowlisted loopback origin
  navigate the existing window; the client never creates a second Tauri webview.
- Reworked dashboard layout. Dashboards now use the full content width, and the
  grid folds its column count down on narrower windows instead of producing
  horizontal scrolling. Desktop and mobile layouts are independent, with the
  phone using its own card order and heights. The daemon now stores layouts
  (including the Overview visibility and geometry) so every client connected to
  the same machine sees the same arrangement, and `orqella backup create` now
  includes the dashboard store. Card swap previews stay anchored instead of resetting
  their transition on every pointer move.
- Fixed the Link browser unlock always failing on a Link-signed-in hub. The
  daemon stores a device-scoped Link token, but the unlock compared accounts
  with `/v1/me`, which only accepts account session tokens. Unlock now proves
  ownership by checking that the browser's account owns this machine's
  registered Link device, and the shell shows the daemon's actual error text
  instead of a generic "Link unlock failed".
- Added `[link] port` to pin the hub's direct iroh UDP listener. Link SSH
  remains direct-only, and a connection is closed if its selected path becomes
  relay-only. Orqella does not modify host firewall rules; the UDP port is
  never exposed publicly.
- Added isolated loopback app origins for native mobile clients. The shared
  tunnel core can allocate a `127.0.0.x` listener per app, rewrite the Host
  header to the canonical app host, and keep app cookies out of the shell
  origin. The shell exposes `window.__ORQELLA_NATIVE_APP_OPEN` so mobile clients
  can present full apps in a top-level WebView; the canonical app iframe remains
  the fallback for older clients. The shell CSP advertises the mobile app-origin
  range, and the tunnel also injects those sources into the shell response so a
  newer phone works with an older hub shell.
- Fixed isolated mobile app origins dropping keep-alive requests after the
  first one. The tunnel only rewrote `Host` on the initial request, so later
  requests on the same connection reached the hub with a `127.0.0.x` host and
  fell back to the shell router; Home Assistant could then reload into a blank
  or black app surface. Every request head is now rewritten.
- Added microphone and camera capture support to the mobile shells for
  loopback shell and isolated app origins.
- Added `MobileTunnel.appOrigin(node, mount, host)` to the UniFFI surface.
- Added a Settings → Agents tab that separates the daemon's headless agent from
  the Agent Harness workspace default, puts both defaults and workspace behavior
  in one place, and embeds the agent registry. The old AI agent card moved out
  of General, and Agent Harness module settings now point to the new tab.
- Fixed btop overview cards losing their bottom border at fractional display
  scales when the card's bottom edge lands on the overview grid boundary.
- Added the btop built-in theme, modeled on btop++'s built-in "Default"
  terminal theme: black panes, monospace type, square corners, btop's four box
  border colors, titles inlaid in the top border, dark-red selection, and
  blocky green-yellow-red meters.
- Added first-party Catppuccin themes: `catppuccin-latte` and
  `catppuccin-mocha`. Both use the official Catppuccin palettes and style-guide
  mappings (mauve accent, peach secondary accent, rosewater cursor, overlay2
  selection, and 12px/6px corner radii). The `catppuccin-latte` and
  `catppuccin-mocha` ids were previously aliases for Daybreak and Nocturne and
  now resolve to these themes.
- Fixed module pages getting stuck on their boot screen when a WebView delivers
  the iframe load event after the page announces readiness. Returning to a page
  that opened an app surface now reloads it so the launch flow runs again.
- Added the Cyber built-in theme: a phosphor-green circuit grid with pulsing
  traces, faint rain, CRT scanlines, compositor-only motion, and
  reduced-motion fallbacks.
- macOS installers and `orqella service install` no longer edit `/etc/hosts`.
  Safari host entries are an opt-in `orqella hosts install` step; the dashboard
  also works at the loopback origin without them.
- Initial public repository preparation.
- Added `orqella skill`, which prints the bundled agent guide as plain text.
- The core, browser client, and desktop client share one repository and one
  release stream.
- Native mobile shells are maintained in a separate private repository.
- Orqella Link is a managed service; the public client has no account-service or
  relay configuration.
- Custom dashboard definitions and card selection are stored by the daemon and
  shared by every client connected to that machine. Card layout remains local to
  each device.
