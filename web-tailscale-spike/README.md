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
ipn.dialTCP(host, port, { onData, onClose }): Promise<{
  write(bytes: Uint8Array): boolean;
  close(): boolean;
}>;
```

`dialTLS` is the production path. `dialTCP` is an optional escape hatch for
Tailscale Serve HTTP endpoints and local acceptance testing; the transport
rejects plain HTTP unless explicitly allowed.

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
  header for each app. The bootstrap reloads through its service worker so the
  hub's CSP and X-Frame-Options are preserved; a trusted proxy mount must set
  `frame = true` to be framed as an app surface.
- A real Firefox end-to-end test runs the actual controller, service workers,
  shell iframe, per-app origin, SSE, and WebSockets against a mock hub.
- A live Firefox run with a short-lived auth key joined a real tailnet as an
  ephemeral WASM node, loaded the real Orqella shell through Serve/DERP, and
  obtained a privileged session. See the validation record.
- The gateway's interactive-login state machine is exercised by the Firefox
  E2E suite: it reaches `NeedsLogin`, calls `ipn.login()`, surfaces the
  Tailscale login URL, and opens it from the login button. A live run against
  Tailscale's control plane also produced a real
  `https://login.tailscale.com/...` URL without an auth key.
- No Orqella cloud service is involved.

## What it does not prove yet

- Completing the interactive Tailscale IdP login end to end. The URL is
  generated and surfaced live, but finishing the identity-provider flow needs a
  human in the browser.
- Live module WebSockets and module SSE through Serve. The live run did load a
  real app-origin surface; the E2E test covers the remaining plumbing against a
  mock hub.
- A host with no system Tailscale installed. The browser did not use the system
  client (the hub saw the WASM node), but the live host also had Tailscale.
- Direct browser-to-peer WebRTC (the live run used DERP).

`npm run test:live` implements the live acceptance run. It needs a Tailscale
auth key, a reachable hub URL, and a working Firefox; it records the result in
`live-acceptance.json`. Set `ORQELLA_TAILNET_SESSION=1` to require the real
Serve identity exchange at `/__orqella/tailnet-session`; the run fails unless
the hub returns HTTP 200 with a privileged session. Set
`ORQELLA_APP_TEST_ORIGIN=http://mount.orqella.localhost:{port}` to mount a
live app iframe through the per-origin service worker and verify it loads.

## Tests

```bash
npm install
npx playwright install firefox
npm test
npm run test:e2e
```

`npm test` covers the pure transport and gateway logic. `npm run test:e2e`
starts a local mock hub, launches Firefox, loads `gateway.html`, and verifies:

- controller hub check and identity
- shell iframe HTTP, WebSocket, and EventSource
- `*.orqella.localhost` app origin with the app relay
- app-origin Host override and session cookies
- no browser console or page errors

The unit/integration suite covers:

- hub URL/state/netmap helpers
- WASM bridge smoke test (`newIPN`, `fetch`, `dialTLS`, `dialTCP`)
- HTTP status/headers/body parsing
- cookie replay
- POST bodies
- chunked bodies
- malformed response rejection
- WebSocket frame round-tripping and extended lengths
- gateway routing, hub mapping, HTML shim injection, and WebSocket handshake
- SSE open/chunk/done forwarding, abort/cancel, including app-origin Host/cookie handling
- a real-socket integration test covering HTTP cookies, POST bodies, chunked uploads, keep-alive reuse, and WebSocket echo

## Live acceptance run

```bash
TS_AUTHKEY=tskey-auth-... \
ORQELLA_HUB=https://hub.tailnet.ts.net:9443 \
ORQELLA_WS_PATH=/ws \
ORQELLA_SSE_PATH=/events \
npm run test:live
```

The run starts the local gateway, joins the tailnet as an ephemeral browser
node, measures `/healthz` latency and a download, and optionally checks a real
shell WebSocket/EventSource. It writes `live-acceptance.json`. Record a
completed run here:

- Date:
- Tailscale version:
- Hub:
- Browser:
- Auth mode:
- State transitions:
- `healthz` result:
- Browser-to-hub latency:
- DERP RTT/throughput:
- Identity observed by the hub:
- Notes:

## Security notes

- Do not put an auth key in the URL or check it into git.
- Prefer a single-use, short-lived auth key for automated tests.
- Interactive Tailscale login is the preferred production direction if the
  device-limit and approval UX are acceptable.
- The page uses `sessionStorage` for Tailscale state, not `localStorage`.
- Ordinary HTTP requests use keep-alive with a bounded idle pool; streaming
  responses (SSE/downloads) use `Connection: close` and are closed by the
  caller. App requests strip browser cookies and Tailscale forwarding headers;
  the controller replays the hub cookie jar itself.
- The patched WASM uses Tailscale's baked Let's Encrypt roots. Headscale or
  custom-CA support needs an explicit trust-root hook before it is supported.
