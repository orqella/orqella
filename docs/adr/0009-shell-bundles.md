# ADR 0009: The shell lives in its own repository and ships as signed bundles

- Status: accepted
- Date: 2026-12-11
- Extended by [ADR 0010](0010-interchangeable-shells.md). See the
  [cutover guide](../shell/migrations/cutover.md) for schema 2 packaging,
  independent products and explicit schema 1 import.

## Context

The dashboard shell (`index.html`, `app.js`, `js/*.js`, CSS, themes) was
compiled into the daemon with `rust-embed`. Any UI change therefore required a
four-platform Rust rebuild, Windows Authenticode, macOS codesign/notarization,
a binary replacement, and a daemon restart on every hub. The shell is also a
privileged same-origin application: it holds the session cookie and can install
modules, grant `backend`, and drive sidecars as the user.

The daemon already rejects cross-origin shells by construction: host-only
`SameSite=Strict` cookies, `script-src 'self'` CSP, root-relative URLs,
per-origin `localStorage`, and same-origin download/media/fs-picker flows. The
desktop, mobile, and browser clients already load the shell from the daemon
through loopback gateways; none bundles it.

## Decision

1. The shell source moves to the public `orqella/orqella-shell` repository.
2. Core pins it as the `web/` git submodule and embeds it as a fallback.
3. The daemon can install signed, versioned bundles under `<data>/shell/` and
   serves them from the **same origin**. `--web-dir`/`ORQELLA_WEB_DIR` exists
   for development only.
4. `sdk.js` and the isolated module-origin transport remain daemon-owned,
   because the daemon injects them into module documents as a compatibility
   anchor across rolling upgrades.
5. Bundles declare `api_min`/`api_max`; an incompatible bundle is refused and
   the embedded shell is served. `/api/v1` is additive-only within a major.
6. Remote bundles must be minisign-signed over a manifest that pins a
   deterministic `tree_sha256`; the daemon verifies the archive checksum and the
   extracted tree before activation.

## Consequences

- UI-only changes ship as one platform-agnostic artifact, with no OS signing,
  binary swap, or restart. Fleet updates propagate as content over the existing
  peer routes.
- A new compatibility axis exists (shell × daemon API). It is managed by the
  declared API range and capability negotiation rather than by luck.
- Shell integrity becomes a release-critical signing key; the key stays offline
  like the daemon update key.
- The native clients need no changes: they already load whatever shell the
  daemon serves through their gateways.

## Rejected alternatives

- **Remote/CDN-hosted shell.** Mutable remote code with local admin authority;
  requires weakening Origin/CORS/cookie rules and exposes bootstrap secrets to
  the remote origin.
- **Shell embedded in Tauri/mobile clients.** Reintroduces per-UI-change store
  review and code signing, and breaks cookies/service workers/module bootstrap
  on custom-scheme origins.
- **A separate local static server on another port.** Breaks the same-origin
  assumptions; a full loopback gateway facade would be needed and is only
  justified if such a gateway already exists.
