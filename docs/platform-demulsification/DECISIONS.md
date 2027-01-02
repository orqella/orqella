# Product decisions

## D001 — built-in independent views

**Accepted by the owner, 30 December 2026.**

Independent module and board hosting ships with Orqella and works on a fresh
installation. Opening an app must not require installing Focus or returning to
an optional dashboard product. Reuse useful Focus/Kit mechanics while keeping
alternative interfaces optional.

Implications:

- Core delivers a default trusted Surface Host alongside the control center.
- Clients launch stable destinations, not a selected dashboard's markup.
- Independent views have their own lifecycle and do not depend on Home.
- Scoped standalone authority remains distinct from full control-center access.

## D002 — major-release redesign

**Accepted by the owner, 30 December 2026.**

The epic is part of the first major milestone release. Backward compatibility
with old clients, APIs and interface contracts is not required. Prefer coherent
new contracts over compatibility wrappers and legacy navigation aliases.

This supersedes the original plan's additive-only API requirement, old-client
fallback matrix and mandatory legacy URL compatibility. Version any changed
public contracts honestly, and update all eight repositories together.

Existing user content is still user content: preserve boards, app data,
settings and drafts through deliberate data migration. This decision does not
authorize silently deleting data or bypassing existing permission checks.

## D003 — remembered standalone approval lasts until revoked

**Accepted by the owner, 30 December 2026.**

An explicitly remembered device/app or device/board approval has no inactivity
expiry. Live sessions remain short-lived and are revalidated. Ordinary expiry
and hub restart renew without opening Home, provided the approval, identity,
reviewed scope and independently usable transport remain valid.

Explicit disconnect, owner revocation and relevant identity/permission changes
stop renewal or require fresh review. Closing a window is not revocation.
Application-owned sign-out remains separate from Orqella approval.

## D004 — target full PWA independence, allow evidence-based deferral

**Accepted by the owner, 30 December 2026.**

Aim for a PWA to cold-launch with Orqella Mobile closed even without a system
Tailscale route. Investigate an independently owned browser connection rather
than keeping the native app alive as the default workaround.

The owner permits reasonable deferral if scope or complexity grows
disproportionately. Bring back the findings and proposed reduced scope before
changing the release promise. This is an implementation target, not evidence
that current PWAs support that mode.

Physical Android/iPhone cold-start, suspension and termination experiments
remain required before claiming support. Independently reachable routes and
native shortcuts continue through implementation while browser-owned transport
is investigated.

## D005 — automatic device-local draft recovery

**Accepted by the owner, 30 December 2026.**

Automatically checkpoint module-provided unsent state on the current device.
Do not sync drafts or replay submissions. Restore only after validating the
original principal, hub, target machine, installation and access.

Preserve checkpoints across crashes and ordinary expiry. Explicit discard,
sign-out and revocation clear affected checkpoints. Never silently evict unsaved
drafts: storage limits or unavailable storage must be visible, with the current
document retained. Duplicate views own independent writable slots.

## D006 — isolated remembered browser connection

**Accepted by the owner, 30 December 2026.**

Keep full browser-owned PWA independence in this milestone. Add a dedicated
trusted connection origin and explicit remembered-browser device enrollment.
Persistent connection credentials must be isolated from app/module documents.
The owner accepts the additional deployment, migration and device-testing scope;
system-Tailscale-only independence is not the chosen milestone reduction.

This authorizes design and implementation, not production DNS/deployment changes,
silent credential persistence or a claim of physical-device support. Preserve
existing app storage through a reviewed migration and validate cold start,
multiple windows, revocation and controller loss before advertising the mode.

## D007 — remembered approvals across application updates

**Accepted by the owner, 30 December 2026.**

D003 settles expiry, restart and changed identity/permissions, but does not
explicitly settle ordinary code updates from the same trusted publisher.
The existing module recovery fingerprint includes the code digest. Reusing it
unchanged for durable approvals would require renewed app/board approval after
every code update, even when the installation, publisher and permissions match.

Keep remembered approval through normal verified updates
from the same trusted publisher, with the same installation and reviewed
permissions. A changed publisher, installation or relevant access still requires
review. Unsigned/local code changes do not receive this publisher-based exemption.
Live documents and draft schema migration remain separately checked.

The owner chose **Keep approvals** rather than requiring fresh review after
every application update, including affected board cards.

## D008 — retained native Mobile work-view switcher

**Accepted by the owner, 30 December 2026.**

Native Mobile retains independent app and board views behind a compact in-app
switcher. Returning to an already open destination brings its existing view
forward; closing is explicit. Home Screen shortcuts open the requested
destination directly, without making Home the renewal path.

The owner chose **In-app switcher** over OS-level windows first or replacing
the current work view on each navigation. Switching views is not sign-out,
revocation or permission to replay a handoff. Device lock conceals retained
state and pauses access. Renderer/process loss uses D005 checkpoints after
fresh identity/access validation; retaining a view does not promise unlimited
native memory.

## D009 — specific navigation opens a separate work view

**Accepted by the owner, 30 December 2026.**

An ordinary launcher activation focuses an existing exact app destination before
requesting another grant. A specific conversation, deep link or one-time sign-in
opens a separate view, preserving the existing document and draft. An explicit
**Open another view** action also requests an independent writable slot.

The owner chose **Separate view** rather than navigating the existing app after
an unsaved-work prompt. Already issued grants and handoffs cannot be treated as
delivered merely because another view is open. Changed destination bindings do
not retarget existing documents.

## D010 — resume the last workspace on ordinary startup

**Accepted by the owner, 30 December 2026.**

An ordinary launch defaults to **Resume last workspace**, after fresh identity
and access checks. General settings offers **Always open Home** as a device-local
alternative. Explicit app/module/settings shortcuts still open their requested
destination. Refresh and Back/Forward preserve the current view.

This restores supported navigation and recoverable work, not arbitrary process
memory. Private paths, one-time sign-in links and submissions are never replayed.
Choosing Home does not discard drafts or revoke access.

## D011 — defer signed Shell Kit publication until epic readiness

**Accepted by the owner, 31 December 2026.**

Signed Shell Kit publication is deferred until the standalone epic is ready.
Continue the current local standalone preview integration batch unchanged:
the source contract version and reviewed migration note may advance locally
(for example to Shell Kit `0.1.12`), but there is no signed Kit release, tag
or public deployment now. Public signed-artifact consumer CI remains an
acknowledged integration blocker until the final release; never bypass
signature, checksum or contract verification. Do not infer permission for a
later release automatically: a readiness review will precede publication.
There is no need to ask about release timing again during development, and
this batch remains unpushed pending parent review.

## D012 — Forget clears local work and revokes the hub approval

**Accepted by the owner, 31 December 2026.**

Explicit user Forget of a remembered approval clears the affected local drafts
and remembered access and revokes the corresponding hub approval. If the hub
or native Home authentication is offline, the local concealment/retirement and
pending server revoke remain visible and retryable; never report all done until
both the local durable purge and the matching hub revocation are verified
(directly or through a matching already-revoked list record). Closing a view is
not Forget and preserves the approval and drafts. Ordinary lease expiry or an
ambiguous 401/403 is not proof of revocation or Forget.

Implications:

- Persist the exact immutable receipt/hub/device/scope and pending server-revoke
  intent before credential/authority removal; do not widen authority while
  retrying.
- Local purge and remote revoke proceed independently; one failing does not
  prevent immediate local retire/conceal or the other cleanup half.
- Retry uses fresh verified local identity and native Home auth; lost revoke
  responses are reconciled through the matching list before any further revoke
  mutation, respecting the endpoint's idempotency.
- A commit request may have succeeded even when its response is lost, and a
  server-side commit can survive response loss/process restart and become
  visible later. The may-have-committed intent must be durable before sending
  the commit, and combined Forget preserves exact action/hub/device/destination
  reconciliation across restart without inventing a receipt. An absent list,
  elapsed time or empty in-memory tracking never proves no hub approval exists;
  receipt-less combined Forget stays visibly and durably Pending with local
  authority retired and remote status unresolved. Later retries adopt an exact
  receipt, revoke it, and complete the exact purge; no blind commit replay and
  no timer-based or local-only proof of absence is allowed. If a commit never
  reached the hub but cannot be proven never sent, the record remains Pending
  until a future authoritative hub cancellation action is designed; an absent
  list must not be reported as complete. Only an explicit durable known-never-
  sent marker permits clean cancellation before commit; older unmarked plain
  `Unconfirmed` storage is conservatively may-have-committed.
- Older local-only pending tombstones remain pending/distinct and are upgraded
  conservatively when retained hub metadata suffices; older local-only final
  records are presented distinctly and never silently classified as completed
  combined Forget. The existing internal local-only foundation/coordinator
  methods remain building blocks, not the user Forget operation.
- Native UI/window/bridge wiring remains a later bounded batch; no UI capability
  or completion is claimed from the JS scoped-host generic concealed signal.

## D013 — native scoped launch and remembered-access defaults

**Accepted by the owner, 1 January 2027.**

Native standalone scoped launch defaults are:

- **Remember on this device** is opt-in from App details. Saving remembered
  access requires an available, unlocked keyring; an unavailable or locked
  keyring blocks saving with retry, and there is no plaintext fallback. If a
  save or cleanup only partially completes, the UI must accurately show pending
  cleanup rather than claiming nothing was saved.
- Once an app is remembered, ordinary Home activation focuses/opens its native
  window rather than creating another hidden or duplicate window.
- Explicit **Open another view** creates an independent duplicate with its own
  writable draft slot (consistent with D009).
- Ordinary startup keeps the current D010 Dashboard/workspace resume behavior;
  this batch does not automatically reopen native scoped windows on startup.

This decision settles launch defaults only. It does not authorize public
UI/AppState launch wiring while the native scoped-host lifecycle fix batch is
still awaiting parent review. D011 remains in force: there is no new signed
Kit release, tag or publication authorization.

## Decisions still needed

- Final supported mobile/PWA transport matrix, informed by physical-device
  experiments and D004's scope/complexity review.
- Signed Shell Kit publication and other release/distribution actions after
  the readiness review, implementation and platform acceptance.
