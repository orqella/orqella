# ADR 0001: Isolated loopback origins for desktop app surfaces

- Status: accepted
- Date: 2026-11-11
- Context: Orqella desktop client

## Decision

The desktop client serves each full application on a dedicated loopback
origin, independently of whether it uses a frame or a native window:

```text
shell:  http://127.0.0.1:<stable-port>/
app A:  http://127.0.1.2:<stable-port>/
app B:  http://127.0.1.3:<stable-port>/
peer:   http://127.<hub>.<slot>.2:<stable-port>/
```

The gateway rewrites the upstream `Host`, `Origin`, `Referer`, `Location`, and
cookie `Domain` values. It also rewrites the shell CSP `frame-src` directive to
include the allocated app origins.

The original iframe rewrite hook is superseded by [adapter 1](../../../docs/shell/WIRE.md)
under [ADR 0010](../../../docs/adr/0010-interchangeable-shells.md).
The shell explicitly resolves an app origin and registers its frame.

## Why not `*.orqella.localhost`

WKWebView/Safari does not reliably resolve arbitrary `.localhost` subdomains on
current macOS without `/etc/hosts` entries. Requiring an administrator-level
hosts edit for every app is not acceptable for a desktop client.

## Why loopback aliases

- No DNS dependency.
- Distinct origin, cookie jar, localStorage, and IndexedDB per app.
- Root-relative app assets work unchanged.
- Loopback is a secure context for browser APIs.
- No public listener.
- No wildcard DNS or hosts-file management.

## Fallback

If a platform or app cannot run correctly in an iframe on a loopback alias,
use a first-party app WebView with the same gateway and a per-app data
store. Keep the dashboard mounted and never move apps onto the shell origin.

## Implementation notes

- **Native connection ownership (2026-12-30).** Accepted app windows belong
  to the gateway session. The launch stream owns only pending launches.
  Acknowledged acceptance follows loading and any handoff confirmation.
  Multiple launcher streams coexist; replacing or losing one does not retire
  accepted windows. Fresh launchers can raise an exact accepted destination.
  Home closure hides its document until remaining native windows close;
  Disconnect, Quit and target changes still retire the gateway and its apps.
- **Linux app windows (2026-12-17).** Supersede the same-window choice
  of December 16. Users need the dashboard and different apps side by side.
  Keep a non-modal GTK top-level per leased app, with native Back and Close
  controls. A dashboard route change cancels pending work but does not own
  accepted windows. Their shared stream ends with the dashboard document.
- **Linux first-party views (2026-12-16).** WebKitGTK redeemed the iframe
  grant, then sent no cookie on the redirect. The same isolated address
  worked as a top-level document. Scope the private data directory to the hub profile,
  installation, node, mount and canonical host. Never import the old shared
  WebView store. Only for that view's active grant, map partitioned
  `Secure; SameSite=None` logins to host-only first-party `SameSite=Lax`
  on loopback HTTP. Leave WebKit's third-party cookie policy intact.
- **Retire and remember (2026-12-16).** Earlier clients picked dynamic
  addresses by hash without recording the owner. Opening colliding apps in
  reverse order could expose cookies from another app. Keep unique saved
  static leases, including legacy `127.0.0.x`, but never allocate new addresses
  from that range or `127.<hub>.<slot>.1`. Leave old storage untouched.
  Persist each new dynamic slot against the exact hub profile, node, mount
  and canonical host before returning it. Refuse new leases after 253 per hub.
- macOS uses new `*.orqella-app.local` names (existing saved apps keep
  `*.orqella.local`) and unique loopback ports because
  only `127.0.0.1` exists on `lo0`. Those origins share a registrable domain,
  so app responses are marked `Origin-Agent-Cluster: ?1` to keep them
  origin-keyed.
- The shell CSP lists the gateway's app-origin allocation namespace rather than
  only the current leases. A shell document cannot learn about a later lease
  without a reload, and peer apps are leased on demand.
- The gateway rejects path-based `/p/` and `/n/<node>/p/` URLs on the
  shell listener. The dashboard must navigate to the leased origin.

## Verified

- `127.0.0.2` and `127.0.0.3` app origins load OpenCode and Home Assistant.
- Cookies/localStorage set on one app origin are not visible on the other app
  origin or the shell origin.
- The shell CSP contains the allocated app origins.
- Terminal WebSocket, OpenCode SSE, and app HTTP traffic pass through the
  gateway.
