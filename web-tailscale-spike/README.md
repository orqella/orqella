# Tailscale browser spike

Phase 0 proof for the [Tailscale-native pivot](../../TAILSCALE_NATIVE_PIVOT_PLAN.md).

This page runs Tailscale's WebAssembly client in the browser, joins a tailnet as
an ephemeral node, and reaches an Orqella hub over Tailscale. It also includes a
small browser transport that turns the patched WASM `dialTLS` API into HTTP/1.1
and WebSocket primitives.

## Run

```bash
cd web-tailscale-spike
npm run build
npm test
npm run serve
```

Open <http://127.0.0.1:9095/> for the direct status page, or
<http://127.0.0.1:9096/gateway.html> for the shell gateway prototype.

Enter:

- the hub's Serve URL, for example `https://hub.tail2be64f.ts.net:9443`
- optionally, a short-lived Tailscale auth key
- optionally, a custom control server (for Headscale testing)

With no auth key, the page uses interactive Tailscale login. The browser node is
ephemeral and should disappear when the tab is closed or logged out.

The vendored package and WASM are intentionally ignored by git. `npm run build`
does two things:

1. `npm run vendor` downloads the pinned `@tailscale/connect` package and
   extracts its JS/CSS/types.
2. `npm run build:wasm` applies `wasm-dial-tls.patch` to Tailscale v1.106.4's
   `cmd/tsconnect/wasm/wasm_js.go` and builds a patched `vendor/main.wasm`.

The patched WASM adds:

```ts
ipn.dialTLS(host, port, { onData, onClose }): Promise<{
  write(bytes: Uint8Array): boolean;
  close(): boolean;
}>;
```

That lets `transport.js` implement the browser transport without maintaining a
second networking stack.

## What it proves

- A browser can become a Tailscale device without a system client.
- The patched WASM can expose a real TLS stream through Tailscale's netstack.
- `transport.js` performs HTTP/1.1 GET/POST with headers, cookies, streaming
  uploads, streamed/chunked responses, and keep-alive reuse.
- `transport.js` starts a WebSocket upgrade and encodes/decodes frames.
- The hub probe requests `/healthz`, `/`, and `/api/v1/info`; the read-only
  Orqella session cookie is replayed automatically.
- The page asks `/api/v1/tailnet/identity` for the browser node's identity.
- `gateway.html` runs the controller page and `gateway-sw.js` proxies shell
  requests through the controller; `gateway-ws-shim.js` bridges shell
  WebSockets back to the controller.
- `gateway-sw.js` and `__orqella_app_sw.js` stream `text/event-stream`
  responses through the controller, so `EventSource` works without buffering;
  closing the event source aborts the tailnet stream.
- `app-origin.html` + `__orqella_app_sw.js` + `app-origin-relay.js` implement
  per-app-origin relay on `*.orqella.localhost`; the app resolver maps hub app
  payloads to those origins and the controller overrides the upstream Host
  header for each app.
- No Orqella cloud service is involved.

## What it does not prove yet

- Live Tailscale login in this environment.
- Live/real-browser validation of the shell gateway and the EventSource shim.
- Live app-origin iframe/session validation (the relay requires browsers to
  resolve `*.orqella.localhost` to loopback).
- Privileged Orqella access through a live Serve endpoint.
- Direct browser-to-peer WebRTC (Tailscale currently uses DERP).

Those are Phase 1 and later work in the pivot plan.

## Tests

```bash
npm test
```

The test suite covers:

- hub URL/state/netmap helpers
- WASM bridge smoke test (`newIPN`, `fetch`, `dialTLS`)
- HTTP status/headers/body parsing
- cookie replay
- POST bodies
- chunked bodies
- malformed response rejection
- WebSocket frame round-tripping and extended lengths
- gateway routing, hub mapping, HTML shim injection, and WebSocket handshake
- SSE open/chunk/done forwarding, abort/cancel, including app-origin Host/cookie handling
- a real-socket integration test covering HTTP cookies, POST bodies, chunked uploads, keep-alive reuse, and WebSocket echo

## Manual acceptance evidence

Record the result of a live run here:

- Date:
- Tailscale version:
- Hub:
- Browser:
- Auth mode:
- State transitions:
- `healthz` result:
- DERP RTT/throughput:
- Identity observed by the hub:
- Notes:

## Security notes

- Do not put an auth key in the URL or check it into git.
- Prefer a single-use, short-lived auth key for automated tests.
- Interactive Tailscale login is the preferred production direction if the
  device-limit and approval UX are acceptable.
- The page uses `sessionStorage` for Tailscale state, not `localStorage`.
- The current HTTP transport uses `Connection: close` per request. Keep-alive
  and pooling are future work.
- The patched WASM uses Tailscale's baked Let's Encrypt roots. Headscale or
  custom-CA support needs an explicit trust-root hook before it is supported.
