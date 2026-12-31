# Orqella Shell Kit

`kit.js` is a browser ES module. Copy it into your static build, alongside
your own entry script. `kit.d.ts` describes its public exports. The version
in this archive is independent of daemon, shell and SDK versions.

## Verify a release

Download all three files from the matching `shell-kit-v<version>` release
of `orqella/orqella`. Use the official update public key pinned independently
from a trusted core checkout (`release/orqella-update.pub`). Never use a key
from the download being checked. In a fresh directory, with `set -e` enabled:

```sh
set -e
archive=orqella-shell-kit-0.1.11.tar.gz
minisign -VHm "$archive.sha256" -x "$archive.sha256.minisig" -p /trusted/orqella/release/orqella-update.pub
sha256sum "$archive" | cmp - "$archive.sha256"
mkdir kit
tar -xzf "$archive" -C kit
```

Stop on any error. The detached signature is `$archive.sha256.minisig`.
The exact filename in the signed line binds the version; the hash covers
the runtime, declarations, contracts, examples and conformance runner.
Locally built, unpublished archives have a checksum only until signed.

## Device-local trusted-host checkpoints

`checkpoints.js` and `recovery-store.js` provide optional storage for a trusted
host's own work, such as Build drafts. Module documents use `orqella.viewState`
instead. The store is shared with Surface Host: 256 KiB per snapshot, 128
records and 8 MiB overall, with no silent eviction.

Create one `createCheckpoints({ namespace, verify, notify })` manager per
document. Its `verify(key)` callback must revalidate the authenticated owner,
exact target machine and applicable access; return `{ owner, binding, machine }`.
Use the owner from `GET /api/v1/views/recovery`, never browser-supplied identity.
Bindings compare identity; they are not credentials. `open(key, { schema,
version, restore })` calls verification before and after reading saved state.
The application must validate every field and resource identity in `restore`,
returning false if it cannot accept the snapshot. A rejected copy stays saved.

The returned `save(state, { dirty })` serializes and coalesces writes. Await it
before a submission when recording uncertain delivery, and keep failures
visible. No submission is replayed by the manager. Duplicated documents fork
writable slots; consecutive reloads preserve ancestry until replacement is
acknowledged. Purge epochs reject late writes from suspended documents.

The handle's `saved()` lists `{ id, updated }` for other matching dirty copies
after revalidation. `restore(id)` revalidates again and calls the application's
restore callback with `{ explicit: true }`; automatic ancestry restoration
uses `{ explicit: false }`. Preserve conflicting in-memory work when importing.
An explicit restore does not consume its source until a later complete save
succeeds, and never consumes a source owned by a live window.

`clearOwner()` invalidates all drafts for the verified owner and broadcasts
the purge before explicit sign-out/disconnect. `close()` only releases the
manager; ordinary session expiry and document closure preserve saved work.
`clearCheckpoints(owner)` performs the same purge without opening a document
slot, using the current or last-verified owner solely for local deletion.
The caller owns unload warnings, copy/discard UI, and any restoration chooser.

## First dashboard

### View-owned module transport

`mount(..., { transport })` and `createModuleBroker({ transport, ... })` accept
an optional trusted-host `ModuleTransport`. Its `fetch(path, init)` returns a
standard `Response`; its `socket(path, protocols, { signal })` returns a socket
handle, or a promise for one. Socket events must begin after that promise
resolves, so the broker can attach listeners. See `broker.d.ts` for the handle.

The host binds this transport to one verified writable view. The broker still
filters every path to the assigned module and machine, strips caller authority
headers, bounds responses and passes cancellation signals. Initial documents,
inlined assets, nested documents, HTTP and sockets all use the supplied handle.
Custom-transport mounts require an isolated module origin; they cannot fall back
to direct iframe loading. Pausing cancels pending socket opens as well as active
I/O, and resuming never replays a request or message.

This hook does not supply authorization, renewal or a work-origin deployment.
The connection owner must validate the original identity and document generation
before delivering data, keep its cookies private and honor `redirect: "error"`.
Do not replace global `fetch`/`WebSocket`, share Home credentials with a view or
execute returned module HTML on the connection origin.

For a static ES module build, run `node conformance/boundaries.mjs product
PATH_TO_WEB` from the extracted kit. This optional lint checks literal imports
against the build folder and flags dependencies on the official UI or private
client bridges. It reads source without executing it. Computed imports need
separate review. The lint complements the browser scenarios and does not
establish trust in a dashboard.

Start with `orqella shell init demo --id org.example.demo --name Demo`
or copy `starter/` to `demo/web/` and put `kit.js` there. Use a disposable
`ORQELLA_HOME` and set `ORQELLA_WEB_DIR` to the absolute `demo/web` path
for preview. See the included `SHELL.md` for inspection and packaging.
`contracts/bundle.schema.json` describes the manifest and `shell.json`.
Use one `index.html` with `/assets/` entry URLs and relative imports from
there. Include all runtime files in `web/`; secondary markup is data, not
another executable dashboard. `conformance/assets.test.mjs` exercises
split modules, styles, worker loading, data, images and daemon restart.

For updates and preference changes, call `watchShell(hub, info, render)`
after connecting and rendering navigation. Return value: a stop function.
`render(null)` clears the notice. Otherwise show `notice.label` as text
with **Later** (`notice.later()`) and **Reload**. Only call
`await notice.reload()` after confirming the possible loss of unsaved
work. It returns false without leaving if the choice changed, the offer
was dismissed or the hub is unreachable. Do not auto-reload. See the
packaged Atlas example and `conformance/open-tabs.test.mjs`.

```js
import { createSession, shellReady } from "./kit.js";
const hub = createSession({ onState: state => console.log(state.phase) });
if ((await hub.connect()).phase === "authorized") {
  const info = await hub.describe();
  // Render working navigation and a recovery link here.
  shellReady();
  const nodes = await hub.nodes();
  const modules = await hub.target("local").modules();
}
```

`connect()` removes bootstrap/native proof before checking the cookie. It
exchanges at most once per concurrent group of callers and checks the cookie
again. On resume use `check()`; when leaving call `close()` to cancel pending
requests. Recreate a closed session. A `401` from a target triggers a hub
check, never a replay. Requests use JSON and default to 15 seconds and 8 MiB.
When `connect()` or `check()` returns `locked` with `reconnect_required`,
drop privileged views and reload the dashboard to show the hub's reconnect
page. Do not reauthenticate in the background. The hub requires a fresh
Serve identity check after an affected session loses shell approval.

After authorization, a failed network check puts the session into
`reconnecting`. Leave mounted frames visible. The kit checks the session
again every three seconds while disconnected. `/__orqella/session` returns
`session_revision` for a dashboard cookie, otherwise `null`. This comparison
value is scoped to this hub and session. Never persist it. The kit sends
`X-Orqella-Session-Revision` with API requests; the daemon still requires
authorization and rejects a mismatched revision with 401. A new cookie is
not a continuation of an old tab. Drop privileged content on `locked`.

`mount` emits `paused` and rejects host work while checking. Keep the
notice visible until `resumed`, `replaced`, `unavailable` or `closed`.
After a verified session, the kit reads fresh machine inventories even
when their change cursors match. Only verified documents get `resumed`.
Custom hosts using `observeModule` must call `pause()` on both the channel
and broker in `paused`, then `resume()` and apply new credentials and
context in `grants`. Never retry an interrupted write. Close the session
on `pagehide`; reload a restored history entry on persisted `pageshow`
to establish new handles.

`HubError` distinguishes HTTP status, timeout, cancellation and invalid data.
Keep a visible `/__orqella/recovery` link. A shell has full dashboard privileges.
For the release running in this document, use `window.OrqellaShell.version`
and `.generation`. The latter is `null` for embedded and live development
copies. The hub's configured release or newest update may differ from the
one displayed here. Opening a known-good release once never changes the
selected release.
`shellReady()` dismisses the daemon's startup watchdog for this document.
See `examples/atlas` for a standalone build with `surfaces.js`, target
switching, dashboard edits and explicit grant review.

### Browser contract and private preferences

Use browser ES modules with `fetch`, streaming response bodies, `URL`,
`AbortController`, `MessageChannel`, `TextDecoder` and secure random values.
No build step or package registry is required. `kit.js` alone covers session,
selection and preferences. Add `surfaces.js` with `origins.js`, `broker.js`
and `recording.js` for module views. `apps.js`, `workspace.js` and `admin.js`
are optional; copy their relative imports too. `destinations.js` is the
dependency-free entry-address contract for the built-in Surface Host under
development; see [destination entries](#destination-entries). Distribute the matching `.d.ts`
files alongside the JavaScript for typed consumers. A missing optional
browser or adapter capability is an unavailable action, not permission to
weaken isolation. See the broker section for worker fallback.

`conformance/reader.js` is a typed, read-only example for machine selection
and cancellable inventory reads. Copy it to `web/ui/reader.js` with
`web/kit.js` and load `/assets/ui/reader.js` as a module. Check the extracted
distribution with `tsc --strict --noEmit --allowJs --module nodenext
--target es2022 *.d.ts contracts/*.d.ts conformance/reader.js conformance/consumer.ts`.

`window.OrqellaShell` describes **this document**. Its frozen `descriptor`
contains `api_min`, `api_max`, and the packaged `product` (`null` for loose
development directories). `generation` is null for embedded and development
pages. `/api/v1/info.shell` describes the current hub selection or fallback;
it can differ from this tab after a change, override or one-time launch.
Read `shell.status` for `launch`, `configured_version` and registry revision.
Profiles describe tested UI features. They do not constrain dashboard authority.

```js
const access = await session.availability({
  profile: "modules", node: "studio", targetFeature: "modules.rpc",
  module: "sample", grants: ["storage"],
}, signal);
if (access.state !== "available") showReason(access.state, access.reason);
```

This is an explicit read, not a startup requirement. Each call checks the
served product and client, current hub API, `platform.profiles` and optional
`feature`, then (when requested) target capabilities and matching inventory.
Pass `action` only for a required native adapter method. A browser fallback
does not require a native method. `unknown` means missing or invalid evidence,
`unsupported` a known mismatch, `unavailable` an outage, disabled service or
missing installation, `unauthorized` denied access or missing grants. A locked
session reports `unauthorized`; node-only mode has code `dashboard_disabled`.
Discard results on navigation, update or loss of connectivity. Probe again
after reconnect. Neither a positive result nor a profile replaces live
authorization, review or revision checks. Never try a write to infer support.

`machineLabels(await session.nodes())` adds display labels that include IDs.
Use `createInventory(session)` once per independently navigable view.
`await inventory.select(machineId, signal)` returns the immutable target,
modules, a monotonically increasing generation and a signal that aborts when
this view changes machine, loses session access or calls `inventory.close()`.
Check the signal after follow-up reads such as `target.detail(moduleId, signal)`.
Never use a machine name as an address or transfer a failed destination to
`local`. `target.capabilities()`, `probe()` and `wake()` are explicit calls.

`session.state` is a frozen snapshot. `subscribe(listener)` returns an
unsubscribe function and observes subsequent transitions. On loss of access,
requests are cancelled and permission observers paused or stopped before
listeners run in registration order, then `onState`. Async callbacks are
not awaited. Do not depend on callbacks to serialize writes. Abort each
superseded navigation and check its signal after awaiting work. On `close()`
the session cancels outstanding work and emits `closed` once. Dispose your
own listeners, timers and adapters as well. `request()` accepts same-origin
`/api/v1/` paths. Successful bodies must be JSON or empty (204). Both declared
and streamed lengths are checked. `HubError.code` distinguishes `size`,
`invalid_response`, `timeout`, `network`, `cancelled`, `stale` and daemon
errors. Inspect `status` for HTTP failures; keep `details` private.

The optional `contracts/client.js` and `contracts/client.d.ts` are generated
from the daemon operation registry. Keep them one directory beneath `kit.js`.
Use `call(session, operationId, options)` to bind HTTP verbs, scoped paths and
wire formats. Pass raw identifiers in `params` and query strings in `query`.
Only dashboard operations are callable. Callers must opt into every retry;
reconcile ambiguous writes with a read. File operations require a byte
limit and `onChunk`. The transport awaits each chunk handler and shares a
single deadline across the complete transfer. An aborted request, rejected
handler, wrong range or incomplete body invalidates the temporary output.
Only publish it after successful completion.

`contracts/openapi.json` describes the session check and dashboard HTTP API.
See [the wire guide](shell/WIRE.md) for ordering and error rules,
`contracts/protocols.json` for structured-clone envelopes and client modes,
and `contracts/host-methods.json` for dispatch, grants and result projections.
`contracts/operations.json` also inventories other audiences for routing audits;
it is not an allowlist. The client excludes retired paths and aliases. Response
records may grow: preserve extensions, distinguish absent fields from `null`,
and treat unknown actions as unsupported. A 200 response can still contain
an RPC denial, skipped target, partial sync, pin conflict, or committed write
with `sidecar_error`. Validate identity and inspect each outcome. Do not repeat
a committed mutation to restart a sidecar. On 409 or 428 read the current
object and review it. Missing optional fields never convey approval.

For `products.publisher` preview the channel first; after explicit review pass
`review: {digest}` with that channel. For `products.package` preview the gzip
bytes and pass `review: {digest, revision}` with identical bytes after approval
(`repair` is an optional exact generation). The two proofs are not interchangeable.
If `manifest.connect_report` is present, show it to the user. Require explicit
review of the unsigned claim and shared-origin trust, then also set
`review.reviewedConnect` to its `tree_sha256`. Reapproving a retained local
release uses `reviewed_connect` in the `approve` change. Check
`connect_attested === true` on the exact release before offering it on
shared-origin Connect.
Each active JSON request and successful JSON response has a synthetic
`examples` entry and at least one `x-invalid-examples` case. These illustrate
wire shapes; sample identifiers, digests and codes cannot authorize actions.
`conformance/check-http.mjs` checks examples and live exchanges in memory
against the extracted schemas with Python `jsonschema==4.25.1`. Set
`ORQELLA_TEST_DAEMON` and run `node --test conformance/check-http.mjs`.

```js
import { call } from "./contracts/client.js";
const modules = await call(session, "nodes.modules", { params: { node: "studio" }, signal });
const receipt = await call(session, "nodes.export", {
  params: { node: "studio", id: modules[0].id }, signal,
  limit: 64 * 1024 * 1024, timeoutMs: 120000,
  onChunk: (bytes, active) => writeTemporaryChunk(bytes, active),
});
```

`session.stream(path, options)` exposes the same bounded reader for ZIP
exports and downloads. Download ranges use `{range: {start, end}}` in
inclusive bytes, with optional end. File errors never include the URL
or upstream body. Keep the ticket and all paths inside the trusted host.

```js
import { createPreferences } from "./kit.js";
const prefs = createPreferences({
  product: "org.example.dashboard", hub: info.config.machine_id, target: node.id,
});
const stop = prefs.subscribe(key => {
  if (key === null || key === "compact") renderCompact(prefs.getItem("compact") === "1");
});
// On user action:
const durable = prefs.setItem("compact", "1");
// On teardown:
stop();
prefs.close();
```

Omit `target` for hub-wide presentation choices. `installation` defaults to
the daemon-provided installation key. Use `area: "session"` for tab storage.
Missing hub or installation identity, blocked storage and quota failures
use memory only. A false write or removal result means **not durable**.
Other-document invalidations report a key, or `null` on clear. Reread the
value; events can arrive after subsequent writes. An unsaved in-memory
change wins in this tab until saved or closed. `close()` releases listeners
and memory without deleting durable preferences. These keys prevent
accidental collisions, not access by other privileged code on this origin.

The kit persists nothing implicitly. Never store raw inventories, proofs,
grant or socket credentials, private routes, handoffs or Build prompts.
After a private deep link, remember at most a machine and module ID and
offer an explicit restart at the module root. Use the workspace API for
shared documents, pins and recents; private drafts have their own shelf.

### Hub setup and Build settings

`admin.js` exposes `completeOnboarding(hub)`, `setAudit(hub, enabled)`, `installOpenCode(hub)` and
`saveBuildAgent(hub, info.config.agent, {timeout_secs: 300})`. These are
independent, explicit actions. Check `info.platform.features` for
`config.agent.checked`. Keep the displayed snapshot until confirmation
and use the returned masked `agent` for the next edit. A new command or
preset needs fresh arguments and environment values in place of hidden
credentials. See `SHELL.md` for removal and conflict handling.

Reading `hub.describe()` reports the machine ID, agent availability, preset
detection during setup, audit setting and hub-wide onboarding completion.
Completing onboarding dismisses it for everyone on this hub. Never complete
it just because the user selected a shell. Installation reports include
`opencode.installed`, `service_running`, `actions` and `warnings`; a missing
service does not mean the binary failed to install.

### Reviewed updates

Use one `updateAdmin(session, kind, info)` per operation, with `kind` set
to `"daemon"` or `"shell"` and `info` from `session.describe()`. `status()`
and `peers()` read the hub and fleet. The active shell can differ from the
default installation, the shell loaded by this tab and the native client.

```js
import { updateAdmin } from "./admin.js";
const updates = updateAdmin(hub, "shell", await hub.describe());
const checks = await updates.checkFleet(["local", "studio"], signal);
const ready = checks.filter(item => item.available);
// Render each machine, product, installation, version change and manifest
// plus any skipped/failed checks. Submit only after user confirmation.
if (ready.length && await confirmReleases(checks)) {
  const results = await updates.applyFleet(ready, signal);
  for (const result of results) showOutcome(result.node, result);
}
```

For one machine, `check(node, signal)` then `apply(review, signal)`.
If `review.belowPreviousHigh` is present, show that previously installed
version prominently. The offered update requires manual approval even if
the user has enabled automatic installation.
Keep the returned immutable object. Copies, repeats and cross-client
submissions are rejected. The daemon rechecks the signed release. On
`accepted` or a lost daemon receipt, `wait(review, {signal, onReconnect})`
polls without resubmitting, ignoring unrelated status records. Report
`pending_restart` separately: restart that daemon and run `orqella update
apply` to confirm. An expired session needs a fresh unlock. For uncertain
shell writes check the destination version first. Offer reload after a
confirmed installation and keep `recovery` available via the adapter's
document URL. See `SHELL.md` for the wire fields and stale-review policy.

### Hub themes

Use `themeCatalog(info)` with the result of `hub.describe()` or call
`await themeAdmin(hub).catalog()`. The snapshot includes ordered `themes`,
`selected`, `overridePath`, the edit `revision` and a public CSS `stamp`.
Keep the snapshot that supplied the picker. A null revision means read-only.

```js
import { themeAdmin, themeCatalog, reloadTheme } from "./admin.js";
const themes = themeAdmin(hub);
let palette = themeCatalog(info);
async function refresh(signal) {
  const next = await themes.catalog(signal);
  await reloadTheme(document.querySelector("#palette"), signal);
  palette = next;
  const theme = next.themes.find(t => t.id === next.selected);
  for (const view of views) view.update({ theme: { ...theme, stamp: next.stamp } });
}
const stop = themes.watch(() => palette, refresh);
```

`watch` checks for public changes on focus, visibility and every 30 seconds
while visible. Return `null` while editing; otherwise return the same snapshot
until a successful refresh. Stop watching on session closure. Call `refresh()`
explicitly after editing the private override. `reloadTheme` preserves CSS
order and keeps the original link on failure. Atlas demonstrates a live swap.

After an explicit choice use `await themes.select(palette, id)` then refresh.
`await themes.generate(palette, prompt)` starts a job; poll `themes.status(job.id)`
while queued or running. The daemon publishes and conditionally applies the
theme even if the tab closes. On success refresh the picker, **without**
calling `select`: `applied` records a successful selection, `superseded` means
someone chose again, and `save_failed` means the theme is installed but saving
the selection failed. Read the current state after a conflict or uncertain
write; never retry a mutation automatically.

For module forms, render `settingsFields(module)` from `admin.js` using
`module.config` and the field defaults. Only expose Save for rows with a
`config_revision`. Call `saveModuleSettings(target, module, {compact: false})`
with edited fields. It verifies support on the selected machine and returns
the updated `module` and optional `sidecar_error`. Keep the editor's original
revision through errors, re-read on conflict, and never silently resubmit.
Atlas demonstrates all four input kinds and a local reset.

`hub.nodes()` and `hub.target(id).probe(signal)` return machine lists.
Distinguish `access_denied` from offline. Pass an abort signal to
`target.wake(signal)` and subsequent probes, and discard a cancelled result.
`admin.js` provides `directStatus(hub, "refresh" | "enable" | "disable")`
with a separate `serving` flag. For manual pairing use `startPairing(targetHub)`
and `connectPairing(sourceHub, {code, target_url})`. Treat the code as private.
Review `pairedDevices(hub)` and confirm the machine ID before calling
`revokePairing(hub, info, device)`. If the result is uncertain, refresh the
list. Keep a `revocation_pending` row visible for a confirmed retry with its
new revision. `cleanup` means access is blocked; `unsaved` means restarting
may restore access. A different pairing with the same machine ID requires a
fresh review. See `SHELL.md` for the disconnect boundary.

`dispatchModuleRequest` translates peer links with `target.launchTarget`.
For `modules.wake`, display the supplied `node`, call `start(signal)` once
with a cancellable signal, and return `true` only when online. Do not switch
machines there. `modules.open` receives the verified hub-relative `node`,
`module`, `path`, and optional `woke`. Check that the page exists and is
enabled before changing selection. A hub-local launcher can request ordinary
`wake:true` in `modules.open`. See Atlas for both flows.

Use the module inventory snapshot that authorized the document. With
`modules.permissions.live`, `grant_ids` identifies the lifetime of each
enabled grant. Pass `instance_id` even on permissionless RPCs to reject
requests that arrive after a replacement or disable/re-enable. Never copy
these identifiers into the module context. `dispatchModuleRequest`
forwards the snapshot to the owning daemon and checks the original grant
before disclosing a picked path or recording. Never retry a rejected write.
An accepted agent job may still be running. Only its initiating installation
may inspect it by ID. See `conformance/lifecycle.test.mjs`.

`mount()` watches `modules.permissions.watch` targets. Grant and config changes
update all open documents in place. For `replaced`, leave the disconnected
view visible and offer Reopen. Warn about unsaved work, await
`event.review(signal)` and mount the returned inventory entry at `/` only
if the offer is still current. `unavailable` closes the document. Custom
hosts can use `observeModule()` and must release the observer with the view.
For a custom frame host call `channel.update(context, module.grant_ids)`
on initial delivery and on every change. Use the `request` callback's signal
as the `signal` for `dispatchModuleRequest`. A withdrawn or replaced grant
aborts its own work, including a running recording. Other permissions and
the document stay live. The second argument stays private to the channel.

Set `instanceTabs: true` on `mount()` only if the host handles the optional
`orqella:instance-tabs` presentation channel. A page also needs an `instances`
handler and `[instances] navigation = 1` to receive `context.instances.tabs`.
Keep each machine's module in its own mounted document, including in a
standalone group. Tab presentation never grants access to another machine.

A temporary peer outage pauses only its views. When the hub confirms loss
of access, `unavailable` includes `withdrawal: "denied" | "removed"`.
The corresponding `observeModule` callback receives that reason directly.
Close affected documents, explain why and offer **Open this hub**. Do not
automatically select a local equivalent or reopen a returning peer. For
machine selectors `targetWithdrawal(nodes, id)` interprets a fresh hub
machine list; `online: false` alone is not withdrawal.

On a `modules.surfaces.resume` peer, `resume_id` attests to the machine,
enabled installation, provenance and code. `observeModule()` accepts fresh
grant and instance IDs after a verified restart without losing document edits.
Only new calls use them. Never replay a request, reconnect a socket on behalf
of a module, expose `resume_id` to a module or use it to authorize requests.
Changed or unverifiable installations require Reopen. Use `moduleIconUrl()`
for inventory images and `moduleFrameUrl()` with a per-document origin policy
and fresh nonce when implementing custom frame hosts.

`hostMethods` in `surfaces.js` lists protocol-1 methods, grants, dispatch
route and required callback (`{mount}` means the validated proxy ID).
Use `HostHandlers` in `surfaces.d.ts`. Check `caller.signal` before changing
selection or delivering a result; abort pending prompts when it fires.
`caller.documentSignal` identifies the longer-lived document for fullscreen
and recording. `dispatchModuleRequest` accepts a shorter `timeoutMs` than
its 310,000 ms maximum. A timeout never triggers automatic retry.

Pass `download: createDownload()` in `handlers` for browser, Desktop,
Connect and native delivery. An absent handler fails before the daemon
prepares a ticket. The kit checks its machine, route, ID and metadata,
then hands it to exactly one delivery mechanism. Success means requested,
not saved. Do not log tickets or return them in errors, events or metadata.
The archive includes `contracts/host-methods.json` for non-kit hosts.

### Module administration

Use `moduleAdmin(hub, nodeId)` from `admin.js`. `inventory()` and `catalog()`
are separate reads. Use an explicit target, even for `"local"`. Example:

```js
const admin = moduleAdmin(hub, nodeId);
const review = await admin.preview({ action: "install", url: gitUrl }, signal);
// Your UI must show machine, source, signer, digest, permissions and changes.
if (await confirmChange(review.node, review.plan, review.approval)) {
  const result = await review.apply({ approveOnce: review.approval });
  if (result.sidecar_error) showStartupProblem(result.sidecar_error);
}
```

Apply once. A non-null `approval` is for that release only. A signer change
at one Git URL keeps settings and data but resets all grants. A source change
starts fresh. Never include a review in bulk confirmation unless `bulkEligible`.
The kit checks target capabilities and never falls back to an automatic write.
An `unconfirmed` result means read inventory and history before considering
a new preview. A returned `sidecar_error` means code or settings were saved.

`history()` separates `code` and `retained`. Preview `restore` for code;
confirm `restoreData(record, module)` separately, showing both sources.
`remove(module)` keeps data. `deleteData(record)` permanently deletes just that
retained copy. `checkpoint` commits locally; `exportPath` downloads signed code
only. `importZip` takes `Uint8Array` on the hub only, requires a trusted key,
and never replaces an installed module. Logs are privileged; never send them to
module frames. See `admin.d.ts` and Atlas → Software.

### Build workshops

Keep one `buildWorkshop(hub, nodeId)` from `admin.js` per machine and session.
Read `options(signal)` on that machine; `null` identifies the old automatic-only
route. A failed probe is not permission to start an automatic build. `list()`
returns private job snapshots. Never put prompts, paths or session IDs in
shared recents. Poll only while needed and abort reads on navigation.

```js
const builds = buildWorkshop(hub, nodeId);
if (await builds.options(signal)) {
  const job = await builds.start({ prompt, review: true }, signal);
  showProgress(job);
}
// Later, after selecting a pending review from builds.list():
const review = await builds.compare(selected, signal);
if (review.apply && await confirmFiles(review.data)) await review.apply();
```

Show omitted files and the workshop path, not just the visible diff.
Approval is one-use and covers the complete staged tree. On stale or uncertain
writes, refresh history before another decision. Check `installed` even on
failed jobs: backend startup can fail after publication. Use `conversation(job)`
for a fresh viewer destination; opening a viewer never resubmits a job.
For edits pass `moduleId`; for repairs pass `repair: selected` with the
original target and keep review enabled if the original required it.
`recover(job)` validates a review job without installing. Otherwise it can
install immediately. Confirm first. `clearFinished(jobs)` requires advertised
`clear_finished` and skips protected work. `discard(job)` is individual and
deletes the inactive workshop. Check for a still-running external agent first.

### Shared dashboards

Use `workspace.js` and its declarations with a connected session. Render
`readWorkspace` results without writing. Keep the exact document the user
edited, including unknown cards, per-profile revisions and extensions.
Do not build a replacement list from a filtered inventory.

```js
import { readWorkspace, prepareEdit, saveEdit, cardKey } from "./workspace.js";
const shown = await readWorkspace(hub);
// On an explicit change to the selected card:
const edit = prepareEdit(shown, dashboardId, {
  visible: { [cardKey(nodeId, moduleId)]: false },
});
const { document: saved, copy, deletionPaused } = await saveEdit(hub, edit);
```

`prepareEdit` accepts a name or visibility patch (`null` removes one
override), `{create: true, name}`, `{deleteConfirmed: true}` after confirmation,
or one profile patch such as `{profile: "mobile", layout: {order: movedKeys}}`.
Only listed slots move. Use `null` to remove one size or position. A write
that races another editor rebases definitions, pauses unsafe deletes or
creates a named conflict copy. Show that outcome. If the hub lacks atomic
copy support, keep the edit and ask for an update. For offline retries store
the prepared edit, including its copy ID, under the verified hub, product
and target. Reuse it only in that scope, and discard it only after confirmation.

Full-list editors call `mergeDashboards(base, local, remote)` with the three
definition lists. If `orderConflict` is present, save unrelated edits in
`dashboards` and show the hub order. Keep the proposed ID list locally.
Offer **Dismiss** and **Apply my order**. Preview with
`orderDashboards(reviewed.dashboards, orderConflict)` and submit with
`reviewed.revision` only after the click. Reconcile another 409 as usual.
The helper leaves new dashboards in place and cannot reintroduce deleted IDs.

After checkpointing an unsaved layout, `session.flushLayout(id, profile,
revision, layout)` can attempt a final write on page exit before closing the
session. It requires a verified session revision and skips bodies over 64 KiB.
This is not an acknowledgement. Retain the draft for normal reconciliation.

`dashboardCards(dashboard, inventories, layout)` accepts a map of machine IDs
to checked `hub.target(id).modules()` arrays. Use each result's `key` in the
grid and its `node` and original `module` for `mount`. A null module is an
unavailable slot. Keep one handle per key. The selected machine controls
ordinary pages, not board visibility. Only local defaults are implicit.

Use `syncFleetDashboard(hub, saved, dashboardId)` for **Sync**. It requires
`dashboards.sync.fleet` and preserves sources and unavailable references.
`syncDashboard(hub, saved, dashboardId)` is the older **Use local modules**
template operation. Never use it as an automatic fallback.
Resolve unsaved work first and show per-machine `peers` outcomes. Never call
internal peer routes. See `SHELL.md` for visibility, profile and recipe rules.
If `report.retry` is present, offer
`retryDashboardSync(hub, dashboardId, report)` for the failed machines.
Replace the report after each attempt. On HTTP 409, refresh and review
before starting a new Sync to all machines. No automatic retries.

Use `draftShelf({hub: info.config.machine_id, product, target: node.id})`
from `workspace.js` in a daemon-hosted document. The default installation
comes from `window.OrqellaShell`. Save **before** the request with
`const {record, durable} = shelf.save(edit.copyId, edit)`. A false `durable`
means this tab is the only copy. Call `shelf.clear(record)` after confirmation;
a stale acknowledgement cannot clear a newer token. Keep each writer on its
own key. Offer `downloadDraft(record)` and retry with `record.data` if a
conflict copy exceeds 50 dashboards. Use `shelf.list()` to offer recovery
after a restart. Private drafts include the editor's base document.

### Destination entries

`destinations.js` describes version 1 independent-view addresses. The contract
is available in the kit. The daemon hosts local/verified remote modules, boards and
forwarded apps, but the full host-services contract and feature advertisement are not
complete yet. Call `supportsDestinations(info)` before offering
links; it requires `views.destinations.v1` in `info.platform.features`.

- Module: `{version: 1, hub, kind: "module", node, machine, module}`.
- Board: `{version: 1, hub, kind: "board", board}`.
- Forwarded app: `{version: 1, hub, kind: "app", node, machine, mount}`.

`hub` and `machine` are durable machine IDs. `node` is the route on that hub;
`local` requires `machine === hub`. Boards belong to the serving hub and keep
their own per-card targets. Labels are resolved from live inventory.

`destination(value)` returns a validated frozen copy. `destinationPath(value)`
encodes a same-hub `/__orqella/view/v1?...` path. `readDestination(pathOrURL)`
decodes it; extra fields, duplicate query keys, URL credentials and fragments
are rejected. Consume bootstrap fragments through the session layer before
parsing an entry. Private paths, handoffs, credentials, drafts and instance
state are deliberately not part of bookmark addresses.

`matchesDestination(value, {hub, node, machine})` compares independently verified
identity. It does not verify a remote host, grant access or check the selected
module/board/mount. Hosts must separately validate live identity, availability,
installation and permissions before loading a view. Never retarget a stale
bookmark to `local` or to a similarly named computer.

### Pins, recent destinations and changes

Create one `const activity = createActivity(hub)` per connected session
using `workspace.js`. `readPins()` returns `{pins, patch, revision}`.
For `key = pinKey(node.id, module.id)`, use
`activity.updatePins({[key]: Date.now()}, {[key]: revision})` to pin, or
`null` in the first map to unpin. Keep each edit's original revision.
`conflicts` names skipped keys. Display the hub choice and offer a button
to apply that edit using the returned revision. A rejected save has not
been confirmed; preserve pending changes.

`createPinQueue(activity, shelf, {cached, changed, failed})` handles this
ordering with a dedicated `draftShelf` (use `target: "pins"`). Call
`refresh()` on launch and reconnect. Render `changed({visible, conflicts,
pending, snapshot})`; cache only non-null confirmed snapshots, never the
optimistic `visible` list. `change(key, value)` returns false if the edit
is only in memory. Call `dismiss(key)` to keep the hub choice, or
`change(key, value, reviewedRevision)` after explicit user action.

`activity.record({kind: "module", node: node.id, id: module.id})` accepts
only identifiers for modules, dashboards and Build jobs. `recent()` returns
up to 20 newest distinct destinations. Resolve against the current inventory;
never infer a fallback machine or store a private path. `clearRecent()` is
ordered after prior writes and clears this hub for **all clients**.
`history()` reads a separate, local-only change feed. Show `partial`,
`truncated` and `audit_enabled`; reviewing history never applies a change.

### Hosting a module

Copy `surfaces.js`, `origins.js`, `broker.js` and `recording.js` alongside `kit.js`.
Import `mount` from `./surfaces.js`. Pass a connected session, one machine
from `hub.nodes()` and a module from **that target's** inventory:

```js
const view = mount(container, { hub, node, module, surface: "overview", theme });
view.update({ theme: nextTheme });
// When the card is removed or the user changes target:
view.dispose();
```

Each handle has a separate frame, nonce and private message port. `navigate`
starts another document; disposing closes the channel and aborts requests.
The host passes one machine in `context.nodes`, never the full hub list.
Even modules with `nodes.read` must use `nodes.list` for wider discovery.
Settings height hints are bounded to 200–20000 pixels; the UI decides how
to apply them. An unavailable host action rejects rather than granting access.

For microphone support, import `createMicrophone` from `surfaces.js` and
pass `microphone: createMicrophone()` to `mount`. A dashboard may share one
controller across its mounts and call `cancelAll()` on navigation. Recording
ownership is per document. The kit checks the current `media.record` grant
before prompting, again after consent, and before returning audio. At five
minutes or 20 MiB it stops the tracks and rejects the clip. No partial audio
is returned. The SDK cannot access the stream.

Use `createFullscreen({ changed })` once per shell. Pass its `request` as
`handlers["shell.fullscreen"]` and call `dispose()` at teardown. The caller's
document owns the transition. `changed` is for shell layout, for example
temporarily hiding navigation while the window is fullscreen.

For `external.open`, call `openExternal(url, { frame, signal, offer })` from
`surfaces.js` with the actual originating iframe and the caller's signal.
`offer({ host, open, dismiss })` renders the host as text and wires two
shell buttons. Return a function that removes the prompt. Call `open()` only
from an explicit user action. If it returns false, show an error and keep
Dismiss available. Do not replay an automatic launch or replace the target of
an existing button. The prompt expires when the document closes. Use the
same policy for external conversation viewers. See Atlas's `draw` example.

For folder selection, provide a `handlers["system.pick_directory"]` function.
Show the resolved `node` and require a user choice. Use `title` and `start`
as hints only. Call `await verify(signal)` before each subsequent listing.
Close on cancellation or when the caller signal aborts. Return `{ path }`
or `{ cancelled: true }`. The kit rechecks the grant before disclosure.

Protocol 1: verify the source window, origin and nonce on `orqella:frame-ready`.
Send `orqella:init` with a transferred port and no context. Send
`orqella:context` on the port. An SDK announcing `documentId` acknowledges
the first context with `orqella:context-ready` and the frame nonce. Ignore
repeated announcements for that document. A new document gets a new channel.
Older protocol 1 SDKs omit the ID and receipt. On the port, match
`orqella:request` by nonce and unique pending ID (up to 64 concurrent);
return `orqella:response` with that ID and either `ok: true, result` or
`ok: false, error`. Context updates use the same port. A late `load`
can ping the SDK but must not discard an established channel.

`mount` reports `loading` and advisory `progress` (`loaded`, `announced`,
`context`). `loaded` may be absent or arrive late. `ready` means the
document acknowledged context, or the host sent it to an older SDK.
This does not mean app-specific data has loaded. A single 15-second startup
deadline emits `timeout`; a late receipt still emits `ready`. Keep edits
visible, dismiss retry UI on readiness and let the user decide whether to
restart at `/`. `surfaceStartup()` provides the same lifecycle for custom
hosts. Worker bootstrap failures report `error` without private URLs.

The private `orqella:context` envelope advertises `recoveryShortcut: true`
when the daemon offers a recovery dialog. `orqella:focus` carries only a
boolean `focused` and nonce. The only reserved module chord, Ctrl/⌘+Shift+.,
sends `orqella:recovery` with a nonce. `openModuleChannel` checks the live
port and the daemon verifies the focused frame, then asks the user before
leaving. `mount` exposes these as `focus` and `shortcut` events. They are
advisory; never authorize an operation or navigate on a module's word.
No typed text or raw keyboard events cross the channel.

### Application launches

Copy `apps.js` beside `kit.js` and import `presentApp`. Supply the daemon's
app payload to `presentApp(payload, {hub, info, adapter: hub.adapter, signal, show})`
where `info` is the result of `hub.describe()`. This checks `apps.access`
and obtains a single-use launch code using the dashboard session. For custom
presentation `authorizeApp` returns the one-use URLs; `resolveApp` alone
only computes addresses and does not authorize them. Keep these results
out of module replies, storage, diagnostics and history.
`show({title, origin})` must return a connected, empty iframe. Use a separate
launch controller: abort on replacement, session loss or navigation, but
allow the app to outlive the module that launched it. A native `openApp`
owns the launch instead of calling `show`. Never try both on failure.
When `adapter.appWindows` and `adapter.openApp` are both present, keep the
launcher mounted and omit `onNative` and `onReturn`. An accepted app lives
in its own native window or retained work view until closed or its connection
session ends. Launcher navigation, reload or closure does not own accepted
views. Aborting after acceptance detaches callbacks without closing that view.
For a native app that takes over the dashboard, pass
`onNative({title, origin})` to release the launcher after native
acceptance. Supply `onReturn()` for browser Back or native Close and
abort the launch controller there. Return to the preceding dashboard
or shell view; a module page may auto-launch, so offer **Reopen module**
and **Home** instead of mounting it automatically. Forward never replays
the app. The kit calls `openApp(app, signal, onClose, confirmHandoff?)` with
a signal that remains live after acceptance. `app` contains `{title, url,
handoff}` and, for a verified focus-capable adapter, the exact `destination`.
Invoke `onClose` only for that request. For a handoff the adapter must advertise
`verifiedHandoff: true`, wait for native load, then await `confirmHandoff()`
exactly once. Only `true` on a still-live request permits opening the
destination.

When an adapter provides `focusApp(destination, signal)` and the hub advertises
`apps.destinations.v1`, `presentApp` resolves the app and re-reads
`GET /api/v1/apps/destination?node=...&mount=...&machine=...` before focusing or
issuing a grant. The expected machine is `payload.expected.machine`, otherwise
`info.config.machine_id` for `node: "local"` or `payload.node`. Validate the
response `node`, `mount`, `host`, `url` and `expected` against the original
payload and any `payload.expected`. The verified destination contains exactly
`{hub, node, machine, mount, host, binding}`: `hub` is the serving machine,
`machine` is the absolute target machine, and `binding` is 64 lowercase hex
digits. Verification errors and mismatches reject without a grant or legacy
fallback. A focus hook without `apps.destinations.v1` rejects `unsupported`.
Adapters without `focusApp` keep the existing flow.

Only an ordinary root launch — no handoff, no nonempty `path_template`, `path`
absent, empty or `/`, and `duplicate !== true` — calls `focusApp` through the
existing 15-second client deadline. Only literal `true` means the existing
exact app was focused: call `onNative({title, origin})` and return without
requesting `apps.access` or calling `openApp`. Literal `false` proceeds to one
fresh launch. Errors, timeouts, cancellation and other results reject without
minting a grant or falling back. Private paths, non-root templates, handoffs
and `duplicate: true` bypass focus. The fresh verified `expected` binds the
subsequent `POST /api/v1/apps/access` request, and native `openApp` receives the
verified `destination` so it records that exact binding.

The kit substitutes `{server_key}` in `path_template` after resolving the
final origin. It uses a separate, temporary frame for a one-time handoff.
Load and the hub's `apps.handoff` delivery confirmation share a 15-second
deadline. With custom presentation, call the returned `confirmHandoff(signal)`
after load and enforce that same deadline. On failure or `handoff_timeout`,
close the temporary view and remount the launcher only on an explicit Retry.
Do not persist or replay either URL. The hub checks proxy delivery, not the
app's login decision. See `examples/atlas/site/atlas.js`.

`window.OrqellaClient` is installed before any dashboard script. Adapter
1 describes `client` and optional capabilities (see `kit.d.ts` and the
[client adapter rules](shell/WIRE.md#client-adapter-1)). A direct
browser needs no global. The Desktop gateway exposes `resolveApp`,
`registerFrame`, `notify`, `fullscreen`, `settings` and `openExternal`.
Use the exact registered window and origin for application notifications.
Dispose registrations before reusing an iframe. Resolving an origin only
receives `{mount, node, host}`, never a handoff, path or session proof.

### Permission review

Pass the inventory entry into `permissionReview(hub.target(nodeId), module)`
from `surfaces.js`. Render `rows`, `removed`, `tools`, `policyChanged`,
the command, requested read paths/network access and **effective** sandbox
on the named target. The OS or daemon can disable a requested sandbox.
Show `readOnly` when nonempty. Only check existing grants by default.
Show `backendNotice` when present. Disable rows marked `unavailable` and
leave them unchecked. An unsupported sidecar (`backend_supported: false`)
cannot be restarted or granted backend or MCP access. The daemon strips
those grants on restore and requires a new review if support returns.
`backend_platform` identifies the target, even on a peer. Missing support
metadata means unknown. Do not infer it from the browser OS.

After explicit user action, call `review.save(selectedNames, { signal,
acknowledgeUnsandboxed })`. Acknowledge only with informed consent for
that backend. Never save merely because a dashboard opened or refreshed.

`modules.permissions.reviewed` uses the inventory's `permission_revision`
and `POST /api/v1/nodes/{node}/modules/{id}/permissions/reviewed` with
`{permission_revision, permissions, sandbox_acknowledged}`. A revision is
an opaque concurrency check, not authorization. A replacement, daemon
restart or competing save invalidates it (409). Reload and review again
after errors, including a timeout. A successful save with `sidecar_error`
means the grant was committed but startup failed. Refresh inventory and
show the error with access to the log. Older peers without a revision are read-only for this
operation. Do not retry through the unverified API.

### Public Connect

Declare both `clients: ["connect"]` and profile `connect-shared-origin`
in addition to your other supported clients and profiles. Run the gateway
suite before publishing. This deployment puts the controller, shell,
modules and forwarded apps on the **same website origin**. Use it only
if you trust all of them and the other hubs open on this origin. They can
access shared browser storage and each other's documents. Independent
transport routing, nonce checks and a private port do not sandbox untrusted
JavaScript. Apps requiring their own worker or independent browser storage
are unsupported here. Other clients retain their own origin policies.

Use a local copy of the [Connect website](https://github.com/orqella/orqella.io)
containing `connect/` and `connect-sw.js`. Follow [Run a candidate offline](#run-a-candidate-offline)
to configure Chromium. From the extracted kit:

```sh
export ORQELLA_CONNECT_SITE=/path/to/orqella.io
node conformance/run.mjs "$DAEMON" "$ARCHIVE" core,connect-shared-origin navigation.json > result.json
node -e 'const r = require("./result.json"); if (r.status !== "passed" || !r.connect_report) process.exit(1); console.log(JSON.stringify(r.connect_report))' > report.json
"$DAEMON" shell pack "$ARCHIVE" --connect-report report.json --output final
```

Suite 1 runs the public controller and worker with simulated tailnet transport.
It checks startup, independent tab bindings, recovery and explicit reconnect
after losing a binding. A prospective manifest is staged only inside disposable
homes to exercise real admission when the candidate has no report. Re-run
against the final archive: existing evidence must match exactly and the runner
installs that archive directly. Start with a report-free build to renew stale
evidence. The runner emits `connect_report` only if the whole requested run
passes. Package the **same files** and sign the final
manifest. The daemon verifies product ID, version, tree, suite, status and
ordered checks offline; it relies on your honesty about the results. A profile
declaration alone never qualifies an installed dashboard. The embedded
official UI remains available for a single launch.

Use the frozen `OrqellaClient` supplied before startup. Never infer shared
hosting from a URL. Map same-origin document links (including recovery and
the embedded UI) with `adapter.documentUrl?.(href) ?? href`. The kit maps
module and app navigations for you. Keep API paths root relative. The
gateway binds each document to one tab's transport and strips its routing
parameters upstream. Never save, copy or log marked URLs. Reconnect on
binding loss; no action is replayed through a different tab.

### Isolated module origins and broker 1

Use the target inventory's `browser_origin_id` unchanged. Each mount creates
a fresh origin partition. On supported loopback browsers a declared provider
selects an isolated origin. `moduleOrigins=1` opts in other modules locally;
`moduleOrigins=0` disables isolation. An adapter can supply `moduleOriginSuffix`
and require isolation with `requireIsolation`. If required and unavailable,
mount fails. Outside public Connect only a distinct assigned origin
receives `allow-same-origin`.

The daemon supplies `/module-bootstrap.html`, its script, the service worker
and the page bridge. Validate the assigned origin, window, nonce and module.
`orqella:module-bootstrap` transfers a reply port and names the surface, node
and page path. Reply with `orqella:module-document` and `html`, or
`orqella:module-error`. With `inline: true` bundle scripts, styles, relative
assets and one level of static nested HTML. The bridge then transfers
a different port in `orqella:module-broker`; the SDK channel stays separate.
Each partition has one active bridge. After worker replacement the original
document registers again. Nested documents use that bridge; do not retry
requests through another window. A missing bridge fails with 503.

Opaque frames use the SDK channel for child HTML. Advertise `nestedPages`
on the private context. `orqella:nested` carries a nonce, request ID and
module path; answer with `orqella:response` containing the HTML string or
a generic failure. `orqella:nested-cancel` retires that ID. Bind requests
to the host's module and machine, ignore destinations supplied by the
frame, forbid media/socket routes and redirects, and allow only four
concurrent reads with a 15-second deadline. `openModuleChannel` implements
this directly. The SDK sets `srcdoc` on the module's own iframe, preserving
the enclosing sandbox and provider CSP. See `HOST_API.md` for `loadFrame`.

`http.request` / `http.response` carry a string ID, filtered headers and
an optional ArrayBuffer. Allow only this module's paths and public platform
assets. Reject redirects, never forward cookies supplied by the module,
and bound both directions to 32 MiB. `bundle.request` / `bundle.response`
load same-module nested HTML. Allow 32 outstanding requests in total.
`request.cancel` retires one pending ID; it does not undo accepted writes.
Send `orqella:module-broker-error` before closing a port to reject pending
work and report socket closure to a still-visible document.
`ws.open`, `ws.send` and `ws.close` use a
socket ID; `ws.event` reports open, message (text or base64 binary), error
and close. The parent attaches the scoped credential and allows up to 32
sockets per broker. Forward up to 32 proposed protocols (4 KiB combined);
report the protocol actually selected upstream. A failed upgrade must
not report `open`. Preserve the order of text, Blob and binary writes.
Count UTF-8 or decoded binary bytes against the 32 MiB buffer limit.
On replacement or disposal abort all fetches, close
sockets and retire the port. Never transfer credentials to the worker.

### Measure a disposable host

With the test daemon and Chromium configured as below, run
`node conformance/measure.mjs` separately on an idle machine for the
baseline and candidate. Set `MEASURE_CHOOSER=1` for selection overhead,
`MEASURE_RECOVERY=1` for a usable embedded escape, or `MEASURE_PEER=1`
to restore a real second daemon's distinct module version. Set
`MEASURE_LATENCY_MS=40` to model client network delay in Chromium. This
does not delay the daemon-to-peer link and is not a live tailnet check.
The output contains aggregate timings, bytes, requests and collected heap
over seven cold/warm pairs. `elapsed` is the first frame with a visible
fixture result. `locatorMs` is a separate diagnostic: browser automation
may observe the result later because it retries at increasing intervals.
Identify local builds by binary hash too.

`ORQELLA_CARD_SOAK=1 node --test --test-name-pattern='live peer permissions' conformance/lifecycle.test.mjs`
runs ten rounds of 24 peer cards, half opaque and half isolated. It counts
actual upstream sockets before and after disposal and samples the parent
renderer's heap, DOM, listeners and timers. Run separately from timing tests.

### Run a candidate offline

Use a verified kit extraction, Node 22 or newer, Git, the daemon executable
and a local Chromium/Playwright installation. Set `PLAYWRIGHT_MODULE` to
the absolute path to Playwright's `index.mjs` and `CHROMIUM_PATH` to the
browser executable. From the extracted kit:

```sh
export ORQELLA_TEST_DAEMON=/absolute/path/to/orqella
"$ORQELLA_TEST_DAEMON" shell init demo --id org.example.demo --name Demo
node conformance/run.mjs "$ORQELLA_TEST_DAEMON" demo core
ORQELLA="$ORQELLA_TEST_DAEMON" sh examples/atlas/build.sh . atlas
node conformance/run.mjs "$ORQELLA_TEST_DAEMON" \
  atlas/dist/orqella-shell-0.1.6.tar.gz core,modules,overview,settings,remote,apps,workspace,build,administration \
  examples/atlas/navigation.json
```

Supply a trusted candidate: a `shell.json` project, extracted `manifest.json`
bundle or archive. The runner packs projects outside the input, verifies
the inventory and approves the exact digest **only in a disposable hub**.
Its browser and two daemons use fresh profiles. No registry or external
service is required. For an untrusted candidate use a disposable VM with
outbound access disabled; a portable daemon home is not a sandbox.

The optional navigation file contains a JSON object. Each key lists up to
12 steps: `{"button":"Cards"}` by accessible name, `{"click":"selector"}`,
`{"check":"selector"}`, `{"fill":"selector","value":"text"}` or
`{"select":"selector","value":"peer"}`. The `recovery`, `modules`,
`overview`, `settings` and `remote` sequences each start at Home.
Omit `modules` to use `/?module=sample`; omit `recovery` for a direct
link. The driver cannot supply assertions. The runner checks a visible
fixture frame, RPC, grant denial, scoped context and private field
exclusion. It checks the context and RPC exchange on a live private port.
The remote page must display the peer's different version.

Each additional workflow gets its own fresh machines and browser profile.
Steps in a row continue from the previous action. Use the names and values
below in the driver. The runner checks the actual HTTP operations and reads
the committed results independently of the candidate UI.

| Profile | Driver keys and expected actions |
| --- | --- |
| `apps` | `modules` opens Probe. The runner launches an app from its SDK, checks one handoff, the destination cookie and Back or Close. `appsReturn` reopens Probe without repeating the launch. |
| `workspace` | `workspace` creates **Fixture board**; `workspaceCard` enables the local Probe card. For reviewed copies, `workspaceSync` previews on the peer and `workspaceCopy` creates the reviewed board. For legacy sync, omit `workspaceCopy` and send in `workspaceSync`. The peer must receive the same ID, name and card. |
| `administration` | `administration` sets Probe's Caption to **Fixture caption**; `administrationGrant` grants `app.open`; `administrationDisable` disables Probe locally. The peer must be unaffected. |
| `build` | `build` starts a new module with review required. A disposable script produces the proposal. `buildReview` opens its comparison; `buildApply` installs the reviewed digest. `app.open` must remain pending. |
| `fleet` | `fleet` reviews and applies the Widget 2.0.0 update on both machines. Each must use its own preview confirmation and retain only `storage`. Requires `tar`; the catalog and archives are local. |

The runner accepts one native confirmation dialog for `buildApply` and
`fleet`. For custom confirmation controls include the click in the sequence.
For [Public Connect](#public-connect) supply a local website and run in browser mode.

Append `--simulate=desktop`, `--simulate=android` or `--simulate=ios` to
exercise a declared client in Chromium. These inject adapter 1 before startup,
require isolated origins, and check frame registration, broker negotiation
and the SDK client label. With `apps`, Desktop uses frame registration
and mobile simulates `openApp`, asynchronous handoff confirmation and
Close using real proxy requests in Chromium. The report sets `simulated:true`.
These use loopback bootstrap and test neither native sessions nor a physical WebView.
Use [the device script](conformance/DEVICES.md) for those.

Standard output is one JSON record: hashes, versions, scenario IDs and
results. Exit 0 means the selected scenarios passed, 1 means failure,
2 means an undeclared profile was requested. A missing claimed feature
fails; `unassessed` lists claimed profiles with no attempted scenarios.
A failed run stops at the first thrown error. A successful run covers only
the named workflows. No local result substitutes for a physical client run.

For a shareable profile matrix, run against one **archive**, keeping only
the compact JSON output, one run per client. Use the same extracted kit:

```sh
ORQELLA="$DAEMON" sh examples/atlas/check.sh . "$ARCHIVE" > runs.jsonl
node conformance/matrix.mjs "$DAEMON" "$ARCHIVE" runs.jsonl > matrix.json
```

The exporter verifies the archive with the supplied daemon, checks the
daemon, archive, tree and protocol hashes, and requires ordered scenario
results. It rejects mixed candidates, duplicate clients, omitted checks in
successful runs, extra fields, raw logs, screenshots and fixture data.
Only share the resulting matrix. Failed or unsupported runs return nonzero;
invalid input produces no matrix. Missing profiles remain `untested`.
The matrix distinguishes simulated adapters, Connect evidence present in
the archive and real device or live-network testing. It checks consistency,
not the authenticity of a third party's report.

Run `node --test conformance/session.test.mjs` with Node 22 or newer.
For the browser tests set `ORQELLA_TEST_DAEMON` to an absolute daemon path,
`PLAYWRIGHT_MODULE` to a local Playwright ES module, and `CHROMIUM_PATH`
to the Chromium executable. Run `node --test conformance/*.test.mjs`.

Set `ORQELLA_OFFICIAL_PACKAGE` to the absolute path of a schema 2 official
archive for two-product tests. On Linux, `ORQELLA_TEST_MODULES` enables the
additional `products.test.mjs` run. Point it at a directory of trusted public
`terminal`, `files` and `vm-lab` Git checkouts. This runs the committed
Terminal and Files sidecars unsandboxed in disposable homes with synthetic
files and a real local PTY. The VM Lab UI runs against a simulated guest
sidecar (no QEMU or SSH required). It tests direct, worker and worker-disabled
views on both machines; HTTPS provider requests are intercepted locally.
Fetch the exact repositories and commits in `conformance/products.json`
before going offline. `products.test.mjs` checks each Git tar SHA-256 before extraction, never running
the current working directory or following a moving branch.
Set `ORQELLA_TEST_DESKTOP` to the Desktop gateway conformance executable;
`ORQELLA_ATLAS_PACKAGE` selects an exact Atlas archive for that test instead
of building the example locally.
Set `ORQELLA_PREVIOUS_SDK` to the absolute path of the module SDK from
daemon v0.20.0 to exercise the earlier protocol 1 handshake on all surfaces.
The fixtures use temporary portable homes and do not need a live installation.

For loopback benchmarks run `node conformance/measure.mjs` on an idle host
for each release binary in turn. Use `MEASURE_RECOVERY=1` on the candidate,
then add `MEASURE_CHOOSER=1` for a configured chooser. Seven new profiles
each open one cold and one warm module deep link. Timings and request counts
stop at the first visible `module.info` result; transfer sums completed
Chromium network responses, including navigation across the chooser. Heap
is sampled after two frames and a collection. Recovery measures navigation
to authenticated installation controls and an actionable official link.
