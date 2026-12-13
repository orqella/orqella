# Orqella security notes

## Trust model

- **Trusted:** the logged-in user, same-user local processes, the CLI admin
  token holder, and a module after the user grants `backend` (the sidecar runs
  as that user). First-party modules opt out of the sandbox and are treated as
  trusted local applications.
- **Untrusted by default:** remote websites, sandboxed module page frames,
  VM guests, modules without `backend`, and devices outside the user's Tailscale
  tailnet.
- **Not a boundary:** the sidecar sandbox limits filesystem access but does not
  isolate the host network. A sandboxed sidecar still runs as the logged-in
  user, can reach loopback services, and can talk to the daemon. Treat it as
  code you chose to run, not as a security boundary around the module.

## Default posture

- Bind to `127.0.0.1` only.
- Remote access is expected through the user's Tailscale tailnet or a private network.
- The shell and module pages do not share an authenticated browser context.

## Browser protections

- Opening `/` returns the shell without granting access or setting a cookie.
  A browser has either full shell access or none. Run `orqella open` on the
  hub to exchange the local bootstrap capability, use a native client with
  local proof or a paired activation code, or verify a Tailscale Serve login
  as described below. The shell removes the credential fragment before the
  exchange. Session cookies are HttpOnly, SameSite=Strict, last at most 24
  hours and become invalid when the daemon restarts.
- `/healthz` and `/__orqella/session` are public. Session status reports only
  authorization and whether the request used this hub's Serve host. A locked
  shell has no access to the hub API, including inventory, dashboard reads
  and writes, and onboarding. Peer endpoints and pairing claims/native code
  issuance use their own credentials. The CLI uses its private admin token.
- Local and remote module page, overview and settings documents require
  authorization. Static subresources are available to opaque sandbox frames
  that cannot attach the shell cookie. WebSocket and media routes continue
  to require their own scoped capabilities.
- `Host` must be loopback (any `127.0.0.0/8` address or `::1`), the canonical
  host, or a configured app subdomain.
- State-changing shell `/api/` requests require `X-Orqella: 1` in addition
  to authorization. This header alone never grants access.
- Browser `Origin`, when present, must be loopback or the canonical/app host.
- Module pages are sandboxed with an opaque origin.
- The sidecar module token (`ORQELLA_MODULE_TOKEN`) stays in the daemon and is
  never passed into the iframe. The iframe receives a separate per-module
  WebSocket token for `/m/<id>/ws/...`, as described below.
- Module API calls are permission-checked by the daemon.
- Module WebSocket paths accept `Origin: null` because sandboxed module frames
  have an opaque origin. That exception is limited to `/m/.../ws/...` and peer
  module paths; configured full-app origins are rejected on those routes. The
  daemon issues a per-module `ws_token` through the frame context and requires
  it as `__orqella_ws`; the SDK adds it automatically to same-host module
  sockets. A module must also have the `backend` permission before the daemon
  proxies its WebSocket.
- Module runtime files under `data/` are never served by the static module
  asset routes. They may contain credentials, models, and user data.
- `download.prepare` requires both `backend` and `downloads`. The daemon mints a
  five-minute ticket bound to the calling module and returns the URL only to
  the privileged shell; module code receives the filename and size, never the
  URL. The download route requires a privileged local session (or the browser
  bridge token) and streams only through the module's own sidecar.
- `media.capability` tokens are module-bound and expiring. They grant only the
  same-origin media route for that module's own sidecar; the sidecar token is
  injected server-side. The node-scoped `/n/.../media/` route is
  capability-authenticated rather than shell-session-authenticated and proxies
  to the peer with the peer token, because `<video>`/`<img>` requests from a
  sandboxed module frame cannot present the shell cookie.
- Module icons are validated as images with safe relative paths and escaped by
  the shell before rendering.
- Sidecar logs are stored in the daemon data directory, not in the module
  writable tree, and are opened without following symlinks.
- `.git` and `module.toml` are mounted read-only inside the sandbox. Daemon-side
  git commands disable repository hooks, fsmonitor, credential helpers, and
  `ext::` transports. A sandbox-policy change on update revokes the `backend`
  grant until the user reviews it again.
- Paired peer routes require the peer token. Fleet routes instead require a
  request that arrived through this hub's Serve host and a `tailscale whois`
  match, so an unrelated local process cannot use the loopback API as a bridge
  to another machine without either credential.

## Tailnet fleet

When Direct over Tailscale is enabled and `[tailnet] fleet = true` (the
default), the daemon probes online tailnet peers on its Serve port and lists
the Orqella hubs it can reach. No Orqella pairing is required for these
machines.

Tailscale ACLs are the authorization boundary. Any tailnet node that the ACLs
allow to reach the Serve port can use the fleet peer API, so scope port 9443
with tags or user rules when the tailnet is shared. `browser_users` continues to
gate privileged browser sessions; it does not gate the fleet peer API.

Peer API requests carry either a pair token or no Orqella credential. For the
latter, the daemon requires the request to arrive on its own Serve host, uses
the last `X-Forwarded-For` entry, resolves it with `tailscale whois`, requires
`MachineAuthorized`, and matches the Serve login for user-owned nodes. Tagged
nodes are allowed without a login. Set `[tailnet] fleet = false` to disable
discovery and fleet authorization; pair tokens keep working.

## Tailscale browser access

Browser access is enabled by default while Direct over Tailscale is on
(`[tailnet] browser_control = true`) and never binds a public TCP port. The
daemon stays on loopback and publishes a dedicated Tailscale Serve HTTPS
endpoint. The session exchange requires the published Serve host, a nonempty
Serve login, and an authorized node whose `tailscale whois` login matches.
Only the last forwarded IP address is used. With the default empty
`browser_users`, **every verified login allowed by the Serve ACL gets full
access**, including permission management and builds. On a shared tailnet,
restrict the ACL or set `[tailnet] browser_users = ["name@example.com"]` to
limit access to those exact logins (case-insensitive, including the owner).
Set `browser_control = false` to disable browser login through Serve.
These options do not restrict separately authorized peer requests.

The browser gateway (served from the website at <https://orqella.io/connect/>,
WASM built from `gateway-wasm/`) joins the tailnet as an ephemeral WASM node. It
uses the patched `@tailscale/connect` stream for HTTP and WebSockets; the hub
sees the browser as a real tailnet device. The gateway
strips Tailscale forwarding headers before proxying, and app origins are
isolated under `*.orqella.localhost`.

Module surfaces run on a dedicated origin per module. The service worker does
not rewrite module iframe sandboxes or relax the shell's origin check. A module
frame gets `allow-same-origin` only because its origin is unique to that module;
the shell remains cross-origin and the module receives no shell cookie,
bootstrap token, or admin token.

The static public gateway is the exception: a root service worker cannot
control an opaque module frame or an app on an unresolvable app host, so module
and forwarded-app frames share the gateway origin. The gateway page keeps the
Tailscale node state in memory and exposes no IPN or auth key; module and app
code is still treated as trusted hub code. Forwarded apps cannot register a
root-scoped service worker or unregister the gateway worker.

Module documents are framed with `frame-src 'self'` unless the manifest
declares exact HTTPS origins under `ui.frame_origins`. Those origins are added
to the module document CSP only; they do not change the shell CSP, the iframe
sandbox, or the broker path rules. A module still decides when to create the
frame, and the provider page runs in its own cross-origin context. A module
that declares these origins may receive a unique per-module browser origin so
the provider gets a real storage origin; the frame remains cross-origin from
the shell, and modules without the declaration stay on the opaque-origin
fallback. `moduleOrigins=0` is the kill switch.

Module HTML, CSS, JavaScript, images, HTTP, and WebSockets are relayed through
the shell-owned broker over the tailnet transport. The broker forwards only the
module's own `/m/<id>/...` (or `/n/<node>/m/<id>/...`) paths and a small shared
asset allowlist; it rejects `/api`, `/v1`, `/p`, and other modules, drops
module-supplied credentials, refuses redirects and `Set-Cookie`, caps
request/response size and per-surface sockets, and injects the per-module
`ws_token` shell-side. Host API calls still go through the daemon's
permission-checked RPC. `moduleOrigins=0` is the fail-closed kill switch.

## Proxy

- Only configured mounts can be proxied. There is no arbitrary URL proxy.
- A module may configure its own mount only with both `node.proxy:<mount>` and
  the sensitive `node.proxy.manage:<mount>` grant. The host is fixed to the
  mount's canonical Orqella subdomain, upstream credentials are rejected, and
  each change is audited.
- The proxy normalizes paths and strips hop-by-hop headers.
- The daemon's `orqella_session` cookie and `X-Orqella-*` credentials are
  stripped before an upstream app or peer sees a request; upstream
  `Set-Cookie` headers cannot set the dashboard session cookie.
- Host-based app origins provide a distinct browser origin for full applications.
- A proxy mount can set `frame = true` to relax `X-Frame-Options` and CSP
  `frame-ancestors` from a trusted upstream so it can run in the Orqella app
  iframe. The proxy preserves framing protection by allowing only the shell
  origin. Keep this off unless the upstream is explicitly intended to be
  embedded (Home Assistant needs it).
- A proxy mount can set `rewrite_origin = true` to present the upstream's own
  origin to it instead of the browser's, and to normalize `Sec-Fetch-Site` to
  `same-origin`. This is for loopback apps that reject a foreign Host/Origin
  pair or a cross-site fetch (ComfyUI does both, to stop cross-site workflow
  submission). Requests reach such an app only through the authenticated proxy,
  so the substitution does not widen access; leave it off for apps that rely on
  the browser origin for their own CSRF policy.
- Tailscale peers are reached through a pair token or a verified fleet Serve
  identity over the peer API.
- WebSocket and HTTP header handling should be covered by upstream-specific tests.

## Sidecars

A sidecar is explicit code execution on the host. It starts only after the
module has been granted `backend`; the same grant is required for its WebSocket
bridge. Sandboxing and limits are daemon defaults (`[sidecar]`). A module may
set `[backend] sandbox = false` to run unsandboxed when it needs desktop,
keyring, model, or setup access; that is a trusted-code decision. The permission
review shows the unsandboxed warning in the `backend` permission description;
checking `backend` accepts it. Linux uses
bubblewrap with a read-only system filesystem, writable module directory,
private `/tmp`, and an address-space limit. `backend.network` is reserved for the
sidecar transport rework; network namespaces are not yet enforced because the
daemon needs the sidecar loopback HTTP bridge. Memory limits are applied to
unsandboxed Linux sidecars through `prlimit` as well. macOS uses a sandbox-exec
profile for filesystem isolation but has no per-sidecar memory cap.
Windows uses a Job Object for lifecycle and memory containment for sandboxed and
unsandboxed sidecars; Windows filesystem isolation is not yet implemented.
Every current first-party module sets `[backend] sandbox = false`, so the
filesystem sandbox protects third-party modules that keep the default, not the
shipped first-party set; those modules are trusted local applications. A sidecar's
`HOME` is `data/home`, not the module root; legacy home directories are moved
there once on first start.

## Machines and Tailscale

- Tailscale-enabled hubs discover each other over Serve automatically. Pairing
  is only required for routes that do not use Tailscale. The daemon does not
  accept a public bind by default.
- The peer API is reachable through Tailscale Serve or a paired route. A
  request carries either a pair token or a verified fleet Serve identity. Peer
  tokens are never sent to module pages or embedded applications.
- `orqella rotate-peer` regenerates this machine's peer secret; paired machines
  must be paired again or updated with the new token. Fleet machines do not use
  the peer secret.
- The hub's Serve endpoint is published on a dedicated HTTPS port (default
  9443). Tailscale supplies certificates, identity, ACLs, NAT traversal, and
  DERP; Orqella does not run a second control plane or relay.


## MCP gateway

`orqella mcp` is a same-user privileged local process. It reads the private
`<data>/admin.token` capability, just like the CLI, and is only reachable by the
agent that launched the stdio process. It is not a second network listener and
does not use the browser session cookie.

- The default `read` profile has no side effects. `dev` and `admin` are explicit
  launch choices; they are capability filters, not separate credentials.
- The gateway never returns the admin/bootstrap/peer tokens, module WebSocket
  tokens, backend commands, or module runtime `data/`.
- Write tools map to the same audited daemon routes as the shell and CLI. The
  gateway does not expose module removal, permission grants, trusted-key
  changes, backup restore, raw config editing, a generic HTTP client, or
  arbitrary command execution.
- Module logs and module-contributed tool output are untrusted model context. A
  module can return prompt-injection text; hosts should display and treat it as
  data.
- Module-contributed tools require the sensitive `mcp` permission plus the
  `backend` grant, a sidecar backend, and a validated JSON Schema. Tools remain
  hidden until the user grants `mcp`. The daemon forwards calls to the sidecar
  with its existing module token, timeout, and `mcp.module_tool` audit entry.
- `orqella_module_install` rejects `allow_unsigned = true` outside the admin
  profile. `orqella_update` requires `confirm: true` to apply a release.
- The optional HTTP `/mcp` endpoint is mounted only when `[mcp] enabled = true`
  and requires a dedicated bearer token stored at `<data>/mcp.token` (0600).
  The token is separate from the admin token and grants the configured profile
  only. The endpoint uses the daemon's Host validation, adds the MCP service's
  host allow-list, and defaults to a loopback bind. If `[server] allow_remote`
  is enabled, `/mcp` is reachable with that listener; treat the token like a
  password and prefer Tailscale Serve for remote access. The HTTP handler's internal
  self-client uses the admin token; external clients never see it.

## Audit

Audit logging is enabled by default (`[audit] enabled = true`); set `enabled = false` to turn it off. When enabled, module installs, imports, enables/disables/removals, Tailscale changes, and builds are appended to `data/audit.jsonl`. The audit file is pruned to the latest 2,000 lines when it exceeds 2 MB; the API returns the latest 200 events.

## Backup and support artifacts

`orqella backup create` is a local restore artifact and may contain internal
peer tokens, machine identity keys, module signing keys,
module state, and module data. Treat it as sensitive.
`orqella backup restore` extracts into a staging directory, validates the
configuration and JSON data files, and rejects absolute paths, traversal,
symlink entries, duplicate entries, and support bundles before replacing live
files. It writes a pre-restore safety backup unless `--no-safety-backup` is
passed. Restoring replaces the current configuration, themes, module store,
modules, and module data rather than merging them.
`orqella support` redacts peer tokens and agent environment
values, and omits module runtime `data/`, `state.json`, and audit history. It is
the artifact to share when asking for help. Neither command uploads anything.
Module packages (`orqella module export`) omit top-level `data/`; runtime data
is not part of the published module contract.

## Module repositories

Every installed module is its own git checkout. `data/`, caches, virtualenvs,
and logs are excluded through the checkout's local `.git/info/exclude`, so
updates can fast-forward without dirtying tracked files.

The daemon does not store GitHub credentials or publish modules. Updating a
module is a fast-forward pull using the git transport available to the daemon;
credential helpers and terminal prompts are disabled, so private repositories
need an SSH agent or a URL that already carries its credentials. Sharing or
pushing a module uses the user's own git tooling.

## Module updates

Module installation preserves existing grants. If an update adds permissions, they appear as pending and the module cannot use them until the user reviews and saves the permission sheet. A failed update restores the previous module directory from `data/backups/modules`.

## Known gaps

- Linux has bubblewrap sidecar filesystem sandboxing. macOS has sandbox-exec
  filesystem isolation. Windows has Job Object lifecycle/memory containment but
  no filesystem isolation. First-party modules currently opt out of filesystem
  sandboxing.
- Sidecars share the host network namespace; private network namespaces are a
  future transport-rework item. Unsandboxed sidecars are trusted code.
- The module index pins exact git commits or release archives plus module-tree
  digests over HTTPS, but the index document itself is not signed yet. Treat the
  configured index repository as a trust root. Portable package signing and git
  install/update verification use explicit publisher trust. Unsigned git checkouts are rejected
  unless the user passes `--allow-unsigned`.
- Dependency audit runs in CI. `zip` is current.
- Bridge tokens are bearer credentials; there is no per-device token list or expiry UI yet.
- No automatic secret store integration yet.
- Remote WebSocket proxying is locally tested; each upstream still needs a live compatibility check.
- LAN exposure/TLS is intentionally not enabled. `[server] allow_remote` is
  only an explicit opt-in guard. Keep the listener behind a trusted boundary:
  forwarded identity headers must come from Serve.
- A same-user process that can read the daemon data
  directory remains trusted; network-namespace/process
  isolation for unsandboxed sidecars is still future work.
- Full app mounts must configure a dedicated `host`; path-only app surfaces are
  rejected. The app origin is distinct from the shell origin.
- Module WebSocket routes require the daemon-issued `ws_token` delivered through
  the frame context. Custom modules that create sockets in a Worker or bypass the
  SDK must add `__orqella_ws` themselves.

## Updates

The update path queries the configured GitHub repository for its newest published stable daemon release. It selects the archive for the build platform, verifies the matching `SHA256SUMS.txt` entry, extracts the binary, atomically replaces the running executable, and restarts the per-user service. It does not execute a git checkout or an installer script. A high-water mark in `<data>/update-state.json` and the running version reject rollbacks. Local updates require the shell CSRF header; remote updates require the peer token and use the peer's own `[update]` configuration.

The dashboard shell is served from the daemon's own origin whether it comes
from the embedded fallback or an installed bundle, so cookies, CSP, storage, the
module broker, downloads, and app framing are unchanged. A remote shell bundle
must be minisign-signed (`[shell] public_key`, falling back to
`[update] public_key`, then the official key compiled in from
`release/orqella-update.pub`), and the daemon verifies both the archive
checksum and the manifest `tree_sha256` before activating it. A bundle that does not cover
the daemon's `api_version` is refused. Shell code runs with the privileged
session, so the bundle store is daemon-owned and must not live in a module,
sidecar, or sync-writable tree. See [`SHELL.md`](SHELL.md).

When `[update] public_key` is configured, the release must also carry a valid minisign-signed `ORQELLA_UPDATE.json` and `.minisig`, and the manifest version must match the release tag. The release secret key stays offline unless CI signing is explicitly enabled with the `MINISIGN_PRIVATE_KEY` and `MINISIGN_PASSWORD` repository secrets (see [`RELEASE.md`](RELEASE.md)). Official builds can embed the public key with `ORQELLA_UPDATE_PUBLIC_KEY`; a source build can set `[update] public_key`. Without a configured key, the updater verifies the release archive checksum. See [`RELEASE.md`](RELEASE.md) for the signing flow.
