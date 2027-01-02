# Implementation evidence

## 31 December 2026 — native Desktop local approval coordinator

The bounded local only native coordinator is in
`client/desktop/src-tauri/src/approval_coordinator.rs` with only
`mod approval_coordinator;` added to `client/desktop/src-tauri/src/lib.rs`.
It owns one `ScopedApprovals` and is compile wired through
`open_local`/`LocalDaemonTransport`/`DesktopLocalConnection` using existing
local bootstrap probes and the existing local Home/review/renew endpoints.
Remote paths return `UnsupportedRemote`; no Serve identity is fabricated.

Identity preflight (fresh local bootstrap, machine/installation and profile
generation) precedes every keychain credential read/store or network send.
Review/commit/list/revoke use a native-only Home cookie container with cache
identity bound to profile generation, verified installation, base URL,
bootstrap auth fingerprint and parsed session lifetime; 401 invalidates only
the exact matching cache entry (preserving newer concurrent caches), 403 policy
denial keeps the cache, safe list reads may refresh once, and writes
(review/commit/revoke) never replay. Renewal uses a distinct cookie-free client
with bootstrap proof. Responses are redirect-blocked, length-bounded and
strictly DTO-validated; the list cap is derived from Core's documented 8 MiB
`ApprovalStore` serialized bound (valid Core-bounded large lists are accepted,
oversized responses rejected).

Review results are retained for explicit confirmation; commits are attempted
once and uncertain results require read-only reconciliation without replay.
Local Forget returns retained pending purge tokens and remains distinct from
explicit server revoke; observed `revoked_at` through reconciliation drives
local pending Forget, and transient failures never mark revoked. Renewal grants
are opaque single-use handles; consumption is coordinator-owned under fresh
identity/profile/operation/window-intent/deadline checks, returns only an opaque
non-serializable redemption request with redacted Debug, invalidates on
Forget/profile changes, preserves single-use concurrently and prunes consumed
IDs only after their recorded deadline. Expiry starts conservatively before the
renew request.

Verification: focused coordinator tests **14 passed, 0 failed, 1 ignored**
(ignored only for the environment-gated disposable daemon journey); the
disposable real-daemon local review/commit/renew/reconcile/revoke journey
passed manually against a temporary `ORQELLA_HOME`, isolated port and module
with fake keychain/persistence, then removed. Full client workspace:
**140 passed, 0 failed, 5 ignored** (`orqella-desktop` 81 passed + 1 ignored;
`orqella-desktop-gateway` 48 + 1 existing ignored; `orqella-desktop-transport`
11 + 1 existing ignored; two existing integration tests ignored). Client
`cargo fmt --all -- --check`, `git diff --check`, and strict workspace Clippy
(`cargo clippy --workspace --all-targets -- -D warnings`) passed.

Explicit boundary: there is **no** Tauri command, UI, window host, deep-link
launch, advertised capability, real grant redemption host, native checkpoint
purge bridge/finalize, remote/Serve coordinator support or runtime AppState
snapshot wiring. `NativeRedemptionRequest` is only a future native-host
boundary (host must revalidate deadline/current operation immediately before
one actual redemption, never cache/replay). `open_local` is compile-wired only.

## 31 December 2026 — native Desktop scoped-approval storage foundation

The first bounded Desktop local-module slice now has native remembered-approval
ownership/storage only, in `client/desktop/src-tauri/src/scoped_approvals.rs`
with only `mod scoped_approvals;` added to `client/desktop/src-tauri/src/lib.rs`.
The credential exists only behind the injected vault boundary; production
`KeyringVault` reuses the existing `keyring_entry` API with no plaintext
fallback. Additive private metadata (`scoped-approvals-v1.json`) uses the
existing atomic config-file pattern beside `profile.json`, holds no credential,
and is held under an exclusive lifetime `scoped-approvals-v1.lock` so a second
owner refuses with `AlreadyOpen`. Exact hub installation/machine, device,
module destination, action, receipt and immutable purge scope are validated;
duplicate loaded receipt IDs/generations are rejected along with duplicate
actions, and corrupt storage bytes are preserved. Prepare uses a durable
non-authoritative `Preparing` intent before keychain storage and persists
cleanup-pending state when possible, so an uncertain prepare cannot become
authority after restart.

Explicit Forget is split into `begin_forget` (durable immutable-scope,
credential-free tombstone + keychain removal) and `finalize_forget` (typed
token bound to action/local-generation/device/scope plus matching
`PurgeCompletion` after an injected durable checkpoint fence+purge), with
same-token idempotent retries and stale/mismatched token rejection.
Legacy/unconfirmed intents use the explicit no-checkpoint branch. A future
native checkpoint bridge is **not** implemented; `CheckpointPurge` /
`PurgeCompletion` are the tested trusted-caller boundary only. There is **no**
Tauri command, UI, window ownership, transport, hub HTTP coordinator, native
checkpoint purge execution or end-to-end Forget claim yet.

Verification: focused `scoped_approvals` tests **21 passed, 0 failed** (parent
independently passed the final 21 focused tests and inspected duplicate
validation). Client workspace: **126 passed, 0 failed, 4 existing ignored**
(`orqella-desktop` 67 including the 21 foundation tests;
`orqella-desktop-gateway` 48 passed + 1 existing soak ignored;
`orqella-desktop-transport` 11 passed + 1 existing Tailnet probe ignored; two
existing integration tests ignored for display/Minisign). Client
`cargo fmt --all -- --check`, `git diff --check`, and strict workspace Clippy
(`cargo clippy --workspace --all-targets -- -D warnings`) passed. Tests used
injected fake keychain/persistence/purge only; no real OS keychain mutation,
push, release, deployment, restart or paid CI was performed. Coordinator
transport/UI/checkpoint-purge work remains the next slice.

## 31 December 2026 — bounded standalone browser local-module preview

The standalone browser destination host is verified for the bounded
local-module preview: a trusted Website destination can renew a local module
approval without Home, mount the module from the isolated work origin, preserve
the document and draft across ordinary renewal/restart, and apply exact-scope
Forget. Core scoped pages expose the exact public shared assets needed by the
browser broker (`/assets/theme.css`, `/assets/themes/current.css`,
`/assets/module.css`, `/assets/logo.png`) without private theme overrides, and
Core Kit exposes the scoped CAS adoption API with focused session/adoption
coverage. This batch promotes the accumulated local Shell Kit contract to
development version `0.1.12` with a reviewed migration digest for scoped
approval adoption (opt-in only; ordinary default/CAS resume semantics remain
unchanged), updates the explicit conformance workflow lists and Atlas build
input, and commits the Core slice locally without a tag or signed release.

Verification on the current Core tree:

- `cargo fmt --all -- --check`, `git diff --check`, and strict workspace Clippy
  (`cargo clippy --workspace --all-targets -- -D warnings`) passed.
- `cargo test --workspace`: **557 passed, 0 failed, 2 ignored** (the existing
  pinned Minisign 2 CLI checks).
- Kit session, scoped-adoption, boundary and contract tests passed with zero
  skips (**87** extracted fast conformance tests plus **31** targeted archive,
  session, scoped-adoption, compare, boundary and adapter checks);
  deterministic Shell Kit archive regression passed while clean and
  artifact-injected source copies produced identical archive bytes.
- TypeScript 5.9.3 strict declaration/consumer check passed on the extracted
  Kit using the cached artifact.
- Core release contract comparison against the authentic published `0.1.11`
  release fixture passed with reviewed digest
  `d4537140c74aa8307880f44383c8f718064cbc2b3e309045726abd7cf6a004ff`.
- Website review2 evidence: full no-skip Website suite **166 passed** and
  Python suite **63 passed**; parent independently passed **58**
  destination/device checks and **28** scoped CAS checks.
- Shell Kit `0.1.12` deterministic archive (two clean builds) passed:
  compressed `308a7159bc8ec77d8f54af5c80b385e1720ccdd73ba6028348f3539e277eb7ea`,
  uncompressed tar
  `c82abb7cc62c2831e4724ff311b76f9730dc0e1f73a116c79cb95e9418223e70`.

This evidence is bounded local integration readiness for the standalone
local-module preview only. It does not claim completion of the full standalone
browser epic, board/app/group standalone hosting, production deployment,
physical-device acceptance, or a signed release. No tag, push, deployment or
signed release was made.

Owner decision D011 records that signed Shell Kit publication is deferred until
the epic is ready. Local source contract versioning and reviewed migration notes
may advance during development, without a Kit tag, signed release or public
deployment; public signed-artifact consumer CI remains an acknowledged
integration blocker until final release and verification is never bypassed.
Later release permission is not inferred automatically: readiness review
precedes publication, and this batch remains unpushed pending parent review.

## 31 December 2026 — Core checkpoint purge scope and Core integration

Core's scoped checkpoint storage, HTTP scope metadata, and trusted-host managers
are implemented for remembered approvals:

- `shell-kit/recovery-store.js` / `.d.ts`: additive v3 IndexedDB storage with
  versioned owner/binding/origin/scope epochs, permanent pending/cleared scope
  fences, exact-scope purge across bindings, transactional stale-writer
  rejection, idempotent same-token origin-purge operations, pending-origin
  rejection from public `epoch()`, and capacity preservation without eviction.
- `shell-kit/checkpoints.js` / `.d.ts`: optional verified `purgeScope`
  propagation, explicit `requirePurgeScope` remembered mode, exact-scope
  save/saved/restore fencing, slot-only explicit discard, `clearScope` /
  `clearCheckpointScope`, and exact-scope broadcast retirement while preserving
  Home/native owner behavior.
- `surface-host/recovery.js`: server-returned scope propagation without guessing,
  `requirePurgeScope` option, stable owner/origin/scope epoch checks around
  pending list/network verification, terminal-withdrawal-only scoped purge, and
  preservation of drafts across transient unavailable/expiry/offline paths.
- `src/http/app_access/pages.rs` and remembered-approval tests expose exact
  scoped `purgeScope` metadata derived from the verified lease, with kind-
  specific board/product validation by the parallel HTTP batch.
- `docs/platform-demulsification/CHECKPOINT_PURGE_SCOPE.md` records the
  contract, migration, limitations, and evidence.

Parent independently ran all **39** scoped plus real-daemon recovery tests with
a source-match daemon successfully. Local Core validation: `cargo fmt --all
--check`, `cargo clippy --workspace --all-targets -- -D warnings`, and
`cargo test --workspace` passed (**555 passed, 2 existing ignored, 0 failed**);
`git diff --check`, shell-kit boundary/declaration checks, and contract tests
passed (**23 passed**). Parent accepted the Website coordinator/build slice
after source review and independent tests: the corrected scoped-renewal journey
and full Website suite passed **139 tests, zero skips/todos**, the 31-case
device/owner suite passed, and Python passed **61 tests**. Website's builder
pins the exact Core `shell-kit/recovery-store.js` SHA-256
`344dd2c63d4f3e06a3c1d6e37261a5a3c4f21d71cdde20cc9235e311716ae663`.

The same-origin v2/v3 recovery incompatibility was resolved locally by
Dashboard `549476d`, which aligned all vendored Kit runtime files and
`kit.lock.json` together from Core's exact local `0.1.11` archive, including
`checkpoints.js` and `recovery-store.js` (`344dd2c6...`). Its browser
regressions preserve a real v2 Build draft through Surface Host v3 upgrade and
bidirectional Dashboard/Surface Host opens; the full Dashboard suite passed
**238 tests, zero skips/todos**, the local candidate/release verifier passed,
and Connect attestation was regenerated for the unchanged runtime tree
`e7566ede9b55b9f03bdfeffb32e4293288bcc8ec11719bea1b69168679b2bfc5`.

Packaging correction Core `5c96051` stages Shell Kit directories through narrow
exclusions for generated caches and known build junk and adds
`tests/shell-kit-archive.test.mjs` proving clean and artifact-injected source
copies produce identical archive bytes while retaining every required runtime,
conformance and contract asset. The clean archive is compressed
`a8d1d5154bad43d4cde2d2a45d4a735a3fa7d2e72c721fef874a2bb3545f455d`
(uncompressed `202e8987d109351c5dd97972938fc798a25cbd484e34137fdc9e0d7f67d13e32`).
Dashboard `cb938e8` updates only its lock archive hash to that clean value,
keeping vendored runtime bytes and Connect tree unchanged; after the required
package/candidate rerun its official manifest is
`48e2408381c04143ecc87c7c7e9ae1512ed21b4dc8efb2b9ddce12fcca2c1361`,
archive `62eb0bb97ff5152aa0ff8e18d24e0023ab67726a6e65818f0caf8ccaf4318789`
and lock `a25b70a3a34dc206641bcaa680dcd0c2a57470a7af39fcc6eb0faac1fbb93f07`.
This commit embeds Dashboard `cb938e8`; the signed public Kit release remains
separately awaiting user authorization and `scripts/verify-kit.sh` is unchanged.

Standalone destination hosting and deployment remain open. No Kit version bump,
tag, or release was made.


## D010 startup and small settings pages

Dashboard `72fba6c` implements **Resume last workspace** by default and
**Always open Home** in General. Explicit shortcuts override ordinary startup;
refresh preserves the current view. Remembered settings are reopened through
fresh hub/target/app checks. Changing the preference preserves drafts and reports
persistent-write failure. Apps now has local name/ID filtering that retains the
selected editor, and the specified settings aliases and heading hierarchy work.

Parent verification: **214 Dashboard tests passed**, zero skips/todos, plus
JavaScript syntax and whitespace checks. Grouped navigation, Updates and Browse
apps separation are recorded in the next section; full accessibility and
physical-device acceptance remain in progress.

## 31 December 2026 — grouped settings and independent Browse apps

Reviewed implementation batch in the Dashboard worktree (parent review and
independent acceptance completed 31 December 2026):

- Settings navigation now has grouped **Your experience**, **Workspace**,
  **System** and footer **About** sections. Empty group labels hide during
  search; `modules`/`dashboards`/`daemon` aliases stay exact, and `fleet` or
  `interface updates` locate Updates.
- **Updates** is a lazy landing page with per-action scope and concise
  restart/reload consequences plus explicit buttons to Computers, interfaces and
  fleet. Opening the landing performs no update/fleet/status reads; interface
  and fleet pages remain deep-linkable drilldowns with **Back to Updates**,
  active Updates navigation and phone Back through Updates to the index.
- **Browse apps** is an independent retained control-center view
  (`state.view = "catalog"`) with a stationary `#catalogView` sibling, not a
  Settings tab. Canonical URL is
  `?browse=apps&browseHub=<id>&browseNode=<node>&browseMachine=<id>`; legacy
  `?settings=catalog` redirects there. Fresh hub/target validation uses the
  verified node identity fallback (`machine_id || id`), refuses removed or
  replaced targets with **Browse apps unavailable**, and persists only a checked
  catalogue descriptor in Store. In-app route activation requires fresh node
  inventory: a failed read shows **Try again** guidance rather than falling back
  to cached identity, keeps retained draft DOM mounted without purging it, and
  retry recovers the route and draft. Input, search and selected-source drafts
  stay local-only in the retained DOM, never in URLs/history/storage.
  Source-machine switches guard drafts; accepted target changes, hub changes and
  session end purge affected UI. Existing app-authored settings iframes remain
  stationary and pause/resume host access while hidden. Install reviews stay
  view/target frozen; successful installs select the installed app in Settings
  Apps for permission review and Back returns to retained Browse apps.
- General carries the D010 startup preference (default **Resume last
  workspace**, optional **Always open Home**) scoped per client/hub/installation;
  explicit shortcuts override startup, reload retains current view, and failed
  or invalid writes revert without an apparent save.
- Correctness review fixes: overlapping async route restores now use a route
  generation guard so an aborted earlier restore cannot replace a later route or
  let a stale rejected inventory read write an unavailable state over a newer
  route; in-app route restores refresh node identity validation before mounting
  controls and fail closed with **Try again** guidance when fresh inventory fails
  (retained drafts remain mounted and recover on retry); a new route cancels
  older target switches and generation-fences stale switch completions while a
  legitimate cross-node restore still completes; target-switch guards include
  catalog source selection. DOM regression tests cover overlapping restores,
  fresh-inventory failure/retry with retained Settings and Browse drafts, stale
  rejected refreshes and actual cross-node restore/switch cancellation.
- **Parent verification:** parent independently inspected the route fixes and
  ran the final full Dashboard suite: **236 passed, 0 failed, 0 skipped**
  (`/tmp/opencode/platform-demulsification-integration/browse-dashboard-parent-final.log`,
  exit 0). JavaScript syntax and `git diff --check` passed. Coverage includes
  grouped nav/search, Updates laziness/drilldown/history, independent Browse
  apps routes/drafts/lazy reads/Back-Forward/legacy redirect/remote-id fallback/
  target-hub-session purges/source retention/review cancellation, overlapping
  route restores and stale rejected inventory reads, fresh-inventory
  failure/retry with retained drafts, cross-node route restore and superseded
  switch cancellation, in-app fresh identity checks, app-iframe target guards,
  all-page 320px/200% visible-element overflow checks, keyboard navigation and
  the settings deep-link/reload matrix. This is not full M1 physical/
  accessibility acceptance or epic completion.

## 31 December 2026 — local epic integration: grouped settings and D009

The reviewed Dashboard batch and D009 Desktop/Surface Host changes are integrated
locally without release tags or pushes:

- Core pre-embed commits: `181c0ea` (D009/Surface Host/docs), `24dd2f2`
  (conformance surfaces reset saved view state before starting at Home) and
  `b0dacbb` (official `OrqellaApprovals` host-global boundary allowlist).
- Dashboard commits: `94a7228` (grouped settings, independent Browse apps and
  D010), `3cf4c02` (Core pin), `b552696` (fleet navigation follows grouped
  Updates), `7a86689` (Connect attestation) and `92ef5b0` (final Core pin).
- Core embed commit: `73fe9e0` embeds Dashboard `92ef5b0` in `web/` (Kit
  `0.1.11`).
- Pinned hashes: uncompressed Kit tar
  `931fb543a73021b92dd524acfb9bd4762136bcaf37ebd7ecc031d519d0874d45`;
  official Kit lock `281e0a7fb278ee9004a5f50f64d3255f01133eed406b1ed0afab25532db3a1b9`;
  official manifest `ef630a7111ec88fa176bb89dc9d8934f51571d8a640808ca9bc2bf1c77a7939c`;
  official archive `d506cae374c84d8f0dfc4c1315ff6c376ce834279bdd4ee10160817494036f13`;
  Atlas manifest `d5c51e462f692a312fad76a1f951aa6dff27fb51fc82e65500e30b7bee4ee151`.
  Dashboard tree `80a59922b0e6135f7687c1ac7cca35cd33982027c5cd53b9a5bbca0f56661120`.
- Verification: Dashboard `tests/release.sh` passed with Minisign 2.0.1;
  `scripts/check-candidate.sh` passed **236 tests**, zero skips/todos, the
  official package boundary/verification checks, **33 browser scenarios** and
  simulated desktop/Android/iOS matrix runs; Website exact Core `73fe9e0` gate
  passed **125 checks**, zero skips/todos, and **60 Python tests**; Mobile exact
  gate passed **38 checks**, zero skips/todos. Core `cargo fmt --all --check`,
  strict workspace Clippy, workspace tests (**551 passed, 2 existing ignored**),
  release build, contract tests (**21 passed**) and boundary tests (**2
  passed**) passed. Logs are under
  `/tmp/opencode/platform-demulsification-integration/integration-*.log`.
- Packaging fixture fixes were confined to test infrastructure: Shell Kit
  conformance resets saved view state before each surface sequence, Dashboard's
  fleet navigation driver enters Fleet through Updates, and the official-global
  allowlist recognizes the existing `OrqellaApprovals` host module.

This remains a local integration batch: no tags, pushes, releases, deployment,
service restart, physical-device or assistive-technology acceptance; the
isolated browser preview remains excluded and `views.destinations.v1` is
unadvertised. M1 final task acceptance and remaining epic gaps stay open.

## D009 pre-grant app focus

Ordinary root launches can now ask the native owner to focus a freshly verified
exact destination before issuing access. Private paths, templates, handoffs and
explicit duplicates retain separate-view semantics. Verification failures and
uncertain native replies stop the activation. Focus does not transfer a new
close callback or dispose the launcher document.

Mobile's adapter and Android/iOS owners bind matching to the current serving
machine, target machine, mount, host, configuration binding and Home session
revision. Only accepted retained views qualify. Mobile uses the existing
`appWindows` lifetime contract to keep Home's module mounted behind its switcher.

Verification so far: **18 Kit cases**, **36 Mobile adapter cases** and both
real-daemon Atlas journeys pass. The latter assert that focusing issues no
additional grant and retains Home. Android builds with **53 JVM cases** passing.
The owner-approved iOS rerun on Mobile `52ad81c` built the native bridge/app and
passed **49 tests with zero failures**, including the live WebKit focus case:
<https://github.com/orqella/mobile/actions/runs/52904412684>.

The integrated Core `79b1425` / Dashboard `ff95c32` gate now passes **38 Mobile**
and **125 Website** checks, with zero skips/todos. Core's **551 Rust tests** pass
(two existing Minisign-CLI ignores), as do strict Clippy, formatting and release
build. Dashboard passes **203 tests**, **33 packaged scenarios**, and the release
input/candidate checks using its pinned verifier. Mobile implementation is pushed
in `e9457c8`; iOS validation and subsequent evidence are tracked in Mobile's
`NATIVE_WORK_VIEWS.md`.

Desktop D009 evidence is complete for forwarded apps. The adapter verifies the
exact destination before grant issuance; GTK launches own separate windows with
a shared context for the same persistent app directory. Parent independently
reran the focused Desktop gateway tests (**13 passed, 0 failed**) and the final
isolated native Linux Desktop/Sway journey passed
(`/tmp/opencode/platform-demulsification-integration/desktop-d009-wayland-final.log`);
details and limitations are in [`DESKTOP_D009.md`](DESKTOP_D009.md).

The Surface Host's explicit **Open another view** action passes **9 real-daemon
browser journeys**, including independent checkpoint roots, source retention,
one-time-link non-replay, native focus bypass and active-machine tab targeting.
It does not advertise the unfinished independent destination platform feature.

Website `35b2daf` preserves document slots and app login through interrupted
renewal. Its exact Core `0eed5fc` gate passed **125 cases**, zero skips/todos,
and its Python suite passed **60**. Scoped module/card recovery comparisons
remain stable across a daemon restart without Home.

## Scoped draft comparison

Module and local-board grants now expose the existing draft comparison routes
through their scoped session. Owner identity comes from the original approved
principal; module recovery binds the exact authorized machine/module and current
instance/grants. Overview-only cards are supported. Removed cards cannot obtain
a comparison through their old board. The scoped info response includes the
absolute machine identity needed by the destination host.

Verification: **551 Rust workspace tests passed**, two existing Minisign-CLI
ignores; strict Clippy, formatting and the release build passed. The independent
browser/daemon journey now runs a real Kit session through the document port and
checks module/card recovery bindings across daemon restart without Home.
This exposes comparisons only; checkpoint restoration, purging and independent
destination UI still need their browser/native integration.

## D008 native work-view presentation

The owner chose the retained in-app Mobile switcher (D008). Android now keeps
separate keyed renderers through view/Home selection and closes entries
explicitly. A disposable API-35 emulator journey passed with two production
app WebViews: independent drafts, original document identity, unchanged viewport
and scroll, no repeated page loads, and sibling retention after Close.
The Android app and native bridge built; **47 JVM tests** passed.

The corresponding iOS retained-view presentation and coordinator regression
test are pushed in Mobile `6184bbd`. Swift syntax passes for **19 files**; the
owner-approved [iPhone simulator run](https://github.com/orqella/mobile/actions/runs/52895830643)
built the native bridge/app and passed **46 tests**, including all **8 WebKit
surface cases**. This is live-view switching, not completion of lock/endpoint rebinding,
renderer-loss checkpoint restoration or native standalone renewal.

Website `cfc153f` implements document-bound worker ports with independent slots,
cancellation, bounded stream/socket delivery and no replay. Its exact gate
against Core `e36c4e1` passed **120** checks, with a subsequent passing
stale-generation case; Mobile's switcher gate passed **30** checks. Neither
gate skipped cases. Mobile acceptance documentation is pushed in `0f512d2`.

## Per-view module broker transport

Kit's optional trusted-host transport now owns initial module HTML, inline
assets, nested documents, HTTP and asynchronous socket opens. Mounts using it
require an isolated origin. Existing path/header filtering, response limits and
module/machine binding still apply; pause and disposal cancel pending opens and
cannot attach a late socket. Default browser transport remains available.

Verification: **550 Rust workspace tests passed**, two existing Minisign-CLI
ignores; strict Clippy and formatting passed. The affected broker/session/
dispatch/boundary suites passed **65** cases. Browser wire checks passed **3**;
the extracted Kit's asset/isolated journeys passed **3**, including three
per-view transports with ambient fetch/socket access disabled in the host.
The Kit archive checks **264 operations / 134 Dashboard paths**.

Website `0f7c8e8` passed its exact **108-case** gate against Core `647f819`.
Its next local adapter bridges scoped handles into the Kit contract, rejects
redirects and discards prefetched response bytes on pause. The disposable-daemon
journey loads actual module HTML through the extracted broker after independent
renewal. Full pinned cross-client verification of this broker revision is next.

Independent work-origin deployment, document ports, continuity/checkpoint
integration and physical phone acceptance remain open.

## Browser approval owner and pinned transport

Dashboard `b16ca2a` adds remembered-access inventory and explicit receipt-bound
revocation to Access & devices. Its full suite passed 202 cases, with the one
initially skipped real-daemon case passing separately (203 total).

Website's isolated connection preview now supports destination review/commit,
read-only reconciliation after an uncertain response, status checks and local
Forget. Pending credentials are persisted before commit; duplicate clicks never
replay a commit. Device/epoch-bound transactions, per-action tombstones, quotas
and failed-deletion retry preserve earlier records and prevent late restoration.
Independent view slots receive independent single-use renewal codes.

The private adapter separates Home and renewal cookie jars, bounds control
responses and rejects redirects. Core exposes only machine/store installation
through a marker-gated, independently authenticated identity route. The patched
WASM adds current peer identity and pinned TLS: it selects the exact authorized
node address and rechecks that mapping after TLS, rather than resolving a saved
display name again. Its pure Go identity checks and actual-WASM initialization
checks pass without joining a real network.

Verification: **550 Rust workspace tests passed**, two existing Minisign-CLI
ignores; strict Clippy/formatting passed. Kit checks cover 264 operations and
134 Dashboard paths. Exact client gates against Core `3ccfa62` (embedded
Dashboard `2344a76`) passed **100 Website cases** and **30 Mobile cases**, with
zero skips/todos. Python site/build checks passed **60** with this Core worktree
explicitly selected. Dashboard's exact packaged conformance passed **33**.
Website enrollment landed in `8cfde73`; Mobile pins landed in `440bcec`.

Website's scoped HTTP owner now redeems separate grants into independent view
jars, preserves in-memory app login on renewal and closes matching handles on
local Forget. A real disposable-daemon journey discovers module/board/app
destinations, enrolls them, restarts the daemon and renews all three without
Home cookies or Home session creation. Only the pinned network/Serve boundary
is substituted. Browser fixtures cover cold owner restoration and view isolation.
Streaming/WebSocket ownership and document routing remain integration work.

Still open: isolated work-origin routing and grant delivery, checkpoint purge
integration, native owner storage, remote-resource verification, and actual
network/Android/iPhone acceptance. The preview remains excluded from public
deployment and does not advertise completed standalone PWA support.

## Local boards and forwarded-app renewal

Reviewed destinations now use one typed module/app/board contract, advertised as
`views.approvals.local.v1`. Local-card boards reconstruct fresh module grants,
bind the durable board epoch and exact card set, retain rename/layout changes,
and stop removed cards independently. Missing/unverified or remote cards cannot
be silently dropped from review. A deleted/recreated board needs fresh consent.

Forwarded apps reconstruct a scoped grant against the machine and complete mount
binding. Renewal/redemption performs no upstream work or login handoff. Existing
app cookies remain app-owned. Mount changes retire the affected live generation;
idle response streams terminate rather than continuing on a replaced service.

Verification: **548 tests passed in the full Rust workspace**, with two existing
Minisign-CLI ignores. A subsequent Serve-identity integration case passed with a
controlled `whois` fixture: no Home cookie during renewal, exact node/login
reverification, denied reassignment, and policy reenablement never reviving the
old page. Strict Clippy, formatting, whitespace and Kit archive checks pass.
The nine in-module HTTP tests include board restart/rename, membership changes,
deletion/recreation, scoped card RPC and app cookie/no-handoff/idle-stream checks.

Physical Serve transport and trusted client enrollment/storage are still open;
this fixture is not a real phone or network acceptance claim.

## Reviewed module enrollment and scoped HTTP renewal

The hub now derives approval scopes from verified transport identity and fresh
module bindings. Two-minute session-bound reviews commit idempotently; list and
revocation are original-principal-scoped. Renewal works without Home, verifies
the original transport and D007 binding, reconstructs current instance/grant IDs,
and issues a five-minute module-only lease with a 30-second page redemption code.
Relevant policy changes retire live generations while keeping remembered consent.
Failed revocation can be explicitly retried through its authenticated route.

Verification: **545 Rust tests passed**, two existing Minisign-CLI ignores;
strict Clippy and formatting passed. Six new HTTP integration cases cover closed
Home, restart, module RPC routing, changed content, retired reviews, principal
ownership, failed revocation/retry and live lease retirement on policy change.
Kit archive generation checks **263 operations and 134 Dashboard paths**,
including the new approval request/response schemas, and offline documentation.

Trusted enrollment UI and connection-owner credential storage, actual Serve
transport journeys, app/board reconstruction and independent client startup remain
open. This is server-side module renewal evidence, not milestone completion.

## Durable scoped approval storage

Core now owns a private, versioned, exclusively locked approval store outside
content backup/Sync. It records the original principal/device/transport and
typed module/app/board bindings, with separate hub installation, action and
generation identities. Only renewal credential hashes are persisted.

Action reconciliation cannot duplicate or widen an approval; revoked actions
and credentials cannot be reused. Fresh scope comparisons reconstruct
five-minute approval leases after restart. Revocation ends live generations
before persistence; failed writes pause renewal and retain an explicit retry.
Quota refusal preserves prior records. Unknown/corrupt/foreign stores remain
intact and pause only remembered access.

Verification: the full Rust workspace passed **537 tests**, with two existing
Minisign-CLI ignores; strict Clippy passed. After two additional targeted cases,
all **13 approval-store tests** passed, with formatting and whitespace checks.
These cover restart and expiry, changed identities/resources, exact board sets,
concurrent action reconciliation, quota, write failures, private files, and actual
content backup/restore preserving destination revocation without importing
authority. Normal Home still starts with a damaged approval store.

The store is not yet exposed through HTTP enrollment/renewal, and its approval
leases do not themselves authorize resource routing. Those integrations and
native/browser trusted-owner credential storage remain next.

## Cross-repository integration and Mobile launcher ownership

Core's embedded Dashboard now follows the epic branch and its fresh packaged
Connect attestation. All **201 Dashboard tests** and **33 packaged conformance
scenarios** passed, including the scoped recovery navigation. Core's full
workspace passed **526 tests**, with two existing Minisign-CLI ignores, and
the release build passed.

Mobile `f129ad9` transfers accepted-app lifetime away from the launcher document:
route cancellation and page departure detach the observer, pending launches
still cancel, and explicit Disconnect/Switch hub ends accepted views.
**28 adapter tests** and **two Atlas Chromium journeys** passed; the latter
use real daemon/adapter code with a simulated native message sink.
Native endpoint replacement, recovery/lock ownership and physical-device
acceptance remain open.

The client runner now checks every vendored Kit runtime listed by the pinned
lock, including destination and recovery helpers. Website `8e7b677` and Mobile
`ea9ac82` pin Core `95bcfa1` with embedded Dashboard `2be22b1`. The exact pinned
runner passed **80 Website tests** and **30 Mobile tests**, both with zero
skips/todos and unchanged binary/package hashes. Website's runner rebuilt and
checked the actual patched WASM; its Python suite passed **60 tests**.
The iOS package gate checks the complete Kit lock as well; simulator/physical
execution remains pending. Durable scoped renewal is still pending.

## Remembered approval continuity — D007

The owner chose to retain approvals through ordinary verified same-publisher
updates. Module state now persists a separate approval lineage, retaining it only
for managed signed updates with unchanged installation/source and authority.
Local/unsigned edits, new publishers, new or removed permissions, changed policy,
disable/enable, reinstall and restore require a new approval identity.

Module detail exposes freshly checked `approval_continuity` metadata; normal
inventory polling does not hash every tree. This does not enable durable renewal
yet. Existing document and draft identities remain separate.

Verification: **526 Rust tests passed**, two existing Minisign-CLI tests ignored;
strict workspace Clippy and formatting passed. Four new lifecycle tests cover
actual signed updates, process restart, stale snapshots, changed trust/code,
pending permission additions, source/publisher replacement, local updates and
restore/reinstallation.

## 30 December 2026 — Surface Host draft/history recovery

- Recorded D005 and implemented the optional SDK `viewState` contract.
- Device-local transactional checkpoints bind the principal, hub, exact
  machine, installation and durable permission-review epoch.
- Reload and saved-draft recovery fork independent writable slots. Web Locks
  protect live duplicate views; atomic purge epochs prevent suspended writers
  from republishing cleared checkpoints.
- Storage/schema/restore failures preserve the previous checkpoint. Capacity
  limits are visible, with no unsaved-draft eviction.
- Explicit sign-out clears local recovery before ending the session; observed
  module withdrawal clears affected copies. Ordinary interruption permits
  checkpointing the existing document.
- Board detail Back/Forward preserves mounted documents. History-cache returns
  suspend then verify Kit access. Saved machine panes restore module-owned
  tab collections without sending a `new` gesture.

Verification: **522 Rust tests passed**, two existing Minisign-CLI tests ignored;
strict Clippy and formatting passed. The combined host/session/SDK run passed
**54 tests**; after adding purge epochs, board slot isolation and three recovery
journeys, the affected recovery/tab/board suites passed **21 tests**. Packaging
checked **258 operations / 130 dashboard paths** and offline documentation links.

Real Chromium checks include a forced renderer crash, no uncertain-submission
replay, duplicate views, remote restart/machine replacement, offline edits,
sign-out, permission withdrawal, schema/restore rejection, oversize and
concurrent-capacity failures, and a stale writer missing the purge broadcast.
History-cache events are simulated; physical WebView suspension remains open.

The first full Rust run caught a peer-inventory equality assertion that omitted
the new optional `recovery_id`; it now validates that field separately.

First-party checkpoint producers, native connection ownership, scoped durable
renewal and physical-device acceptance remain open. No milestone is complete.

Follow-up: first-party integration exposed consecutive reloads before the next
app checkpoint. History now retains opaque checkpoint ancestry until replacement
is acknowledged, so repeated reloads still locate the prior copy. The recovery
and instance-tab suites passed **15 tests**, including three consecutive reloads
of uncertain delivery without an intervening save. Packaging passed again.

## First-party recovery adoption

- Agent Harness `db7f570`: selected conversation, unsent text/attachments and
  uncertain outbox; missing conversations retain selectable copies. Its real
  daemon/Chromium journey passed, including external conversation deletion.
- Terminal `23f2196`: surviving session attachment/selection and paste-sheet
  drafts; no automatic replacement PTY or input replay. 20 backend tests,
  5 browser continuity tests and a real-daemon attachment journey passed.
- Files: exact location, hidden preference, explicit preview resumption and
  uncertain download state. 13 backend tests, 13 unit tests, 3 browser UI
  journeys and one real-daemon journey passed. Selection/scroll remain open.

Files integration exposed a context mismatch: full-session Surface Host views
were marked as restricted standalone icons, hiding downloads despite their
authorized host service. The marker is now reserved for actual scoped hosts.
Host-services and instance-tab integration passed **9 tests**; Files' real-host
journey confirms downloads are exposed and never replayed after recovery.

Build checkpoint production, native connection ownership, durable renewal and
platform acceptance remain incomplete. No milestone is marked complete.

## Build checkpoints and browser-owned transport findings

Kit now packages `checkpoints.js` and the shared `recovery-store.js` for trusted
hosts' own private work. The Surface Host uses the same store implementation.
The manager verifies identity before and after reads, forks duplicate writable
slots, preserves repeated-reload ancestry, and rejects late writes after a purge.
It never evicts unsaved state or replays a submission.

Dashboard Build adopts this for separate new/edit drafts, review/layout choices,
selected job and unconfirmed starts. Changed-installation and repair drafts stay
selectable rather than becoming requests against a replacement resource.
Explicit native disconnect purges owner checkpoints; ordinary session expiry
only retires the live manager.

Verification:

- Core formatting and strict workspace Clippy passed.
- Rust workspace: **522 passed, 0 failed, 2 ignored** (existing Minisign CLI
  requirements).
- Trusted-host checkpoint and Surface Host recovery suites: **12 passed**.
- Kit packaging: **258 operations, 130 dashboard paths**, export/declaration
  checks, dependency boundaries and offline links passed.
- Dashboard syntax checks and full suite: **201 passed, 0 failed, 0 skipped**.
- Additional real-daemon Build journey passed across hub restart and fresh local
  proof; exactly one interrupted submission and no actual agent execution.

Files selection/scroll, Build recovery selection after fully closing its window,
native connection ownership, durable scoped renewal and physical-device gates
remain open.

D004 research reached a product boundary. Public Connect keeps node state in
memory because modules/apps share its origin; its 120-second worker handover
does not establish durable browser-owned transport. The existing Connect login
journey passed in Chromium with a deterministic login fixture. See
[PWA findings and the pending owner choice](PWA_TRANSPORT_FINDINGS.md).
No release promise has been reduced and no physical-device support is claimed.

## D006 — remembered browser connection foundation

The owner chose full browser independence, including a dedicated trusted
connection origin and explicit persistent-device enrollment. That decision is
recorded as D006; the earlier pending-choice entry above is historical.

The first actual-WASM worker experiment found that the upstream JS package
imports DOM-dependent terminal code. Core now packages a separate DOM-free
loader and its matching Go runtime. The rebuilt client initializes in Chromium
SharedWorker, exposes the existing stream APIs, and remains available to a
second window after the first closes. A narrow config flag opts explicitly
remembered devices into persistent registration; omission stays ephemeral.

Website's separate `connection-host/` preview owns enrollment and lifecycle.
The public-site build excludes it. Its builder pins a dedicated origin.
Remembered state is transactional and bounded; Forget retires its generation,
failed writes stop the runtime, and corrupt state requires explicit recovery.
An origin-wide lock prevents two worker versions using one saved device.

Seven deterministic browser journeys passed for consent, cold document and
full browser-process restart, owner-window loss, disconnect, late-writer
rejection, storage failure, corrupt storage, origin isolation, version exclusion
and phone/desktop controls. The actual-WASM test does not log in; the lifecycle
tests substitute network login while exercising the real worker and database.
Website Python checks passed 60 tests. Current library documentation was
unavailable through Context7 (authentication required); implementation used the
pinned source, local declarations and existing project APIs.

This is a connection foundation, not full PWA acceptance. Isolated work origins,
scoped routing and renewal, migration, offline host assets, real-network and
physical-device acceptance are still required.

Website's broader source suite passed **76 tests**, with the existing packaged
two-dashboard journey skipped because its signed package inputs were absent.
The no-skip release gate remains mandatory; its Core runner now builds the
actual worker runtime before acceptance. Cross-repository pins are still an
integration task.

Files selection/scroll follow-up is implemented: the saved view mode and
virtual-list position restore after the list mounts; selection is filtered
against current directory entries and cleared on a root/folder change.
Consecutive-reload/cross-root UI acceptance passed alongside all 13 backend
tests, 13 JS unit tests, module/bundle validation and its real-daemon no-download-
replay journey. Earlier open-item lists above describe their point in time.

## Build saved-work selection

The trusted-host checkpoint handle now lists verified saved-copy metadata and
explicitly restores a selected copy. Both operations revalidate owner, binding
and purge generation. Import waits for an in-flight write; a source is retired
only by a later successful complete save and only while its root is not live.

Dashboard Build offers **Saved work from other windows**. Imports retain
conflicting current drafts and preserve uncertain submissions. The extended
real-daemon journey passed closing the old window, importing into a new window
with its own draft, retaining both, and issuing no further start request.
The test also now awaits fixture authentication before closing its unlock tab.

Three trusted-host checkpoint browser tests and Kit packaging passed. Dashboard
syntax checks and all **201 tests** passed. Native connection ownership,
scoped renewal and platform acceptance remain open.

## Embedded TUI renderer recovery

Agent Harness now checkpoints exact embedded-session identity and pending starts.
Recovery reattaches a verified surviving PTY without replaying input or creation;
ended sessions and unavailable storage require an explicit action. Independent
harness windows no longer terminate one another's PTYs. Changed command/folder
requests refuse to replace a running session implicitly.

Verification: **141 backend tests**, **10 UI unit tests**, module validation and
**6 browser journeys** passed, including a real-daemon forced renderer crash,
ended-session refusal and a lost start reply. Native WebView recovery, native
connection ownership and physical-device acceptance remain open.

## Linux native app ownership

Desktop's gateway now transfers an app window from its launching document to
the native connection session only after load and handoff confirmation. Fresh
launcher streams coexist; accepted windows survive stream loss. A new launcher
can raise the exact accepted destination without another app load or handoff.
Pending launches still cancel when their document disappears.

Linux window code removes the dashboard-navigation close hook and keeps the
connection owner alive while app windows remain after Home closes. The native
Wayland journey passed reload/recovery, Home closure, single-instance relaunch
and final connection cleanup. Closing the last app while Desktop settings is
open keeps settings usable; closing that final panel releases the gateway.
A fresh launcher raises the existing app without another app-document request.

Full client workspace: **94 tests passed**, four existing environment-dependent
checks ignored; formatting, strict Clippy and Desktop compilation passed.
The **6 adapter lifecycle tests** include lost-observation recovery: a broken
status stream detaches an accepted window without falsely reporting Close, and
the next launch reacquires it without replay.

The test used a release daemon, packaged Atlas and Dashboard, an isolated
headless compositor and a read-only dependency overlay extracted from the
signature-verified cached WebKitGTK package. No system installation was needed.
Earlier debug-daemon attempts could not access their checkout-backed fallback
assets inside the sandbox. The runner now checks for embedded fallback assets
before starting the Desktop journey and retains failure diagnostics.

Kit packaging passed its **258-operation / 130-dashboard-path** contract checks
and offline links. This is Linux app-window acceptance; Windows/macOS native
hosting, module/board native views, durable renewal and physical-phone gates
remain open.

The [renewal implementation contract](RENEWAL.md) records the durable approval,
transport identity and short-lived lease boundaries for the next integration.

## Packaged Connect acceptance follow-up

Dashboard `c2821a5` updates the official navigation driver for Settings → Advanced.
All **201 Dashboard tests** passed. With both Dashboard and Atlas packages,
Website's full suite passed **77 tests with zero skips**, including real WASM
SharedWorker initialization and the packaged multi-dashboard journey. Website
`7310ada` records that evidence. Release pins and D006 scoped routing remain open.

## Isolated connection-host offline startup

Website `1b771e1` packages a versioned static-asset service worker.
It verifies each file before activation, preserves the last complete build on
failure, and waits for open documents to close before activating an update.
Only the enumerated startup files are cached; device state, app responses and
mutations are not part of this cache.

Three Chromium journeys passed: offline browser-process restart with remembered
identity and explicit Forget; incomplete/queued updates preserving the live
document; and the actual WASM runtime cold-starting offline without enrollment.
The full Website suite passed **80 tests with zero skips**, its Python suite
passed **60 tests**, and source syntax checks passed.

This covers the connection preview's startup assets. Independent destination
routing, scoped renewal, migration, production deployment and physical Android/
iPhone acceptance remain open.

## 30 December 2026 — kickoff and normal boot presentation

Owner decisions D001/D002 are accepted: built-in independent hosting; this
is a major-release redesign without a backward-compatibility requirement.

### Completed in this slice

- Recorded the settings control inventory and page/editor-lifetime constraints.
- Verified the pending private-connectivity PR heads and open/draft status.
- Separated normal Core controller presentation from explicit recovery:
  server-rendered title/status, concealed recovery controls on successful
  opening, optional help, and in-place actionable sign-in/error states.
- Added a real-daemon browser test that holds the product response to inspect
  the opening state, then completes the launch. It also checks explicit
  recovery, a fresh local sign-in and an unavailable session endpoint.

### Verification

Working tree: `platform-demulsification-core`. Build artifacts are isolated
under `/tmp/opencode/platform-demulsification-target`.

| Command/check | Result |
| --- | --- |
| `cargo fmt --all --check` | Passed |
| `CARGO_TARGET_DIR=/tmp/opencode/platform-demulsification-target cargo test --workspace` | 520 passed, 0 failed, 2 existing Minisign-CLI-dependent tests ignored |
| `CARGO_TARGET_DIR=/tmp/opencode/platform-demulsification-target cargo clippy --workspace --all-targets -- -D warnings` | Passed |
| `node --check src/assets/control.js` and the new browser test | Passed |
| `node --test shell-kit/conformance/opening.test.mjs shell-kit/conformance/recovery.test.mjs` with the newly built daemon and local Chromium/Playwright | 8 passed, 0 failed, 0 skipped |

Browser command environment:

```sh
TMPDIR=/tmp/opencode \
PLAYWRIGHT_MODULE=/home/eolu/Projects/orqella/orqella-shell/node_modules/playwright/index.mjs \
CHROMIUM_PATH=/usr/bin/chromium \
ORQELLA_TEST_DAEMON=/tmp/opencode/platform-demulsification-target/debug/orqella \
node --test shell-kit/conformance/opening.test.mjs shell-kit/conformance/recovery.test.mjs
```

The new test initially had two fixture-expectation errors: the generated
shell's HTML title remains “My shell” regardless of its product label, and
an HTTP 503 during initial session verification currently reports a verification
error rather than a transport-error label. Corrected expectations pass against
the unchanged fixture semantics.

### Still open

No M0–M5 milestone is complete yet. The settings pages, retained-editor
lifecycle, built-in Surface Host, client connection ownership, durable
standalone enrollment and physical-device experiments remain implementation
work. This slice removes the normal chooser flash; it does not establish
end-to-end native startup continuity or eliminate the subsequent shell's loader.

## 30 December 2026 — settings page ownership and scoped navigation

### Completed in this slice

- Recorded D003: explicitly remembered standalone approval lasts until revoked.
- Replaced Dashboard's settings tab strip with a sidebar.
- Split the old General renderer into separately mounted General, Appearance,
  Computers, Access & devices, Backups, Interface updates and Browse apps pages.
  About contains running/version diagnostics; Advanced owns logging and activity.
- Page-specific reads begin on first opening. General no longer loads the
  catalog, Direct state and interface-update status together.
- Retain the ordinary page forms through settings navigation and inventory
  refresh. Page containers remain stationary in the DOM.
- Settings URLs retain page, hub, selected node and available machine identity.
  Back/Forward do not reload the document. Wrong-hub and replaced-machine links
  display an unavailable destination rather than replacement controls.
- Updated Home's Direct shortcut and activity's update shortcut to open their
  owning pages.

### Verification

Dashboard syntax checks and `git diff --check` passed. Full Dashboard suite:
**193 passed, 0 failed, 0 skipped**, including the isolated real-daemon integration.

```sh
PLAYWRIGHT_MODULE=/home/eolu/Projects/orqella/orqella-shell/node_modules/playwright/index.mjs \
CHROMIUM_PATH=/usr/bin/chromium \
ORQELLA_SDK=/home/eolu/Projects/orqella/worktrees/platform-demulsification-core/src/assets/sdk.js \
ORQELLA_TEST_DAEMON=/tmp/opencode/platform-demulsification-target/debug/orqella \
node --test tests/*.test.mjs
```

New checks cover theme-editor identity through refresh/Back/Forward, bookmarked
reload, unrelated-request deferral, wrong-hub/changed-machine refusal, and nine
page layouts at 320/390/700/1280 px. Existing pairing, permissions, update-review,
catalog-source, board-conflict and private-app-history checks also pass.

The intermediate targeted run exposed the Home Direct shortcut still selecting
General; it now selects Access & devices. Two additional failures were stale
test selectors during the Interface updates route rename. The complete run
above follows those fixes.

### Still open

M1 is not complete: app-owned/agent/board editor retention, mobile index
navigation, settings search and broader dirty-state handling remain.
Retained ordinary forms are document-local; their unsaved values are not
written into browser history or persisted across a document reload.
All native-independent hosting, renewal and physical-device gates remain open.

## 30 December 2026 — retained settings editors and search

- Keep app-owned iframe documents and generic app forms stationary through
  settings-page and app selection. Hidden editors pause host access and resume
  on return without replaying submissions.
- Preserve Build-agent and board name/icon drafts through settings navigation.
- Agents now links to the single Agent Harness editor in Apps.
- Changed saved app configuration retains the local draft, blocks stale saves
  and offers an explicit, confirmed reload.
- Search page names and task aliases without starting result-page reads.

Verification: syntax/whitespace checks passed; the full Dashboard command above
passed **196 tests, 0 failed, 0 skipped**. A subsequently added regression for
external app-configuration changes passed separately. The retained-frame check
uses Core's SDK inline in the test document, as production injects it; loading
it externally from an opaque sandbox hit Chromium's local-network restriction.

M1 remains open for mobile index navigation, app detail hierarchy, and dirty-state
handling across leaving Settings/target changes. These changes retain drafts
within the current settings visit, not across document reloads.

## 30 December 2026 — phone settings index

Phone entry now opens a searchable settings index instead of a compressed
sidebar. Choosing a page hides the index; **← Settings** returns to it.
The index has its own scoped history entry. Browser Back/Forward retains
drafts, search text and the original theme editor. Direct page bookmarks open
the requested page. Desktop retains the sidebar.

Full Dashboard suite: **198 passed, 0 failed, 0 skipped**, using the command
above. Checks include 320/390/700/1280 px pages, 26 px index labels, phone
history/focus/draft continuity, installation, pairing and permission journeys.
The first targeted layout run needed its test helper to await the lazy settings
mount before checking the Back action; the complete run follows that fix.

Smaller app-detail sections and continuity when leaving Settings or changing
computers remain M1 work. Physical-device acceptance remains open.

## 30 December 2026 — Settings continuity outside Settings

Added stationary Settings and ordinary control-center containers. Home, Build
and module navigation no longer detach Settings iframe documents or discard
forms. Hidden host access remains paused. Returning reuses the owning root.

Target changes ask before discarding drafts or closing app-owned settings
documents. Cancellation preserves the current computer; acceptance opens the
same settings page on the new computer. Hub/target identity changes and session
end clear retained Settings content. Browser reload/close requests a leave
confirmation for drafts or open app settings documents; this remains subject
to browser support. No draft values are persisted to browser storage.

Verification: syntax/whitespace checks passed. The full suite ran **199 tests,
198 passed, 1 failed, 0 skipped**. The failing standalone search fixture lacked
the new `corePage` container; after updating its markup, all **5 search tests
passed**, including the failing Build-job focus test. The production DOM tests
all passed, including repeated Home/Build/module trips retaining iframe identity,
target-change cancellation/acceptance and session-end draft clearing.

Still open for M1: smaller app-detail sections and final acceptance review.
Independent hosting, session-renewal and physical-device gates remain open.

## 30 December 2026 — app detail hierarchy and complete regression run

App details now keep access metadata, source/developer tools, troubleshooting
and data recovery in named expandable sections. Preferences remain visible.
Activity navigation expands Troubleshooting before focusing Show log; neither
opening the section nor following activity reads the log automatically.
Expanded sections and preference drafts survive trips through Home.

Verification: syntax checks and whitespace checks passed. The complete
Dashboard suite passed **200 tests, 0 failed, 0 skipped**, including the real
daemon integration and the corrected standalone search fixture from the prior
slice. New coverage checks lazy log reads, detail visibility and retained
preferences at 320 px.

The settings implementation now covers the sidebar/phone index, scoped
history, search, lazy pages, ordinary and app-owned editor continuity, explicit
target-change draft handling and progressive app detail disclosure. Final
task-based acceptance remains open; this does not complete M0–M5 or substitute
for independent-host, renewal, packaged-client or physical-device evidence.

## 30 December 2026 — destination contract and first built-in host slice

D004 records the owner's target of full PWA independence, with reasonable
evidence-based deferral if browser-owned transport grows disproportionately.

Added Kit's version 1 module/board/app destination descriptors, strict bookmark
encoding/decoding and identity comparison. Descriptors exclude private inner
paths, handoffs, credentials and drafts. The Kit archive includes runtime and
type declarations, checked by the existing dependency/export inventory.

Core now embeds a first local-module Surface Host at `/__orqella/view/v1`.
It checks the actual hub identity before reading modules, uses its own Kit
session and module document, and opens without a dashboard selection or Focus.
Closing Home and a recoverable transport interruption leave its document and
draft intact. Terminal session loss clears the hosted content.

Verification:

- `cargo fmt --all --check`: passed.
- `CARGO_TARGET_DIR=/tmp/opencode/platform-demulsification-target cargo clippy
  --workspace --all-targets -- -D warnings`: passed.
- Same target directory, `cargo test --workspace`: **520 passed, 0 failed,
  2 ignored** (the existing pinned Minisign 2 CLI tests).
- `node --check surface-host/host.js` and `git diff --check`: passed.
- Kit destination/boundary/session tests plus real-daemon opening and Surface
  Host checks: **26 passed, 0 failed, 0 skipped**. The two Surface Host tests
  passed again after adding terminal-session-loss coverage.
- Kit archive generation passed with **249 classified operations, 122 dashboard
  paths**, runtime/declaration export parity and offline documentation links.
  Its first run exposed the missing new static-route classifications; adding
  them resolved the failure.
- The extracted archive passed its boundary check and all **4 destination
  tests**. A TypeScript compiler check could not run: `tsc` is not installed.

Browser command (with the test binary above, local Playwright and Chromium):

```sh
node --test shell-kit/conformance/surface-host.test.mjs \
  shell-kit/conformance/opening.test.mjs \
  shell-kit/conformance/destinations.test.mjs \
  shell-kit/conformance/boundaries.test.mjs \
  shell-kit/conformance/session.test.mjs
```

See [Surface Host](SURFACE_HOST.md) for the remaining implementation. The
`views.destinations.v1` feature is deliberately not advertised yet. Remote,
board and forwarded-app entry, remaining host services, native launch ownership,
scoped standalone renewal and physical-device acceptance remain open.

## 30 December 2026 — verified remote-module entry

The built-in host now accepts remote module destinations. Initial inventory
and every subsequent access/continuity read carry `expected_machine` from the
bookmark. Core checks the configured destination against live authenticated
machine identity and the `X-Orqella-Machine` on the actual peer response.
It rechecks the route before returning data. Missing or different identity
returns `destination_unverified`, never an unbound inventory or local fallback.

The identity-bound read contract is exposed through
`targets.inventory.identity` and `modules.inventory.identity`, with query
schemas in the packaged HTTP contract and documentation in the wire guide.
The complete `views.destinations.v1` feature remains unadvertised.

Isolated browser journeys now cover two same-name peers, a local namesake,
closure of Home, peer stop/restart, retained iframe and draft state, resumed
RPC, initial bookmark mismatch and a changed live machine identity at the
original address. An unchanged peer resumes; replacement identity leaves
existing work paused.

Verification:

- Formatting, strict workspace Clippy, JavaScript syntax and whitespace checks
  passed. The Rust workspace passed **520 tests, 0 failed, 2 ignored** (existing
  pinned Minisign 2 CLI checks).
- With the rebuilt isolated daemon, `surface-host.test.mjs`,
  `session.test.mjs` and `roundtrip.test.mjs` reported **21 passed, 0 failed,
  4 skipped**. All four local/remote Surface Host journeys passed. The four
  packaged-product round trips require `ORQELLA_OFFICIAL_PACKAGE`, which was
  absent; this run does not establish that integration gate.
- Kit packaging passed route/query-schema generation (**249 operations,
  122 dashboard paths**), runtime export/dependency checks and offline links.

Next host implementation: independent board destinations using shared
workspace layouts and per-card machine assignments. Forwarded apps, remaining
host services, native ownership, scoped renewal and platform acceptance remain
open.

## 30 December 2026 — independent board destinations

The built-in host opens saved board descriptors using the shared version 3
workspace and Kit card-selection rules. Each card retains its assigned
machine; all inventory and continuity reads bind to that machine's durable
identity. Unavailable cards keep their slots. Desktop/mobile layout projection
uses CSS placement without moving iframe elements or writing viewport-derived
geometry to the workspace.

Boards refresh shared changes periodically, on visibility return and through
**Refresh board**. Failed reads preserve open documents; confirmed removal or
deletion disposes the affected cards. Detail navigation retains the overview
documents. Closing Home has no effect on the board's session.

Verification against the rebuilt isolated daemon:

- `surface-host.test.mjs`, `workspace.test.mjs` and `session.test.mjs`:
  **31 passed, 0 failed, 0 skipped**.
- New journeys cover three same-name module installations, an unavailable
  owner, desktop positions/sizes, 320px mobile order, shared layout changes,
  detail navigation, closure of Home, hub interruption, peer restart, resumed
  RPC, replacement peer identity, failed workspace reads, confirmed visibility
  removal, board deletion and terminal session loss.
- Frame request counts and draft values prove that layout changes, detail
  navigation and recoverable interruptions retain the overview documents.
  Captured reads remain identity-bound; the host sends no workspace mutations.
- JavaScript syntax, whitespace and Kit packaging checks passed
  (**249 operations, 122 dashboard paths**, export/dependency and offline-link
  checks).
- Formatting and strict workspace Clippy passed. `cargo test --workspace`:
  **520 passed, 0 failed, 2 ignored** (existing pinned Minisign 2 CLI checks).

Forwarded-app hosting is next. Remaining host services, native connection
ownership, scoped renewal, packaged-product integration and physical-device
acceptance are still open. `views.destinations.v1` remains unadvertised.

## 30 December 2026 — independent forwarded-app destinations

The built-in host now resolves local and remote app descriptors through
`apps.destinations.v1`. Core checks the expected durable machine and the
destination's configured mount binding, then rechecks that binding when issuing
app access. Bound HTTP requests and WebSocket upgrades carry the expectation
to the destination proxy, which checks the actual configuration before
forwarding application headers or request data.

The host retains its iframe through recoverable peer/hub interruptions. A
different mount configuration keeps the old work paused; it cannot receive
background writes made using the previous app grant. Terminal session loss
disposes the view. Neither access issuance nor application writes are replayed
on a passive continuity check.

Module `app.open` now offers an independent real link backed by a 30-second,
single-use, session-owned server-memory envelope. Private paths and handoffs
are carried by that envelope, not the bookmark. The host erases its private
fragment before making session requests. Consumption and handoff failures
require a fresh initiating launch. A launcher may close before the destination
opens. Fragment-only entry offers a separate view without replacing the
current document.

The wire guide and packaged request/response/query schemas document all four
new endpoints and the optional bound-app expectation. Kit packaging passes
**253 operations, 125 dashboard paths**, dependency/export checks and offline
links.

Verification:

- `app-host.test.mjs`, `apps.test.mjs` and `surface-host.test.mjs`:
  **14 passed, 0 failed, 0 skipped** against the rebuilt isolated daemon.
- The three new app-host journeys additionally passed after the final
  retained-document interaction adjustment. Paused drafts remain editable
  while the destination proxy rejects requests to a replacement mount.
- Coverage includes same-name local/remote mounts, closure of Home and the
  initiating module, peer restart, hub interruption, retained frame/draft state,
  no repeated app-access issuance, changed mount rejection, one-time handoff
  delivery and failed delivery, replay and cross-session envelope rejection,
  wrong hub/machine/mount/binding, fragment-only navigation and session loss.
- Strict workspace Clippy, formatting, JavaScript syntax and whitespace
  checks passed. `cargo test --workspace`: **520 passed, 0 failed, 2 ignored**
  (existing pinned Minisign 2 CLI checks).

Remaining: folder picker, checked module/hook navigation, instance services,
draft guards/history, native window/connection ownership, scoped renewal,
cross-repository integration and physical-device acceptance. The complete
`views.destinations.v1` feature remains unadvertised.

## 30 December 2026 — folder picker and checked module/hook navigation

The built-in Surface Host now provides the trusted folder picker to module
pages, board cards and detail pages. It shows the target machine, supports
explicit paths and subfolder/parent navigation, and returns only the chosen
canonical path. All reads and final selection carry an expected durable
machine identity. Remote reads verify the live route, the actual response's
machine header and the live destination lease; no local fallback is used.
The caller's grant is rechecked during the interaction. Cancellation and
caller/session retirement discard pending selection; failed reads require an
explicit retry and cannot return the previously displayed folder.

Page `module.open`, checked `modules.open` and module hook viewers now offer
independent links, preserving the caller's document. Peer-relative links use
the existing Kit target resolver before preparing the destination.
`modules.entries.v1` adds short-lived, single-use, session-owned module launch
envelopes, with live machine and installation checks at preparation and
consumption. The returned binding is compared against fresh inventory before
mounting, including on a later retry. Private paths stay in memory and out of
bookmarks/storage; the launch fragment is erased before session requests.
A failed launch never silently falls back to the module root. Hook app viewers
use bound app envelopes; external viewers use the existing external-link UI.

Contract packaging now covers **255 operations and 127 dashboard paths**.
The bound-app response has its own schema name so it no longer shadows the
existing hook app-launch schema.

Verification:

- `host-services.test.mjs`, `app-host.test.mjs`, `surface-host.test.mjs` and
  `apps.test.mjs`: **18 passed, 0 failed, 0 skipped**, using isolated real
  daemons and Chromium.
- The four host-services journeys passed again after the final retry handling:
  an inventory outage after consuming a launch preserves its private path and
  installation binding, and retry does not consume the envelope again.
- Folder coverage includes local/remote selection, peer-relative `local`,
  narrow layout, interrupted reads, explicit cancellation, caller/session loss,
  board-card use and permission withdrawal with retained draft content.
- Navigation coverage includes three machines with different route aliases,
  same-name modules, self/page links, module hooks, closure of Home and the
  initiating document, peer restart with retained destination drafts,
  cross-session/replay rejection, changed instance and changed identity.
- Strict workspace Clippy, formatting, JavaScript syntax and whitespace checks
  passed. Workspace Rust tests: **520 passed, 0 failed, 2 ignored** (the
  existing pinned Minisign 2 CLI checks).

Remaining: instance services, draft guards/history, native window/connection
ownership, durable scoped renewal, cross-repository integration and physical
device acceptance. No milestone or PWA-independence gate is marked complete.

## 30 December 2026 — Surface Host instance APIs

Every mounted module document now owns a separate Kit `createInstanceHost`.
Opted-in pages advertise instance navigation and support pick/list/open plus
typed query and confirmed action exports using the existing contracts.
Module-visible references stay document-local, expire on relisting or grant
changes, and never become peer-route identifiers. The existing private-copy
review and per-action confirmation remain in Kit.

The checked instance/grant expectation from selection is carried into module
entry preparation. A changed instance or grant set cannot be silently replaced
by a fresh envelope. Envelope consumption and pre-mount inventory compare the
same grant set. Paired instance inventory and source-access watches now bind
the actual response to the expected durable machine identity.

Picking/opening offers an independent destination link, keeping the caller and
its draft alive. Queries/actions use the existing server-checked export path;
there is no new write retry or command forwarding. Optional host-managed tab
presentation is not advertised yet and remains the next host-services item.

Verification against isolated real daemons:

- `instance-host.test.mjs` and `host-services.test.mjs`: **7 passed**.
- Existing `instances.test.mjs` and `surface-host.test.mjs`: **7 passed**.
- The three new instance journeys passed again after adding a destination-grant
  change between chooser approval and launch preparation. All runs had zero
  failures and zero skips.
- Coverage includes private reference isolation across documents, cancellation,
  machine aliases, retained source/destination drafts through peer restart,
  closing Home/source, changed installation and grant selection, replacement
  identity, reference retirement, and an accepted action with a lost reply that
  executes exactly once.
- Kit packaging passed **255 operations, 127 dashboard paths**, dependency/export
  checks and offline links. JavaScript syntax and whitespace checks passed.
- Formatting and strict workspace Clippy passed. `cargo test --workspace`:
  **520 passed, 0 failed, 2 ignored** (existing pinned Minisign 2 CLI checks).

Remaining: host-managed instance tabs, draft/history handling, native connection
ownership, durable scoped renewal, cross-repository integration and physical
device acceptance. No milestone is marked complete.

## 30 December 2026 — Surface Host instance tab presentation

The built-in host now implements the existing instance-tab presentation
contract for opted-in module pages and board detail pages. Overviews keep their
existing card behavior. Each machine owns a separate mounted document, Kit
instance reference map and presentation port; local tab IDs can overlap without
crossing documents. Machine names and durable route IDs appear in the tab strip.

New-tab selection uses Kit's reviewed instance/grant result, fresh identity-bound
inventory and the secondary-pane join handshake. It sends one explicit `new`
gesture after the selected pane is ready. Failed or cancelled selection never
creates a local fallback; switching or reconnecting never repeats the gesture.
The current machine's existing document is reused, including after its last
tab closes. Tab titles, IDs and draft contents remain in memory.

Recoverable interruption retains drafts in each document. Paused and replaced
documents remain selectable for copying work while commands stay stopped.
Machine replacement is rejected on initial reads and ongoing access watches.
Closing the detail or losing the host session retires its ports and chooser.
Separate windows retain independent tab collections.

Verification:

- `instance-tabs-host.test.mjs`, `instance-host.test.mjs`,
  `host-services.test.mjs` and `surface-host.test.mjs`: **17 passed, 0 failed,
  0 skipped**, against isolated real daemons and Chromium.
- Four tab journeys cover same-named machines, overlapping local tab IDs,
  same-machine reuse, tab close/menu actions, last-remote-tab behavior,
  narrow layout, retained drafts through restart, changed identity/selection,
  separate-window isolation, board detail disposal and session-loss cleanup.
- All four tab journeys passed again after the final pre-gesture source and
  destination checks, uncommitted-pane cleanup and compact close controls.
- Formatting, strict workspace Clippy and `cargo test --workspace` passed:
  **520 Rust tests passed, 0 failed, 2 ignored** (existing Minisign CLI checks).
- Kit packaging passed **255 operations, 127 dashboard paths**, export and
  dependency checks and offline links. JavaScript syntax and whitespace
  checks passed.

Remaining: draft/history handling and renderer-loss recovery, native connection
ownership, durable scoped renewal, cross-repository integration and physical
device acceptance. No milestone is marked complete; `views.destinations.v1`
remains unadvertised.

## 31 December 2026 — scoped Surface Host injected transport slice

The built-in Surface Host has a scoped module-only startup selected by an
explicit top-level adapter injected before `host.js`. No production Desktop
GTK/window command, native bridge, capability advertisement or UI is added.
With no adapter the default Home-mode host code runs unchanged. A present but
invalid/non-local adapter fails closed and never falls back to Home; URL flags
do not enable the scoped path. The JS owner/property/frozen checks are
structural compatibility checks only, not native ownership/security proof: a
production bridge must inject from its trusted native main frame and own the
cookie jar, transport isolation, candidate switching and terminal signal.

The scoped path reuses Core `createSession({scopedApproval:true})`,
`establishScopedApproval`, `createRecovery({requirePurgeScope:true,
verifiedScope})`, Kit origin policy/broker/CAS, Core SDK `viewState` and the
existing IndexedDB `recovery-store.js`/`checkpoints.js`. It accepts only a
local single module with an isolated browser origin ID and rejects boards,
apps, remote modules, multi-instance modules and modules declaring frame
origins. Scoped startup hides Home, Help and sign-out controls and never calls
Home-only routes or sign-out; minimal `/api/v1/info` identity is accepted
without requiring the full dashboard/config schema. The adapter receives a
frozen non-secret control for `suspend`, `adopt`, `conceal`, `dispose` and
state; credentials, raw grants and lease cookies never cross it.

Startup now reads/validates `/__orqella/session` first and sends the exact
session revision on every scoped `/api/` probe, with a stability check before
mount. Candidate adoption likewise reads the candidate session, binds every
probe to the candidate revision and checks session stability before invoking
Kit `adoptScopedRevision`; the validation callback distinguishes valid
identity/scope mismatch from transient transport/session/validation failures.
Only valid disagreeing owner/binding/scope/identity/module evidence enters the
changed/Reopen state with copyable DOM. Ordinary 401/403 (Core's response for
lease expiry, invalid page cookie/source, policy denial and revocation alike)
and transient probe failures pause and retain the DOM/checkpoints, never purge.
Only the explicitly trusted adapter `conceal` terminal signal (Forget or proven
approval revocation) removes private content and calls Core exact-scope
`forgetScope`. Failed purge remains concealed but is retryable for the same
scope without caching a rejected promise; a pending Core fence resumes
idempotently and sibling scopes survive. No module document or request is
replayed. Adoption additionally has explicit operation-generation and
single-flight ownership: concurrent `adopt()` calls share one attempt;
`suspend()` during adoption invalidates the attempt and bumps Kit's pause
generation while keeping the view paused; `conceal`, `dispose` and cross-window
same-scope purge permanently supersede it. All await/catch/success paths check
the generation and terminal state before changing state or starting more I/O,
so stale attempts cannot revive authorized transport or overwrite terminal or
newer state. Deterministic held-probe WebKit cases cover concurrent adopt,
suspend during CAS validation, conceal/dispose during validation and
cross-window same-scope purge during adoption (DOM hidden, no post-terminal
I/O, sibling scope intact, ordinary-pause retry succeeds with same DOM/no
replay).

`surface-host/recovery.js` gained only exported existing validators, optional
`verifiedScope`, narrow `onPurge` and `forgetScope`; no Rust checkpoint
database or parallel host state machine exists. Source/fixtures/harnesses are
in `surface-host/{scoped-adapter,scoped-host}.js`,
`tests/scoped-surface-host/` (including `scoped-host.test.mjs`, outside the archived Kit conformance tree).

Verification (logs/artifacts under `/tmp/opencode/scoped-surface-host*`;
detailed result `/tmp/opencode/scoped-surface-host-result.md`):

- Chromium `tests/scoped-surface-host/scoped-host.test.mjs`: **3 passed**, now enforcing
  `/__orqella/session` first and exact revision headers in the fixture;
  covers structural adapter rejection/no Home fallback, non-local destinations
  before reads, and unsupported module shapes before mount/Home routes.
- Existing default `surface-host.test.mjs`: **9 passed, 0 failed** against the
  rebuilt Core daemon (incremental build 3.5s using the existing target cache).
- Kit recovery/CAS regressions (`scoped-adoption`, `recovery-store`,
  `checkpoints`, `recovery-scope`): **29 passed, 0 failed**.
- Real WebKitGTK 2.54.3 fixture probe (`tests/scoped-surface-host/run.sh`):
  **18 cases passed** with zero browser cookies/authorization headers:
  startup-first/session-revision enforcement (fixture rejects missing/wrong
  revision like Core), basic mount/draft, renewal DOM/no-module-fetch, ordinary
  pause/retry, **expired 401** and **policy 403** paused/checkpoint retention and
  retry, transient failure at every candidate probe including both CAS
  validation probes with same-marker/draft recovery and zero module replay,
  changed identity Reopen, Forget and trusted revocation conceal+exact purge,
  failed-purge pending-fence retry with sibling survival, restart restore,
  two duplicate windows with independent roots, and five deterministic held
  control-race cases: concurrent adopt shares one attempt/no second probes,
  suspend during CAS validation invalidates success and retries same DOM/no
  replay, conceal/dispose during CAS validation returns terminal state with no
  post-terminal I/O, and cross-window same-scope purge during adoption conceals
  the adopting DOM, stays stale-safe and leaves the sibling scope intact.
- Real disposable Core daemon + real scoped page (`run-real.sh`): **10/10
  checks passed** with actual Core-cookie/revision enforcement, actual
  remembered approval review/commit/renew, actual page redemption and actual
  module served from the real daemon. Startup first request is
  `/__orqella/session`; all 10 initial API probes bind the page revision.
  Invalid candidate cookie returns real Core 401 but stays paused with DOM and
  real draft checkpoint retained; valid candidate (new real page revision)
  adopts with one document/boot, same marker/draft and revision-bound probes
  only; explicit conceal purges the real scoped checkpoint scope while sibling
  data survives. No browser cookies/authorization headers reach work requests.
- Website builder compatibility was checked in an isolated copied checkout with
  only the required `recovery.js` pin changed to
  `a5cd732aff43ab884f7d98ac6e592bdb756e2ef7be731d1c2ba46fd084bdb403`:
  `test_connection_build.py` **6 passed**. The published Website pin was NOT
  modified because Core is uncommitted. After Core acceptance/commit, Website
  `scripts/build_connection.py` must update `CORE_FILES["recovery.js"]` to the
  committed Core file hash (currently the hash above) and rerun its connection
  builder/destination tests.
- No full Rust rebuild/test, commit, push, release, deploy, paid CI, subagents,
  user data, keychain or service restart were used. One initial default-host
  run had the previously observed unrelated flaky Playwright 503 route-parse
  failure; focused and full reruns passed without a test change.

Remaining outside this slice: production native injection/bridge and
coordinator redemption/jar, persisted-port collision/unavailable policy,
native Forget integration and optional tiny durability fence journal, full
real-daemon multi-window/restart journey, Website pin integration after accepted
Core commit, and UI/product controls. Process-retention/restart checkpoint
behavior is shown; power-loss durability is not claimed.

## 31 December 2026 — durable combined Forget orchestration prerequisite

Owner decision D012 defines explicit user Forget as local draft/access removal
plus revocation of the corresponding hub approval, with offline/Home-auth retry
and no false completion; Close remains non-destructive. This batch implements
only the native coordinator/foundation prerequisite, without UI, windows, native
bridge or hub API changes.

`scoped_approvals.rs` distinguishes durable known-never-sent review/cleanup
records from ambiguous legacy storage:

- Freshly prepared review pending is written as additive
  `unconfirmed_never_sent`; only this record (plus `preparing` and explicit
  `forget_pending_never_sent` cleanup tombstones) may take clean no-checkpoint
  cancellation before any commit. `mark_commit_attempt` atomically transitions
  it to durable `unconfirmed_commit_attempted` before any commit request.
- Older plain `unconfirmed` storage from before the attempt marker, and older
  unscoped `forget_pending { receipt: None }` which may derive from such a
  record during an interrupted old local Forget, are conservatively exposed as
  may-have-committed (`ApprovalState::UnconfirmedCommitAttempted` /
  `ForgetPendingCommit`). They refuse private clean cancellation and cannot
  authorize/mark commit without blind replay; explicit combined Forget retires
  authority/deletes the credential and enters receipt-less pending.
- `forget_pending_commit` (receipt-less may-have-committed combined Forget)
  preserves exact action/hub/device/destination, retires local authority and
  deletes the credential. It never finalizes on absent lists, elapsed time, or
  empty in-memory tracking: a server-side commit can survive lost
  response/process restart and become visible later. Every retry with an absent
  list returns Pending (token None) with local authority retired and remote
  status unresolved. A later retry that lists the exact action validates full
  scope, adopts the exact receipt/purge scope, revokes once if needed, and waits
  for the exact purge ack before `forgotten_revoked`. There is no
  `ForgottenAbsent`/finalize-absence production API. If a commit never reached
  the hub but cannot be proven never sent, it remains Pending until future
  authoritative hub cancellation support; this limitation is deliberate and
  no timer or local heuristic claims otherwise.
- A late commit success or `record_commit_receipt` adopts the receipt into
  receipt-less pending (`CommitOutcome::ForgottenPending`/`ForgetPendingRevoke`),
  never resurrecting `Remembered`. `confirm_review` refuses replay after restart
  at the durable attempted marker.
- A durable `forget_pending_revoke` record keeps the immutable exact
  `ServerRevokeIntent` (receipt, hub, device, purge scope) and local-purge/hub-
  revoke flags. Final presentation is distinct:
  `forgotten_local_only` and `forgotten_revoked`; old local-only pending
  tombstones with retained metadata upgrade conservatively (same token/scope,
  both halves required anew), and old finalized local-only records return
  `ForgottenLocalOnly`/refuse combined completion rather than inventing a
  missing hub identity.

`begin_combined_forget` retires authority and writes the exact intent durably
before best-effort credential deletion, then returns Pending with either an
exact `ForgetToken` or `token: None` for receipt-less reconciliation.
`ForgetProgress` documents/methods distinguish local authority already retired
from remote status unresolved and exact checkpoint-purge completion.
`acknowledge_combined_purge` accepts only a typed `PurgeCompletion` from the
injected `CheckpointPurge` boundary (the old public constructor was removed;
only a crate-private bridge constructor and clearly labelled test fakes remain).
`confirm_hub_revoke` records only verified matching hub evidence. Forgotten is
written only when both flags are durable and credential cleanup succeeds;
either half may complete first and survive restart. Local purge and hub revoke
do not block each other, and the store/coordinator locks are never held across
network waits.

`approval_coordinator.rs` adds `begin_forget_with_revoke` (no network),
`acknowledge_forget_purge` (bridge receipt only) and per-action single-flight
`retry_forget_with_revoke`. Retry uses fresh verified local identity/Home auth,
reconciles the matching approvals-list receipt first (or matches exact action
and validates full scope before adopting a receipt for a receipt-less intent),
and calls the idempotent Core revoke endpoint once only when that exact matching
entry is explicitly not yet revoked. Absent receipt-less lists stay Pending with
no revocation attempt. Identity/installation changes stop before network and
keep the pending record. Concurrent retries serialize so only one list/revoke
workflow proceeds; a later caller observes final state. Missing
list/network/401/403/uncertain revoke replies leave the pending record and
return Pending; a lost revoke response is reconciled on the next explicit retry
without replaying revoke. Stale renewal grants or commits cannot revive retired
authority. Existing local-only `forget`, `begin_forget`, `finalize_forget`,
`revoke_server` and reconciliation observation remain internal building blocks;
observed already-revoked list entries complete without another revoke call. The
JS scoped-host `control.conceal()` generic result is not used as purge
completion; future native confirmation must bind exact scope and operation token
and only then invoke the coordinator ack.

Verification (logs under `/tmp/opencode/native-unified-forget*`):

- Foundation `scoped_approvals::tests`: **28 passed**. Coverage includes exact
  intent-before-delete ordering, credential-free metadata, restart with only
  intent, local-first/hub-first/final completion and idempotent same-token
  retries, commit-attempt marker persistence, late `record_commit_receipt`
  repairing receipt-less pending state after reopen, rejection of old finalizer
  bypass, legacy plain `unconfirmed`/unscoped `forget_pending` conservative
  may-have-committed behavior versus fresh known-never-sent clean cancellation,
  legacy pending conservative upgrade, old local-only presentation/error
  distinction, and retained pending on keychain cleanup failure.
- Coordinator `approval_coordinator::tests`: **24 passed, 1 ignored** (the
  existing disposable-daemon journey requires explicit env fixtures). Coverage
  includes no-network begin, stale renewal/commit non-resurrection, independent
  approvals and Close/restart preservation, local purge then offline/missing
  Home auth then retry, matching already-revoked list with no revoke call, lost
  revoke response reconciled on restart without revoke replay, hub-first then
  local purge with no second network call, identity/generation/installation
  mismatch before network (including receipt-less pending identity change),
  uncertain commit then Forget reconciling remembered/revoked hub states and
  keeping absent lists durably Pending, actual delayed-server-commit ordering
  fixture (lost response, restart, absent list pending, delayed visibility ->
  exact receipt adoption/one revoke/exact purge completion), held commit plus
  absent list waiting for late commit receipt, concurrent retries single-flight
  with one revoke, persistence-save failure retired-in-process/retry-after-
  restart, and legacy presentation distinctness/old pending upgrade.
- `cargo fmt --all --check` and strict workspace Clippy
  (`cargo clippy --workspace --all-targets -- -D warnings`) passed.
- Full `cargo test --workspace` in `client`: **157 passed, 0 failed, 5 ignored**
  (existing platform/soak/Tailscale ignored tests). No hub API, Kit, Website,
  pin, UI or native bridge file changed. No commit/push/release/service work was
  performed and no background processes remain.

## 31 December 2026 — coordinator-hosted scoped redemption + read-only proof prerequisite

This separate local batch follows accepted D012 commit
`53b6c6f00969d1df726b1ff84e63eaf23b84a61e`; it changes only
`approval_coordinator.rs` plus this progress record. No hub API, Kit, Website,
pin, UI, native jar/listener/window bridge or release action is added.

`ApprovalCoordinator::redeem_renewal_for_host(grant, window_intent)` is the
crate-private production-transport seam for the future native scoped host:

- It validates window intent, grant/lease deadlines, fresh local identity,
  current operation/profile/Remembered metadata and derived purge scope, then
  consumes the one-time grant immediately before a single cookie-free scoped
  page redemption. The dedicated `page_client` has redirects/proxies disabled
  and no cookie store; redemption sends only `X-Orqella`, exact
  `X-Orqella-Page-Host` and the one-time code in `/` query. Only Core's exact
  `303 See Other`, single `Location: /`, and single strictly shaped
  `Set-Cookie: orqella_app_access=<32 lower hex>; Path=/; HttpOnly;
  SameSite=Strict` are accepted. Missing/duplicate Location, malformed/multiple
  cookies, unexpected redirects/statuses, uncertainty and proof mismatches fail
  closed with the grant consumed and no replay.
- The page cookie is captured native-only (`SealedPageCookie`); the returned
  `SealedPageLease` candidate is crate-private, non-Clone, non-Serializable and
  Debug-redacted. It binds exact page host/cookie, hub, device, destination,
  receipt, derived purge scope, recovery owner/binding, session revision, window
  intent, connection generation and lease expiry. No JS/renderer or activation
  path can read it yet.
- Read-only proof follows actual Core scoped handlers: `/__orqella/session`
  revision, revision-bound `/api/v1/info`, local module inventory,
  `/api/v1/views/recovery` owner+exact purge scope, then
  `/api/v1/views/module/recovery` exact target/instance/grants+owner/binding+
  exact scope, then a stable second session revision. Every proof request sends
  only the sealed page cookie, exact page-host header and revision where
  required (never Home bootstrap/session cookie or Authorization), with bounded
  bodies. Authority is rechecked after every awaited stage; a final
  `lease_expires_at` check runs after all proof awaits immediately before
  returning a candidate. Forget/profile change/invalid proof discards the
  cookie and keeps I/O blocked.
- Parent independently ran 6 redemption tests on the reviewed revision. Latest
  minor fixes added a deterministic injected-clock held-proof expiry test, a
  table-driven fake-daemon rejection matrix for revision changes, info
  machine/owner/binding/module-scope/scope/module-shape faults, and
  missing/duplicate Location, and joined the aborted server task in the
  uncertainty test.

Verification (logs `/tmp/opencode/native-scoped-redemption*`):

- Coordinator `approval_coordinator::tests`: **32 passed, 1 ignored**; 8 new
  redemption/proof tests (including deterministic held-proof expiry and
  joined-server uncertainty) pass. The ignored test is the env-gated disposable
  real-daemon journey; run manually against a temporary daemon/module with no
  user data or keychain: **1 passed**.
- `cargo fmt --all --check` and strict workspace Clippy
  (`cargo clippy --workspace --all-targets -- -D warnings`) passed.
- Full `cargo test --workspace` in `client`: **165 passed, 0 failed, 5 ignored**
  (existing platform/soak/Tailscale ignored tests). No push/release/paid
  CI/subagent/service restart/user keychain mutation or leftover background job.

## 31 December 2026 — native scoped lease ownership registry foundation

This separate local batch follows accepted redemption commit
`9c7e7ed343b90816205b1e6da37aed5733ca9caf` (D012 remains
`53b6c6f00969d1df726b1ff84e63eaf23b84a61e`) and changes only
`client/desktop/src-tauri/src/scoped_host/{mod.rs,lease.rs}`, narrow
`approval_coordinator.rs` accessors, `lib.rs` private module wiring and this
progress record. No listener, HTTP/socket proxy, WebKit bridge, UI, public API,
Kit/Website/pin, release or product change is added.

`scoped_host` owns a per-window native lease registry keyed by unique
`WindowIntentId`, with immutable exact action/hub/device/destination/profile
binding, claimed approval receipt/purge-scope/owner/binding identity, at most
one active plus one candidate sealed `SealedPageLease`, monotonic operation and
lease generations, explicit `New`/`Active`/`Paused`/`Changed`/`Concealed`/
`Closed` states and deterministic events with copyable-DOM retention semantics.
The cookie-bearing lease stays native-only/non-serialized/Debug-redacted;
snapshots, attempts, events and request authorization handles expose only
non-secret metadata.

Transitions hold the registry mutex only for short state changes; async
coordinator authority validation occurs after release and commits only against
the captured generation. Initial activation is separate from renewal activation
and requires host-ready + full sealed-proof candidate + exact CAS confirmation
(window/attempt/revision/scope/outcome); rejection drops the candidate while
retaining copyable DOM events. Authorizations bind window + operation/lease
generation + role/use and are revalidated at dispatch/stream lifetime; candidate
Host validation is allowed, Module I/O only on active leases.

Review fixes included:

- Exact binding/approval identity is claimed before awaited authority checks;
  `fence_forget_scope` records a per-scope fence and synchronously fences
  in-flight/active/pending same-scope windows even before first proof
  completes. Late resolved completions cannot install candidates.
- Immutable binding/approval validation now precedes any forgotten-scope
  mutation: a wrong retired-scope lease reusing an existing unrelated window
  intent rejects without changing state/generation/events, while genuinely
  matching retired scopes remain denied/fenced (`ScopeForgotten`).
- Active expiry during a valid pending renewal candidate keeps the candidate
  attempt usable and allows renewal activation to replace the expired active
  slot without a stranded phase; snapshots/host-ready apply expiry
  consistently.
- `approval_coordinator.rs` adds only the crate-private
  `NativeLeaseAuthority::validate_native_lease` seam checking fresh
  identity/profile/installation, lease expiry, current Remembered operation/
  retired fence and exact metadata/destination/receipt/scope/device, plus a
  cfg(test) isolated fake-daemon fixture yielding real sealed proof leases.

Verification (logs `/tmp/opencode/native-scoped-lease*`):

- `scoped_host::tests`: **10 passed** (actual sealed-proof leases from the
  existing isolated fake-daemon fixture; controlled wrappers only gate/delegate
  real coordinator validation). Parent independently ran **9 tests** on the
  previous reviewed revision.
- `cargo fmt --all --check` and strict workspace Clippy
  (`cargo clippy --workspace --all-targets -- -D warnings`) passed.
- Full `cargo test --workspace` in `client`: **175 passed, 0 failed, 5 ignored**
  (existing platform/soak/Tailscale ignored tests). No push/release/paid
  CI/subagent/service restart/user data/keychain mutation or leftover
  background job.

Explicit next-integration boundary (not claimed): no server-side lease material
resolver for the cookie/page-host, no atomic dispatch gate or barrier-aware
stream/WebSocket cancellation between validation and actual I/O, and no
listener/proxy/window bridge/UI/exact-scope conceal completion. The next batch
must add those; this registry only coordinates future JS Kit CAS and does not
replace Core recovery/checkpoint/CAS.

## 31 December 2026 — native scoped material resolver + dispatch gate prerequisite

This local batch follows accepted registry commit `d16fca6` and changes only
`scoped_host/dispatch.rs` (new), the existing `scoped_host/{mod,lease}.rs`
registry wiring/error/test updates, and this progress record. No listener,
HTTP/socket proxy, WebKit/JS bridge, UI, public API, Kit/Website/pin or release
change is added.

`ScopedHostRegistry::begin_dispatch` atomically resolves native-only material
and registers a generation-bound cancellable `DispatchPermit` after async
coordinator authority validation and short-lock window/operation/lease
generation/role/state/expiry/revision checks. `NativeLeaseMaterial` is
non-Clone/non-Serialize/Debug-redacted with no raw cookie getter: only the
crate-private `with_native_headers` builder callback can apply the exact
page-host/cookie pair (transient ephemeral request construction contract, drop
request/headers on cancel/failure; no guaranteed memory zeroization claim).
`DispatchPermit` exposes pre-send/pre-response-delivery checks, `with_material`,
`wait_cancelled` (owned watch/deadline future, no spawned timer task), best-effort
material drop, and Drop deregistration; permits are capped at 256 per window.
Candidate proof permits use an enum-only read-only endpoint/method allowlist
(`/__orqella/session`, `/api/v1/info`, `/api/v1/nodes/local/modules`,
`/api/v1/views/recovery`, `/api/v1/views/module/recovery`) with exact candidate
revision; candidate cannot issue ActiveHost/ActiveModule permits. Active
Host/Module role mismatches and active wrong revisions are rejected.

Every generation bump publishes through a per-window `tokio::sync::watch`
channel, so Suspend/candidate prepare/Forget/profile/close/expiry promptly
cancel accepted permits; in-memory controlled send/delivery/socket loops stop
and deliver no late chunk. Honest linearization: a fence before acceptance
prevents start; accepted in-flight I/O is canceled best-effort and cannot replay
or expose late results, but bytes already handed to the OS cannot be rolled
back and no zero-byte-after-send claim is made. Active-only expiry cancels stale
candidate permits while the valid candidate remains freshly authorizable and
activatable. Idle deadline wait, aborted idle task, and dropped-registry cleanup
are covered without task leaks.

Critical combined-owner contract (documented in API docs and here; standalone
modules are NOT production wired): after permit acceptance, permit checks only
observe registry fences/deadlines, not coordinator authority per send. Any
coordinator authority transition (Forget/retirement/revocation reconciliation,
profile/installation/connection identity change, expiry) MUST synchronously call
the matching registry fence before continued dispatch or purge/network work:
observe authority change → synchronously fence registry → generation watch
cancels permits/material → no new dispatch until fresh identity/proof/
authorization/activation. No actual HTTP proxy/builder or production wiring is
claimed.

Verification (logs `/tmp/opencode/native-scoped-dispatch*`):

- `scoped_host::dispatch::tests`: **10 passed** (real sealed-proof leases from
  isolated fake-daemon fixture + controlled in-memory tasks/channels only; no
  simulated real network). Parent independently ran **17 scoped tests** on the
  previous reviewed revision.
- Full `scoped_host::` suite: **20 passed**.
- `cargo fmt --all --check` and strict workspace Clippy
  (`cargo clippy --workspace --all-targets -- -D warnings`) passed.
- Full `cargo test --workspace` in `client`: **185 passed, 0 failed, 5 ignored**.
  No push/release/paid CI/subagent/service restart/user data/keychain/daemon
  changes or leftover background job.

Next integration boundary: actual production native HTTP/SSE/WebSocket transport
implementation (listener/proxy/WebKit bridge) and a combined owner wiring the
synchronous coordinator-authority→registry-fence order are still absent; body/
path/method validation beyond the candidate enum allowlist remains caller work.

## 31 December 2026 — native scoped HTTP/SSE transport + combined owner

This local accepted batch follows dispatch commit `a1130e8` and changes only
`client/desktop/src-tauri/src/scoped_host/{transport.rs,owner.rs,mod.rs}`,
narrow coordinator/dev-fixture hooks in `approval_coordinator.rs`, the existing
workspace `futures-util` dev-dependency/lock entry, and this progress record.
No listener/Web proxy, WebSocket execution, WebKit host, UI/GTK, public
Hub/Kit/Website API, pin, release or product decision is added.

`scoped_host/transport.rs` adds fixed loopback coordinator-target HTTP+SSE
execution bound to `DispatchPermit`/sealed page material only (no caller URL,
Home/browser bootstrap/Authorization cookie, redirects, retry, proxy fallback,
or response Set-Cookie/Clear-Site-Data). Typed Active Host/Module/Candidate
Proof allowlists match Core scoped routes/revisions/body bounds; module-access
requires a typed UUID `after` query. Request/response/header/concurrency bounds
and streaming chunk delivery are enforced, with permit + owner-connection
watch/epoch selection and post-await revalidation around semaphore acquisition,
headers, and every chunk. Cancellation drops request/response handles and never
replays or retargets; accepted OS sends are honestly non-rollbackable. WebSocket
is explicitly pending.

`scoped_host/owner.rs` is the combined production façade (`open_local`) holding
the coordinator, private registry, fixed-target transport, and shared
owner-authoritative connection fence. Uncertain reconcile/revoke operations
reversibly suspend matching windows (`Paused`/`Suspended` with copyable DOM, no
forgotten marker); only proven `Revoked`, exact-authority successful revoke, or
explicit D012 Forget/retry permanently fences. Post-revoke target fencing uses
the captured action/operation/profile/receipt/scope guard: exact targets are
terminal-fenced (including a concurrent same-action reattach), while unrelated
actions/profiles are untouched and failed revoke remains reversible. D012 local
purge completion stays deferred with exact-scope `ForgetPending` events only;
explicit `connection_changed` latches a monotonic provider `connection_epoch`
floor so stale same-profile Local snapshots cannot overwrite disconnect while a
genuine newer reconnect snapshot recovers. Stale profile generations are
rejected; snapshot capture/apply is serialized and no locks cross I/O. Close
remains target-slot only, preserving sibling windows/work/approval.

Review fixes in this final slice:

- Held revoke/reattach test proves no reattached same-action window stays Active
  after successful revoke, exact target blocks fresh candidates, and unrelated
  action/newer-profile windows and permits remain untouched; failed revoke test
  confirms no permanent fencing before retry.
- Reverse same-profile disconnect/reconnect epoch test confirms stale Local
  snapshots at/below the event/provider disconnect floor remain denied and a
  genuinely newer `connection_epoch` snapshot recovers without a disconnected
  latch; explicit provider `LocalConnectionSnapshot::connection_epoch` contract
  is documented on the snapshot and `open_local`.
- Module-access uses required canonical `after=<Uuid>` and the real daemon
  journey exercises Core's actual parser, module inventory/access revision,
  scoped RPC POST, candidate module-recovery POST, bounded module-access
  long-poll, and owner-event long-poll cancellation.
- Parent independently ran **41 scoped tests** on the reviewed revision before
  these two minor-race fixes.

Verification (logs `/tmp/opencode/native-scoped-transport-final-*`):

- `scoped_host::transport::tests`: **9 passed**; `scoped_host::owner::tests`:
  **14 passed**; full `scoped_host::`: **43 passed, 0 failed**.
- Full `cargo test --workspace` in `client`: **208 passed, 0 failed, 5 ignored**.
- Env-gated disposable real Core daemon journey: **1 passed** against a fresh
  temporary home/module/loopback daemon; temp daemon stopped/removed, no user
  data or keychain touched.
- `cargo fmt --all --check`, strict workspace Clippy
  (`cargo clippy --workspace --all-targets -- -D warnings`) and
  `git diff --check` passed. No push/release/paid CI/subagent/service restart
  or leftover background job.

Explicit next-integration boundary remains: native loopback listener/proxy,
WebKit host/attach/adopt/conceal bridge, WebSocket, exact-scope checkpoint purge
completion, production AppState wiring, and UI/GTK.

## 1 January 2027 — native scoped WebSocket facade

This local batch follows accepted HTTP/SSE owner `eecc46a` and changes only
`client/desktop/src-tauri/src/scoped_host/socket.rs` (new), narrow wiring in
`client/desktop/src-tauri/src/scoped_host/{owner,mod,transport}.rs`, a
`cfg(test)` real-daemon authority fixture in `approval_coordinator.rs`,
existing workspace dependency wiring in
`client/desktop/src-tauri/Cargo.toml`/`client/Cargo.lock`, and this progress
record. No loopback listener, WebView/JS bridge, UI/GTK, public Hub/Kit/Website
API, product/authority change, release, push, service restart or user
data/keychain change is added.

`scoped_host/socket.rs` adds an internal `ScopedSocket` facade consumed directly
by the future native bridge (`owner.open_socket`); it spawns no background task
and owns no unbounded channel or queue. Only `DispatchClass::ActiveModule`
permits can open `/m/{module}/ws/{relative}?...` routes with a required private
`__orqella_ws` token matching the permit's sealed destination module; other
`__orqella*` query parameters are rejected, request Debug redacts token/query
material, and no secret getter exists. The fixed target comes from the
coordinator-derived loopback `ScopedHttpTransport` target (strict `http://` to
`ws://`), handshake headers are constructed only inside the sealed
`DispatchPermit`/`NativeLeaseMaterial` callback (page host, sealed page cookie,
exact session revision and `X-Orqella: 1`; Authorization/proxy-auth/Origin/
bootstrap/admin and arbitrary/Home cookie headers are excluded), and redirects,
proxy fallback, retry, reconnect and replay are absent.

Handshake, semaphore admission, every send, raw frame read, control flush,
explicit close and best-effort protocol-error/protocol-size Close select the
permit cancellation watch plus shared owner connection watch/epoch with pre/post
`check_alive`/fence revalidation. Cancellation/error/expiry/Forget drops the
upstream stream, `DispatchPermit` and concurrency slot promptly even when the
closed `ScopedSocket` handle is retained; normal Ping/Pong/Close and bounded
close peer-wait are supported; late handshake completion is discarded. Bounds:
64 concurrent sockets, 32 protocols/4 KiB combined protocol bytes, 2 KiB query,
256-byte token, 4 KiB path, 16 KiB tungstenite read/write buffers, 64 MiB+64 KiB
write-buffer cap, and 32 MiB message/frame caps matching the app broker budget
(`docs/shell/WIRE.md`, `shell-kit/broker.js`). Message and frame bounds are
equal, so this client's effective unfragmented cap is 32 MiB; Core's intermediate
tungstenite upgrade/proxy hop retains its 64 MiB message / 16 MiB frame defaults,
so end-to-end unfragmented frames through Core remain limited to 16 MiB (larger
payloads must be fragmented). Outbound text/binary over 32 MiB, control payloads
over 125 bytes and close reasons over 123 bytes are rejected.

Review fixes in this slice release the concurrency slot on close/error/abort
without waiting for handle drop, align frame/message limits with the broker
budget and document the effective cap, and make the best-effort oversized/
protocol-error Close cancellation-aware under a bounded deadline.

Real disposable Core module WebSocket coverage: an env-gated (`#[ignore]`)
crate test spins no fake page daemon; an externally managed fresh temporary Core
daemon with an isolated module fixture grants `backend` to a minimal loopback
echo sidecar, then exercises real page-scoped inventory `ws_token` issuance,
sealed native handshake through Core's `/m/{module}/ws/...` route, protocol
selection, text/binary echo, paused-clock idle lease expiry cancellation,
explicit Forget terminal cancellation and no replay. The sidecar logged exactly
two upgrades (`/ws/echo?probe=1` and `/ws/echo`, token stripped) with no
retry/reconnect. The temporary daemon/sidecar/data were stopped and removed; no
user data or keychain was touched. Context7 remained unavailable (`Unauthorized`);
tokio-tungstenite 0.28, tungstenite 0.28 and axum 0.8 APIs were inspected from
local crate sources, with docs not checked through Context7.

Verification (logs `/tmp/opencode/native-scoped-socket-*`):

- `scoped_host::socket::tests`: **12 passed, 0 failed, 1 ignored** (loopback
  functional tests plus retained-closed-handle slot recovery and 1 MiB
  unfragmented echo above the old 256 KiB cap).
- Full `scoped_host::` suite: **55 passed, 0 failed, 1 ignored**.
- Full `cargo test --workspace` in `client`: **220 passed, 0 failed, 6 ignored**.
- Env-gated real disposable Core backend WebSocket journey: **1 passed** (run
  explicitly with `--ignored`; counted as the ignored test above).
- `cargo fmt --all --check`, strict workspace Clippy
  (`cargo clippy --workspace --all-targets -- -D warnings`) and
  `git diff --check` passed. No push/release/paid CI/subagent/service restart
  or leftover background process.

Explicit production bridge gap: WebSocket remains an internal facade only. The
native loopback listener/proxy, WebKit host/attach/adopt/conceal bridge, JS
document bridge consuming `open_socket`/`ScopedSocket`, UI/GTK and production
`AppState` wiring are still not implemented, and D012 exact-scope checkpoint
purge completion remains pending-only emission with no native purge ack bridge.


## 1 January 2027 — native scoped trusted-origin / WebKit bridge slice

This local batch builds on accepted `ce61a69` and adds the bounded native
scoped listener, pinned trusted/work asset closure, WebKit GTK/wry bridge,
per-window profile port metadata/locking and real production harness. It is
committed locally without push, release, service restart, paid CI or user data/
keychain mutation.

Implementation:

- `scoped_host/listener.rs`: fixed persisted dual-stack loopback listener for
  the exact trusted host and per-window work hosts; pinned trusted static/work
  bootstrap closures; narrow host/module capability allowlists; Origin-checked
  WebSocket capability proxy with bounded frames/backpressure; sealed owner
  material only, no browser Cookie/Authorization forwarding, cookies/Clear-
  Site-Data stripped. A central `with_trusted_framing` wrapper applies
  `X-Frame-Options: DENY` and CSP `frame-ancestors 'none'` to every trusted-host
  response (assets, capability responses, errors, empty/204, OPTIONS/405).
  Work bootstrap uses per-window `work_csp(trusted_origin)` with
  `frame-ancestors` set to exactly the owning trusted origin and persisted port
  (no wildcard/loopback aliases), while retaining module runtime source
  directives. Pure tests cover all trusted status classes/OPTIONS/error/header
  exactness and per-window work CSP; the real harness also asserts live error
  and OPTIONS framing headers.
- `scoped_host/window.rs`: Linux GTK/wry window uses shared persistent
  WebContext; main-world adapter is top-frame-only document-start injection.
  Native handler and delivery shim live in isolated content world
  `orqella-scoped-native-v1`; a single
  `install_native_world_bridge` helper couples top-frame-only shim injection
  with world-scoped handler registration/connection. Native delivery targets
  the isolated world only; frame-aware `connect_decide_policy`
  (`is_main_frame_main_resource`) separates trusted main-frame resources from
  trusted/work subresources; new windows denied; trusted-top LoadEvent backstop.
  Same-window MessagePort handshake is explicitly documented as observable by
  other scripts in the trusted top main world and not secret there; the
  boundary is the pinned trusted top script closure versus module/work
  subframes, and no untrusted top-page scripts are supported. Explicit
  `#[cfg(not(target_os = "linux"))]` unavailable stub is present but was only
  source-inspected, not cross-compiled/tested on non-Linux.
- `scoped_host/profile_port.rs`: additive private `Profile.scoped_host_port`
  excluded from gateway ports; exclusive process + OS file lock sidecar opened
  before WebKit data inspection/port allocation/binding/persistence; strict
  all-answer IPv4+IPv6 loopback resolver validation with mixed-answer tests;
  missing metadata with existing WebKit data and occupied-port/persist failures
  fail closed without mutation. The resolver check is a desktop-process startup
  check only, not a WebKit network-process address pin and not a proxy bypass.
- `scoped_host/bridge.rs`, `assets.rs`: pinned SHA-256 asset manifest with
  closed trusted/work asset sets; frozen main-world adapter with token in
  closure; isolated-world handler/deliver separation; strict control/result
  validation including exact-scope conceal failure on legacy generic result;
  navigation/response policy tests.
- `scoped_host/webkit_tests.rs` and `tests/native-scoped-bridge.sh`: real
  disposable Sway/WebKitGTK harness against a temporary Core daemon and
  backend-granted Node sidecar. Positive productionWebKit main mount, module
  fetch/WebSocket/checkpoint save, duplicate window isolation/shared trusted
  IndexedDB, control suspend/close, profile collision/lock/missing-metadata
  fail-closed, and separate-process restart IndexedDB recovery all pass. No
  exploit/attack-sequence reproduction tests were added. The harness asserts
  isolated-world handler/deliver presence and main-world/module-realm absence,
  exact trusted header/CSP/XFO configuration (including error/OPTIONS paths),
  and exact per-window work CSP.

Verification:

- `cargo fmt --all --check`, strict default workspace Clippy
  (`cargo clippy --workspace --all-targets -- -D warnings`) and strict
  harness-feature Clippy
  (`cargo clippy -p orqella-desktop --all-targets --features scoped-webkit-harness -- -D warnings`)
  passed; `git diff --check` passed.
- `cargo test -p orqella-desktop --lib scoped_host::`: **82 passed, 0 failed,
  2 ignored** (existing env-gated disposable socket journey and the
  helper-process test invoked by the cross-process lock test).
- Full client workspace `cargo test --workspace`: **248 passed, 0 failed,
  7 ignored** (`orqella-desktop` 189 + 4 ignored; gateway 48 + 1; transport 11
  + 1; two existing integration test ignores).
- Local real productionWebKit harness: **2/2 phases passed** (phase main 1
  passed; phase restart 1 passed); logs under
  `/tmp/opencode/native-bridge-finalize-harness.log` and
  `/tmp/opencode/native-scoped-bridge-artifacts/`. Parent independently ran the
  latest productionWebKit main+restart, both passed
  (`/tmp/opencode/native-scoped-bridge-parent-isolation.log`).
- No test server, daemon, sidecar, Sway or WebKit test process remains.

Explicit remaining lifecycle / production gaps (not claimed complete):

- No production Desktop `AppState`/startup path instantiates the scoped owner,
  listener or window manager, and no public launch command/menu/deep-link/UI
  exists. Standalone harness windows are not yet integrated with Home/gateway
  `Views` lifetime end-to-end; the shared acquire/release predicate is only
  unit-tested.
- No candidate renewal/adopt orchestrator (`suspend → candidate proof →
  control.adopt → activate_candidate/reject_candidate`); listener capability
  routes use the active descriptor revision only.
- Exact-scope conceal/purge completion is not implemented against the accepted
  Core Surface Host contract; the bridge fails closed on legacy generic conceal
  results and emits pending-only semantics, with no D012 native purge ack
  bridge.
- `open_local` production owner construction/keychain flow is not exercised by
  the real harness (test owner seam with fake persistence/vault); module
  capability HTTP is GET page/shared-asset only; non-Linux support is an
  unavailable source stub, not a cross-compiled implementation.


## 1 January 2027 — native scoped-host lifecycle wiring (locally committed)

This batch follows accepted bridge commit `f5e3050`. After bounded parent
review acceptance and the final narrow renew-Suspend follow-up, it is committed
locally without pushing. Owner decision **D013** (recorded in
`DECISIONS.md`) settles the next native launch defaults as steering only:
Remember on this device is opt-in from App details; an available/unlocked
keyring is required to save with retry and no plaintext fallback, with accurate
pending-cleanup visibility on partial failure; once remembered, ordinary Home
activation focuses/opens its native window; explicit Open another view creates
an independent duplicate; ordinary startup retains current D010 Dashboard
resume and does not automatically reopen native windows. Public UI/AppState
launch work remains deferred to a later accepted batch, and D011 still
withholds signed Kit release/publication authorization. No pushes, tags,
releases, paid CI, subagents, production restarts or user data/keychain changes
were performed.

Review hardening applied after the first parent review
(`/tmp/opencode/native-scoped-lifecycle-review.md`):

- **Commit barrier:** native candidate activation now enters an explicit
  read-only `WindowPhase::Committing`; trusted-host read/proof routes remain
  available while all work/capability module HTTP and WebSocket routes stay
  503-barred until exact successful `CommitAdopt` result. Commit acceptance
  (token, owner snapshot, bridge phase and JS-delivered Open) is atomic under
  the lifecycle lock so concurrent Forget/profile fences serialize before or
  after acceptance.
- **Native vs JS-delivered state:** lifecycle tracks native phase separately
  from queued JS delivery (`desired`/sequenced `delivered`). Synchronous
  owner/profile/connection fence events update native phase and enqueue an
  idempotent Changed/Paused/Concealed target; flush never skips because native
  phase already equals target. Real JS `markChanged`/`suspend` delivery is
  tested during expiry, profile change and Forget/retry.
- **Forget/action races:** open/renew/reopen/mark_changed take a per-action lock
  plus action-epoch token and recheck token/owner/phase after every await;
  acceptance/registration/hook increment is atomic. Forget never waits on the
  action lock: it synchronously fences owner + lifecycle action epoch/fenced
  set and queues events before any await, then does async cleanup under a
  separate Forget lock. Reopen guards old-slot removal against concurrent
  Forget/close and closes any fresh record/hook on abort.
- **Bounded unattached cleanup:** conceal force-closes unattached or
  non-evidence matching windows through a bounded native force-close hook
  before hidden-purge fallback/ack; JS attach has a 10 s timeout and native
  poll expires unattached `Attaching` records after the configured deadline,
  releasing the Home hook exactly once.
- **Generation/legacy contract:** bridge requires exact echoed
  `attemptGeneration` on VerifyAdopt/CommitAdopt results and JS echoes the
  requested generation on success, stale/mismatch and early failure shapes;
  unused native `ControlMethod::Adopt`/`ControlResult::Adopt` removed while JS
  `adopt()` compatibility wrapper remains. Pinned `surface-host/scoped-host.js`
  SHA-256 is
  `0cddb6902eea71e7594c807308691ebc9a3cc234d83f61bc740e7d27ec0eb2ee`; protocol
  remains 2; purge page/script digests remain pinned.
- **Receipt-less/startup cleanup:** a receipt-less retry that adopts a token
  completes local conceal/hidden-purge+ack in the same pass. Startup
  reconciliation processes every pending target, collects per-target
  failures, replays action/scope fences before opening, and lifecycle-gates all
  open paths (`startup_ready`) until cleanup has run.
- **Second focused re-review fixes:** the attach deadline now lives on
  `WindowRecord` at lifecycle registration and `handle_attach` rejects any
  late attach natively even before the timeout driver runs; timeout polling
  force-closes every unattached non-Disposed record regardless of phase
  (Attaching/Paused/Changed/Concealed/Committing), releasing the Home hook
  exactly once (including bounded fallback when a native force-close hook does
  not respond). Native 10 s registration deadline and JS 10 s named attach
  timeout are explicitly coordinated (native starts earlier, so it expires no
  later than JS disposal). Work-origin bootstrap/static assets and favicon use
  the same Attaching/Open + Active owner gate as module HTTP/WebSocket via a
  shared `active_module_revision` predicate; trusted host read/proof and
  hidden-purge static routes remain separate. Reopen revalidates fresh
  lifecycle identity/phase and fresh owner Active action/revision/scope after
  the old-owner snapshot (which can trigger a profile fence) before accepting,
  cleaning the fresh record/hook exactly once on failure. `flush_window_delivery`
  clears pending only on matching confirmed delivery, newer-sequence
  supersession or terminal disposal; non-matching failures remain queued with
  bounded attempts and no tight in-call retry loop.

Implementation highlights:

- **Narrow renew Suspend fast-path guard:** `renew` only accepts
  `flush_window_delivery` `Ok(None)` when `suspend_delivery_confirmed` proves
  a confirmed `delivered == Paused` for the current `WindowRecord` native
  command generation with no pending/exhausted attempts, attached, and same
  lifecycle record. Failed, exhausted, stale/closed/not-attached or pending
  suspend cannot fast-path into candidate verification/activation. Added
  deterministic regressions for failed and exhausted Suspend (no
  verify/activate/lease-generation change) and genuine confirmed-delivered
  Paused idempotent renew proceeding without duplicate Suspend.
- `surface-host/scoped-host.js`: split probe-only `verifyAdopt` and
  Kit-CAS `commitAdopt`, compatibility `adopt()`, idempotent `markChanged`,
  exact-scope `conceal`, bounded attach timeout and generation echo; no other
  Surface Host/Kit/recovery/module-bootstrap identity file changed.
- `scoped_host/lifecycle.rs`: owns backend/listener/window records, action and
  delivery coordination, startup gate, hidden-purge fallback, exact-token
  acknowledgment/offline hub retry, changed/reopen/expiry and hook accounting.
  Forget validates exact Core-store evidence (or hidden purge exact scope)
  before constructing `PurgeCompletion`; never fabricates ack for pending
  commit; close/shutdown preserve rows/approvals/pending metadata.
- `scoped_host/bridge.rs`/`assets.rs`: descriptor carries verified
  action/purge scope, explicit Validating/Committing phases and sticky
  phase-transition safety, exact result/revision/scope/generation/phase
  validation, generation/phase-bound pending controls, attach/force-close
  hooks, backend lifecycle trait seam, pinned hidden purge page/script assets.
- `scoped_host/listener.rs`: capability role/revision from owner snapshot;
  candidate-proof restricted to five endpoints under Paused+candidate+Validating;
  active host routes available while Attaching/Open/Committing; module/work
  HTTP/WS restricted to Attaching/Open and owner Active.
- `scoped_host/window.rs`: Changed reload interception via Reopen hook, native
  force-close hook, hidden `PurgeHostWindow` in shared persistent WebKit
  context/profile with no lease/credentials/network/top-level UI; non-Linux
  unavailable stubs remain compile-gated and not cross-compiled.
- `scoped_host/owner.rs`, `approval_coordinator.rs`, `scoped_approvals.rs`:
  additive pending Forget target enumeration/action field, exact-token local
  ack independent of network, fence helpers, test clock and persistent
  temp-file real-daemon fixture controls; D012 state machine unchanged.
- Tests/harness (`webkit_tests.rs`, `tests/native-scoped-bridge.sh`,
  `tests/scoped-surface-host/{driver.mjs,fixtures/fixture.js}`, plus bridge/
  lifecycle/listener/owner unit tests): real persistent fixture controls held
  open/commit barriers; actual module work/capability HTTP + WebSocket asserted
  503 during `Committing` while trusted host proof stays 200 and resumes after
  exact commit ack; real JS expiry pause and profile-change copyable Changed UI
  asserted; held open/commit vs Forget, profile fence during verify, unattached
  force-close, attach timeout, startup multi-target failure collection and
  same-pass token adoption covered deterministically; generation echo/mismatch
  covered in bridge unit and real-WebKit scoped fixtures. No exploit-sequence
  tests were added.

Verification (final logs under `/tmp/opencode/review-*.log`):

- Final narrow-follow-up logs are `/tmp/opencode/accept-*.log`; prior focused
  re-review logs are `/tmp/opencode/rereview-*.log`. `cargo fmt --all -- --check`,
  strict default Clippy
  (`cargo clippy --workspace --all-targets -- -D warnings`), strict
  harness-feature Clippy
  (`cargo clippy -p orqella-desktop --all-targets --features scoped-webkit-harness -- -D warnings`)
  and `git diff --check` passed.
- `cargo test --workspace`: **279 passed, 0 failed, 8 ignored**
  (`orqella-desktop` lib 220 + 4 ignored, gateway 48 + 1, transport 11 + 1,
  plus the two existing ignored desktop integration tests local_smoke/updater).
  The desktop lib run includes `scoped_host::` **113 passed, 0 failed,
  2 ignored**; lifecycle has **26 passed** (parent independently verified 23
  lifecycle tests on the prior final revision before accepting; this narrow
  follow-up adds the 3 Suspend fast-path regressions) including re-review tests
  for Changed/Paused unattached deadlines, native late-attach rejection, reopen
  profile/close/Forget races, non-matching delivery retry, newer-command
  supersession, bounded retries, terminal disposal and failed/exhausted/
  idempotent renew Suspend; listener has a functional trusted-host/host-session/
  work-static/module HTTP route status matrix and bridge covers native
  late-attach rejection.
- Real production WebKit harness: **2/2 phases passed** (phase main 1 passed,
  phase restart 1 passed); held-commit assertions also verify work bootstrap
  static assets 503 during Committing, trusted hidden-purge static route 200,
  and bootstrap/module HTTP resuming after exact commit ack.
- JS checks: default contracts/archive **2 passed**; with disposable real
  daemon and serial browser concurrency, Playwright `scoped-host.test.mjs` **3**
  + scoped/recovery/CAS conformance (`recovery-host`, `recovery-store`,
  `recovery-scope`, `scoped-adoption`, `session`, `boundaries`, `compare`) **52**
  + real-daemon `recovery.test.mjs` **7** = **62 passed**; full real
  WebKit/C-probe scoped Surface Host suite **exit 0** with generation/mismatch
  and split/conceal/markChanged cases plus all existing cases.
- No harness/daemon/module/Sway/WebKit test process remains. Final focused
  re-review logs are `/tmp/opencode/rereview-*.log`.

Explicit remaining gaps / non-claims:

- No public UI launch command/menu/deep-link or production Desktop
  `AppState` instantiation of lifecycle/listener/window manager yet; D013 launch
  defaults are recorded steering for a later accepted batch. Production
  main-loop hidden-purge executor wiring and standalone window display remain
  future integration; harness uses the real AppState lifetime counter hooks
  and a real GTK-main-thread `PurgeHostWindow` executor.
- Initial mount still uses the coordinator full-proof lease preactivated before
  real DOM attach; app layer still builds/displays the real window from
  `open_initial`/Reopen records (harness performs this).
- Receipt-less `ForgetPendingCommit` still relies on D012 reconciliation;
  absent exact receipt/scope it remains durably pending and never fabricates
  local purge or hub completion. Hidden purge failure leaves durable pending
  without ack (unit-tested); harness exercises real hidden purge success after
  crash-before-ack.
- Non-Linux window/hidden purge stubs remain unavailable source stubs, not
  cross-compiled implementations; resolver startup check remains a
  desktop-process check, not a WebKit network-process pin/proxy bypass.

## 1 January 2027 — AppState lazy scoped runtime manager (uncommitted)

This Core/Desktop prerequisite batch follows accepted lifecycle commit
`bbc190f` and is intentionally left uncommitted for parent review. It implements
the AppState/runtime/window-host seam from
`/tmp/opencode/native-launch-ui-plan.md` without public Dashboard/gateway
launch UI, capability advertisement, Kit/Website/pin changes or automatic
native window reopen on startup (D013).

Implementation:

- `scoped_host/runtime.rs` (new): `ScopedConnectionCell` (monotonic
  `profile_generation`/`connection_epoch` synchronous snapshot),
  single-flight lazy `ScopedHostSlot` with read-only preflight or leave-lazy,
  typed `ScopedHostRuntime<P,V,C,H>` manager owning one private owner,
  lifecycle, listener/profile lock, WebKit profile and native window host; and
  `NativeWindowHost` trait plus production GTK-main-thread `GtkNativeWindowHost`
  map/focus/close/close-all ownership and GTK-main-thread
  `ProductionHiddenPurgeExecutor`. Manager methods cover list/status/review/
  confirm/reconcile/cancel/open/duplicate/forget/retry-forget plus internal
  renew/reopen/close/poll/shutdown. Internal origin maps to a single private
  profile-lock/owner/listener instance; manager errors include precise
  `VaultUnavailable`, `CleanupPending`, pending-Forget state, storage corrupt/
  unavailable, review changed/expired, uncertain commit and remote unavailable.
- `scoped_host/lifecycle.rs`: narrow owner-event apply seam, intent-aware
  live-window lookup for exact action/module, `action_for_window`, atomic
  `focus_target_state` (startup/fenced action, action/module/scope, phase,
  record pointer, action epoch and distinct Changed/Concealed/Disposed window
  fence epoch), `on_window_closed` hook called
  once when lifecycle removes/closes a slot, explicit single-action
  `retry_forget`, and stale queued-owner-event filtering in polling so a
  background poll cannot overwrite a newer Validating/Committing phase with an
  older queued suspend while genuine current-generation fences still apply.
- `scoped_host/window.rs`: `ScopedHostWindow::present()` deiconify/raise/present
  with pre/post rejection of Changed/Concealed/Disposed records and explicit
  non-Linux false stub.
- `scoped_host/owner.rs`, `approval_coordinator.rs`: non-secret in-memory
  approval summary/list accessors for the manager (no keychain/network),
  bounded verified `verify_local_daemon_identity` probe for the local health
  monitor, plus test fake-vault failure controls; D012 logic unchanged.
- `scoped_approvals.rs`: read-only `preflight_pending_forgets` validating an
  existing metadata file with the same symlink/size/schema rules without
  creating files/directories/locks, changing permissions, mutating records or
  reading the keychain; test fixture helper for pending combined Forget.
- `desktop/src-tauri/src/lib.rs`: `AppState` owns `ScopedConnectionCell` and
  lazy `ScopedHostSlot<Arc<ProductionScopedHostRuntime>>`; startup load/profile
  error advances profile generation and publishes disconnected, verified local
  connect publishes Local after probe/gateway/mode commit, leave/reconnect/
  switch/disconnect/remote/Tailnet success/failure/health-loss paths publish
  monotonic Disconnected/UnsupportedRemote and synchronously call owner fence
  (`connection_changed`/`profile_changed`) before continued authority; no
  WebView URL inference. Local-only daemon loss/restart while runtime is active
  is monitored by a runtime-owned bounded verified identity probe with a weak
  runtime reference; probe token compare and connection publish are atomic
  under the connection cell's short lock, and explicit profile/disconnect/
  remote/new-local/stop transitions invalidate the token in that same
  transaction. Loss/identity mismatch publishes monotonic Disconnected and
  fences Changed, same-identity recovery publishes a fresh Local epoch without
  retargeting old windows; stale proof results cannot overwrite explicit
  transitions or schedule callbacks. Recovery retry is a tracked single-flight
  task with weak runtime capture; shutdown invalidates/stops/awaits monitor and
  retry tasks without holding cell/GTK/network locks before releasing listener/
  profile ownership, preventing late publication or purge ack. Startup
  preflight runs after profile
  load under the same slot lock: clean profiles leave the runtime
  uninitialized and create no store/listener/WebKit/keychain work; genuine
  pending combined Forget initializes once and runs lifecycle hidden-purge/ack/
  hub reconciliation before mount. Production runtime wiring uses shared
  `Arc<AtomicUsize>` Home lifetime hooks without an AppState cycle, actual GTK
  window host and hidden purge executor; compile-wired on the default target
  (not feature-only). Focus revalidates lifecycle action epoch, distinct
  Changed/Concealed/Disposed window fence epoch, record pointer and remembered
  binding before and after GTK present, allowing benign Attaching->Open and
  valid renewal phase progress during presentation; Reopen shares the
  per-action runtime lock and `opening_hosts` prevents focus/open from closing
  a fresh in-flight Attaching slot.
- `scoped_host/webkit_tests.rs`: real production Rust/WebKit harness now starts
  and drives the new manager using the actual production `GtkNativeWindowHost`
  and `ProductionHiddenPurgeExecutor` through an injectable main-thread
  dispatcher seam (production variant remains `AppHandle::run_on_main_thread`)
  for ordinary focus-before-grant, duplicate/new-intent siblings, open/renew/
  reopen, expiry/profile polling, Forget/offline pending status, startup
  hidden-purge cleanup, Home lifetime hooks and a third real daemon-restart
  phase (old transport fenced, fresh same-identity reconnect, explicit fresh
  reopen) while preserving real daemon/module/IndexedDB/restart assertions.

Verification:

- `cargo fmt --all -- --check`, strict default Clippy
  (`cargo clippy --workspace --all-targets -- -D warnings`) and strict
  harness-feature Clippy
  (`cargo clippy -p orqella-desktop --all-targets --features scoped-webkit-harness -- -D warnings`)
  passed; default `cargo build -p orqella-desktop` passed.
- `cargo test --workspace`: **300 passed, 0 failed, 8 ignored**
  (`orqella-desktop` lib 241 + 4 ignored, gateway 48 + 1, transport 11 + 1,
  plus two existing ignored desktop integration tests). `scoped_host::runtime::`
  **19 passed** including benign held-present attach/renewal, terminal
  conceal/dispose, atomic held health-publication vs explicit switches,
  shutdown-during-recovery-retry resource/late-work checks, simultaneous
  reopen/open, stale Attaching, local health loss/recovery and production
  dispatcher error/drop tests; `scoped_host::` **133 passed, 0 failed, 2
  ignored**; lifecycle **27 passed** including stale-poll regression; full
  scoped-host evidence is in `/tmp/opencode/native-scoped-runtime-result.md`.
- Real production manager WebKit harness (`tests/native-scoped-bridge.sh`):
  **phase main 1 passed; phase restart 1 passed; phase daemon-restart 1 passed**
  (3/3) using the production GTK host/executor path and actual GTK/WebKit
  windows; restart manager startup cleanup finalized both pending actions with
  real hidden purge host, and daemon-restart phase verified old window fence +
  fresh explicit reopen without identity retarget.
- Existing isolated Desktop D009/Sway journey (`tests/desktop-wayland.sh`)
  passed against the newly built desktop executable, preserving forwarded-app
  focus/draft/reload/Home-lifetime behavior and local identity-mismatch
  reconnect error.

Explicit remaining gaps / next step:

- No public Dashboard remembered-module UI or gateway `/__orqella/native/
  remembered-modules` endpoint/adapter capability yet; the typed manager API
  is ready for that next bounded UI integration step. Forwarded-app
  `openApp`/`focusApp`/`app-view` semantics and D009/D010 Dashboard behavior
  are untouched.
- No signed Kit/Website/pin changes; D011 release authorization remains absent.
- Remote/Tailnet connections return `UnsupportedRemote` for remembered local
  module operations; multi-hub local-daemon ownership while Home is on a
  different hub remains future work.
- Keychain behavior uses the existing fail-closed `KeyringVault`; tests inject
  fake vault/connection/window host and no user keychain/daemon data is touched.

## 1 January 2027 — Native remembered-module launch contract (Shell Kit 0.1.13, uncommitted)

This Core/gateway/client-adapter prerequisite batch follows accepted runtime
commit `97b6ae2` (`Wire lazy scoped-host runtime into Desktop AppState`). The
contract changes remain intentionally uncommitted for parent review. No
Dashboard/Website UI/pin/worktree changes, public launch UI, broad hub API,
`views.destinations.v1` advertisement, forwarded-app `openApp`/`focusApp`
overload, push, tag, signed release/deployment, service restart, paid CI,
subagent or user keychain/data mutation was performed.

Implementation:

- `orqella-desktop-gateway/src/remembered_modules.rs`: distinct shell-only
  `/__orqella/native/remembered-modules` endpoint with exact Host, per-run
  native token, trusted Origin/Sec-Fetch-Site, 16 KiB bounded JSON with
  `deny_unknown_fields`, and an async Home authority guard callback backed by
  the actual `/__orqella/session` + revision-guarded `/api/v1/info` source
  (revalidated before/after each guarded decision and before returning pending
  responses). The guard response reader uses a hard incremental stream cap and
  request/body timeout instead of buffering unbounded chunked replies. Typed
  non-secret camelCase DTOs cover `availability`, `list`, `status`, `review`,
  `confirm`, `reconcile`, `cancel`, `open` (explicit `duplicate`), `forget`,
  `retryForget`; open success echoes the bound action; opaque UUID actions,
  canonical module IDs, no arbitrary hub URL/credential/receipt fields.
- `desktop/src-tauri/src/remembered_modules.rs`: production handler installed
  only on Linux local gateways (remote/non-Linux absent -> typed `unsupported`
  and capability off). It captures navigation session, scoped profile
  generation, gateway origin and expected machine, rechecks local+Home guard
  after the runtime provider await before any stateful command, and propagates
  an async guard into runtime/lifecycle decision points. Guard failure stops
  new grants/windows/purge/ack/commit attempts where reachable; an already
  accepted server mutation is never claimed rolled back or replayed (durable
  list/status/reconcile stay truthful). Pending local review/launch retirement
  covers review cancellation RAII, guard-invalid review/confirm/cancel cleanup,
  stale-cancel cleanup at the lifecycle guard, outer post-review guard drop
  cleanup, open/lifecycle cancellation cleanup and window/slot closure on stale
  guard. RAII cleanup targets only exact never-sent pending reviews; Remembered
  and UnconfirmedCommitAttempted D012 markers and newer review identities are
  preserved.
- `scoped_host/{runtime,lifecycle}.rs` + `approval_coordinator.rs`: additive
  guarded command variants and cleanup hooks; no lifecycle state machine
  redesign. Runtime manager remains internal; existing unguarded callers/tests
  use no-op guards. Coordinator review future drop retires unconfirmed local
  record; lifecycle open owner/forget stages check guard before subsequent
  side effects; runtime open cleans pending slot/host on cancellation or stale
  guard; no std/guard mutex held across Home I/O and no background polling.
- `orqella-desktop-gateway/src/adapter.js`: distinct `rememberedModuleViews`
  capability and all remembered-module methods, separated from
  `openApp`/`focusApp`. Each operation reads fresh Home session/revision/
  machine context before/after, validates exact action echo (and module echo on
  review; bound action on open), aligns label/resource/permission/list bounds
  to authoritative UTF-8 byte and count limits, validates malformed types with
  typed errors, maps native transport failures to stable `unavailable` while
  preserving abort/`connection_changed` semantics, and discards stale pending
  results on revision/pagehide/abort.
- `shell-kit/kit.d.ts` + local development Kit `0.1.13` bump with signed-policy
  D011 reviewed migration `docs/shell/migrations/0.1.12-to-0.1.13.md`; updated
  reviewed digest `c643a68d5a572168fc36da6007a574ee7ec464c3d4600657b53fcf47ac3da716`
  (`kit.d.ts`, `protocols.json` additive only). Existing required `kit.js` pin
  `de98a4271fe763563a3eda1962e0fda7bd18fc815f6101e3ecae04acde98858d` is
  unchanged in this fix batch. Contract inventories/tests and CI test lists
  include the new remembered contract.

Verification:

- `cargo test --workspace`: **317 passed, 0 failed, 8 ignored**
  (`orqella-desktop` lib 254 + 4 ignored; gateway 52 + 1; transport 11 + 1;
  existing local_smoke/updater ignored). Runtime manager **21 passed**;
  Desktop remembered-module unit+integration tests **9 passed** (real gateway
  endpoint + production `handler_with_provider`, isolated real runtime with
  fake vault/window/connection, normal review/confirm/open/focus/duplicate,
  held init/confirm/open/forget stale-context rejection, stale cancel at
  lifecycle guard, accepted-commit truthful reconciliation); coordinator
  cancellation and pending-vs-uncertain/newer-review cleanup tests passed.
- `cargo fmt --all -- --check`, strict default Clippy, strict harness-feature
  Clippy and `git diff --check` passed.
- Real production manager WebKit harness: **3/3 phases passed** (`main`,
  `restart`, `daemon-restart`). Isolated Desktop D009/Sway journey passed
  against the newly built executable (forwarded-app behavior unaffected).
- Contract checks: `contracts/shell/adapters.test.mjs`,
  `native-windows.test.mjs`, `remembered-modules.test.mjs` **28 passed**;
  `contracts/shell/compile.mjs` passed (**264 operations, 134 dashboard
  paths**); Shell Kit archive and compare tests passed; strict TypeScript
  5.9.3 declaration/consumer check passed.
- Shell Kit `0.1.13` deterministic archive rebuilt; compare against authentic
  `0.1.12` extraction passed with reviewed digest
  `c643a68d5a572168fc36da6007a574ee7ec464c3d4600657b53fcf47ac3da716`;
  compressed archive sha256
  `aed40f214d4180d12af9c5cf8228fdf20fca42894d442c3d5708cdc9b44e77e4`.

Next: public Dashboard UI integration in a separate batch using this contract.

## 1 January 2027 — Dashboard remembered-module UI integration and local Shell Kit 0.1.13 (uncommitted)

This Core integration embeds the accepted Dashboard remembered-module UI and
records the local Shell Kit 0.1.13 boundary fixes and reproducible package
attestations. It is a local-only integration batch: no push, tag, release,
deployment, signed-kit fabrication, paid CI, user data/keychain mutation,
service restart or subagent delegation occurred.

Boundary defects found during exact integration and fixed locally:

- Core `a8dc18638b006bdbd87dcfffa85d4d21f4cf2dea` adds the official
  `OrqellaRemembered` host global name `Remembered` to the Shell Kit
  conformance boundary allowlist (`shell-kit/conformance/boundaries.mjs`) and
  its focused boundary test. `node --test
  shell-kit/conformance/boundaries.test.mjs` passed **2 tests**.
- Dashboard `2985a1289ee2059257ea30606178057d05ccdb2d` replaces computed
  adapter-method access in `js/remembered.js` with explicit per-method
  `typeof adapter.remembered... === "function"` checks rejected by the
  official boundary lint, and updates its static consumer-contract test.
- Dashboard `6fb45b004adeda6cfc7912ddb680a0b03be2e77c` pins source Kit revision
  `a8dc186` in `tests/platform.json`, refreshes the embedded official
  attestation/package lock and docs, and keeps the worktree clean. Reviewed
  attestation hashes: `tests/platform.json`
  `0e90f3badb555d79ac4279baf9379bfbe5ad0305eb923d96d70d72bc29f2c403`,
  `tests/connect-report.json`
  `c09d80e42d8a343d78d7fe7d23c8c19581b7b4129a01b2336fb11d6e86ca1279`,
  `kit.lock.json`
  `102bd22c8b5212a5001fd95dccd55f9642f62cb2dd5a1638950ed07e41de36a4`,
  `PLATFORM_DEMULSIFICATION.md`
  `b2163c015839711c7be927b49b06d03f4fe140c4f402b24cc56250e96a25f1ad`.
  The exact clean Dashboard candidate check against Core `a8dc186` passed
  **257 tests, 0 failed, 0 skipped**, release rehearsal with Minisign 2.0.1,
  official package-boundary check and 33 browser scenarios (including
  Connect); log `/tmp/opencode/d013-dashboard-check-candidate-final.log`.

Core embeds Dashboard attestation `6fb45b0` through the existing `web`
submodule/worktree workflow. Official packaged outputs rebuilt from Core
`web` at `6fb45b0` byte-match the Dashboard candidate:

- Shell Kit `0.1.13` source-derived local archive (twice deterministic):
  compressed
  `8701ee7d523967ddae5ff53ad67cb1af1eed2d33f44839a987a8b3a4519a8ee6`,
  uncompressed tar
  `0b05d8f2c672fd827c00501f20098573fe7f0aa709d585150cd97968ed7616ea`.
  **Local source-derived unsigned Kit, not a published/signed release.**
  Published `0.1.11` baseline archive
  `3f016cd86645e1bbba3574a15779f88f12853ae1b855f8db8565fa9707f585d1`
  remains the verified Minisign-signed release; local `0.1.12` archive
  `308a7159bc8ec77d8f54af5c80b385e1720ccdd73ba6028348f3539e277eb7ea`
  is a previously reviewed local artifact, not a signed release.
- Official Dashboard `0.10.3` package: archive
  `1e7f1a86bbebcfc4e2fc15f695632d2fe31568ced582430d7db45a7e099d1a68`,
  manifest
  `3b7782611e9341da69df6ecda5b3dadc426320d1a87a9470ef537407c7ab10cc`,
  tree
  `1c71d543da75232d8fb25d7bab3a034d3af82eb4c72d50984e24e5a9917fadeb`.
- Atlas `0.1.6` with sourceKit `0.1.13` (twice deterministic): archive
  `6fa5848b499d222f866f86c6f5ffe04131df47ddcba9c81a9de2059a16f40f24`,
  manifest
  `1f503a65ab39c2569bee6f12723aa786c92687ea1764d9c4b089646e22667140`,
  tree
  `3dcf3438bdf7d89b85a6776dac1cedf4d0bdae0b0ebb020d48b2b2385aa22ece`.

Verification:

- Core shell-kit/archive/contract comparison checks passed: `node --test
  tests/shell-kit-archive.test.mjs contracts/shell/adapters.test.mjs
  contracts/shell/remembered-modules.test.mjs` **9 passed**; Kit `0.1.13`
  compare against authentic local `0.1.12` extraction passed; `bash
  tests/shell-kit-release.sh` passed with Minisign 2.0.1.
- New real Linux Desktop WebKit remembered-module journey
  (`tests/desktop-remembered-modules.sh`) passes in an isolated disposable
  bwrap/Sway/WebKit/gnome-keyring environment against the source-matched
  release daemon, rebuilt Desktop executable and official package. It drives
  the actual Dashboard UI through explicit Remember review/confirm, keyring
  storage, Home activation opening then focusing an existing native window
  without a new renewal grant, independent duplicate window/draft, duplicate
  close vs Home-close lifetime, closing every native window without revoking,
  exact Forget offline-pending (blocked revoke through an internal logging
  proxy) with real keyring credential removal and cleared live-window draft,
  and explicit Retry Forget completing to revoked/forgotten history with no
  Retry action. No host daemon, keychain, display, session bus or user data
  was touched.
- Website and Mobile canonical consumer pins are refreshed in their own local
  commits against this Core revision (uncompressed Kit tar, official Kit lock,
  official manifest, Atlas manifest and Mobile installed official archive);
  their exact clean gates and full Website Python suite are recorded in
  `/tmp/opencode/native-launch-integration-result.md`.
- D011 remains a genuine blocker: no signed public Shell Kit `0.1.13` release
  exists, and signed consumer `scripts/verify-kit.sh` CI is not bypassed or
  fabricated. Existing unchanged full native Core test count (317 passed/8
  ignored) was not rerun.

## 1 January 2027 — published-baseline direct migration and final remembered-module assertions (uncommitted)

Parent review approved the direct published-baseline migration note. Added
`docs/shell/migrations/0.1.11-to-0.1.13.md` with the exact direct comparison
digest
`56545978ee185195c78d0cb284850898fc3af0d5d52fb020126794486989845b` from
authenticated published `0.1.11` to local candidate `0.1.13` (47 contract
changes). This is a docs-only contract note; no signed Kit release/tag or
production runtime behavior changed, and D011 signed publication remains
deferred. The existing `0.1.11-to-0.1.12.md` and `0.1.12-to-0.1.13.md` notes
remain local-slice records; the direct note is required by
`shell-kit/conformance/compare.mjs` and `contracts/shell/released.sh` whenever
latest stable is published `0.1.11`.

Strengthened `tests/desktop-remembered-modules.sh` with direct final
assertions instead of relying on OCR/completion-artifact copying:

- Pending Forget metadata is asserted directly with `jq`:
  `phase == "forget_pending_revoke"`, `local_purge_complete == true`,
  `hub_revoke_complete == false`, and exact receipt/scope/action identity.
- Final metadata is asserted directly: `phase == "forgotten_revoked"`, exact
  action/device match, incremented local generation, retained `finalized`
  token matching the pending local generation and exact pending `intent.scope`,
  and absence of `intent`/`local_purge_complete`/`hub_revoke_complete`
  (the final record schema stores `finalized` rather than the pending flags).
- The real disposable daemon's authenticated `/api/v1/views/approvals` is
  queried directly for the exact pending action: present with `revoked_at:
  null` while pending, and exactly one record with a nonempty `revoked_at`
  after explicit Retry Forget completion.
- The concealed native window remains exactly the expected single window
  (`app2`) during pending, completion and final Access & devices views, and
  its live rendered text contains none of the private module DOM (`Sample
  remembered window`, `sample-ready`, `Draft forgetme`).

The full isolated Desktop UI harness passed with these assertions using the
existing ef8cc5a-built release daemon/Desktop binaries (only docs/test files
changed; runtime source unchanged). Subsequent local commits derive the
deterministic Kit archive with the direct note, refresh Dashboard
Kit lock/package attestation through the actual candidate gate, embed it in
Core, and refresh Website/Mobile pins; the final result/commands/hashes are
recorded in `/tmp/opencode/native-launch-final-integration-result.md`.

## 1 January 2027 — direct-note archive refresh and Core embed

Following source-Kit revision `3ddcf618b0334cc82856e802153f19db2edb04d0`
(direct migration note, strengthened E2E assertions and progress), the
deterministic Shell Kit `0.1.13` archive was rebuilt twice with identical bytes
and extracted for the actual published-baseline gate:

- compressed archive SHA-256
  `b43b00de64b8f79805f2075a36b866efabae8b8363ce3b2bb82ded06df8d7c54`
- uncompressed tar SHA-256
  `661deccbd70408a86387705d72439f7bf6ed2ecc9386d3c20ddc69fb03c21838`
- direct `shell-kit/conformance/compare.mjs` against authenticated published
  `0.1.11` passed with 47 changes and reviewed digest
  `56545978ee185195c78d0cb284850898fc3af0d5d52fb020126794486989845b`;
  actual `contracts/shell/released.sh` gate exercised offline with the
  Minisign-2.0.1-verified `0.1.11` fixture, tag listing/download shims and the
  new direct note also passed. The `0.1.13` archive remains an unsigned local
  candidate; D011 signed publication remains deferred and `verify-kit.sh` was
  not bypassed.

Dashboard attestation commit
`5ac70ea31e7a4afb27b7cbdf2de49537bfaf2c3b` refreshes `kit.lock.json`
(SHA-256 `f6f84b9e8e7d8c342c1387d9bb21d934be11fb878bf732f172a3c0291705f7d0`,
archive `b43b00de...`), pins source Kit `3ddcf61` in `tests/platform.json`,
and updates docs. The actual clean `scripts/check-candidate.sh` against clean
Core `3ddcf61` and clean fixture worktree
`9571c4cd7b19968eec626b5759d2c21d7be4a782` passed **257 tests, 0 failed, 0
skipped**, official package boundary check and all browser/desktop/android/ios
scenarios. Its deterministic official package hashes are: archive
`408947bac2633b920c5f013d5632f19bba93feadf2ec62bc67334912ef272d0d`,
manifest
`c110001b7c959ef286c14ff2cea6726397a88ad03bf01454d9dfeaf0d797c008`,
tree `1c71d543da75232d8fb25d7bab3a034d3af82eb4c72d50984e24e5a9917fadeb`;
rebuilding from Core `web` at `5ac70ea` byte-matches Dashboard's candidate.
The `0.1.13` package tree/runtime files remain unchanged; only the attestation
manifest revision/lock changed.

This Core integration commit embeds Dashboard `5ac70ea` via the existing
`web` submodule. No production runtime source changed in this refresh batch
(direct note, test script, docs and attestations/pins only); final binaries
are rebuilt from this commit and the strengthened isolated Desktop harness is
rerun. Website/Mobile canonical pins are refreshed in following local commits
against this Core commit; exact final flags, hashes and gate logs are saved in
`/tmp/opencode/native-launch-final-integration-result.md`.
