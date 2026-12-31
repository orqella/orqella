# Standalone browser module destination host — implementation contract

**Status:** bounded local implementation for parent review. Core Kit's narrow
scoped CAS method and declarations are implemented in
`shell-kit/kit.js`/`shell-kit/kit.d.ts` (Shell Kit `0.1.12` development
version) with focused conformance tests, and the companion Website
connection-host destination, builder, tests and docs are implemented in its
separate worktree. This remains an isolated preview with no public launch
point, production deployment or signed release.
**Scope:** first slice is one **local module page** opened from a saved browser
approval on the dedicated trusted connection origin, with module content on an
isolated work origin. Boards, forwarded apps, multi-machine module groups and
public deployment remain later work.
**Inputs:** D003–D006/D005, Website
`connection-host/{connection-worker,device,approval-store,approval-owner,document-channel,document-transport}.js`,
`scripts/build_connection.py`, and Core
`src/http/app_access/pages.rs`, `web-client/module-{bootstrap,sw,bridge}.js`,
`shell-kit/{kit,origins,surfaces,broker,checkpoints,recovery-store}.js`,
`surface-host/recovery.js`.

## 1. Outcome and non-goals

A remembered local module approval can be bookmarked on the trusted connection
origin and reopened after closing Home and the launcher, without a Home session:

1. The browser loads the trusted destination document from the dedicated
   connection origin.
2. The existing SharedWorker connection owner loads the remembered device and
   renews the saved approval's short-lived scoped grant; no Home cookie or
   Home-session creation is required.
3. The trusted host receives one document-bound transport port, mounts the
   local module through Core Kit and the isolated module work origin, and wires
   module view-state checkpoints to Core Kit's authoritative recovery store.
4. Closing, reloading or duplicating the destination preserves the module's
   drafts in independent writable roots. Ordinary renewal preserves the
   mounted document only after fresh identity/compatibility checks; explicit
   Forget revokes the exact approval scope and clears its checkpoints.

Not in this first slice:

- No board card view, forwarded-app view, multi-machine module group or session
  tab switcher.
- No Home dashboard, shell product launcher, module settings page, file picker,
  download handler, `app.open`/`modules.open` navigation or approval creation
  from the destination host. Only the module page surface is mounted.
- No new network service, dependency, vendor selection, archive/version/sign
  change or production DNS/TLS/deployment. Tests use disposable trusted and
  work origins supplied by the build/test environment.
- No fallback when `SharedWorker` or `navigator.locks` is unavailable. The
  destination route fails closed with a visible explanation, matching the
  existing connection preview.

## 2. Current assets and contracts being reused

### Website connection owner (trusted origin)

- `connection-host/device-store.js` stores the remembered device in IndexedDB
  `orqella-browser-device-v1`; whole-browser Forget uses a two-phase
  `forget`/`forget-pending` marker plus persisted origin-purge token.
- `connection-host/approval-store.js` stores destination approvals in the same
  database (`version` 2, bounded records/tombstone/legacy provenance). Each
  active record has `action`, `hub {machine,node,origin,installation}`,
  `destination {kind,id}`, `label`, `credential`, `receipt`, `createdAt`.
  `list()` exposes presentation fields and phases (`remembered`,
  `unconfirmed`, `forget-pending`).
- `connection-host/approval-owner.js` verifies the saved hub through
  `hub-access.js`, renews on `/__orqella/approvals/v1/renew`, redeems a fresh
  grant through `openScope`, and owns `openView(action, slot)`, renewal
  coalescing, revocation reconciliation and exact-scope Forget with Core
  `recovery-store` (`beginPurge`/`purgeScope`).
- `connection-host/connection-worker.js` owns the single origin-wide device
  worker. Its port accepts `approvals:list|hub|review|commit|check|forget` and
  `view:open` with an action UUID and one transferred `MessagePort`. The worker
  generates the slot and never sends credentials, cookies, grant codes or
  network node state to the document.
- `connection-host/document-channel.js` binds that port to one action/slot,
  owns generation and document-lease timers, renews through the worker and
  retires in-flight operations on renewal/close. `document-transport.js`
  exposes `fetch`, `socket`, `renew`, `close`, `ready`, slot and state
  callbacks to the trusted top-level document. Existing contract: ordinary
  renewal/close preserves checkpoints; failed renewal reports `unavailable` and
  allows explicit retry without replay; lease expiry/worker loss closes the port.
- Website build (`scripts/build_connection.py`) already pins Core
  `shell-kit/recovery-store.js` by SHA-256 and includes it in the trusted
  connection output and offline startup inventory. It currently has no module
  destination route or isolated work-origin output.

### Core scoped page APIs

For a remembered local module approval, `renewed_local` in
`src/http/app_access/pages.rs` constructs a `Scope::View` page with the same
`AccessLease::Scoped` receipt/scope and restricted grants. The scoped page
already supports:

- `GET /__orqella/session` → `{privileged:true,dashboard:true,session_revision}`.
- `GET /api/v1/info` → config machine ID, page `{module,node:"local"}`, theme.
- `GET /api/v1/nodes/local/modules` → at most the authorized module entry for
  `Scope::View`, or `[]` after mismatch; `createSession.target("local").modules()`
  already validates the inventory shape.
- `GET /api/v1/views/recovery` and `POST /api/v1/views/module/recovery` →
  owner/binding/purgeScope metadata after fresh instance/grant validation;
  Home/native pages receive owner/binding without scope.
- Module page/assets under `/m/{module}/...`, permission-checked RPC
  `/api/v1/nodes/local/modules/{module}/rpc`, module access watch and module
  `ws` routes; cookies are stripped before forwarding module assets.
- The module page grants a single reviewed module and its grants; they never
  authenticate Home, another module or arbitrary paths.

### Core browser module runtime

- `shell-kit/origins.js` builds isolated per-module origins from the daemon's
  `module.browser_origin_id` (`m-` + 16 lowercase hex), a fresh 24-hex partition
  per document/node, and the adapter's `moduleOriginSuffix`. It requires
  `adapter.requireIsolation === true` for this host. `frameSrc` points at
  `/module-bootstrap.html` on that work origin with module/surface/nonce/path
  query and `#__orqella_frame=nonce` hash.
- `shell-kit/kit.js` `createSession` owns scoped request headers/session
  revision, inventory/permission watches and pause/resume. `target(id).modules()`
  is the checked inventory reader.
- `shell-kit/surfaces.js` `mount` mounts the module iframe, constructs the
  private SDK port (`orqella:init`/`orqella:context`) and creates
  `createModuleBroker` with the supplied transport. `observeModule` emits
  paused/resumed/replaced/unavailable based on permission/inventory watchers;
  `openModuleChannel` validates frame-ready source/origin/nonce and proxies
  requests/RPC/nested reads; module context includes `view_state` only when
  asked.
- `shell-kit/broker.js` owns broker 1:
  `orqella:module-bootstrap` delivers module HTML (or inline bundle),
  `orqella:module-broker` relays `http.request`/`bundle.request`/`ws.*` through
  the supplied transport, filters module/machine paths and headers, bounds
  bodies/sockets and forwards no shell cookies.
- `surface-host/recovery.js` implements module `orqella.viewState` checkpoint
  handling over the authoritative Core recovery store. It supports optional
  verified `purgeScope` with explicit `requirePurgeScope`, stable
  owner/origin/scope epoch checks, independent per-document roots, saved-copy
  recovery and exact-scope retirement. `mountRecoverable` binds a recovery
  record to `mount`.
- `web-client/module-bootstrap.{html,js}`, `module-sw.js` and
  `module-bridge.js` are the existing work-origin bootstrap assets. The
  bootstrap registers the root work-origin service worker (or inline-bundles
  when worker control is unavailable), asks its parent for the module HTML,
  writes it into the work origin, and runs `module-bridge.js`. The service
  worker relays only module-path requests through the page bridge; module HTML
  and assets never execute on the connection origin.

## 3. Exact origin, asset and message ownership

### Trusted connection origin (only origin with credentials/checkpoints)

The existing dedicated connection origin serves all trusted assets and owns
all durable state:

- Connection preview UI/worker/store/approval files and device network WASM.
- Pinned Core trusted runtime assets copied byte-identically from Core by the
  builder: `kit.js`, `origins.js`, `surfaces.js`, `broker.js`, `recording.js`,
  `destinations.js`, `recovery-store.js`, and
  `surface-host/recovery.js` (copied as a host-runtime asset, never as module
  HTML). This is the complete **static import closure** for the destination
  host: `recovery.js` imports `surfaces.js` and `recovery-store.js`;
  `surfaces.js` imports `kit.js`, `origins.js`, `broker.js` and `recording.js`
  (plus re-exports `broker.js`/`recording.js`); `broker.js` and `origins.js`
  import `origins.js`/`kit.js`; `kit.js`, `recording.js`, `destinations.js` and
  `recovery-store.js` have no local imports. `checkpoints.js` is not in this
  host closure (the module host uses `surface-host/recovery.js`, which opens
  `recovery-store.js` directly); do not ship it as an unexplained dependency.
  The builder must walk and verify every static/dynamic import in the copied
  closure and fail if any target is absent; tests assert the complete closure
  and exact SHA-256 pins. No hand-edited copy.
- New trusted destination shell: `destination.html` and `destination.js`
  (plus existing `host.css`/small destination styles if needed). Its CSP uses
  `default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self';
  frame-src <exact configured work-origin pattern>; worker-src 'self';
  base-uri 'none'; form-action 'none'; object-src 'none'` (no inline scripts,
  no arbitrary origins). It imports only same-origin trusted assets.
- Existing `offline-worker.js` caches only this trusted startup inventory under
  the exact build version; adding destination/trusted Core host files updates
  that verified inventory. It never caches module HTML, module assets,
  approval state or responses.

The trusted destination document owns the only connection-worker port,
`document-transport`, Core `createSession`, module broker parent endpoint,
SDK channel parent endpoint, recovery store access, canonical action parsing
and Forget UI. `purgeScope`, owner/binding digests, approval action/credentials,
cookies and network state stay in this origin. Module context never includes
`purgeScope`.

### Isolated module work origin (no credentials or durable app state)

The work origin is served separately from the connection origin, on a distinct
hostname/suffix configured for the build (for tests a disposable loopback
wildcard such as `.modules.localhost`; production DNS/TLS is explicitly
unapproved). The build emits a second asset directory containing **only** the
exact pinned Core work-bootstrap files:

- `module-bootstrap.html`
- `module-bootstrap.js`
- `module-sw.js`
- `module-bridge.js`

The work origin must not serve connection-host files, Core `recovery-store.js`,
`checkpoints.js`, `kit.js`, `surfaces.js`, approval UI or any module HTML/API
directly. It must not share storage with the connection origin. Its bootstrap
response uses the existing module-origin CSP/headers policy. For this **preview
slice limitation** (not a permanent product decision), modules declaring
non-empty `frame_origins` are rejected before mount with a visible unsupported
message rather than weakening CSP; no public feature advertisement/capability
is added until a broader work-origin provider-policy path is designed and
accepted. The service worker is registered at the module-origin root with
scope `/`, exactly as existing `module-bootstrap.js` already does; it holds no
credentials and relays only `/m/...` and the existing public shared asset
allowlist (`/assets/theme.css`, `/assets/module.css`, `/assets/logo.png`,
`/assets/themes/...`).

The work bootstrap does **not** fetch `/assets/sdk.js` as a fifth static asset:
`src/http/module_pages.rs::serve_module_file` injects
`include_str!("../assets/sdk.js")` inline as a `<script>` before module scripts
(for local and proxied/peer HTML via `inject_hub_sdk`), and
`shell-kit/broker.js` returns that HTML to `module-bootstrap.js`, which writes
it into the work-origin document. `module-bootstrap.js` only imports
`/module-bootstrap.js`, registers `/module-sw.js`, injects
`/module-bridge.js`, and talks to the parent through the bootstrap/broker
ports; `module-sw.js` and `module-bridge.js` have no local static imports.
The four work assets are therefore a complete, source-traced closure. Shared
themes/module CSS/logo remain broker-relayed module assets (public theme only,
never private overrides), not trusted-host scripts.

### Message/data flow

```text
trusted destination document
  ├─ SharedWorker port ── approvals:list / view:open {action, port}
  │                         └─ connection worker owns device + approval + grant
  │                              └─ document-channel/document-transport
  │                                   └─ hub scoped page (HTTP/SSE/WS only)
  ├─ Core createSession(transport wrapper -> document-transport)
  ├─ Core mount + broker parent
  │     ├─ SDK private MessagePort <-> module iframe SDK
  │     └─ broker private MessagePort <-> work-origin module-bridge.js
  │            └─ module-sw.js <-> bridge <-> broker <-> document-transport
  └─ Core recovery-store/checkpoints (trusted-origin IndexedDB only)

work-origin module document
  ├─ receives module HTML/assets/HTTP/WS only through parent broker
  ├─ service worker only relays module paths to parent bridge port
  └─ cannot open the connection store, SharedWorker port or approval metadata
```

Trusted host validates `event.source` and exact work-origin URL for every
`orqella:module-bootstrap`, `orqella:module-broker`, `orqella:frame-ready` and
SDK message using existing `surfaces.js`/`broker.js` checks; it never accepts
a origin, module path or target supplied by the module. The broker rejects
`/api`, `/v1`, `/p`, other modules and cross-origin/proxy destinations before
calling `document-transport`. Work-origin service worker and module HTML never
receive the connection-worker port.

## 4. Canonical bookmark route and cold-start sequence

### Canonical URL

The trusted route is:

```text
https://<configured connection origin>/destination.html?action=<approval action UUID>
```

Rules:

- Exactly one `action` query parameter containing a canonical non-nil lowercase
  UUID; reject missing, duplicate, extra query keys, fragments, paths, module
  IDs, hub URLs, inner module paths, handoff data, view/recovery roots or
  credentials.
- The action is the opaque local approval inventory key already generated by
  Website `approval-store.js`; it is not a credential and does not grant access.
  The worker binds the opened document port to this action in its closure.
- The URL is stable across reload/renewal and contains no private module inner
  path, handoff URL or checkpoint data. In-memory same-module navigation
  changes only the runtime iframe/SDK route, never this bookmark.
- The host may expose an **Open another view** anchor to the exact same
  canonical URL (`target="_blank" rel="noopener noreferrer"`) once the first
  view is verified; each tab gets an independent worker slot/checkpoint root.
  It never copies the current inner module path into the link.
- No public website navigation or capability advertisement adds this route in
  the first slice; it is available only in the dedicated connection build and
  internal/disposable acceptance. A missing/invalid/forgotten action renders a
  non-secret unavailable screen and never mounts module content.

### Startup validation and mount

1. **Host guard.** Trusted document requires `window.top === window`,
   `location.origin === connectionOrigin`, a configured valid module work-origin
   suffix, `SharedWorker` and `navigator.locks`. Failure is terminal for this
   document; no fetch/iframe/opaque fallback. It registers no service worker on
   the connection origin beyond the existing offline worker flow.
2. **Worker + action check.** Open the same-origin connection SharedWorker.
   Request `approvals:list` and locate the exact action. Reject absent/forgotten
   or `unconfirmed` records, non-`module` destinations and non-remembered
   phase. A `forget-pending` record shows the retryable Forget screen without
   opening a port or module.
3. **Fresh scoped view.** Transfer one `MessagePort` with `view:open {action}`.
   The worker reads the approval record in its existing device/epoch
   transaction, verifies the saved hub identity (`verifyHub`), obtains a fresh
   renewal grant and redeems it once into a new slot/cookie jar. It returns
   `{type:"ready", generation, slot}` through `document-channel` only after
   redemption. Create `createDocumentTransport(port)` and wait for `ready`.
   No Home session, Home cookie, approval credential or grant code is sent to
   the destination document; the document only gets bounded transport methods.
4. **Scoped session identity.** Create a Core `createSession` with
   `scopedApproval: true` (explicit opt-in), the trusted browser adapter
   (`client:"browser"`, `requireIsolation:true`, `moduleOriginSuffix` from build
   config) and transport wrapper calling the current document transport.
   `connect()` calls scoped `/__orqella/session`, gets a session revision and
   `/api/v1/info`; validate `info.config.machine_id` equals the saved approval
   hub machine, `info.page.node === "local"` and `info.page.module` equals the
   saved action's module destination ID. Fetch
   `hub.target("local").modules()` and require exactly one enabled
   `has_page` module with that ID, a valid `m-[a-f0-9]{16}` `browser_origin_id`
   and no unsupported initial-slice surface features. No bookmark field is
   trusted for these values.
5. **Recovery identity and mount.** Construct the canonical module destination
   descriptor from the verified server values (`hub=machine_id, node="local",
   machine=machine_id, module=id`) for `surface-host/recovery.js` identity.
   Create recovery with `requirePurgeScope: true, notify`; verify the returned
   `purgeScope` (shape, destination match, hub installation/machine match) and
   `owner`/`binding` before mount; reject missing/malformed/changed scope while
   preserving existing rows. Establish the scoped session's fixed initial
   approval identity once while still on this initial authorized connection:
   `hub.establishScopedApproval({ scope: purgeScope })`. This method is
   one-time, requires the create-time `scopedApproval: true` opt-in and cannot
   be changed later; without it `adoptScopedRevision` rejects. Mount the local
   module with Core `mountRecoverable`/`mount` (`surface:"page"`,
   `standalone:true`, `viewState:true`, transport wrapper, minimal handlers) and
   create the module work-origin frame with the existing nonce/partition
   policy. No module frame is attached before identity and scope validation
   succeeds.
6. **Module broker/checkpoints.** `mount` uses the same `document-transport`
   for initial HTML, assets, HTTP and sockets through `createModuleBroker`.
   The work-origin bootstrap asks the parent for module HTML; broker fetches
   `/m/{module}/...` through the scoped page, not the hub's Home origin. The
   SDK `orqella.viewState` private port is bound by `mountRecoverable` to the
   Core recovery store; checkpoint records include exact verified
   `purgeScope`, and `open`/`save`/`saved`/`restore` use the authoritative
   epoch/fence rules. The recovery root is generated fresh in this document's
   `history.state`; no root is in the canonical URL or sent to the work origin.
7. **Minimal host services.** Initial handler set is limited to
   `external.open` (existing trusted dialog/openExternal), `shell.fullscreen`
   (`createFullscreen`), `module.open` same-module in-memory path navigation
   (never URL/bookmark modification; only when module `has_page`) and
   microphone/recording capabilities exposed by Core Kit. Unsupported
   Home-only methods (`app.open`, `modules.open`, file picker, download,
   instance navigation) fail through normal handler/permission errors; no
   Home API is proxied. Module context is exactly Core's projected single-module
   context; no Home session revision or arbitrary host data.
8. **Status/error UI.** Show only non-secret protocol state: opening,
   connecting, paused/reconnecting, unavailable/changed/forgotten,
   fullscreen/open-link dialog, explicit Reopen/Retry and Forget controls.
   Private module content is removed from the DOM on explicit Forget/terminal
   revocation; connection loss leaves the retained module document intact and
   paused for copying/revalidation. No request body, socket send or draft
   submission is replayed after any close/renewal/error.

## 5. Independent roots and duplicate views

- Every top-level destination document calls `createRecovery` once, creating a
  new random opaque `orqellaView` root and retaining only opaque ancestry IDs
  from its own browser history (`orqellaRecoverySources`). Reload/new bookmark
  opens a new root; browser-tab duplication follows existing ancestry/Web Locks
  rules and forks a writable root. No root is placed in the canonical bookmark
  or work origin.
- Opening the canonical URL twice (or Open another view) transfers two worker
  ports/actions; `bindDocumentView` generates independent slots and cookie
  jars. Save/discard/restore in one document cannot overwrite the other's
  writable slot; both scopes share the same exact approval `purgeScope` so
  explicit Forget/observed revocation retires both, while ordinary close or
  renewal of one preserves the other.
- Slot-only explicit discard removes only that document's checkpoint and never
  creates a scope fence. Closing a tab/port preserves checkpoints. Ordinary
  reload restores compatible state after fresh session/recovery validation;
  incompatible schema/identity retains the saved copy.

## 6. Renewal compatibility, suspension and reattachment

### Ordinary renewal of the same live document

The existing `document-transport` port/slot must stay usable across renewals;
do not reload the module document for ordinary renewal. The worker already:
- pauses and increments generation, retires pending I/O/sockets;
- renews the saved approval through a fresh server grant and redeems it into
  the same scoped handle/slot/cookie jar (same approval scope, new page lease);
- emits `ready` after redemption, or `unavailable` on a failed renewal;
- never retries a write, socket send or application handoff.

The trusted destination host must coordinate this with Core Kit's session and
mounted module:

1. **Pause without destroying.** Before/on transport `paused` (and before
   requesting renewal), call `hub.suspend()`. The existing Kit watches pause,
   surface `observeModule` emits paused, and the current module DOM/checkpoint
   remain mounted/visible. On `unavailable`, keep the same suspended document
   and show Retry; explicit retry calls `transport.renew()` on the same port.
   No automatic reload/remount or write replay.
2. **Host-owned verified wrapper and paused generation.** The host owns a
   mutable transport gate around `documentTransport`. It records the exact
   `documentTransport.ready` generation and `onState` generation on every
   `paused`/`ready`/`unavailable` transition. All module, broker and ordinary
   host `fetch`/`socket` calls remain blocked while suspended and until CAS
   succeeds. For a CAS attempt the host points the Kit session's dynamic
   transport wrapper at the candidate document transport/generation; Kit's
   internal verification and read-only callback probes use that candidate
   transport, while Kit's suspended state rejects ordinary session/module I/O.
   The host never replaces/mutates Kit's active revision directly. On failed CAS
   it disables the session transport too and retires the candidate; a retry
   must route a fresh candidate. Transport `ready` alone never resumes
   Kit/session or the module. The host obtains the current session revision and
   pause generation from the suspended Kit session and makes all fresh probes
   against the candidate generation with an isolated header helper (never
   mutating Kit's active revision):
   - `GET /__orqella/session` must return `privileged:true`, `dashboard:true`
     and one canonical 64-hex candidate `session_revision`; reject
     `reconnect_required`/anything else.
   - `GET /api/v1/info` with the candidate revision must return the same saved
     hub machine, module ID, local node, API/SDK/broker protocol and supported
     theme; module/app version and `page` surface must match.
   - `GET /api/v1/nodes/local/modules` with the candidate revision must return
     the same exact enabled module with compatible installation/document
     identity: same ID, version, `instance_id`/supported continuity,
     `browser_origin_id`, `frame_origins` policy, granted permissions/grant IDs
     and `has_page`.
   - `GET /api/v1/views/recovery` and `POST /api/v1/views/module/recovery`
     with the candidate revision must return the same exact owner, binding and
     `purgeScope` as the opened document/slot (the remembered approval recovery
     scope must not change).
3. **Narrow compare-and-adopt, not a broad boolean.** Core Kit adds one
   explicit CAS operation described in section 8:
   `hub.adoptScopedRevision({ expectedRevision, revision, pauseGeneration,
   approvalScope, validate })`. It requires the session to be explicitly
   suspended in `reconnecting`, `expectedRevision` to equal the session's old
   revision, the supplied `revision` to match a freshly verified privileged
   `/__orqella/session` response, and `pauseGeneration` to match the current
   paused generation. Kit runs the caller-supplied fresh `validate({ signal,
   revision, pauseGeneration, approvalScope, request })` callback while
   requests remain blocked; the host callback performs the fresh probes above
   and returns `true` only for exact compatible identity/scope. After the
   callback settles, Kit rechecks closed/state/suspension/pause-generation/old
   revision (and aborts on any intervening suspend/resume/close); a stale async
   validation can never adopt or resume. Only a successful CAS sets the new
   revision and atomically resumes watches/module with the same DOM/drafts; no
   request/socket is replayed. Default `createSession`/`resume()` semantics
   remain unchanged: a differing revision still locks as `session_changed`
   unless this explicit CAS succeeds.
4. **Changed/incompatible result.** If any identity, module/document binding,
   owner/binding/purgeScope, protocol check or CAS precondition fails, do
   **not** give the new authority to the mounted document. Set the host
   transport gate blocked, keep the old DOM mounted, visible and suspended so
   unsaved work can be copied, and show “This app changed. Copy unsaved work
   before reopening.” All module SDK requests, RPC, broker HTTP/WS and socket
   sends remain prohibited on this retained DOM. Only an explicit Reopen
   disposes the old document and opens a fresh slot/document after fresh
   approval/identity validation (new root; checkpoints restore only if schema
   and exact recovery identity match). A revoked/forgotten approval instead
   follows section 7 and conceals/clears the DOM and scope.
5. **Scheduling and visibility.** The host renews conservatively before the
   scoped page lease deadline (Core client lease is 300s with a 30s redemption
   window; use a host timer well before that, e.g. 120–180 seconds after each
   successful ready, and recheck on `visibilitychange`/`pageshow`). A hidden or
   throttled page that misses the deadline keeps the document and checkpoints;
   it does not replay writes. On return, if the port is still open, call
   `transport.renew()` and follow the same validation. If the port has closed
   from lease expiry/worker loss, use the explicit reattachment path below.

### Explicit reattachment after lease expiry or worker loss

`document-channel.js` lease expiry or worker replacement closes the document
port; checkpoint storage and the mounted DOM are not destroyed. The host uses
a mutable transport wrapper passed to Kit/broker/session:

```text
currentFetch/currentSocket -> active createDocumentTransport
```

On a closed port that was not caused by Forget/terminal revocation, show a
paused/reconnect state and offer **Reattach** (no automatic network loop). On
explicit reattach: request `approvals:list` (must still be remembered/module
and not forget-pending), call `view:open` with the same action to get a new
slot/port, wait for `ready`, keep module/broker/ordinary gates blocked while
pointing the Kit session transport at the new candidate transport/generation
and running the same fresh session/module/recovery checks through CAS. Only
after successful `adoptScopedRevision` keep the candidate active and resume;
on failure disable all gates and retain the old DOM copyable. Same compatible
identity resumes the existing DOM; changed identity requires explicit Reopen.
Old port I/O remains retired; no HTTP mutation/socket send is replayed. Lease
expiry is never interpreted as sign-out/Forget.

### Crash, BFCache and suspension

- A renderer crash/reload starts a fresh top-level document/root and fresh
  worker slot; existing checkpoints restore only after the full fresh
  session/module/recovery validation above. No HTTP mutation, socket send or
  draft submission is replayed.
- `pagehide` with `event.persisted` (BFCache) suspends the Kit session, pauses
  the transport gate and stops the renewal timer without discarding the DOM or
  checkpoints. `pageshow` never resumes from cached state alone: it verifies
  whether the port/generation is still live, calls explicit renewal/reattach
  when needed, runs the same CAS validation and resumes only on exact
  compatibility. If changed, the retained DOM remains copyable but every I/O
  path stays blocked; if terminal Forget/revocation is observed, the DOM is
  concealed/cleared as in section 7.
- Background timer throttling or a closed document lease preserves the
  checkpoint/current DOM and requires explicit revalidation/reattach; it is
  never sign-out or Forget.

## 7. Explicit Forget and observed revocation

### Destination-host Forget action

The trusted destination shell exposes a confirmation-protected **Forget on
this browser** action (plus **Retry Forget** when pending). It uses the
existing same-origin connection SharedWorker port:

1. Confirm the exact action label/destination.
2. Immediately suspend/close/clear the mounted module DOM and document
   transport (and block new open/renew); do not leave private module content
   visible behind a pending Forget.
3. Send `approvals:forget {action}`. The existing worker/approval owner:
   - retires matching operation controllers/views and closes every matching
     document port;
   - writes the credential-free `forget-pending` tombstone with exact
     `purgeScope` in the approval store;
   - calls Core `beginPurge(scope)` then idempotent `purgeScope(scope)` to fence
     and delete all exact-scope checkpoint rows across bindings/cards;
   - returns `{action, phase:"forgotten"}` only after durable scope purge and
     approval finalization, or `{action, phase:"forget-pending", message}` on
     failure/legacy unresolved rows.
4. Show “This approval was forgotten on this browser” only for `forgotten`;
   keep a retryable Forget-pending screen for `forget-pending`. Reloading the
   canonical action shows that same pending/finished state; it must not reopen
   the module. The route never stores credentials or checkpoint payloads.

Whole-browser Forget/Disconnect continues to use the connection preview UI and
the worker's persisted-token origin purge; destination hosts are retired by
worker/document close and their DOM/checkpoint access is gone. Unrelated
approval scopes with the same owner/module binding survive exact-scope Forget.

### Observed owner revocation

A renewal failure from an approval that may have been revoked on the hub leaves
the document paused and checkpoints preserved until revocation is actually
observed. The destination host offers **Check status** (and the connection
preview already offers it) using the existing worker
`approvals:check {action}` reconciliation path. When that returns/executes the
revoked path, the worker retires the action and completes exact-scope purge;
the destination host clears private DOM/transport and shows the revoked state.
Offline/identity/transient renewal errors never trigger permanent scope purge.
A later fresh renewal after reconnecting remains the authority check.

## 8. Minimal missing APIs and owned-file plan

### Core Kit (narrow CAS scoped adoption, no broad boolean)

Extend `createSession` without changing default behavior. Implemented public
shape in `shell-kit/kit.d.ts`:

```ts
interface ScopedRecoveryScope {
  readonly version: 1;
  readonly installation: string;
  readonly approval: string;
  readonly generation: string;
  readonly device: string;
  readonly destination: { readonly kind: "module" | "app" | "board"; readonly id: string };
}
interface ScopedApprovalOption { readonly scope: ScopedRecoveryScope }
interface ScopedAdoption {
  expectedRevision: string;   // session's current 64-hex revision
  revision: string;           // candidate fresh 64-hex session revision
  pauseGeneration: number;    // session pause generation captured after suspend()
  approvalScope: ScopedRecoveryScope; // exact initial remembered approval scope
  validate(context: {
    signal: AbortSignal;
    expectedRevision: string;
    revision: string;
    pauseGeneration: number;
    approvalScope: ScopedRecoveryScope;
    request(path: string, options?: RequestOptions & { method?: string; body?: unknown }): Promise<unknown>;
  }): boolean | Promise<boolean>;
}
interface Session {
  // additive observers/token; defaults remain unchanged
  readonly revision: string | null;
  readonly pauseGeneration: number;
  establishScopedApproval(input: ScopedApprovalOption): void;
  suspend(): SessionState; // existing method; increments pauseGeneration
  adoptScopedRevision(input: ScopedAdoption): Promise<SessionState>;
}
// createSession({ ..., scopedApproval?: true })
```

- `scopedApproval: true` is the explicit opt-in; default sessions have no
  scoped identity and reject both establishment and adoption. The host calls
  `establishScopedApproval({ scope })` exactly once while the initial session
  is authorized, before any suspend/resume/close and with a canonical session
  revision. The exact scope is copied/frozen and cannot be changed; a later or
  arbitrary caller-provided scope is not continuity and adoption rejects any
  mismatch before invoking validation.
- `suspend()` increments a monotonic `pauseGeneration`; `resume()`, close,
  terminal transitions and adoption invalidate earlier generations. Normal
  `check()`/`resume()` still enter `locked/session_changed` when the server
  revision differs; there is no option that silently enables ordinary resume
  adoption.
- `adoptScopedRevision` preconditions: state is `reconnecting` and explicitly
  suspended; `expectedRevision === hub.revision` is canonical 64-hex;
  `pauseGeneration === hub.pauseGeneration`; `validate` is a function;
  `approvalScope` is structurally valid and equal to the initially established
  scope. It calls `/__orqella/session` on the host-bound candidate transport,
  requires privileged/dashboard and that the returned canonical
  `session_revision === input.revision`; it does not accept an unverified
  caller revision.
- Kit keeps the session blocked (`reconnecting`/suspended) while `validate`
  runs; ordinary `request`/`nodes`/`describe`/`target`/`availability` and
  layout writes reject as locked. `request(path, options)` is an internal
  candidate-transport request bound to the candidate revision for read-only
  probes: GET `/api/v1/...` without a body and POST
  `/api/v1/views/module/recovery` only; other methods, bodies on GET, extra
  options and non-API paths reject. The host callback must verify exact
  module/document/code/grants/install and recovery owner/binding/scope
  compatibility and return true only then (or false; any error/false leaves
  state suspended and old revision intact).
- A controller aborts on any state transition/close/re-suspend/superseding
  attempt; success also aborts leftover candidate signals. After awaiting
  callback completion Kit rechecks `closed`, phase/suspension,
  `pauseGeneration`, and `expectedRevision === old revision`, then re-verifies
  `/__orqella/session` before atomically setting the new revision and
  transitioning authorized. Any stale async validation resolves/throws as
  stale and cannot adopt or resume. No ordinary/module request is permitted
  while validating; transport `ready` alone never calls this operation.
- Existing `hub.suspend()`/`resume()`, permission watches, `observeModule`
  pause/resume/replaced behavior, `mount` and broker are reused unchanged.
- Implemented/owned files: `shell-kit/kit.js`, `shell-kit/kit.d.ts`, and new
  `shell-kit/conformance/scoped-adoption.test.mjs` (plus existing
  `session.test.mjs`). Tests cover successful same-scope rotation preserving
  the session object, watches and unsent work; candidate transport selection
  and blocked ordinary I/O/read-only probes; ordinary resume revision locks;
  initial one-time scope establishment; wrong revision/pause generation/scope
  and stale candidate failures; failed/false/error callbacks; and stale
  validation superseded by suspend/resume/close/new adoption.

### Core scoped HTTP assets

- `src/http/app_access/pages.rs` currently forwards `/assets/module.css` and
  `/assets/theme.css` on scoped pages; the browser broker maps shared theme
  requests to `/assets/themes/current.css` and can request `/assets/logo.png`.
  Allow the existing public shared asset paths (`/assets/themes/...`,
  `/assets/logo.png`, existing CSS paths) on scoped pages with cookies stripped
  exactly as other module assets, never serving private theme overrides.
  Preserve methods/headers/CSP and do not add any new privileged endpoint.
- Owned files: `src/http/app_access/pages.rs`,
  `src/http/app_access/remembered/tests.rs` or `tests/http_api/remembered.rs`
  with tests for public theme/module CSS/logo allowed and private cookies not
  forwarded. (If existing broker path tests show `/assets/themes/current.css`
  already works through another route, verify before changing HTTP.)

### Website trusted destination host and work-origin build

- `connection-host/destination.html` (new): strict CSP trusted top-level host,
  accessible status, canonical link metadata, Forget/Retry/Check status and
  open-link dialog; only trusted-origin assets.
- `connection-host/destination.js` (new): top-level/origin/SharedWorker guard,
  strict canonical action parser, worker RPC (`approvals:list`/`view:open`/
  `approvals:forget`/`approvals:check`), document-transport wrapper/mutable
  reattachment, Core session rotation/validation, module fetch/mount +
  `surface-host/recovery.js` with `requirePurgeScope:true`, minimal handlers,
  renewal scheduler and Forget UI state. No Home API use.
- `connection-host/approval-store.js` (small non-secret output extension):
  include the derived saved `purgeScope` (and existing hub/destination/label/
  phase) in active `list()` presentation so the trusted host can compare the
  server-returned scope exactly with the saved approval; never include
  credentials/receipt contents in host-facing fields beyond existing non-secret
  metadata. If a separate read-only worker RPC is preferred, add only
  `approvals:describe` returning the same non-secret fields; no new authority.
- `scripts/build_connection.py` + `tests/test_connection_build.py` + generated
  `config.js`:
  - pin and copy the exact Core trusted host/session/recovery assets and their
    complete static import closure (list in section 3; no unexplained
    `checkpoints.js`) into the connection output, all byte-checked with
    expected SHA-256; verify every import resolves within the shipped tree;
    keep existing `recovery-store.js` pin/import path compatible or update
    imports deliberately with exact-pin test coverage;
  - accept an explicit validated `moduleOriginSuffix` (or equivalent work
    origin config) and emit a separate **work output** containing only the four
    exact pinned Core `web-client/module-*` assets; refuse ambiguous/public
    origins and missing/mismatched Core assets; keep work output outside the
    connection output and website tree; do not put work assets in the trusted
    offline inventory.
  - Add build tests asserting exact byte/hash equality, no cross-copy of
    connection/trusted/work assets, config suffix validation, and deterministic
    offline inventory.
- Website focused browser tests (`tests/connect-destination.test.mjs` new,
  reusing `connect-device.test.mjs` server/fixture-daemon patterns and a
  disposable work-origin server):
  - cold launch from `/destination.html?action=<saved JSON action>` after
    closing connection UI/Home; module renders from work origin through worker
    document port + Core SDK/broker;
  - no Home cookie, approval credential, grant code, `purgeScope` or connection
    Store access appears in work-origin/module context/messages/URLs;
  - independent canonical URL duplicate tabs/Open another view get distinct
    worker slots and checkpoint roots; close/reload preserves only compatible
    state; slot discard does not fence sibling/approval;
  - ordinary renewal preserves mounted DOM/draft and never replays HTTP/socket
    work; changed module identity/permission/recovery scope blocks resume and
    retains old DOM for copy; explicit Reopen opens fresh slot;
  - renewal failure pauses/retries same port/slot; lease expiry/worker loss
    requires explicit reattach and no replay; missing SharedWorker/locks and
    invalid/forgotten/unconfirmed/wrong-kind actions fail closed;
  - Forget retires all matching slots, hides private DOM, exact-scope purges
    checkpoint rows while an unrelated same-binding approval survives; pending
    purge retry and observed revocation clear semantics;
  - work origin cannot open connection-origin IndexedDB/SharedWorker; source,
    origin, nonce and path checks reject wrong windows/modules/origins.

### Explicitly deferred (no implementation in this slice)

- Boards, forwarded apps, multi-machine module groups/instances tabs,
  module settings, Home shell, app-owned storage, production deployment/DNS/
  TLS, signing/version/release changes and migration UX.
- Browser `frame_origins` provider frames on the isolated work origin are a
  **preview-slice limitation**, not a permanent product policy: the static
  four-file work bootstrap cannot compute per-module provider `frame-src`
  policy. This slice rejects modules with non-empty `frame_origins` visibly
  rather than weaken CSP, and adds no capability/UI advertisement. Broader
  provider-frame support needs a later pinned work-origin policy delivery; no
  permanent support decision is requested here.

## 9. Acceptance and sequencing

Packaging integration currently owns Core commits/archive work and must finish
first; this runtime slice does not modify packaging, archive/version/pins or
commit while that work is active. After parent signals packaging is done:

1. Land the Core Kit narrow CAS `adoptScopedRevision` operation + focused tests
   and scoped public shared-asset HTTP allowance + tests (small, independently
   reviewable).
2. Extend the Website builder/config with exact pinned trusted/work asset
   outputs, complete transitive import-closure validation, work suffix
   validation and byte-separation tests.
3. Implement `destination.html`/`destination.js` over the existing connection
   worker/document transport and copied Core host runtime, with mutable
   blocked transport gate, CAS callback validation, explicit Renew/Reattach/
   Reopen and Forget flows; add focused browser/daemon tests above. Keep the
   route unpromoted in public UI and reject preview-unsupported provider-frame
   modules visibly.
4. Run the existing connection host suite plus real disposable-daemon
   destination journeys (cold bookmark, duplicate roots, ordinary renewal DOM
   retention without replay, changed code/grants/install retaining copyable
   blocked DOM, stale validation rejection, crash/BFCache/re-attachment,
   Forget/revocation concealment and exact scope purge, failure boundaries,
   origin/asset separation). Only after those pass decide whether to expose a
   capability/UI launch point; production deployment remains unapproved.
