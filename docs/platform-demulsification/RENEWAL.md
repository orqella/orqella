# Remembered scoped approval — implementation contract

Implementation contract for D003/D006. Resource continuity and durable storage
are implemented. Reviewed enrollment and scoped renewal now have HTTP handlers for
local modules, forwarded apps and local-card boards. The isolated browser preview
now has trusted enrollment UI/storage and a pinned transport adapter. Standalone
work routing, remote-resource renewal and physical-device support remain open.

## Implemented durable store

`ApprovalStore` owns private `scoped-approvals-v1.json` and a lifetime exclusive
file lock under the hub data directory. The file records an independent hub
installation, absolute machine identity, typed principal/device/transport and
destination bindings, credential hashes, action receipts and revocations.
It is excluded from backup and Sync targets. Content restore leaves the
destination's approvals and denials alone; a fresh hub gets no imported authority.

Remembering is explicit and action-scoped. Reconciliation returns the original
receipt only for the same scope and credential; a revoked action cannot create
new access, and a new approval cannot reuse an old credential. The trusted owner
keeps the plaintext credential; list responses and diagnostics omit its hash.
Board membership compares as a set rather than depending on visual card order.

Successful store renewal reconstructs a five-minute approval lease from the
current process, after an exact comparison against freshly supplied verified
identity and scope. It is **not** a dashboard session or a routable page grant.
HTTP handlers must still perform fresh verification and reconstruct the scoped
resource grants before exposing renewal.

## Implemented local-destination HTTP flow

`POST /api/v1/views/approvals/review` accepts the absolute hub machine ID,
`destination: { kind: "module" | "app" | "board", id }`, connection-owner device
UUID, action UUID and display label. A current
Home session/revision and independently verified local or Serve transport are
required. The server derives the principal, transport node and fresh D007 module
binding; caller-supplied scope or inventory metadata cannot grant authority.
The review returns the destination's name and access: granted module permissions,
the app's host, or each board card's machine and permissions. It expires after
two minutes and is bound to the original live session. Feature discovery is
`views.approvals.local.v1`; it does not promise remote-card or native-PWA support.

The trusted connection owner saves a random renewal credential before
`POST /api/v1/views/approvals/commit`. Commit rechecks transport, resource and
session, then reconciles the action against the durable store. No plaintext
credential is returned or exposed to a module. Repeating the same reviewed action
with the same credential returns its original receipt.

`GET /api/v1/views/approvals` and `POST /api/v1/views/approvals/revoke` require
the current Home session/revision and expose only the original principal's
records. A failed revocation can be explicitly retried through the same route
while renewal remains paused.

`POST /__orqella/approvals/v1/renew` requires `X-Orqella: 1`, the exact durable
receipt and renewal credential, fresh original transport identity and a fresh
module binding. Local connection owners additionally supply the current local
bootstrap proof. No Home cookie is required. Serve renewal checks the current
login, node identity and browser policy.

`GET /__orqella/approvals/v1/identity` requires the same marker and independently
verified transport (including current local bootstrap proof for local callers).
It returns only the absolute machine and approval-store installation, with
`no-store`. The connection owner checks these before sending any saved credential.
It neither creates a Home session nor lists remembered approvals.

Successful renewal reconstructs current module instance/grant IDs and a
five-minute `AccessLease::Scoped`, then issues a 30-second single-use page code.
The page routes only the reviewed module and its granted host operations.
Source transport is checked on page requests; authority expiry and revocation
also end scoped streams. Relevant policy changes retire live generations without
deleting consent; a subsequent verified renewal constructs new generations.
The renewal credential belongs to the trusted owner, never the page.

Scoped module and board sessions expose `GET /api/v1/views/recovery` and
`POST /api/v1/views/module/recovery` using the same original-principal and
installation/code/access comparison identities as Home. The latter requires
the exact authorized local module or currently present board card, absolute
machine identity, current instance and complete grant IDs. Overview-only cards
can checkpoint too. No draft data is sent to these endpoints, and the returned
digests cannot authorize an operation. Scoped `/api/v1/info` includes
`config.machine_id` for the host's destination check.

Boards additionally bind a persistent definition epoch and the exact set of
fresh per-card module approvals. Rename and layout/order changes preserve
approval. Deletion/recreation or membership changes cannot inherit the old
review. Live card removal stops that card's routes without interrupting its
siblings. A new visible card never enters an existing grant. Boards containing
remote cards or missing/unverified requested cards require a complete supported
review; the handler never silently approves a partial local subset.

Forwarded apps bind the current machine and complete proxy configuration.
Renewal issues a host-only app grant with no login handoff. The application's
own cookie/storage remains its responsibility; renewal does not contact its
upstream or repeat any application action. Every app request verifies the scoped
owner's transport and current binding. Mount replacement retires its live lease
generation, including idle streams.

Revocation drops live generation senders before writing. A failed write reports
incomplete revocation and pauses renewal; explicitly retrying the revocation
persists the denial without reviving old leases. Malformed, unknown-version,
linked, oversized or different-machine stores cannot become empty approval sets.
Failure to load pauses remembered access without preventing ordinary Home use.

Limits are 256 active approvals, 4,096 total action/revocation records, 128 cards
per board approval and 8 MiB of storage. Quota refusal leaves prior approvals
untouched; no record is silently evicted to make room.

## Implemented resource continuity

Module state now has a separate persisted approval lineage. Managed updates keep
it only when both old and new trees verify under the same currently trusted
publisher, source and authority. The recorded complete code snapshot must still
match; local/unsigned changes, permission changes, changed surfaces, disabled
installations, reinstalls and restore cannot inherit it. Pending permission
additions also require review. A no-op permission save keeps this lineage.

`GET /api/v1/modules/{id}` supplies `approval_continuity` comparison metadata
after fresh file and publisher checks, off the async executor. Ordinary inventory
polls do not rehash every installed module. The value is not a credential and
does not itself authorize enrollment or renewal. `page_continuity` and draft
recovery remain stricter, independent identities.

The current execution-policy comparison includes backend commands/artifacts,
MCP declarations and sandbox policy. Changes to those reviewed controls remain
authority changes even in a signed release.

## Separate owners

1. **Connection enrollment** belongs to a native connection owner or the isolated
   browser connection origin. It supplies a verified transport/device identity.
2. **Remembered approval** belongs to the hub. It authorizes one reviewed
   device/destination binding until revoked, with no inactivity expiry.
3. **Live view lease** is short-lived, bound to that approval's generation,
   and rechecked before routing HTTP, WebSocket or host operations.
4. **Application login** belongs to the application. Renewing Orqella authority
   must not replay its login handoff, submit a form or recreate a process.

Neither a bookmark nor a saved view checkpoint is an authorization credential.
Full Home access is not required to renew an already approved scope.

## Durable record

Use a versioned, private, atomic hub store. Each approval records:

- random approval ID and generation;
- original principal, hub installation and enrolled device identity;
- transport class and verified endpoint identity;
- structured destination and exact target-machine identity;
- reviewed resource binding: durable module installation/permission epochs, app mount binding,
  or board membership plus the reviewed bindings of its cards;
- hash of a random renewal credential, creation time and display-only labels.

Keep the credential only in the trusted connection owner's storage. Modules,
forwarded apps, work-origin service workers, URLs and history never receive it.
Use established randomness, hashing and comparison helpers; introduce no new
cryptographic construction. Renewal also requires freshly verified transport
identity, not credential possession alone.

Store and quota errors refuse new remembered approvals without removing old
ones. Malformed or unsupported storage must fail closed rather than appearing
to be an empty approval set. Restore/backup cannot revive a locally revoked
generation or silently adopt a different hub installation.

## Review and renewal

Initial approval is an explicit trusted-host action. Review the destination,
device, machine and authority before remembering it. Bind the commit to a
fresh review receipt; reread the actual resource bindings at commit time.
An interrupted response is reconciled by the action ID, never by silently
repeating the approval write.

Renewal checks the stored generation, credential, original principal/device,
current transport policy and all reviewed resource bindings. Successful renewal
issues only a fresh, short-lived scoped lease. It cannot mint full-dashboard
access or extend a different target's authority.

Reconstruct leases from durable records after daemon restart; never persist
process-local `Instant`, watch receivers or live session IDs as durable authority.
Existing `Page`/app routing must consume the reconstructed scoped lease and keep
its per-request checks. Merely extending a current dashboard lease is inadequate.

Module `instance_id` and `grant_ids` change on restart. Obtain fresh IDs for
each reconstructed live page. The existing `recovery_id` binds installation,
code, permission-review epoch and policy, but also changes on ordinary updates.
**D007 is accepted:** publisher-verified ordinary updates retain approval with
the same installation and reviewed authority. Use a separate approval lineage;
do not reuse `recovery_id` and impose a review after every update. Unsigned/local
updates, source/publisher changes, permission changes and restore rotate that
lineage. Draft compatibility and live-document continuity remain independent.
For remote modules, also retain the verified machine and transport node identity.
A bare module ID, display name or `resume_id` without the permission epoch cannot
stand in for that review. Boards additionally bind their durable definition
epoch and the reviewed per-card set; new cards never acquire authority merely
because they became visible.

All requests on an old lease stop when its generation is revoked. New leases
must not resurrect old sockets; reconnect clients only after validating the
fresh lease, and never resend application messages automatically.

## User-visible outcomes

| Event | Required behavior |
| --- | --- |
| Close Home or an independent window | Keep approval; retain other views and their connection owner. |
| Ordinary expiry, same-identity restart | Renew silently; preserve mounted views/drafts where possible. |
| Offline route | Keep drafts and approval; show reconnecting; do not replay writes. |
| Missing/replaced app, machine or installation | Stop renewal; explain the changed destination. |
| Changed relevant permissions or board scope | Require fresh review; do not silently widen authority. |
| Ordinary same-publisher code update | Keep remembered approval when verified and authority is unchanged; check live-document and draft compatibility separately. |
| Application sign-out | Respect the application's login state; keep Orqella approval separate. |
| Orqella Disconnect/Forget | End the affected connection/leases, erase its local renewal credentials and checkpoints. |
| Owner revocation | Persist revocation, retire live leases, and clear affected checkpoints when clients observe it. |
| Revocation write failure | Report incomplete revocation; never report a durable success. |

An offline device cannot be forced to erase bytes immediately. It must revalidate
before restoring or displaying private checkpoints after reconnect.

## Integration order and acceptance

1. **Implemented:** durable hub store, bounded records, atomic commits and
   revocation generations.
2. **Implemented for local destinations:** reviewed enrollment and scoped
   renewal with identity derived from verified server-side transport context.
3. **Implemented for module pages, forwarded apps and local-card boards:**
   renewable scoped routing. Remote-resource reconstruction remains open.
4. Native and isolated-browser connection-owner storage, single-flight renewal,
   lifecycle events and explicit Disconnect/Forget.
   The isolated browser implementation now persists pending actions and receipts,
   reconciles an uncertain commit by reading its original action, and shares
   in-flight renewal only within one view slot. Its trusted preview UI supports
   review/commit, status checks and local Forget. Its adapter separates Home and
   renewal jars, pins the verified network node and checks machine/installation.
   Native owners and routing the resulting view grants remain open.
5. Trusted standalone host startup and restoration, including offline host assets.
6. Migration that keeps user content and application-owned storage, with explicit
   review for new authority and no credential copying into work origins.

Required journeys include expiry without Home, real hub restart, closed Home,
browser-process loss, competing renewals, changed destination/permissions,
revocation during a live socket, unavailable storage, and uncertain submissions.
Actual Android/iPhone cold launch and suspension/termination remain release gates.
