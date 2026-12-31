# gateway-wasm

Builds the patched Tailscale browser client (WASM) and the vendored
`@tailscale/connect` package for the Orqella browser gateway.

**The gateway UI is not here.** It lives in the website repository under
`connect/` and is served from <https://orqella.io/connect/>. This directory is a
build tool: the website's Pages workflow runs it, then copies the generated
`vendor/` assets into the deployed site.

## What it produces

- `vendor/pkg.js`, `vendor/pkg.css`, `vendor/main.wasm` — the pinned
  `@tailscale/connect` package.
- A patched Tailscale WASM module that adds `ipn.dialTLS` / `ipn.dialTCP`
  through Tailscale's netstack (`wasm-dial-tls.patch`). `dialTLS` requires
  TLS 1.3 and X25519MLKEM768; this is separate from WireGuard negotiation.
- `vendor/worker-client.js`, `vendor/wasm_exec.js`, and `vendor/LICENSE.go` —
  a DOM-free loader with the exact build toolchain's runtime. The isolated
  browser connection host uses this instead of importing terminal UI code.
- `wasm-device.patch` adds explicit `persistentDevice: true` for remembered
  enrollment on the isolated connection origin. Omission keeps the existing
  ephemeral registration default. Persistence and user consent belong to that
  trusted host; this flag does not grant hub/app access.
- `wasm-identity.patch` and `identity*.go` add `peerIdentity(host)` and
  `dialTLSPinned(host, port, stableNodeID, callbacks)` for remembered access.
  Identity comes from the current authorized network map while Running.
  Pinned TLS dials that node's exact address, verifies the DNS certificate and
  rechecks the mapping before returning a stream. Unknown, ambiguous or replaced
  identities pause access. The builder runs the pure identity-selection tests;
  the WASM smoke test checks both APIs without joining a network.

Generated files are not committed; `vendor/` and `.build/` are gitignored.

## Use

```bash
npm ci
npm run build     # vendor + patched WASM
npm test          # load the built WASM and assert the patched API exists
```

`scripts/vendor.mjs` pins the `@tailscale/connect` version.
`scripts/build-wasm.mjs` pins the Tailscale Go version and applies
`wasm-dial-tls.patch`, `wasm-device.patch` and `wasm-identity.patch`.

Gateway transport and UI tests live in the website repository
(`website/tests/`), next to the code they exercise.
