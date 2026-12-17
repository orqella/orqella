# Public scope

This repository contains the open, local-first part of Orqella. It is the
canonical source for the daemon, dashboard, module runtime, Tailscale browser
gateway WASM build, and desktop client.

## Included

- The Rust daemon in `src/`.
- The dashboard shell and module assets in `web/`, pinned from the
  [`orqella-shell`](https://github.com/orqella/orqella-shell) repository as a
  git submodule. The shell is also published there as signed, versioned bundles.
- The Tailscale WASM build used by the browser gateway in `gateway-wasm/`.
  The gateway UI and its deployment live in the website repository. A
  [versioned test snapshot](../tests/fixtures/connect-v1/README.md) of
  the browser files exercised by the conformance runner is included for
  independent dashboard authors.
- The native desktop client in `client/`.
- The module SDK, host API, theme contract, installers, examples, and public
  documentation.
- Local backups, support bundles, module packaging, signing verification, and
  the local AI build flow.

## Not included

The following are maintained separately and are not part of the MIT-licensed
core:

- Deployment automation, infrastructure-as-code, production configuration,
  databases, and hosted-service operations.
- Release signing, notarization, App Store/Play credentials, and update-signing
  keys.
- Native iOS and Android application shells.
- The public website source and its deployment pipeline.
- Internal security operations, runbooks, and non-public planning documents.

Native mobile application shells and their platform packaging live in the
private mobile repository.

## Tailscale

Orqella uses the user's existing Tailscale tailnet. The public daemon includes
Tailscale status, Serve lifecycle, identity verification, fleet discovery, and
optional peer pairing. It
does not include a separate control plane, relay broker, account system, or
cloud backend.

Local Orqella does not require an Orqella account.
