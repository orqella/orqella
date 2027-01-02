# Dashboard wire contract

This guide and the `contracts/` directory in the **same Shell Kit archive**
describe the interface. You can implement it without loading the kit.
`conformance/probe/` is a small independent parent, deliberately limited to
the sample module, two machines and a few resources. Run
`node --test conformance/wire.test.mjs` from an extraction with
`ORQELLA_TEST_DAEMON`, `PLAYWRIGHT_MODULE` and `CHROMIUM_PATH` set. It runs
the isolation vectors against the independent parent and the kit.

## Start a privileged document

1. Read `window.OrqellaClient` before starting. Absence means browser 1.
   A present but unsupported version or client is an error. Show recovery
   rather than trying unisolated browser mode. See `kit.d.ts` → `Adapter`
   for callback signatures. There is no requirement to implement the host
   client's private native message transport.
2. Take `orqella_bootstrap` or `orqella_native` out of the fragment before
   any network request. Erase the fragment with `history.replaceState`.
   Do not persist or log it. GET `/__orqella/session` with same-origin
   credentials, no cache and no redirects. Stop at `dashboard:false`.
   Use a privileged session directly. If `reconnect_required`, navigate
   to daemon recovery for the interactive Serve challenge.
3. Otherwise perform **one** POST with `X-Orqella: 1`: local proof in
   `X-Orqella-Bootstrap` to `/__orqella/bootstrap`, native JSON `{code}`
   to `/__orqella/native-session`, or no body to `/__orqella/tailnet-session`
   only when `tailnet` is true. Without a route to authentication, stay
   locked. Re-read the session; a successful exchange does not prove that
   cookies work. The authenticated cookie stays HTTP-only.
4. Fetch `/api/v1/info`. Require current HTTP 1.1, SDK and broker 1.
   Read the frozen `window.OrqellaShell.descriptor` for **this** response,
   not the hub's current selection. Check its inclusive range, `clients`,
   `adapter`, `sdk`, `broker` and `profiles` against the adapter and
   `platform`. Loose development directories can have a null product.
   Inspect `platform.features` for hub calls, `platform.local.features`
   or `nodes.capabilities` for operations on the selected target. Compare
   the returned ID, protocols, document version and requested feature;
   unknown support never licenses a trial write. Recheck after reconnect.
5. Render usable navigation or an actionable error. Signal
   `window.dispatchEvent(new Event("orqella:shell-ready"))`. Do not wait
   for sleeping peers. The daemon offers recovery after a script error or
   ten seconds; late readiness dismisses the offer. Always expose
   `/__orqella/recovery` and `/__orqella/ui/embedded` (official once).
   Keep transport parameters via `documentUrl`. Never synthesize a
   transport ID or choose another tab's binding.

Use `X-Orqella: 1` on all API calls. Send the original session's
`X-Orqella-Session-Revision` when available; it detects a replaced cookie
but does not authenticate. On a transport failure, recheck the session.
When verification fails, pause live content, abort work, hide credentials
and show connection status. A changed or expired session locks the view.
Resume only with the same session revision and fresh machine, installation,
code and grant checks. On loss of a peer pause that peer alone; confirmed
removal or denial closes its content. A replaced installation requires a
reviewed reopen. See [continuity and grant binding](../SHELL.md).

### Identity-bound module inventory

With `targets.inventory.identity`, a host can add `expected_machine=<durable-id>`
to `GET /api/v1/nodes/{node}/modules` and
`GET /api/v1/nodes/{node}/module-access?after=<revision>`. Bind both initial
inventory and every later access/continuity refresh. The hub validates its
local identity or resolves the remote machine through the authenticated live
route, compares the expected ID and rechecks the route before returning data.
Names and cached health are not identity evidence.

Peers advertising `modules.inventory.identity` label inventory and access
revision responses with `X-Orqella-Machine`. The hub requires that header to
match the expectation on the response being consumed, as well as the live
identity lookup. Missing or mismatched evidence returns
`409 destination_unverified`; the host stays paused and never falls back to an
unbound read or the local machine. An unavailable route is not proof that a
module was deleted. This expectation only narrows an already-authorized read;
it does not grant access.

### Identity-bound folder selection

With `fs.dirs.identity`, the trusted host adds `expected_machine=<durable-id>`
to `GET /api/v1/nodes/{node}/fs/dirs?path=...`. The hub verifies the live
destination before reading and checks the actual peer response's
`X-Orqella-Machine`, unchanged route and live lease before returning it.
The peer read retains the required `X-Orqella: 1` marker and authenticated
transport. Successful listings use `Cache-Control: no-store`.
This is a privileged shell read, not a module filesystem API. The host must
check the caller's `fs.pick` grant and return only a path explicitly chosen by
the user. Do not substitute a local picker after remote failure.

### Private module launch entries

`modules.entries.v1` adds `POST /api/v1/views/module/entry` with
`{ target: { node, machine, module }, path }`. A successful response is
`{ code, expires_in_secs: 30 }`. Both the target machine and enabled page
installation are checked. The envelope is bound to its originating session
and the current instance, version and permission revision. It is stored only
in daemon memory.

After Kit's instance chooser, also send
`expected: { instance, grants }` from the checked instance-open result.
Preparation rejects a changed installation or grant set rather than adopting
a new result between the chooser and envelope creation. Keep one
`createInstanceHost` per mounted document; never share its reference map
between board cards or separate windows.

The destination sends `{ target: { node, machine, module }, code }` to
`POST /api/v1/views/module/entry/consume`, receiving `{ path, binding }`, where
`binding` contains `instance`, nullable `resume`, `version`, `grants` and `permissions`
(the permission revision). Compare these fields against the fresh inventory
before mounting; a later retry must keep that same expectation. Consumption
is single-use and rechecks the current target and installation. Another session
cannot consume it. These responses are `no-store`. An expired, changed or
failed launch requires a fresh initiating action, never automatic consumption
retry or fallback to the module root. Module authorization still applies.

The built-in host uses an `orqella_module_launch` fragment, removes it before
session requests, and keeps the returned private path in memory only. Plain
bookmarks open the module root. The source may close after obtaining the link.

### Independent app destinations

`apps.destinations.v1` adds `GET /api/v1/apps/destination` with required
`node`, `mount` and `machine` query fields. The authenticated response supplies
the canonical app payload and `expected: { machine, binding }`. The binding
identifies the destination's current mount configuration without exporting
its upstream address. Remote resolution checks live machine identity and
reads the mount binding from the authenticated peer's
`GET /api/v1/peer/apps/{mount}/destination`.

Pass `expected` through Kit's `authorizeApp`/`presentApp` to
`POST /api/v1/apps/access`. Focus-capable adapters verify the descriptor before
focus or open and bind access to the fresh expected value. Issuance revalidates
the exact machine, host and mount binding. Bound app cookies carry that expectation on every new proxy
request, including WebSocket upgrades. The destination compares it against
the configuration being used before forwarding application headers or data.
The peer-only `X-Orqella-App-Machine` and `X-Orqella-App-Binding` headers are
not forwarded to upstream applications.

For private paths or one-use sign-in handoffs, `POST /api/v1/apps/entry`
accepts `{ node, mount, machine, path?, handoff? }` and returns a 30-second
single-use code. The in-memory envelope belongs to that dashboard session
and records the checked binding. The independent entry consumes it through
`POST /api/v1/apps/entry/consume` with `{ code, node, mount, machine }`.
Consumption does not grant app access: the subsequent launch still rechecks
the bound destination. Never retry consumption or a failed handoff
automatically. A different session cannot consume the envelope.

The built-in host uses an `orqella_launch` fragment for this private code,
erasing it before session requests. It never puts private paths, handoffs or
codes in the persistent destination descriptor or browser storage. A plain
bookmark opens the app root. Closing the launcher after obtaining the link
does not prevent the new view from consuming it. The existing handoff receipt
still proves delivery only, not successful third-party sign-in.

## Client adapter 1

The client installs a frozen `window.OrqellaClient` as a non-writable,
non-configurable property **before** any chooser, recovery, shortcut or
product script runs. The direct browser deliberately supplies no global:
`discoverAdapter()` returns a frozen `{version:1, client:"browser"}`.
Use the same logic in a plain host. Treat an unknown client/version as
incompatible. Don't discover features by invoking them. `kit.d.ts` → `Adapter`
defines arguments and return types; `contracts/protocols.json` inventories
operations and flags. Test each optional function separately.

Desktop and mobile install only in the dashboard's main document at the
expected gateway origin (`/`, `/index.html`, `/__orqella/recovery` or one
`/__orqella/ui/{launch}` segment, after any private transport prefix).
Desktop injects a blocking script before the original scripts; mobile uses
document-start injection with native main-frame and origin checks. Connect
installs in the exact dashboard window registered with its controller. Never
install on an app, module, nested child or static asset. Native authority
comes from the client checking the caller, not a property, query parameter
or frame name. Never give a module the adapter or transport proof.

| Operation | Rules for a host |
| --- | --- |
| `documentUrl(path, appHost?)` | Map same-origin navigation, including recovery and reload. Pass a canonical host only for shared app navigation. `basePath` and opaque `transportId` describe a live Connect binding. Never persist them or switch to another tab's binding. On loss, stop and reconnect. |
| `setFocusTarget(target)` | Optional in public Connect. For the active Focus document only, replace the current tab’s address with a reusable bookmark and return its URL. Accept only `{hub, node, module}` IDs; use the live controller’s verified HTTPS Serve address. Pass `null` to clear. Never use a frame URL as a bookmark. |
| `createFocusShortcut(target, signal?)` | Optional in Desktop. User action in Focus with `{hub, node, module, label, launcher}`. Set `launcher` only if `appLauncher` is true and the user chose the applications menu. Verify the serving hub and identifiers, show a native confirmation, then create a new shortcut without overwriting. Resolve `true` on save, `false` on cancellation. No caller-provided filename, path, executable, URL or command. |
| `registerFrame({frame,kind,origin})` | Register the connected iframe and its exact expected origin before navigation. Dispose the returned registration on failure, replacement or teardown. Never infer a window from DOM IDs. Check both source and origin on every event; e.g. Desktop accepts `orqella:notify` only from a live registered app at its leased origin. |
| `resolveApp`, `openApp` | Resolve only `{mount,node,host}` before requesting app access. See [handoff](#navigation-handoff-and-releases). A browser can resolve a canonical app host directly. Missing native resolution or `appUnavailable` means stop; offer a WebView update for `webview_update`. Without `openApp`, use a registered frame at the resolved origin. With it, await acceptance, retain the signal until disposal and handle Close once. For verified focus-capable adapters, `openApp` receives the exact verified `destination` after a focus miss or a non-root/private launch. |
| `focusApp(destination, signal)` | Optional pre-grant focus for an ordinary root launch when `apps.destinations.v1` is advertised; missing feature rejects `unsupported`. Before focus or open, Kit re-reads `/api/v1/apps/destination` for the payload's exact node, mount and expected machine, validates `node`, `mount`, `host`, `url` and `expected`, and binds access to the fresh expectation. `destination` is exactly `{hub, node, machine, mount, host, binding}` with absolute serving/target machines and a 64 lowercase hex binding. Literal `true` means the existing exact app was focused; `false` means fresh launch. Errors, timeouts and cancellation never grant or fall back. Private paths, non-root templates, handoffs and `duplicate: true` bypass focus. |
| `appWindows` | Optional with `openApp`. The dashboard stays usable. Abort cancels a pending launch; after acceptance it detaches callbacks. Accepted windows or retained native work views belong to the connection session and survive launcher navigation, reload and closure. Explicit close or gateway retirement ends them. |
| `fullscreen(enabled)`, `notify(title,body?)`, `settings()` | Promise of acceptance. Use the initiating view's signal. Exit fullscreen when the owner closes, including a late successful entry. A notification is a title and plain body, never a URL, DOM event or credential. No generic browser equivalent for native settings. |
| `openExternal(url)`, `download(url,filename)` | Synchronous boolean: accepted for delivery, not proof of display or save. For HTTP(S) links require user activation in the source or show the destination host and a fresh Open button. Validate scoped tickets first. Without native download use a browser attachment where supported; Android/iOS require native support. Never return a ticket to the module. |
| `disconnect()`, `switchHub()`, `openConnectionSettings()` | User commands, no return value. Retire pending work on disconnect or hub change. Start a new verified session before restoring views. |
| `dashboardChoice(hub, change?, signal?)` | Optional private app storage for the chooser. After authentication, pass the hub ID from the products response. Read by omitting `change`; save only on explicit user action with `{expected, value}`. Compare and replace atomically or reject. Resolve with the resulting compact JSON string `{"key":"embedded"}` or `{"key":"<installation>","approval":"<uuid>"}`, or `null` for no override. Scope by the native Serve address and hub ID across transports and restarts. Never accept a proxy address as the storage identity. A rejected read disables saving; only clients without this operation use origin storage. A choice cannot authorize a launch. |
| `pagePreference(hub, installation, change?, signal?)` | Optional private native storage for a startup page. As for `dashboardChoice`, read after authentication and compare and replace on explicit edits. Scope by the active Serve address, verified hub ID and the 64-digit lowercase hex `OrqellaShell.installation`. Value: `null` to clear, or compact JSON in this order: `{"node":"local","module":"files","binding":"<64 lowercase hex digits>","kind":"page"}`. The binding compares the installation, source and effective permissions. Recheck against a fresh inventory before opening. Never store paths, handoffs, grants or transport identifiers here. |
| `setPullToRefresh({refreshable,atTop})` | Publish both booleans when navigation, scroll or editing changes. Native refresh is appropriate only when both are true. |
| `setKeepScreenOn`, `setBackgroundKeepAlive` | Request a boolean preference. Read the matching boolean getter; re-read after `orqella-keep-screen-on` or `orqella-background-keep-alive` on the dashboard window. A request does not imply OS authorization. |

Absence means unsupported unless a fallback above applies. Once dispatched,
`false` means declined; throws, rejected promises and deadline expiry are
failures, possibly after an effect. Never retry automatically through a
different path. Keep one outcome per request. Abort on replacement, session
loss or `pagehide`; invalidate leases, dispose registrations and ignore late
results. On `pageshow` verify again. Only an explicit new user action may
retry a failed launch. Keep raw transport exceptions, access codes, private
URLs and tickets out of diagnostics and module events.

## HTTP conventions

- `openapi.json` is the privileged dashboard surface plus passive session
  status. `operations.json` is an audience inventory, **not** a list of
  things to call. A `+` read in the source registry requires the marker.
  `cache` gives the client caching policy; `cacheControl` when present
  describes successful HTTP delivery by representation. `no-cache` requires
  revalidation. Never cache privileged API reads. A snapshot miss is a
  non-cacheable 404, never a fallback to the currently selected tree.
  Use `method`, `path`, `request`, `response`, `scope`, `feature`,
  `precondition`, `limits`, `effect`, `retry` and `cancellation`. No
  automatic retry for mutations, including on network timeout. A probe
  may update the contact cache or last-check time. The first dashboard
  list can seed the default; an initialized empty list remains empty.
- Encode each raw path component **once**. Reject empty, `.` and `..`,
  slashes, backslash, percent, controls and unpaired surrogates. Use query
  serialization for query fields. Never key by a label. Reject duplicate
  JSON keys before model conversion. `x-unique-by` means distinct field
  values within that array; `x-same-keys` requires equal key sets.
  Reject ambiguous machine, installation or module lists; a bare module
  ID is unique only within a target. Dashboard names must also be unique
  after trimming and Unicode lowercase conversion.
- `x-max-utf8-bytes` measures the UTF-8 payload of a string, distinct
  from Unicode character counts. `maxBufferedRequest` is the HTTP
  extractor ceiling in bytes, not a promise that all smaller bodies are
  accepted. Document and layout limits apply to compact serialized JSON.
  Validate aggregate size as well as array lengths. JSON numbers must be
  finite; integer counters and millisecond times must be safe integers.
  `_secs` and `expires_in` are seconds, `_ms` milliseconds. Calendar
  instants are RFC 3339. Pin and recent timestamps use Unix milliseconds.
- Keep dashboard and layout array order, including unknown cards.
- When both machines advertise `dashboards.copy.review`, POST to
  `/api/v1/dashboards/{id}/copy` with the source `revision`, destination
  `node`, `template` flag and `action: "preview"`. Show dropped and omitted
  cards and matches. Send the same fields and `action: {create: {review}}`
  or, only after explicit confirmation, `{replace: {review}}`. Replacement
  retains the previous board and layouts on the destination. A conflict
  needs a new preview. Check an uncertain result on that machine before
  retrying; never fall back to fleet sync.
- With `config.theme.preview`, use `/api/v1/config/theme/draft` for an
  agent job that ends with selection `saved`. Preview CSS from
  `/api/v1/config/theme/preview/{id}` only in an isolated sample. Keep
  confirmation outside the sample. Selection still requires a checked
  write. The earlier `/agent` operation can change the hub after tab closure.
- `last_backup` in hub info is optional and can be null. It records a
  successful read-back on this installation at creation time. Verify the
  actual archive again before restoring it.
- Recents are newest first. Jobs are sorted by descending start time;
  do not infer identity from a tie. Treat other inventories as unordered
  unless specified. Fleet application processes peer groups of up to four,
  then local; match results **by ID**. Missing, unexpected or repeated
  results cannot confirm an action. `ok:true,action:"skipped"` is not
  installation. `accepted` requires follow-up after restart. For partial
  Sync use the original revision and retry receipt, not a fresh broadcast.
- Preserve unknown fields on shared documents. Ignore additive fields in
  ordinary responses. Fail closed for unfamiliar states, enum values or
  higher document versions. Absent optional data means no evidence, not a
  default grant. `null` can clear a pin; `false` explicitly hides a card;
  an omitted `visible` preserves it while `{}` clears the overrides.
  `[redacted]` is not a credential to copy to another executable.
- Validate success representations before use. Errors can be JSON objects,
  JSON strings, plain text or empty. Prefer `X-Orqella-Error`, then JSON
  `code`, then HTTP status. Unknown codes are allowed. The kit retains
  the original body in `HubError.details` except for file errors, whose
  body may contain a ticket. Render messages as text, never markup.
  Read `ok`, `error`, `action`, `conflicts`, `sidecar_error` and individual
  target results even for 200. Never parse human errors for authorization.
  Peer RPC failures expose only the module codes `grant_required`,
  `access_revoked`, `module_changed`, `invalid_request` and `unsupported`.
  A peer cannot sign out the hub session. Recheck the affected target on
  `target_unauthorized`, `target_unavailable`, `target_timeout`,
  `target_failure` or `invalid_target_response` before offering a retry.
  Re-read and reconcile 409/428. A dropped connection after submission
  does not cancel accepted work.
- A no-content response has no JSON. Never assume a conditional GET
  returns 304. Publish a file only after clean EOF and size checks. For a
  requested byte range verify 206, matching start, inclusive end within
  bounds and `Content-Range` total if known. A 200 instead requires
  restarting as a whole file; do not append. Discard partial files on 416,
  interruption or revocation. ZIP exports are full transfers. Do not send
  ticket URLs, full app grants or approval headers to a module.

### Error handling

| Code | Interpretation and next step |
| --- | --- |
| `session_changed`, HTTP 401 | Verify the hub session. Do not submit again. |
| `target_unauthorized` | Peer credentials or route denied. Verify the selected machine; this does not expire the hub session. |
| `target_unavailable`, `target_timeout`, `target_failure` | Machine unreachable, deadline exceeded or remote failure respectively. Pause affected views. Reconcile any write before offering another. |
| `invalid_target_response`, `invalid_response` | Incomplete or malformed upstream or hub data. Do not infer removal or success. |
| `unsupported`, `review_required` | Feature unavailable or a current review is required. Discover support before offering a checked action. |
| `stale_revision`, `stale_digest`, `review_expired` | Re-read the document, recompute the preview or begin a new review. Dashboard conflicts may include `details.revision`; it is not authority to overwrite. |
| `grant_required`, `access_revoked`, `module_changed` | A grant was missing, a lease ended or code changed. Refresh inventory and use the corresponding review or Reopen flow. |

The kit uses `network` and `timeout` for a failed connection to the **hub**
and its client-side deadline. A 502 without a specific code on an older
hub is treated as unavailable. Never guess from the message whether a
job was submitted. An RPC reply with `ok:false` is a failure even on 200.

### Inventory audiences

`Configuration` is the privileged hub summary, not the configuration
file. `ModuleDetail.manifest` is a manifest summary. `Module` is the
privileged inventory, including settings, review revisions, changes,
sidecar and Git state when available. A peer cannot supply the browser
origin label, remote route or hub socket token. Ignore unrecognized
fields. Reject a partial or duplicate inventory as a whole; keep edits
paused until verified. Missing live credentials or review revisions
on an old peer never imply permission to make an unchecked edit.

For a mounted document use only the `context` projection in `protocols.json`.
Do not spread an inventory record into context. Only the caller's settings
belong there. Direct frames use their scoped socket credential; isolated
frames use the broker. Never send grant IDs, installation or resume IDs,
review revisions, peer credentials or the hub configuration. The separate
`modules.list` RPC requires `modules.read` and returns display and surface
metadata, not settings, grant state or credentials.

## Module documents and broker 1

`protocols.json` lists structured-clone message fields by channel, including
transferred ports (`$transfer`). A trailing `?` means optional. An envelope
has a `type` equal to its registry key. The **receiving** side validates
source, scope and lifetime. Reject stale windows, origins, nonces and ports.
Only a finite settings height is accepted without a nonce, from the exact
settings frame, clamped to 200–20,000 CSS pixels. It confers no authority.

| Mode | Frame and expected origin | Resources |
| --- | --- | --- |
| Opaque | `/m/{id}/`, `/overview` or `/settings` under that module; prefix `/n/{node}` for a peer. Sandbox without `allow-same-origin`; event origin `"null"`. | Daemon injects SDK. Static assets use module routes. Direct sockets need a scoped token. |
| Isolated | `/module-bootstrap.html` at the exact partition origin. Add `allow-same-origin` only on that separate origin. | Daemon bridge, service worker and private broker. No socket token in context. |
| Isolated inline | Same partition, sandbox and checks; bootstrap sets `inline:true` when worker control is unavailable. | Bundle allowed assets into the document, or fail visibly. Never fall back to a privileged iframe. |
| Shared Connect | Only a verified adapter 1 `connect` transport. Installed dashboards require `connect-shared-origin` opt-in and a matching passing Connect report for the served generation. Expected origin is the shared origin. | Per-tab routing and virtual hosts. This exception does **not** isolate same-origin scripts. Reconnect on binding loss. |

Use `allow-scripts allow-forms allow-popups` plus the table's origin rule.
For isolated mode use the daemon `browser_origin_id` (`m-` + 16 lowercase
hex digits), `-`, 12 fresh random bytes as lowercase hex and the adapter's
`moduleOriginSuffix`. Keep scheme and port. Allocate a fresh partition
per mount, including simultaneous copies on one machine. Do not derive
the label from an untrusted peer. The hub binds peer labels to machine,
module, version and validated provider policy. In a local browser
`.modules.orqella.localhost` is available for explicit isolation and
non-Safari provider views. Safari normally uses opaque mode. If isolation
is required and no valid partition is available, stop. Only exact HTTPS
providers admitted by the owning manifest may be framed.

1. Generate a fresh nonce on navigation. Set `#__orqella_frame={nonce}`;
   isolated bootstrap also takes `module`, `surface`, `nonce`, optional
   peer `node` and page `path` as query parameters. Validate the source
   window and exact expected origin even when a port is transferred.
2. On isolated `orqella:module-bootstrap` validate module, machine, surface
   and nonce. Fetch the matched hub HTML without redirects. Respond once
   on the supplied port with `orqella:module-document` or `orqella:module-error`.
   Close the port. Accept `orqella:module-broker` on a separate private
   port. Retire the previous binding and all work before accepting a new one.
3. On `orqella:frame-ready`, ignore a repeated `documentId`. Send
   `orqella:init` with a fresh port, targeting the exact origin (`*` only
   for opaque frames). Send `orqella:context` **on the port**, never with
   init. Start handling requests as soon as you send the context. Queued
   calls and synchronous ready callbacks can emit requests before the SDK
   acknowledges it. Expect `orqella:context-ready` when a document ID was supplied;
   earlier protocol 1 SDKs have no receipt. `orqella:ping` can prompt a
   missed announcement. Loading, announcements and context progress share
   one 15-second timer. Allow late readiness. Retry starts a fresh document.
4. `context.node.id` is `local` even on a peer, `nodes` has only that
   node, and optional `module.remote_node` is the hub's route ID. Never
   spread inventory into context. Use `host-methods.json` for dispatch
   and [HOST_API.md](../HOST_API.md) for arguments. For each current
   request, answer once with `{type:"orqella:response",id,ok:true,result}`
   or `{type:"orqella:response",id,ok:false,error}`. Never route by
   `params.module` as caller. Bind RPC to the module's instance and
   original grant IDs. When any required grant disappears or changes ID,
   cancel its prompts and active recording immediately, withhold late results
   and leave unrelated requests alone. A new approval cannot revive a
   previous request. Agent submission and optional viewer launch have
   separate outcomes. An interrupted viewer never justifies another job.
5. Send updates on the same port while identity is unchanged. On pause,
   fail pending calls, suspend host access and close sockets. On verified
   resume send fresh context. On disposal send disconnected, close ports,
   abort pending work, unregister the frame once and ignore late results.
   A focused module can request recovery; the host owns confirmation.
   On Cancel send `orqella:recovery-cancel` and restore frame focus.

The worker registers one client per partition and can request reannouncement
after eviction. Each worker fetch transfers a reply port; `"cancel"` on it
becomes `request.cancel`. Relay only the owning `/m/{id}/` paths and matching
peer prefix, `/assets/module.css`, `/assets/logo.png`, `/assets/themes/`
and `/assets/theme.css` (rewrite to `/assets/themes/current.css` to omit
private overrides). Reject encoded separators, traversal and redirects.
Never forward client cookies, authorization or arbitrary headers. Request
allowlist: Accept, Accept-Language, Content-Type, If-Modified-Since,
If-None-Match, Range. Return only media, cache and range metadata,
nosniff and the daemon provider policy. The worker consumes that policy
before delivering nested HTML. Scope nested pages to the original module.
Unsupported paths yield 403 from the broker. `/api/` on the module origin
is outside the worker relay and is rejected by the daemon with 421.

Allow at most 32 pending HTTP/bundle calls and 32 sockets per broker.
Reuse no live request ID. Body and queued socket budget: 32 MiB. HTTP
uses `ArrayBuffer` or null. WebSockets use only the module's `/ws/` path;
preserve negotiated protocols, message order, text vs base64 binary and
close ordering. Do not report open before upstream acceptance. `error`
may precede close. Close is terminal. Retire the binding on navigation or
disconnection; never reopen a socket or replay a request automatically.

## Device-local module recovery

`modules.recovery.v1` exposes:

- `GET /api/v1/views/recovery` → `{ owner }`, an opaque comparison identity for
  the verified principal on this hub.
- `POST /api/v1/views/module/recovery` with
  `{ target: { node, machine, module }, expected: { instance, grants } }` →
  `{ owner, binding }`. Both values are 64-character lowercase hex comparison
  identities, never credentials. Fresh inventory, actual peer identity and the
  exact installation/grants must match. No draft contents are accepted.
- `POST /api/v1/views/session/end` with `{}` → `{ ok: true }`, ending the
  current cookie session. Clear the owner's local checkpoints before explicit
  sign-out; ordinary expiry must not discard them.

Peer inventory's optional `recovery_id` binds code/installation continuity to
a persisted permission-review epoch. It survives process restart, unlike live
instance/grant IDs and permission-review tokens. Reinstallation, backup restore
and permission review do not inherit the old recovery identity.

Hosts advertise `context.view_state = 1` only when they implement the
`orqella:view-state` window handshake: frame nonce, schema name, positive schema
version and a transferred MessagePort. Check the sending window, origin and
current nonce before accepting it. The separate port carries:

| Direction | Message |
| --- | --- |
| Host → module | `{type:"restore", state:null\|JSON, dirty:boolean, maxBytes:number}` |
| Module → host | `{type:"restored", ok:boolean}` |
| Module → host | `{type:"save", id:integer, state:JSON, dirty:boolean}` |
| Module → host | `{type:"discard", id:integer}` |
| Host → module | `{id:integer, ok:true}` or `{id:integer, error:string}` |
| Host → module | `{type:"error", error:string}` or `{type:"revoked"}` |

Do not accept saves before a successful restoration outcome. Bound storage and
pending writes, report failures and retain the previous saved copy. Revalidate
identity/access before releasing stored contents. A paused, previously verified
document may checkpoint locally, but cannot gain authority or replay RPCs.

Kit `suspend()` pauses existing documents and privileged I/O without scheduling
reconnect work; `resume()` checks the original session before resuming. Use this
pair for history-cache suspension, not `close()` followed by implicit remount.

## First-party module integration inventory

Module IDs are not capabilities. These examples explain which parts a host
implements once and which remain in the module or dashboard.

| Consumer | Public behavior | Outside the host contract |
| --- | --- | --- |
| VM Lab | `loadFrame` for nested HTML, scoped WebSockets and the [nested page rules](../HOST_API.md#nested-html-pages). | The launcher forwards context and calls to its own console and terminal children. The RFB protocol, terminal controls and fallback for older SDKs belong to VM Lab. |
| Terminal | SDK sockets and `orqella:theme-loaded` after stylesheet refresh. | PTY creation, input, clipboard and palette rendering. |
| Files | Backend calls, Range, `media.capability`, scoped sockets and `download.prepare`. | Path browsing, preview format and media-player choice. No dashboard needs Files' private requests. |
| Agent Harness | Standard settings frame, `app.open` with one-use handoff, `agent.prompt` and `conversation.open`. | Agent registry and conversation defaults live in the module. Setup may seed the first installation. The official Agents shortcut embeds that same settings editor. Build configuration is separate. |
| Voice Assistant, Home Assistant, Agent Harness | [Settings height](../HOST_API.md#presentation-events), exact provider origins when declared, the ordinary grant-checked microphone service when requested. | No privileged custom events or ID-specific grant shortcuts. |
| System, Feed and other cards | Same surface, layout, refresh and machine rules as any card. All pages may report scroll and focus through the SDK. | Card grouping, icon tint, labels, pinned shortcuts, recommendations and onboarding prompts are presentation. |

The bridge's module URL, protocol and host hints describe a nested document
whose browser URL may be `about:srcdoc`. They are not dashboard globals.
Do not recognize product-specific `postMessage` calls in the dashboard.
The only app notification extension is the registered client operation
above. Add a reusable, documented hook with its grant checks before exposing
any new cross-module action.

## Navigation, handoff and releases

`contracts/protocols.json` → `gateways` describes transport-owned routes.
The Desktop gateway serves its own private adapter endpoints. Its shim
address and native header are credentials: neither is a shell API. Connect
maps its shell prefix to the hub root and removes the three private routing
parameters before forwarding. The daemon maps a dedicated application host
to its local or peer mount, preserving the app's path and query. Do not
construct those proxy paths or handle private gateway credentials yourself.

`/?module=ID` requests the enabled **local** page. Consume the parameter
once. A deliberate machine change opens only the same enabled module ID
at its root or Home. Never carry paths between machines or guess by name.
Store only node and module IDs for private return navigation. Never
persist the private route, pairing code or handoff. Follow
[checked navigation and app access](../SHELL.md#checked-module-navigation).
For native handoff, require `verifiedHandoff`, wait for the matching
document load, call `confirmHandoff()` once and require true before advancing.
The combined deadline is 15 seconds. The daemon follows the exact route
through same-origin redirects and requires a successful body through EOF
(not 204–206). Delivery is not login acceptance. On failure close, discard
the link and retry from the originating module.

For module lifecycle operations use `Lifecycle` → `ChangePlan` → an
explicit confirmation of the same plan and target. Require fresh consent
on a changed plan or signer. A release-only Git decision is not durable
trust. For shells, distinguish package digest plus registry revision from
publisher review digest. See [bundle and trust rules](../SHELL.md#schema-2-contract).

Serve `index.json` (`feed.schema.json`) under an approved HTTPS directory.
List at most 100 distinct SemVer versions. Stable versions without build
metadata are considered newest first. Each `shell-v{version}/` directory
or matching GitHub release supplies `ORQELLA_SHELL_V2.json`
(`bundle.schema.json`), its `.minisig`, `orqella-shell-{version}.tar.gz`
and its `.sha256`. Daemon releases instead sign `ORQELLA_UPDATE.json`
(`update.schema.json`), including the exact archive name and lower-case
SHA-256. Verify the original signed bytes, trusted key and trusted comment
word `version:{version}` before using the metadata. Validate inventory and
bindings as well as schema. Never switch key, product or source implicitly.
Check → review exact target release → apply → reconcile. Rollback is an
explicit separate decision, not a retry path.
