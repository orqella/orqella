# Orqella host API (v1)

All calls from a module page go through the shell bridge:

```js
window.orqella.ready(async (context) => {
  const metrics = await window.orqella.call("system.metrics", {
    node: context.node?.id || "local",
  });
});
```

The init context contains `module`, `node`, `nodes`, `surface`, `config`, `theme`,
`theme_id`, `client`, `origin`, and `ws_token`. `theme` is `dark` or `light`;
`theme_id` is the selected theme id (built-in or custom); `client` is
`desktop`, `mobile`, or `browser`. `node` describes the module's own
machine with `id: "local"`, `name`, optional `online` and, on a peer,
`remote: true`. `nodes` always contains just that one entry, including when
`nodes.read` is granted. Call `nodes.list` for discovery on this machine.

`module` contains `id`, `name`, `version`, `api_version`, `description`,
`node_scope`, `permissions`, `granted_permissions` and `pending_permissions`.
On peers `module.remote_node` identifies the current route segment for media
and WebSocket URLs; encode it before use in `/n/<node>/m/<id>/…`. Use
`node.id` for calls relative to the current machine. `config` contains only
this module's settings.

In an opaque frame `ws_token` is the scoped socket credential. The SDK adds
it automatically after `ready`; Workers opening sockets must append it as
`__orqella_ws`. In an isolated frame `ws_token` is empty and the broker
attaches credentials. Context and RPC responses travel over a private port.

Use `ready` for one-time setup. `const unsubscribe = window.orqella.onContext(fn)`
listens for subsequent context deliveries, including the initial one if
registered before `ready` fires. Call `unsubscribe?.()` to stop listening.
The SDK reloads the theme stylesheet when `theme_id` or the optional public
`theme_stamp` changes, including edits under the same custom ID. Listen for
`orqella:theme-loaded` on `document` to refresh canvas or terminal colors
after the new CSS loads.

One failing callback does not block other listeners, queued calls or
readiness. The SDK announces the document before receiving private context.
After 15 seconds without a receipt, hosts can offer Retry; a late receipt
keeps the same document and its edits. Retry opens a new document at the
entry page. Only Ctrl/⌘+Shift+Period is reserved inside a focused SDK page;
the dashboard confirms recovery and returns focus on Cancel. Ordinary
typing, Search and Escape stay inside the module.

### Presentation events

The SDK reports page scroll position (`orqella:scroll` with `atTop` and
the frame nonce) for pull-to-refresh, and focus through the private port.
These are hints, not navigation or permission requests. A custom settings
document can ask the host to resize its slot:

```js
parent.postMessage({ type: "orqella:frame-height", height: document.body.scrollHeight }, "*");
```

Send only the numeric height. The host checks the originating settings
window and origin and clamps finite values to 200–20,000 CSS pixels.
The host may instead provide a scrolling viewport. Do not send module
calls over this channel; use `window.orqella.call`.

### Nested HTML pages

For static child documents use `<iframe data-orqella-src="details.html"></iframe>`.
For a dynamic view, after `ready` call
`await window.orqella.loadFrame(frame, "details.html?tab=logs", { signal })`.
Use a connected iframe and a path relative to the page's injected base.
The promise means navigation was issued, not that the child initialized.
Abort the signal when closing the view. A new load supersedes a pending
load of the same frame. Only this module's static HTML is eligible; provider
frames use normal `src` and require declared HTTPS origins.

Opaque views load child HTML through their host channel, without sharing the
dashboard cookie. Existing static `iframe[src]` is recognized at startup
but may first request the document anonymously; `data-orqella-src` avoids
that request. The child can be a `srcdoc`; use `window.__ORQELLA_MODULE_URL`
when present instead of assuming `location` is the asset URL. As before,
the parent module owns any child context or RPC relay. Never forward a
credential or RPC to a provider frame.

### Interrupted hub access

If a dashboard loses contact while checking its hub session, your document
can stay visible. A current SDK reports `context.paused === true` to
`onContext` listeners and clears `ws_token`. Host calls fail while paused.
Keep drafts, stop background work, and never automatically repeat a
submission. On verified reconnection `onContext` receives fresh grants and
credentials without `paused`. `ready` callbacks are not repeated.

### Permission changes during a call

The context describes access at the time it was sent. The module’s machine
checks current permissions for each call. If a required permission is
withdrawn, pending calls can fail and active transfers can break. Discard
partial data. With `modules.permissions.watch`, open copies receive new
grants through `onContext` without reloading. Check the latest context
before starting a new request; create new sockets after reapproval.
On peers supporting `modules.surfaces.resume`, an unchanged open document
can receive fresh access after a daemon restart. The host never resends
outstanding requests. Discard old tickets and open new streams explicitly.
Replacing the code disconnects old documents, even at the same version.
Users can copy unsaved work before reopening. Disable or removal closes them.
Removing `downloads` ends file downloads but does not stop playback that
requires only `backend`. Removing `backend` ends both and closes sidecar
sockets. An old ticket, media prefix or socket credential cannot be reused
after reapproval on a machine supporting `modules.permissions.live`.

An accepted agent job continues even if the caller loses `agent`. Its
waiting call receives no job result or viewer link. Check job status or
the agent’s workspace before starting another job; never retry a submission
automatically. Revocation cannot recall data already received or undo
changes that have already been committed.

The SDK allows 64 outstanding calls, waits up to 30 seconds for initial
context and stops waiting 320 seconds after sending a call. The kit bounds
dispatch at 310 seconds; individual operations can finish or time out sooner.
A timeout is not proof a write failed. Late results are ignored.

### Results and audit

The SDK unwraps the RPC result and rejects errors. The shell consumes app
launch details and download tickets privately, returning `{ok: true}` for a
successful app launch and only file metadata for a download handoff. A
failed conversation launch can return the accepted job with `open_error`.
No action is submitted a second time to recover a missing response.

When auditing is enabled, the owning daemon records agent acceptance and
hook execution (module, job and hook identifiers as applicable), media
issuance (module and lifetime), download preparation (module and size)
and proxy configuration (mount and routing settings). Those events do not
record agent prompts, workspace paths, conversation links, media tokens
or download tickets. Read-only queries, storage calls, backend requests
and shell-only UI actions do not add generic per-call audit events.

## `module.info`

No permission. Returns the module ID, name, version, and node scope.

## `system.info`

Requires `node.info`. Returns local hostname, OS, and architecture.

## `system.metrics`

Requires `node.metrics`.

Params:

```json
{ "node": "local" }
```

Returns:

```json
{
  "hostname": "studio",
  "os": "Linux",
  "kernel": "6.12",
  "arch": "x86_64",
  "uptime_secs": 123456,
  "cpu_percent": 4.2,
  "cpu_cores": [3.1, 8.0, 1.2],
  "cpu_count": 16,
  "load_one": 0.4,
  "load_five": 0.3,
  "load_fifteen": 0.2,
  "memory_total": 34359738368,
  "memory_used": 8589934592,
  "memory_percent": 25.0,
  "swap_total": 0,
  "swap_used": 0,
  "swap_percent": 0.0,
  "processes": 412,
  "disks": [{ "name": "/dev/nvme0n1", "mount": "/", "filesystem": "btrfs", "total": 0, "used": 0, "available": 0, "percent": 0.0, "removable": false }],
  "networks": [{ "interface": "enp6s0", "received_total": 0, "transmitted_total": 0, "received_rate": 0.0, "transmitted_rate": 0.0 }],
  "temperatures": [{ "label": "k10temp Tctl", "current": 44.0, "max": 90.0 }],
  "gpus": [{ "name": "card0", "driver": "amdgpu", "busy": 4, "temperature": 38.0 }],
  "batteries": [{ "name": "BAT0", "status": "Discharging", "percent": 74.0 }],
  "captured_at": "2026-11-01T20:00:00.000Z"
}
```

`cpu_cores`, `disks`, `networks`, `temperatures`, `gpus`, and `batteries` may be empty when the platform cannot report them. Network rates are bytes per second since the previous sample.

The daemon forwards the request to the selected peer's authenticated peer API.

## `proxy.list` / `services.list`

Requires `node.services`. Returns configured proxy mounts and basic metadata.
`proxy.list` is the current name; `services.list` remains as a compatibility
alias. There is no separate local-service inventory API.

## `nodes.list`

Requires `nodes.read`. Returns the local machine plus peers with online state,
last-checked timestamp, latency, and last error.

## `modules.list`

Requires `modules.read`. Returns a small inventory of the modules installed on
the local machine and every online peer:

```json
{
  "modules": [
    {
      "node": "local",
      "node_name": "studio",
      "local": true,
      "id": "system",
      "name": "System",
      "version": "0.3.6",
      "api_version": "1",
      "description": "Live host metrics, the Network Universe, and system services.",
      "icon": "ui/icon.svg",
      "has_page": true,
      "has_overview": true,
      "has_settings": false,
      "overview_width": 2,
      "overview_height": 3,
      "enabled": true
    }
  ],
  "errors": [
    { "node": "studio-2", "name": "studio-2", "error": "peer returned 502" }
  ],
  "fetched_at": "2026-11-28T18:00:00.000Z"
}
```

Modules are returned for every online peer that answers, including disabled
modules. Offline peers are omitted; combine this with `nodes.list` and cache
the last known inventory if a card should show offline machines. `errors`
contains per-node failures so one slow or older peer does not hide the rest of
the inventory. The response never includes module config, permissions, git
state, sidecar output, or WebSocket tokens. A peer running a build without the
peer inventory route is reported in `errors`.

## `storage.get` / `storage.set`

Requires `storage`.

```json
{ "key": "settings" }
```

```json
{ "key": "settings", "value": { "compact": true } }
```

Storage is namespaced to the module ID and kept under the daemon's data directory. It is not a secret store.

## `backend.request`

Requires `backend` and a running sidecar.

```json
{
  "method": "GET",
  "path": "/api/items",
  "body": { "optional": "JSON body" }
}
```

The daemon adds the sidecar module token and forwards to `127.0.0.1:<sidecar-port>`.
Use `media.capability` for binary or streamed responses.

### Sidecar sockets

Open `/m/<id>/ws/<path>` on the current host with `ws:` or `wss:` matching
the document scheme. For a peer prepend `/n/<context.module.remote_node>`.
The direct SDK adds the scoped credential; isolated views use a private
broker and receive an empty `ws_token`. Wait for `open` before sending.
The sidecar chooses the WebSocket subprotocol from the requested list;
both hub and peer complete the upstream handshake before accepting the
browser upgrade. A failed handshake is not retried. Treat connection loss
as an interruption, never as confirmation that a write succeeded.

## `media.capability`

Requires `backend` and a running sidecar. Mints a short-lived, module-scoped
capability for streaming this module's own sidecar through the daemon on the
module's origin.

```json
{ "ttl_secs": 21600 }
```

```json
{ "prefix": "/m/<id>/media/<token>/", "expires_in": 21600 }
```

Append a sidecar path to `prefix` and use it as a same-origin URL:

```js
const { prefix } = await window.orqella.call("media.capability", { ttl_secs: 21600 });
video.src = prefix + "hls/session/index.m3u8";
```

`GET`/`HEAD` requests to `/m/<id>/media/<token>/<path>` are proxied to the
module sidecar at `/<path>` (query preserved). The daemon adds the sidecar
token server-side and streams the response, forwarding `Range`/`206` and
`Content-Range`, so `<video>`, `<img>`, HLS playlists and segments work without
`data:`/`blob:` buffering. The capability is bound to the module, expires, and
grants no authority beyond `backend.request`; it is **not** the sidecar token.
Because it is same-origin under `/m/<id>/`, `media-src 'self'` already permits
it — no CSP change is needed.

For a module page on a peer, the hub rewrites the minted prefix to
`/n/<node>/m/<id>/media/<token>/` and proxies the request to that peer's
matching `/api/v1/peer/modules/<id>/media/...` route with the peer token. The
peer verifies its own capability; the hub never sees the sidecar port or token.

Use a long enough `ttl_secs` for long playback (max six hours). Capabilities
are signed with an in-memory key and become invalid when the daemon restarts.
After reconnecting, request a new prefix and seek using the saved playback
position. A retired backend grant cannot be revived by reapproving it.
Only representation and range headers pass through the daemon. Media and
download endpoints cannot set cookies or redirect the dashboard.

## `download.prepare`

Requires `backend`, `downloads`, and a running sidecar. Prepares a file from the
module's own sidecar for the browser to save. The module never receives the
download URL: the shell consumes it and starts the browser download.

```json
{
  "path": "/download?root=%2Fhome%2Fme&path=%2FDownloads%2Fphoto.jpg",
  "filename": "photo.jpg"
}
```

`path` is a sidecar URL path with an optional query. It must start with `/`, may
not start with `//`, and may not contain `..` path segments. `filename` is
optional and is used for `Content-Disposition`; the daemon sanitizes it.

Returns:

```json
{
  "filename": "photo.jpg",
  "size": 481203,
  "content_type": "image/jpeg"
}
```

The daemon probes the sidecar with `HEAD` first so a missing file fails before
the browser download starts. The minted ticket is bound to the requesting
module, expires after five minutes, and requires the same module to keep its
`backend` and `downloads` grants. Size and content type can be `null` when
the sidecar cannot supply them. Only the trusted host receives the URL. It
uses a hidden browser frame, Desktop's top-level attachment handler or the
mobile adapter. Unsupported delivery fails before preparation; a refusal or
error never retries through another route. Success means delivery started,
not that the user saved the file. `Range` can resume a transfer during the
ticket lifetime if supported by the sidecar. After expiry or revocation
request a new download explicitly.

The browser download is one file at a time. A module that wants to save a
folder or a multi-file selection should stream a zip from its sidecar through
the same API.

## `proxy.status`

Requires `node.proxy:<mount>`.

```json
{ "mount": "myapp", "node": "studio" }
```

Returns whether the target is reachable and the isolated app URL the shell
should use for the dedicated app surface. A mount without a configured `host`
returns an empty URL; full apps require a host.

## `proxy.configure`

Requires both `node.proxy:<mount>` and `node.proxy.manage:<mount>`. Creates or
updates a proxy mount for this module and applies it immediately; no daemon
restart is needed.

```json
{
  "mount": "myapp",
  "base_url": "http://127.0.0.1:8080",
  "title": "My App",
  "websocket": true,
  "frame": false,
  "rewrite_origin": false
}
```

`mount` must be a lowercase host label. The host is derived as
`<mount>.<canonical-host>` and cannot be overridden. `base_url` must be an
HTTP(S) URL with a host and no embedded credentials, query, or fragment.
`frame` relaxes framing protection for a trusted upstream and should stay off
unless the app is meant to run embedded (Home Assistant needs it).
`rewrite_origin` presents the upstream's own origin to it instead of the
browser's Origin, and normalizes `Sec-Fetch-Site` to `same-origin`. Use it for a
loopback app that rejects a foreign Host/Origin pair or a cross-site fetch, such
as ComfyUI; the proxy is the authenticated boundary, so this does not grant
access the mount would not otherwise have. It stays off by default.
The operation is audited and writes the mount to `config.toml`.

## `app.open`

Requires `app.open`. Asks the shell to display a full app surface.

```json
{ "mount": "myapp", "node": "studio" }
```

The mount must have a dedicated `host` configured. The URL is therefore a
distinct app origin and the app does not share the shell origin. `app.open`
returns an error for a mount without a host; use `proxy.configure` or add a
host such as `myapp.orqella.localhost` to `config.toml` and restart. The
path-only fallback is intentionally not supported for full apps.

Every app, including a direct bookmark, requires authorized access. The
trusted host exchanges a short-lived launch code for app-scoped access.
Modules never receive that code, an app cookie or the dashboard session.
`__orqella_access` is reserved. See [full application access](SHELL.md#full-application-access).

Optional `path` and `handoff` values are validated same-origin paths. The
shell loads `handoff` first, then `path`; a module can use this for a one-time
app login or pairing hop without any host-specific routing in Orqella. A path
may contain `{server_key}`, which the daemon replaces with the URL-safe base64
of the final app origin; this keeps app routes that encode their origin correct
when the app is opened on a peer.

For a peer module, `local` means that peer. To address another machine,
use an ID from that peer's inventory. The hub verifies the same stable
machine ID on both authenticated routes before forwarding the launch.
An unavailable, ambiguous or mismatched route fails; display names are never
used. This also applies to `conversation.open` and `agent.prompt` with
`open: true`. The agent job itself runs on the originating machine.

The shell receives the canonical URL and unexpanded `path_template`. It
expands the server key again for the final transport origin. Adapter 1 may
resolve an isolated app origin and optionally take ownership of opening
`{url, handoff, title}` in a native view. A failed native open must not
trigger a duplicate browser launch. The module receives `{ok: true}` on
success if its document is still active.

The handoff must load and the hub must confirm successful delivery through
the app proxy within 15 seconds. On failure or timeout, close it without
loading the destination. Retry reopens the originating module to get a
fresh link. No handoff URL is saved or replayed. Delivery confirmation
does not establish whether the app accepted the login.

Isolated Connect maps each app origin's HTTP, WebSocket and SSE traffic
through Tailscale. Public shared-origin Connect requires a mutually trusted
shell and apps, with separate transport cookie jars but shared browser storage.
Apps must be
root-relative and same-origin on their app origin; apps requiring their own
service worker are not currently supported. App origin assignment is deployment
configuration (`__ORQELLA_APP_ORIGINS` or `__ORQELLA_APP_ORIGIN_SUFFIX`), not
module code.

## `module.open`

No permission. Asks the shell to open this module's own page at a path:

```json
{ "path": "/?session=abc" }
```

The path must be root-relative, must not begin with `//`, and can only target
the calling module. The shell switches to the module's page and, for a module
installed on a peer, switches the machine selector first. This is the supported
way for an overview card to hand off to its full page; it does not grant access
to any other module or to shell settings.

## Module instances

On an opted-in page, check `context.instances?.navigation === 1`. A missing
capability means the host cannot offer this action. `context.node` remains
the current installation; `local` is still relative to that installation.
The trusted host resolves the following calls against its own hub:

* `instances.pick` opens a machine chooser without exposing inventory to the
  module. Cancel returns `{cancelled:true}`. The built-in Surface Host offers
  an independent destination link and retains the caller's document. Other
  hosts may replace the caller when switching. Save work before offering to
  switch; don't rely on receiving a successful reply.
* `instances.list` (`instances.read`) returns an array of
  `{ref,name,current,state}` for this module. References are opaque and
  expire on another list, document replacement or a grant change. Private
  installations may need owner review. Never route by name.
* `instances.open` (`instances.read`) takes `{ref}` and asks the host to
  confirm navigation. No paths, module IDs or node arguments are accepted.
* `instances.query` (`instances.read` + `instances.query`) and `instances.act`
  (`instances.read` + `instances.act`) take `{ref, operation, input?}`. The
  result is the declared output object of the destination export. See
  [the instance manifest](MODULE_SPEC.md#module-instances). The host asks for
  confirmation of each action with its input and target. A timeout, abort or
  lost reply can mean the action already happened. Never resubmit on reconnect.

Each call targets one installation. Limit parallel queries and display partial
failures independently. Only the host can access raw inventory and grant IDs.
On Home Screen pages `context.standalone` is true: hide download, full app
and directory picker actions.

`context.instances.tabs === 1` advertises optional host-managed tabs, including
on reviewed Home Screen groups. A page can send `orqella:instance-tabs` with
the frame nonce and a fresh message port to its parent at `context.origin`.
The host checks the sending frame, origin and nonce. After `join`/`joined`,
the page reports `tabs` (local IDs, titles and selected ID) and may request
`choose`. Only the host chooses machines. `new`, `select`, `close` and `menu`
are local UI actions. A secondary pane (`?__orqella_pane=1`) must not start
work until `new`. Never forward credentials, shell input or output over
the presentation channel.

The built-in Surface Host supports this channel on module pages and board
detail pages. Each machine keeps its own document and local tab IDs. Switching
tabs or recovering a connection does not recreate the document or repeat `new`.
The tab collection is private to that host window and is not saved in bookmarks.

## View-state recovery

`context.view_state === 1` advertises automatic **device-local** checkpoint
storage. Register once per page, after receiving context:

```js
const recovery = await orqella.viewState({
  schema: "my-app.composer",
  version: 1,
  async restore(state, { dirty }) {
    // Validate the complete state before changing the UI.
    // null means there is no checkpoint for this document.
    // Restore fields/navigation only: never submit, run, launch or replay.
    return true; // Return false or throw to retain an incompatible checkpoint.
  },
});
await recovery.save({ text: "Unsent draft" }, { dirty: true });
await recovery.discard(); // Explicitly discard this view's recovery copy.
```

The module owns the schema and serialization. Capture meaningful edits,
attachment changes and pending/uncertain submission state; serialize saves and
coalesce newer edits while a save is pending. A successful save acknowledges a
local storage transaction. Do not rely solely on unload/background events.
`recovery.maxBytes` is currently 262144; check size before capturing large
attachments. Never include credentials, one-use handoffs, PTY input streams or
commands to replay. Keep an uncertain submission visibly uncertain after
restoration and reconcile using reads.

The host binds restoration to the verified principal, hub, machine, installation,
permission approval and independent view. Checkpoint storage is separate from
`storage.set` and is not sent to the daemon or synced. Saving can continue while
the existing document is temporarily disconnected. Explicit withdrawal retires
the checkpoint port; changed identity or code never receives old state.

Schema mismatch or restore failure retains the saved copy and displays a
recovery error. Storage capacity/errors preserve the previous checkpoint and
current document; show failures rather than claiming work was saved. The host
guards dirty views against close/reload where the browser supports it.
Unsupported hosts omit `view_state`; keep the app usable and do not claim
renderer-loss recovery there.

## `modules.open`

No permission. Asks the shell to open any installed module page on a machine:

```json
{ "module": "system", "node": "studio", "path": "/", "wake": true }
```

The shell checks the target inventory before switching machines or opening
the page. `module` must be an installed module ID, `node` defaults to
`local`, and `path` is an optional root-relative path inside that module. The
call fails when the machine is offline, the module is not installed there, the
module is disabled, the module has no page, or the path is unsafe.

Set `wake: true` to allow an offline machine to use the shell's standard
cancellable wake flow. The call waits for the machine to come online, then
switches to it and opens the module. Cancelling the wake prompt or failing to
wake rejects the call without changing the selected machine.

Use the ID from the caller's inventory. `local` in a peer card means the
peer. A different destination must resolve to the same verified machine
from both the caller and the hub. Display names (`node_name`) are ignored.
For a sleeping destination both machines must have previously verified it
on their current routes. These records authorize Wake only. Live checks
must match again before opening. Otherwise let the user select a machine.

This is a navigation action only: it does not grant the calling module access to
the target module's data, settings, sidecar, or storage. It is intended for
cross-machine overview cards. Older shells do not implement this method; treat
an `unknown module API method` error as unsupported and keep the card usable.

## `shell.fullscreen`

Asks the trusted shell to enter or leave fullscreen for the calling
document. This is a shell transition; it does not call the daemon.

```json
{ "enabled": true }
```

Returns `{ "ok": true }` when the native client or browser accepted the
transition. A different document cannot exit another module's fullscreen.
Closing the owner releases it. Unsupported or denied transitions return
`{ "ok": false }`. Modules
should fall back to `requestFullscreen()` / `webkitEnterFullscreen()` on the
media element when `ok` is false.

## `external.open`

No permission. Asks the shell to open an HTTP(S) URL in a new browser tab:

```json
{ "url": "https://example.com/article" }
```

The URL must use `http:` or `https:` and must not contain credentials.
After a user action in the requesting frame, the shell can open a browser
tab without an opener or referrer, or hand off to the native client.
`{ "ok": true }` means the request was accepted, not that the site loaded.
Without recent user interaction or if a popup is blocked, the shell shows
the destination host with **Open** and **Dismiss** and returns
`{ "ok": false, "pending": true }`. Leaving the source cancels the offer.
Never retry the request automatically.

The SDK exposes the same call as `window.orqella.openExternal(url)` and routes
`target="_blank"` links that declare `rel="noopener"` or `rel="noreferrer"`
through the shell automatically. Treat an unsupported action as unavailable.

## `system.pick_directory`

Requires `fs.pick`. Opens the trusted shell's folder picker and returns the
folder the user chose:

```json
{ "title": "Choose a workspace", "start": "/home/me/Projects", "node": "local" }
```

Result:

```json
{ "path": "/home/me/Projects/app" }
```

The user can cancel; the result is then `{ "cancelled": true }`. The shell browses
directories only, hides dot-directories, and never exposes file contents.
A hub module can request a connected peer by ID. For a module installed
on a peer, the picker always browses that peer, including for `"local"`.
The picker shows the target machine. The module must declare and retain
`fs.pick` on its own machine through selection. A module never receives a directory listing,
only the one path the user selected. Older shells do not implement this method;
fall back to a text field in that case.

## Hooks

Hooks are named actions Orqella provides to modules. They are discoverable and
permission-gated:

```js
const hooks = await window.orqella.hooks.list();
const result = await window.orqella.hooks.run("agent.prompt", {
  prompt: "Add a route for …",
  root: "~/Projects/project",
  open: true,
});
```

`hooks.list` returns the available hooks, their required permission, and their
parameter schema. `hooks.run` takes `{ name, params }` and returns the hook
result. Unknown hooks or missing permissions fail the call.

### `agent.prompt`

Requires `agent`.

```json
{
  "prompt": "Add a route for …",
  "root": "~/Projects/project",
  "wait_ms": 6000,
  "open": false,
  "node": "local"
}
```

Starts the configured default agent, waits up to `wait_ms` (default 6000,
maximum 15000) for the harness to expose a conversation id, and returns the
agent job plus `session_id` and the resolved `viewer`. With `open: true`, the
result includes an `open` payload and the shell opens the conversation viewer
immediately. The job continues in the background if no session id appears
within the wait.

### `conversation.open`

Requires `agent`.

```json
{ "job": "agent-job-id", "node": "local" }
```

or pass a known conversation id without looking up a job:

```json
{ "session": "ses_…", "node": "local" }
```

Returns an `open` payload for the configured viewer. The shell opens app
viewers in the full app surface and external viewers in a new tab. Module
payloads carry the `node` where the agent ran, so the shell switches the
machine selector before opening the module page.

The viewer is configured under `[agent.viewer]`:

```toml
[agent.viewer]
kind = "module"                 # module | app | url | none
module = "opencode"             # an installed Orqella module page
path = "/?session={session}"    # module or app path template
title = "OpenCode"

# Or a proxy-mounted web app:
# kind = "app"
# mount = "opencode"
# path = "/session/{session}"

# Or an external viewer:
# kind = "url"
# url = "https://example.com/conversation/{session}"
```

If `[agent.viewer]` is empty, Orqella defaults to the Agent Harness module for
the OpenCode, Codex, Claude, Gemini, and custom presets, with a path such as
`/?harness=codex&session={session}`. The module owns the session index and
routes to the right conversation. All presets, including OpenCode, render in
the module; a session with a workspace is adopted and replayed. An OpenCode
session without a workspace, or one that cannot load, falls back to the native
workspace after pairing. Set `kind = "none"` to disable the fallback. Other
harnesses can use a module page, a proxy-mount app, or an external URL; use
`{session}` (or `{session_id}`) where the conversation id belongs. Module
viewers may also use `{root}`: the daemon substitutes the job workspace,
URL-encoded, so a conversation UI can adopt a session started by Build even when
that session is not in the module's own index.

## `agent.start` / `agent.status`

Requires `agent`. Starts the configured default agent in the background:

```json
{ "prompt": "Add a route for …", "root": "~/Projects/project" }
```

Returns a job with `id`. Poll `agent.status` with `{ "id": "…" }` for `status`,
`error`, `workspace`, `session_id`, and timestamps. This runs the
configured agent command with write access to `root`; it is not sandboxed like
a sidecar. For conversation-aware flows, prefer the `agent.prompt` hook.

Only the installation that submitted an `agent.start` or `agent.prompt`
job can use its ID for `agent.status` or `conversation.open`. A job lookup
with a session must match both. Missing, unowned, Build, theme and other
modules' jobs all return `agent job not found`. Same-source updates under
the same signer and reapproval retain ownership. Reinstallation or a
source or signer change starts fresh, including rollback across that change.
Explicit session-only links do not read a job. For a peer, lookup by ID
requires `modules.agent.owned-jobs` on the owning machine.

Agent jobs are persisted, so `agent.status` still returns the last known state
after a daemon restart. A job that was queued or running during the restart is
reported as `failed` with an explanatory error and its last known `session_id`;
the underlying harness session may still be running. The agent timeout is
configured by `[agent].timeout_secs`; `0` (the default) disables it.

## `media.record.start` / `media.record.stop`

Requires `media.record`. These calls are intercepted by the trusted shell, not the daemon API. `start` asks for microphone permission; `stop` returns base64 audio:

```json
{ "audio": "…", "mime": "audio/webm", "size": 12345 }
```

Module iframes must use this bridge because their opaque origin cannot call `getUserMedia` itself.

Only the document that started a recording can collect it. A reload, a
different card or a surface on another machine cannot stop and receive
that clip. Navigation cancels recording. At five minutes or 20 MiB,
whichever comes first, the host stops the microphone and discards the
recording. `stop` reports the limit as an error, never a partial clip.
If permission is revoked before disclosure, `stop` also fails.

## Permissions and node context

- Pass `node` explicitly for any node-aware operation.
- Do not hard-code a peer ID or machine name.
- Read the selected machine from `orqella.context.node`.
- Use `nodes.list` if the page needs to compare machines.
