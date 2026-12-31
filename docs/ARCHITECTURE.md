# Orqella architecture

## Runtime

One Rust binary, one loopback listener. The default role is both dashboard and node; `--no-dashboard` disables the shell but keeps the API and peer endpoints available.

```text
browser / native WebView
        │  http://orqella.localhost:<port>
        ▼
┌─────────────────────────────────────────────┐
│ Orqella daemon                              │
│  shell (embedded fallback + bundles) + SDK  │
│  /api/v1/* core API                         │
│  /m/<id>/* sandboxed module assets           │
│  /api/v1/modules/<id>/rpc bridge             │
│  /p/<mount>/* local reverse proxy            │
│  /n/<node>/p/<mount>/* remote proxy          │
│  Tailscale Serve / peer API + peer health    │
│  build jobs + sidecar supervisor             │
└───────────────┬─────────────────────────────┘
                │ Tailscale tailnet (Serve HTTPS or peer API)
                ▼
        another Orqella daemon
```

## Canonical origin

- Shell: `http://orqella.localhost:<port>` (loopback aliases also work).
- Local full app: `http://<mount>.orqella.localhost:<port>`. Optional
  same-origin `path` and `handoff` values let modules deep-link or perform a
  one-time app handoff.
- Remote full app: `http://<mount>.<node>.orqella.localhost:<port>`.

**Choose the browser origin once, before boot.** On the hub, opening its
Tailscale Serve bookmark (including `?module=<id>`) lands on the same
dashboard as `orqella open`. Local app sign-ins, storage and deep links
then use the same dedicated origins regardless of the entry point.
Never copy the HTTPS scheme or Serve port onto a loopback app hostname.
An existing tab stays on its original origin. `?direct=1` explicitly
keeps the Serve dashboard, including its separate browser storage.

On another device, Serve hosts the dashboard and modules. For full apps,
use Desktop, Mobile or [Connect](https://orqella.io/connect/); those clients
own the route to the app. A plain remote browser offers Connect before
requesting an app grant. No app path or one-time sign-in follows that link.

`GET /` delivers the shell or daemon chooser; it never mints credentials. The shell
checks `GET /__orqella/session` before booting. Local users run `orqella open`
to exchange a fragment at `POST /__orqella/bootstrap`. Paired native clients
can exchange a one-time code at `/__orqella/native-session`. The Serve path
uses `/__orqella/tailnet-session` without requiring a prior cookie. If a shell
approval was withdrawn, a browser presenting an affected cookie must first
choose **Reconnect** on the daemon page. The hub checks the page challenge
and verifies the Serve identity again. Only after session
status confirms full authorization does the shell load `/api/v1/info`, shared
state and module inventory. Expiry or a daemon restart requires fresh proof.
The CLI, trusted local socket, pairing exchanges and peer requests keep
their independent authentication paths. `/healthz` remains public.

The top-level host rewrite maps an app host to `/p/<mount>/...` or `/n/<node>/p/<mount>/...` before Axum routing. This gives full apps a distinct browser origin instead of sharing the shell origin.

For setup-managed OpenCode, the destination daemon asks for JSON on the
expected single-use pairing request. This finishes the exchange before the
temporary sign-in view closes. The Rune web client's normal browser redirect
would only start pairing in JavaScript after the page loads. The proxy returns
an inert receipt and a host-only HttpOnly app session cookie, also used by
approved Home Screen icons. Older servers can still set a cookie and redirect
to `/`. Either response requires clean EOF, then the usual load and hub
confirmation. Unexpected pairing responses fail without retry. Ordinary app
navigation is unchanged.

## Shell bundles

The platform-demulsification branch also embeds a module, board and forwarded-app
[Surface Host](platform-demulsification/SURFACE_HOST.md) at
`/__orqella/view/v1`. It opens independently of the selected dashboard or Focus.
The versioned destination descriptor includes the expected hub identity;
authorization still uses the existing session and module checks. The complete
destination feature is not advertised while remaining host services and
standalone renewal remain under development.

Module detail also exposes `approval_continuity`: a freshly checked comparison
identity for remembered scoped access. Unlike document/draft continuity, it can
survive a managed same-publisher signed update with unchanged reviewed authority.
It conveys no access itself; see the [renewal contract](platform-demulsification/RENEWAL.md).

The local `ApprovalStore` persists scoped device/destination approvals separately
from sessions and content backups. Reconstructed approval leases expire after
five minutes and end on revocation. Session-bound HTTP reviews and independently
authenticated renewal reconstruct local module pages and board cards with current
grant IDs, and forwarded apps with current mount bindings, using
`AccessLease::Scoped` rather than a Home session. The store alone never authorizes
a route. The isolated browser preview has transactional owner storage, explicit
enrollment UI and separate Home/renewal transports. Its network bridge binds TLS
to the saved authorized node; an independent identity endpoint checks the machine
and approval-store installation before credential use. Native owner integration,
remote-resource reconstruction and standalone work routing remain under development.

Dashboard shells are privileged static applications. The daemon embeds the
official [`orqella-shell`](https://github.com/orqella/orqella-shell) from the
`web/` submodule for recovery. Independently released products coexist:

```text
<data>/shell/
├── registry-v2.json                 # installation identity, policy and selection
├── checks/<installation>.json       # results scoped to an installed generation
└── generations/<uuid>/
    ├── manifest.json
    ├── proof.json                   # signed installations only
    └── web/                         # static build including index.html
```

`/__orqella/recovery` and the embedded recovery link bypass all choices.
A valid `ORQELLA_WEB_DIR` or `[server] web_dir` takes precedence on ordinary
launches. For installed products the daemon's chooser verifies the session
before fetching the inventory. It resolves an allowed, hub-scoped client
preference or the hub default. Launch checks the registry revision, approval
and verified snapshot. A CLI install is visible without restarting the daemon;
an already open document retains its own content-addressed assets.

Normal launch initially presents one opening canvas, with optional help, rather
than the recovery controls. Sign-in requirements and launch failures reveal
their actionable state in that same document. Explicit recovery still opens
the chooser directly. Presentation does not skip session or generation checks.

The daemon serves every product on the same listener and controls sessions,
grants, routing, verified files, platform assets and durable data. A dashboard
is privileged code. It owns presentation and uses the [public wire contract](shell/WIRE.md)
directly or via a pinned Shell Kit. The kit implements browser-side session,
frame, broker, workspace and host-action mechanics. [Client adapter 1](shell/WIRE.md#client-adapter-1)
supplies transport and native capabilities before product code runs. Clients
do not depend on a particular dashboard's markup.

### Version contract

`GET /api/v1/info` reports `api` (`current`/`min`), `shell`
(`version`/`source`/`api_min`/`api_max`/`bundled_version`/`compatible`),
`sdk_protocol`, `broker_protocol`, `dashboard_document`, and `config_version`.
`GET /healthz` also reports `api_version`, `shell_version`, and `shell_source`.
A bundle declares `api_min`/`api_max`, client support and protocol requirements.
An incompatible release cannot launch. The embedded copy remains available.
Read `window.OrqellaShell.descriptor` for the document actually running.
The hub selection reported by `/api/v1/info` can be different following
an update, an override or a recovery launch.

`/api/v1` is additive-only within a major. Breaking changes go to a new major
served alongside the old one during transition. The shell also refuses to run
when the daemon's API major falls outside its own declared range.

### Distribution

`orqella shell check` returns a review for `orqella shell update --review ID`.
Dashboard and Fleet use `/api/v1/shell/check/{node}` and `/api/v1/shell/reviewed`
or `/api/v1/shell/reviewed/{node}`. Each peer verifies its own selection and
signed release. `[shell] auto_check` (default on) checks the hub default and
explicitly opted-in signed installations. Automatic installation is a separate
per-installation choice, off by default.

Each remote installation binds a product ID, minisign public key and release
source. Verify the signature, archive checksum, exact inventory and tree digest
before publishing. A local installation requires approval of the specific
package and has no update source. See [`SHELL.md`](SHELL.md).

## Home Screen apps

An approved icon keeps its browser origin across the Mobile bridge and
system Tailscale. The daemon handles signed requests on the existing Serve
listener, binding each route to its own identity and both to one target.
The module host retains its sandbox. Forwarded apps share one in-memory
upstream cookie jar per approval across the two routes.

Legacy installations can reserve a different HTTPS service host for each local app.
The existing loopback listener checks a fixed ingress path and the service
host before any dashboard or module routing. A paired browser reaches the
reviewed app directly over system Tailscale, including when the mobile
process has exited. No service or listener is provisioned by this feature.
See [Home Screen ingress](HOME_APPS.md) for the contract and test plan.

## Tailscale browser gateway

The daemon stays bound to loopback. When Direct over Tailscale is enabled, the
daemon publishes itself through a dedicated Tailscale Serve HTTPS port. The
browser gateway joins the tailnet as an ephemeral WASM node, implements the
HTTP/WebSocket transport over the patched `@tailscale/connect` stream, and runs
the shell through controller and per-origin service workers. The gateway UI is
served from the website at <https://orqella.io/connect/> (source in the
`orqella.io` repository under `connect/`); this repository builds its Tailscale
WASM client from `gateway-wasm/`. No Orqella cloud, relay, or account is
involved.
On the static public gateway, module frames share the gateway origin so the
root service worker can proxy their assets, APIs, SSE, and WebSockets. A
controller owns the in-memory connection for one tab. Binding loss requires
an explicit reconnect. Installed products need opt-in and a matching
[Connect report](SHELL.md#connect-attestation) for this mode.

The hub checks the published Serve host and verifies the last forwarded IP
with `tailscale whois`. An authorized node and matching nonempty Serve login
are required. With `[tailnet] browser_control` on (the default), the Serve
ACL grants verified users full access. A nonempty `browser_users` restricts
this to the listed logins, with no owner exception. Native clients map the
canonical app host to a dedicated local origin. The public
browser gateway loads forwarded apps on the gateway origin and maps their
document, assets, APIs, navigations, and WebSockets to the hub app host.

## Release updates

Installed daemons update from GitHub Releases, not from a git checkout. The
updater queries `[update] repository` for the newest published stable
`v<version>` release, selects the archive for the host platform, and verifies
the matching hash in the signed schema 2 `ORQELLA_UPDATE.json` manifest.
Installation requires the exact machine and release reviewed at check time. It replaces the running
binary, restarts the per-user service (or starts the daemon when none is
installed), and records the applied version in `update-state.json` so rollbacks
are refused. No Cargo, installer script, or checkout is required.

## Client paths

The daemon is the destination. Tailscale supplies identity, ACLs, NAT
traversal, DERP, and DNS; Orqella supplies the app platform:

- **Another Orqella daemon** is discovered automatically over Tailscale Serve
  when fleet mode is on, or reached through a paired peer route; the dashboard
  machine selector switches the page context.
- **A browser** uses the Tailscale browser gateway at
  <https://orqella.io/connect/>. It joins the tailnet as an ephemeral WASM node
  and loads the shell through Serve.
- **The desktop client** in `client/` loads the same shell through a local
  loopback gateway and uses paired or discovered fleet hubs over Tailscale
  Direct.
- **The mobile shells** default to an embedded userspace Tailscale node for
  login and hub discovery, with the system Tailscale app as an advanced
  fallback; neither mode starts an Orqella tunnel.

Application data stays on the user's tailnet. The daemon never creates a second
control plane or a relay service.

When a user wakes a verified peer, the hub tries limited broadcast, unicast
and subnet broadcast on the matching LAN. A failed send does not suppress
the remaining destinations or the TCP wake trigger. `sent` counts successful
UDP sends, not delivery. The dashboard waits for the hub to verify the
returning machine's identity before switching.

## Module bridge

The module page is served under `/m/<id>/`. The daemon injects a base URL and the SDK into HTML. The iframe is sandboxed without `allow-same-origin`; it posts requests to its parent. The shell validates the source frame, calls `/api/v1/modules/<id>/rpc`, and returns the result. The daemon checks the module's granted permissions.

## Build workshops

The selected machine owns the agent, job record, workshop and installation.
The shell tracks jobs in Build and opens the configured conversation viewer
on demand. Shared recents store the machine and job ID, never the prompt.
The viewer owns agent activity and agent approvals. Module permission grants
remain a separate operation after installation.

These are additive HTTP API 1.1 routes under `/api/v1/nodes/{node}/build`.
The hub forwards peer operations to the authenticated `/api/v1/peer/build`
equivalents. They do not change module protocol 1.

- `GET /workshop` reports workshop `protocol: 1`, agent preset, configuration,
  executable availability and viewer availability. Probe the selected node:
  the hub and target can upgrade independently.
- `POST /workshop` with `action: "start"`, `prompt`, `review` (boolean),
  optional `module_id` (edit) and optional `from_job` (repair or revision)
  returns the queued job. A repair copies a retained workshop, preserving
  the original target, review requirement and edit base. An edit must still match the installed
  source at the store's final locked check.
- `GET /{id}/changes` compares an inactive, uninstalled workshop with current
  source. It returns a digest, manifest summary, previous permissions and
  changed files. Text previews are limited to 128 KiB per file, 512 KiB total
  and 250 paths. Binary and omitted content still counts toward the digest.
  History stores counts rather than source. Runtime data and Git history are
  excluded from staging.
- Review builds stop at `status: "review"`. `POST /workshop` with
  `action: "apply"`, `id` and `digest` validates a fresh staged copy and
  installs only if the digest still matches. A failed or interrupted review
  job can return to review with `action: "validate"` and `id`.
- When `GET /workshop` advertises `clear_finished: true`, post
  `{"action":"clear_finished","ids":[...]}` there. Only list completed or
  failed sessions the user confirmed. A missing, duplicate or ineligible ID
  rejects the whole request. Never fall back to clearing all jobs on an old peer.
  Use `DELETE /{id}` to explicitly discard an inactive workshop.
- Bulk cleanup and automatic pruning skip active builds, interrupted workshops
  and pending reviews. All agent job types share the 100-record limit. A new
  job cannot evict its own repair source. If no eligible slot is available,
  finish or explicitly discard a session first.

The existing `/build` start route remains automatic. Older daemons can ignore
unknown fields, so clients must never retry a review request on that route.
Job `progress` includes the phase, agent, review choice, module name, issue code
and optional change counts. An installed job can still fail during backend
startup; apply and recovery return that job with `installed: true` and
`status: "failed"`. Check its log instead of installing again.

## MCP gateway

`orqella mcp` is a stdio MCP server, not another listener. It reads the private
admin token and calls the loopback API. Core tools map to existing routes; the
privileged `/api/v1/mcp/tools` and `/api/v1/mcp/module-tools/<module>/<tool>`
routes expose tools declared by installed modules and forward calls to their
sidecars. Profiles (`read`, `dev`, `admin`) filter the tool list and are
enforced again on call. The daemon remains the only component that checks
module grants and writes audit entries.

When `[mcp] enabled = true`, the same package mounts an rmcp Streamable HTTP
service at `/mcp` on the existing listener. It requires the dedicated
`<data>/mcp.token` bearer capability and reuses the same tool handler; the
handler's internal client talks to the daemon's loopback API. The HTTP service
supports the 2026-07-28 stateless lifecycle and legacy sessions, and adds its
own host allow-list on top of the shell's Host check.

## State and supervisors

`AppState` is owned in `src/state.rs`: config, module store, sidecars, builder, Tailscale manager, peer health, and the shared HTTP client. `src/supervisors.rs` owns the peer-health and sidecar-supervision loops. This keeps proxy and HTTP code from owning process lifecycles.

## Sidecars

`ModuleStore` owns module metadata. `SidecarManager` starts sidecar processes, allocates a loopback port, injects a sidecar module token, waits for health, and proxies `backend.request` calls. Sandboxing and memory limits are daemon defaults under `[sidecar]`; a module can opt out of filesystem sandboxing with `[backend] sandbox = false`, which is called out in the `backend` permission description in the review. A failed update restores the previous module directory.

## Machines and Tailscale

Outbound Core and Desktop hub HTTPS and WSS require TLS 1.3 and
X25519MLKEM768 with Rustls/AWS-LC. Public GitHub distribution clients
have a separate TLS policy (see SECURITY.md). The
Tailscale tunnel reports its own handshake separately; neither changes
the machine identity or grants access. See [security](SECURITY.md#post-quantum-transition).

Tailscale is the transport for reaching another Orqella daemon. The daemon
detects the local Tailscale node, publishes its Serve endpoint, and stores paired
peer routes with Tailscale node ids and Serve URLs. When `[tailnet] fleet` is
on, it also probes every online tailnet peer on the Serve port through
`/api/v1/peer/info` and merges the hubs that answer into the machine list. The
fleet cache is what makes a new tailnet machine appear without an Orqella
pairing. `peers::probe` checks each available route through `/api/v1/peer/ping`;
the latest Tailscale node map gates both foreground and background traffic.
Only the original verified ID can follow a rename. The
dashboard node selector uses this inventory. The System module can request
metrics from a peer. `/n/<node>/p/<mount>` forwards app requests to the peer's
`/api/v1/peer/proxy/<mount>` endpoint. Legacy direct-URL, SSH, and Link entries
are pruned from config on load.

Fleet peer requests carry no pair token. The receiver authorizes them by
requiring its Serve host, resolving the last forwarded address with
`tailscale whois`, and checking that the source node is authorized and its
login matches. Pair tokens remain for non-Tailscale and direct routes.

For HTTPS peer routes the hub opens a certificate-verified `wss://` connection
for module and app WebSockets. The hub's WebSocket client needs TLS support
independently of its HTTP client, even when the dashboard connects over loopback.
Each daemon waits up to 15 seconds for its upstream handshake before it
accepts the downstream socket. The application chooses the subprotocol from
the browser's ordered offers. A refusal, failed certificate check or timeout
fails the upgrade without an intermediate `open` event or automatic retry.
Before forwarding a remote app socket or its login cookies, the hub checks
`apps.ws.accepted` on the exact authenticated peer route. A missing, incompatible
or unavailable capability blocks only the socket. HTTP pages still load on
older peers; update the destination daemon to enable live connections.

On a WebSocket Close, each daemon and the Desktop gateway stop relaying
application data. They acknowledge the initiator and send the close code and
reason to the other side concurrently. Each bridge allows up to two seconds
for the closing handshake. Revocation and gateway shutdown interrupt that
wait immediately.

The tailnet manager refreshes status, fleet discovery, and peer routes
periodically, and the resume watchdog refreshes it after a system suspend.
Serve uses a dedicated HTTPS port (default 9443). The daemon never needs a
public port or a router-forwarding rule.

## Current test surface

- Host/Origin/CSRF checks.
- Module manifest validation and safe path resolution.
- Module store loads installed modules as independent directories (git checkouts when Git is available) from the platform data directory; first-party modules live in separate repositories under the `orqella` GitHub organization, not in this checkout.
- Module lifecycle, permission gating, and config updates.
- Live configured app host proxy.
- Sidecar supervision and permission gating.
- Tailscale peer health and remote metrics.
- Tailscale resume detection and peer-route refresh.
- Remote app host HTML, cookie-authenticated sockets, subprotocol negotiation,
  failed handshakes and loopback TLS with trust confined to a test hub.
- Remote module pages, assets, RPC, and WebSocket bridges.

## Deferred

Native mobile shells are maintained in a separate private repository.
A signed module index, Windows filesystem isolation for sidecars, and full
re-consent/permission upgrade UX remain deferred. Linux bubblewrap, macOS
sandbox-exec, and Windows Job Object containment exist; see `SECURITY.md` for
the per-platform guarantees.
