# Compatibility

## Hub API

The desktop client targets the Orqella hub HTTP/API **v1** surface exposed by
`/api/v1/info`. It checks `api_version` before starting a gateway. A hub that
does not report v1 is rejected with a visible error.

The shell, modules, app proxy, WebSocket, and SSE routes are the same routes the
browser dashboard uses. No daemon-specific desktop route is required.

## Tailscale Direct

The client pairs with a hub through the core-owned pairing API:

- `POST /api/v1/pairing/claim` claims a short-lived pairing code and returns the
  hub identity plus a device token.
- `POST /api/v1/pairing/native/start` exchanges that device token for a
  one-time native unlock code.
- `GET /api/v1/tailnet` reports the hub's Tailscale status.

The hub's browser-facing routes are then reached over its Tailscale Serve URL
through the local gateway.

## Version policy

- Client version is independent of daemon and module versions.
- A future release should define a minimum hub version and show an update hint
  when connected to an older hub.
- Desktop updates must not restart or update the daemon.
- Pairing API changes must remain backward compatible for released clients or
  carry an explicit API version.
