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

- The optional [single-pair relay](../rendezvous/relay/README.md) is
  separately authorized and independently retired. Both role passwords
  are transferable. They give access to opposite-role allocations in the
  same process. Dashboard authority still requires the per-device proofs.
  No network service starts automatically. Per-device relay changes require
  the local administrator and current pairing revision. The hub keeps its
  password in the protected device record; Settings sees only the address.

- Hub-side HTTPS discovery is opt-in per private device. Only the local
  administrator chooses the operator. Each poll and publication requires a
  fresh proof tied to the operator origin, client key, operation and body.
  The mailbox checks both pinned signing keys and cannot authorize dashboard
  access. A compromised operator can observe metadata or suppress delivery.
  Keep the setup, phone and hub interfaces separately scoped. See
  [the protocol](../rendezvous/mailbox/WIRE.md#optional-https-discovery-for-the-hub).

- In a private-route build, `private stage-invite` sends a setup credential
  from a protected local file to the administrator-only loopback API.
  One staging slot expires after five minutes. The dashboard cannot choose
  the file or destination. Only a local-owner session can show the sensitive
  QR image; starting replaces the staging ID with a new session-bound ID.
  Expiry, cancellation or a failed exchange requires a new attempt. Keep the
  QR and both screens private, compare both full fingerprints and revoke any
  abandoned grant. Delivery failure after approval does not undo a grant.

- Bind to `127.0.0.1` only.
- Remote access is expected through the user's Tailscale tailnet or a private network.
- In a `private-route` build an explicit local administrator approval grants a
  device full dashboard access independently of the tailnet. Protect the
  approval file, private device directory and any relay credentials. See
  [Private routes](PRIVATE_ROUTES.md) for revocation, metadata and limits.
- Module pages use opaque or dedicated origins, except on the shared-origin
  [public gateway](#tailscale-browser-access). Only use that mode with trusted code.

## Browser protections

- Opening `/` returns the shell or entry page without granting access or setting a cookie.
  A browser has either full shell access or none. Run `orqella open` on the
  hub to exchange the local bootstrap capability, use a native client with
  local proof or a paired activation code, or verify a Tailscale Serve login
  as described below. The shell removes the credential fragment before the
  exchange. Session cookies are HttpOnly, SameSite=Strict, last at most 24
  hours and become invalid when the daemon restarts.
- Native codes, sessions, module socket and media capabilities minted through
  a pairing are bound to that exact pairing. Replacing or revoking it on the
  serving hub immediately invalidates them and closes live paired streams and
  sockets. The hub removes the saved pairing route. Local
  `pairing-revocations.json` stores only credential fingerprints and is
  excluded from backups and Sync. Restore filters revoked and superseded
  pairing credentials and their routes against the destination history.
  A fresh machine has no such history. If saving a revocation fails, review
  paired devices again and finish removal. If neither the history nor the
  paired device file could be saved, access is blocked only until restart.
  Damaged pairing history pauses paired access and stops restore.
  Pairing again with the same machine ID cannot restore an old session. A separately authorized
  Serve login, local session or independently configured route is unaffected.
  Revoking on one hub does not edit the other hub's files.
- `/healthz` and `/__orqella/session` are public. Session status reports
  authorization, a comparison revision for the current session, dashboard
  availability, Serve eligibility and whether reconnection is required. A locked
  shell has no access to the hub API, including inventory, dashboard reads
  and writes, and onboarding. Peer endpoints and pairing claims/native code
  issuance use their own credentials. The CLI uses its private admin token.
- An installed dashboard runs with the same privileges as the official UI.
  Client and feature declarations are compatibility information, not a
  sandbox. Verify the publisher key and release source, or review the exact
  local package, before approval. A module grant cannot approve a dashboard.
  The chooser binds inventory, reviews and changes to the original sign-in
  with `X-Orqella-Session-Revision`. This comparison does not grant access.
  If verification is temporarily unavailable, the chooser pauses without
  replaying submissions. A changed or expired sign-in clears the choices,
  selected files and pending reviews. Reopen recovery to start a new review.
  A stale package upload is rejected before review or installation. For an
  authenticated dashboard with a known upload length of at most 64 MiB, the
  daemon may spend up to one second discarding incoming bytes so the browser
  can receive `401 session_changed`. It never saves or unpacks those bytes.
  A previous release marked known good still requires an explicit launch,
  current approval, compatibility and full file verification. Neither a
  readiness event nor a startup failure changes trust or the hub default.
  See [Shells and recovery](SHELL.md) for selection and repair.
- A corrupt registry cannot establish prior trust or signed version history.
  [Recovery after history loss](RECOVERY.md#when-the-registry-is-lost) requires
  separate acknowledgement and fresh publisher reviews. Quarantine is private
  to the destination and outside the backup and restore targets.
- Revoking or removing an installation invalidates every dashboard session
  that opened it. This includes prior releases and one-time launches. Even
  tabs showing the official UI lose access if they share the affected cookie.
  The daemon disconnects live streams and sockets, invalidates derived
  media, app and module access and rejects pending pairing invitations
  issued by those sessions. Other sessions and the pairings themselves
  remain valid. Close affected tabs before signing back in: a sign-out
  cannot erase data already read, undo accepted changes or stop code in a
  document that is still open from using a new shared cookie.
- For an affected Serve cookie, the daemon pauses automatic sign-in. It
  keeps a bounded, in-memory sign-out marker keyed by the cookie digest
  until the original expiry. **Reconnect** rechecks the Serve identity
  and policy; a page challenge alone never grants access. The prompt
  prevents accidental renewal, not deliberate action by already running
  same-origin code. Clearing cookies or restarting the daemon loses this
  browser association. It does not restore revoked installation trust.
- Local and remote module page, overview and settings documents require
  authorization. Static subresources are available to opaque sandbox frames
  that cannot attach the shell cookie. WebSocket and media routes continue
  to require their own scoped capabilities.
- `Host` must be loopback (any `127.0.0.0/8` address or `::1`), the canonical
  host, or a configured app subdomain.
- An app host selects a route only. A dashboard session mints a 30-second
  one-use code for the exact app, host and target. The daemon exchanges it
  for a separate host-only HTTP-only cookie and rechecks its parent session
  and pairing on requests and upgrades. The proxy removes both credentials
  before forwarding requests and denies upstream attempts to set either.
  Session loss or daemon restart requires a new launch. Revoking a pairing
  also closes live app connections authorized by that device or paired route.
- For the setup-created OpenCode mount, the isolated browser's single-use
  handoff can negotiate a JSON session. Only a bounded, valid response becomes
  a host-only HttpOnly `opencode_session_<port>` cookie. The destination
  proxy strips this cookie before forwarding and supplies the session as
  OpenCode API authentication only on the matching loopback service. Assets,
  socket upgrades and requests with explicit authorization receive no injected
  credentials. The shell, module, and workspace URL never receive the token.
- [Home Screen icons](HOME_APPS.md) require browser approval for a single
  target. Direct access over the existing Serve endpoint additionally needs
  a verified system node, a signed request and a live parent session. It
  can continue while Mobile is locked or closed. Use **Disconnect web app**
  to revoke both routes. Removing the icon does not revoke access.
  For the setup-created local OpenCode app, a reviewed sign-in fingerprint
  can survive hub restarts. It is not a bearer credential. Restoring the
  login requires a fresh app grant, the matching native login and the same
  approved installation. The hub never saves the upstream cookie to disk.
  A dashboard target is bound to one dashboard lifetime and the reviewed
  card identities. Its page host has no shell session. Saved edits can
  withdraw cards and cancel their streams, but cannot add authority to
  an existing installation. Remote cards require verified fleet routes.
- Legacy independent HTTPS icons are disabled by default.
  A dedicated HTTPS service, exact local target, approved Serve login, fresh
  device identity, live parent grant and separate browser pairing are required.
  The browser is independent of the native app lock. Service hosts must never
  be reassigned: the browser may retain upstream credentials and site storage.
- State-changing shell `/api/` requests require `X-Orqella: 1` in addition
  to authorization. This header alone never grants access.
- Browser `Origin`, when present, must be loopback or the canonical/app host.
- Module pages are sandboxed with an opaque origin.
- The sidecar module token (`ORQELLA_MODULE_TOKEN`) stays in the daemon and is
  never passed into the iframe. The iframe receives a separate per-module
  WebSocket token for `/m/<id>/ws/...`, as described below.
- Module API calls are permission-checked by the daemon.
- Each enabled installation has a separate lifetime for each grant. The
  owning daemon retires affected operations at publication, even across a
  rapid revoke/reapprove. Disabling, replacing or removing a module ends
  all its grants. A request waiting on an accepted agent job loses access
  to the result; the job itself continues. Audit records acceptance before
  the wait. Bytes already delivered and completed writes cannot be recalled.
- A module with `agent` may inspect or reopen by ID only jobs submitted by
  its installation, never Build, theme or another installation's jobs.
  Source and signer changes reset ownership even when local data is kept.
  This lookup boundary does not sandbox the configured agent or revoke a
  conversation link already known to the caller.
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

When a top-level Serve navigation appears to come from this hub's own
Tailscale IP, a daemon page requests local entry. The address alone is
not proof. The marked Serve session POST also checks the exact published
origin and a fresh authorized `whois` node ID against Self. Only then may
the daemon return a single-use, 15-second code instead of a Serve cookie.
The entry page holds the code in tab-scoped Serve storage while a top-level
round trip asks the canonical listener to answer an independent challenge.
Both requests are same-origin. The returning Serve page consumes the saved
state and releases the code only for the expected answer within the deadline.
Neither the challenge nor answer grants access.
The canonical `orqella.localhost` landing page strips the fragment before
redeeming it with a same-origin POST. Forwarded requests cannot redeem it.
Redemption rechecks the route, node and login policy, preserves a live local
session, and cannot silently replace a withdrawn session. A new session
retains the verified Serve principal. No dashboard cookie, local bootstrap
token, module data or app handoff is transferred between origins.

The browser gateway (served from the website at <https://orqella.io/connect/>,
WASM built from `gateway-wasm/`) joins the tailnet as an ephemeral WASM node. It
uses the patched `@tailscale/connect` stream for HTTP and WebSockets; the hub
sees the browser as a real tailnet device. The gateway
strips Tailscale forwarding headers before proxying, and app origins are
isolated under `*.orqella.localhost`.

Outside shared hosting, module surfaces run in opaque frames or on a
dedicated origin per mount and target. Only the latter gets `allow-same-origin`.
The shell remains cross-origin and the module receives no shell cookie,
bootstrap token or admin token. See the [origin policy](shell/WIRE.md#module-documents-and-broker-1).

The static public gateway is the exception: a root service worker cannot
control an opaque module frame or an app on an unresolvable app host, so module
and forwarded-app frames share the gateway origin. The gateway page keeps the
Tailscale node state in memory and exposes no IPN or auth key; module and app
code is still treated as trusted hub code. Forwarded apps cannot register a
root-scoped service worker or unregister the gateway worker.

The shared gateway binds each tab to its original connection. Losing the
binding requires reconnecting. Neither that binding nor virtual app cookies
is a sandbox against scripts sharing the origin. Installed dashboards must
declare `connect-shared-origin` and present [a passing report](SHELL.md#connect-attestation)
for the exact served generation. A signed manifest authenticates the
publisher's claim, not the test execution. Local reports require explicit
review. Missing or stale evidence leaves the embedded escape available.

Module documents are framed with `frame-src 'self'` unless the manifest
declares exact HTTPS origins under `ui.frame_origins`. Those origins are added
to the module document CSP only; they do not change the shell CSP, the iframe
sandbox, or the broker path rules. A module still decides when to create the
frame, and the provider page runs in its own cross-origin context. A module
that declares these origins may receive a unique per-module browser origin so
the provider gets a real storage origin; the frame remains cross-origin from
the shell, and modules without the declaration stay on the opaque-origin
fallback. `moduleOrigins=0` is the kill switch.

For peer modules, the hub validates the complete `frame_origins` list
from the authenticated target inventory. It assigns a label bound to the
machine, module, version and normalized list. The public bootstrap only
looks up this label for the matching machine and module. A missing or
invalid declaration permits self only. Refreshing the machine inventory
replaces its policy; the cache is in memory only. Neither a local installation
with the same ID nor a peer document's raw CSP supplies the provider list.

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
- The proxy strips `orqella_session` and `orqella_app_access` on HTTP and
  WebSocket requests. Upstreams cannot set either cookie. An authorized
  app host can pass the application's own login cookies to the selected
  machine and mount. A dashboard path-mode socket has no peer app cookie
  jar. The hub authenticates the peer hop separately; the upstream app
  never receives Orqella credentials. Remote app sockets require a fresh
  `apps.ws.accepted` capability check with no browser cookies or app headers.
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
  A verified Home Screen operation for the exact setup-created loopback
  OpenCode surface presents the service origin even on older default mounts.
  This is local to signed dispatch, after browser origin, generation, proof,
  session and destination checks. Browser requests to the ordinary app
  host still use the configured policy.
- Tailscale peers are reached through a pair token or a verified fleet Serve
  identity over the peer API. Stored Tailnet routes require Direct and a
  unique current node ID to DNS mapping. Bind that ID at pairing, before
  using a saved credential. Never adopt a node by matching a saved name.
  Missing or conflicting identity pauses the route, including background
  checks and Wake. Re-pair a replacement. Startup and restore permanently
  retire old Tailnet credentials recorded without a node ID and remove their
  routes. Never infer a credential's identity from a saved route. Fleet
  discovery can still verify the machine independently without that token.
  On a Tailnet pairing claim, verify the source with Serve and `whois`,
  including when no reverse URL is requested. Check the node again when
  a paired peer uses its token and when issuing and redeeming a native
  unlock code. Recheck the source of a paired native session, including
  scoped app requests. Disabling Direct or losing verified identity ends
  affected native sessions and streams. Reconnecting requires a new proof;
  it does not revive the old cookie. A LAN pairing does not depend on Direct.
- The hub stores machine ID, node ID, display name and any reservation
  for an old machine ID in private `fleet-bindings.json` in its data
  directory. Backup, restore and Sync exclude this file. After restart, a saved discovery is paused
  until its node and `/peer/info` identity match again. An unreadable file
  pauses Tailnet routes rather than silently replacing remembered identities.
  A different machine ID pauses the route across restarts, offline probes
  and access denials until the original machine ID is verified again.
  Pairing a new installation on a known node reserves the displaced machine
  ID. Discovery cannot reactivate it or redirect existing links.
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
  the peer secret. Rotation records the previous secret's fingerprint before
  publishing the new config. A restore on this hub rejects a retired secret
  and keeps the current valid secret or generates a new one. A failed
  rotation that did not publish the new config leaves the shared secret
  active; fix storage and repeat the command.
- The hub's Serve endpoint is published on a dedicated HTTPS port (default
  9443). Tailscale supplies certificates, identity, ACLs, NAT traversal, and
  DERP; Orqella does not run a second control plane or relay.
- `serve_configured` requires this machine's HTTPS name and a single root
  proxy to the current loopback listener. Another service, shared paths or
  an unverified route do not count. Direct can be enabled without being ready.
  With `[tailnet] auto_serve = false`, Orqella only inspects Serve. Disabling
  Direct stops the integration but leaves manual and shared routes intact.
  Remove any remaining forwarding in Tailscale to stop exposing the hub.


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

Same-source updates retain existing grants only with signing continuity.
At one Git URL, gaining, losing or changing the signing key clears every
grant, even on rollback. The replacement still receives existing settings
and retains runtime data and host storage. A different source starts fresh.
New sensitive permissions require review. If publishing code fails, the
store restores the previous directory; a subsequent sidecar startup error
leaves the published code installed.

## Known gaps

- Linux has bubblewrap sidecar filesystem sandboxing. macOS has sandbox-exec
  filesystem isolation. Windows has Job Object lifecycle/memory containment but
  no filesystem isolation. First-party modules currently opt out of filesystem
  sandboxing.
- Sidecars share the host network namespace; private network namespaces are a
  future transport-rework item. Unsandboxed sidecars are trusted code.
- The module index pins exact git commits or release archives plus module-tree
  digests over HTTPS, but the index document itself is not signed yet. Treat the
  selected Git repository or HTTPS endpoint as a trust root. Custom catalogs
  cannot confer official status. Authenticated peers can list local builds
  and edits and request signed code exports. Machine-index installs require
  the destination's trusted ML-DSA-65 key, bind the source machine and signer
  to the reviewed tree, and never copy runtime data or grants. Portable imports require
  publisher trust. A privileged dashboard can approve one verified unfamiliar
  Git release or explicitly accept one unsigned checkout. Neither grants
  publisher trust. `--allow-unsigned` accepts only absent signatures.
  Invalid signatures always fail. See [Signing](SIGNING.md).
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
  rejected. Public Connect virtualizes this host on its shared origin.
- For direct sockets the SDK attaches the scoped `ws_token`. A Worker bypassing
  it must add `__orqella_ws` itself. Isolated views use the host broker instead;
  the credential is absent from their context.

## Post-quantum transition

Core and Desktop require X25519MLKEM768 in TLS 1.3 for hub HTTPS and WSS.
GitHub's API and download hosts rejected a hybrid-only handshake in the
cutover rehearsal. Dedicated public distribution clients and the Desktop
updater offer hybrid first and permit classical exchange with TLS 1.3.
Release signatures remain mandatory. Setting `ORQELLA_GITHUB_TOKEN` keeps
the API request on hybrid-only TLS, which can prevent private updates.
HTTP clients use
platform certificate verification; WSS uses bundled WebPKI roots.
Hybrid exchange protects session secrets; it does not replace certificate
authentication. The loopback listener is still HTTP.

`orqella tailnet peers` and Direct settings show the WireGuard handshake
reported by Tailscale. Missing or unfamiliar protocol values mean unknown.
Update Tailscale at both ends; version alone cannot prove a hybrid session.
Browser, Serve and system TLS policies are controlled by their respective
runtimes.

Home Screen v2 signs single-use enrollment challenges and route-bound
operations with ML-DSA-65. The browser wraps the secret with a non-exportable
AES-256-GCM key in IndexedDB. Signing exposes plaintext key material briefly
to trusted JavaScript; isolation of the installation origin remains essential.
Re-enroll from the native app after the cutover. Do not clear app storage.

Modules require ML-DSA-65 (see [signing](SIGNING.md)). Updates, dashboards
and kits require Minisign 2 SLH-DSA. See [publisher migration](RELEASE.md#publisher-migration).

## Updates

The Linux/macOS bootstrap script pins both SLH-DSA public keys. It verifies
the daemon's signed inventory and matching archive digest, and the Desktop
archive's signature, filename and version, before extraction. If Minisign
2.0.1 is unavailable it downloads a temporary verifier by pinned SHA-256.
The initial script itself is a trust anchor: obtain it independently when
changing publishers. Windows setup uses platform signing.

The updater checks the configured GitHub repository for the newest stable daemon release. A review ID binds the destination machine, running version, repository, tag, trusted key, signed manifest and platform archive. The separate updater verifies this binding and the downloaded bytes before replacing the executable. A high-water mark in `<data>/update-state.json` and the running version reject rollbacks. Dashboard mutations require the shell CSRF header. Authenticated peers resolve their own configuration and verify their own review IDs.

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

Daemon updates require a trusted minisign signature over schema 2 `ORQELLA_UPDATE.json`, including the version and final archive SHA-256 hashes. No CLI, MCP or dashboard fallback accepts an unsigned checksum. The official repository defaults to the built-in key; configure `[update] public_key` for another publisher. See [`RELEASE.md`](RELEASE.md) for CI and offline signing.
