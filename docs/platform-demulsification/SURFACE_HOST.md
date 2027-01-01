# Built-in Surface Host

## Implemented slice

Core embeds `surface-host/index.html`, `host.js`, `board.js`, `app.js` and
`services.js`. The fixed
`/__orqella/view/v1` entry uses the existing session protocol and hosts a
local/verified remote module, a saved board or a forwarded app through Shell Kit. It is
independent of the active dashboard, the Home document, Focus installation
and live dashboard overrides.

`shell-kit/destinations.js` owns versioned descriptors and bookmark paths for
modules, boards and forwarded apps. Descriptors bind the serving hub and,
where applicable, the route and durable target identity. They contain no
private inner paths, credentials, handoffs, instances or drafts.

The host consumes bootstrap fragments through Kit, validates the entry, checks
the actual hub identity and only then reads module inventory. A mismatched
bookmark never falls back to the local installation. Signed-out entry presents
sign-in guidance without reading privileged inventory. Server-side module and
RPC checks remain authoritative.

Remote inventory and every access-watch refresh carry the bookmark's expected
machine identity. The hub verifies the authenticated live route and the machine
identity attached to the peer's actual response. A peer restart with the same
machine, installation, code and grants resumes the existing document; a changed
identity leaves it paused. Same-name machines are never substituted, and no
Wake or mutation is issued to establish identity.

Opening Home from the host uses a separate browsing context. Closing Home does
not close this document or its Kit session. Recoverable connection loss uses
Kit's pause/revalidate/resume flow and retains the same module document. No
write is replayed. Session loss clears the hosted document; durable standalone
renewal is not implemented in this slice.

The daemon serves fixed assets from `/__orqella/view-assets/`; unknown asset
names return 404. The entry uses the existing shell CSP, recovery shortcut and
no-referrer policy. Static assets contain no session data.

## Independent boards

A board entry reads the shared version 3 workspace through Kit's
`readWorkspace` and `dashboardCards`. Local card keys bind to the bookmarked
hub; remote keys bind to their durable machine ID. Inventory and continuity
reads carry that expectation exactly as module entries do. Unavailable owners
retain their named slots and never borrow a same-name local module.

Desktop columns, sizes, positions and order are projected into the available
width; narrow screens use the saved mobile order and heights. Layout changes
use CSS placement without moving or remounting iframe elements, and never
write the projected layout back. Refresh reads shared board changes every
three seconds after the preceding read completes, on visibility return and
on **Refresh board**. Failed reads retain existing documents. Confirmed card
removal or board deletion disposes the affected views; terminal session loss
clears all of them.

**Open** and the card's `module.open` show its page above the retained board.
**Back to board** closes that page and restores the same overview documents.
The page uses the card's verified owner and normal Kit hosting services.
Editing the board still lives in Home; draft guards and detail-history
restoration remain part of the pending host-services work.

## Independent forwarded apps

App descriptors resolve through `apps.destinations.v1`. Entry and launch
both check the durable machine and mount binding. Every bound proxy request
checks the same destination configuration before forwarding app cookies or
request data. A peer restart with unchanged identity/configuration retains
the app iframe and unsaved work; replacement identity or mount configuration
leaves the document paused. The host never renews access by replaying a launch,
handoff or application request.

Module `app.open` prepares a short-lived server-memory envelope and offers
a real **Open app** link. The destination consumes it independently of the
launcher. Private path and handoff data stay out of the bookmark. Handoff
failure requires a fresh launch from the initiating app. Linux Desktop now
keeps accepted forwarded-app windows alive across launcher reload, recovery
and Home closure; its native connection owns their lifetime. Native hosting of
module/board destinations, the other desktop platforms and browser-owned remote
transport remain pending.

### Open another view

After a verified surface is ready, the trusted header offers **Open another
view**. This opens the canonical destination in a separate context with no
opener. It never copies an inner path, sign-in envelope or recovery history.
Module and board views get independent writable checkpoint roots; the source
document stays mounted. A module's selected machine tab determines the new
destination, using its verified machine ID.

Forwarded-app links add the non-secret, single-use presentation marker
`#orqella_duplicate=1`. The host consumes it before connecting and asks Kit for
a separate launch instead of focusing a retained native window. It does not
change authorization or replay a login. Ordinary entries retain exact-destination
focus behavior. Terminal session loss removes the action with the hosted view.

## Folder selection and checked navigation

Module pages, board cards and board detail pages share a trusted folder picker.
It labels the target computer, lists directories only, permits an explicit path,
and returns only the selected canonical path (or cancellation). A peer's
`local` means that peer, never the hub. Every listing and final selection uses
`expected_machine`, with live route verification and the peer response's own
machine identity. The caller's `fs.pick` grant is checked before reads and again
before delivery. A failed read disables selection and allows an explicit retry.
Caller cancellation, permission withdrawal and terminal session loss dismiss
the picker and discard pending results.

Page `module.open`, `modules.open` and module conversation viewers offer a real
independent-window link. The caller's document and draft remain intact.
Peer-relative navigation uses Kit's checked target translation; the host does
not translate display names or substitute a local module. Board overviews keep
their existing in-board detail action, while navigation from a detail page
opens independently.

`modules.entries.v1` carries private module paths in 30-second, session-owned,
single-use daemon-memory envelopes. Preparation and consumption both verify the
machine and enabled page installation; a changed instance, code or permission
revision requires a fresh launch. The host removes `orqella_module_launch`
before any session request and never includes the private path in its bookmark
or browser storage. Closing the source after obtaining its link is supported.
A failed or consumed launch never silently opens the module root.
Hook app viewers use the existing bound-app entry and handoff flow.

## Instance services

Each mounted document owns its own Kit `createInstanceHost`. Opted-in pages
receive `context.instances.navigation = 1` and can use `instances.pick`,
`list`, `open`, `query` and `act` under the existing permissions and typed
export contract. Board cards and detail pages do not share reference maps.
Machine names never become route keys; module-visible references are opaque
and expire on relisting, document replacement or grant changes.

Pick/open uses the existing chooser and server-reviewed instance/grant
expectation. The independent module envelope must match that expectation
before preparation, and consumption plus fresh inventory recheck it again.
Opening an instance offers a separate destination, preserving the caller's
document. It does not transfer drafts or commands to the other machine.
Queries and confirmed actions use the existing Kit/daemon protocol; a lost
reply is never retried. Paired instance inventory and access watches bind
the actual peer response to the expected durable identity.

### Host-managed tabs

Opted-in module pages and board detail pages now advertise
`context.instances.tabs = 1`. The existing presentation port reports local
tab IDs, titles and selection; it carries only `select`, `close`, `new` and
`menu` gestures back to the owning document. Source window, origin and frame
nonce bind the port. Overviews do not advertise this channel.

The tab strip labels each tab with its machine and keeps a separate mounted
document, reference map and channel for each machine. New tab selection uses
Kit's reviewed instance chooser, checks the returned installation/grants and
fresh machine-bound inventory, then starts a secondary pane empty. Only after
that pane joins does the host send a single explicit `new` gesture. Cancellation
or failure does not create a local fallback tab. Reusing a machine keeps its
existing document; closing its last tab does not reveal another machine.

Temporary interruption retains each document and draft. Disconnected documents
remain selectable for copying work; presentation commands pause until verified
continuity returns. A changed installation is never adopted by an old document.
Closing a board detail or losing the host session retires all its ports and
pending choosers. Independent windows own independent tab collections.

Tab presentation stays memory-only unless the module opts into the view-state
contract below. A bookmark identifies the original module destination, not the
currently selected private tab. Checkpoint-capable modules can restore their
tab collection and selected tab without a new-tab gesture.

## Draft and history recovery

D005 enables automatic device-local checkpoints for supporting module pages.
The SDK's `viewState` registration negotiates schema/version and restoration
outcome over a frame-bound private port. Only module-provided JSON is captured;
the host never inspects arbitrary iframe form contents.

IndexedDB holds up to 128 checkpoints / 8 MiB per host origin, with at most
256 KiB of module data per checkpoint. There is no age-based eviction. A
capacity failure keeps the existing checkpoint and current document, displays
the error and leaves the dirty-view guard active. A failed restoration never
consumes its source. Successful replacement is transactional. Web Locks protect
a live source view when a browser duplicates its history; without that API,
both copies are retained. Each newly created host document forks its writable
view ID, so separate windows never share a writable draft slot.
Atomic owner/binding epochs also reject stale writes after clearing, including
frozen windows that missed the cross-window notification. Board detail groups
use independent slots even when two groups include the same remote module.

`POST /api/v1/views/module/recovery` checks the current session, exact machine,
installation and grants before returning comparison identities. Contents never
reach this endpoint. A separate persisted recovery epoch survives ordinary
daemon restart but changes on permission review. Its installation binding also
covers the code/installation continuity identity. Restoring a backup or
reinstalling cannot adopt the old checkpoint. Owner identities are scoped to
the authenticated principal and hub, not the cookie or display name.

Only opaque view IDs and public card/machine selection enter browser history.
On reload, supporting pages restore automatically after validation. After a
destroyed window, **Saved drafts** lists matching owner/destination records for
explicit recovery. Saved machine panes revalidate individually and restore
module-owned state without `new`, submission or handoff replay.

Board detail documents remain mounted across Back/Forward and trips back to the
board. Hidden details dismiss the instance chooser. Browser history-cache
`pagehide.persisted` suspends Kit I/O; `pageshow.persisted` revalidates session and
installation continuity before resuming the same documents.

**Clear saved drafts** removes the owner's device-local records and retires
checkpoint ports across open windows. **Sign out** clears them before ending
the current session. Observed module withdrawal/permission review clears
affected records; ordinary expiry conceals live content but preserves
checkpoints for revalidation. A closed/offline browser cannot observe a remote
revocation until reconnecting: old identity/binding mismatches never release
state. Full native withdrawal notifications remain part of scoped-renewal
integration.

The conformance modules exercise drafts, uncertain submissions and complete
per-machine tab state. Agent Harness, Files and Terminal now produce checkpoints
and have real-daemon acceptance journeys. Build consumes the trusted-host
checkpoint manager in Shell Kit. Its new/edit drafts and uncertain submissions
remain device-local. Files also restores selection, view mode and virtual-list
position after checking the directory contents. Build offers verified saved-work
selection after closing its window, retaining conflicting drafts. First-party
follow-up (including native renderer loss) remains
open; arbitrary forwarded applications own their own state.

## Remaining before feature discovery

Do **not** advertise `views.destinations.v1` until the complete entry contract
is implemented and accepted. Current callers must still use feature discovery.
Direct test entries support local/verified remote modules, boards and forwarded apps.

- Remaining host lifecycle services.
- Native client launch/connection ownership and default Home launcher behavior.
- Durable scoped approval and renewal under D003.
- Remaining first-party restoration and native renderer-loss acceptance.
- [D004/D006 isolated browser-owned transport](PWA_TRANSPORT_FINDINGS.md) and
  physical-device acceptance.

This is working incremental implementation, not completion of M2–M4 or a PWA
independence claim.

## Scoped trusted-top injection

`host.js` can run as a scoped module host when a native trusted top frame
injects the explicit `__orqellaScopedHostV1` property before its module script.
URL flags and module-settable globals are not accepted. The property must be a
non-writable/non-configurable own value of the top window, and the frozen
adapter must name that exact window and origin and provide the complete
version-1 keys. An invalid or foreign adapter fails closed without entering the
Home host.

These JavaScript owner/property/frozen checks are **structural compatibility
checks, not a security boundary by themselves**. A hostile same-origin script
or preload can define a value before `host.js`; it is not proof of native
main-frame ownership. A production native bridge must inject the adapter from
its trusted native main frame before loading `host.js`, and must own the scoped
cookie jar, request/response isolation, candidate lease switching and
terminal Forget/revocation signalling outside page JavaScript. This slice ships
no production native injection or bridge.

The adapter supplies only a local module destination, a validated work-origin
suffix, two trusted transports (trusted-top requests and module broker
fetches/sockets), and `attach(control)`. Credentials, raw grants and candidate
lease details never cross this boundary. The scoped path uses the existing Kit
`createSession({ scopedApproval: true })`, `establishScopedApproval`,
`createRecovery({ requirePurgeScope: true, verifiedScope })`, and
`mountTabbed`/Core SDK view-state protocol. Before mount it reads minimal
info (identity only), local inventory, page recovery owner, and per-module
recovery owner/binding/purge scope; it requires isolation and a browser origin
ID, and rejects boards, apps, remote modules, multi-instance modules and
modules declaring frame origins with explicit unavailable messages. It does
not call Home-only routes, sign-out or require the full dashboard/config info
schema.

Startup first reads/validates `/__orqella/session`, then binds all scoped API
probes to that exact session revision (with an unchanged-revision check before
mount). Candidate probes are likewise revision-bound and stability-checked.
The attached frozen control exposes `suspend`, `adopt`, `conceal`, `dispose`
and a non-secret state snapshot. Adoption has an explicit operation generation
and single-flight promise: concurrent `adopt()` calls share that attempt and
cannot start another Kit CAS. `suspend()` during an attempt invalidates its
generation and increments Kit's own pause generation, so stale success/catch
paths cannot reactivate I/O and the view remains paused for retry.
`conceal`, `dispose` and a cross-window same-scope purge permanently supersede
the attempt; every post-await success/change/pause path checks the generation
and terminal state before mutating state or issuing another request. Stale
attempts return the terminal state or a paused superseded result rather than
overwriting a newer authorized state. Adoption uses the existing Kit scoped
CAS with candidate read-only session, info, inventory and recovery probes;
module work is fenced while suspended/candidate. Only a valid recovery/identity response
that disagrees with the verified owner, binding, purge scope, installation or
module enters the changed state with copyable DOM and explicit Reopen;
transient network/session/validation errors and source map to ordinary paused
retry without changing DOM. 401/403 is never interpreted as revocation: Core
returns it for ordinary lease expiry, invalid page cookie/source or policy
denial as well as revocation. Only the explicitly trusted adapter terminal
`conceal` signal (Forget or proven approval revocation) removes the private
document and runs Core's exact-scope `forgetScope`; failed purge keeps the
document concealed and a later `conceal` call retries the same scope
idempotently, completing before reporting success. Cross-window purge
broadcasts also retire the scoped document. Restart restore remains Core
recovery store + the Saved drafts action, using the same persistent trusted
origin/profile. Scoped startup hides Home, Help and sign-out controls.
