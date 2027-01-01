//! Native scoped host stack: lease registry, dispatch/material resolver,
//! combined owner and HTTP/SSE/WebSocket transports, dedicated loopback
//! listener, pinned trusted assets, lifecycle orchestration, Lazy AppState
//! runtime/native-window host manager and Linux GTK/wry WebKit window bridge
//! (with an explicit compile-gated unavailable stub elsewhere). Public
//! Dashboard/gateway launch UI, broad capability advertisement and production
//! AppState UI surfaces remain outside this slice.
#![allow(dead_code)]

pub(crate) mod assets;
pub(crate) mod bridge;
pub(crate) mod dispatch;
mod lease;
pub(crate) mod lifecycle;
pub(crate) mod listener;
pub(crate) mod owner;
pub(crate) mod profile_port;
pub(crate) mod runtime;
pub(crate) mod socket;
pub(crate) mod transport;
pub(crate) mod window;

#[cfg(all(test, target_os = "linux", feature = "scoped-webkit-harness"))]
mod webkit_tests;

use crate::approval_coordinator::{
    CoordinatorError, NativeLeaseAuthority, NativeRevokeTarget, SealedPageLease, WindowIntentId,
};
use crate::scoped_approvals::{ApprovalError, Destination, HubIdentity, PurgeScope, Receipt};
use lease::{CandidateSlot, LeaseIdentity, SealedLeaseSlot};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::watch;
use uuid::Uuid;

pub(crate) use lease::{
    CandidateAttempt, HostCasConfirmation, HostCasOutcome, LeaseAuthorization, LeaseRole, LeaseUse,
    ScopedHostError, WindowBinding, WindowEvent, WindowEventReason, WindowSnapshot, WindowState,
};

struct WindowRecord {
    intent: WindowIntentId,
    binding: WindowBinding,
    approval: Option<LeaseIdentity>,
    active: Option<SealedLeaseSlot>,
    candidate: Option<CandidateSlot>,
    state: WindowState,
    host_ready: bool,
    ever_active: bool,
    operation_generation: u64,
    next_lease_generation: u64,
    last_event: Option<WindowEvent>,
    cancel_tx: watch::Sender<u64>,
}

impl WindowRecord {
    fn bump_generation(&mut self) -> u64 {
        self.operation_generation = self.operation_generation.saturating_add(1);
        let _ = self.cancel_tx.send_replace(self.operation_generation);
        self.operation_generation
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RevokedTargetFence {
    action: Uuid,
    profile_generation: u64,
    hub: HubIdentity,
    device: Uuid,
    destination: Destination,
    receipt: Receipt,
    purge_scope: PurgeScope,
}

impl RevokedTargetFence {
    fn matches_lease(&self, lease: &SealedPageLease) -> bool {
        self.action == lease.receipt().action
            && self.profile_generation == lease.connection_generation()
            && self.hub == *lease.hub()
            && self.device == lease.device()
            && self.destination == *lease.destination()
            && self.receipt == lease.receipt()
            && self.purge_scope == *lease.purge_scope()
    }
}

struct RegistryState {
    windows: BTreeMap<Uuid, WindowRecord>,
    events: Vec<WindowEvent>,
    forgotten_scopes: Vec<PurgeScope>,
    forgotten_actions: BTreeSet<Uuid>,
    revoked_targets: Vec<RevokedTargetFence>,
    dispatch_permits: BTreeMap<Uuid, BTreeSet<Uuid>>,
}

impl RegistryState {
    fn push_event(&mut self, key: Uuid, reason: WindowEventReason) -> WindowEvent {
        let record = self.windows.get_mut(&key).expect("window exists");
        let dom_retained = record.ever_active
            && matches!(
                record.state,
                WindowState::Active | WindowState::Paused | WindowState::Changed
            );
        let event = WindowEvent {
            window_intent: record.intent,
            operation_generation: record.operation_generation,
            state: record.state,
            reason,
            dom_retained,
        };
        record.last_event = Some(event.clone());
        self.events.push(event.clone());
        event
    }

    fn expire_if_needed(&mut self, key: Uuid, now: Instant) -> bool {
        let Some(record) = self.windows.get_mut(&key) else {
            return false;
        };
        if matches!(
            record.state,
            WindowState::Changed | WindowState::Concealed | WindowState::Closed
        ) {
            return false;
        }
        let active_expired = record
            .active
            .as_ref()
            .is_some_and(|slot| now >= slot.lease().lease_expires_at());
        let candidate_expired = record
            .candidate
            .as_ref()
            .is_some_and(|slot| now >= slot.lease().lease_expires_at());
        if !active_expired && !candidate_expired {
            return false;
        }
        if active_expired {
            record.active = None;
        }
        if candidate_expired {
            record.candidate = None;
        }
        record.state = WindowState::Paused;
        let _ = record.bump_generation();
        self.push_event(key, WindowEventReason::LeaseExpired);
        true
    }

    fn mark_changed_binding(&mut self, key: Uuid, reason: WindowEventReason) -> WindowEvent {
        {
            let record = self.windows.get_mut(&key).expect("window exists");
            record.active = None;
            record.candidate = None;
            record.host_ready = false;
            record.state = WindowState::Changed;
            let _ = record.bump_generation();
        }
        self.push_event(key, reason)
    }

    fn apply_authority_failure(
        &mut self,
        key: Uuid,
        error: &CoordinatorError,
    ) -> (WindowEvent, ScopedHostError) {
        let (state, reason) = match error {
            CoordinatorError::GrantExpired => {
                (WindowState::Paused, WindowEventReason::LeaseExpired)
            }
            CoordinatorError::ConnectionChanged | CoordinatorError::IdentityMismatch => {
                (WindowState::Changed, WindowEventReason::ProfileChanged)
            }
            CoordinatorError::Changed => (WindowState::Changed, WindowEventReason::BindingChanged),
            CoordinatorError::Store(
                ApprovalError::Forgotten
                | ApprovalError::ForgottenLocalOnly
                | ApprovalError::Retired,
            ) => (WindowState::Concealed, WindowEventReason::Forget),
            _ => (WindowState::Paused, WindowEventReason::AuthorityUnavailable),
        };
        {
            let record = self.windows.get_mut(&key).expect("window exists");
            record.active = None;
            record.candidate = None;
            if matches!(state, WindowState::Changed | WindowState::Concealed) {
                record.host_ready = false;
            }
            record.state = state;
            let _ = record.bump_generation();
        }
        let event = self.push_event(key, reason);
        (event, authority_error_to_host(error.clone()))
    }

    fn snapshot(&self, key: Uuid) -> Result<WindowSnapshot, ScopedHostError> {
        let record = self
            .windows
            .get(&key)
            .ok_or(ScopedHostError::WindowNotFound)?;
        Ok(WindowSnapshot {
            window_intent: record.intent,
            state: record.state,
            operation_generation: record.operation_generation,
            host_ready: record.host_ready,
            active: record.active.as_ref().map(SealedLeaseSlot::summary),
            candidate: record
                .candidate
                .as_ref()
                .map(|candidate| candidate.attempt(record.intent)),
            last_event: record
                .last_event
                .clone()
                .expect("window always has an event"),
        })
    }

    fn authorized_lease(
        &self,
        authorization: &LeaseAuthorization,
    ) -> Result<Arc<SealedPageLease>, ScopedHostError> {
        let key = authorization.window_intent().as_uuid();
        let record = self
            .windows
            .get(&key)
            .ok_or(ScopedHostError::WindowNotFound)?;
        if record.operation_generation != authorization.operation_generation() {
            return Err(ScopedHostError::AuthorizationStale);
        }
        match authorization.role() {
            LeaseRole::Active => {
                if record.state != WindowState::Active || record.candidate.is_some() {
                    return Err(ScopedHostError::AuthorizationStale);
                }
                record
                    .active
                    .as_ref()
                    .filter(|slot| slot.lease_generation() == authorization.lease_generation())
                    .map(SealedLeaseSlot::arc)
                    .ok_or(ScopedHostError::AuthorizationStale)
            }
            LeaseRole::Candidate => {
                if authorization.use_kind() != LeaseUse::Host {
                    return Err(ScopedHostError::AuthorizationWrongUse);
                }
                if record.state != WindowState::Paused {
                    return Err(ScopedHostError::AuthorizationStale);
                }
                record
                    .candidate
                    .as_ref()
                    .filter(|candidate| {
                        candidate.lease_generation() == authorization.lease_generation()
                    })
                    .map(CandidateSlot::arc)
                    .ok_or(ScopedHostError::AuthorizationStale)
            }
        }
    }
}

fn authority_error_to_host(error: CoordinatorError) -> ScopedHostError {
    match error {
        CoordinatorError::GrantExpired => ScopedHostError::LeaseExpired,
        CoordinatorError::ConnectionChanged | CoordinatorError::IdentityMismatch => {
            ScopedHostError::ProfileChanged
        }
        CoordinatorError::Changed => ScopedHostError::BindingChanged,
        other => ScopedHostError::Authority(other),
    }
}

/// Per-window native scoped lease registry. Mutexes cover only short registry
/// transitions/snapshots; async authority validation always runs after the
/// lock is released and rechecks a captured generation before committing.
struct ScopedHostRegistry {
    inner: Arc<Mutex<RegistryState>>,
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
}

impl Default for ScopedHostRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ScopedHostRegistry {
    pub(crate) fn new() -> Self {
        Self::with_clock(Instant::now)
    }

    pub(crate) fn with_clock(clock: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RegistryState {
                windows: BTreeMap::new(),
                events: Vec::new(),
                forgotten_scopes: Vec::new(),
                forgotten_actions: BTreeSet::new(),
                revoked_targets: Vec::new(),
                dispatch_permits: BTreeMap::new(),
            })),
            clock: Arc::new(clock),
        }
    }

    fn now(&self) -> Instant {
        (self.clock)()
    }

    pub(crate) fn open_window(
        &self,
        window_intent: WindowIntentId,
        binding: WindowBinding,
    ) -> Result<WindowSnapshot, ScopedHostError> {
        let key = window_intent.as_uuid();
        if key.is_nil() {
            return Err(ScopedHostError::InvalidBinding);
        }
        let mut state = self.inner.lock().expect("scoped host registry");
        if state.windows.contains_key(&key) {
            return Err(ScopedHostError::WindowExists);
        }
        let (cancel_tx, _) = watch::channel(1);
        let record = WindowRecord {
            intent: window_intent,
            binding,
            approval: None,
            active: None,
            candidate: None,
            state: WindowState::New,
            host_ready: false,
            ever_active: false,
            operation_generation: 1,
            next_lease_generation: 0,
            last_event: None,
            cancel_tx,
        };
        state.windows.insert(key, record);
        state.push_event(key, WindowEventReason::Created);
        state.snapshot(key)
    }

    pub(crate) fn mark_host_ready(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError> {
        let key = window_intent.as_uuid();
        let now = self.now();
        let mut state = self.inner.lock().expect("scoped host registry");
        let _ = state.expire_if_needed(key, now);
        let record = state
            .windows
            .get_mut(&key)
            .ok_or(ScopedHostError::WindowNotFound)?;
        match record.state {
            WindowState::Closed => return Err(ScopedHostError::WindowClosed),
            WindowState::Changed | WindowState::Concealed => {
                return Err(ScopedHostError::InvalidState);
            }
            WindowState::New | WindowState::Active | WindowState::Paused => {}
        }
        record.host_ready = true;
        Ok(state.push_event(key, WindowEventReason::HostReady))
    }

    pub(crate) async fn prepare_candidate(
        &self,
        authority: &dyn NativeLeaseAuthority,
        window_intent: WindowIntentId,
        lease: SealedPageLease,
    ) -> Result<CandidateAttempt, ScopedHostError> {
        if lease.window_intent() != window_intent {
            return Err(ScopedHostError::WrongWindow);
        }
        let key = window_intent.as_uuid();
        let now = self.now();
        let (fence, initial, lease_arc) = {
            let mut state = self.inner.lock().expect("scoped host registry");
            if state.expire_if_needed(key, now) {
                return Err(ScopedHostError::LeaseExpired);
            }
            let forgotten = state.forgotten_actions.contains(&lease.receipt().action)
                || state
                    .forgotten_scopes
                    .iter()
                    .any(|scope| scope == lease.purge_scope())
                || state
                    .revoked_targets
                    .iter()
                    .any(|target| target.matches_lease(&lease));
            let Some((record_state, binding_match, approval_matches)) =
                state.windows.get(&key).map(|record| {
                    (
                        record.state,
                        record.binding.matches_lease(&lease),
                        record
                            .approval
                            .as_ref()
                            .is_none_or(|identity| identity.matches_lease(&lease)),
                    )
                })
            else {
                return Err(ScopedHostError::WindowNotFound);
            };
            if record_state == WindowState::Closed {
                return Err(ScopedHostError::WindowClosed);
            }
            let claim_error = binding_match
                .err()
                .or((!approval_matches).then_some(ScopedHostError::BindingChanged));
            if let Some(error) = claim_error {
                // A mismatched claim over a retired scope (or against an
                // already blocked window) must not mutate the window,
                // generation or event queue. Ordinary changed bindings retain
                // the existing Changed fence semantics.
                if forgotten
                    || matches!(record_state, WindowState::Changed | WindowState::Concealed)
                {
                    return Err(error);
                }
                let reason = if error == ScopedHostError::ProfileChanged {
                    WindowEventReason::ProfileChanged
                } else {
                    WindowEventReason::BindingChanged
                };
                let _ = state.mark_changed_binding(key, reason);
                return Err(error);
            }
            if forgotten {
                if record_state != WindowState::Concealed {
                    let record = state.windows.get_mut(&key).expect("window exists");
                    record.active = None;
                    record.candidate = None;
                    record.host_ready = false;
                    record.state = WindowState::Concealed;
                    let _ = record.bump_generation();
                    let _ = state.push_event(key, WindowEventReason::Forget);
                }
                return Err(ScopedHostError::ScopeForgotten);
            }
            if matches!(record_state, WindowState::Changed | WindowState::Concealed) {
                return Err(ScopedHostError::InvalidState);
            }
            let record = state
                .windows
                .get_mut(&key)
                .ok_or(ScopedHostError::WindowNotFound)?;
            if record.candidate.is_some() {
                return Err(ScopedHostError::CandidatePending);
            }
            if now >= lease.lease_expires_at() {
                return Err(ScopedHostError::LeaseExpired);
            }
            if record.approval.is_none() {
                // Claim the exact approval identity/scope before the authority
                // await so synchronous Forget can fence this in-flight first
                // preparation and no later caller can retarget the record.
                record.approval = Some(LeaseIdentity::from_lease(&lease));
            }
            let fence = record.operation_generation;
            let initial = !record.ever_active;
            let lease_arc = Arc::new(lease);
            (fence, initial, lease_arc)
        };

        if let Err(error) = authority.validate_native_lease(lease_arc.as_ref()).await {
            let mut state = self.inner.lock().expect("scoped host registry");
            let Some(record) = state.windows.get(&key) else {
                return Err(ScopedHostError::WindowNotFound);
            };
            if record.operation_generation != fence {
                return Err(ScopedHostError::StaleCandidate);
            }
            let (_, host_error) = state.apply_authority_failure(key, &error);
            return Err(host_error);
        }

        let now = self.now();
        let mut state = self.inner.lock().expect("scoped host registry");
        if state.expire_if_needed(key, now) {
            return Err(ScopedHostError::LeaseExpired);
        }
        let record = state
            .windows
            .get_mut(&key)
            .ok_or(ScopedHostError::WindowNotFound)?;
        if record.operation_generation != fence {
            return Err(ScopedHostError::StaleCandidate);
        }
        if matches!(
            record.state,
            WindowState::Closed | WindowState::Changed | WindowState::Concealed
        ) {
            return Err(ScopedHostError::InvalidState);
        }
        if record.candidate.is_some() {
            return Err(ScopedHostError::CandidatePending);
        }
        if now >= lease_arc.lease_expires_at() {
            record.state = WindowState::Paused;
            let _ = record.bump_generation();
            let _ = state.push_event(key, WindowEventReason::LeaseExpired);
            return Err(ScopedHostError::LeaseExpired);
        }
        let attempt_generation = record.bump_generation();
        record.next_lease_generation = record.next_lease_generation.saturating_add(1);
        let lease_generation = record.next_lease_generation;
        record.candidate = Some(CandidateSlot::new(
            lease_arc,
            lease_generation,
            attempt_generation,
            initial,
        ));
        record.state = WindowState::Paused;
        let _ = state.push_event(key, WindowEventReason::CandidatePrepared);
        let attempt = state
            .windows
            .get(&key)
            .expect("window exists")
            .candidate
            .as_ref()
            .expect("candidate exists")
            .attempt(window_intent);
        Ok(attempt)
    }

    pub(crate) fn suspend_window(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError> {
        let key = window_intent.as_uuid();
        let mut state = self.inner.lock().expect("scoped host registry");
        let record = state
            .windows
            .get_mut(&key)
            .ok_or(ScopedHostError::WindowNotFound)?;
        match record.state {
            WindowState::Closed => return Err(ScopedHostError::WindowClosed),
            WindowState::Changed | WindowState::Concealed => {
                return Err(ScopedHostError::InvalidState);
            }
            WindowState::New | WindowState::Active | WindowState::Paused => {}
        }
        record.candidate = None;
        record.state = WindowState::Paused;
        let _ = record.bump_generation();
        Ok(state.push_event(key, WindowEventReason::Suspended))
    }

    pub(crate) async fn activate_initial(
        &self,
        authority: &dyn NativeLeaseAuthority,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> Result<WindowEvent, ScopedHostError> {
        self.activate_internal(authority, window_intent, confirmation, true)
            .await
    }

    pub(crate) async fn activate_candidate(
        &self,
        authority: &dyn NativeLeaseAuthority,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> Result<WindowEvent, ScopedHostError> {
        self.activate_internal(authority, window_intent, confirmation, false)
            .await
    }

    async fn activate_internal(
        &self,
        authority: &dyn NativeLeaseAuthority,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
        initial_activation: bool,
    ) -> Result<WindowEvent, ScopedHostError> {
        if confirmation.window_intent != window_intent {
            return Err(ScopedHostError::WrongWindowAck);
        }
        if confirmation.outcome != HostCasOutcome::Authorized {
            return Err(ScopedHostError::InvalidState);
        }
        let key = window_intent.as_uuid();
        let now = self.now();
        let (fence, lease_arc, lease_generation, initial_slot) = {
            let mut state = self.inner.lock().expect("scoped host registry");
            let expired = state.expire_if_needed(key, now);
            let record = state
                .windows
                .get(&key)
                .ok_or(ScopedHostError::WindowNotFound)?;
            if expired && record.candidate.is_none() {
                return Err(ScopedHostError::LeaseExpired);
            }
            match record.state {
                WindowState::Closed => return Err(ScopedHostError::WindowClosed),
                WindowState::Changed | WindowState::Concealed => {
                    return Err(ScopedHostError::InvalidState);
                }
                WindowState::New | WindowState::Active | WindowState::Paused => {}
            }
            if !record.host_ready {
                return Err(ScopedHostError::HostNotReady);
            }
            if initial_activation {
                if record.ever_active || record.active.is_some() {
                    return Err(ScopedHostError::AlreadyActivated);
                }
            } else if !record.ever_active {
                return Err(ScopedHostError::InitialActivationRequired);
            }
            let candidate = record
                .candidate
                .as_ref()
                .ok_or(ScopedHostError::NoCandidate)?;
            if candidate.initial() != initial_activation {
                return Err(ScopedHostError::StaleCandidate);
            }
            if candidate.attempt_generation() != confirmation.attempt_generation {
                return Err(ScopedHostError::StaleCandidate);
            }
            if candidate.lease().session_revision() != confirmation.session_revision {
                return Err(ScopedHostError::CasRevisionMismatch);
            }
            if *candidate.lease().purge_scope() != confirmation.purge_scope {
                return Err(ScopedHostError::CasScopeMismatch);
            }
            (
                record.operation_generation,
                candidate.arc(),
                candidate.lease_generation(),
                candidate.initial(),
            )
        };

        if let Err(error) = authority.validate_native_lease(lease_arc.as_ref()).await {
            let mut state = self.inner.lock().expect("scoped host registry");
            let Some(record) = state.windows.get(&key) else {
                return Err(ScopedHostError::WindowNotFound);
            };
            if record.operation_generation != fence {
                return Err(ScopedHostError::StaleCandidate);
            }
            let (_, host_error) = state.apply_authority_failure(key, &error);
            return Err(host_error);
        }

        let now = self.now();
        let mut state = self.inner.lock().expect("scoped host registry");
        if state.expire_if_needed(key, now) {
            return Err(ScopedHostError::LeaseExpired);
        }
        let record = state
            .windows
            .get_mut(&key)
            .ok_or(ScopedHostError::WindowNotFound)?;
        if record.operation_generation != fence {
            return Err(ScopedHostError::StaleCandidate);
        }
        let candidate_still_matches = record.candidate.as_ref().is_some_and(|candidate| {
            candidate.attempt_generation() == confirmation.attempt_generation
                && candidate.lease_generation() == lease_generation
                && candidate.initial() == initial_slot
        });
        if !candidate_still_matches || record.state != WindowState::Paused || !record.host_ready {
            return Err(ScopedHostError::StaleCandidate);
        }
        if initial_activation && (record.ever_active || record.active.is_some())
            || !initial_activation && !record.ever_active
        {
            return Err(ScopedHostError::StaleCandidate);
        }
        let candidate = record
            .candidate
            .take()
            .ok_or(ScopedHostError::NoCandidate)?;
        record.active = Some(SealedLeaseSlot::new(
            candidate.arc(),
            candidate.lease_generation(),
        ));
        record.ever_active = true;
        record.state = WindowState::Active;
        let _ = record.bump_generation();
        let reason = if initial_activation {
            WindowEventReason::InitialActivated
        } else {
            WindowEventReason::CandidateActivated
        };
        Ok(state.push_event(key, reason))
    }

    pub(crate) fn reject_candidate(
        &self,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> Result<WindowEvent, ScopedHostError> {
        if confirmation.window_intent != window_intent {
            return Err(ScopedHostError::WrongWindowAck);
        }
        if confirmation.outcome == HostCasOutcome::Authorized {
            return Err(ScopedHostError::InvalidState);
        }
        let key = window_intent.as_uuid();
        let now = self.now();
        let mut state = self.inner.lock().expect("scoped host registry");
        let expired = state.expire_if_needed(key, now);
        let record = state
            .windows
            .get_mut(&key)
            .ok_or(ScopedHostError::WindowNotFound)?;
        let Some(candidate) = record.candidate.as_ref() else {
            return Err(if expired {
                ScopedHostError::LeaseExpired
            } else {
                ScopedHostError::StaleCandidate
            });
        };
        if candidate.attempt_generation() != confirmation.attempt_generation {
            return Err(ScopedHostError::StaleCandidate);
        }
        if candidate.lease().session_revision() != confirmation.session_revision {
            return Err(ScopedHostError::CasRevisionMismatch);
        }
        if *candidate.lease().purge_scope() != confirmation.purge_scope {
            return Err(ScopedHostError::CasScopeMismatch);
        }
        record.candidate = None;
        let reason = match confirmation.outcome {
            HostCasOutcome::Changed => {
                record.active = None;
                record.host_ready = false;
                record.state = WindowState::Changed;
                WindowEventReason::CasChanged
            }
            HostCasOutcome::Paused => {
                record.state = WindowState::Paused;
                WindowEventReason::CandidateRejected
            }
            HostCasOutcome::Authorized => unreachable!(),
        };
        let _ = record.bump_generation();
        Ok(state.push_event(key, reason))
    }

    pub(crate) fn profile_changed(&self, new_generation: u64) -> Vec<WindowEvent> {
        let mut state = self.inner.lock().expect("scoped host registry");
        let keys: Vec<Uuid> = state
            .windows
            .iter()
            .filter_map(|(key, record)| {
                (record.binding.profile_generation != new_generation
                    && !matches!(
                        record.state,
                        WindowState::Closed | WindowState::Concealed | WindowState::Changed
                    ))
                .then_some(*key)
            })
            .collect();
        Self::fence_connection_windows(&mut state, keys)
    }

    /// Synchronously fence every open window on loss/change of the verified
    /// local connection identity when generation alone is insufficient.
    pub(crate) fn connection_changed(&self) -> Vec<WindowEvent> {
        let mut state = self.inner.lock().expect("scoped host registry");
        let keys: Vec<Uuid> = state
            .windows
            .iter()
            .filter_map(|(key, record)| {
                (!matches!(
                    record.state,
                    WindowState::Closed | WindowState::Concealed | WindowState::Changed
                ))
                .then_some(*key)
            })
            .collect();
        Self::fence_connection_windows(&mut state, keys)
    }

    fn fence_connection_windows(state: &mut RegistryState, keys: Vec<Uuid>) -> Vec<WindowEvent> {
        let mut events = Vec::new();
        for key in keys {
            {
                let record = state.windows.get_mut(&key).expect("window exists");
                record.active = None;
                record.candidate = None;
                record.host_ready = false;
                record.state = WindowState::Changed;
                let _ = record.bump_generation();
            }
            events.push(state.push_event(key, WindowEventReason::ProfileChanged));
        }
        events
    }

    /// Reversibly cancel in-flight permits/candidates for an approval action
    /// while an uncertain coordinator operation (revoke/reconcile) is checked.
    /// Windows stay copyable in Paused state and no permanent forgotten action
    /// or scope marker is recorded; a later verified candidate can reattach.
    pub(crate) fn suspend_action(&self, action: Uuid) -> Vec<WindowEvent> {
        self.suspend_action_matching(action, None)
    }

    pub(crate) fn suspend_action_profile(
        &self,
        action: Uuid,
        profile_generation: u64,
    ) -> Vec<WindowEvent> {
        self.suspend_action_matching(action, Some(profile_generation))
    }

    fn suspend_action_matching(
        &self,
        action: Uuid,
        profile_generation: Option<u64>,
    ) -> Vec<WindowEvent> {
        let mut state = self.inner.lock().expect("scoped host registry");
        let keys: Vec<Uuid> = state
            .windows
            .iter()
            .filter_map(|(key, record)| {
                (record.binding.action == action
                    || record
                        .approval
                        .as_ref()
                        .is_some_and(|identity| identity.receipt.action == action))
                .then_some(*key)
            })
            .filter(|key| {
                let record = state.windows.get(key).expect("window exists");
                !matches!(
                    record.state,
                    WindowState::Closed | WindowState::Concealed | WindowState::Changed
                ) && profile_generation
                    .is_none_or(|generation| record.binding.profile_generation == generation)
            })
            .collect();
        let mut events = Vec::new();
        for key in keys {
            {
                let record = state.windows.get_mut(&key).expect("window exists");
                record.candidate = None;
                record.state = WindowState::Paused;
                let _ = record.bump_generation();
            }
            events.push(state.push_event(key, WindowEventReason::Suspended));
        }
        events
    }

    /// Post-result fence for a proven successful hub revoke. Windows matching
    /// the exact captured action/profile/identity are terminally fenced when
    /// local authority proof is exact; other same-binding windows are only
    /// reversibly suspended. Different actions/profiles remain untouched.
    pub(crate) fn fence_revoked_target(
        &self,
        target: &NativeRevokeTarget,
        exact_authority: bool,
    ) -> Vec<WindowEvent> {
        let mut state = self.inner.lock().expect("scoped host registry");
        let exact_scope = exact_authority
            .then(|| target.purge_scope.clone())
            .flatten();
        if let Some(scope) = &exact_scope {
            let fence = RevokedTargetFence {
                action: target.action,
                profile_generation: target.profile_generation,
                hub: target.hub.clone(),
                device: target.device,
                destination: target.destination.clone(),
                receipt: target.receipt,
                purge_scope: scope.clone(),
            };
            if !state.revoked_targets.contains(&fence) {
                state.revoked_targets.push(fence);
            }
        }
        let keys: Vec<Uuid> = state
            .windows
            .iter()
            .filter_map(|(key, record)| {
                let binding = &record.binding;
                (binding.action == target.action
                    && binding.profile_generation == target.profile_generation
                    && binding.hub == target.hub
                    && binding.device == target.device
                    && binding.destination == target.destination)
                    .then_some(*key)
            })
            .collect();
        let mut events = Vec::new();
        for key in keys {
            let (closed, exact) = {
                let record = state.windows.get(&key).expect("window exists");
                (
                    record.state == WindowState::Closed,
                    exact_scope.as_ref().is_some_and(|scope| {
                        record.approval.as_ref().is_some_and(|identity| {
                            identity.receipt == target.receipt && identity.purge_scope == *scope
                        })
                    }),
                )
            };
            if closed {
                continue;
            }
            {
                let record = state.windows.get_mut(&key).expect("window exists");
                if exact {
                    if record.state != WindowState::Concealed {
                        record.active = None;
                        record.candidate = None;
                        record.host_ready = false;
                        record.state = WindowState::Concealed;
                        let _ = record.bump_generation();
                        events.push(state.push_event(key, WindowEventReason::Forget));
                        continue;
                    }
                } else if !matches!(record.state, WindowState::Concealed | WindowState::Changed) {
                    record.candidate = None;
                    record.state = WindowState::Paused;
                    let _ = record.bump_generation();
                    events.push(state.push_event(key, WindowEventReason::Suspended));
                }
            }
        }
        events
    }

    /// Synchronously fence every window bound/claimed to an approval action
    /// before explicit D012 Forget or proven revocation. Records a permanent
    /// action fence so late/new candidates for that action cannot install.
    pub(crate) fn fence_forget_action(&self, action: Uuid) -> Vec<WindowEvent> {
        let mut state = self.inner.lock().expect("scoped host registry");
        state.forgotten_actions.insert(action);
        let keys: Vec<Uuid> = state
            .windows
            .iter()
            .filter_map(|(key, record)| {
                (record.binding.action == action
                    || record
                        .approval
                        .as_ref()
                        .is_some_and(|identity| identity.receipt.action == action))
                .then_some(*key)
            })
            .collect();
        let mut events = Vec::new();
        for key in keys {
            let (should_emit, scope) = {
                let record = state.windows.get_mut(&key).expect("window exists");
                if matches!(record.state, WindowState::Closed | WindowState::Concealed) {
                    (
                        false,
                        record
                            .approval
                            .as_ref()
                            .map(|identity| identity.purge_scope.clone()),
                    )
                } else {
                    let scope = record
                        .approval
                        .as_ref()
                        .map(|identity| identity.purge_scope.clone());
                    record.active = None;
                    record.candidate = None;
                    record.host_ready = false;
                    record.state = WindowState::Concealed;
                    let _ = record.bump_generation();
                    (true, scope)
                }
            };
            if let Some(scope) = scope
                && !state
                    .forgotten_scopes
                    .iter()
                    .any(|forgotten| forgotten == &scope)
            {
                state.forgotten_scopes.push(scope);
            }
            if should_emit {
                events.push(state.push_event(key, WindowEventReason::Forget));
            }
        }
        events
    }

    pub(crate) fn fence_forget_scope(&self, scope: &PurgeScope) -> Vec<WindowEvent> {
        let mut state = self.inner.lock().expect("scoped host registry");
        if !state
            .forgotten_scopes
            .iter()
            .any(|forgotten| forgotten == scope)
        {
            state.forgotten_scopes.push(scope.clone());
        }
        let keys: Vec<Uuid> = state
            .windows
            .iter()
            .filter_map(|(key, record)| {
                (record
                    .approval
                    .as_ref()
                    .is_some_and(|identity| identity.purge_scope == *scope)
                    && !matches!(record.state, WindowState::Closed | WindowState::Concealed))
                .then_some(*key)
            })
            .collect();
        let mut events = Vec::new();
        for key in keys {
            {
                let record = state.windows.get_mut(&key).expect("window exists");
                let action = record.binding.action;
                record.active = None;
                record.candidate = None;
                record.host_ready = false;
                record.state = WindowState::Concealed;
                let _ = record.bump_generation();
                state.forgotten_actions.insert(action);
            }
            events.push(state.push_event(key, WindowEventReason::Forget));
        }
        events
    }

    /// Post-activation lifecycle fence for an explicit changed state (for
    /// example a JS adoption/commit failure after native activation). Clears
    /// active/candidate authority and emits one Changed event; an already
    /// Changed window is idempotent. Different windows are untouched.
    pub(crate) fn fence_window_changed(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError> {
        let key = window_intent.as_uuid();
        let mut state = self.inner.lock().expect("scoped host registry");
        let record = state
            .windows
            .get(&key)
            .ok_or(ScopedHostError::WindowNotFound)?;
        match record.state {
            WindowState::Closed => return Err(ScopedHostError::WindowClosed),
            WindowState::Changed => {
                return Ok(record
                    .last_event
                    .clone()
                    .expect("window always has an event"));
            }
            WindowState::Concealed => return Err(ScopedHostError::InvalidState),
            WindowState::New | WindowState::Active | WindowState::Paused => {}
        }
        Ok(state.mark_changed_binding(key, WindowEventReason::CasChanged))
    }

    pub(crate) fn close_window(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError> {
        let key = window_intent.as_uuid();
        let mut state = self.inner.lock().expect("scoped host registry");
        let record = state
            .windows
            .get_mut(&key)
            .ok_or(ScopedHostError::WindowNotFound)?;
        if record.state == WindowState::Closed {
            return Ok(record.last_event.clone().expect("window has event"));
        }
        record.active = None;
        record.candidate = None;
        record.host_ready = false;
        record.state = WindowState::Closed;
        let _ = record.bump_generation();
        Ok(state.push_event(key, WindowEventReason::Closed))
    }

    pub(crate) async fn authorize_request(
        &self,
        authority: &dyn NativeLeaseAuthority,
        window_intent: WindowIntentId,
        use_kind: LeaseUse,
    ) -> Result<LeaseAuthorization, ScopedHostError> {
        let key = window_intent.as_uuid();
        let now = self.now();
        let (fence, role, lease_generation, lease_arc) = {
            let mut state = self.inner.lock().expect("scoped host registry");
            let expired = state.expire_if_needed(key, now);
            let record = state
                .windows
                .get(&key)
                .ok_or(ScopedHostError::WindowNotFound)?;
            if expired
                && !(use_kind == LeaseUse::Host
                    && record.state == WindowState::Paused
                    && record.candidate.is_some())
            {
                return Err(ScopedHostError::LeaseExpired);
            }
            match (use_kind, record.state) {
                (LeaseUse::Host, WindowState::Active)
                    if record.candidate.is_none() && record.active.is_some() =>
                {
                    let active = record.active.as_ref().expect("active checked");
                    (
                        record.operation_generation,
                        LeaseRole::Active,
                        active.lease_generation(),
                        active.arc(),
                    )
                }
                (LeaseUse::Host, WindowState::Paused) if record.candidate.is_some() => {
                    let candidate = record.candidate.as_ref().expect("candidate checked");
                    (
                        record.operation_generation,
                        LeaseRole::Candidate,
                        candidate.lease_generation(),
                        candidate.arc(),
                    )
                }
                (LeaseUse::Module, WindowState::Paused) if record.candidate.is_some() => {
                    return Err(ScopedHostError::AuthorizationWrongUse);
                }
                (LeaseUse::Module, WindowState::Active)
                    if record.candidate.is_none() && record.active.is_some() =>
                {
                    let active = record.active.as_ref().expect("active checked");
                    (
                        record.operation_generation,
                        LeaseRole::Active,
                        active.lease_generation(),
                        active.arc(),
                    )
                }
                _ => return Err(ScopedHostError::RequestDenied),
            }
        };

        if let Err(error) = authority.validate_native_lease(lease_arc.as_ref()).await {
            let mut state = self.inner.lock().expect("scoped host registry");
            let Some(record) = state.windows.get(&key) else {
                return Err(ScopedHostError::WindowNotFound);
            };
            if record.operation_generation != fence {
                return Err(ScopedHostError::AuthorizationStale);
            }
            let (_, host_error) = state.apply_authority_failure(key, &error);
            return Err(host_error);
        }

        let now = self.now();
        let mut state = self.inner.lock().expect("scoped host registry");
        if state.expire_if_needed(key, now) {
            return Err(ScopedHostError::LeaseExpired);
        }
        let record = state
            .windows
            .get(&key)
            .ok_or(ScopedHostError::WindowNotFound)?;
        if record.operation_generation != fence {
            return Err(ScopedHostError::AuthorizationStale);
        }
        let still_matches = match role {
            LeaseRole::Active => {
                record.state == WindowState::Active
                    && record.candidate.is_none()
                    && record
                        .active
                        .as_ref()
                        .is_some_and(|slot| slot.lease_generation() == lease_generation)
            }
            LeaseRole::Candidate => {
                record.state == WindowState::Paused
                    && record
                        .candidate
                        .as_ref()
                        .is_some_and(|candidate| candidate.lease_generation() == lease_generation)
            }
        };
        if !still_matches {
            return Err(ScopedHostError::AuthorizationStale);
        }
        Ok(LeaseAuthorization::new(
            window_intent,
            fence,
            lease_generation,
            role,
            use_kind,
        ))
    }

    pub(crate) async fn validate_authorization(
        &self,
        authority: &dyn NativeLeaseAuthority,
        authorization: &LeaseAuthorization,
    ) -> Result<(), ScopedHostError> {
        let key = authorization.window_intent().as_uuid();
        let now = self.now();
        let lease_arc = {
            let mut state = self.inner.lock().expect("scoped host registry");
            if state.expire_if_needed(key, now) {
                return Err(ScopedHostError::LeaseExpired);
            }
            state.authorized_lease(authorization)?
        };
        if let Err(error) = authority.validate_native_lease(lease_arc.as_ref()).await {
            let mut state = self.inner.lock().expect("scoped host registry");
            let Some(record) = state.windows.get(&key) else {
                return Err(ScopedHostError::WindowNotFound);
            };
            if record.operation_generation != authorization.operation_generation() {
                return Err(ScopedHostError::AuthorizationStale);
            }
            let (_, host_error) = state.apply_authority_failure(key, &error);
            return Err(host_error);
        }
        let now = self.now();
        let mut state = self.inner.lock().expect("scoped host registry");
        if state.expire_if_needed(key, now) {
            return Err(ScopedHostError::LeaseExpired);
        }
        let _ = state.authorized_lease(authorization)?;
        Ok(())
    }

    pub(crate) fn window_snapshot(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowSnapshot, ScopedHostError> {
        let key = window_intent.as_uuid();
        let now = self.now();
        let mut state = self.inner.lock().expect("scoped host registry");
        let _ = state.expire_if_needed(key, now);
        state.snapshot(key)
    }

    pub(crate) fn drain_events(&self) -> Vec<WindowEvent> {
        let mut state = self.inner.lock().expect("scoped host registry");
        std::mem::take(&mut state.events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval_coordinator::tests::HostLeaseAuthorityFixture;
    use crate::approval_coordinator::{
        CoordFuture, CoordinatorError, NativeLeaseAuthority, SealedPageLease, WindowIntentId,
    };
    use std::sync::Mutex as StdMutex;
    use std::time::Duration;
    use tokio::sync::oneshot;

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

    /// Holds completion only after the underlying real coordinator authority
    /// check has resolved, so tests can fence after a computed Ok result but
    /// before the caller observes/commits it.
    struct ResolvedControlledAuthority {
        inner: Arc<HostLeaseAuthorityFixture>,
        gate: StdMutex<Option<AuthorityGate>>,
    }

    impl NativeLeaseAuthority for ResolvedControlledAuthority {
        fn validate_native_lease<'a>(
            &'a self,
            lease: &'a SealedPageLease,
        ) -> CoordFuture<'a, Result<(), CoordinatorError>> {
            let gate = self.gate.lock().unwrap().take();
            let inner = self.inner.clone();
            Box::pin(async move {
                let result = inner.validate_native_lease(lease).await;
                if let Some(gate) = gate {
                    if let Some(entered) = gate.entered {
                        let _ = entered.send(());
                    }
                    if let Some(release) = gate.release {
                        let _ = release.await;
                    }
                }
                result
            })
        }
    }

    fn resolved_controlled_authority(
        inner: Arc<HostLeaseAuthorityFixture>,
    ) -> (
        Arc<ResolvedControlledAuthority>,
        oneshot::Receiver<()>,
        oneshot::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        (
            Arc::new(ResolvedControlledAuthority {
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

    fn confirmation(attempt: &CandidateAttempt, outcome: HostCasOutcome) -> HostCasConfirmation {
        HostCasConfirmation {
            window_intent: attempt.window_intent,
            attempt_generation: attempt.attempt_generation,
            session_revision: attempt.session_revision.clone(),
            purge_scope: attempt.purge_scope.clone(),
            outcome,
        }
    }

    async fn activate_initial_lease(
        registry: &ScopedHostRegistry,
        authority: &dyn NativeLeaseAuthority,
        lease: SealedPageLease,
    ) -> (WindowIntentId, CandidateAttempt) {
        let intent = lease.window_intent();
        let binding = WindowBinding::from_lease(&lease);
        registry.open_window(intent, binding).unwrap();
        let attempt = registry
            .prepare_candidate(authority, intent, lease)
            .await
            .unwrap();
        assert!(attempt.initial);
        registry.mark_host_ready(intent).unwrap();
        let event = registry
            .activate_initial(
                authority,
                intent,
                confirmation(&attempt, HostCasOutcome::Authorized),
            )
            .await
            .unwrap();
        assert_eq!(event.state, WindowState::Active);
        (intent, attempt)
    }

    #[tokio::test]
    async fn actual_proof_initial_activation_host_ready_barrier_and_request_auth() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let sealed_cookie = lease.native_page_cookie().to_owned();
        let cookie_token = sealed_cookie
            .strip_prefix("orqella_app_access=")
            .unwrap()
            .to_owned();
        let binding = WindowBinding::from_lease(&lease);
        let registry = ScopedHostRegistry::new();

        let snapshot = registry.open_window(intent, binding).unwrap();
        assert_eq!(snapshot.state, WindowState::New);
        assert!(!snapshot.host_ready);
        assert_eq!(
            registry
                .open_window(intent, WindowBinding::from_lease(&lease))
                .map(|_| ()),
            Err(ScopedHostError::WindowExists)
        );

        let attempt = registry
            .prepare_candidate(fixture.as_ref(), intent, lease)
            .await
            .unwrap();
        assert!(attempt.initial);
        assert_eq!(attempt.window_intent, intent);
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        assert!(snapshot.candidate.is_some());
        assert!(snapshot.active.is_none());
        assert_eq!(
            registry
                .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationWrongUse)
        );
        let candidate_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Host)
            .await
            .unwrap();
        assert_eq!(candidate_auth.role(), LeaseRole::Candidate);
        assert_eq!(candidate_auth.lease_generation(), attempt.lease_generation);
        assert!(!format!("{snapshot:?} {attempt:?} {candidate_auth:?}").contains(&cookie_token));
        assert!(
            !format!("{snapshot:?} {attempt:?} {candidate_auth:?}").contains("orqella_app_access")
        );
        registry
            .validate_authorization(fixture.as_ref(), &candidate_auth)
            .await
            .unwrap();

        let valid_ack = confirmation(&attempt, HostCasOutcome::Authorized);
        assert_eq!(
            registry
                .activate_initial(fixture.as_ref(), intent, valid_ack.clone())
                .await
                .map(|_| ()),
            Err(ScopedHostError::HostNotReady)
        );
        assert_eq!(
            registry
                .window_snapshot(intent)
                .unwrap()
                .candidate
                .unwrap()
                .attempt_generation,
            attempt.attempt_generation
        );
        let ready = registry.mark_host_ready(intent).unwrap();
        assert_eq!(ready.reason, WindowEventReason::HostReady);
        assert!(registry.window_snapshot(intent).unwrap().host_ready);

        // Renewal activation cannot be used for the initial empty window.
        assert_eq!(
            registry
                .activate_candidate(fixture.as_ref(), intent, valid_ack.clone())
                .await
                .map(|_| ()),
            Err(ScopedHostError::InitialActivationRequired)
        );
        let mut wrong_revision = valid_ack.clone();
        wrong_revision.session_revision = "0".repeat(64);
        assert_eq!(
            registry
                .activate_initial(fixture.as_ref(), intent, wrong_revision)
                .await
                .map(|_| ()),
            Err(ScopedHostError::CasRevisionMismatch)
        );
        let mut wrong_scope = valid_ack.clone();
        wrong_scope.purge_scope.generation = Uuid::new_v4();
        assert_eq!(
            registry
                .activate_initial(fixture.as_ref(), intent, wrong_scope)
                .await
                .map(|_| ()),
            Err(ScopedHostError::CasScopeMismatch)
        );
        let event = registry
            .activate_initial(fixture.as_ref(), intent, valid_ack)
            .await
            .unwrap();
        assert_eq!(event.state, WindowState::Active);
        assert_eq!(event.reason, WindowEventReason::InitialActivated);
        assert!(event.dom_retained);
        let snapshot = registry.window_snapshot(intent).unwrap();
        let active = snapshot.active.unwrap();
        assert_eq!(active.lease_generation, attempt.lease_generation);
        assert_eq!(active.purge_scope, attempt.purge_scope);
        assert!(snapshot.candidate.is_none());
        assert_eq!(
            registry
                .validate_authorization(fixture.as_ref(), &candidate_auth)
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationStale)
        );
        let module_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        assert_eq!(module_auth.role(), LeaseRole::Active);
        registry
            .validate_authorization(fixture.as_ref(), &module_auth)
            .await
            .unwrap();
        let host_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Host)
            .await
            .unwrap();
        registry
            .validate_authorization(fixture.as_ref(), &host_auth)
            .await
            .unwrap();

        let events = registry.drain_events();
        assert_eq!(
            events.iter().map(|event| event.reason).collect::<Vec<_>>(),
            vec![
                WindowEventReason::Created,
                WindowEventReason::CandidatePrepared,
                WindowEventReason::HostReady,
                WindowEventReason::InitialActivated,
            ]
        );
        let closed = registry.close_window(intent).unwrap();
        assert_eq!(closed.state, WindowState::Closed);
        assert!(!closed.dom_retained);
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Closed);
        assert!(snapshot.active.is_none());
        assert!(snapshot.candidate.is_none());
        assert_eq!(
            registry
                .validate_authorization(fixture.as_ref(), &module_auth)
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationStale)
        );
        fixture.stop().await;
    }

    #[tokio::test]
    async fn candidate_prepare_race_and_stale_cas_ack_cannot_activate() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let first = fixture.lease_for(action, intent).await;
        let second = fixture.lease_for(action, intent).await;
        let registry = Arc::new(ScopedHostRegistry::new());
        registry
            .open_window(intent, WindowBinding::from_lease(&first))
            .unwrap();
        let (controlled, entered_rx, release_tx) = controlled_authority(fixture.clone());
        let task_registry = registry.clone();
        let task_authority = controlled.clone();
        let first_task = tokio::spawn(async move {
            task_registry
                .prepare_candidate(task_authority.as_ref(), intent, first)
                .await
        });
        entered_rx.await.unwrap();
        // The second registration wins while the first authority wait is held;
        // the first completion becomes stale and must not overwrite it.
        let second_attempt = registry
            .prepare_candidate(fixture.as_ref(), intent, second)
            .await
            .unwrap();
        let _ = release_tx.send(());
        assert_eq!(
            first_task.await.unwrap().map(|_| ()),
            Err(ScopedHostError::StaleCandidate)
        );
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(
            snapshot.candidate.unwrap().lease_generation,
            second_attempt.lease_generation
        );

        registry.mark_host_ready(intent).unwrap();
        let initial = registry
            .activate_initial(
                fixture.as_ref(),
                intent,
                confirmation(&second_attempt, HostCasOutcome::Authorized),
            )
            .await
            .unwrap();
        assert_eq!(initial.state, WindowState::Active);
        let old_module_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();

        // Stale CAS attempt after suspend + new candidate does not activate.
        let old_candidate_lease = fixture.lease_for(action, intent).await;
        let old_attempt = registry
            .prepare_candidate(fixture.as_ref(), intent, old_candidate_lease)
            .await
            .unwrap();
        assert_eq!(
            registry
                .validate_authorization(fixture.as_ref(), &old_module_auth)
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationStale)
        );
        registry.suspend_window(intent).unwrap();
        let new_candidate_lease = fixture.lease_for(action, intent).await;
        let new_attempt = registry
            .prepare_candidate(fixture.as_ref(), intent, new_candidate_lease)
            .await
            .unwrap();
        assert_eq!(
            registry
                .activate_candidate(
                    fixture.as_ref(),
                    intent,
                    confirmation(&old_attempt, HostCasOutcome::Authorized)
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::StaleCandidate)
        );
        assert_eq!(
            registry
                .window_snapshot(intent)
                .unwrap()
                .candidate
                .unwrap()
                .lease_generation,
            new_attempt.lease_generation
        );
        let activated = registry
            .activate_candidate(
                fixture.as_ref(),
                intent,
                confirmation(&new_attempt, HostCasOutcome::Authorized),
            )
            .await
            .unwrap();
        assert_eq!(activated.reason, WindowEventReason::CandidateActivated);
        assert_eq!(activated.state, WindowState::Active);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn held_candidate_activation_is_stale_after_suspend_forget_profile_or_close() {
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
            let registry = Arc::new(ScopedHostRegistry::new());
            let _ = activate_initial_lease(&registry, fixture.as_ref(), lease).await;
            let renewal = fixture.lease_for(action, intent).await;
            let scope = renewal.purge_scope().clone();
            let attempt = registry
                .prepare_candidate(fixture.as_ref(), intent, renewal)
                .await
                .unwrap();
            let (controlled, entered_rx, release_tx) = controlled_authority(fixture.clone());
            let task_registry = registry.clone();
            let task_authority = controlled.clone();
            let ack = confirmation(&attempt, HostCasOutcome::Authorized);
            let task = tokio::spawn(async move {
                task_registry
                    .activate_candidate(task_authority.as_ref(), intent, ack)
                    .await
            });
            entered_rx.await.unwrap();
            match fence {
                Fence::Suspend => {
                    registry.suspend_window(intent).unwrap();
                }
                Fence::Forget => {
                    let events = registry.fence_forget_scope(&scope);
                    assert_eq!(events.len(), 1);
                }
                Fence::Profile => {
                    let events = registry.profile_changed(2);
                    assert_eq!(events.len(), 1);
                }
                Fence::Close => {
                    registry.close_window(intent).unwrap();
                }
            }
            let _ = release_tx.send(());
            assert_eq!(
                task.await.unwrap().map(|_| ()),
                Err(ScopedHostError::StaleCandidate),
                "fence {fence:?}"
            );
            let snapshot = registry.window_snapshot(intent).unwrap();
            assert!(snapshot.candidate.is_none(), "fence {fence:?}");
            match fence {
                Fence::Suspend => {
                    assert_eq!(snapshot.state, WindowState::Paused);
                    assert!(snapshot.active.is_some());
                }
                Fence::Forget => {
                    assert_eq!(snapshot.state, WindowState::Concealed);
                    assert!(snapshot.active.is_none());
                }
                Fence::Profile => {
                    assert_eq!(snapshot.state, WindowState::Changed);
                    assert!(snapshot.active.is_none());
                }
                Fence::Close => {
                    assert_eq!(snapshot.state, WindowState::Closed);
                    assert!(snapshot.active.is_none());
                }
            }
            fixture.stop().await;
        }
    }

    #[tokio::test]
    async fn duplicate_siblings_suspend_independently_and_same_scope_forget_retires_all() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent_a = WindowIntentId::new();
        let intent_b = WindowIntentId::new();
        let lease_a = fixture.lease_for(action, intent_a).await;
        let lease_b = fixture.lease_for(action, intent_b).await;
        let scope = lease_a.purge_scope().clone();
        assert_eq!(&scope, lease_b.purge_scope());
        let registry = ScopedHostRegistry::new();
        let binding_a = WindowBinding::from_lease(&lease_a);
        let binding_b = WindowBinding::from_lease(&lease_b);
        registry.open_window(intent_a, binding_a).unwrap();
        registry.open_window(intent_b, binding_b).unwrap();
        registry.mark_host_ready(intent_a).unwrap();
        registry.mark_host_ready(intent_b).unwrap();
        // Concurrent duplicate windows carry independent intents/roots and both
        // complete their real-proof candidate preparation and activation.
        let (attempt_a, attempt_b) = tokio::join!(
            registry.prepare_candidate(fixture.as_ref(), intent_a, lease_a),
            registry.prepare_candidate(fixture.as_ref(), intent_b, lease_b)
        );
        let attempt_a = attempt_a.unwrap();
        let attempt_b = attempt_b.unwrap();
        assert!(attempt_a.initial && attempt_b.initial);
        assert_eq!(attempt_a.window_intent, intent_a);
        assert_eq!(attempt_b.window_intent, intent_b);
        let (event_a, event_b) = tokio::join!(
            registry.activate_initial(
                fixture.as_ref(),
                intent_a,
                confirmation(&attempt_a, HostCasOutcome::Authorized)
            ),
            registry.activate_initial(
                fixture.as_ref(),
                intent_b,
                confirmation(&attempt_b, HostCasOutcome::Authorized)
            )
        );
        assert_eq!(event_a.unwrap().state, WindowState::Active);
        assert_eq!(event_b.unwrap().state, WindowState::Active);

        let auth_b = registry
            .authorize_request(fixture.as_ref(), intent_b, LeaseUse::Module)
            .await
            .unwrap();
        registry.suspend_window(intent_a).unwrap();
        assert_eq!(
            registry.window_snapshot(intent_a).unwrap().state,
            WindowState::Paused
        );
        assert_eq!(
            registry.window_snapshot(intent_b).unwrap().state,
            WindowState::Active
        );
        registry
            .validate_authorization(fixture.as_ref(), &auth_b)
            .await
            .unwrap();

        let action_unrelated = fixture.remember("notes").await;
        let intent_c = WindowIntentId::new();
        let lease_c = fixture.lease_for(action_unrelated, intent_c).await;
        assert_ne!(lease_c.purge_scope(), &scope);
        let _ = activate_initial_lease(&registry, fixture.as_ref(), lease_c).await;
        let auth_c = registry
            .authorize_request(fixture.as_ref(), intent_c, LeaseUse::Module)
            .await
            .unwrap();

        let events = registry.fence_forget_scope(&scope);
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|event| {
            event.state == WindowState::Concealed
                && event.reason == WindowEventReason::Forget
                && !event.dom_retained
        }));
        for intent in [intent_a, intent_b] {
            let snapshot = registry.window_snapshot(intent).unwrap();
            assert_eq!(snapshot.state, WindowState::Concealed);
            assert!(snapshot.active.is_none());
            assert!(snapshot.candidate.is_none());
        }
        assert_eq!(
            registry
                .validate_authorization(fixture.as_ref(), &auth_b)
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationStale)
        );
        assert_eq!(
            registry.window_snapshot(intent_c).unwrap().state,
            WindowState::Active
        );
        registry
            .validate_authorization(fixture.as_ref(), &auth_c)
            .await
            .unwrap();

        let closed = registry.close_window(intent_c).unwrap();
        assert_eq!(closed.state, WindowState::Closed);
        assert!(!closed.dom_retained);
        assert_eq!(
            registry.window_snapshot(intent_a).unwrap().state,
            WindowState::Concealed
        );
        assert_eq!(
            registry.window_snapshot(intent_b).unwrap().state,
            WindowState::Concealed
        );
        // Close changes neither approval nor keychain/renewal state: the
        // unrelated approval can still issue a fresh proof lease.
        let fresh_intent = WindowIntentId::new();
        let _ = fixture.lease_for(action_unrelated, fresh_intent).await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn cross_window_wrong_ack_and_rejection_keep_copyable_dom_semantics() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent_a = WindowIntentId::new();
        let intent_b = WindowIntentId::new();
        let lease_a = fixture.lease_for(action, intent_a).await;
        let lease_b = fixture.lease_for(action, intent_b).await;
        let registry = ScopedHostRegistry::new();
        let _ = activate_initial_lease(&registry, fixture.as_ref(), lease_a).await;
        let _ = activate_initial_lease(&registry, fixture.as_ref(), lease_b).await;

        let renewal = fixture.lease_for(action, intent_a).await;
        let attempt = registry
            .prepare_candidate(fixture.as_ref(), intent_a, renewal)
            .await
            .unwrap();
        let mut wrong_ack = confirmation(&attempt, HostCasOutcome::Authorized);
        wrong_ack.window_intent = intent_b;
        assert_eq!(
            registry
                .activate_candidate(fixture.as_ref(), intent_a, wrong_ack)
                .await
                .map(|_| ()),
            Err(ScopedHostError::WrongWindowAck)
        );
        assert_eq!(
            registry
                .activate_candidate(
                    fixture.as_ref(),
                    intent_b,
                    confirmation(&attempt, HostCasOutcome::Authorized)
                )
                .await
                .map(|_| ()),
            Err(ScopedHostError::WrongWindowAck)
        );
        assert!(
            registry
                .window_snapshot(intent_a)
                .unwrap()
                .candidate
                .is_some()
        );
        assert_eq!(
            registry.window_snapshot(intent_b).unwrap().state,
            WindowState::Active
        );

        let mut wrong_window_reject = confirmation(&attempt, HostCasOutcome::Paused);
        wrong_window_reject.window_intent = intent_b;
        assert_eq!(
            registry
                .reject_candidate(intent_a, wrong_window_reject)
                .map(|_| ()),
            Err(ScopedHostError::WrongWindowAck)
        );
        assert_eq!(
            registry
                .reject_candidate(intent_b, confirmation(&attempt, HostCasOutcome::Paused))
                .map(|_| ()),
            Err(ScopedHostError::WrongWindowAck)
        );
        let mut wrong_scope_reject = confirmation(&attempt, HostCasOutcome::Paused);
        wrong_scope_reject.purge_scope.generation = Uuid::new_v4();
        assert_eq!(
            registry
                .reject_candidate(intent_a, wrong_scope_reject)
                .map(|_| ()),
            Err(ScopedHostError::CasScopeMismatch)
        );
        let mut wrong_revision_reject = confirmation(&attempt, HostCasOutcome::Paused);
        wrong_revision_reject.session_revision = "0".repeat(64);
        assert_eq!(
            registry
                .reject_candidate(intent_a, wrong_revision_reject)
                .map(|_| ()),
            Err(ScopedHostError::CasRevisionMismatch)
        );
        assert!(
            registry
                .window_snapshot(intent_a)
                .unwrap()
                .candidate
                .is_some()
        );

        let paused = registry
            .reject_candidate(intent_a, confirmation(&attempt, HostCasOutcome::Paused))
            .unwrap();
        assert_eq!(paused.state, WindowState::Paused);
        assert_eq!(paused.reason, WindowEventReason::CandidateRejected);
        assert!(paused.dom_retained);
        let snapshot = registry.window_snapshot(intent_a).unwrap();
        assert!(snapshot.candidate.is_none());
        assert!(snapshot.active.is_some());
        assert_eq!(
            registry
                .authorize_request(fixture.as_ref(), intent_a, LeaseUse::Module)
                .await
                .map(|_| ()),
            Err(ScopedHostError::RequestDenied)
        );

        let renewal = fixture.lease_for(action, intent_a).await;
        let attempt = registry
            .prepare_candidate(fixture.as_ref(), intent_a, renewal)
            .await
            .unwrap();
        let changed = registry
            .reject_candidate(intent_a, confirmation(&attempt, HostCasOutcome::Changed))
            .unwrap();
        assert_eq!(changed.state, WindowState::Changed);
        assert_eq!(changed.reason, WindowEventReason::CasChanged);
        assert!(changed.dom_retained);
        let snapshot = registry.window_snapshot(intent_a).unwrap();
        assert!(snapshot.candidate.is_none());
        assert!(snapshot.active.is_none());
        assert!(!snapshot.host_ready);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn expiry_changed_binding_and_profile_generation_fence_leases() {
        // Deterministic lease expiry pauses and drops the expired lease.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let expires_at = lease.lease_expires_at();
        let validate_intent = WindowIntentId::new();
        let validate_lease = fixture.lease_for(action, validate_intent).await;
        let clock = Arc::new(StdMutex::new(Instant::now()));
        let clock_handle = clock.clone();
        let registry = ScopedHostRegistry::with_clock(move || *clock_handle.lock().unwrap());
        let _ = activate_initial_lease(&registry, fixture.as_ref(), lease).await;
        let _ = activate_initial_lease(&registry, fixture.as_ref(), validate_lease).await;
        let auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        let validate_auth = registry
            .authorize_request(fixture.as_ref(), validate_intent, LeaseUse::Module)
            .await
            .unwrap();
        registry
            .validate_authorization(fixture.as_ref(), &auth)
            .await
            .unwrap();
        *clock.lock().unwrap() = expires_at + Duration::from_secs(1);
        assert_eq!(
            registry
                .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
                .await
                .map(|_| ()),
            Err(ScopedHostError::LeaseExpired)
        );
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        assert_eq!(snapshot.last_event.reason, WindowEventReason::LeaseExpired);
        assert!(snapshot.last_event.dom_retained);
        assert!(snapshot.active.is_none());
        assert!(snapshot.candidate.is_none());
        assert_eq!(
            registry
                .validate_authorization(fixture.as_ref(), &auth)
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationStale)
        );
        // Stream-lifetime validation also observes expiry directly and fences.
        assert_eq!(
            registry
                .validate_authorization(fixture.as_ref(), &validate_auth)
                .await
                .map(|_| ()),
            Err(ScopedHostError::LeaseExpired)
        );
        let validate_snapshot = registry.window_snapshot(validate_intent).unwrap();
        assert_eq!(validate_snapshot.state, WindowState::Paused);
        assert_eq!(
            validate_snapshot.last_event.reason,
            WindowEventReason::LeaseExpired
        );
        assert!(validate_snapshot.active.is_none());
        fixture.stop().await;

        // A changed approval binding rejects the candidate and changes/pauses
        // the window while preserving the copyable DOM event semantics.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let registry = ScopedHostRegistry::new();
        let _ = activate_initial_lease(&registry, fixture.as_ref(), lease).await;
        let auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        let changed_action = fixture.remember("notes").await;
        let changed_lease = fixture.lease_for(changed_action, intent).await;
        assert_eq!(
            registry
                .prepare_candidate(fixture.as_ref(), intent, changed_lease)
                .await
                .map(|_| ()),
            Err(ScopedHostError::BindingChanged)
        );
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Changed);
        assert_eq!(
            snapshot.last_event.reason,
            WindowEventReason::BindingChanged
        );
        assert!(snapshot.last_event.dom_retained);
        assert!(snapshot.active.is_none());
        assert!(snapshot.candidate.is_none());
        assert_eq!(
            registry
                .validate_authorization(fixture.as_ref(), &auth)
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationStale)
        );
        fixture.stop().await;

        // Explicit profile-generation notification changes/fences old windows.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let registry = ScopedHostRegistry::new();
        let _ = activate_initial_lease(&registry, fixture.as_ref(), lease).await;
        let events = registry.profile_changed(2);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].state, WindowState::Changed);
        assert_eq!(events[0].reason, WindowEventReason::ProfileChanged);
        assert!(events[0].dom_retained);
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert!(snapshot.active.is_none());
        assert!(snapshot.candidate.is_none());
        fixture.stop().await;

        // Coordinator authority revalidation also reports profile mismatch and
        // fences an active lease/handle.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let registry = ScopedHostRegistry::new();
        let _ = activate_initial_lease(&registry, fixture.as_ref(), lease).await;
        let auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        fixture.set_profile_generation(2);
        assert_eq!(
            registry
                .validate_authorization(fixture.as_ref(), &auth)
                .await
                .map(|_| ()),
            Err(ScopedHostError::ProfileChanged)
        );
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Changed);
        assert_eq!(
            snapshot.last_event.reason,
            WindowEventReason::ProfileChanged
        );
        assert!(snapshot.active.is_none());
        assert!(snapshot.candidate.is_none());
        fixture.stop().await;
    }

    #[tokio::test]
    async fn held_first_prepare_forget_fences_claim_before_authority_completion() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let scope = lease.purge_scope().clone();
        let registry = Arc::new(ScopedHostRegistry::new());
        registry
            .open_window(intent, WindowBinding::from_lease(&lease))
            .unwrap();

        let unrelated_action = fixture.remember("notes").await;
        let unrelated_intent = WindowIntentId::new();
        let unrelated_lease = fixture.lease_for(unrelated_action, unrelated_intent).await;
        let _ = activate_initial_lease(&registry, fixture.as_ref(), unrelated_lease).await;
        let unrelated_auth = registry
            .authorize_request(fixture.as_ref(), unrelated_intent, LeaseUse::Module)
            .await
            .unwrap();

        let (controlled, entered_rx, release_tx) = resolved_controlled_authority(fixture.clone());
        let task_registry = registry.clone();
        let task_authority = controlled.clone();
        let task = tokio::spawn(async move {
            task_registry
                .prepare_candidate(task_authority.as_ref(), intent, lease)
                .await
        });
        // The real coordinator check has already resolved Ok; completion is
        // held while the Forget fence runs.
        entered_rx.await.unwrap();
        let events = registry.fence_forget_scope(&scope);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].window_intent, intent);
        assert_eq!(events[0].state, WindowState::Concealed);
        assert_eq!(events[0].reason, WindowEventReason::Forget);
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Concealed);
        assert!(snapshot.active.is_none());
        assert!(snapshot.candidate.is_none());
        assert!(!snapshot.host_ready);

        let _ = release_tx.send(());
        assert_eq!(
            task.await.unwrap().map(|_| ()),
            Err(ScopedHostError::StaleCandidate)
        );
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Concealed);
        assert!(snapshot.active.is_none());
        assert!(snapshot.candidate.is_none());
        let events = registry.drain_events();
        assert!(!events.iter().any(|event| {
            event.window_intent == intent && event.reason == WindowEventReason::CandidatePrepared
        }));
        assert_eq!(
            registry
                .authorize_request(fixture.as_ref(), intent, LeaseUse::Host)
                .await
                .map(|_| ()),
            Err(ScopedHostError::RequestDenied)
        );
        assert_eq!(
            registry
                .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
                .await
                .map(|_| ()),
            Err(ScopedHostError::RequestDenied)
        );
        assert_eq!(
            registry.window_snapshot(unrelated_intent).unwrap().state,
            WindowState::Active
        );
        registry
            .validate_authorization(fixture.as_ref(), &unrelated_auth)
            .await
            .unwrap();

        // The per-scope fence also prevents a brand-new window claiming the
        // retired scope after the first preparation was fenced.
        let later_intent = WindowIntentId::new();
        let later_lease = fixture.lease_for(action, later_intent).await;
        registry
            .open_window(later_intent, WindowBinding::from_lease(&later_lease))
            .unwrap();
        assert_eq!(
            registry
                .prepare_candidate(fixture.as_ref(), later_intent, later_lease)
                .await
                .map(|_| ()),
            Err(ScopedHostError::ScopeForgotten)
        );
        let later_snapshot = registry.window_snapshot(later_intent).unwrap();
        assert_eq!(later_snapshot.state, WindowState::Concealed);
        assert!(later_snapshot.candidate.is_none());
        assert!(later_snapshot.active.is_none());
        fixture.stop().await;
    }

    #[tokio::test]
    async fn held_authorization_races_fail_stale_after_suspend_forget_profile_or_close() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Stage {
            Authorize,
            Validate,
        }
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Fence {
            Suspend,
            Forget,
            Profile,
            Close,
        }
        for stage in [Stage::Authorize, Stage::Validate] {
            for fence in [Fence::Suspend, Fence::Forget, Fence::Profile, Fence::Close] {
                let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
                let action = fixture.remember("notes").await;
                let intent = WindowIntentId::new();
                let lease = fixture.lease_for(action, intent).await;
                let scope = lease.purge_scope().clone();
                let registry = Arc::new(ScopedHostRegistry::new());
                let _ = activate_initial_lease(&registry, fixture.as_ref(), lease).await;
                let auth = registry
                    .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
                    .await
                    .unwrap();
                let (controlled, entered_rx, release_tx) =
                    resolved_controlled_authority(fixture.clone());
                let task_registry = registry.clone();
                let task_authority = controlled.clone();
                let task = match stage {
                    Stage::Authorize => tokio::spawn(async move {
                        task_registry
                            .authorize_request(task_authority.as_ref(), intent, LeaseUse::Module)
                            .await
                            .map(|_| ())
                    }),
                    Stage::Validate => {
                        let auth = auth.clone();
                        tokio::spawn(async move {
                            task_registry
                                .validate_authorization(task_authority.as_ref(), &auth)
                                .await
                        })
                    }
                };
                entered_rx.await.unwrap();
                match fence {
                    Fence::Suspend => {
                        registry.suspend_window(intent).unwrap();
                    }
                    Fence::Forget => {
                        let events = registry.fence_forget_scope(&scope);
                        assert_eq!(events.len(), 1);
                    }
                    Fence::Profile => {
                        let events = registry.profile_changed(2);
                        assert_eq!(events.len(), 1);
                    }
                    Fence::Close => {
                        registry.close_window(intent).unwrap();
                    }
                }
                let _ = release_tx.send(());
                assert_eq!(
                    task.await.unwrap(),
                    Err(ScopedHostError::AuthorizationStale),
                    "stage {stage:?} fence {fence:?}"
                );
                let snapshot = registry.window_snapshot(intent).unwrap();
                match fence {
                    Fence::Suspend => {
                        assert_eq!(snapshot.state, WindowState::Paused);
                        assert!(snapshot.active.is_some());
                    }
                    Fence::Forget => {
                        assert_eq!(snapshot.state, WindowState::Concealed);
                        assert!(snapshot.active.is_none());
                    }
                    Fence::Profile => {
                        assert_eq!(snapshot.state, WindowState::Changed);
                        assert!(snapshot.active.is_none());
                    }
                    Fence::Close => {
                        assert_eq!(snapshot.state, WindowState::Closed);
                        assert!(snapshot.active.is_none());
                    }
                }
                assert_eq!(
                    registry
                        .validate_authorization(fixture.as_ref(), &auth)
                        .await
                        .map(|_| ()),
                    Err(ScopedHostError::AuthorizationStale)
                );
                fixture.stop().await;
            }
        }
    }

    #[tokio::test]
    async fn active_expiry_with_pending_candidate_and_snapshot_host_ready_consistency() {
        // Active expiry while a valid renewal candidate is pending drops only
        // the expired active slot, keeps the candidate attempt usable, and lets
        // activation replace the expired active lease without a stranded phase.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let active_lease = fixture.lease_for(action, intent).await;
        let active_expiry = active_lease.lease_expires_at();
        let clock = Arc::new(StdMutex::new(Instant::now()));
        let clock_handle = clock.clone();
        let registry = ScopedHostRegistry::with_clock(move || *clock_handle.lock().unwrap());
        let _ = activate_initial_lease(&registry, fixture.as_ref(), active_lease).await;
        let old_active_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        let renewal = fixture.lease_for(action, intent).await;
        let candidate_expiry = renewal.lease_expires_at();
        assert!(candidate_expiry > active_expiry);
        let candidate = registry
            .prepare_candidate(fixture.as_ref(), intent, renewal)
            .await
            .unwrap();
        let midpoint = active_expiry + (candidate_expiry - active_expiry) / 2;
        *clock.lock().unwrap() = midpoint;
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        assert!(snapshot.active.is_none());
        assert!(snapshot.candidate.is_some());
        assert_eq!(snapshot.last_event.reason, WindowEventReason::LeaseExpired);
        assert!(snapshot.last_event.dom_retained);
        assert!(snapshot.host_ready);
        assert_eq!(
            registry
                .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationWrongUse)
        );
        assert_eq!(
            registry
                .validate_authorization(fixture.as_ref(), &old_active_auth)
                .await
                .map(|_| ()),
            Err(ScopedHostError::AuthorizationStale)
        );
        let candidate_host_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Host)
            .await
            .unwrap();
        assert_eq!(candidate_host_auth.role(), LeaseRole::Candidate);
        let activated = registry
            .activate_candidate(
                fixture.as_ref(),
                intent,
                confirmation(&candidate, HostCasOutcome::Authorized),
            )
            .await
            .unwrap();
        assert_eq!(activated.state, WindowState::Active);
        assert_eq!(activated.reason, WindowEventReason::CandidateActivated);
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Active);
        assert_eq!(
            snapshot.active.unwrap().lease_generation,
            candidate.lease_generation
        );
        assert!(snapshot.candidate.is_none());
        fixture.stop().await;

        // Snapshot observation itself expires an active lease without waiting
        // for a request/transition to trigger expiry.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let expires_at = lease.lease_expires_at();
        let clock = Arc::new(StdMutex::new(Instant::now()));
        let clock_handle = clock.clone();
        let registry = ScopedHostRegistry::with_clock(move || *clock_handle.lock().unwrap());
        let _ = activate_initial_lease(&registry, fixture.as_ref(), lease).await;
        *clock.lock().unwrap() = expires_at + Duration::from_secs(1);
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        assert!(snapshot.active.is_none());
        assert_eq!(snapshot.last_event.reason, WindowEventReason::LeaseExpired);
        assert!(snapshot.last_event.dom_retained);
        assert!(registry.drain_events().iter().any(|event| {
            event.window_intent == intent && event.reason == WindowEventReason::LeaseExpired
        }));
        fixture.stop().await;

        // mark_host_ready expires first, then emits HostReady reflecting the
        // current paused state rather than a stale Active snapshot.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, intent).await;
        let expires_at = lease.lease_expires_at();
        let clock = Arc::new(StdMutex::new(Instant::now()));
        let clock_handle = clock.clone();
        let registry = ScopedHostRegistry::with_clock(move || *clock_handle.lock().unwrap());
        let _ = activate_initial_lease(&registry, fixture.as_ref(), lease).await;
        *clock.lock().unwrap() = expires_at + Duration::from_secs(1);
        let ready = registry.mark_host_ready(intent).unwrap();
        assert_eq!(ready.state, WindowState::Paused);
        assert_eq!(ready.reason, WindowEventReason::HostReady);
        let snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        assert!(snapshot.active.is_none());
        assert!(snapshot.host_ready);
        let events = registry.drain_events();
        let expired_at = events
            .iter()
            .position(|event| {
                event.window_intent == intent && event.reason == WindowEventReason::LeaseExpired
            })
            .unwrap();
        let ready_at = events
            .iter()
            .enumerate()
            .rev()
            .find(|(_, event)| {
                event.window_intent == intent && event.reason == WindowEventReason::HostReady
            })
            .map(|(index, _)| index)
            .unwrap();
        assert!(expired_at < ready_at);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn wrong_retired_scope_claim_cannot_conceal_unrelated_window_and_matching_retired_scope_fences()
     {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let active_action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let active_lease = fixture.lease_for(active_action, intent).await;
        let registry = ScopedHostRegistry::new();
        let _ = activate_initial_lease(&registry, fixture.as_ref(), active_lease).await;
        let active_auth = registry
            .authorize_request(fixture.as_ref(), intent, LeaseUse::Module)
            .await
            .unwrap();
        let _ = registry.drain_events();
        let snapshot_before = registry.window_snapshot(intent).unwrap();

        let unrelated_action = fixture.remember("notes").await;
        let wrong_retired_lease = fixture.lease_for(unrelated_action, intent).await;
        let retired_scope = wrong_retired_lease.purge_scope().clone();
        assert!(registry.fence_forget_scope(&retired_scope).is_empty());

        // A retired-scope lease with a reused window intent but wrong immutable
        // binding/approval must not conceal or otherwise mutate the existing
        // unrelated active window, its generation, or its event queue.
        assert_eq!(
            registry
                .prepare_candidate(fixture.as_ref(), intent, wrong_retired_lease)
                .await
                .map(|_| ()),
            Err(ScopedHostError::BindingChanged)
        );
        assert_eq!(registry.window_snapshot(intent).unwrap(), snapshot_before);
        assert!(registry.drain_events().is_empty());
        registry
            .validate_authorization(fixture.as_ref(), &active_auth)
            .await
            .unwrap();

        // A genuinely matching retired scope is still denied and fenced for a
        // fresh window whose immutable binding matches the proof lease.
        let fresh_intent = WindowIntentId::new();
        let fresh_lease = fixture.lease_for(unrelated_action, fresh_intent).await;
        assert_eq!(fresh_lease.purge_scope(), &retired_scope);
        registry
            .open_window(fresh_intent, WindowBinding::from_lease(&fresh_lease))
            .unwrap();
        let _ = registry.drain_events();
        assert_eq!(
            registry
                .prepare_candidate(fixture.as_ref(), fresh_intent, fresh_lease)
                .await
                .map(|_| ()),
            Err(ScopedHostError::ScopeForgotten)
        );
        let fresh_snapshot = registry.window_snapshot(fresh_intent).unwrap();
        assert_eq!(fresh_snapshot.state, WindowState::Concealed);
        assert!(fresh_snapshot.active.is_none());
        assert!(fresh_snapshot.candidate.is_none());
        let fresh_events = registry.drain_events();
        assert_eq!(fresh_events.len(), 1);
        assert_eq!(fresh_events[0].window_intent, fresh_intent);
        assert_eq!(fresh_events[0].reason, WindowEventReason::Forget);
        assert_eq!(fresh_events[0].state, WindowState::Concealed);

        // The existing active unrelated window still survives that genuine
        // retired-scope fence for the other approval.
        assert_eq!(
            registry.window_snapshot(intent).unwrap().state,
            WindowState::Active
        );
        registry
            .validate_authorization(fixture.as_ref(), &active_auth)
            .await
            .unwrap();

        // Real matching retired scope on the active approval remains denied and
        // concealed without installing a candidate on retry.
        let active_scope = snapshot_before.active.unwrap().purge_scope;
        let fenced = registry.fence_forget_scope(&active_scope);
        assert_eq!(fenced.len(), 1);
        assert_eq!(fenced[0].window_intent, intent);
        assert_eq!(fenced[0].state, WindowState::Concealed);
        let _ = registry.drain_events();
        let retry_lease = fixture.lease_for(active_action, intent).await;
        assert_eq!(
            registry
                .prepare_candidate(fixture.as_ref(), intent, retry_lease)
                .await
                .map(|_| ()),
            Err(ScopedHostError::ScopeForgotten)
        );
        let active_snapshot = registry.window_snapshot(intent).unwrap();
        assert_eq!(active_snapshot.state, WindowState::Concealed);
        assert!(active_snapshot.active.is_none());
        assert!(active_snapshot.candidate.is_none());
        assert!(registry.drain_events().is_empty());
        fixture.stop().await;
    }
}
