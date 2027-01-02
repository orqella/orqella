//! Native-only lease material resolution and dispatch lifecycle permits.
//!
//! The resolver and acceptance gate are intentionally one operation: material
//! is never exposed independently of a generation-bound permit. No HTTP
//! listener, proxy, UI or JS bridge is implemented here.
//!
//! Combined-owner contract: after permit acceptance, permit checks observe only
//! registry generation watches and lease deadlines, not coordinator authority.
//! Coordinator authority transitions (Forget/revocation/retirement, profile or
//! installation/connection changes, expiry) MUST synchronously call the
//! matching registry fence before continued dispatch or purge work. See
//! `ScopedHostRegistry::begin_dispatch`.

use super::lease::{LeaseAuthorization, LeaseRole, LeaseUse, ScopedHostError, WindowState};
use super::{RegistryState, ScopedHostRegistry};
use crate::approval_coordinator::{NativeLeaseAuthority, SealedPageLease, WindowIntentId};
use crate::scoped_approvals::{Destination, PurgeScope, Receipt};
use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;
use tokio::sync::watch;
use uuid::Uuid;

const MAX_DISPATCH_PERMITS_PER_WINDOW: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CandidateProofEndpoint {
    Session,
    Info,
    Modules,
    Recovery,
    ModuleRecovery,
}

impl CandidateProofEndpoint {
    /// Exact read-only endpoint allowlist for candidate Host proof permits.
    pub(crate) fn method(self) -> &'static str {
        match self {
            Self::Session | Self::Info | Self::Modules | Self::Recovery => "GET",
            Self::ModuleRecovery => "POST",
        }
    }

    pub(crate) fn path(self) -> &'static str {
        match self {
            Self::Session => "/__orqella/session",
            Self::Info => "/api/v1/info",
            Self::Modules => "/api/v1/nodes/local/modules",
            Self::Recovery => "/api/v1/views/recovery",
            Self::ModuleRecovery => "/api/v1/views/module/recovery",
        }
    }

    fn requires_revision(self) -> bool {
        !matches!(self, Self::Session)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DispatchClass {
    ActiveHost,
    ActiveModule,
    CandidateProof(CandidateProofEndpoint),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DispatchRequest<'a> {
    pub(crate) class: DispatchClass,
    pub(crate) revision: Option<&'a str>,
}

impl<'a> DispatchRequest<'a> {
    pub(crate) fn active_host(revision: Option<&'a str>) -> Self {
        Self {
            class: DispatchClass::ActiveHost,
            revision,
        }
    }

    pub(crate) fn active_module(revision: Option<&'a str>) -> Self {
        Self {
            class: DispatchClass::ActiveModule,
            revision,
        }
    }

    pub(crate) fn candidate_proof(
        endpoint: CandidateProofEndpoint,
        revision: Option<&'a str>,
    ) -> Self {
        Self {
            class: DispatchClass::CandidateProof(endpoint),
            revision,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DispatchCancelled {
    Expired,
    Fenced,
}

impl fmt::Display for DispatchCancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Expired => f.write_str("scoped dispatch permit expired"),
            Self::Fenced => f.write_str("scoped dispatch permit was fenced"),
        }
    }
}

/// Native-only resolved lease material bound to the exact dispatch permit.
/// Deliberately not Clone/Serialize; the cookie pair is reachable only through
/// the crate-private header-builder callback and Debug always redacts it.
pub(crate) struct NativeLeaseMaterial {
    page_host: String,
    cookie_pair: String,
    window_intent: WindowIntentId,
    operation_generation: u64,
    lease_generation: u64,
    role: LeaseRole,
    destination: Destination,
    receipt: Receipt,
    purge_scope: PurgeScope,
    owner: String,
    binding: String,
    session_revision: String,
    lease_expires_at: Instant,
}

impl NativeLeaseMaterial {
    fn capture(
        lease: &SealedPageLease,
        window_intent: WindowIntentId,
        operation_generation: u64,
        lease_generation: u64,
        role: LeaseRole,
    ) -> Self {
        Self {
            page_host: lease.page_host().to_owned(),
            cookie_pair: lease.native_page_cookie().to_owned(),
            window_intent,
            operation_generation,
            lease_generation,
            role,
            destination: lease.destination().clone(),
            receipt: lease.receipt(),
            purge_scope: lease.purge_scope().clone(),
            owner: lease.owner().to_owned(),
            binding: lease.binding().to_owned(),
            session_revision: lease.session_revision().to_owned(),
            lease_expires_at: lease.lease_expires_at(),
        }
    }

    /// Apply the exact native page-host and sealed page cookie pair to a future
    /// native HTTP request builder. This callback is the only cookie access;
    /// there is no raw secret getter or serializable presentation.
    ///
    /// The callback receives borrowed values, but Rust callers can copy them
    /// (for example into an owned request header map). The future native HTTP
    /// builder must use them ONLY to construct one ephemeral outgoing request,
    /// must never log/cache/persist/return the raw header values, and must drop
    /// the request and its copied headers immediately on cancellation or
    /// failure. Dropping `NativeLeaseMaterial` clears its own string best-effort
    /// (`String::clear`); no guaranteed memory wipe/zeroization is claimed.
    pub(crate) fn with_native_headers<R>(&self, f: impl FnOnce(&str, &str) -> R) -> R {
        f(&self.page_host, &self.cookie_pair)
    }

    pub(crate) fn window_intent(&self) -> WindowIntentId {
        self.window_intent
    }

    pub(crate) fn operation_generation(&self) -> u64 {
        self.operation_generation
    }

    pub(crate) fn lease_generation(&self) -> u64 {
        self.lease_generation
    }

    pub(crate) fn role(&self) -> LeaseRole {
        self.role
    }

    pub(crate) fn destination(&self) -> &Destination {
        &self.destination
    }

    pub(crate) fn receipt(&self) -> Receipt {
        self.receipt
    }

    pub(crate) fn purge_scope(&self) -> &PurgeScope {
        &self.purge_scope
    }

    pub(crate) fn owner(&self) -> &str {
        &self.owner
    }

    pub(crate) fn binding(&self) -> &str {
        &self.binding
    }

    pub(crate) fn session_revision(&self) -> &str {
        &self.session_revision
    }

    pub(crate) fn lease_expires_at(&self) -> Instant {
        self.lease_expires_at
    }
}

impl fmt::Debug for NativeLeaseMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeLeaseMaterial")
            .field("page_host", &self.page_host)
            .field("cookie", &"[redacted]")
            .field("window_intent", &self.window_intent)
            .field("operation_generation", &self.operation_generation)
            .field("lease_generation", &self.lease_generation)
            .field("role", &self.role)
            .field("destination", &self.destination)
            .field("receipt", &self.receipt)
            .field("purge_scope", &self.purge_scope)
            .field("owner", &self.owner)
            .field("binding", &self.binding)
            .field("session_revision", &self.session_revision)
            .field("lease_expires_at", &self.lease_expires_at)
            .finish()
    }
}

impl Drop for NativeLeaseMaterial {
    fn drop(&mut self) {
        // Best-effort clear of the owned String allocation; no guaranteed
        // memory wipe is claimed absent a zeroizing primitive.
        self.cookie_pair.clear();
    }
}

/// Cancellable dispatch/stream permit bound to an accepted window operation
/// and lease generation. Drop removes the permit from the registry and drops
/// any still-held native material.
pub(crate) struct DispatchPermit {
    id: Uuid,
    key: Uuid,
    window_intent: WindowIntentId,
    operation_generation: u64,
    lease_generation: u64,
    class: DispatchClass,
    lease_expires_at: Instant,
    material: Option<NativeLeaseMaterial>,
    cancel_rx: watch::Receiver<u64>,
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    state: Weak<Mutex<RegistryState>>,
    cancelled: Option<DispatchCancelled>,
}

impl DispatchPermit {
    fn cancel(&mut self, reason: DispatchCancelled) {
        if self.cancelled.is_none() {
            self.cancelled = Some(reason);
        }
        self.material = None;
    }

    fn expire_registry(&self, now: Instant) {
        if let Some(inner) = self.state.upgrade()
            && let Ok(mut state) = inner.lock()
        {
            let _ = state.expire_if_needed(self.key, now);
        }
    }

    fn watch_fenced(&self) -> bool {
        match self.cancel_rx.has_changed() {
            Ok(_) => *self.cancel_rx.borrow() != self.operation_generation,
            Err(_) => true,
        }
    }

    /// Check registry fence/generation watch and deadline state. Call before
    /// every native send and before delivering any response/chunk/stream item.
    /// This intentionally does NOT re-run coordinator authority per send:
    /// coordinator authority changes MUST synchronously fence the registry (see
    /// the combined-owner contract on `begin_dispatch`).
    pub(crate) fn check_alive(&mut self) -> Result<(), DispatchCancelled> {
        if let Some(reason) = self.cancelled {
            return Err(reason);
        }
        let now = (self.clock)();
        if now >= self.lease_expires_at {
            self.expire_registry(now);
            self.cancel(DispatchCancelled::Expired);
            return Err(DispatchCancelled::Expired);
        }
        if self.watch_fenced() {
            self.cancel(DispatchCancelled::Fenced);
            return Err(DispatchCancelled::Fenced);
        }
        Ok(())
    }

    pub(crate) fn before_native_send(&mut self) -> Result<(), DispatchCancelled> {
        self.check_alive()
    }

    pub(crate) fn before_response_delivery(&mut self) -> Result<(), DispatchCancelled> {
        self.check_alive()
    }

    /// Resolve opaque native material through the permit after checking state.
    /// Once cancelled/fenced, material is dropped and cannot be resolved again.
    ///
    /// `R` is generic, so the callback can copy values (including through
    /// `NativeLeaseMaterial::with_native_headers`) into caller-owned data. The
    /// future builder contract is ephemeral: use the callback only to construct
    /// one native request, never retain/copy raw headers beyond it, and drop
    /// that request/headers on cancellation/failure. No zeroization guarantee
    /// is claimed for copied or internal strings.
    pub(crate) fn with_material<R>(
        &mut self,
        f: impl FnOnce(&NativeLeaseMaterial) -> R,
    ) -> Result<R, DispatchCancelled> {
        self.check_alive()?;
        Ok(f(self.material.as_ref().expect("live permit has material")))
    }

    /// Wait for the next fence or real lease deadline without polling. This is
    /// an owned per-permit future (no spawned timer task); dropping the permit
    /// drops the wait and its material.
    pub(crate) async fn wait_cancelled(&mut self) -> DispatchCancelled {
        if let Err(reason) = self.check_alive() {
            return reason;
        }
        let deadline = tokio::time::Instant::from_std(self.lease_expires_at);
        tokio::select! {
            _ = self.cancel_rx.changed() => {
                match self.check_alive() {
                    Err(reason) => reason,
                    Ok(()) => {
                        self.cancel(DispatchCancelled::Fenced);
                        DispatchCancelled::Fenced
                    }
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                let now = (self.clock)();
                self.expire_registry(now);
                self.cancel(DispatchCancelled::Expired);
                DispatchCancelled::Expired
            }
        }
    }

    pub(crate) fn window_intent(&self) -> WindowIntentId {
        self.window_intent
    }

    pub(crate) fn operation_generation(&self) -> u64 {
        self.operation_generation
    }

    pub(crate) fn lease_generation(&self) -> u64 {
        self.lease_generation
    }

    pub(crate) fn class(&self) -> DispatchClass {
        self.class
    }

    pub(crate) fn lease_expires_at(&self) -> Instant {
        self.lease_expires_at
    }

    #[cfg(test)]
    fn has_material(&self) -> bool {
        self.material.is_some()
    }
}

impl fmt::Debug for DispatchPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DispatchPermit")
            .field("window_intent", &self.window_intent)
            .field("operation_generation", &self.operation_generation)
            .field("lease_generation", &self.lease_generation)
            .field("class", &self.class)
            .field("lease_expires_at", &self.lease_expires_at)
            .field("material", &self.material.as_ref().map(|_| "[redacted]"))
            .field("cancelled", &self.cancelled)
            .finish()
    }
}

impl Drop for DispatchPermit {
    fn drop(&mut self) {
        self.material = None;
        if let Some(inner) = self.state.upgrade()
            && let Ok(mut state) = inner.lock()
        {
            let remove_key = if let Some(permits) = state.dispatch_permits.get_mut(&self.key) {
                permits.remove(&self.id);
                permits.is_empty()
            } else {
                false
            };
            if remove_key {
                state.dispatch_permits.remove(&self.key);
            }
        }
    }
}

impl ScopedHostRegistry {
    /// Atomically resolve native lease material and register a cancellable
    /// dispatch permit bound to exact window/operation/lease generations.
    ///
    /// Linearization: coordinator authority is validated before the registry
    /// lock; under the short lock the exact authorization/window/generation/
    /// role/state/expiry/revision are checked, material is captured, and the
    /// permit is registered. A fence before acceptance prevents start; a fence
    /// after acceptance updates the cancellation watch and all subsequent
    /// send/delivery checks fail closed. Already-sent I/O cannot be rolled back
    /// by OS/network semantics; no replay or retargeting is performed.
    ///
    /// CRITICAL COMBINED-OWNER ORDER (standalone modules are not production
    /// wired): after acceptance, permits check registry fences and deadlines,
    /// NOT coordinator authority on every send. Any coordinator authority
    /// transition (Forget/retirement/revocation reconciliation, profile,
    /// installation/connection identity change, active/candidate expiry) MUST
    /// synchronously call the matching registry fence before any continued
    /// dispatch or purge/network acknowledgment:
    ///   1. observe coordinator authority change/retirement;
    ///   2. synchronously call `fence_forget_scope`, `profile_changed`,
    ///      `close_window`, `suspend_window`, or the relevant expiry fence
    ///      (short registry lock, no await/network);
    ///   3. registry generation bump publishes cancellation/material drop;
    ///   4. no new dispatch/send/delivery continues; require fresh identity/
    ///      proof/authorization/activation before any new permit.
    ///
    /// Calling these modules without that combined owner preserves only the
    /// standalone fence semantics and is not a production safety claim.
    /// Candidate proof permits allowlist only the fixed read-only endpoint
    /// method/path/revision classes; body/path validation remains caller work.
    pub(crate) async fn begin_dispatch(
        &self,
        authority: &dyn NativeLeaseAuthority,
        authorization: &LeaseAuthorization,
        request: DispatchRequest<'_>,
    ) -> Result<DispatchPermit, ScopedHostError> {
        let required = match request.class {
            DispatchClass::ActiveHost => (LeaseRole::Active, LeaseUse::Host),
            DispatchClass::ActiveModule => (LeaseRole::Active, LeaseUse::Module),
            DispatchClass::CandidateProof(_) => (LeaseRole::Candidate, LeaseUse::Host),
        };
        if authorization.role() != required.0 || authorization.use_kind() != required.1 {
            return Err(ScopedHostError::AuthorizationWrongUse);
        }
        self.validate_authorization(authority, authorization)
            .await?;

        let key = authorization.window_intent().as_uuid();
        let now = self.now();
        let mut state = self.inner.lock().expect("scoped host registry");
        if state.expire_if_needed(key, now) {
            return Err(ScopedHostError::LeaseExpired);
        }
        let permit_count = state.dispatch_permits.get(&key).map_or(0, BTreeSet::len);
        if permit_count >= MAX_DISPATCH_PERMITS_PER_WINDOW {
            return Err(ScopedHostError::DispatchLimit);
        }
        let record = state
            .windows
            .get(&key)
            .ok_or(ScopedHostError::WindowNotFound)?;
        if record.operation_generation != authorization.operation_generation() {
            return Err(ScopedHostError::AuthorizationStale);
        }
        let lease = match request.class {
            DispatchClass::ActiveHost | DispatchClass::ActiveModule => {
                if record.state != WindowState::Active || record.candidate.is_some() {
                    return Err(ScopedHostError::AuthorizationStale);
                }
                let active = record
                    .active
                    .as_ref()
                    .filter(|active| active.lease_generation() == authorization.lease_generation())
                    .ok_or(ScopedHostError::AuthorizationStale)?;
                active.lease()
            }
            DispatchClass::CandidateProof(_) => {
                if record.state != WindowState::Paused {
                    return Err(ScopedHostError::AuthorizationStale);
                }
                let candidate = record
                    .candidate
                    .as_ref()
                    .filter(|candidate| {
                        candidate.lease_generation() == authorization.lease_generation()
                    })
                    .ok_or(ScopedHostError::AuthorizationStale)?;
                candidate.lease()
            }
        };
        if now >= lease.lease_expires_at() {
            return Err(ScopedHostError::LeaseExpired);
        }
        match request.class {
            DispatchClass::CandidateProof(endpoint) => {
                if endpoint.requires_revision() {
                    if request.revision != Some(lease.session_revision()) {
                        return Err(ScopedHostError::CasRevisionMismatch);
                    }
                } else if request.revision.is_some() {
                    return Err(ScopedHostError::CasRevisionMismatch);
                }
            }
            DispatchClass::ActiveHost | DispatchClass::ActiveModule => {
                if request
                    .revision
                    .is_some_and(|revision| revision != lease.session_revision())
                {
                    return Err(ScopedHostError::CasRevisionMismatch);
                }
            }
        }
        let material = NativeLeaseMaterial::capture(
            lease,
            authorization.window_intent(),
            authorization.operation_generation(),
            authorization.lease_generation(),
            authorization.role(),
        );
        let cancel_rx = record.cancel_tx.subscribe();
        let id = Uuid::new_v4();
        let lease_expires_at = lease.lease_expires_at();
        state.dispatch_permits.entry(key).or_default().insert(id);
        Ok(DispatchPermit {
            id,
            key,
            window_intent: authorization.window_intent(),
            operation_generation: authorization.operation_generation(),
            lease_generation: authorization.lease_generation(),
            class: request.class,
            lease_expires_at,
            material: Some(material),
            cancel_rx,
            clock: self.clock.clone(),
            state: Arc::downgrade(&self.inner),
            cancelled: None,
        })
    }

    pub(crate) fn dispatch_permit_count(&self, window_intent: WindowIntentId) -> usize {
        let state = self.inner.lock().expect("scoped host registry");
        state
            .dispatch_permits
            .get(&window_intent.as_uuid())
            .map_or(0, BTreeSet::len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval_coordinator::tests::HostLeaseAuthorityFixture;
    use crate::approval_coordinator::{
        CoordFuture, CoordinatorError, NativeLeaseAuthority, SealedPageLease, WindowIntentId,
    };
    use crate::scoped_host::{
        HostCasConfirmation, HostCasOutcome, ScopedHostError, WindowBinding, WindowEventReason,
        WindowState,
    };
    use std::sync::Mutex as StdMutex;
    use std::time::Duration;
    use tokio::sync::{mpsc, oneshot};

    struct AuthorityGate {
        entered: Option<oneshot::Sender<()>>,
        release: Option<oneshot::Receiver<()>>,
    }

    struct ControlledAuthority {
        inner: Arc<HostLeaseAuthorityFixture>,
        gate: StdMutex<Option<AuthorityGate>>,
    }

    impl NativeLeaseAuthority for ControlledAuthority {
        fn validate_native_lease<'a>(
            &'a self,
            lease: &'a SealedPageLease,
        ) -> CoordFuture<'a, Result<(), CoordinatorError>> {
            let gate = self.gate.lock().unwrap().take();
            let inner = self.inner.clone();
            Box::pin(async move {
                if let Some(gate) = gate {
                    if let Some(entered) = gate.entered {
                        let _ = entered.send(());
                    }
                    if let Some(release) = gate.release {
                        let _ = release.await;
                    }
                }
                inner.validate_native_lease(lease).await
            })
        }
    }

    fn controlled_authority(
        inner: Arc<HostLeaseAuthorityFixture>,
    ) -> (
        Arc<ControlledAuthority>,
        oneshot::Receiver<()>,
        oneshot::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        (
            Arc::new(ControlledAuthority {
                inner,
                gate: StdMutex::new(Some(AuthorityGate {
                    entered: Some(entered_tx),
                    release: Some(release_rx),
                })),
            }),
            entered_rx,
            release_tx,
        )
    }

    fn confirmation(attempt: &crate::scoped_host::CandidateAttempt) -> HostCasConfirmation {
        HostCasConfirmation {
            window_intent: attempt.window_intent,
            attempt_generation: attempt.attempt_generation,
            session_revision: attempt.session_revision.clone(),
            purge_scope: attempt.purge_scope.clone(),
            outcome: HostCasOutcome::Authorized,
        }
    }

    async fn activate_initial_window(
        registry: &ScopedHostRegistry,
        authority: &dyn NativeLeaseAuthority,
        lease: SealedPageLease,
    ) -> (WindowIntentId, crate::scoped_host::CandidateAttempt) {
        let intent = lease.window_intent();
        let binding = WindowBinding::from_lease(&lease);
        registry.open_window(intent, binding).unwrap();
        let attempt = registry
            .prepare_candidate(authority, intent, lease)
            .await
            .unwrap();
        registry.mark_host_ready(intent).unwrap();
        registry
            .activate_initial(authority, intent, confirmation(&attempt))
            .await
            .unwrap();
        (intent, attempt)
    }

    async fn active_module_permit(
        registry: &ScopedHostRegistry,
        authority: &dyn NativeLeaseAuthority,
        intent: WindowIntentId,
    ) -> DispatchPermit {
        let auth = registry
            .authorize_request(authority, intent, LeaseUse::Module)
            .await
            .unwrap();
        registry
            .begin_dispatch(authority, &auth, DispatchRequest::active_module(None))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn held_dispatch_acceptance_fences_before_any_permit_or_start() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Fence {
            Suspend,
            Forget,
            Profile,
            Close,
        }
        for fence in [Fence::Suspend, Fence::Forget, Fence::Profile, Fence::Close] {
            let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
            let action = fixture.remember("notes").await;
            let intent = WindowIntentId::new();
            let lease = fixture.lease_for(action, intent).await;
            let scope = lease.purge_scope().clone();
            let registry = Arc::new(ScopedHostRegistry::new());
            let _ = activate_initial_window(&registry, fixture.as_ref(), lease).await;
            let auth = registry
                .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
                .await
                .unwrap();
            let (controlled, entered_rx, release_tx) = controlled_authority(fixture.clone());
            let task_registry = registry.clone();
            let task_authority = controlled.clone();
            let task_auth = auth.clone();
            let task = tokio::spawn(async move {
                task_registry
                    .begin_dispatch(
                        task_authority.as_ref(),
                        &task_auth,
                        DispatchRequest::active_module(None),
                    )
                    .await
                    .map(|_| ())
            });
            entered_rx.await.unwrap();
            match fence {
                Fence::Suspend => {
                    registry.suspend_window(intent).unwrap();
                }
                Fence::Forget => {
                    assert_eq!(registry.fence_forget_scope(&scope).len(), 1);
                }
                Fence::Profile => {
                    assert_eq!(registry.profile_changed(2).len(), 1);
                }
                Fence::Close => {
                    registry.close_window(intent).unwrap();
                }
            }
            let _ = release_tx.send(());
            assert_eq!(
                task.await.unwrap(),
                Err(ScopedHostError::AuthorizationStale),
                "fence {fence:?}"
            );
            assert_eq!(registry.dispatch_permit_count(intent), 0, "fence {fence:?}");
            let snapshot = registry.window_snapshot(intent).unwrap();
            match fence {
                Fence::Suspend => assert_eq!(snapshot.state, WindowState::Paused),
                Fence::Forget => assert_eq!(snapshot.state, WindowState::Concealed),
                Fence::Profile => assert_eq!(snapshot.state, WindowState::Changed),
                Fence::Close => assert_eq!(snapshot.state, WindowState::Closed),
            }
            fixture.stop().await;
        }
    }

    #[tokio::test]
    async fn accepted_permit_material_is_opaque_and_fences_cancel_in_memory_send_loops() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let expected_host = lease.page_host().to_owned();
        let expected_cookie = lease.native_page_cookie().to_owned();
        let cookie_token = expected_cookie
            .strip_prefix("orqella_app_access=")
            .unwrap()
            .to_owned();
        let registry = Arc::new(ScopedHostRegistry::new());
        let _ = activate_initial_window(&registry, fixture.as_ref(), lease).await;
        let auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        let mut permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &auth,
                DispatchRequest::active_module(None),
            )
            .await
            .unwrap();
        assert_eq!(registry.dispatch_permit_count(intent), 1);
        assert!(permit.has_material());
        let (actual_host, actual_cookie) = permit
            .with_material(|material| {
                material.with_native_headers(|host, cookie| (host.to_owned(), cookie.to_owned()))
            })
            .unwrap();
        assert_eq!(actual_host, expected_host);
        assert_eq!(actual_cookie, expected_cookie);
        let debug = format!("{permit:?} {:?}", permit.material.as_ref().unwrap());
        assert!(!debug.contains(&cookie_token));
        assert!(!debug.contains("orqella_app_access"));

        // Controlled in-memory async loop models HTTP chunk/SSE/socket sends and
        // response delivery; each step checks the permit before acting.
        let (input_tx, mut input_rx) = mpsc::channel::<(&'static str, Vec<u8>)>(8);
        let (output_tx, mut output_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (result_tx, result_rx) = oneshot::channel::<DispatchCancelled>();
        let task = tokio::spawn(async move {
            let mut permit = permit;
            while let Some((kind, chunk)) = input_rx.recv().await {
                let allowed = match kind {
                    "send" => permit.before_native_send(),
                    "deliver" => permit.before_response_delivery(),
                    "socket" => permit
                        .before_native_send()
                        .and_then(|()| permit.before_response_delivery()),
                    _ => unreachable!(),
                };
                if let Err(reason) = allowed {
                    let _ = result_tx.send(reason);
                    assert!(!permit.has_material());
                    return;
                }
                let _ = output_tx.send(chunk);
            }
            let _ = result_tx.send(DispatchCancelled::Fenced);
        });
        input_tx
            .send(("send", b"request-before".to_vec()))
            .await
            .unwrap();
        input_tx
            .send(("deliver", b"response-before".to_vec()))
            .await
            .unwrap();
        assert_eq!(output_rx.recv().await.unwrap(), b"request-before".to_vec());
        assert_eq!(output_rx.recv().await.unwrap(), b"response-before".to_vec());
        registry.suspend_window(intent).unwrap();
        input_tx
            .send(("deliver", b"late-response".to_vec()))
            .await
            .unwrap();
        input_tx
            .send(("socket", b"late-socket".to_vec()))
            .await
            .unwrap();
        assert_eq!(result_rx.await.unwrap(), DispatchCancelled::Fenced);
        assert!(output_rx.try_recv().is_err());
        task.await.unwrap();
        drop(input_tx);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        assert_eq!(
            registry
                .begin_dispatch(
                    fixture.as_ref(),
                    &auth,
                    DispatchRequest::active_module(None)
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationStale)
        );
        assert_eq!(
            registry
                .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
                .await
                .map(|_| ()),
            Err(ScopedHostError::RequestDenied)
        );
        assert_eq!(registry.dispatch_permit_count(intent), 0);

        // A waiting stream permit wakes promptly on a fence and drops material.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let scope = lease.purge_scope().clone();
        let registry = Arc::new(ScopedHostRegistry::new());
        let _ = activate_initial_window(&registry, fixture.as_ref(), lease).await;
        let mut permit = active_module_permit(&registry, fixture.as_ref(), intent).await;
        let (started_tx, started_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = started_tx.send(());
            let reason = permit.wait_cancelled().await;
            (reason, permit.has_material())
        });
        started_rx.await.unwrap();
        tokio::task::yield_now().await;
        assert_eq!(registry.fence_forget_scope(&scope).len(), 1);
        let (reason, has_material) = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("wait_cancelled must wake on fence")
            .unwrap();
        assert_eq!(reason, DispatchCancelled::Fenced);
        assert!(!has_material);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn independent_windows_cancel_independently_and_permit_drop_cleans_up() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent_a = WindowIntentId::new();
        let intent_b = WindowIntentId::new();
        let lease_a = fixture.lease_for(action, intent_a).await;
        let lease_b = fixture.lease_for(action, intent_b).await;
        let registry = ScopedHostRegistry::new();
        let _ = activate_initial_window(&registry, fixture.as_ref(), lease_a).await;
        let _ = activate_initial_window(&registry, fixture.as_ref(), lease_b).await;
        let auth_b = registry
            .authorize_request(fixture.as_ref(), intent_b, LeaseUse::Module)
            .await
            .unwrap();
        let mut permit_a = active_module_permit(&registry, fixture.as_ref(), intent_a).await;
        let mut permit_b = registry
            .begin_dispatch(
                fixture.as_ref(),
                &auth_b,
                DispatchRequest::active_module(None),
            )
            .await
            .unwrap();
        assert_eq!(registry.dispatch_permit_count(intent_a), 1);
        assert_eq!(registry.dispatch_permit_count(intent_b), 1);
        registry.suspend_window(intent_a).unwrap();
        assert_eq!(
            permit_a.before_native_send(),
            Err(DispatchCancelled::Fenced)
        );
        assert!(!permit_a.has_material());
        assert!(permit_b.before_native_send().is_ok());
        assert!(
            permit_b
                .with_material(|material| material.with_native_headers(|_, _| ()))
                .is_ok()
        );
        assert_eq!(registry.dispatch_permit_count(intent_a), 1);
        assert_eq!(registry.dispatch_permit_count(intent_b), 1);
        drop(permit_a);
        assert_eq!(registry.dispatch_permit_count(intent_a), 0);
        assert_eq!(registry.dispatch_permit_count(intent_b), 1);
        drop(permit_b);
        assert_eq!(registry.dispatch_permit_count(intent_b), 0);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn candidate_proof_permit_allowlist_and_transition_cancel_old_permits() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let registry = Arc::new(ScopedHostRegistry::new());
        let _ = activate_initial_window(&registry, fixture.as_ref(), lease).await;
        let old_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        let mut old_permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &old_auth,
                DispatchRequest::active_module(None),
            )
            .await
            .unwrap();
        let old_lease_generation = old_permit.lease_generation();
        assert!(old_permit.before_native_send().is_ok());

        let renewal = fixture.lease_for(action, intent).await;
        let candidate = registry
            .prepare_candidate(fixture.as_ref(), intent, renewal)
            .await
            .unwrap();
        assert_eq!(
            old_permit.before_native_send(),
            Err(DispatchCancelled::Fenced)
        );
        assert!(!old_permit.has_material());
        drop(old_permit);
        assert_eq!(
            registry
                .begin_dispatch(
                    fixture.as_ref(),
                    &old_auth,
                    DispatchRequest::active_module(None)
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationStale)
        );
        assert!(matches!(
            registry
                .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
                .await,
            Err(ScopedHostError::AuthorizationWrongUse) | Err(ScopedHostError::RequestDenied)
        ));
        let candidate_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Host)
            .await
            .unwrap();
        assert_eq!(
            registry
                .begin_dispatch(
                    fixture.as_ref(),
                    &candidate_auth,
                    DispatchRequest::active_module(None)
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationWrongUse)
        );
        assert_eq!(
            registry
                .begin_dispatch(
                    fixture.as_ref(),
                    &candidate_auth,
                    DispatchRequest::active_host(None)
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationWrongUse)
        );

        let wrong_revision = "0".repeat(64);
        for endpoint in [
            CandidateProofEndpoint::Session,
            CandidateProofEndpoint::Info,
            CandidateProofEndpoint::Modules,
            CandidateProofEndpoint::Recovery,
            CandidateProofEndpoint::ModuleRecovery,
        ] {
            let bad_revision = if endpoint == CandidateProofEndpoint::Session {
                Some(candidate.session_revision.as_str())
            } else {
                Some(wrong_revision.as_str())
            };
            assert_eq!(
                registry
                    .begin_dispatch(
                        fixture.as_ref(),
                        &candidate_auth,
                        DispatchRequest::candidate_proof(endpoint, bad_revision)
                    )
                    .await
                    .map(|_| ()),
                Err(ScopedHostError::CasRevisionMismatch)
            );
            let revision = if endpoint.requires_revision() {
                Some(candidate.session_revision.as_str())
            } else {
                None
            };
            let mut permit = registry
                .begin_dispatch(
                    fixture.as_ref(),
                    &candidate_auth,
                    DispatchRequest::candidate_proof(endpoint, revision),
                )
                .await
                .unwrap();
            assert_eq!(permit.class(), DispatchClass::CandidateProof(endpoint));
            assert!(permit.before_native_send().is_ok());
            drop(permit);
        }
        let mut candidate_permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::Info,
                    Some(candidate.session_revision.as_str()),
                ),
            )
            .await
            .unwrap();
        assert_eq!(registry.dispatch_permit_count(intent), 1);
        let activated = registry
            .activate_candidate(fixture.as_ref(), intent, confirmation(&candidate))
            .await
            .unwrap();
        assert_eq!(activated.state, WindowState::Active);
        assert_eq!(
            candidate_permit.before_response_delivery(),
            Err(DispatchCancelled::Fenced)
        );
        assert!(!candidate_permit.has_material());
        drop(candidate_permit);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        assert_eq!(
            registry
                .begin_dispatch(
                    fixture.as_ref(),
                    &candidate_auth,
                    DispatchRequest::candidate_proof(
                        CandidateProofEndpoint::Info,
                        Some(candidate.session_revision.as_str())
                    )
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationStale)
        );
        let new_permit = active_module_permit(&registry, fixture.as_ref(), intent).await;
        assert_eq!(new_permit.lease_generation(), candidate.lease_generation);
        assert!(new_permit.lease_generation() > old_lease_generation);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn expiry_cancels_loop_without_snapshot_and_wait_returns_promptly() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let expires_at = lease.lease_expires_at();
        let clock = Arc::new(StdMutex::new(Instant::now()));
        let clock_handle = clock.clone();
        let registry = Arc::new(ScopedHostRegistry::with_clock(move || {
            *clock_handle.lock().unwrap()
        }));
        let _ = activate_initial_window(&registry, fixture.as_ref(), lease).await;
        let auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        let mut loop_permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &auth,
                DispatchRequest::active_module(None),
            )
            .await
            .unwrap();
        let mut wait_permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &auth,
                DispatchRequest::active_module(None),
            )
            .await
            .unwrap();
        let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(4);
        let (output_tx, mut output_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (result_tx, result_rx) = oneshot::channel::<DispatchCancelled>();
        let loop_task = tokio::spawn(async move {
            while let Some(chunk) = input_rx.recv().await {
                if let Err(reason) = loop_permit
                    .before_native_send()
                    .and_then(|()| loop_permit.before_response_delivery())
                {
                    let _ = result_tx.send(reason);
                    assert!(!loop_permit.has_material());
                    return;
                }
                let _ = output_tx.send(chunk);
            }
            let _ = result_tx.send(DispatchCancelled::Fenced);
        });
        // No snapshot/UI call after clock advance: the active send/delivery loop
        // observes expiry directly from the permit deadline/clock.
        *clock.lock().unwrap() = expires_at + Duration::from_secs(1);
        assert_eq!(
            wait_permit.wait_cancelled().await,
            DispatchCancelled::Expired
        );
        assert!(!wait_permit.has_material());
        drop(wait_permit);
        input_tx.send(b"late-chunk".to_vec()).await.unwrap();
        assert_eq!(result_rx.await.unwrap(), DispatchCancelled::Expired);
        assert!(output_rx.try_recv().is_err());
        loop_task.await.unwrap();
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn dispatch_permit_limit_and_drop_cleanup_are_bounded() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let registry = ScopedHostRegistry::new();
        let _ = activate_initial_window(&registry, fixture.as_ref(), lease).await;
        let auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        let mut permits = Vec::new();
        for _ in 0..MAX_DISPATCH_PERMITS_PER_WINDOW {
            permits.push(
                registry
                    .begin_dispatch(
                        fixture.as_ref(),
                        &auth,
                        DispatchRequest::active_module(None),
                    )
                    .await
                    .unwrap(),
            );
        }
        assert_eq!(
            registry.dispatch_permit_count(intent),
            MAX_DISPATCH_PERMITS_PER_WINDOW
        );
        assert_eq!(
            registry
                .begin_dispatch(
                    fixture.as_ref(),
                    &auth,
                    DispatchRequest::active_module(None)
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::DispatchLimit)
        );
        drop(permits);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn accepted_permits_cancel_promptly_on_all_registry_fences() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Fence {
            Suspend,
            Forget,
            Profile,
            Close,
        }
        for fence in [Fence::Suspend, Fence::Forget, Fence::Profile, Fence::Close] {
            let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
            let action = fixture.remember("notes").await;
            let intent = WindowIntentId::new();
            let lease = fixture.lease_for(action, intent).await;
            let scope = lease.purge_scope().clone();
            let registry = ScopedHostRegistry::new();
            let _ = activate_initial_window(&registry, fixture.as_ref(), lease).await;
            let mut permit = active_module_permit(&registry, fixture.as_ref(), intent).await;
            assert!(permit.before_native_send().is_ok());
            assert!(permit.has_material());
            match fence {
                Fence::Suspend => {
                    registry.suspend_window(intent).unwrap();
                }
                Fence::Forget => {
                    assert_eq!(registry.fence_forget_scope(&scope).len(), 1);
                }
                Fence::Profile => {
                    assert_eq!(registry.profile_changed(2).len(), 1);
                }
                Fence::Close => {
                    registry.close_window(intent).unwrap();
                }
            }
            assert_eq!(
                permit.before_native_send(),
                Err(DispatchCancelled::Fenced),
                "fence {fence:?}"
            );
            assert_eq!(
                permit.before_response_delivery(),
                Err(DispatchCancelled::Fenced),
                "fence {fence:?}"
            );
            assert!(!permit.has_material(), "fence {fence:?}");
            assert_eq!(
                permit.with_material(|_| ()),
                Err(DispatchCancelled::Fenced),
                "fence {fence:?}"
            );
            drop(permit);
            assert_eq!(registry.dispatch_permit_count(intent), 0, "fence {fence:?}");
            fixture.stop().await;
        }
    }

    #[tokio::test]
    async fn active_host_module_role_and_revision_mismatches_rejected() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let registry = ScopedHostRegistry::new();
        let _ = activate_initial_window(&registry, fixture.as_ref(), lease).await;
        let active_revision = registry
            .window_snapshot(intent)
            .unwrap()
            .active
            .unwrap()
            .session_revision;
        let host_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Host)
            .await
            .unwrap();
        let module_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        assert_eq!(
            registry
                .begin_dispatch(
                    fixture.as_ref(),
                    &host_auth,
                    DispatchRequest::active_module(None)
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationWrongUse)
        );
        assert_eq!(
            registry
                .begin_dispatch(
                    fixture.as_ref(),
                    &module_auth,
                    DispatchRequest::active_host(None)
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationWrongUse)
        );
        let wrong_revision = "0".repeat(64);
        assert_eq!(
            registry
                .begin_dispatch(
                    fixture.as_ref(),
                    &host_auth,
                    DispatchRequest::active_host(Some(&wrong_revision))
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::CasRevisionMismatch)
        );
        assert_eq!(
            registry
                .begin_dispatch(
                    fixture.as_ref(),
                    &module_auth,
                    DispatchRequest::active_module(Some(&wrong_revision))
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::CasRevisionMismatch)
        );
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        let mut host_permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &host_auth,
                DispatchRequest::active_host(Some(&active_revision)),
            )
            .await
            .unwrap();
        let mut module_permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &module_auth,
                DispatchRequest::active_module(Some(&active_revision)),
            )
            .await
            .unwrap();
        assert!(host_permit.before_native_send().is_ok());
        assert!(module_permit.before_native_send().is_ok());
        drop(host_permit);
        drop(module_permit);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn active_only_expiry_cancels_stale_candidate_permits_and_allows_fresh_authorization() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let active_expiry = lease.lease_expires_at();
        let clock = Arc::new(StdMutex::new(Instant::now()));
        let clock_handle = clock.clone();
        let registry = Arc::new(ScopedHostRegistry::with_clock(move || {
            *clock_handle.lock().unwrap()
        }));
        let _ = activate_initial_window(&registry, fixture.as_ref(), lease).await;
        let renewal = fixture.lease_for(action, intent).await;
        let candidate_expiry = renewal.lease_expires_at();
        assert!(candidate_expiry > active_expiry);
        let candidate = registry
            .prepare_candidate(fixture.as_ref(), intent, renewal)
            .await
            .unwrap();
        let candidate_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Host)
            .await
            .unwrap();
        let mut stale_candidate_permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::Info,
                    Some(candidate.session_revision.as_str()),
                ),
            )
            .await
            .unwrap();
        assert!(stale_candidate_permit.before_native_send().is_ok());
        assert!(stale_candidate_permit.has_material());

        let midpoint = active_expiry + (candidate_expiry - active_expiry) / 2;
        *clock.lock().unwrap() = midpoint;
        // Fresh candidate Host authorization triggers active-only expiry:
        // active slot drops, generation watch cancels the stale candidate
        // permit, and the still-valid candidate can be freshly authorized.
        let fresh_candidate_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Host)
            .await
            .unwrap();
        assert_eq!(fresh_candidate_auth.role(), LeaseRole::Candidate);
        assert_eq!(
            stale_candidate_permit.before_native_send(),
            Err(DispatchCancelled::Fenced)
        );
        assert!(!stale_candidate_permit.has_material());
        drop(stale_candidate_permit);
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        assert!(snapshot.active.is_none());
        assert!(snapshot.candidate.is_some());
        assert_eq!(snapshot.last_event.reason, WindowEventReason::LeaseExpired);
        let mut fresh_candidate_permit = registry
            .begin_dispatch(
                fixture.as_ref(),
                &fresh_candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::Info,
                    Some(candidate.session_revision.as_str()),
                ),
            )
            .await
            .unwrap();
        assert!(fresh_candidate_permit.before_native_send().is_ok());
        let activated = registry
            .activate_candidate(fixture.as_ref(), intent, confirmation(&candidate))
            .await
            .unwrap();
        assert_eq!(activated.state, WindowState::Active);
        assert_eq!(
            fresh_candidate_permit.before_response_delivery(),
            Err(DispatchCancelled::Fenced)
        );
        assert!(!fresh_candidate_permit.has_material());
        drop(fresh_candidate_permit);
        let mut fresh_active_permit =
            active_module_permit(&registry, fixture.as_ref(), intent).await;
        assert!(fresh_active_permit.before_native_send().is_ok());
        drop(fresh_active_permit);
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn idle_wait_deadline_drop_and_aborted_task_cleanup_have_no_task_leak() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let registry = ScopedHostRegistry::new();
        let _ = activate_initial_window(&registry, fixture.as_ref(), lease).await;

        // Idle wait_cancelled owns its deadline future; shorten this test
        // permit's deadline so the real timer path wakes and drops material.
        let mut deadline_permit = active_module_permit(&registry, fixture.as_ref(), intent).await;
        deadline_permit.lease_expires_at = Instant::now() + Duration::from_millis(30);
        let deadline_task = tokio::spawn(async move {
            let reason = deadline_permit.wait_cancelled().await;
            (reason, deadline_permit.has_material())
        });
        let (reason, has_material) = tokio::time::timeout(Duration::from_secs(2), deadline_task)
            .await
            .expect("idle wait_cancelled deadline timer must wake")
            .unwrap();
        assert_eq!(reason, DispatchCancelled::Expired);
        assert!(!has_material);
        assert_eq!(registry.dispatch_permit_count(intent), 0);

        // Aborting an idle wait task drops its permit/material and leaves no
        // registry permit record or joined task behind.
        let mut abort_permit = active_module_permit(&registry, fixture.as_ref(), intent).await;
        let abort_task = tokio::spawn(async move {
            let _ = abort_permit.wait_cancelled().await;
        });
        tokio::task::yield_now().await;
        abort_task.abort();
        assert!(abort_task.await.unwrap_err().is_cancelled());
        assert_eq!(registry.dispatch_permit_count(intent), 0);
        fixture.stop().await;

        // Dropping the registry while a permit is still alive closes the watch;
        // the permit fails closed, drops material, and its Drop cleanup is safe.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let registry = ScopedHostRegistry::new();
        let _ = activate_initial_window(&registry, fixture.as_ref(), lease).await;
        let mut orphan_permit = active_module_permit(&registry, fixture.as_ref(), intent).await;
        drop(registry);
        assert_eq!(
            orphan_permit.before_native_send(),
            Err(DispatchCancelled::Fenced)
        );
        assert!(!orphan_permit.has_material());
        drop(orphan_permit);
        fixture.stop().await;
    }
}
