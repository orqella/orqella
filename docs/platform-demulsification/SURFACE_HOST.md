# Built-in Surface Host

## Implemented slice

Core embeds `surface-host/index.html`, `host.js` and `board.js`. The fixed
`/__orqella/view/v1` entry uses the existing session protocol and hosts a
local/verified remote module or a saved board through Shell Kit. It is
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

## Remaining before feature discovery

Do **not** advertise `views.destinations.v1` until the complete entry contract
is implemented and accepted. Current callers must still use feature discovery.
Direct test entries support local and verified remote modules and boards.

- Forwarded app hosting with one-time in-memory handoff delivery.
- Folder picker, app/hook navigation, instance tabs and other host services.
- Native client launch/connection ownership and default Home launcher behavior.
- Durable scoped approval and renewal under D003.
- History restoration, renderer-loss checkpoints and close/reload draft guards.
- D004 browser-owned transport investigation and physical-device acceptance.

This is working incremental implementation, not completion of M2–M4 or a PWA
independence claim.
