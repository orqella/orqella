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
failure requires a fresh launch from the initiating app. Current native app
presentation still follows the adapter's existing `openApp` behavior; native
window/connection ownership and browser-owned remote transport remain pending.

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

Tab IDs, titles and drafts are memory-only. A bookmark continues to identify the
original module destination, not the currently selected private tab. Restoring
the full tab collection after renderer loss is part of the remaining
draft/history work.

## Remaining before feature discovery

Do **not** advertise `views.destinations.v1` until the complete entry contract
is implemented and accepted. Current callers must still use feature discovery.
Direct test entries support local/verified remote modules, boards and forwarded apps.

- Remaining host lifecycle services.
- Native client launch/connection ownership and default Home launcher behavior.
- Durable scoped approval and renewal under D003.
- History restoration, renderer-loss checkpoints and close/reload draft guards.
- D004 browser-owned transport investigation and physical-device acceptance.

This is working incremental implementation, not completion of M2–M4 or a PWA
independence claim.
