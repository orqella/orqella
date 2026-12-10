# Compatibility

## Hub API

The desktop client targets the Orqella hub HTTP/API **v1** surface exposed by
`/api/v1/info`. It checks `api_version` before starting a gateway. A hub that
does not report v1 is rejected with a visible error.

The shell, modules, app proxy, WebSocket, and SSE routes are the same routes the
browser dashboard uses. No daemon-specific desktop route is required.

## Local daemon

On launch the client probes `http://127.0.0.1:9477` and exchanges the current
user's bootstrap token for `/api/v1/info`. A successful response proves the
daemon belongs to the same user; the client then connects locally and skips
Tailscale discovery entirely. Another account's daemon is rejected.

## Tailscale Direct

A local daemon already owns the machine's Tailscale connection, so its
`/api/v1/tailnet` peer list is the preferred discovery source. Without a local
daemon, the client runs the system `tailscale status --json`, probes candidate
hubs at `https://<dns-name>:9443/healthz`, and treats any peer that answers as
an Orqella hub. A single hub connects automatically; multiple hubs show a
picker.

Discovered hubs are reached over their Tailscale Serve URL through the local
gateway, and the dashboard upgrades the read-only Serve session through
`POST /__orqella/tailnet-session`, exactly like the browser client.

Manual pairing remains available as an advanced fallback through the
core-owned API:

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
