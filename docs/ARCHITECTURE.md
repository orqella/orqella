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

`GET /` delivers a static locked shell; it never mints credentials. The shell
checks `GET /__orqella/session` before booting. Local users run `orqella open`
to exchange a fragment at `POST /__orqella/bootstrap`. Paired native clients
can exchange a one-time code at `/__orqella/native-session`. The Serve path
uses `/__orqella/tailnet-session` without a prior cookie. Only after session
status confirms full authorization does the shell load `/api/v1/info`, shared
state and module inventory. Expiry or a daemon restart requires fresh proof.
The CLI, trusted local socket, pairing exchanges and peer requests keep
their independent authentication paths. `/healthz` remains public.

The top-level host rewrite maps an app host to `/p/<mount>/...` or `/n/<node>/p/<mount>/...` before Axum routing. This gives full apps a distinct browser origin instead of sharing the shell origin.

## Shell bundles

The dashboard shell is a static browser application. It is compiled into the
daemon from the `web/` git submodule ([`orqella-shell`](https://github.com/orqella/orqella-shell))
as a pinned fallback, and it can also be installed as a signed, versioned
bundle at runtime:

```text
<data>/shell/
├── current.json                     # {"version": "0.2.0"}
├── update-status.json               # last remote check
└── bundles/<version>/
    ├── manifest.json
    └── web/                         # index.html, app.js, js/, css, themes
```

Resolution order, evaluated per request so a CLI-installed bundle is picked up
without a restart:

1. `ORQELLA_WEB_DIR` or `[server] web_dir` (development / hotfix directory).
2. The bundle named by `current.json`, if its manifest is compatible.
3. The embedded copy pinned at build time.

The daemon always serves the shell from its own origin. Bundles never change
the browser origin, cookies, CSP, module broker, downloads, or app framing.

### Version contract

`GET /api/v1/info` reports `api` (`current`/`min`), `shell`
(`version`/`source`/`api_min`/`api_max`/`bundled_version`/`compatible`),
`sdk_protocol`, `broker_protocol`, `dashboard_document`, and `config_version`.
`GET /healthz` also reports `api_version`, `shell_version`, and `shell_source`.
A bundle declares `api_min`/`api_max`; an incompatible bundle is refused and the
daemon keeps serving the embedded shell.

`/api/v1` is additive-only within a major. Breaking changes go to a new major
served alongside the old one during transition. The shell also refuses to run
when the daemon's API major falls outside its own declared range.

### Distribution

`orqella shell status|check|update|install <path>` manages bundles locally.
`GET/POST /api/v1/shell/{status,peer-status,check,apply,apply/{node}}` exposes
the same operations to the shell and to peers; the fleet path fans out over
`/api/v1/peer/shell/{status,apply}`. Background checking is controlled by
`[shell] auto_check` (default on); `[shell] auto_apply` is off by default
because the shell runs with the privileged session.

A remote bundle must be minisign-signed (`[shell] public_key`, falling back to
`[update] public_key`) and its archive checksum and `tree_sha256` are both
verified before activation. See [`SHELL.md`](SHELL.md).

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
root service worker can proxy their assets, APIs, SSE, and WebSockets. The
public page keeps no Tailscale node state, IPN, or auth key.

The hub checks the published Serve host and verifies the last forwarded IP
with `tailscale whois`. An authorized node and matching nonempty Serve login
are required. With `[tailnet] browser_control` on (the default), the Serve
ACL grants verified users full access. A nonempty `browser_users` restricts
this to the listed logins, with no owner exception. Native clients use isolated
`*.orqella.localhost` app origins and the same tailnet transport. The public
browser gateway loads forwarded apps on the gateway origin and maps their
document, assets, APIs, navigations, and WebSockets to the hub app host.

## Release updates

Installed daemons update from GitHub Releases, not from a git checkout. The
updater queries `[update] repository` for the newest published stable
`v<version>` release, selects the archive for the host platform, and verifies
the matching `SHA256SUMS.txt` entry. When a public key is configured it also
verifies a signed `ORQELLA_UPDATE.json` manifest. It replaces the running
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
  the original target and edit base. An edit must still match the installed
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
  job can return to review with `action: "validate"` and `id`. Bulk history
  cleanup skips pending reviews; explicit deletion discards the workshop.

The existing `/build` start route remains automatic. Older daemons can ignore
unknown fields, so clients must never retry a review request on that route.
Job `progress` includes the phase, agent, review choice, module name, issue code
and optional change counts. An installed job can still fail during backend
startup; use `installed` to distinguish it from a recoverable workshop.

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

Tailscale is the transport for reaching another Orqella daemon. The daemon
detects the local Tailscale node, publishes its Serve endpoint, and stores paired
peer routes with Tailscale node ids and Serve URLs. When `[tailnet] fleet` is
on, it also probes every online tailnet peer on the Serve port through
`/api/v1/peer/info` and merges the hubs that answer into the machine list. The
fleet cache is what makes a new tailnet machine appear without an Orqella
pairing. `peers::probe` checks each machine through the same endpoint; the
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
- Remote app host HTML proxy.
- Remote module pages, assets, RPC, and WebSocket bridges.

## Deferred

Native mobile shells are maintained in a separate private repository.
A signed module index, Windows filesystem isolation for sidecars, and full
re-consent/permission upgrade UX remain deferred. Linux bubblewrap, macOS
sandbox-exec, and Windows Job Object containment exist; see `SECURITY.md` for
the per-platform guarantees.
