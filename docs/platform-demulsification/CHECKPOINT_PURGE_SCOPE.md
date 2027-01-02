# Checkpoint purge scope and two-phase connection-owner fencing

**Status:** Core Kit `recovery-store` v3, Core Kit checkpoint/Surface Host
managers, Core HTTP scoped `purgeScope` metadata, and the Website
coordinator/build slice are implemented and parent accepted. Parent independently
ran all **39** scoped plus real-daemon recovery tests with a source-match daemon
successfully and accepted the Website slice after independent suite/source
review: corrected full Website suite **139 passed, zero skips/todos**, 31-case
device/owner suite and **61** Python tests passed. Standalone destination hosting
and deployment remain open. Astra-approved corrections are applied throughout.
Implemented in these batches:
`shell-kit/recovery-store.js`/`.d.ts`, `shell-kit/checkpoints.js`/`.d.ts`,
`surface-host/recovery.js`, focused `recovery-store.test.mjs`,
`checkpoints.test.mjs` and `recovery-scope.test.mjs`. Core HTTP approval
metadata is implemented by the parallel Core HTTP agent (including the
kind-specific board identifier rule). Website coordinator/build changes are
owned and accepted separately and pinned to the exact recovery-store digest
`344dd2c63d4f3e06a3c1d6e37261a5a3c4f21d71cdde20cc9235e311716ae663`.
**Applies to:** Core Shell Kit checkpoint storage/Surface Host and Website
`connection-host` trusted-owner coordination.
**Settled inputs:** D003–D006 and the prior Website checkpoint blocker review.

This document resolves the contract mismatch between Core Kit's existing
device-local checkpoint store and Website's browser-owned remembered approvals.
It deliberately does not introduce destination hosting, a second checkpoint
store, default-production origins, deployment/signing work, or a new authority
model.

## 1. Boundary and ownership

- The dedicated trusted connection origin is the **only** origin that owns the
  checkpoint IndexedDB store and remembered-device/approval metadata.
- Isolated module/app work origins never open that store. They continue to use
  their assigned broker/document transport and receive only non-secret
  `owner`/`binding`/`purgeScope` comparison metadata through Core's existing
  scoped view channel.
- Core Kit's `shell-kit/recovery-store.js` remains the single authoritative
  storage implementation. Website does **not** duplicate its schema or write
  IndexedDB directly. The connection build copies the exact pinned Core asset
  and both connection-side code and trusted host documents import that same
  module.
- `purgeScope` is local storage fencing metadata, not an authorization
  credential. It never substitutes for fresh transport/identity verification,
  approval credentials, receipts, or module grants.
- Ordinary expiry, renewal, close, page suspension, history restore, and
  duplicate views never purge or fence checkpoints.
- Explicit discard is the existing **slot-only** `remove(predicate)` behavior:
  it deletes one slot and never creates a permanent approval-wide purge/fence.
  Only explicit Forget, observed owner revocation, explicit sign-out, and
  explicit whole-browser Forget retire/fence whole approval scopes or the
  origin generation.

## 2. Actual current implementation

### Core checkpoint storage and callers

- `shell-kit/recovery-store.js`
  - Baseline version 2 held `views` (keyPath `id`) and `epochs` (keyPath `id`)
    with restoration keys `JSON.stringify([owner, binding || null])`.
  - Baseline `put(record, previous, expectedEpoch)` checked only the combined
    owner/binding stamp and capacity `128 records / 8 MiB`, with no eviction.
  - Baseline `invalidate({ owner, binding? })` bumps the owner or owner+binding
    epoch and deletes all rows matching that owner and optional binding.
  - `remove(predicate)` remains slot-only and deletes rows without advancing
    any epoch or creating a purge fence.
  - The implemented v3 slice is described in section 4.
- `shell-kit/checkpoints.js`
  - `createCheckpoints({ verify, namespace, notify })` opens slots after
    verification, stores `owner`, `binding`, `destination` (namespace), schema,
    version, state, dirty flag and view root.
  - `clearOwner()` and `clearCheckpoints(owner)` call `invalidate({ owner })`
    and broadcast an owner-wide purge.
  - `close()` preserves checkpoints; ordinary expiry/close does not purge.
- `surface-host/recovery.js`
  - Verifies `owner`/`binding` through `/api/v1/views/module/recovery`.
  - Tracks per-document records, coalesces writes against the captured epoch,
    purges on access change/unavailable card/withdrawal, and broadcasts purge
    notifications on `orqella-view-recovery-v1`.
- Core's recorded checkpoint identity bindings are module/installation scoped:
  `binding = digest(["orqella.view-recovery.installation.v1", owner, machine,
  module, recovery_id])`. A board card and a standalone module approval can
  therefore share the same `owner/binding` even though they are different
  remembered destinations.

### Core approval and scoped-page lifecycle

- `src/approvals.rs`
  - Durable approval file `scoped-approvals-v1.json` stores:
    `Receipt { installation, id, generation, action }`, `Scope { owner, target,
    resource }`, label, timestamps and revocation time.
  - `receipt.id` and `receipt.generation` are random UUIDs created on first
    successful `remember`; `receipt.action` is the trusted owner's stable
    reconciliation key. A fresh explicit approval gets a fresh receipt.
  - `Resource` is `Module { id, approval }`, `App { mount, binding }`, or
    `Board { id, epoch, cards[] }`.
  - Revocation persists `revoked_at` and retires live leases; it does not
    expose storage purge metadata to clients.
- `src/http/app_access/remembered.rs`
  - Review/commit/renew/list/revoke endpoints manage the durable approval.
  - Renewal reconstructs a scoped `AccessLease` and returns a short-lived page
    grant. Home/renewal cookie jars are separate.
- `src/http/app_access/pages.rs`
  - Scoped output pages (`renewed_local`) create `AccessLease::Scoped` carrying
    the same `ApprovalLease` (and therefore the same receipt/scope) for every
    card/slot of that approval.
  - `/api/v1/views/recovery` currently returns only `{ owner }` for both Home
    and scoped pages.
  - `/api/v1/views/module/recovery` returns `{ owner, binding }` only after the
    caller's exact authorized module/card, instance, grants and installation
    are revalidated.
- `src/http/app_access/pages/board/remembered.rs`
  - A remembered board creates one `AccessLease::Scoped` and clones it for all
    card pages. All board cards therefore share one approval instance/receipt,
    although each card has its own module `binding` and checkpoint slot.
- Native/full-Home flows use `AccessLease::Session`/direct Home sessions and
  existing `clearOwner`, `invalidate({ owner })`, and sign-out behavior; they
  have no remembered approval instance.

### Website connection owner

- `connection-host/device-store.js` owns remembered device `current`
  (`epoch`, `node`) in IndexedDB `orqella-browser-device-v1`, plus whole-browser
  `forgetDevice()`.
- `connection-host/approval-store.js` owns approvals beside the device record
  in the same database object store:
  - Active record: `action, hub, destination, label, credential, receipt,
    createdAt`.
  - Tombstone: `{ action, forgotten: true }`; no credential is kept.
  - `forget(action)` replaces the record with the simple tombstone.
- `connection-host/approval-owner.js` owns explicit review/commit/reconcile/
  renew/openView/forget, immediately retires views and operation controllers,
  and invokes `store.forget(action)`.
- `connection-host/device.js`, `connection-worker.js`, `approvals-ui.js` expose
  lifecycle, RPC and the owner UI. Worker messages never expose credentials or
  checkpoint payloads.
- `connection-host/document-channel.js` / `document-transport.js` own document
  ports, renewal generations, pull/socket flow control and close/lease
  retirement. Closing or suspending a port preserves checkpoints.
- `scripts/build_connection.py` currently copies only Website connection-host
  files plus Gateway WASM vendor files; it does not include Core Kit's
  checkpoint module. The isolated `connection-host/` preview is excluded from
  public website builds.

### Why the existing contract is insufficient

1. Core `invalidate({ owner, binding })` cannot target one approval/destination:
   omitting `binding` clears all of the owner's drafts; supplying `binding`
   clears/fences unrelated module or board destinations sharing that module
   installation binding.
2. `remove(predicate)` does not advance an epoch, so a suspended writer that
   missed BroadcastChannel can republish deleted state.
3. Website approval records carry the Core receipt but Core recovery endpoints
   expose no approval-linked purge scope, and legacy rows have no approval
   metadata at all.
4. Cross-database writes need a durable Website intent/tombstone plus a durable
   Core store fence, with recovery after failure at every boundary.

## 3. Versioned `purgeScope` identity

### Descriptor

Add an optional, strictly validated, versioned descriptor to checkpoint rows
and purge tombstones:

```text
PurgeScope {
  version: 1,
  installation: <approval store installation UUID>,
  approval: <approval receipt.id UUID>,
  generation: <approval receipt.generation UUID>,
  device: <owner.device UUID>,
  destination: { kind: "module" | "app" | "board", id: <validated id> }
}
```

Rules:

- All UUID fields are canonical non-nil UUID strings. Destination validation
  uses the existing resource rules:
  - `module`/`app`: `src/approvals.rs` / `util::validate_module_id`
    (ASCII alphanumeric first, then `[A-Za-z0-9._-]`, 1–96 chars);
  - `board`: the actual dashboard validation in `src/http/dashboards.rs`
    (`validate_dashboards`): non-empty, not `.` or `..`, at most 80 chars, and
    every character ASCII alphanumeric or `-`, `_`, `.` (leading punctuation is
    valid).
- A canonical storage key is the ordered tuple of these exact validated values
  (for example `JSON.stringify(["orqella-purge-scope-v1", installation,
  approval, generation, device, kind, id])`). No new cryptographic construction
  is introduced; `approval` and `generation` are the existing Core-issued
  random UUIDs, and the epoch token uses the existing `crypto.randomUUID()`
  pattern.
- `purgeScope` is intentionally **separate** from restoration `owner`/`binding`.
  `owner/binding` continues to prove restoration identity/installation access;
  `purgeScope` identifies the remembered approval instance whose drafts may be
  purged or fenced.
- The descriptor is non-secret and carries no credential, payload, private path,
  handoff or failure detail.

### Core-issued vs trusted-owner generated

The scope must be **derived from Core's authoritative approval receipt and
scope**, not generated independently by the trusted connection owner:

- Core already creates `receipt.id`, `receipt.generation`, `receipt.installation`
  and stores `owner.device`, `scope.resource` and destination in durable
  approvals. The scoped page lease carries that exact approval, including
  cloned board card pages.
- Core can construct and return the exact descriptor from the verified
  `AccessLease::Scoped` on `/api/v1/views/recovery` and
  `/api/v1/views/module/recovery`. The trusted owner can construct the same
  descriptor from its confirmed `record.receipt`, `store.device`, hub
  installation and destination when starting Forget, without any new server
  field or authority expansion.
- A new explicit approval produces a new `receipt.id`/generation and thus a
  fresh scope. Renewal, restart, duplicate documents and board cards reuse the
  same approval scope.
- An independently generated owner scope would require carrying a new field
  through review/commit/receipt/list/reconcile and validating it at every
  boundary. Deriving from the existing receipt is smaller, avoids a second
  identity lifecycle, and keeps full-Home/native callers unchanged.

### Module, board, and app sharing

- A standalone module approval gets its own scope. A board approval has one
  board destination scope shared by every card page, regardless of how many
  module bindings the cards use. Forgetting the board purges all its scoped
  card checkpoints; forgetting the standalone module does not delete board
  checkpoints even when the same module installation/binding is involved.
- A scope may still contain multiple restoration `owner/binding` pairs (for
  example remote/migration ancestry or multiple card modules). Scope purge
  selects only rows carrying the exact scope key.
- App approvals receive a scope fence as well so future trusted-host checkpoints
  for that approval cannot survive Forget; app-owned storage/cookies on its
  separate work origin remain the application's responsibility and are never
  touched by Core checkpoint purge.

## 4. Core Kit authoritative store contract v3

### Database migration v2 → v3

`openRecoveryStore()` moves IndexedDB `orqella-view-recovery-v1` from version 2
to version 3 with an additive upgrade:

- Keep existing `views` and `epochs` object stores and every row unchanged.
- Add a `purges` object store keyed by canonical purge-store id (`id`).
- Add one origin generation record (for trusted-origin whole-browser Forget) in
  `purges` or a dedicated `meta` key within the same transaction.
- Existing rows without `purgeScope` remain legacy/unscoped records; they are
  not rewritten, guessed, deleted, or converted during upgrade.

### Purge tombstone records

```text
PurgeRecord {
  version: 1,
  id: canonical scope key or "origin",
  scope: PurgeScope | null,   // null for origin
  epoch: UUID,
  state: "pending" | "cleared",
  updated: ISO timestamp or epoch millis
}
```

- Scope purge records are permanent and are **never discarded by origin purge
  in this slice**. `pending` means fence recorded but row deletion not yet
  confirmed; `cleared` means rows were durably deleted and new writes for the
  scope remain permanently forbidden even if a caller later obtains a fresh
  origin token. Garbage collection of revoked scopes requires a proven
  authority lifecycle and is deferred.
- Origin records carry `version: 1`, `id: "origin"`, `scope: null`, an `epoch`
  UUID, `state: "pending" | "cleared"`, a monotonic `generation` and `updated`.
  `beginOriginPurge()` rotates the epoch and increments generation when starting
  a new pending purge, and returns the existing pending record unchanged on
  retry. `purgeOrigin()` deletes all `views` rows (including legacy unscoped
  rows) and marks origin `cleared`, while preserving every scope tombstone.
- Purge tombstones are bounded by their small fixed metadata. Capacity failure
  must never evict an existing checkpoint or tombstone; inability to durably
  write a fence/purge leaves the operation failed/pending.

### Epoch token and stale-writer checks

Extend the store API without breaking native/full-Home callers:

```text
epoch(owner, binding?, purgeScope?): Promise<stamp>
put(record, previous?, expectedEpoch?): Promise<void>
```

- Every token is versioned internally (`orqella-view-recovery-epoch-v2`) and
  includes:
  1. the existing restoration owner/binding epoch values,
  2. the current origin epoch, state and generation,
  3. when `purgeScope` is present, the canonical scope key plus fence
     state/epoch (or `none`/`null` when no fence exists yet).
- Public `epoch()` **rejects while the origin record state is `pending`**; a
  returned token therefore denotes a usable generation. Fresh checkpoint
  managers and Surface Host consumers call `epoch()` before listing/restoring,
  so a pre-existing or in-progress origin purge cannot expose payload. The
  internal stamp used by `put()` still checks pending origin state itself
  transactionally; callers never parse the opaque token.
- Existing callers keep using `epoch()`/`put()` as opaque tokens; the token
  shape migration is internal. Old v2-shaped tokens captured by a suspended
  writer are rejected.
- `put` runs in one readwrite transaction over `views`, `epochs`, `purges`:
  - requires exact owner, binding and `purgeScope` equality (including scoped
    versus unscoped) before `previous` retirement; a previous id from another
    owner/binding/scope cannot delete an unrelated row;
  - rejects overwriting an existing `record.id` owned by a different
    owner/binding/scope instead of silently replacing it;
  - validates any supplied `purgeScope` property/argument strictly; a
    malformed supplied `purgeScope` (including `null`, missing/extra fields,
    wrong version, bad UUID or invalid destination) is rejected and **never**
    downgraded to a legacy write;
  - rejects if the origin fence is pending;
  - rejects if an origin generation has advanced and no expected token was
    supplied (no missing-token fallback bypass), and rejects any supplied
    expected token that does not match the full transactional origin/scope/
    owner/binding stamp;
  - rejects if a scope purge record exists in either `pending` or `cleared`
    state;
  - requires a valid scoped expected token for records carrying `purgeScope`
    (missing/malformed/legacy tokens are rejected for new remembered writes);
  - still enforces owner/binding epoch equality, schema and capacity rules and
    `previous` replacement rules;
  - records without `purgeScope` keep current owner/binding behavior for
    native/full-Home/legacy callers before an origin generation advance.
- An unscoped/legacy writer that captured an epoch before origin purge has the
  old origin generation/epoch and fails after origin purge just like a scoped
  writer. A suspended writer that missed BroadcastChannel sees the same
  transactional fence and cannot recreate a row or overwrite the tombstone.
- `invalidate({ owner, binding? })` keeps its existing owner/owner+binding
  deletion and epoch semantics for Home/native sign-out: it deletes all rows
  matching that owner and optional binding, including rows that carry a
  `purgeScope`, and bumps the owner/binding epoch. It is not a scoped purge and
  does not remove or alter scope purge tombstones.

### Durable fence and idempotent purge API

Extend `recovery-store.js` / `recovery-store.d.ts` with:

```text
beginPurge(scope): Promise<{ state: "pending" | "cleared", scope }>
purgeScope(scope): Promise<{ state: "cleared", scope, unscopedRetained }>
purgeStatus(scope): Promise<"none" | "pending" | "cleared">
beginOriginPurge(): Promise<{ state: "pending", token: UUID }>
purgeOrigin(token?: UUID): Promise<{ state: "cleared", token: UUID }>
```

Transaction rules:

1. **`beginPurge(scope)` — durable fence only.**
   In one readwrite transaction on `purges`:
   - Validate `scope`.
   - If no record exists, insert
     `{ version: 1, id, scope, epoch: crypto.randomUUID(), state: "pending" }`.
   - If existing `pending`, return it unchanged (idempotent).
   - If existing `cleared`, return it unchanged; do not allow reuse.
   This transaction commits even if later deletion fails, so stale writers are
   fenced immediately.
2. **`purgeScope(scope)` — fence, then delete, then confirm.**
   - Call the `beginPurge` transaction first (or verify/insert the same fence
     inside a separate transaction).
   - In a second readwrite transaction over `views` and `purges`, delete every
     row whose canonical `purgeScope` equals `scope` across all
     owners and bindings (one approval scope may own multiple card/module
     bindings), then set the purge record to `state: "cleared"` (keeping its
     epoch and exact scope metadata). It never touches rows of another scope or
     unscoped legacy rows.
   - If the deletion transaction aborts/fails, the durable `pending` record
     remains. A later idempotent retry repeats only the delete/confirm phase.
   - Calling it on `cleared` repeats idempotent verification and returns
     `cleared`; no rows can have been added because `put` rejects fenced scopes.
3. **`beginOriginPurge()` / `purgeOrigin(token?)`** use the same
   two-transaction pattern with an explicit immutable operation token:
   - `beginOriginPurge()` returns `{ state: "pending", token }` where `token`
     is the origin operation epoch UUID. While an operation is pending,
     repeated `beginOriginPurge()` calls return the same token without
     rotating; a new explicit call after `cleared` rotates the epoch, increments
     generation once, and starts a new operation.
   - `purgeOrigin(token)` verifies the exact current origin epoch. Matching
     pending deletes all `views` rows (including legacy unscoped rows) and
     marks origin `cleared`, retaining every scope purge tombstone. Matching
     already-cleared returns success without deleting newer rows written after
     completion. A stale/malformed token rejects without advancing the
     generation, mutating state, or deleting rows from a later operation.
   - Omitting `token` starts or joins a new explicit operation via
     `beginOriginPurge()`; Website must persist the returned token and pass it
     on retries so recovery never starts a second destructive operation.
   - A new view opened after completion reads the new origin generation and
     needs its new expected token; an old suspended writer still has the
     previous token and fails. A new caller attempting a previously revoked
     scope with the new origin token still fails on the permanent scope
     tombstone.
4. **Unscoped legacy reporting.** `purgeScope(scope)` never guesses legacy
   ownership and never deletes unscoped rows. It returns `unscopedRetained` as
   a factual count of unscoped legacy rows remaining after the exact scope rows
   are cleared. The store reports `state: "cleared"` for the exact scope even
   when arbitrary unrelated legacy rows exist; the coordinator decides whether
   reconciliation is required based on known legacy provenance (for example a
   pre-upgrade approval record) rather than globally blocking every new scoped
   approval. No false cleared claim is made for known legacy provenance and no
   legacy row is guessed or deleted.

### Core Kit/manager integration (implemented)

- `shell-kit/checkpoints.js` accepts optional verified `purgeScope` from
  `verify(key)` and an explicit `requirePurgeScope: true` remembered-mode
  option. With the option set, missing or malformed scope fails closed before
  opening/restoring and preserves all rows; a malformed scope supplied without
  the option is also rejected rather than downgraded. Native/full-Home callers
  omit the option and keep current owner/binding-only slots.
- All scoped epoch calls, records and `put` calls include the exact scope.
  `open()` checks `purgeStatus(scope)==="none"` and compares the epoch before
  and after the asynchronous read/verify before releasing restore state.
  `savedRows()` revalidates identity/scope/fence/epoch before listing and again
  before returning saved metadata; `restore(id)` checks the exact scope/fence/
  epoch again immediately before invoking the application restore callback, so
  pending or cleared fenced rows are never exposed/imported.
- Scoped records/filters require exact `purgeScope` equality (including scoped
  vs unscoped separation). Duplicate views remain independent. Slot `discard`
  remains slot-only and does not fence the approval. Ordinary close/reload/
  expiry preserves scoped rows.
- New purge broadcasts `{type:"purge", purgeScope}` retire only slots whose
  exact scope matches across cards/bindings; legacy `{type:"purge", owner,
  binding?}` broadcasts retain owner/binding behavior. `clearCheckpointScope`
  and manager `clearScope` use the authoritative `store.purgeScope` fence/delete
  wrapper and only broadcast/retire after durable completion; missed broadcasts
  still fail on the transactional `put` fence.
- `surface-host/recovery.js` reads optional `purgeScope` from
  `/api/v1/views/recovery` and `/api/v1/views/module/recovery`, validates exact
  shape/mismatch and fails closed preserving rows on malformed or missing
  remembered scope. `createRecovery` has an explicit `requirePurgeScope` option
  for remembered host callers: when set, a principal response missing scope
  rejects before later inference; default false preserves Home/native legacy
  behavior. It uses the returned scope directly with no guessed reconstruction,
  includes it in records/epoch calls, checks scope/origin epoch and purge status
  before restoring or exposing saved metadata/members, captures a stable
  owner/origin/scope epoch token around `saved()` list and `members()` network
  verification, and purges exact scope on scoped revocation/terminal
  withdrawal; legacy Home/native paths retain owner/binding behavior.
- `unavailable` semantics were verified in `shell-kit/surfaces.js`: only
  `unavailable` carrying a terminal `withdrawal` reason (removed/denied) may
  fence/purge a scoped approval. Transient unavailability and single-card
  failures now stop/revoke only the document and preserve drafts; paused,
  resumed, expiry, offline and ordinary close paths never purge.

## 5. Core HTTP approval metadata contract

- In `src/http/app_access/pages.rs`:
  - For `AccessLease::Scoped { approval, .. }`, `/api/v1/views/recovery` adds
    the exact `purgeScope` constructed server-side from
    `approval.receipt`, `approval.scope().owner.device`,
    `approval.scope().resource` (destination kind/id), the hub installation and
    destination. For Home/session leases it omits `purgeScope` as before.
  - `/api/v1/views/module/recovery` returns the same `purgeScope` alongside
    `owner/binding` for scoped callers, only after the existing exact module/
    card instance, grants, installation and lease validation. Home sessions
    continue returning `owner/binding` only.
  - Scoped response metadata is constructed from the live verified lease;
    request bodies/bookmarks cannot supply or switch it. No new endpoint or
    authority is added.
- `src/approvals.rs` needs no new public field if the descriptor is derived
  deterministically from the existing receipt, device, destination and owner
  scope. If a stored optional `purge_scope` is preferred in a later
  implementation, it must be validated/bounded and still never be accepted from
  an HTTP request; the deterministic descriptor is the smallest integration.
- Review/commit/renew payload shapes remain compatible. Existing Home/native
  callers and existing approval receipts remain valid.

## 6. Website trusted-owner two-phase flow

### Approval-store schema v2 (content preserving)

Upgrade the approval-store data validation to version 2 while reading existing
version 1 data without silent deletion:

- Existing active records and `{ action, forgotten: true }` tombstones remain
  valid and are preserved.
- New pending-forget tombstone (no credential retained):

```text
ForgetTombstone {
  version: 2,
  action: UUID,
  forgotten: true,
  purge: {
    scope: PurgeScope,
    state: "pending"
  },
  // minimal non-secret presentation metadata only if needed by the list UI
  label?, hub?, destination, createdAt?
}
```

`credential` is removed in the same transaction that writes the pending
tombstone. The old `{ action, forgotten: true }` final fence remains after
completion so late commit/reconcile responses cannot restore authority.

- `confirm`, `read`, `renew`, `openView`, and `reconcile` treat `pending` and
  final tombstones as unavailable. `list()` includes pending tombstones with a
  retryable phase (e.g. `forget-pending`) but never exposes credentials.
- For an unconfirmed approval with no receipt/scope, no checkpoint can have
  been opened; Forget may write the final tombstone directly. For a confirmed
  remembered approval, the scope is computed from the stored receipt + device +
  destination/hub installation and written into the pending tombstone before
  any checkpoint purge call.

### Orchestration and crash recovery

`approval-owner.js` (with Core recovery-store's authoritative module injected/
imported on the trusted origin) owns:

1. **Retire immediately:** existing `retire(action)` aborts in-flight
   operations, closes every matching document/view port, and rejects new
   renew/openView work. No further private I/O or writes may start.
2. **Durable intent:** approval-store transaction marks the action
   `forget-pending` with exact `purgeScope` metadata and removes the credential.
   This is the Website-side tombstone.
3. **Durable Core fence:** `store.beginPurge(scope)` (through Core Kit's
   pinned module) writes the Core pending fence transaction.
4. **Durable purge:** `store.purgeScope(scope)` deletes only matching scoped
   checkpoints and marks `cleared`. If this fails, the Core pending fence
   remains and the Website tombstone remains retryable.
5. **Finalize metadata:** only after Core reports `cleared` and, for legacy
   approval records, reconciliation is resolved/no longer pending, the
   approval-store transaction replaces the pending tombstone with the final
   forgotten fence (or removes pending purge metadata). Only then may the UI/
   worker report Forget success.

Crash/failure recovery:

- Crash before step 2: approval is still active; normal Forget retry works.
- Crash after step 2 before Core purge: reopen/list sees `forget-pending`;
  retrying starts at step 3. Views stay unavailable; no credential exists to
  renew.
- Core `beginPurge` succeeds but `purgeScope` delete fails/aborts: Core pending
  fence rejects stale writers; Website stays `forget-pending` and retries
  purge idempotently.
- Crash after Core `cleared` before Website finalize: reopen sees pending
  tombstone, calls `purgeScope` again (returns cleared idempotently), then
  finalizes metadata.
- Website finalize transaction fails: pending tombstone remains; retry is
  idempotent and no success is reported early.
- Late commit response / `confirm` after pending forget cannot restore the
  record. Late `reconcile` sees the tombstone and fails closed.
- Observed remote revocation in `approval-owner.reconcile` follows the same
  retire → tombstone → Core purge → finalize path instead of calling direct
  `store.forget`. It returns a revoked/pending result until durable completion
  and the UI exposes retry.
- Review cancellation (`approvals-ui` cancel) is an unconfirmed pending record
  with no receipt/scope; existing direct forget behavior remains.

### Whole-browser Forget / Disconnect

`device.js` + `device-store.js` coordinate whole-browser Forget separately:

- Stop the runtime and close all approval views/owners before storage work.
- Persist a durable device-side `forget-pending` marker (retaining only the
  non-secret retry state needed to resume; network credentials are removed
  from active use immediately and the worker refuses automatic reconnect).
- Complete all outstanding approval purges (or origin purge for explicit
  whole-browser Forget), call Core `beginOriginPurge`/`purgeOrigin` to fence
  and delete every checkpoint on the trusted origin including legacy unscoped
  rows, then finalize deletion of approval/device metadata and clear the
  pending marker in one device transaction.
- Crash/failure between device metadata and Core checkpoint DB leaves the
  marker; cold reopen shows a retryable Forget-pending state and never
  auto-connects or reports success early. Origin purge idempotent retry
  completes safely.
- Temporary enrollment and ordinary document close do not create purge
  fences. App-owned cookies/storage remain outside this flow.

### UI and worker results

- `connection-worker.js` approval RPC returns a retryable result (e.g.
  `{ action, phase: "forgotten" }` only after completion; otherwise a
  `forget-pending` result/error with a retry path) rather than always mapping
  all errors to generic failure.
- `approvals-ui.js` renders pending tombstones with a visible "Forget pending"
  state and a "Retry Forget" action, suppresses normal Check status/open
  actions for that row, and displays the success message only after worker
  finalization. Failed retries preserve the pending row and error status.
- `device.js`/UI shows the existing whole-browser Forget pending/error retry
  state. No credential, checkpoint payload, path or submission data appears in
  messages, URLs or history.
- `document-channel.js`/`document-transport.js` require no checkpoint wire
  protocol: worker retirement closes affected ports; Core recovery metadata
  travels on the existing authenticated scoped request path. Ordinary
  close/lease expiry/renewal failure still preserves checkpoints.

## 7. Preservation migration

- Core IndexedDB v2→v3 is additive: all existing `views` rows remain exactly
  recoverable. Rows without `purgeScope` are explicitly legacy/unscoped.
- Embedded Dashboard same-origin compatibility is resolved in this integration:
  Core `web/` points to Dashboard `cb938e8` (following `549476d`), which aligned
  its vendored Kit runtime and `kit.lock.json` together from Core's exact local
  `0.1.11` archive, including `checkpoints.js` and `recovery-store.js`
  (`344dd2c63d4f3e06a3c1d6e37261a5a3c4f21d71cdde20cc9235e311716ae663`). Core
  packaging fix `5c96051` excludes generated caches/junk during archive staging
  with a deterministic regression test; the clean archive is compressed
  `a8d1d5154bad43d4cde2d2a45d4a735a3fa7d2e72c721fef874a2bb3545f455d`
  (uncompressed `202e8987d109351c5dd97972938fc798a25cbd484e34137fdc9e0d7f67d13e32`).
  Dashboard's browser regressions preserve a v2 Build draft through a
  same-origin Surface Host v3 upgrade, restore and save it in rendered Build,
  and preserve drafts in both Dashboard-first/Surface-Host-first orders; **238
  Dashboard tests** passed with zero skips/todos. This is a verified local
  milestone alignment, not a signed public Kit release; the verification gate
  is unchanged and the public release remains separately user-authorized.
- Website approval-store v1 data is preserved; existing active/tombstone
  records are readable. Existing remembered approvals with receipts can derive
  a new scope for future writes, but their pre-existing cookie/checkpoint rows
  have no approval linkage.
- No owner, principal, approval or destination scope is guessed for legacy
  rows. `purgeScope` only deletes rows carrying the exact `purgeScope` tuple.
  Legacy unscoped rows stay recoverable through existing Home/native/Saved
  drafts paths and are never removed by an exact-scope purge. Explicit
  owner/owner+binding invalidation retains its existing owner-wide deletion
  semantics, and an explicit whole-browser origin purge deletes all views
  after fencing the origin generation.
- Website marks pre-upgrade remembered approval records as legacy provenance
  for checkpoint reconciliation. The Core store only returns factual
  `unscopedRetained` counts/state; it does not decide provenance. For a Forget
  on an approval with known legacy provenance, the Website coordinator keeps
  its tombstone `forget-pending` when unscoped rows remain and exposes
  retry/reconciliation; it does not claim clear. New approvals with no legacy
  provenance are not blocked merely because unrelated legacy rows exist on the
  origin. Resolution requires an explicit trusted-host action with verified
  owner/binding (for example the existing Saved drafts discard/clear path) or
  a later deliberately designed reconciliation UI; no silent eviction.
- New approvals after migration use fresh scopes and can complete Forget
  without legacy ambiguity. New explicit approval after Forget/revocation gets
  a new receipt/scope; old scope tombstones remain permanently unwritable.
- Native/full-Home explicit sign-out/clear behavior remains valid: existing
  owner/binding invalidation clears those records and fences stale writes;
  ordinary expiry/close/renewal preserves all scopes.

## 8. Tests and evidence required

### Core recovery-store / Kit tests

- v2→v3 migration preserves rows, states, histories and legacy restoration;
  new schema store opens without eviction or rewriting content.
- Exact scoped `epoch`/`put` requires valid `purgeScope`; malformed/unknown
  versions/fields rejected.
- `beginPurge` durable reopen: pending record survives close/reopen; `put`
  rejects from another warm writer and a writer that missed broadcast;
  `purgeScope` idempotent retry after injected delete/transaction failure;
  `cleared` remains permanently non-writable.
- Scope isolation: same owner/binding/destination namespace with two approval
  scopes; forgetting one leaves other row + writer valid; module vs board
  same-module binding survives; other owner/destination survives; legacy
  unscoped row survives exact-scope purge and reports reconciliation.
- New approval/fresh scope writable after old scope cleared; owner-wide
  `invalidate` still clears owner rows and rejects unscoped/scoped stale
  writers as before; origin purge fences all writers, rotates generation and
  leaves new writes possible only after completion.
- Ordinary reload/close/suspension/renewal/permission refresh preserves
  scoped rows and epoch; no purge record created by ordinary lifecycle.
- Parent independent verification: all **39** scoped and real-daemon recovery
  tests passed with a source-match daemon. Core validation: `cargo fmt --all
  --check`, strict workspace Clippy, `cargo test --workspace` (**555 passed, 2
  existing ignored, 0 failed**), `git diff --check`, and boundary/declaration
  plus contract checks (**23 passed**).
- Implemented slice evidence: `shell-kit/conformance/recovery-store.test.mjs`
  passed **8** real Chromium IndexedDB cases; `checkpoints.test.mjs` passed
  **7** cases (legacy 3 + remembered required-scope isolation/malformed fail
  closed + scoped duplicate/fence before saved/restore/stale writer + origin
  fence epoch invalidation + fresh manager pending-origin rejection/resume/old
  token rejection); `recovery-scope.test.mjs` passed **5** Surface Host cases
  (scope propagation, fence/stale writer/unrelated survival/pending exposure
  block; malformed/missing scope fail closed with requirePurgeScope principal
  rejection and Home default; transient unavailable retention vs terminal
  withdrawal fence; saved/members stable epoch recheck across pending
  list/network awaits; fresh Surface Host pending-origin rejection/resume/old
  token rejection). Combined scoped check suite: **20 passed, 0
  failed/skipped**. Source-match release build then real-daemon
  `recovery-host.test.mjs` (**10**) + `surface-host.test.mjs` (**9**) passed
  **19 passed, 0 failed/skipped**; `boundaries.test.mjs` **2 passed**. Logs:
  `/tmp/opencode/integration/recovery-scope-{build,suites,real-daemon,boundaries}.log`.

### Core approval metadata tests

- Scoped module and board recovery endpoints return exact `purgeScope` derived
  from the same `AccessLease::Scoped`/receipt; board cards share one scope and
  their bindings remain distinct; Home/native responses remain unchanged
  without `purgeScope`.
- Forged body/bookmark values cannot choose a scope; revoked/expired/mismatched
  identity still fails before metadata is returned; receipt/installation/device
  fields match durable approval and survive daemon restart; fresh explicit
  approval gets a different scope.
- **HTTP identifier alignment (implemented by the parallel Core HTTP agent):**
  `src/http/app_access/pages.rs` now has `valid_board_destination` matching
  `src/http/dashboards.rs::validate_dashboards`: non-empty, not `.`/`..`,
  `id.chars().count() <= 80`, all chars ASCII alphanumeric or `-`, `_`, `.`;
  module/app continue using `util::validate_module_id`. This was not edited in
  this batch.

### Website browser/owner tests (real IDB Chromium harness)

- Approval-store v1→v2 preservation, pending tombstone hides/removes credential,
  late confirm/reconcile cannot restore.
- Real two-phase Forget with Core `recovery-store.js` pinned asset: failure at
  each DB transaction boundary + reopen retry converges; success reported only
  after Core cleared and Website finalized; pending UI/worker result and retry.
- Suspended stale document writer after Forget/revocation rejected; unrelated
  approval checkpoint survives; module/board scope isolation; new approval
  fresh scope writes; ordinary expiry/renewal/close/suspension retains drafts;
  observed revocation uses purge path; whole-browser Forget pending/retry,
  concurrent same-device callers, separate device instances, stale finalization
  guards and failed Forget-initiation UI retry.
- Build test pins Core asset byte digest
  `344dd2c63d4f3e06a3c1d6e37261a5a3c4f21d71cdde20cc9235e311716ae663` in
  connection output/offline inventory and rejects missing or modified module;
  tests import exact pinned asset.
- Parent acceptance: full Website suite **139 passed, zero skips/todos**, Python
  **61 passed**, 31-case device/owner suite passed; the corrected scoped-renewal
  fixture asserts destination-scoped module/card recovery comparisons survive
  daemon restart.

## 9. Implementation ownership split and sequencing

### Stream A — Core checkpoint store + Kit/host

Files: `shell-kit/recovery-store.js`/`.d.ts`,
`shell-kit/checkpoints.js`/`.d.ts`, `surface-host/recovery.js` (**implemented
in these batches**); focused tests `recovery-store.test.mjs` (**8 passing**),
`checkpoints.test.mjs` (**7 passing**), `recovery-scope.test.mjs`
(**5 passing**), real-daemon `recovery-host.test.mjs` (**10**) and
`surface-host.test.mjs` (**9**) plus `boundaries.test.mjs` (**2 passing**;
source-match release build). Website coordinator/build is implemented and
accepted separately.

### Stream B — Core approval metadata + tests

Files: `src/approvals.rs` (only if receipt/scope helper needed),
`src/http/app_access/pages.rs`, `src/http/app_access/remembered/*` tests as
needed. Implements server-constructed scoped `purgeScope` responses and
authorization/lifecycle tests without expanding approval authority. Can run in
parallel with Stream A after this contract is settled.

### Stream C — Website coordinator/build/UI + tests

Files: `connection-host/approval-store.js`, `device-store.js`,
`approval-owner.js`, `device.js`, `connection-worker.js`, `approvals-ui.js`,
possibly `document-channel.js`/`document-transport.js` only if tests require a
lifecycle hook; `scripts/build_connection.py` pin/copy of Core
`recovery-store.js` and offline inventory; `tests/connect-device.test.mjs`,
new focused checkpoint-purge browser case, `tests/test_connection_build.py`;
`connection-host/README.md`, `CHANNEL.md`, `ROUTING.md`. Implements schema v2
tombstones, two-phase crash-safe workflow, retry UI/worker result, whole-browser
pending flow, exact pinned asset and evidence.

Sequencing:

1. Parent settles this contract; Stream A and Stream B implement Core changes
   and pass focused Core store/HTTP/Kit tests.
2. Stream C pins the exact Core asset, implements Website tombstones/retry and
   browser failure-injection tests against real IndexedDB.
3. Integrated disposable daemon/browser journey verifies module, board with
   multiple cards sharing a module binding, app approval, renewal/restart,
   Forget/revocation, suspended stale writer, migration and unrelated drafts.
4. Update decision/progress docs with exact pins/evidence; production origins,
   deployment, signing/release, and physical-device claims remain deferred to
   the user.

## 10. Decisions not needed from product

Existing D003–D006 settle the required behavior: remembered approvals last
until explicit revocation/Forget; ordinary expiry/renewal/window close preserve
drafts; explicit forget/revocation/sign-out clears affected checkpoints; never
silently evict or lose user content; trusted connection origin alone owns
credentials/checkpoints and work origins cannot access them directly. The
contract above preserves those decisions and only adds storage scope/fence
coordination plus retryable pending UI for legacy ambiguity. No production
origin, deployment, signing/release or new capability advertisement is part of
this proposal.
