# ADR 0008: Mobile module-origin proxy handshake

Status: proposed, not implemented. Deferred on 2026-12-08.

This records a possible fix. It is not a commitment to the design below.

## Context

Modules that declare `frame_origins` run on a per-module browser origin such as
`m-<browser-origin-id>-<instance>-<node>.modules.orqella.localhost:<port>`.
They need a real origin so a provider iframe can use scripts and storage. Other
modules keep the opaque-origin sandbox.

The embedded Tailscale transport on mobile serves the shell through a loopback
proxy:

- The proxy listens on `127.0.0.1:<ephemeral-port>`.
- The WebView opens `http://127.0.0.1:<port>/__orqella_proxy/<token>/`.
- The proxy exchanges that path token for an HttpOnly, host-only cookie on
  `127.0.0.1` and strips the token before forwarding to the hub.
- Every later request needs either the token path or that cookie.

A module origin is a different host. It never receives the `127.0.0.1` cookie,
and the shell's tokenized URL does not cover its root-relative assets, service
worker, or module document. The result is
`loopback proxy: missing or invalid token`, and the module frame stays blank.

Desktop does not have this problem: modules are served directly by the daemon
under the canonical `orqella.localhost` origin and do not cross the mobile
proxy.

A first attempt served the shell at `orqella.localhost` and set a
`Domain=orqella.localhost` cookie. On the Android test device the shell loaded
but module frames still failed and the dashboard rendered duplicated. The
attempt was reverted. The failure was not fully isolated; likely contributors
are Android WebView `.localhost` subdomain resolution, cookie host matching, or
service-worker scope.

Until this is solved, Feed removes its `frame_origins` and keeps video items on
the external provider page. System Tailscale mode is the working mobile
fallback for modules with provider frames.

## Decision

If implemented, use an explicit per-run handshake rather than a broad domain
cookie:

1. **Keep the shell on the canonical loopback host.**
   Embedded mode serves the shell at `http://orqella.localhost:<port>` so the
   shell and `*.modules.orqella.localhost` are same-site and normal `SameSite`
   cookies work. Native health checks continue to probe `127.0.0.1:<port>` with
   the token path because the platform resolvers may not resolve `.localhost`
   subdomains.

2. **Publish the proxy base to the shell.**
   The mobile proxy injects a small, non-secret marker into the shell HTML
   (for example a `<meta name="orqella-mobile-proxy" content="/__orqella_proxy/<token>">`)
   or exposes it at a shell-origin endpoint. The shell must not have to guess
   the token from its own URL.

3. **Tokenize only the module bootstrap URL.**
   `module-origins.js` appends the proxy base to the module-origin
   `module-bootstrap.html` URL. The token stays in the path for that first
   request only.

4. **Exchange the token for a host-only module cookie.**
   On a request whose `Host` is an allowed module origin and whose path starts
   with the active proxy prefix, the proxy:
   - sets an HttpOnly, host-only cookie for that exact module host,
   - answers with a redirect to the clean bootstrap URL (or serves it directly
     with `Referrer-Policy: no-referrer`),
   - strips the token before forwarding upstream.

   Root-relative requests (`/module-bootstrap.js`, `/module-sw.js`, `/m/...`,
   `/assets/...`) then authenticate with the host-only cookie.

5. **If `.localhost` subdomains do not resolve in a platform WebView, use a
   native-assisted request path.**
   The platform WebView routes `*.modules.<shell-host>` requests to the loopback
   proxy and adds a private token header or cookie. Disable the module service
   worker in that mode and use the inline bootstrap, because native request
   interception is not reliable for service-worker fetches.

6. **Scope strictly to module hosts.**
   Accept only module origins derived from the active shell instance. Never set
   a cookie with a bare `Domain=orqella.localhost`, and never grant the proxy
   token to app origins such as `opencode.orqella.localhost`.

## Alternatives

- **Broad domain cookie.** Simplest to write, but shares the loopback capability
  with every `.orqella.localhost` app origin. The first attempt also failed on
  device. Rejected.
- **Prefix only the bootstrap URL.** Insufficient: the bootstrap script,
  service worker, module document, and assets use root-relative paths and lose
  the token.
- **Native header injection for every module request.** Avoids browser cookie
  scoping and DNS, but needs a WebView interceptor on both platforms and a
  fallback for service-worker requests. Keep as the fallback if the cookie
  handshake cannot be made reliable.
- **Per-module loopback ports.** Distinct ports give distinct origins without
  `.localhost` resolution, but require the proxy to listen on and map many
  ports to daemon module hosts, and change the origin scheme. Viable but more
  invasive than the handshake.
- **Disable module origins in embedded mobile mode.** Current behavior after
  Feed 0.17.0. Modules load, but provider frames do not. Acceptable as the
  default until the handshake ships.
- **Use system Tailscale mode.** Works today because the WebView loads the real
  Serve origin. Not a fix for users of the embedded transport.

## Consequences

- The change spans the Go proxy, Android WebView, iOS WKWebView, shell module
  origin construction, and the module bootstrap/service worker. It is not a
  Feed-only change.
- Desktop behavior stays unchanged.
- The proxy token must remain random per run, HttpOnly, never forwarded
  upstream, and revoked when the transport restarts. Module frames need to
  reload after a restart because their host cookie no longer matches.
- Module JavaScript on an allowed module origin can use the proxy for that
  origin. That is the same tailnet identity the shell already uses; the
  restriction is that it must not extend to app origins or unrelated
  subdomains.
- Validation must cover Android WebView and iOS WKWebView, service-worker and
  inline bootstrap modes, root-relative assets, network changes while the app
  is backgrounded, app-origin 403 recovery, and the case where
  `*.localhost` does not resolve.
- If validation fails on a platform, the fallback is to ignore `frame_origins`
  in embedded mode and show the external link. That is the current Feed
  behavior.
