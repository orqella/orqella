# Shell bundles

The dashboard shell is a static browser application served from the daemon's
origin. The [official UI](https://github.com/orqella/orqella-shell) is one
product. Use `/__orqella/recovery` or Ctrl/⌘ Shift Period to review, install
and select products. The recovery page does not load the selected shell.

## Opening one module in Focus

Install and approve [Orqella Focus](https://github.com/orqella/orqella-focus)
on the dashboard-serving hub. Its parent has full dashboard privileges; a
module still runs with its own permissions. A machine providing the module
can run `orqella serve --no-dashboard`. Keep the entry hub dashboard enabled.

```sh
orqella open --focus files
orqella open --focus terminal --node studio
orqella open --focus terminal --node studio --no-open
```

The last command prints a bookmarkable URL without the local sign-in proof.
`/?focus=files` opens the hub's own page once. A route must include the
serving identity: `/?focus=terminal&focusNode=studio&focusHub=desk`. Use
IDs, not display names. `/?module=files` continues to use the selected
dashboard. No shortcut changes a preference or chooses a publisher.

On the active page, **Shortcuts** copies a bookmark or Desktop link.
Browser and Connect addresses track the selected machine tab. Updating the
address replaces the current history entry without navigating the module.
Desktop can save a native shortcut; Linux can also add it to the app launcher.
See the optional [client operations](shell/WIRE.md#client-adapter-1).

Check `platform.features` for `shell.focus` before offering the action.
`/healthz` exposes `focus_entry: 1` for pre-login discovery only. After
authentication the chooser matches the hub ID and requires exactly one
allowed, approved, compatible `io.orqella.focus` installation, including
Connect evidence where required. Invalid or ambiguous links go to recovery.
No paths, handoffs or commands are accepted. The chooser carries a transient
`__orqella_reload=1` hint to Focus on reload so a new visit can still use
the client's chosen startup page.

With `modules.page-continuity`, local module detail includes nullable
`page_continuity`, an opaque comparison for the enabled installation.
Check `instance_id` against the current local inventory. On peers use the
inventory's `resume_id`. Neither value grants access or replaces session
checks, live permissions, socket credentials or configuration revisions.

## Serving a dashboard

There are three ways the daemon can serve it:

| Source | When | Signed |
| --- | --- | --- |
| `directory` | `ORQELLA_WEB_DIR` or `[server] web_dir` points at a complete development tree | no — development/hotfix only |
| `bundle` | An approved client choice or hub default names a verified compatible generation | yes, for remote installs |
| `embedded` | fallback; the `web/` submodule pinned at build time | part of the signed daemon binary |

`GET /api/v1/info` reports the hub source and version. A development folder
overrides normal launches. Otherwise the chooser verifies the session before
reading preferences by hub ID, then follows this client's approved choice if
allowed or the hub default. An unavailable shell leads to recovery. Opening
the embedded UI once bypasses all selections, including development mode.
**Disable development folder** suspends the live override for this hub
without editing configuration or saved choices. Shared-origin Connect
requires an explicit package profile and [matching release evidence](#connect-attestation);
it offers recovery instead of running live development files.

**Use once** opens a single document. **Use on this client** remembers a
choice for this browser or app profile, client type and hub. On Android and
iOS the same Serve address and machine ID keep one choice across system
and embedded Tailscale, even when the local proxy port changes. Clearing
the choice affects both modes. **Make hub
default** changes the choice for everyone following that hub. Disabling
overrides pauses saved preferences; clearing one removes it from this
profile. If storage is blocked, use a shell once or follow the hub default.
The chooser checks the displayed preference and registry revision before
writing. Reload a stale chooser before trying again. A registry change
between selection and document load takes the client to recovery.

When files fail verification, recovery offers **Open known-good once**
if you previously marked another compatible release of that installation.
It checks the approval, current revision, publisher signature (if signed)
and exact files again. The same checks apply to selection and rollback,
even when a health check recently succeeded. A reload
retries your normal selection. **Restore** is a separate, confirmed rollback
for everyone using the product. If both copies fail, open the embedded UI
once or repair the current release.

When an installed dashboard has usable navigation and a recovery action,
call `shellReady()` from `kit.js`, or dispatch
`window.dispatchEvent(new Event("orqella:shell-ready"))`. Do this before
waiting for optional peers. The daemon's startup script offers **Keep waiting**,
**Recovery** and **Open official once** on a failed script or after ten seconds
without a signal. A late signal dismisses the prompt. This is per document;
only the user can mark a generation known good or switch a default.
An actionable locked, offline or incompatible screen with Retry and recovery
is usable navigation too. A saved peer may take longer to respond than the
hub. Offer to open the hub instead, cancelling the peer request and dropping
its private module path. A slow peer must not cause a shell rollback.

The startup script exposes a frozen `window.OrqellaShell` with `installation`,
`version`, `generation` (UUID or `null`) and `development`. `version` describes
the displayed document, including a temporary known-good launch. A live
folder without a manifest reports `dev`. `installation` is an opaque
storage namespace: `official` for embedded or signed official, `development`
for a live folder, otherwise the registry installation key. It remains stable
across updates. Combine it with `config.machine_id` from the authorized
`/api/v1/info`, your product ID and the target. This prevents accidental
replay; it is not an access boundary between same-origin scripts.

## Home

Shell 0.3.0 calls the built-in launcher **Home**. Welcome and an empty Home
link to Feed, Files and System in the catalog. Home shows up to three recent
destinations from the hub. **Apps** lists pinned apps first and can filter by
machine. **By machine** groups apps by computer. This preference is local to
the device. Pins and recents remain shared through the existing APIs below.

### Add a dashboard to the Home Screen

Offer the action on a saved dashboard when `dashboards.home` and the native
app adapter are available. Finish pending saves first. Review the hub's
actual card list and granted permissions, including machine IDs, before
requesting the one-use preview code. Use the serving hub's machine ID even
when a peer is selected. See [Standalone dashboards](HOME_APPS.md#standalone-dashboards)
for the two requests, native scope and optional `homeIcon` field.

The installed view follows the saved mobile layout. It can only open pages
belonging to approved cards. Editing, adding cards and approving permissions
remain in the full shell.

## Dashboard API 1.1

This shell requires HTTP API `1.1`. Routes remain under `/api/v1`, and the
module manifest, SDK and broker protocols remain at `1`. The daemon skips
bundles targeting only `1`. A previously open tab may still read after
authorization, but must reload before it can safely edit dashboards or pins.

Use a privileged session and `X-Orqella: 1` for writes. The serving hub owns
the shared document, regardless of the machine selected for module actions.

`GET /__orqella/session` is passive. `dashboard:false` means node-only mode,
even with a valid session. Unauthenticated health describes the compiled UI
only. After authorization, `info.platform` advertises `profiles`, protocol
versions, hub `features` and `local` target support. Use the frozen
`window.OrqellaShell.descriptor` for the product and API range of this tab:
`info.shell` may describe a different selection. Treat an old peer without
`GET /api/v1/nodes/{node}/capabilities` as unknown. Recheck after reconnect
and before relying on optional actions.

Restore, polling and inventory requests never wake sleeping machines. On a
direct machine selection or module launch, probe the exact ID. If offline,
require `wake:true`, no access denial and `targets.wake.verified` on the hub.
Use `POST /api/v1/nodes/{node}/wake` once. Allow cancellation, verify
`ok:true`, the same `node` and `online:true`, then refresh its inventory.
An already awake verified target needs no packet. A changed route, refusal
or timeout must leave the old selection intact. Peer-relative links require
the additional checks in **Checked module navigation**.

First launch is hub-wide. `GET /api/v1/info` reports `onboarding.completed`.
`POST /api/v1/onboarding/complete` only dismisses the welcome screen. A new
hub has an empty `config.agent.command` and Direct disabled. During setup,
built-in `config.agent_presets` may include `detected` and a resolved launch
command. Detection checks executable files, not credentials. Only explicit
choices write `/config/agent/checked`, `/setup/opencode` or `/tailnet/enable` under
`/api/v1`. Check `serve_configured`, `running` and `error` before reporting
remote access ready. Module installs still use the catalog review flow.

Agent Harness is optional. Mount its standard `settings` surface to edit
the registry, default for new conversations and startup destination together.
Use the same frame lifecycle and permissions as for any other module. The
official **Agents** tab is a shortcut to the hub's editor; **Modules** opens
the selected machine's editor. A shell never needs to query the registry or
run a probe. The CLI setup report's `default_harness` is its detected choice,
not the saved conversation default. Only a fresh installation uses this seed.

For Build settings require `config.agent.checked` and send
`POST /api/v1/config/agent/checked` with `{revision, changes}` from the
displayed `config.agent`. Send edited fields only. `viewer` merges by field;
`args` and `env` replace their entire list or map. To clear them send `[]`
or `{}`. Timeout is an integer from 0 (unlimited) to 86400 seconds.
An HTTP 409 requires a fresh read and review; never just update the revision.
The original `/config/agent` full replacement returns 428, even on fresh hubs.

Hidden values appear as `[redacted]`. Leave the argument list untouched
to keep hidden arguments. With the same program, unchanged environment
markers preserve their values by key. Changing the command or preset
requires explicitly replacing or removing protected arguments and the
environment, including variable references. Never copy masks or save
plaintext credentials in browser storage. Refresh from the masked result.

`viewer.kind` is `module`, `app`, `url`, `none`, or empty (infer from URL,
module, then mount; clear all viewer fields for preset defaults). Use a
root-relative path for modules/apps and a fixed HTTP(S) host without userinfo
for external URLs. `{session}`, `{session_id}` and `{root}` are encoded on
expansion. Unrecognized on-disk agent and viewer fields stay private.

### Generated module settings

Use a single target's inventory row, including its `config_schema.fields`,
`config`, and opaque `config_revision`. Show unsupported field kinds as
uneditable. Reset fills the displayed fields with their defaults locally;
Save is explicit. With `modules.config.checked` on that target, send
`POST /api/v1/nodes/{node}/modules/{id}/config/checked`:

```json
{"config_revision":"30ac51c8-67d9-45b1-b9f6-da708ef61df0","changes":{"compact":false,"scale":0}}
```

Send a nonempty subset of declared fields. The target checks the revision
and validates the entire patch under its operation lock. An invalid field
rejects the write (400); stale editors, including after restart, get 409.
Retain the draft and require fresh review. Never retry through the full
replacement endpoint. If the request times out, read the inventory before
deciding whether to retry. On `{ok:true,module,sidecar_error?}` adopt the
returned config and revision, keeping the hub's original transport and
machine metadata. A restart error means the settings were saved; show the
error and offer sidecar diagnostics. Show `config_changes.removed`, `reset`
and `restored` from change previews and inventory. These are field names,
never the displaced values. See `MODULE_SPEC.md` for rollback semantics.

**Checked writes only.** The original module `/config` and `/permissions`
POST paths return 428 on the hub and on authenticated peers. They never
forward to earlier peers. Read permissions and `permission_revision` from
the selected machine's inventory and send `{permission_revision, permissions,
sandbox_acknowledged}` to
`/api/v1/nodes/{node}/modules/{id}/permissions/reviewed`. Use `local` for
the hub. Require `modules.permissions.reviewed` and show read-only grants
with update instructions if support is missing.

**Live module permissions.** On a target advertising `modules.permissions.live`,
inventory and detail include `grant_ids`, a map from enabled permission name
to opaque UUID. These are preconditions, never bearer credentials. Pass the
original map alongside `method` and `params` in the module RPC body. The
target checks only grants required for the method. Missing or mismatched
entries in a supplied map give 403. Omitting the map checks current grants
at admission. A privileged host should always bind calls to the document's
snapshot when available. The owning daemon stops affected work on revocation
and suppresses late results. On older peers, do not assume a loss of access
interrupts a running operation. See `HOST_API.md` for the agent job exception.

With `modules.permissions.watch` on the hub and target, watch active views
using `GET /api/v1/nodes/{node}/module-access?after={access_revision}` with
`X-Orqella: 1`. The inventory cursor and returned `revision` are opaque UUIDs.
The request waits up to two seconds. On a different cursor read inventory
again. For the same enabled module, machine, `instance_id` and version,
update grants, socket credential and context in place. Never expose cursors,
grant IDs, `resume_id` or instance IDs to modules. A transport failure is
not evidence of removal. Pause host access and keep edits visible until
verification succeeds. Close disabled or missing views.

A peer restart rotates `instance_id`. To resume without reloading, require
the same hub session and verified peer, a fresh inventory and fresh
`nodes/{node}/capabilities` for that exact node with `state: "known"`,
HTTP API major 1, SDK and broker 1, `modules.permissions.watch` and
`modules.surfaces.resume`. Both instances must be present and enabled,
with identical module ID, version, `browser_origin_id`, requested permissions,
`frame_origins` and matching `resume_id` (64 lowercase hex digits). The
peer binds this opaque value to machine, installation, provenance and code.
Use the new instance and grants for **new** calls only. Never replay work
or reopen sockets on behalf of a module.

For any other instance change, disconnect the old ports and broker, retain
visible content for copying, and offer a checked Reopen at the entry point
after warning about unsaved work. The kit shares one watch per active
machine and session.

`modules.agent.owned-jobs` indicates installation-scoped status and
conversation lookup. The hub uses a dedicated peer route for these reads;
if unavailable, ask for an update. Never retry through unchecked peer RPC.

| Endpoint | Contract |
| --- | --- |
| `GET /api/v1/dashboards` | Returns `dashboards`, `revision`, `layouts` and `layoutRevisions`. A fresh hub seeds a deletable Dashboard. |
| `PUT /api/v1/dashboards` | Send `{revision, dashboards}` based on the document read. Omitting an ID removes it and its layouts. With `dashboards.initial-layouts`, optionally include `initialLayouts` keyed by **new** dashboard ID and profile to create a copy atomically. |
| `PUT /api/v1/dashboards/{id}/layout/{profile}` | Send `{revision, layout}` using `layoutRevisions[id][profile]` (zero if absent). Profiles are `desktop` and `mobile`. A saved profile advances the document revision. |
| `POST /api/v1/dashboards/{id}/sync` | Send `{revision}` with `dashboards.sync.checked`. Pushes the saved snapshot and both profiles. Returns `{local, peers}`; each peer result has `ok`, any `omitted` modules, and an `error` on failure. |
| `POST /api/v1/dashboards/{id}/sync/retry` | Requires `dashboards.sync.retry`. Send `{revision, retry}` from a partial result. Only the failed machine IDs are attempted. Never fall back to `/sync`. |
| `GET /api/v1/ecosystem/pins` | Returns `pins`, `patch: true`, an opaque UUID `revision` and empty `conflicts`. Home and Search share these favorites. |
| `PUT /api/v1/ecosystem/pins/checked` | Send `changes` and `expected`, keyed by machine ID, NUL, module ID. Use `null` to unpin. Returns the current snapshot plus `conflicts`, the skipped keys still differing from the requested choices. The old unchecked PUT returns 428. Never fall back to it. |

Missing revisions or a legacy pin replacement return **428**. A stale
revision returns **409**. Read again and merge from the original base before
retrying. Never just replace the revision on a stale list. Identical layout
retries are acknowledged. The shell queues local changes, preserves a copy
on conflicting edits and pauses a deletion if another device changed the
dashboard. Pending work is scoped to the hub on clients that reuse an origin.
When two devices reorder the dashboard list differently, keep the hub order
and offer **Apply my order** or **Dismiss**. Compare only IDs still present
from the original list. Move only their slots against the reviewed revision.
Keep new dashboards in place, respect deletions and merge unrelated edits.

At the 50-dashboard limit, keep unsaved conflict copies on the client. Show
whether the draft survived a storage write, offer a private download and retry
after making room. In the official shell **Settings → Dashboards → Recover
edits** resumes a draft left in another tab or before switching products.
The download contains private dashboard state and is **not** a sharing recipe.

**Document 3.** The hub owns the ordered `dashboards` array of `{id, name,
visible}`, profile maps, pins and recents. Each target owns its installed
modules, data, configuration, grants and Build records. Navigation, grid
rendering, rail preferences and offline drafts belong to a client and shell.
Only the first read of an absent store seeds `dashboard-default`. Its missing
local visibility keys follow the module's `overview_default` unless the
definition has `fixedCards: true`. On every remote machine and other board absence
means hidden. Explicit `false` always wins. Empty lists stay empty. Never
seed a deleted dashboard or save generated placements on open.
On definition writes, omitting `visible` keeps the existing overrides
(`{}` for a new ID); sending `{}` clears them. Copy all entries when
editing one override. Unknown definition and profile fields, including
extensions on retained size and position objects, survive older writers.

The card key is `module` locally and `node:module` for a peer, including in
`order` (array), `sizes` (width and height by key, width zero means full),
`positions` (zero-based x and y by key), and legacy `fullWidth`. Keep bare
IDs local even when a peer has the same module. Desktop `columns` is the
authored width (1–48); folding is presentation only. Mobile order and height
are independent. Preserve empty profiles, unknown fields and unavailable
cards. A profile is at most 128 KiB. Never serialize presentation state
such as `defaultVisible` or the active route into a definition.

**Fleet Sync** (`dashboards.sync.fleet`) is the normal explicit **Sync**.
POST `{"revision": N}` to `/api/v1/dashboards/{id}/sync/fleet`. Finish pending
writes first. The hub snapshots visible and hidden keys, both profiles and
the dashboard icon. It materializes implicit local defaults and sets
`fixedCards: true` on a received default board, so the destination does not
silently add its own defaults. The source qualifies bare IDs with its own
machine ID. The receiver strips only its own prefix. For example, `cpu`,
`b:cpu` and `c:cpu` on A become `a:cpu`, `cpu` and `c:cpu` on B, including in
order, sizes, positions and full-width entries. Preserve missing machine and
module references as unavailable cards. Never substitute a local module.
No machine binding, route, credential, grant, Home Screen approval, installation
or module data travels with a dashboard. The authenticated destination must
verify its identity and support the separate fleet route. Older peers fail
individually; never retry via template Sync. The same revision, collision,
extension and retry rules below apply, with the original mode and default
card snapshot retained for retries. Sync is a push, not ongoing replication.

**Use local modules** is the checked template operation (`/{id}/sync`).
Finish pending writes first. A stale source revision returns 409 before any
fan-out. Visibility, order and geometry prefer destination-specific entries,
then local defaults; unrelated peers' keys are omitted. Each destination
receives bare IDs, omits missing modules, resets absent profiles to defaults,
and replaces one dashboard by ID or case-insensitive name. A match on two
different rows skips that destination with a rename instruction. Other
dashboards survive; replaced IDs lose stale recents and layouts. Successful
destinations advance their own revisions. Inspect every result, including
offline machines and older peers without collision checks.
The destination applies the snapshot in a single write. It replaces even a
matching dashboard edited while Sync was in flight. Later edits based on
the old revision receive 409 and must rebase.

With `dashboards.sync.retry`, both calls return the saved `revision` and a
one-use `retry` reference or `null`. Display the failed machines and offer
Retry only when a reference is present. A successful destination with omitted
modules is not a failure. The reference expires on a newer Sync for that
dashboard, a document revision change or a daemon restart. A 409 requires
review and a new explicit Sync. A timeout may mean that machines already
applied the snapshot; check their state before repeating a write.

**Extensions stay on their own hub.** Besides the fleet icon and fixed
default behavior, Sync transfers only the dashboard ID, name, visibility
and documented layout fields. This includes only `width`
and `height` inside sizes and `x` and `y` inside positions. The destination
keeps its own unknown definition and profile fields for the same dashboard
ID, and its own nested fields for retained local cards, even when standard
geometry resets. Matching by name alone never transfers those extensions to
a different ID. Sync replies omit local extensions. If combining the new
layout and retained fields exceeds a limit, the destination refuses the
write and keeps its previous document.

**Recipes.** `orqella.dashboard-recipe` version 1 carries anonymous `machines`
with `modules` (ID and sanitized release version) and a top-level `layout`
with desktop/mobile `profiles`. An optional per-slot `layout` distinguishes
copies of the same card; use the top-level geometry for files without it.
Optional `order.desktop` and `order.mobile` are lists of distinct zero-based
indices into the concatenated `machines[].modules` arrays. Validate the
indices and map them after resolving the slots to preserve interleaved order.
All recipe card keys are bare. Remap both profiles and visibility on import.
Reject duplicate mapped keys, not absent modules. Limit files to 512 KiB
and 512 cards. Import creates a new dashboard only. It never transfers
credentials, configuration, grants, machine labels or module data.

Up to 512 pins belong to the hub. A pin key is at most 240 characters,
with exactly one NUL between nonempty, control-free IDs. Send a positive
millisecond timestamp or `null` only for changed keys. Unrelated pins survive.
Require `patch: true` and a revision before writing. Do not unpin a module
because a peer is unavailable or the inventory is incomplete. Example:

```json
{"changes":{"local\u0000system":1740000000000},"expected":{"local\u0000system":"00000000-0000-0000-0000-000000000000"}}
```

For each key retain the snapshot revision from **before** that edit, even
across offline retries. Missing maps return 428. Use `null` for an unknown
base (comparison only). The hub checks keys independently under the document
lock. It applies unchanged keys, accepts already matching choices and keeps
its own choice for changed keys or expired history. A successful HTTP reply
can include conflicts. Offer to apply a skipped choice explicitly against
the returned revision. The daemon retains at most 1,024 hashed key changes
in whole batches; pin saves never advance dashboard or layout revisions.

**Search** (Ctrl/⌘ K) resolves destinations from current inventories and
build records. `POST /api/v1/recents` accepts `{kind, node, id}` for a
`module`, `dashboard` or `build`. `GET` returns the latest 20 distinct
destinations with hub timestamps in milliseconds. `DELETE` clears them
for everyone on this hub. These records share `dashboards.json` but don't
advance the dashboard revision. No prompt, app path or private URL is saved.
Ignore unknown kinds, unrecognized machines and deleted destinations.
An offline entry may offer wake/retry on that exact machine. Never open
a same-ID local substitute. Clearing recents leaves pins, audit history,
Build sessions and dashboard definitions intact.

`GET /api/v1/history` projects up to 200 recent local changes from the hub's
available audit, build, module, backup and update records. Unrecorded actors
remain unknown. Recovery actions use the [module lifecycle](MODULE_REPOS.md)
on the selected machine; the history endpoint itself is read-only.

### Connectivity and pairing

`GET /api/v1/nodes` groups routes by machine. Use the returned `id` for a
target, not its display name. `POST /api/v1/nodes/{node}/probe` refreshes
that machine and returns the updated list. If `access_denied` is true, check
the pairing or Tailscale policy instead of offering Wake. `POST` to the
target's `wake` endpoint only when `wake` is available. Cancel pending
requests and ignore late responses when the user cancels; a Wake-on-LAN
packet already sent cannot be recalled. Probe before switching.

Manual pairing is a serving-hub operation. `POST /api/v1/pairing/start` on
the target produces a one-use `code` and `expires_in_secs`. Send it with
`target_url` and `transport` (`direct` or `tailnet`) to
`POST /api/v1/pairing/connect` on the source. Optional `source_url` adds a
return route. Use HTTP(S) origins only, HTTPS for tailnet. Do not persist
codes or replay a failed claim. Review `GET /api/v1/pairing` on each hub if
confirmation is lost. No shell needs the shared credential.

For `tailnet`, enable Direct on both hubs and enter the full HTTPS address
published by Tailscale. The hub binds the pairing to the verified node ID.
An address change follows that ID, never a display name. During an identity
conflict, a missing identity, or while Direct is off, the affected route is
paused. Show the machine's `error` and allow a refresh; never offer Wake for
an unverified destination. A verified second route can still be used. A
returning original node resumes automatically. Startup and restore retire
old Tailnet credentials without a node ID. Verified fleet machines need no
pairing. For a replacement device or an explicit paired connection, use a
fresh pairing. Direct LAN routes are independent of this setting.

With `platform.features` containing `pairing.disconnect`, show active
`devices` with name, machine ID, transport and `current` (this session).
Confirm the specific row before `POST /api/v1/pairing/revoke` with its
`{machine_id, revision}`. A stale selection returns 409: refresh and ask
again. An omitted revision returns 428. The response echoes both fields
with `ok: true`. `orqella machines remove <id>` reads the active pairing at
command time, then requests removal once using that revision. Revocation ends
sessions, codes and live connections authorized through that pairing,
including the current session if applicable. It removes this hub's paired
route only. Independently discovered fleet access follows Tailscale policy.
On an unconfirmed result, refresh the list. A device with `revoked: false`
and `revocation_pending` is already blocked, but removal needs attention.
`cleanup` means the block is durable; `unsaved` means restarting may restore
access. Show that warning persistently. Fix storage, review the new revision
and submit the same revoke operation only after confirmation. Never replay
the previous revision. A replacement pairing has its own revision and
credential. If the affected session closed, use a different client on this hub.

`POST /api/v1/pairing/revoke-all` revokes every pairing and outstanding
invitation; `orqella rotate-peer` also rotates the shared peer secret.

`GET /api/v1/tailnet` and explicit `POST /api/v1/tailnet/enable` or
`/disable` return status. `enabled` is intent, not proof that Serve is
running. Disabling may disconnect the requesting client. On connection
loss, verify the session and re-read status before deciding what to do.

### Checked module navigation

`modules.navigation.checked` enables `POST /api/v1/nodes/{owner}/launch-target`
with `X-Orqella: 1`. `owner` is the hub's canonical ID for the peer hosting
the caller. `node` is an ID in **that peer's** inventory. For `local`, use
the caller's machine directly. Never look up a peer's IDs or labels as hub
destinations. For another machine:

1. Send `{action:"resolve", node}`. Only `{node: id, live:true}` authorizes
   navigation. Verify that `id` has the requested enabled page before changing
   the selected machine. `id` can be `local` for the hub.
2. On 409 with explicit `wake:true`, `{action:"prepare_wake", node}` can
   return `{node: id, live:false}`. This requires matching authenticated
   machine IDs on both current routes, with records less than 30 days old.
   A responsive, denied or mismatched destination cannot use this fallback.
3. Show cancellable progress. Send `{action:"wake", node, expected:id}` once.
   The daemon rechecks the records and returns `{ok:true, node:id, online}`
   with Wake diagnostics. Cancellation ends the wait; it cannot retract a
   network packet. Never switch on an acknowledgement or probe alone.
4. Repeat `resolve`, requiring the original `id` live. On conflict, missing
   support or ambiguity, keep the selection and offer manual navigation.

### Full application access

Check `platform.features` for `apps.access`. After resolving a trusted
`app.open` or viewer payload, `POST /api/v1/apps/access` with `X-Orqella: 1`,
the dashboard session cookie and JSON `{host, node, mount}`. Use the canonical
host from the payload, even when a client leases a different browser origin.
An unknown or inconsistent target returns 404. The response contains
`{origin, code, expires_in_secs: 30}`. For the first navigation only, insert
`__orqella_access=<code>` **first** in the query, before the unmodified app
query. Use the handoff if present, otherwise the destination. This parameter
is reserved. Never persist, log, retry or pass these URLs back to a module.

The app host redeems the code, sets its own HTTP-only cookie, and redirects
to the clean relative URL before proxying. Keep the same isolated app cookie
jar for the handoff, destination, resources and sockets. A failed exchange
must not fall back to forwarding the dashboard cookie. For a direct bookmark
without app access the daemon handles unlock and return independently of
the selected shell. Only a top-level navigation can initiate this flow.

HTTP availability does not imply app WebSocket support. For a remote
app the hub verifies fresh authenticated `apps.ws.accepted` support on
the target before forwarding the upgrade or its login cookies. An older
peer can still serve the HTTP page. A rejected socket never reports Open;
on success the app receives the upstream's selected subprotocol. The hub
keeps dashboard and app-access cookies out of the application.

For a login or pairing handoff, require `apps.handoff` and include
`handoff: true` in the access request. Keep the returned `handoff_id` in
the dashboard only. After the temporary frame or native view finishes
loading, `POST /api/v1/apps/handoff` with `{handoff_id}`, `X-Orqella: 1`
and the same dashboard session. Open the destination only on
`{delivered: true}`. Both steps must finish within **15 seconds**.
The single-use receipt checks the new app cookie, exact path and query,
same-origin redirects and successful completion of the proxied body.
It cannot verify the application's own login decision. On failure or
timeout remove the view and offer Retry by reopening the launcher for a
fresh link. Never repeat a handoff or confirmation.

In-shell apps keep their own navigation history. Back at the first app
page, or native Close, retires the app and returns to the original shell
view. If returning would remount a module page, show **Reopen module** and
**Home** instead: the module might auto-launch the app. Forward must never
repeat a launch, handoff or accepted job. Keep history markers opaque and
ignore callbacks for a closed or replaced launch.

Check `openApp` rather than the client name. With `appWindows: true`, Linux
Desktop keeps one independent first-party window per leased app. Leave the
launcher mounted. Aborting on navigation cancels a pending launch or detaches
an accepted window's callbacks. Closing it must not change dashboard routes.
Without the flag, restore the originating view on native close. Other Desktop
clients can use registered frames.

## Bundle layout

```text
<data>/shell/
├── registry-v2.json
├── checks/<installation>.json (advisory only)
└── generations/<uuid>/
    ├── manifest.json
    ├── proof.json (signed releases)
    └── web/
        ├── index.html
        └── …static output
```

Start with `orqella shell init demo --id org.example.demo --name Demo`.
Edit `demo/shell.json` and put **only public files** in `demo/web/`.
The descriptor has this shape:

```json
{
  "product": {
    "id": "org.example.demo", "name": "Demo",
    "profiles": ["core"], "clients": ["browser"],
    "adapter": 1, "sdk": 1, "broker": 1
  },
  "version": "0.1.0",
  "api_min": "1.1",
  "api_max": "1.1"
}
```

`orqella shell inspect demo` prints the generated schema 2 manifest. Review
every asset before signing. `orqella shell pack demo` writes a gzip tar,
checksum and `ORQELLA_SHELL_V2.json` in `demo/dist/`. The archive contains
that metadata as `manifest.json` and the `web/` files. `shell verify PATH`
checks contents, not publisher trust. Preview by setting `ORQELLA_WEB_DIR`
to the absolute `web/` path on a disposable hub. With `shell.json` next to
`web/`, preview checks the same descriptor, inventory, entry and literal
dependencies as packaging. It reports `dev` so a preview cannot be
mistaken for an installed release. An invalid preview is skipped. See
`development_error` in `orqella shell status` or **Shells and recovery**;
correct the files, select **Recheck development folder**, then reload the
dashboard. An already open page continues to use its own captured files.
Loose source checkouts without a descriptor also support preview; repository
metadata, build tooling and platform assets are excluded.

### Schema 2 contract

The Shell Kit includes `contracts/bundle.schema.json`. Its root describes
the manifest; `#/$defs/descriptor` describes `shell.json`. Use UTF-8 JSON
with no duplicate keys. Unknown fields, other schema numbers, malformed
values and mismatched inventories fail validation. The following semantic
and byte limits also apply. Use `shell inspect` before distribution.

- IDs are 1–96 ASCII bytes, dot-separated lowercase alphanumerics with
  interior hyphens. Display names are nonblank and at most 128 UTF-8 bytes
  with no control characters. Client and profile lists each contain 1–64
  distinct IDs; `core` is required. Profiles describe functionality, not
  permission or required daemon features. Unknown profiles confer nothing.
- `version` is SemVer without `v`. Local builds may use prerelease and
  build suffixes; signed discovery selects only stable `x.y.z` releases.
  API bounds are inclusive, with one to three canonical unsigned decimal
  components padded with zeros (`1` means `1.0.0`). Protocol majors are
  positive integers, matched exactly. A structurally valid package can be
  inspected while incompatible. Installation and launch require API `1.1`
  in range and adapter, SDK and broker `1`. Clients launch only declared
  client types; shared-origin Connect also requires `connect-shared-origin`
  and [release-specific evidence](#connect-attestation).
- `built_at` is empty or an RFC 3339 timestamp. Optional `build` describes
  public provenance, e.g. `{"builder":"Example build","kit":"0.1.0"}`.
  `builder` follows the display-name rules. Optional `revision` is a full
  40- or 64-digit lowercase hex commit and `kit` a SemVer. Omit unknown
  values. Never include credentials or private build paths. The signature
  covers the original manifest bytes including provenance. These are
  publisher claims; only the separately approved key and source can
  authorize updates.

Schema 2 adds `schema: 2`, `entry: "index.html"`, `built_at` (optional
descriptor value, empty by default), `tree_sha256` and `assets`. Each asset
has `path` relative to `web/`, `size` in bytes and lowercase hex `sha256`.
Sort paths by UTF-8 bytes with `/` separators. For each file hash a little
endian u64 path byte count, path bytes, `46 00` (hex), little endian u64
content length and raw contents into a single SHA-256 state. File modes,
host paths and mtimes do not enter the digest. Reject symlinks, non-regular
files, hidden components, reserved paths, traversal, case collisions and
ambiguous encodings. Limits: 1,024 files, 16 MiB per file, 32 MiB total,
256 KiB metadata, 64 MiB archive. The whole inventory must match.

Use `/` separators, at most 32 components (255 bytes each), 512 UTF-8
bytes per path and 2,048 combined file and directory entries. Keep exact
Unicode spelling; do not depend on filesystem normalization. Reject names
that collide after Unicode uppercase then lowercase, including parent
directories. No empty or dot-prefixed components, controls, trailing space
or period, Windows device names, or `\ : % ? # " < > | *`. Reserve root
`data`, platform asset paths and any component named `tests`, `manifest.json`,
`sdk.js`, `_shell`, `target`, `node_modules`, `__pycache__`, `sidecar.log` or
`ORQELLA_SIGNATURE.json`. Do not put anything private in the folder.

The reference packer writes `manifest.json` first, then sorted `web/`
files, with GNU tar regular-file mode 0644, zero owner, group and timestamps,
one gzip stream and no directory entries. Set build metadata explicitly;
the packer never inserts a wall clock time. Compressed and decoded tar
streams are each bounded by 64 MiB. Compression tools can produce different
bytes; hash the exact archive distributed. For an independent tree digest
test, files `index.html` containing `OK` and `雪 +.js` containing `x`
(UTF-8, no newlines) yield
`21c2e37a163e3837f9908d60550862251dde88de83aa38e8a6a34eee9891c71e`.

Each installation is identified by product ID plus publisher key and source,
or local provenance. A generation is immutable, including during a same-version
local repair. The registry keeps two previous releases and protects a known-good
release. Pinning prevents replacement. Selection and rollback use the current
registry revision. Revocation disables loads and updates and preserves files.
The registry is limited to 16 MiB, including restored metadata. Reinstalling
an identical manifest replaces its physical copy without consuming another
rollback slot. Repeated restores preserve the destination's approval and
known-good designation for that manifest.

The product ID is stable across display-name changes. A fork should use its
own ID. A different signer or source (including a mirror) creates a different
installation even for an identical ID, name and version. Changing either
requires a new review. An unsigned copy of a signed product is always local.
The `signer` fingerprint in a publisher review and installation inventory is
lowercase SHA-256 of the base64 minisign public key text without a trailing
newline. Check the fingerprint or full key against the publisher's copy.
Each changed local package requires a new approval; a signed repair must
match the recorded manifest exactly.

The CLI and daemon share one download slot per data directory. A busy
download can be checked again later. There are no automatic retries within
a check. Discovery, checksum and archive transfer have separate limits of
60, 15 and 90 seconds. Publication uses a separate lock so revocation or
a change of selection can invalidate a download in flight. After checking
the registry revision again, the daemon writes and verifies a private staged
tree, renames it to a unique generation, then atomically replaces the
registry. Only this last step changes what new tabs load. Rollback changes
the registry without rewriting any release files.

On startup Orqella recovers interrupted restores first. It discards incomplete
staging trees and registry writes, then removes unreferenced generations
only from a store with a readable registry. Missing or corrupt registries
never cause discovery or approval of releases by directory scan.
`shell reset` moves an unreadable store to `<data>/shell-quarantine/<uuid>/`,
outside the backup and restore paths. See [lost history recovery](RECOVERY.md#when-the-registry-is-lost).

`GET /api/v1/shell/products` reports `history_state`: `intact`, `pending`
or `acknowledged`. While pending, signed approvals and installations are
blocked, including background and Fleet updates. Present the downgrade and
version-reuse warning separately. Only after confirmation, POST the reviewed
`revision` and `change: {"action":"acknowledge_history_loss"}` to the same
endpoint. A stale revision returns `409`; never retry automatically.
The acknowledgement survives restore and authorizes no publisher. When
`review_official` contains a channel, use it to prefill the ordinary signed
publisher review. Do not infer approval from a built-in key.

## Page consistency

Use literal root-relative URLs such as `src="/assets/js/store.js?v=1"` and
`href="/assets/styles.css"` in `index.html`. The daemon reserves
`/assets/theme.css`, `/assets/module.css`, `/assets/logo.png` and
`/assets/themes/` for [platform assets](THEME.md). These URLs are not
rewritten. All other referenced assets must be readable in the same `web/`
tree. Queries and fragments are preserved. Use relative imports, CSS URLs
and `new URL("./worker.js", import.meta.url)` inside pinned assets. All
files in the build folder are captured. Declare **every** computed dependency
by including its real file in that folder and reviewing its inventory entry.
The validator checks literal entry URLs (at most 8,192), common relative
imports and re-exports, dynamic imports with a literal argument, literal
module-relative worker URLs, CSS imports and `url()` resources. It does not
parse arbitrary JS, escaping, templates or bundler conventions. Exercise
all dynamic paths in the packaged product. Use percent-encoded UTF-8 for
special characters, e.g. `hello%20%E9%9B%AA.js` for `hello 雪.js`; `+` is
literal. Encoded separators and double escapes are invalid. The index and captured
files together are limited to 32 MiB. Tests, dotfiles,
the manifest and `sdk.js` are not shell assets. The SDK and module-origin
bridge remain daemon-owned.

For each page load the daemon resolves the source and rewrites asset URLs to
`/assets/_shell/<digest>/…`. A release build can reuse its immutable embedded
snapshot after checking for external sources. A running page still gets its own
scripts and styles if an update, repair or development edit happens between requests.
Reload to pick up changes. The daemon retains the last eight distinct page
snapshots in memory. An expired or unknown URL returns a non-cacheable 404
with a reload instruction; reload after a restart or eviction. Only live
development directories support direct, unversioned shell asset previews.
Only `index.html` runs as a shell page. It is never available at
`/assets/index.html` or under the snapshot prefix. Use `/?module=ID` for
module deep links and query or fragment state for internal views. Reserve
`orqella_bootstrap` and `orqella_native` for one-time fragment proofs.
Preserve client transport parameters and use the adapter's `documentUrl`
for hub navigation. App routes belong to the isolated app host and require
the app handoff; never build a shell link by guessing a gateway prefix.

Use external same-origin scripts and styles. The document CSP blocks inline
script, evaluation and document bases. Styles can be inline; images may use
data URLs. Frames are restricted to the hub and supported app/module origins.
Static responses use extension-based MIME and `nosniff`. Secondary HTML,
XHTML and XML are plain text. SVG keeps its image type. A sandbox CSP blocks
standalone script execution in these resources, even on a cache hit. Fetch
them as data or use `<img>`; do not rely on a second executable document.
Dedicated workers can import pinned scripts and read same-origin data.
Shell assets reject service worker registration requests. The module-origin
broker has a separate worker.
Theme selection and private CSS overrides are applied at request time;
private CSS is never part of the public snapshot.

The digest covers the index and each captured filename and its bytes. Browsers
can reuse pinned static assets across launches for up to a year (`private`,
`immutable`, `Vary: Origin`). Editing an asset changes the snapshot URL even
if its version string stays the same. The shell document and ordinary mutable
asset URLs require revalidation; the selected theme and
session responses use `no-store`. Snapshot reuse never authenticates a client.

Installed documents require a dashboard session cookie. The hub associates
that session with each verified installation and its approval before serving
the entry document, including **Use once** and **Open known-good once**.
An update, default change, pin or rollback leaves open tabs connected.
Continue using the original document, snapshot and checked save revisions.
Do not replace the active form, cancel a save or refresh the page in the
background. A change of normal launch destination calls for a dismissible
**Reload** / **Later** notice. Show the name, version and source, warn about
unsaved work and check the destination again before leaving. Switching
products does not transfer an unsent draft to the new installation.

`watchShell(hub, info, render)` in the kit monitors the authenticated
`GET /api/v1/shell/products` inventory after startup. It checks on focus,
visibility, profile choice changes, reconnect and every 30 seconds while
visible. Dispatch `orqella:shell-changed` after an in-tab installation to
check immediately. The initial normal destination is the baseline, so
**Use once** does not prompt to switch back. `await shellChoice(registry, adapter)` uses the same
profile, approval and client compatibility rules as the daemon chooser.
No notice is an authorization to run code: a real launch still rechecks
selection and file integrity, and may show recovery.

Revoking or removing an installation ends all sessions that opened it,
including sibling tabs sharing the cookie. Opening the compiled official
copy alone does not associate a session with the signed official publisher.
Clients should warn about unsaved work before confirmation and tell users
to close affected tabs before signing in again.

When `POST /api/v1/shell/products` signs out its own caller, success is
`{"ok":true,"signed_out":true,"reconnect_required":false}` instead of an inventory. Discard the
administrative view. Do not retry the change. A separate CLI process can
also withdraw trust: the daemon checks for registry changes before requests
and every half second for idle connections. Renewed approval never revives
a previous session.

On a Serve host, `reconnect_required: true` in this receipt or in
`GET /__orqella/session` means stop automatic sign-in and reload into
the daemon-owned reconnect page. The same gate covers recovery, the
compiled UI and bookmarked apps. Close affected tabs before choosing
**Reconnect**. The daemon verifies the current Serve identity again and
returns to the requested URL. Ordinary session expiry and other clients
still use the usual sign-in flow.

A development directory points directly at the files, without a `web/`
wrapper. It needs no manifest; if present, `manifest.json` must be valid
and compatible. Edits do not require re-signing or restarting the daemon.

## CLI

```bash
orqella shell status                 # active version, source, last check
orqella shell check                  # inspect the default's signed candidate
orqella shell update --review ID     # use the exact review from shell check
orqella shell list                   # keys, generations and registry revision
orqella shell repair KEY --revision REV --generation UUID  # signed, exact version
orqella shell install ./bundle.tar.gz # review first; repeat with --approve DIGEST
orqella shell import --id org.example.old --name Old # review old current.json
orqella shell reset                  # embedded default; disable overrides
```

Check the destination machine, product, installation, current and proposed
versions and signed manifest digest. Copy `review` into `--review`, not the
manifest digest. A changed selection, policy or release requires a new check.
The optional background updater performs its own check under the approved
installation's automatic update policy.

Local install accepts an archive or directory. Add `--activate` to **both**
the review and install commands to set the hub default. The approval digest
includes the manifest, activation choice and registry revision. If any
changes, review again. Without `--approve`, `install`, `import` and `publisher`
print a successful JSON preview with `installed: false` and a `digest`.
Inspect the inventory and intended access before repeating with `--approve`
and that digest. Only `installed: true` confirms publication. A mismatched
approval exits nonzero. Updating an existing installation replaces that product's
current release. `import` also accepts a schema 1 archive or bundle path,
retains the original and confers no publisher trust. You can repeat import
with a fresh review, reset to embedded and remove the imported installation
without changing the schema 1 files. `shell change REVISION
'{"action":"select","key":"embedded"}'` changes the default only.

### Connect attestation

Shared-origin Connect requires client `connect`, profile `connect-shared-origin`
and an optional schema 2 manifest field `connect_report`. For admission,
`suite` must be `1`, `status` must be `passed`, `product_id`, `version` and
`tree_sha256` must match the verified candidate, and `checks` must be exactly
`["startup","tab-binding","recovery","reconnect"]` in that order. The suite
version is independent of the kit and daemon. `build` never qualifies a
package. The chooser and launcher recheck the requested generation. A missing,
failed, unsupported or mismatched claim leaves other supported clients usable.
Open the embedded official UI once in Connect without changing preferences.

Run the [kit instructions](../shell-kit/README.md#public-connect) against
the candidate. Attach only the resulting `connect_report` object with
`orqella shell pack CANDIDATE --connect-report REPORT.json --output final`.
Sign the resulting manifest, including the claim. The hub can verify that
claim offline but relies on the approved publisher to have run the tests.

For **unsigned** packages, inspect the report, its tested files and the
shared-origin trust implications. When a report is attached, pass
`--reviewed-connect TREE_SHA256` alongside `--approve DIGEST` or send
`X-Orqella-Reviewed-Connect` on the reviewed package request (including
repairs). Use the report's tree hash, not the compressed archive digest.
For reapproval after revocation or restore include `reviewed_connect` in
the `approve` change with the reviewed generation. Neither possession
of a report nor a restored approval gives a fresh hub permission to run it.

### Signed distribution

For signed distribution, publish `orqella-shell-VERSION.tar.gz`, its `.sha256`,
`ORQELLA_SHELL_V2.json` and its `.minisig` with a trusted comment containing
`version:VERSION`. Use a GitHub release tagged `shell-vVERSION`, or a static
HTTPS directory with `index.json` containing `{"versions":["0.1.0"]}` and
one `shell-vVERSION/` subdirectory per release. Static feeds take up to 100
unique versions, without redirects. GitHub discovery reads up to four pages of
30 releases. Both skip prereleases and build metadata. `shell publisher
PRODUCT SOURCE BASE64_KEY` reviews a binding; repeat with `--approve DIGEST`.
Changing any part of the binding requires separate approval. A GitHub release
without `ORQELLA_SHELL_V2.json` is skipped. Once that file is present the
signature must verify, even to skip an incompatible release. Missing or
invalid signatures stop discovery. A publisher may not replace the contents
of an installed version; publish a new version instead.

## HTTP and fleet

| Route | Purpose |
| --- | --- |
| `GET /api/v1/shell/products` | Privileged inventory, hub ID, default, override policy and revision |
| `POST /api/v1/shell/products` | `{revision,change}`; use `select`, `overrides`, `development`, `check_when_inactive`, `auto_apply`, `pin`, `confirm`, `rollback`, `revoke`, `approve` or `remove` |
| `POST /api/v1/shell/package` | Raw archive; review, then repeat with `X-Orqella-Approve` digest and `X-Orqella-Revision`. To repair, include `X-Orqella-Repair: GENERATION` and the revision on both requests; the entire installed manifest must match. |
| `POST /api/v1/shell/products/{key}/update` | Check an approved installation with `{revision}`. Confirm that exact release with `{revision, apply_manifest: manifest_sha256}`. To reinstall the existing signed release instead, send `{revision, repair_generation: UUID}`. A changed revision or signed manifest prevents installation. |
| `POST /api/v1/shell/publisher` | `{product,repository,key}`; review, then repeat with `X-Orqella-Approve` digest |
| `GET /api/v1/shell/status` | local active shell, update status, config |
| `GET /api/v1/shell/peer-status` | peer statuses (fleet card) |
| `POST /api/v1/shell/check` | check the release repository now |
| `GET /api/v1/shell/check/{node}` | obtain the signed release review on one machine |
| `POST /api/v1/shell/reviewed` | apply only the submitted `{targets:[{node,review}]}` |
| `POST /api/v1/shell/reviewed/{node}` | apply `{review}` on one machine (`local` or a peer ID) |
| `GET /api/v1/peer/shell/status` | peer-facing status |
| `GET /api/v1/peer/shell/check` | peer-facing release review |
| `POST /api/v1/peer/shell/reviewed` | peer-facing exact-release application |

`POST` routes are privileged. Peers authenticate with the existing peer token or
verified Tailscale fleet identity.

`shell status` and the local HTTP status share a projection. `default`,
`product`, `configured_version` and `generation` describe the update target.
`launch` describes normal hub behavior before a client preference:
`default`, `development`, `recovery` or `node_only`. `active` describes
the available hub UI. In recovery it identifies the embedded rescue copy,
which needs an explicit launch. `update.latest` is a candidate only when
`update.update_available` is true. Client overrides and older tabs can
display other releases; use `window.OrqellaShell` in that document.
`config.blocked` explains an
unavailable channel. Peer reports omit paths, source URLs and error detail.

Require `updates.reviewed`. A shell review binds the machine, registry
revision, default installation, generation, publisher, source and exact
signed manifest. `GET /api/v1/update/check/{node}` and the analogous
`/update/reviewed` routes cover [daemon releases](RELEASE.md). Check returns
`review` locally or `result.review` for a peer, only for a verified update.
Display each destination and release before approval. Use only `/reviewed`
for writes. The `/apply` aliases require the same body here, but older
servers may ignore it. Never fall back.

Supply 1–256 distinct targets. Fleet processes peers in batches of four
before the hub. Inspect `local` (null if omitted) and `peers[]` by ID:
`installed` (shell), `accepted` (daemon queued), `skipped` with `reason`,
`failed` or `unconfirmed`. Changes to a review require a new check.
Timeouts do not prove failure. Inspect status before retrying. For daemon
updates match the review, version and hash before reporting success.

## Configuration

```toml
[shell]
auto_check = true      # background check every six hours
auto_apply = false     # never enabled by default
repository = "orqella/orqella-shell"
public_key = ""        # empty uses [update] public_key, then the built-in key

[server]
# web_dir = "~/dev/orqella-shell"   # development only
```

The build embeds the official release public key from
`release/orqella-update.pub`, so an untouched install or a source build verifies
official bundles without any user setup. A configured fork still requires
explicit publisher approval. Installed products use their own binding.

`auto_check` is the master switch. When enabled, the hub contacts the
default's publisher and only those other installations explicitly opted in
under **Shells and recovery → Check even when not default**. This permission
is independent of client preferences. `shell list` and the product inventory
include the last `update` for each installation and generation. The cache
under `shell/checks/` is advisory and is excluded from backups.

`auto_apply` in configuration applies to the embedded official choice.
For installed shells, **Enable automatic installation** authorizes installing
new signed releases when background checks run for that installation. An
update to a non-default product never selects it. For example:

```bash
orqella shell list
orqella shell change REVISION '{"action":"check_when_inactive","key":"INSTALLATION","enabled":true}'
# Use the new revision for a separate decision to install automatically:
orqella shell change NEW_REVISION '{"action":"auto_apply","key":"INSTALLATION","enabled":true}'
```

Rolling back disables automatic installation; checks and manual installation
remain available. Pinning pauses both checks and installation. Revocation
clears both opt-ins. Restore uses the destination's approvals and opt-ins.

`highest_installed` in the product inventory tracks the highest signed
version installed for that binding, independently of retained files. If a
check returns `below_previous_high` (for example `"5.0.0"` when updating
from 2 to 3), show this previous version and require an exact manual
confirmation. Re-enabling automatic installation permits 5 or newer in
this example. A signed version cannot be republished with different content,
even after its generation has been pruned.

**Remove releases** is available after choosing another default, unpinning
and clearing any known-good designation by revoking approval. Revocation
alone keeps the files. Removal deletes the releases, approval and update
permissions. For a signed installation the hub keeps only a hash of the
binding and the version-to-manifest fingerprints in its safety history.
They prevent version reuse and preserve the manual-only rule across a
freshly approved reinstall. They cannot authorize a download. The removal
does not clear browser storage; old client selections cannot reactivate a
removed installation because a reinstall issues a new approval identifier.

See [dashboard release recovery](RECOVERY.md#dashboard-releases) for
conflicting backups, destination-only approvals and offline rollback.

The updater selects the newest release whose manifest covers this daemon's API
range. A newer release that targets a different API range is skipped in favour
of an older compatible one; a release whose signature does not verify aborts
the update instead of silently downgrading. Active checks and the apply path
use the same signature requirement, so a bundle that cannot be installed is
never reported as an available update.

Backups include the registry and referenced generations, plus old packages
for explicit import. Restore checks the staged tree, publisher proof and
destination approvals. Unapproved or revoked content stays disabled.
Repair can target an approved retained generation without promoting it.
If the exact bytes are no longer available, see [partial backup and
destination quarantine](RECOVERY.md#backing-up-with-damaged-dashboard-files).
An omission report never authorizes discarding a destination copy.

The MCP gateway exposes `orqella_shell` in the read profile and
`orqella_shell_update` in the dev profile; applying requires `confirm: true`.

## Security

The shell runs with the privileged session cookie and can install modules,
grant `backend`, and drive sidecars as the user. Treat shell bytes as trusted
code:

- Remote bundles require a minisign signature over the manifest. The daemon
  checks the archive checksum separately, matches the archive manifest to
  the signed manifest and verifies its tree digest. The official public key is
  compiled into the daemon, so users do not configure it.
- The secret key stays offline, like `[update] public_key`.
- The bundle directory is daemon-owned under the data directory. Do not point
  `web_dir` or the bundle store at a module, sidecar, or sync-writable tree.
- A bundle cannot change the serving origin, so cookies, CSP, `localStorage`,
  the module broker, downloads, and app framing are unchanged.
