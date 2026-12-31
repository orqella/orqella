# App surface behavior and limitations

The desktop client keeps the hub's existing app-surface contract: a module calls
`app.open` with a configured proxy mount, and the shell opens the full app.

## Native implementation

- Linux/Windows: the gateway allocates a [loopback IP per app](adr/0001-origin-and-app-surfaces.md)
  on the shell port.
- macOS: only `127.0.0.1` exists on `lo0` by default, so the gateway maps the
  canonical `*.orqella.localhost` host to `*.orqella.local`, binds a unique
  loopback port, and registers the name over mDNS with `dns-sd`. Cookies and
  localStorage remain host-scoped per app. The client needs no `/etc/hosts`
  entry and no sudo; core's Safari/browser hosts management is separate.
- The gateway installs [adapter 1](../../docs/shell/WIRE.md) before dashboard
  scripts. `resolveApp({node, mount, host}, signal)` obtains a loopback origin.
  The shell requests scoped app access. On Linux, `openApp` and `appWindows`
  let the dashboard stay visible while separate first-party windows run.
  The same mount on different machines gets distinct windows. A repeated
  plain launch raises the existing window; a new path or handoff replaces
  only its view. **Close app** (Ctrl+W) closes that app. **Back** (Alt+Left)
  steps through app history first. Accepted windows survive dashboard page
  changes, reload, recovery and closure. Closing Home hides its document while
  app windows keep the native connection alive. Closing the last app retires
  a hidden Home unless Desktop settings is still open. Reopening Desktop
  raises Home; relaunching an unchanged app destination raises its live view.
  Disconnect, Quit, gateway retirement and confirmed hub switches retire apps.
  A pending launch still belongs to its launching document until acceptance.
  Windows and macOS use `registerFrame` with the
  connected iframe and leased origin before navigating. Dispose the registration
  after failure, cancellation or closure. The gateway rejects path-based apps.
- For one-use login links the shell waits for both the document load and hub
  delivery confirmation within 15 seconds. On failure, return to the launcher
  for a new link. A delivered response does not establish login success.
- Upstream `Host`, `Origin`, `Referer`, `Location`, and cookie `Domain` values
  are rewritten.
- The shell CSP `frame-src` covers the gateway's whole app-origin allocation
  namespace, so an origin leased after the shell document loaded is still
  framable.
- App responses carry `Origin-Agent-Cluster: ?1`; the app iframe delegates
  microphone, camera, display capture, fullscreen, and clipboard. Apps can send
  native notifications with
  `parent.postMessage({ type: "orqella:notify", title, body }, "*")` when
  embedded or in the Linux app view. Both the source window and leased
  origin must match.
- HTTP, WebSocket, and SSE are streamed through the gateway.

## Previous native checks

Repeat these on each supported OS with the new adapter. The
[gateway browser tests](../../shell-kit/conformance/desktop.test.mjs) exercise
the production gateway with Chromium and simulated native callbacks.

- OpenCode loads on `127.0.0.2` with its project/session list.
- Home Assistant loads on `127.0.0.3` and reaches its login form.
- Terminal WebSocket works through the gateway.
- OpenCode SSE returns `text/event-stream` through the gateway.
- Cookies and localStorage are isolated between two app origins and the shell.

## Known limitations

- An app that hard-codes the canonical hub host in absolute URLs may need
  rewriting to work embedded.
- Apps that require their own service worker are untested in the native WebView.
- App responses are origin-keyed (`Origin-Agent-Cluster: ?1`); apps that still
  use `document.domain` to relax across sibling hosts will fail.
- Apps with unusual streaming protocols beyond HTTP/WS/SSE need explicit tests.
- App origins are allocated dynamically on demand through the authenticated
  native endpoint; the pool is bounded and reset UI is still pending.
