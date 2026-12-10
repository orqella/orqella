# Privacy and diagnostics

- The desktop client has **no telemetry** and no analytics SDK.
- Network requests go to the selected Orqella hub over Tailscale, the local
  daemon, and the app upstreams configured by that hub.
- Hub discovery reads the local Tailscale netmap (or the local daemon's peer
  list) and probes only `/healthz` on online peers. It sends no data to this
  repository or to any Orqella-hosted service.
- Paired Tailscale device tokens, cookies, and app data are not sent to this
  repository or to any Orqella-hosted logging service.
- Diagnostics are generated locally and copied only when the user requests it.
- Diagnostic output must not include device tokens, bearer headers, cookies, or
  pairing/device codes.
- Application data travels directly between this desktop and the paired hub
  over the tailnet.
- Logs are local. A future log-export feature must apply the same redaction
  rules and require an explicit user action.
