# ADR 0010: A public boundary for interchangeable shells

- Status: accepted
- Date: 2026-12-14
- Accepted: 2026-12-16
- Extends [ADR 0009](0009-shell-bundles.md)

## Context

Under ADR 0009, installing another set of HTML and JavaScript files did
not give that UI the parent side of the module SDK. The official shell
implemented the host, supplied shared module styles and exposed private
details to clients. Alternatives had to reproduce parts of the UI even
when their presentation was entirely different.

## Contract

Keep one loopback listener and the daemon as the serving origin. Retain
independent shell releases, a working embedded official UI and local recovery.
Preserve HTTP 1.1 under `/api/v1`, module API 1, SDK and broker protocol 1,
and dashboard document 3 for compatible changes. Bundle format and runtime
library versions evolve separately from these protocols.

The daemon owns shared data, grants, machine routing, module resources and
installation. A documented parent protocol and reusable browser host connect
the UI to unmodified modules. Client adapters expose their capabilities
without depending on the UI's DOM. The official shell uses the same interfaces
as an independent shell.

Choosing a UI is distinct from trusting code. A shell executes with the
privileged hub session. A support profile describes what the UI implements;
it cannot restrict what the session authorizes. Module grants remain separate.

### Review map

| Owner | Responsibility | Boundary |
| --- | --- | --- |
| Core daemon | Authorization, grants, shared state, machine identity, package verification and recovery | [Runtime](../ARCHITECTURE.md#shell-bundles), [security](../SECURITY.md#trust-model) |
| Shell Kit or independent host | Session lifecycle, private module channels, browser transport and workspace edits | [Startup and wire contract](../shell/WIRE.md), [host methods](../HOST_API.md) |
| Dashboard product | Navigation, presentation, disclosed features, accessible actions and error states | [Author workflow](../shell/AUTHOR.md) |
| Client | Origin and transport isolation, native integration, frame registration and cancellation | [Adapter 1](../shell/WIRE.md#client-adapter-1) |
| Release maintainer | Artifact identity, checks, signing, migration and pinning the recovery copy | [Release workflow](../RELEASE.md#release-workflows), [cutover](../shell/migrations/cutover.md) |

Ordinary entry verifies the session before returning the selection inventory.
Resolve development override → permitted client choice → hub default in
that order. Recheck the exact revision, approval, compatibility and verified
bytes at launch. A blocked selection leads to [recovery](../RECOVERY.md#dashboard-releases),
not an implicit downgrade. The embedded escape bypasses selection but still
requires dashboard access.

| Client target | Required check before claiming support |
| --- | --- |
| Browser | Chromium, Firefox and Safari/WebKit, loopback and authorized remote access, blocked storage and isolation fallback |
| Desktop | Linux, macOS and Windows native WebViews, isolated application origins, native recovery and downloads |
| Android and iOS | Minimum and current WebViews, both available transports, profile separation, suspend/resume, Back and handoff |
| Shared-origin Connect | Explicit opt-in and evidence for the exact release, independent simultaneous hubs and reconnect on binding loss |

These are verification targets. Simulated adapters, synthetic tailnet
traffic and desktop browser emulation do not certify devices. Architecture
acceptance records the design; publication requires separate release evidence.

## Publisher and package approval

Any privileged dashboard session, including an authorized remote client,
can approve a new publisher or unsigned local package after an explicit
confirmation. No additional local proof is required. Identify the target
hub, publisher key and source or exact local package digest, and privileges
in the confirmation. Authorize only the reviewed subject. Approval of one
unsigned package never establishes a trusted update channel.

The confirmation prevents accidental approval; it does not isolate a
privileged shell from the session it already controls. A module, peer
credential or MCP profile does not itself constitute a dashboard session.

Each product has **one privileged document**, `web/index.html`. A second
entry would need an independent authorization check, installation binding,
client adapter, recovery shortcut and readiness watchdog on every client.
Use in-document navigation and deep links instead. Include secondary HTML,
XML and SVG files in the verified inventory, but serve them as data or
images. A direct navigation must not turn a cached asset into a second
privileged page. This applies equally to live previews. Module documents
and isolated applications follow their own delivery and access rules.

## Selection

The hub has a default approved shell and a policy allowing or disabling
client overrides. A browser profile, Desktop installation or mobile app
can remember an approved alternative independently for each hub. Connect
must partition choices by hub even when the web origin is shared. Selection
does not grant publisher trust or change the target machine for modules.
Clearing an override follows the current hub default.

An explicitly configured live development directory (`ORQELLA_WEB_DIR`
or `[server] web_dir`) takes precedence hub-wide, including remote clients.
Show development mode to clients and let recovery bypass it. Editing live
sources does not create publisher trust or modify approved selections.

## Compatibility profiles

Core is sufficient for default selection: session handling, compatibility
checks and a reachable recovery path. Module hosting, additional surfaces,
apps, remote targets, shared workspace, Build, administration and fleet
are separately declared promises. Show capabilities before selection and
allow opening the official interface for omitted workflows. Device and
transport support are tested independently of feature coverage.

Android requires origin-scoped messaging and document-start injection.
Show native update instructions, Retry and Disconnect before loading any
dashboard if either is unavailable. Full apps also require isolated WebView
profiles keyed by hub and canonical app host. Ports alone do not partition
cookies. Without profile support, continue serving dashboards and modules
but refuse full-app launches with a WebView update explanation.

## Distribution

Maintain the Shell Kit, contracts and conformance suite in the core
repository. Publish versioned kit artifacts on a separate release track.
Bundle a pinned version with each UI rather than loading a moving runtime.
The documented protocol remains usable without this library.
Distribute a downloadable archive of browser ES modules, TypeScript
declarations, examples and checksums. The starter includes its pinned
runtime. No package registry is needed. The existing official update key
signs the canonical SHA-256 line for the versioned kit archive, including
the conformance runner. Verify that signature and match the exact expected
filename and bytes before extraction, including during release comparisons.
This authenticates author tools; it grants no dashboard publisher approval.
Keep the independent Atlas project in `examples/atlas/` and ship its source
in the archive. Exercise its own build from the extracted distribution in
a clean directory, with only a daemon executable and public artifacts.
Use `orqella/orqella-atlas` as the release-only GitHub repository for
`io.orqella.examples.atlas`. Its `shell-vVERSION` tags and signed bundles
form an independent update channel. Keep the implementation in core;
the release repository does not maintain a second copy of the source.
Sign Atlas with a dedicated minisign key held in a protected CI environment.
Keep the official update key out of Atlas signing. Verify the public kit
and daemon with the official key and approve Atlas separately on each hub.
Use one Atlas archive for browser, Connect, Desktop, Android and iOS
round trips. The same independent UI must switch back to official and
preserve the workspace on each. Simulated adapters do not sign off devices.

Authors provide a dedicated static build directory. The packager derives
the complete public inventory, including lazily imported code, from that
directory. Signed metadata covers the inventory. The product ID alone
does not identify an installation: different publishers of the same ID
coexist, identified by source and key. Unsigned local packages have
separate provenance and require confirmation for each digest.

## Cutover

Start the supported shell boundary at bundle schema 2 and client adapter 1.
There is no pre-cutover support window, parallel release feed, permanent
schema 1 loader or stock-specific native shim. The [maintenance policy](../DASHBOARD_SUPPORT.md)
adopted 2026-12-17 supports the latest stable line only. This does not retire module
protocol 1, HTTP 1.1 or the ability to use peers with fewer capabilities.

The Windows installer must contain the exact [reviewed Desktop setup](../WINDOWS_SIGNING.md#review-the-desktop-pair)
for the daemon release. Pin its version and SHA-256 in the tagged daemon
checkout. Missing or unverified inputs or an absent combined installer block
the entire daemon release, including other platforms.

Use a single Desktop release workflow. Complete all native signing,
notarization, stapling and updater signing before publication. Verify the
combined draft against the original platform builds and the Desktop updater
key. Corrections after publication require a new Desktop version, never
replacement archives, signatures, checksums or updater metadata.

Every public daemon release requires an official signature covering the
final archives **before** any downloads are published. CI or an offline
signer can sign the reviewed builds. Keep the binaries in a private draft
until the publication job verifies them against the original build receipts
and the signed manifest. Do not publish checksum-only releases.

At cutover the standalone official dashboard tests against a reviewed core
commit, including its SDK and **existing** embedded fallback, and a pinned
Connect commit. Verify the signed kit before extraction. Run the standalone
tests and conformance suite on the packaged candidate before signing it.
Only then advance the daemon's embedded pin. This avoids requiring either
project to build against an unpublished future revision of the other.

Website and mobile compatibility checks build a locked daemon, kit and
both dashboard fixtures from a reviewed public core commit with its recorded
embedded revision. Pin the uncompressed kit tar and the two manifests in
each client repository. Verify all packaged assets before testing the shipped
adapter. Keep checks of actual signed downloads in release acceptance, so
routine site deployments do not depend on release download availability.

Offer an explicit one-time import of compatible schema 1 packages. Verify
the original tree, convert a staged copy and validate it as a new package.
Keep the original intact. Imported bytes have local provenance, not a new
publisher signature. If conversion or selection is unavailable, the
embedded UI remains accessible.

Public Connect is a separate opt-in deployment profile because it uses
shared origins. The official UI supports it. An alternative must declare
support and pass the Connect suite; otherwise offer the official UI for
that connection without changing the client's preference or hub default.
Use **publisher attestation**. Bind a passing report to the exact static
tree, product ID, release version and recognized Connect suite. The signed
manifest covers the claim. For unsigned packages require explicit review
of the report as well as approval of the package, including on fresh
restore and reapproval. Check the generation actually being opened, even
for rollback or known-good launches. The embedded official recovery copy
ships as part of the daemon. No external verifier, upload or online check
is needed: the hub verifies scope and integrity, and the user trusts the
publisher or local author to report results honestly.

Bind each public Connect tab independently. A stale or lost transport
requires reconnect; never send traffic to the most recent, focused or
only remaining tab. Routing is not origin isolation: use this mode only
for mutually trusted hubs, dashboards, module pages, apps and site code.
Check the original controller binding on resume and before opening sockets.
Worker replacement or loss of its in-memory bindings ends the connection;
only a new Connect launch registers a new transport. Ordinary hub session
expiry can reverify Serve identity on an intact transport.

Dashboard permission saves use a reviewed endpoint, never an unconditional
retry. Bind the review to the target daemon's live installation, policy,
effective sandbox and exact grant revision. If the machine cannot verify
the review, display its grants read-only and explain how to update it.
This does not disable other operations on older peers.

**Cut access, finish jobs.** Withdrawing a module permission ends the
affected requests, sockets, streams and outstanding tickets. Suppress any
late result, including a conversation launch. An agent job already accepted
by the builder continues independently; interrupting an edit can leave a
partial workspace. Record acceptance before waiting for a session. Never
resubmit on denial. A new approval does not revive the previous grant.

**Apply grants live.** The daemon publishes a cursor for each machine and
an instance ID per enabled installation lifetime. Update all open copies
of that instance in place. After a peer restart, automatically resume
only when the same machine, enabled installation and unchanged files
are verified. Use new credentials for new requests only. The private
installation epoch rotates on publication, disablement and restore.
Missing proof, ambiguous files or a changed origin policy require Reopen.
Code replacement, even at the same version, disconnects the old document.
Keep it visible for copying out work and
offer **Reopen** with an unsaved-work warning and fresh inventory check.
Close disabled or removed documents. Never replay a previous private path.

**Close views on confirmed peer withdrawal.** An unreachable peer may
return. Keep its edits visible while access is paused and verify continuity
before resuming. If the hub's machine inventory confirms removal or an
access denial, retire the peer's documents and pending work, explain the
loss and offer **Open this hub**. Never automatically open a same-ID local
module or restore the closed view when the peer reappears.

**Keep private module routes in memory.** After following a conversation,
file or other deep link, save only a return marker with machine and module
IDs. On reload explain that the private page was not saved. Offer **Reopen
module** at the original machine's root entry or **Home**. Never replay
the route, run a launcher automatically or substitute a different machine.
An ordinary module start page may still resume, and a new explicit link
takes precedence over any saved view.

**When a hub check fails, pause and verify.** A temporary network error is
not a logout. Retain visible module edits, stop host operations and show
that access is paused. Only retry session and inventory reads. Compare
the original hub session revision before refreshing each machine and
applying current grants. An uncertain module needs Reopen; a different
or lost session locks the dashboard. A successful check must not submit a
queued write, reopen a socket or resurrect an earlier request.

**Only a module's own agent jobs.** A job ID identifies a record, not an
authorization. Status and viewer lookup require the initiating installation's
private owner ID and current `agent` permission. Preserve ownership across
restart, same-source/same-signer updates and reapproval; rotate it on
reinstall, source or signer change. Do not infer ownership from a module
name, retained settings or a Build edit target. Explicit session links
remain independent of job lookup. Older peers must update for lookup by ID.
An unrelated permission edit does not end otherwise authorized transfers.

Backend and MCP access cannot be approved in advance for an unsupported
platform. The destination checks its OS allow-list and whether the module
provides a command or matching artifact. Strip these two grants on restore,
scan and installation if support is absent. Require a fresh review when
support becomes available. Missing dependencies or failed startup are
operational errors, not changes to platform support.

External links may open directly after user interaction in the source
frame. Otherwise, including blocked popups, show the host and an explicit
Open action. Expire the offer with its initiating document. Native adapters
must not bypass this decision. Never replay the link automatically.

Git module review can approve an unfamiliar verified signing key for one
release on one destination. This does not trust its publisher. Unsigned
releases need a separate decision; invalid signatures fail. Changing the
signer at the same URL keeps settings and data, clears grants and requires
individual review even for rollback. Warn that the new code sees existing
settings. These reviews cannot be included in Fleet bulk approval.

Build repairs preserve review requirements. Interrupted Build workshops
may still have external writers. Keep them, active jobs and pending reviews
out of bulk cleanup and automatic pruning. At capacity, reject new jobs
until a slot is available rather than evicting protected work.

## Tailnet route continuity

Bind manual Tailnet routes to a unique Tailscale node ID during pairing.
Require Direct for those routes. Never fill in an absent ID later from a
matching address. Retain a paused machine during uncertainty, without
contacting the old address, offering Wake or choosing a namesake. Resume
when the original node is verified, including at a new DNS name. Require a
fresh pairing for a replacement or unbound route. Keep independent verified
routes available. Discovery must also confirm a renamed hub's machine ID.
Once a different machine ID has been observed, keep the mismatch across
restart, denial and offline probes until the original identity is proven.
Require **fresh native proof** after Direct withdrawal or loss of verified
identity. End affected sessions, live connections and pending native codes.
Keep the pairing so a verified client can reconnect without a pairing code.
Desktop retries while the paired hub remains selected, backing off to once
per minute. Disconnect, switching hubs or quitting stops retries. Never
automatically sign back in after revocation or a change of installation.
**Stop on selection.** Selecting another Desktop hub cancels the previous
connection and all its retries before checking the new hub. If verification
fails, stay in Settings until the user selects a destination. Explicitly
opened Settings stays open during background reconnect; an automatic
startup waiting screen yields to the verified dashboard.
Reopening the verified hub can discard unsaved WebView edits.
Keep the discovered machine-to-node bindings locally across restarts, with
display names for offline rows. Do not transfer them in backups or Sync.
Only a verified new pairing may replace an established binding.
If a reinstalled hub has a new machine ID on the same Tailscale node,
pairing it creates a separate destination. Reserve the displaced ID across
restarts. Keep its links paused until that ID is explicitly paired again;
the user may instead edit individual dashboard links to the new machine.

Standalone Desktop can use the system Tailscale node list when a local
daemon is absent or Direct is off locally. Verify the remote hub before
connecting or unlocking, including on automatic reconnect. Rediscover
unbound entries or pair them again if they hold a device credential.
Retire shared Desktop origins for **all** conflicting profiles. Never copy
ambiguous browser storage to either hub or reuse a retired assignment.
Preserve unambiguous origins, credentials and shared dashboard data.

## Shared workspace

Card visibility, order, position and dimensions all use the same identity:
bare IDs refer to the hub, `node:module` refers to a peer. Never infer
peer layout from an old bare entry while displaying or editing a dashboard.
Explicit sync uses that destination's entries first and then hub defaults.
If an ID and a name would replace two different dashboards, fail just that
destination without touching either. Use the checked peer operation, never
fall back to one that may silently delete data.

Retry only the failed machine IDs from the last Sync of that dashboard,
using the original saved revision. An explicit new Sync still includes all
machines. The hub tracks one-use receipts in memory and rejects stale or
superseded retries. This keeps edits on successful destinations intact.
Each included destination applies Sync under its ordinary dashboard lock
in a single request. Sync replaces a concurrent edit committed before it;
a later local edit must use the new revision. No destination preflight or
automatic conflict copy is requested for this explicit replacement.

Unknown fields are hub-local. Sync projects only standard fields in both
directions, including nested card geometry. Keep the destination's extensions
on a matching dashboard ID, its profiles and retained local cards. Do not
transfer them on a name-only replacement, or discard them to fit a size limit.

Recipe 1 machine slots can carry their own anonymous geometry. Require a
different mapping when two copies would become the same destination card.
Migration of official browser queues requires a recorded owner. Discard
unowned dashboard caches and pending writes rather than claiming them for
whichever hub first uses the origin.

An offline pin edit retains the pin snapshot revision the user saw. Retry
edits to unchanged keys. If that specific pin changed on the hub, keep the
hub choice and offer one click to apply the local choice against the newly
reviewed revision. Never judge precedence by wall-clock time. An unpin
followed by a re-pin is a change even with identical timestamps. Other
machines' and modules' pins continue to sync independently.

The 50-dashboard limit also applies to conflict copies. When a copy cannot
fit, keep the edit locally, offer a private download and allow a retry after
space is freed. Never evict another dashboard. Warn when browser storage
refuses the draft and only the current tab holds it. Scope drafts by verified
hub, product, installation and target. Separate each writer; resume only
the matching edit on reload, with explicit recovery from another tab.

When two devices reorder the dashboard list differently, keep the hub
order, merge unrelated definition edits, and offer **Apply my order** or
**Dismiss**. Compare the relative order of IDs surviving from the original
list. Applying an order rearranges only those slots, keeping additions
in place and never recreating deleted dashboards. Use the reviewed revision;
if the order changes again, show the new order for another decision.
Signed official releases and the embedded fallback share the `official`
scope. Local packages with the same product ID cannot inherit that scope.

## Theme publication

The serving hub owns generation and selection. Capture its selection revision
at submission. After publishing a valid theme, apply it only if that revision
still matches under the configuration write lock. Every explicit choice,
including switching back, supersedes pending automatic choices. Closing a tab
does not cancel the job. A newer choice or a failed configuration write leaves
the result available in the picker. Personal overrides never enter the agent
workspace, public style fingerprint or module frames.

## Updates and recovery

Publisher approval binds exactly one product ID, signing key and release
source. Changing any of them requires fresh confirmation. Automatic
application is off by default. A signed update must match all three.
With background checking enabled, contact the hub default and only those
other signed installations explicitly opted in on this hub. Authorize
automatic installation separately for each one. Changing a client preference
does not opt anyone in. A non-default update must never select that product.
Pinning pauses checks and installation; revocation clears both permissions.
Allow GitHub Releases or a static HTTPS feed. Revocation disables future
launches and updates, invalidates saved choices and resets an affected hub
default to embedded. Retain the files for inspection. A new approval must
not resurrect a stale client preference or a terminated session.

End sessions that loaded the revoked installation. Track the installation
and approval at verified document delivery, including temporary launches and
previous releases. Keep the association if the tab navigates away or changes
products. Removing the installation also withdraws its approval. Disconnect
the session's live streams and sockets, not the entire device pairing.
Other sessions, even from the same device, stay signed in. Warn about
unsaved work and shared tabs before confirmation. Already executed JavaScript
cannot be recalled by deleting files or terminating a session.
After shell revocation, pause automatic Serve sign-in for an affected
cookie. Require an explicit **Reconnect** on a daemon page after closing
old tabs, then verify the current Serve identity and policy. A reload,
back navigation or session check alone must not sign the browser back in.
Ordinary expiry and unrelated sessions keep their existing behavior.

**Keep paired identity.** For a signed-out paired Desktop, the same daemon
page requires Reconnect. Desktop checks the original Tailscale node and
supplies a fresh one-use native code to the hub with the challenge. Bind
confirmation to the withdrawn session's pairing generation. Recheck the
source and issue a paired session even when browser control is off. Neither
a browser exchange nor a new pairing can redeem that challenge. Revoking
the original pairing ends the replacement session too.
**Require manual Connect** if Desktop saw the sign-out and the challenge
is gone. Remember only the signed-out state in the private profile, never
the cookie or challenge. Restart in Settings and wait for explicit selection.
Ordinary outages retain automatic reconnection.

Keep the current and two previous releases per installation, plus pinned
and known-good releases. A failed launch offers embedded recovery rather
than permanently switching everyone. Changing the hub default or
downgrading a product requires explicit confirmation.
Rolling back pauses automatic application for that installation. Keep
checking for updates and permit manual updates. Only user action can
enable automatic application again.
Record the highest installed version per signed installation and remember
each version's manifest fingerprint after pruning. A feed update above
the active version but below that high is manual only: show the previous
high before confirming. Re-enabling automatic updates permits that high
or a newer version, never an intermediate release. Reject a previously
installed signed version if the publisher changes its manifest.
Removing a signed installation keeps the hashed binding, version numbers
and manifest fingerprints on that hub. It removes the files, approvals and
update permissions. Reinstalling requires fresh review, including for a
removed official publisher. Reinstallation and restore cannot erase the
destination's version history. A backup cannot assert unverifiable history
for releases that were pruned on the source.

If the registry is unreadable or missing from an existing generation store,
explicit offline reset moves the entire damaged tree outside the restore
target. Keep it for inspection, never as a source of trust. Start embedded,
allow local review and restore, and require a separate, revision-checked
acknowledgement of lost downgrade and version-reuse protection before any
signed installation or approval. This is a destination decision. Restore
cannot import or clear it. Even the official signed channel requires fresh
approval after this reset. A normal reset of a readable registry preserves
history and requires no such acknowledgement.

With a readable registry, exact repair may replace an approved retained
copy without activating it. Ordinary backups fail on unverifiable releases.
Explicit partial backup lists omissions in the archive and in the CLI.
Restore requires separate consent for quarantining damaged destination
copies and an exact review for active, pinned or known-good releases.
The restore journal must recover the original tree on interruption. Preserve
signed history, never inherit approval from the backup, and never silently
promote a retained copy when the active release is damaged.

The official choice follows verified updates for `io.orqella.shell` at
the built-in repository and key. Embedded recovery always opens the
compiled copy, even after updating. Applying a fleet update uses each
target's own selected channel, never the initiating hub's publisher.

Manual daemon and shell confirmation (including both CLI commands) authorizes the exact releases
shown for the reviewed machines. Verify the destination, installed version,
source and candidate again before installation, including in a separately
started updater. Skip changed or unverifiable targets and continue with the
other confirmed machines. Never substitute a newer release, follow a changed
default, include a newly discovered machine or fall back to unchecked apply.

Require a trusted minisign signature over the final platform archive hashes
for every daemon update, including direct CLI use. A signed version and
commit plus an unsigned checksum does not establish publisher approval of
the binary. `update check` supplies the release review ID; `update apply
--review <id>` verifies it again. Bare `apply` may only finish an existing
pending restart. The official repository defaults to the built-in key.
An unverifiable release has no install action. Initial installers have a
separate verification path.

Restoration uses approvals on the destination, not authority from the
archive. Verify the signed metadata again and require an existing binding,
or an exact previously approved manifest for local content. Leave other
restored releases disabled, including those revoked since backup. A new
installation starts embedded until someone approves a restored product.
Protect a newer or pinned destination release against an older or conflicting
backup. Keep destination-only installation records, including pins and
revocations, and preserve known-good generations. Report conflicts and
retain the archived release for explicit approval and rollback. Do not
restore cached checks, client choices, live development paths or opt-ins
from a different machine.

Provide a daemon-owned recovery page independent of the selected product.
Expose it through a keyboard shortcut, native menu and visible action in
each shell's own UI. Include local CLI reset for offline recovery. No
persistent overlay is required. Recovery still requires authorization.
Reserve only Ctrl/Command+Shift+Period inside focused module documents.
The SDK reports the action on the private channel. Modules can imitate
it, so require a dashboard-owned confirmation before leaving. Cancel
returns focus and closing the channel dismisses the offer. Keep Search,
Escape and ordinary input inside the module.

Broker nested module HTML in opaque frames. Their cookie-less child
navigations cannot authenticate, even for a file beside the parent page.
Keep the same session requirement on HTML. Support static embeds and the
SDK's `loadFrame` for dynamic embeds. The active host restricts each
request to its module and target, and the browser preserves the parent
sandbox and CSP. Provider frames keep their independently validated policy.

If the selected files are missing or fail verification, show recovery
first. Do not automatically execute an older privileged release. Offer
**Open known-good once** for a previous approved, compatible generation
of the same installation. Bind this launch to the registry revision and
known-good UUID and verify its contents again. Never select another
rollback slot implicitly. A reload retries normal selection; neither the
one-time launch nor its failure changes preferences or automatic updates.

An installed UI reports usable navigation with `orqella:shell-ready`.
Offer a temporary recovery dialog on startup script failure or after ten
seconds without this signal. Keep waiting rearms the timeout; readiness
closes the dialog. Neither the timer nor the signal can select, approve or
mark a release known good. Recovery and the compiled UI have no watchdog.

Keep open tabs on their captured bytes when the normal launch changes.
Offer **Reload** and **Later**, naming the new destination. Never reload
automatically for publication, rollback, selection or override changes.
Warn about unsaved work, then check that the destination is still the one
shown. A failed check or changed destination keeps the current tab open.
Dismissal belongs to that document and destination, not the registry or
other tabs. Revocation and removal still terminate affected sessions.

## Performance budget

Compare matched optimized builds on the same machine, using the official
UI with and without a configured chooser. Gate both cold and warm median
time to a working local module at baseline +100 ms, requests at +10,
transferred bytes at +192 KiB and steady JS heap at +16 MiB. Exercise 24
simultaneous cards and 24 sockets. Local recovery must be usable within
two seconds of invoking it. Measure remote access separately from loopback.

## Host action scope

Every module surface receives only its own machine in `context.nodes`,
identical to `context.node`, with `id: "local"` even on peers. This is
independent of the module's grants. For discovery the module must request
`nodes.list` with `nodes.read` on its own daemon. A peer module never
inherits the serving hub's machine inventory. Keep the current peer route
segment in `context.module.remote_node` for scoped resource URLs.

Only the target machine's module declaration can authorize third-party
frames. Revalidate peer `frame_origins` with the local manifest rules.
Reject the whole declaration on invalid input and still run the module
with self-only frames. Do not consult a same-ID local installation.

Bind microphone capture to the initiating document's private channel.
Stop at five minutes or 20 MiB and discard the clip on either limit,
cancellation or lost permission. Report an error instead of sending
truncated audio. When a request to stop arrives, release the microphone
before waiting for a grant recheck.

Peer app and conversation launches may name another machine only if
the source and hub can verify the same stable machine ID over authenticated
routes. Reject missing, ambiguous or stale identities before submitting
work. Never infer a destination from a name. Resolve `local` relative to
the caller. Rebuild app hosts on the hub and expand paths on the final
client origin. A one-time login handoff has 15 seconds for both a client
load event and a positive, session-bound delivery receipt from the hub.
An iframe can fire `load` for HTTP failures and blocked-cookie pages. The
receipt verifies successful proxy delivery, not the app's authentication
decision. Native views wait for the same check. On failure or timeout
discard it, stop the launch and offer an explicit retry via the launcher
module. Never go straight to the destination or replay the handoff.

Directly choosing a machine or opening its module may wake it on a verified
route. Only the explicit wake operation may send packets. Resolving a route,
restoring a tab, probing support, polling an inventory or serving a resource
never signals user intent. Keep the old selection until the hub verifies
the live identity and the client obtains the requested inventory. Cancel
stops waiting and switching; a packet already sent cannot be recalled.
When switching from a module page, the official dashboard opens the same
enabled module ID at its entry page or returns to Home. Never carry the
private route across machines or substitute another ID by display name.

Peer links may wake a sleeping target only if the caller and hub previously
verified the same machine ID and their route bindings still match. Neither
a display name nor a cached record may select a page. After waking, verify
both routes live, require the original ID, and check the page inventory.
When this cannot be verified, leave selection to the user.

All app hosts, including local bookmarks, require access. The daemon owns
unlock and returns to the requested page. A single-use code scoped to the
target and host establishes a distinct app cookie bound to the authorizing
session. Neither clients nor proxies share dashboard cookies with apps.
Only top-level GET navigations can enter the bookmark flow. Embedded apps,
sockets, and ordinary requests fail closed when their grant is missing.

`fs.pick` lets a hub module ask the user to choose a directory on the hub
or a connected peer. A peer module can only ask for its own machine. The
trusted host identifies the destination and returns only the chosen path
or cancellation. Verify the grant on the calling machine, even when the
folder is elsewhere.

## Agent Harness

The registry, conversation default and startup destination belong to the
module's settings document. The official Agents tab mounts the same document
as any other host. No shell-specific frame name, registry messages, backend
paths or required first-party IDs belong in the kit. CLI setup seeds declared
configuration on first installation only. It never edits private registry
files or replaces an unavailable choice. Build uses its own hub configuration.

Build edits require the reviewed agent revision, including changes to
hidden values. Editing unrelated fields preserves credentials. A different
command or preset must not inherit them: require replacement or removal.
Setup and command overrides cannot silently transfer them either.

Generated settings use sparse revision-checked edits on the owning machine.
Same-source updates keep compatible settings, reset invalid fields to their
defaults and omit retired keys. Keep displaced values only with the private
code rollback point. Show the affected keys, including restorations, before
confirmation. Restoration requires a matching installation lineage.

Keep `orqella_module_configure` a single agent action. Check target support,
read the module revision immediately before writing, and patch only the
supplied `values`. A supplied key replaces the value present at call time,
even if the agent saw an older value earlier. Reject a race during the
call without retry or fallback. An older peer without checked writes is
read-only for this tool.

`machines remove <id>` targets the pairing active when the command runs,
even if it replaced an earlier listing. Resolve the revision immediately
before removal. A missing or changed revision stops removal without retry.

Revocation is immediate and scoped to the pairing generation. Bind native
activation codes, sessions, socket and media grants, live streams and
outgoing paired routes to that generation. A second pairing of the same
machine creates a fresh generation. Other clients and independently
authorized Tailscale routes continue to work.

Record revoked and superseded credential fingerprints privately on the
destination, independently of the portable pairing file. A failed write
does not reopen access. Keep incomplete removal visible for a newly
reviewed retry and warn if neither write succeeded: restarting could
restore access. Check both saved credentials and routes before restoring.
For a shared peer secret retired by `rotate-peer`, keep the destination's
current valid secret or issue a fresh one. Preserve other credentials from
the archive. A fresh installation starts without this history.

## Acceptance

Two independently built shells must operate on the same unmodified modules
and shared documents across supported clients. Installation, selection,
independent updates, rollback and offline recovery must preserve grants and
user data. An author must be able to reproduce this using public materials.
