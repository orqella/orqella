# Desktop client security notes

## Local gateway

- Binds only to `127.0.0.0/8` and refuses a non-loopback listener.
- Serves the shell only on the address it advertises (plus a `localhost`
  alias); app listeners answer only for their own loopback address or browser
  host.
- Rejects unknown `Host` headers and treats `127.*` as a loopback address only
  when the complete host parses as a loopback IP.
- Rejects path-based `/p/` and `/n/<node>/p/` app surfaces on the shell
  listener.
- Has no CONNECT or TRACE handling and no arbitrary URL proxy.
- Uses certificate-verified `wss://` for WebSockets to HTTPS hubs, including
  module connections from the loopback webview. Waits for the hub to accept
  before opening the WebView socket and returns only a negotiated protocol.
  Disconnecting also cancels handshakes still awaiting a reply.
- Strips hop-by-hop, forwarded, and proxy headers, including headers named by
  `Connection`.
- Rewrites the upstream Host and app cookie domains. Origin/Referer are rewritten
  only for requests from the local app origin; cross-site requests keep their
  real origin.
- Loopback ports share a cookie jar. Only a shell session issued through the
  current gateway is forwarded to the hub, including on WebSocket requests.
- Reserve each hub's loopback port and peer app address range in the private
  profile before navigation. Skip other hubs' ports even when their listeners
  are stopped. Retire conflicting assignments for all affected hubs without
  reading or copying old browser data. Keep unambiguous assignments. If
  Desktop cannot read or persist those reservations, connection stops.
- Persist a [private app address](adr/0001-origin-and-app-surfaces.md) per
  hub, node, mount and canonical host before returning it to a dashboard.
  Stop issuing new dynamic addresses after 253 per hub. A conflicting
  reservation or failed save blocks the launch. Only bound addresses are
  eligible for native navigation; withdrawing the gateway clears the list.
- Confines app framing to the shell origin with `frame-ancestors`, and marks
  app responses `Origin-Agent-Cluster: ?1` so sibling app subdomains cannot
  relax to one another with `document.domain`.
- Linux opens an independent GTK window for each exact leased origin. Its
  private profile is keyed by hub profile, machine ID, node, mount and host.
  It gets no dashboard adapter or Tauri command capabilities. A native-token
  request binds each launch ID to one dashboard document's shared event
  stream. Losing that stream retires all its windows. A handoff
  requires WebKit load and explicit confirmation before final navigation.
  Only responses to requests carrying the app-access cookie issued to that
  top-level launch can convert `Secure; SameSite=None; Partitioned` logins
  to host-only `SameSite=Lax` over loopback HTTP. Path, HttpOnly and lifetime
  survive. The dashboard and embedded clients keep their own cookie policy.
- On platforms using a frame, the app iframe delegates microphone, camera, display capture, fullscreen, and
  clipboard permissions. The native permission handler checks the current
  WebView URL against the active dashboard origin.
- Serves the dashboard adapter, including the native token, only at a per-run
  unguessable path and only for the shell document. Module/app documents do not
  receive it. Notification messages from embedded apps require a live frame
  registration matching both the source window and the leased origin.
  On Linux an isolated top-frame script accepts only the app's own messages
  at its leased origin. The gateway checks the active redeemed launch and
  applies the same title and body limits as for embedded app notifications.
- Native endpoints require the native token, a shell-matching `Origin` when the
  browser sends one, and a non-cross-site `Sec-Fetch-Site`.
- Does not expose the paired Tailscale device token to the dashboard or app
  origins.

## Native shell

- The dashboard is external content (`http://127.0.0.1:<port>`); Tauri IPC is
  not granted to it, except the single `zoom_page` command. That capability is
  scoped to loopback shell origins and changes only the dashboard's native page zoom;
  the command also re-checks the navigation allowlist.
- Custom commands are listed in the Tauri app-command manifest. The bundled
  local pages in `main` and `settings` share a local-only capability;
  the remote dashboard URL does not match it and has none of the privileged
  commands.
- The settings page uses only local styling and never loads hub CSS. With a
  gateway, Desktop opens a window restricted to the bundled `settings.html`
  and denies popups. Closing it leaves the dashboard document mounted, even
  when the service has stopped. Startup and disconnected onboarding remain
  in the main window.
- Navigation is allowlisted to parsed loopback hosts, the canonical Orqella
  host, and active app-origin names; other HTTP(S) links open in the system
  browser. External URLs are validated as HTTP(S) without credentials; Windows
  uses `ShellExecuteW`, never `cmd.exe`.
- `window.open` and `target="_blank"` requests never create a second Tauri
  webview. New-window requests to an allowlisted loopback origin navigate the
  existing window; other HTTP(S) URLs open in the system browser.
- Deep links are parsed and validated; they never carry tokens.
- App surfaces are isolated by loopback origin, not by path prefix. Leases are
  persisted per hub and mount so an origin is not reused for a different app.
- Module iframes do not receive microphone permission; microphone use goes
  through the shell `media.record` bridge. Remote-hub microphone consent and
  macOS same-site cookie isolation remain product decisions.

## Credentials

- Paired Tailscale device tokens live in the OS keychain. If the keychain is
  unavailable, the token falls back to the profile file, which is created with
  owner-only permissions (`0600`).
- No plaintext fallback is implemented beyond that owner-only profile file.
- Disconnecting a session leaves paired machines intact so reconnecting does
  not require another pairing code.
- Tokens are omitted from logs and diagnostics. Log files and the profile are
  created with owner-only permissions (`0600`/`0700` on Unix); console and file
  writers both redact credentials, including multiline private keys.

## Local daemon

- The client auto-connects to `127.0.0.1:9477` only when this user's bootstrap
  token is accepted by the daemon. A daemon run by another account on the same
  machine is rejected.
- The bootstrap token is read from the current user's Orqella data directory
  and sent only to the loopback daemon.
- A refused local connection retires forwarding for that gateway, including
  app traffic and streams. The listener retains its address and can serve
  an offline document and the authenticated Settings action. HTTP errors
  and timeouts alone do not retire it. Reloading or opening recovery does
  not supply another bootstrap token. **Reconnect local service** checks
  the same-user proof and the selected machine ID before replacing the
  gateway and opening a fresh session. Disconnect ends this selection.
- A fast restart may return an expired session before any connection is
  refused. The gateway passes that result through so the dashboard locks
  and clears sensitive state. Desktop never treats confirmed sign-out as
  a temporary connection failure.

## Tailscale Direct

- Discovery reads the local netmap with `tailscale status --json`; it does not
  read or log node keys, auth keys, or other credentials.
- With local Direct enabled, discovery uses the authenticated daemon's
  `/api/v1/tailnet` peer list. Standalone Desktop also works with system
  Tailscale when there is no local daemon or local Direct is off.
- Pairing, opening a discovered hub, reconnecting and obtaining a WebView
  unlock code require a unique verified Tailscale node ID and address.
  A rename follows the original device, retaining the Serve port. A missing
  or conflicting ID pauses the connection. Rediscover a saved address
  without a node ID, or pair again if the entry has a device credential.
  Discovery cannot reuse a paired token by matching a URL.
- Check the authenticated hub machine ID before reopening its gateway. A
  different installation on the same node needs a separate pairing and
  origin; the existing entry keeps its original identity.
- Candidate hubs must answer `/healthz` as Orqella. For discovered hubs the
  desktop must complete `POST /__orqella/tailnet-session` over Serve before
  reading hub configuration. The hub verifies the login and applies its
  browser access policy. If denied, the connection stops.
- Pairing claims a short-lived code from the hub's `/api/v1/pairing/claim`
  endpoint and stores the returned device token.
- Paired hubs use the device token to obtain separate one-time codes for
  the probe and WebView. Each redeems its code at `POST /__orqella/native-session`,
  independently of Serve browser policy. Neither the device token nor the
  probe cookie enters the page.
- Verify the probe session before loading remote documents, then monitor the
  WebView's own session after exchange. Public health is not identity proof.
  Losing the session withdraws the gateway, including live streams and
  upgraded sockets. Retry a selected paired hub with backoff capped at one
  minute, checking both identities before reopening. Disconnect and hub changes
  invalidate outstanding attempts. A rejected token, changed installation or
  publisher sign-out must not trigger automatic sign-in.
- The hub's **Reconnect** button keeps the paired identity. On the matching
  signed-out cookie, the gateway replaces the browser exchange with a fresh
  native proof and the same one-use confirmation. The hub checks the original
  pairing generation and node again. Browser access can remain disabled;
  a different pairing or stale confirmation cannot restore access.
- Remember the sign-out in the private profile before showing the challenge.
  If the challenge disappears, Desktop stays in Settings until a manual
  connection. Selecting a destination immediately ends the previous connection
  and cancels its pending retries, even if the new destination is unavailable.
- Paired devices require an HTTPS tailnet URL. Plain HTTP is accepted only for
  loopback addresses used by tests and the local daemon.

## Transport

- Remote hubs are reached over the user's Tailscale tailnet through the same
  loopback origin gateway used for local sessions.
- The gateway terminates the browser-facing connection locally; the upstream is
  the hub's Tailscale Serve URL.
- The client does not run a relay or expose a public listener.
