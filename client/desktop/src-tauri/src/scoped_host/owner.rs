//! Combined native scoped-host owner.
//!
//! This owner is the only production-facing façade that holds both the
//! approval coordinator and the scoped-host registry together. Coordinator
//! authority transitions are fenced in the registry synchronously before they
//! can leave concurrent scoped dispatch running:
//!
//! - combined Forget / retry / revocation reconciliation fence the exact
//!   approval action before coordinator mutation and fence the exact purge
//!   scope as soon as the coordinator returns it;
//! - profile/connection changes fence all affected windows synchronously
//!   before an owner operation proceeds;
//! - every owner method re-observes the coordinator's connection snapshot and
//!   fences before using coordinator authority, and HTTP streaming re-observes
//!   it at semaphore/header/body critical points and after every awaited
//!   send/chunk before continuing/delivery;
//! - explicit `profile_changed`/`connection_changed` calls are the owner
//!   authoritative event source that publishes a monotonic watch epoch and
//!   wakes idle HTTP waits before cancellation. An external snapshot mutation
//!   with no owner call is not proactively polled while a stream is idle; it is
//!   revalidated at the next awaited critical point (semaphore acquisition,
//!   response headers, or body chunk) before any further send/delivery;
//! - Close only closes the target window slot; stored work and approval state
//!   are untouched.
//!
//! D012 local checkpoint purge completion is deliberately not implemented
//! here. Combined Forget emits an exact-scope pending event and preserves the
//! coordinator's pending progress; only the future native checkpoint bridge
//! may produce a verified `PurgeCompletion`/acknowledgment.

use super::ScopedHostRegistry;
use super::dispatch::{DispatchCancelled, DispatchPermit, DispatchRequest};
use super::lease::{
    HostCasConfirmation, LeaseAuthorization, LeaseUse, ScopedHostError, WindowBinding, WindowEvent,
    WindowSnapshot, WindowState,
};
use super::socket::{ScopedSocket, ScopedSocketError, ScopedSocketFacade, ScopedSocketRequest};
use super::transport::{
    ConnectionFence, ScopedHttpError, ScopedHttpExchange, ScopedHttpRequest, ScopedHttpTransport,
    ScopedResponseHead, VerifiedLocalHubTarget,
};
use crate::approval_coordinator::{
    ApprovalCoordinator, CommitOutcome, ConnectionKind, CoordinatorError, CoordinatorReconcile,
    DesktopLocalConnection, LocalConnectionProbe, LocalConnectionSnapshot, LocalDaemonTransport,
    NativeLeaseAuthority, NativeRenewalGrant, SealedPageLease, WindowIntentId,
};
use crate::scoped_approvals::{
    ApprovalPersistence, ApprovalSummary, CredentialVault, FilePersistence, ForgetBegin,
    ForgetProgress, ForgetRetryTarget, ForgetToken, KeyringVault, PurgeCompletion, PurgeScope,
};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use uuid::Uuid;

/// Exact-scope local purge work emitted by combined Forget/reconciliation.
/// This is a pending notification only; it is not a completion or purge ack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScopedHostForgetPendingEvent {
    pub(crate) action: Uuid,
    pub(crate) scope: PurgeScope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ScopedHostOwnerEvent {
    Window(WindowEvent),
    ForgetPending(ScopedHostForgetPendingEvent),
    /// Receipt-less may-have-committed Forget has retired local authority but
    /// cannot name an exact purge scope yet.
    ForgetPendingUnresolved {
        action: Uuid,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScopedHostForgetOutcome {
    pub(crate) progress: ForgetProgress,
    pub(crate) events: Vec<ScopedHostOwnerEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScopedHostReconcileOutcome {
    pub(crate) result: CoordinatorReconcile,
    pub(crate) events: Vec<ScopedHostOwnerEvent>,
}

#[derive(Debug)]
pub(crate) enum ScopedHostOwnerInitError {
    Coordinator(CoordinatorError),
    Http(ScopedHttpError),
}

impl From<CoordinatorError> for ScopedHostOwnerInitError {
    fn from(value: CoordinatorError) -> Self {
        Self::Coordinator(value)
    }
}

impl From<ScopedHttpError> for ScopedHostOwnerInitError {
    fn from(value: ScopedHttpError) -> Self {
        Self::Http(value)
    }
}

impl std::fmt::Display for ScopedHostOwnerInitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Coordinator(error) => write!(f, "scoped host coordinator unavailable: {error}"),
            Self::Http(error) => write!(f, "scoped host transport unavailable: {error}"),
        }
    }
}

impl std::error::Error for ScopedHostOwnerInitError {}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ObservedConnection {
    profile_generation: u64,
    connection_epoch: u64,
    kind: ConnectionKind,
    machine: Option<String>,
}

impl ObservedConnection {
    fn from_snapshot(snapshot: &LocalConnectionSnapshot) -> Self {
        Self {
            profile_generation: snapshot.profile_generation,
            connection_epoch: snapshot.connection_epoch,
            kind: snapshot.kind,
            machine: snapshot.machine.clone(),
        }
    }
}

struct ConnectionState {
    observed: ObservedConnection,
    /// Highest provider disconnect/connection-loss epoch counter. Local
    /// snapshots at or below this floor are stale completions and are denied
    /// until the provider advances its monotonic connection epoch.
    disconnect_epoch: Option<u64>,
    epoch: u64,
}

/// Shared owner-authoritative connection fence. Snapshot capture and apply are
/// serialized under one short lock; generation comparison prevents an older
/// snapshot from superseding a newer observed profile. Epoch updates are
/// published to HTTP waits only after the registry fence is applied.
struct OwnerConnection<P, V, C>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
{
    coordinator: Arc<ApprovalCoordinator<P, V, LocalDaemonTransport<C>>>,
    registry: Arc<ScopedHostRegistry>,
    state: Mutex<ConnectionState>,
    epoch_tx: watch::Sender<u64>,
}

impl<P, V, C> OwnerConnection<P, V, C>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
{
    fn new(
        coordinator: Arc<ApprovalCoordinator<P, V, LocalDaemonTransport<C>>>,
        registry: Arc<ScopedHostRegistry>,
    ) -> Self {
        let snapshot = coordinator.native_connection_snapshot();
        let observed = ObservedConnection::from_snapshot(&snapshot);
        let disconnect_epoch =
            (snapshot.kind != ConnectionKind::Local).then_some(snapshot.connection_epoch);
        let (epoch_tx, _) = watch::channel(0);
        Self {
            coordinator,
            registry,
            state: Mutex::new(ConnectionState {
                observed,
                disconnect_epoch,
                epoch: 0,
            }),
            epoch_tx,
        }
    }

    fn publish_locked(&self, state: &mut ConnectionState) {
        state.epoch = state.epoch.saturating_add(1);
        let _ = self.epoch_tx.send_replace(state.epoch);
    }

    fn current_epoch(&self) -> u64 {
        self.state
            .lock()
            .expect("scoped host connection state")
            .epoch
    }

    fn sync_snapshot_fence(&self) -> Vec<WindowEvent> {
        let mut state = self.state.lock().expect("scoped host connection state");
        // Capture while holding the gate so an older snapshot cannot be applied
        // after a newer one and overwrite observed state backwards.
        let snapshot = self.coordinator.native_connection_snapshot();
        if snapshot.profile_generation < state.observed.profile_generation
            || snapshot.connection_epoch < state.observed.connection_epoch
        {
            return Vec::new();
        }
        // A Local snapshot at/below the recorded disconnect/event floor is a
        // stale pre-disconnect completion; deny it even when profile/machine
        // are identical. Genuine reconnect must advance the provider epoch.
        if snapshot.kind == ConnectionKind::Local
            && state
                .disconnect_epoch
                .is_some_and(|floor| snapshot.connection_epoch <= floor)
        {
            return Vec::new();
        }
        let profile_changed = snapshot.profile_generation != state.observed.profile_generation;
        let connection_identity_changed = snapshot.kind != ConnectionKind::Local
            || state.observed.kind != ConnectionKind::Local
            || snapshot.machine != state.observed.machine
            || snapshot.connection_epoch != state.observed.connection_epoch;
        if !profile_changed && !connection_identity_changed {
            return Vec::new();
        }
        let mut events = Vec::new();
        // Apply registry fences before publishing the epoch so a woken caller
        // always observes the corresponding permit cancellation.
        if profile_changed {
            events.extend(self.registry.profile_changed(snapshot.profile_generation));
        }
        if connection_identity_changed {
            events.extend(self.registry.connection_changed());
        }
        state.observed = ObservedConnection::from_snapshot(&snapshot);
        if snapshot.kind == ConnectionKind::Local {
            state.disconnect_epoch = None;
        } else {
            state.disconnect_epoch = Some(
                state
                    .disconnect_epoch
                    .map_or(snapshot.connection_epoch, |old| {
                        old.max(snapshot.connection_epoch)
                    }),
            );
        }
        self.publish_locked(&mut state);
        events
    }

    fn profile_changed(&self, new_generation: u64) -> Vec<WindowEvent> {
        let mut state = self.state.lock().expect("scoped host connection state");
        if new_generation < state.observed.profile_generation {
            return Vec::new();
        }
        let events = self.registry.profile_changed(new_generation);
        state.observed.profile_generation = new_generation;
        self.publish_locked(&mut state);
        events
    }

    fn connection_changed(&self) -> Vec<WindowEvent> {
        let mut state = self.state.lock().expect("scoped host connection state");
        let provider_epoch = self
            .coordinator
            .native_connection_snapshot()
            .connection_epoch;
        let floor = provider_epoch.max(state.observed.connection_epoch);
        let events = self.registry.connection_changed();
        // Explicit disconnect/event override remains authoritative until a
        // strictly newer provider connection epoch arrives. A stale same-profile
        // Local snapshot cannot clear this latch.
        state.observed.kind = ConnectionKind::Disconnected;
        state.observed.connection_epoch = floor;
        state.disconnect_epoch = Some(state.disconnect_epoch.map_or(floor, |old| old.max(floor)));
        self.publish_locked(&mut state);
        events
    }

    fn is_usable(&self) -> bool {
        let state = self.state.lock().expect("scoped host connection state");
        state.observed.kind == ConnectionKind::Local && state.disconnect_epoch.is_none()
    }
}

impl<P, V, C> ConnectionFence for OwnerConnection<P, V, C>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
{
    fn sync_epoch(&self) -> u64 {
        let _ = self.sync_snapshot_fence();
        self.current_epoch()
    }

    fn subscribe_epoch(&self) -> watch::Receiver<u64> {
        self.epoch_tx.subscribe()
    }
}

pub(crate) struct ScopedHostOwner<P, V, C>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
{
    coordinator: Arc<ApprovalCoordinator<P, V, LocalDaemonTransport<C>>>,
    registry: Arc<ScopedHostRegistry>,
    transport: ScopedHttpTransport,
    sockets: ScopedSocketFacade,
    connection: Arc<OwnerConnection<P, V, C>>,
}

impl<P, V, C> ScopedHostOwner<P, V, C>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
{
    fn new(
        coordinator: Arc<ApprovalCoordinator<P, V, LocalDaemonTransport<C>>>,
        registry: Arc<ScopedHostRegistry>,
    ) -> Result<Self, ScopedHttpError> {
        let base = coordinator
            .native_local_hub_base()
            .ok_or(ScopedHttpError::InvalidLocalTarget)?;
        let target = VerifiedLocalHubTarget::from_coordinator_base(&base)?;
        let transport = ScopedHttpTransport::new(target)?;
        Ok(Self::from_parts(coordinator, registry, transport))
    }

    fn from_parts(
        coordinator: Arc<ApprovalCoordinator<P, V, LocalDaemonTransport<C>>>,
        registry: Arc<ScopedHostRegistry>,
        transport: ScopedHttpTransport,
    ) -> Self {
        let sockets = ScopedSocketFacade::new(transport.target().clone());
        let connection = Arc::new(OwnerConnection::new(coordinator.clone(), registry.clone()));
        Self {
            coordinator,
            registry,
            transport,
            sockets,
            connection,
        }
    }

    #[cfg(test)]
    pub(super) fn new_with_transport(
        coordinator: Arc<ApprovalCoordinator<P, V, LocalDaemonTransport<C>>>,
        registry: Arc<ScopedHostRegistry>,
        transport: ScopedHttpTransport,
    ) -> Self {
        Self::from_parts(coordinator, registry, transport)
    }

    /// Test-only owner with an injectable registry clock for deterministic
    /// lease-expiry lifecycle coverage.
    #[cfg(test)]
    pub(crate) fn new_with_test_clock(
        coordinator: Arc<ApprovalCoordinator<P, V, LocalDaemonTransport<C>>>,
        clock: impl Fn() -> std::time::Instant + Send + Sync + 'static,
    ) -> Result<Self, ScopedHttpError> {
        Self::new(coordinator, Arc::new(ScopedHostRegistry::with_clock(clock)))
    }

    /// Crate-private integration/test seam that creates the private registry
    /// internally. Production callers use `open_local` so no un-fenced
    /// coordinator/registry pair is handed around.
    pub(crate) fn new_with_new_registry(
        coordinator: Arc<ApprovalCoordinator<P, V, LocalDaemonTransport<C>>>,
    ) -> Result<Self, ScopedHttpError> {
        Self::new(coordinator, Arc::new(ScopedHostRegistry::new()))
    }

    fn authority(&self) -> &dyn NativeLeaseAuthority {
        self.coordinator.as_ref()
    }

    fn window_events(events: Vec<WindowEvent>) -> Vec<ScopedHostOwnerEvent> {
        events
            .into_iter()
            .map(ScopedHostOwnerEvent::Window)
            .collect()
    }

    fn fence_forget_action(&self, action: Uuid) -> Vec<ScopedHostOwnerEvent> {
        Self::window_events(self.registry.fence_forget_action(action))
    }

    fn fence_forget_scope(&self, scope: &PurgeScope) -> Vec<ScopedHostOwnerEvent> {
        Self::window_events(self.registry.fence_forget_scope(scope))
    }

    /// Synchronously observe the coordinator's current local connection
    /// snapshot and fence matching windows before returning. Every owner
    /// operation and every HTTP send/header/chunk critical point revalidates
    /// this way; snapshot capture and apply are serialized and older profile
    /// snapshots cannot supersede newer observed state.
    pub(crate) fn sync_connection_fence(&self) -> Vec<WindowEvent> {
        self.connection.sync_snapshot_fence()
    }

    /// Explicit profile-generation transition fence. A caller that learns of a
    /// profile change outside coordinator polling calls this synchronously
    /// before letting coordinator transitions proceed. This also publishes the
    /// owner authoritative connection epoch so idle HTTP waits cancel promptly.
    pub(crate) fn profile_changed(&self, new_generation: u64) -> Vec<WindowEvent> {
        self.connection.profile_changed(new_generation)
    }

    /// Explicit connection/identity loss fence independent of generation.
    /// This is an owner authoritative event that also wakes idle HTTP waits.
    pub(crate) fn connection_changed(&self) -> Vec<WindowEvent> {
        self.connection.connection_changed()
    }

    fn append_forget_progress(
        &self,
        action: Uuid,
        progress: &ForgetProgress,
        events: &mut Vec<ScopedHostOwnerEvent>,
    ) {
        match progress {
            ForgetProgress::Pending {
                token: Some(token), ..
            } => {
                let scope = token.scope().clone();
                events.extend(self.fence_forget_scope(&scope));
                events.push(ScopedHostOwnerEvent::ForgetPending(
                    ScopedHostForgetPendingEvent { action, scope },
                ));
            }
            ForgetProgress::Pending { token: None, .. } => {
                events.push(ScopedHostOwnerEvent::ForgetPendingUnresolved { action });
            }
            ForgetProgress::Forgotten => {}
        }
    }

    fn suspend_action(&self, action: Uuid) -> Vec<ScopedHostOwnerEvent> {
        Self::window_events(self.registry.suspend_action(action))
    }

    fn append_reconcile_begin(
        &self,
        action: Uuid,
        begin: &ForgetBegin,
        events: &mut Vec<ScopedHostOwnerEvent>,
    ) {
        match begin {
            ForgetBegin::PurgePending(token) => {
                // Proven revocation/local Forget: permanently fence the action
                // and exact purge scope, then emit pending work only.
                events.extend(self.fence_forget_action(action));
                let scope = token.scope().clone();
                events.extend(self.fence_forget_scope(&scope));
                events.push(ScopedHostOwnerEvent::ForgetPending(
                    ScopedHostForgetPendingEvent { action, scope },
                ));
            }
            ForgetBegin::LegacyNoCheckpointFinalized => {
                events.extend(self.fence_forget_action(action));
            }
        }
    }

    /// D012 combined Forget. The exact action is fenced synchronously before
    /// coordinator local authority is retired; the exact purge scope is fenced
    /// immediately after the coordinator returns its pending token. Pending
    /// local purge completion remains deferred to the future native bridge.
    pub(crate) fn begin_forget_with_revoke(
        &self,
        action: Uuid,
    ) -> Result<ScopedHostForgetOutcome, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let mut events = Self::window_events(self.sync_connection_fence());
        events.extend(self.fence_forget_action(action));
        let progress = self.coordinator.begin_forget_with_revoke(action)?;
        self.append_forget_progress(action, &progress, &mut events);
        Ok(ScopedHostForgetOutcome { progress, events })
    }

    /// Retry only the pending revoke/local-purge halves. The action is fenced
    /// before any coordinator/network retry work; exact scope is fenced as soon
    /// as returned. No local purge completion/ack is fabricated.
    pub(crate) async fn retry_forget_with_revoke(
        &self,
        action: Uuid,
    ) -> Result<ScopedHostForgetOutcome, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let mut events = Self::window_events(self.sync_connection_fence());
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        events.extend(self.fence_forget_action(action));
        let result = self.coordinator.retry_forget_with_revoke(action).await;
        events.extend(Self::window_events(self.sync_connection_fence()));
        let progress = result?;
        self.append_forget_progress(action, &progress, &mut events);
        Ok(ScopedHostForgetOutcome { progress, events })
    }

    /// Non-secret local persisted approval summaries (including pending
    /// combined Forget and legacy local-only states) without keychain/network.
    pub(crate) fn approval_summaries(&self) -> Result<Vec<ApprovalSummary>, CoordinatorError> {
        self.coordinator.approval_summaries()
    }

    pub(crate) fn discard_unconfirmed_review(&self, action: Uuid) -> bool {
        self.coordinator.discard_unconfirmed_review(action)
    }

    pub(crate) fn approval_summary(
        &self,
        action: Uuid,
    ) -> Result<Option<ApprovalSummary>, CoordinatorError> {
        self.coordinator.approval_summary(action)
    }

    /// Exact durable pending Forget target read without network or
    /// connection-usability checks.
    pub(crate) fn pending_forget_target(
        &self,
        action: Uuid,
    ) -> Result<ForgetRetryTarget, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        self.coordinator.pending_forget_target(action)
    }

    pub(crate) fn pending_forget_targets(
        &self,
    ) -> Result<Vec<ForgetRetryTarget>, CoordinatorError> {
        self.coordinator.pending_forget_targets()
    }

    /// Startup/crash replay fence for durable pending action/scope before
    /// accepting new windows. This never fabricates purge completion.
    pub(crate) fn fence_pending_forget(
        &self,
        action: Uuid,
        scope: Option<&PurgeScope>,
    ) -> Vec<WindowEvent> {
        let mut events = self.registry.fence_forget_action(action);
        if let Some(scope) = scope {
            events.extend(self.registry.fence_forget_scope(scope));
        }
        events
    }

    /// Acknowledge the exact Core-store durable purge completion produced by
    /// the native checkpoint bridge. Local ack is independent of hub
    /// revocation/network availability; the coordinator/store validates exact
    /// token+completion and persists local_purge_complete.
    pub(crate) fn acknowledge_forget_purge(
        &self,
        action: Uuid,
        token: &ForgetToken,
        completion: &PurgeCompletion,
    ) -> Result<ScopedHostForgetOutcome, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let mut events = self.fence_forget_action(action);
        events.extend(self.fence_forget_scope(token.scope()));
        let progress = self
            .coordinator
            .acknowledge_forget_purge(action, token, completion)?;
        self.append_forget_progress(action, &progress, &mut events);
        Ok(ScopedHostForgetOutcome { progress, events })
    }

    /// Post-activation changed fence used by lifecycle adoption failure paths.
    pub(crate) fn fence_window_changed(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError> {
        let _ = self.sync_connection_fence();
        self.registry.fence_window_changed(window_intent)
    }

    /// Reconcile an uncertain approval. Existing/in-flight windows are
    /// reversibly suspended before coordinator/network work so Remembered,
    /// NotRemembered, or transient/unverified errors stay copyable in Paused
    /// state with no retired scope or permanent action marker. Only a proven
    /// Revoked(ForgetBegin) result permanently fences/conceals the action or
    /// exact scope and emits pending work without fabricating completion.
    pub(crate) async fn reconcile_approval(
        &self,
        action: Uuid,
    ) -> Result<ScopedHostReconcileOutcome, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let mut events = Self::window_events(self.sync_connection_fence());
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        events.extend(self.suspend_action(action));
        let result = self.coordinator.reconcile_approval(action).await;
        events.extend(Self::window_events(self.sync_connection_fence()));
        let result = result?;
        if let CoordinatorReconcile::Revoked(begin) = &result {
            self.append_reconcile_begin(action, begin, &mut events);
        }
        Ok(ScopedHostReconcileOutcome { result, events })
    }

    /// Explicit hub-side revocation. Existing/in-flight windows are reversibly
    /// suspended before the network request. After a proven successful revoke,
    /// the captured exact action/profile/receipt/scope is guarded and fenced
    /// synchronously: exact local authority may be terminally concealed, while
    /// non-exact same-binding windows stay conservatively Paused for reconcile.
    /// A different action or profile is never retired. Failure remains
    /// reversible and never implies local revocation.
    pub(crate) async fn revoke_server(
        &self,
        action: Uuid,
    ) -> Result<Vec<ScopedHostOwnerEvent>, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let mut events = Self::window_events(self.sync_connection_fence());
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        let profile_generation = self
            .coordinator
            .native_connection_snapshot()
            .profile_generation;
        events.extend(Self::window_events(
            self.registry
                .suspend_action_profile(action, profile_generation),
        ));
        let result = self.coordinator.revoke_server_with_target(action).await;
        events.extend(Self::window_events(self.sync_connection_fence()));
        match result {
            Ok(success) => {
                events.extend(Self::window_events(
                    self.registry
                        .fence_revoked_target(&success.target, success.exact_authority),
                ));
                Ok(events)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn review_module(
        &self,
        module_id: String,
        label: String,
    ) -> Result<crate::approval_coordinator::ReviewOffer, CoordinatorError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        let result = self.coordinator.review_module(module_id, label).await;
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        result
    }

    pub(crate) async fn confirm_review(
        &self,
        action: Uuid,
    ) -> Result<CommitOutcome, CoordinatorError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        let result = self.coordinator.confirm_review(action).await;
        let _ = self.sync_connection_fence();
        if matches!(result, Ok(CommitOutcome::ForgottenPending { .. })) {
            let _ = self.fence_forget_action(action);
        }
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        result
    }

    pub(crate) async fn request_renewal(
        &self,
        action: Uuid,
        window_intent: WindowIntentId,
    ) -> Result<NativeRenewalGrant, CoordinatorError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        let result = self
            .coordinator
            .request_renewal(action, window_intent)
            .await;
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        result
    }

    pub(crate) async fn consume_renewal_grant(
        &self,
        grant: &NativeRenewalGrant,
        window_intent: WindowIntentId,
    ) -> Result<crate::approval_coordinator::NativeRedemptionRequest, CoordinatorError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        let result = self
            .coordinator
            .consume_renewal_grant(grant, window_intent)
            .await;
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        result
    }

    pub(crate) async fn redeem_renewal_for_host(
        &self,
        grant: &NativeRenewalGrant,
        window_intent: WindowIntentId,
    ) -> Result<SealedPageLease, CoordinatorError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        let result = self
            .coordinator
            .redeem_renewal_for_host(grant, window_intent)
            .await;
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(CoordinatorError::ConnectionChanged);
        }
        result
    }

    pub(crate) fn open_window(
        &self,
        window_intent: WindowIntentId,
        binding: WindowBinding,
    ) -> Result<WindowSnapshot, ScopedHostError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        self.registry.open_window(window_intent, binding)
    }

    pub(crate) fn mark_host_ready(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        self.registry.mark_host_ready(window_intent)
    }

    pub(crate) async fn prepare_candidate(
        &self,
        window_intent: WindowIntentId,
        lease: SealedPageLease,
    ) -> Result<super::CandidateAttempt, ScopedHostError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        let result = self
            .registry
            .prepare_candidate(self.authority(), window_intent, lease)
            .await;
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        result
    }

    pub(crate) async fn activate_initial(
        &self,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> Result<WindowEvent, ScopedHostError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        let result = self
            .registry
            .activate_initial(self.authority(), window_intent, confirmation)
            .await;
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        result
    }

    pub(crate) async fn activate_candidate(
        &self,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> Result<WindowEvent, ScopedHostError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        let result = self
            .registry
            .activate_candidate(self.authority(), window_intent, confirmation)
            .await;
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        result
    }

    pub(crate) fn reject_candidate(
        &self,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> Result<WindowEvent, ScopedHostError> {
        self.registry.reject_candidate(window_intent, confirmation)
    }

    pub(crate) async fn authorize_request(
        &self,
        window_intent: WindowIntentId,
        use_kind: LeaseUse,
    ) -> Result<LeaseAuthorization, ScopedHostError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        let result = self
            .registry
            .authorize_request(self.authority(), window_intent, use_kind)
            .await;
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        result
    }

    pub(crate) async fn begin_dispatch(
        &self,
        authorization: &LeaseAuthorization,
        request: DispatchRequest<'_>,
    ) -> Result<DispatchPermit, ScopedHostError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        let result = self
            .registry
            .begin_dispatch(self.authority(), authorization, request)
            .await;
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHostError::ProfileChanged);
        }
        result
    }

    pub(crate) async fn send_http(
        &self,
        permit: DispatchPermit,
        request: ScopedHttpRequest,
    ) -> Result<ScopedHttpExchange, ScopedHttpError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced));
        }
        let fence: Arc<dyn ConnectionFence> = self.connection.clone();
        self.transport
            .send_with_fence(permit, request, Some(fence))
            .await
    }

    pub(crate) async fn open_socket(
        &self,
        permit: DispatchPermit,
        request: ScopedSocketRequest,
    ) -> Result<ScopedSocket, ScopedSocketError> {
        let _ = self.sync_connection_fence();
        if !self.connection.is_usable() {
            return Err(ScopedSocketError::Cancelled(DispatchCancelled::Fenced));
        }
        let fence: Arc<dyn ConnectionFence> = self.connection.clone();
        self.sockets.open(permit, request, fence).await
    }

    pub(crate) fn head(
        &self,
        exchange: &mut ScopedHttpExchange,
    ) -> Result<ScopedResponseHead, ScopedHttpError> {
        let _ = self.sync_connection_fence();
        exchange.head().cloned()
    }

    pub(crate) async fn next_chunk(
        &self,
        exchange: &mut ScopedHttpExchange,
    ) -> Result<Option<Vec<u8>>, ScopedHttpError> {
        let _ = self.sync_connection_fence();
        exchange.next_chunk().await
    }

    pub(crate) async fn collect_bounded(
        &self,
        mut exchange: ScopedHttpExchange,
        max_bytes: usize,
    ) -> Result<(ScopedResponseHead, Vec<u8>), ScopedHttpError> {
        let head = self.head(&mut exchange)?;
        let mut body = Vec::new();
        while let Some(chunk) = self.next_chunk(&mut exchange).await? {
            if body.len().saturating_add(chunk.len()) > max_bytes {
                return Err(ScopedHttpError::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok((head, body))
    }

    pub(crate) fn suspend_window(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError> {
        self.registry.suspend_window(window_intent)
    }

    /// Close only the target window slot. Stored work and approval state are
    /// not forgotten, revoked, purged or acknowledged.
    pub(crate) fn close_window(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError> {
        self.registry.close_window(window_intent)
    }

    pub(crate) fn window_snapshot(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowSnapshot, ScopedHostError> {
        let _ = self.sync_connection_fence();
        self.registry.window_snapshot(window_intent)
    }

    pub(crate) fn drain_window_events(&self) -> Vec<WindowEvent> {
        self.registry.drain_events()
    }

    pub(crate) fn dispatch_permit_count(&self, window_intent: WindowIntentId) -> usize {
        self.registry.dispatch_permit_count(window_intent)
    }

    pub(crate) fn window_state(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowState, ScopedHostError> {
        self.window_snapshot(window_intent)
            .map(|snapshot| snapshot.state)
    }

    /// Exact non-secret pending token currently retained by combined Forget.
    /// Convenience for native UI/bridge presentation; never an ack/completion.
    pub(crate) fn pending_forget_token<'a>(
        &self,
        outcome: &'a ScopedHostForgetOutcome,
    ) -> Option<&'a ForgetToken> {
        match &outcome.progress {
            ForgetProgress::Pending { token, .. } => token.as_ref(),
            ForgetProgress::Forgotten => None,
        }
    }
}

impl ScopedHostOwner<FilePersistence, KeyringVault, DesktopLocalConnection> {
    /// Production constructor for the combined owner. The coordinator and its
    /// private scoped registry stay inside this owner; callers receive only the
    /// synchronized authority/window/transport façade, not either component to
    /// call independently. The snapshot closure must monotonically advance
    /// `LocalConnectionSnapshot::connection_epoch` on every real connection
    /// transition (including explicit disconnect/reconnect); stale lower/equal
    /// epochs are denied until a newer reconnect snapshot arrives.
    pub(crate) fn open_local(
        config_dir: &Path,
        snapshot: impl Fn() -> LocalConnectionSnapshot + Send + Sync + 'static,
    ) -> Result<Self, ScopedHostOwnerInitError> {
        let coordinator = Arc::new(ApprovalCoordinator::open_local(config_dir, snapshot)?);
        Ok(Self::new(coordinator, Arc::new(ScopedHostRegistry::new()))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval_coordinator::tests::{
        FakePersistence, FakeVault, HostLeaseAuthorityFixture, StaticProbe,
    };
    use crate::approval_coordinator::{
        ApprovalCoordinator, ConnectionKind, LocalConnectionSnapshot, LocalDaemonTransport,
    };
    use crate::scoped_approvals::{Destination, HubIdentity};
    use crate::scoped_host::dispatch::{DispatchCancelled, DispatchRequest};
    use crate::scoped_host::lease::{HostCasConfirmation, HostCasOutcome, LeaseUse};
    use crate::scoped_host::transport::{
        HostEndpoint, ModuleEndpoint, ScopedHttpError, ScopedHttpRequest, ScopedHttpTransport,
        VerifiedLocalHubTarget,
    };
    use crate::scoped_host::{LeaseAuthorization, WindowBinding, WindowEventReason, WindowState};
    use axum::Router;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{Request, StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use futures_util::future::join_all;
    use futures_util::stream;
    use std::sync::Arc;
    use std::sync::Mutex as StdMutex;
    use std::time::Duration;
    use tokio::net::TcpListener;
    use tokio::sync::{Notify, mpsc as tokio_mpsc, oneshot};
    use tokio::task::JoinHandle;

    type FixtureCoordinator =
        ApprovalCoordinator<FakePersistence, FakeVault, LocalDaemonTransport<StaticProbe>>;
    type FixtureOwner = ScopedHostOwner<FakePersistence, FakeVault, StaticProbe>;

    struct ExpectedMaterial {
        page_host: String,
        cookie: String,
        revision: String,
        scope: PurgeScope,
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

    fn owner_for(fixture: &Arc<HostLeaseAuthorityFixture>) -> FixtureOwner {
        let coordinator: Arc<FixtureCoordinator> = fixture.coordinator();
        ScopedHostOwner::new(coordinator, Arc::new(ScopedHostRegistry::new())).unwrap()
    }

    async fn activate_window(
        fixture: &Arc<HostLeaseAuthorityFixture>,
        owner: &FixtureOwner,
        action: Uuid,
        intent: WindowIntentId,
    ) -> ExpectedMaterial {
        let lease = fixture.lease_for(action, intent).await;
        let expected = ExpectedMaterial {
            page_host: lease.page_host().to_owned(),
            cookie: lease.native_page_cookie().to_owned(),
            revision: lease.session_revision().to_owned(),
            scope: lease.purge_scope().clone(),
        };
        let binding = WindowBinding::from_lease(&lease);
        owner.open_window(intent, binding).unwrap();
        let attempt = owner.prepare_candidate(intent, lease).await.unwrap();
        owner.mark_host_ready(intent).unwrap();
        owner
            .activate_initial(intent, confirmation(&attempt))
            .await
            .unwrap();
        expected
    }

    async fn active_module_permit(owner: &FixtureOwner, intent: WindowIntentId) -> DispatchPermit {
        let auth: LeaseAuthorization = owner
            .authorize_request(intent, LeaseUse::Module)
            .await
            .unwrap();
        owner
            .begin_dispatch(&auth, DispatchRequest::active_module(None))
            .await
            .unwrap()
    }

    async fn reattach_candidate(
        fixture: &Arc<HostLeaseAuthorityFixture>,
        owner: &FixtureOwner,
        action: Uuid,
        intent: WindowIntentId,
    ) -> crate::scoped_host::CandidateAttempt {
        let lease = fixture.lease_for(action, intent).await;
        let attempt = owner.prepare_candidate(intent, lease).await.unwrap();
        owner.mark_host_ready(intent).unwrap();
        owner
            .activate_candidate(intent, confirmation(&attempt))
            .await
            .unwrap();
        attempt
    }

    fn last_call(
        fixture: &HostLeaseAuthorityFixture,
    ) -> crate::approval_coordinator::tests::ServerCall {
        fixture.server_calls().pop().expect("server call")
    }

    type StreamSender = tokio_mpsc::Sender<Result<Vec<u8>, std::io::Error>>;

    #[derive(Default)]
    struct OwnerHttpState {
        calls: StdMutex<Vec<String>>,
        stream_sender: StdMutex<Option<StreamSender>>,
        held_senders: StdMutex<Vec<StreamSender>>,
        headers_entered: StdMutex<Option<oneshot::Sender<()>>>,
        headers_release: Notify,
    }

    struct OwnerHttpServer {
        base: String,
        state: Arc<OwnerHttpState>,
        handle: Option<JoinHandle<()>>,
    }

    impl OwnerHttpServer {
        async fn start() -> Self {
            let state = Arc::new(OwnerHttpState::default());
            let app = Router::new()
                .fallback(owner_http_handler)
                .with_state(state.clone());
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let handle = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            Self {
                base: format!("http://{address}"),
                state,
                handle: Some(handle),
            }
        }

        fn call_count(&self) -> usize {
            self.state.calls.lock().unwrap().len()
        }

        fn stream_sender(&self) -> StreamSender {
            self.state
                .stream_sender
                .lock()
                .unwrap()
                .clone()
                .expect("stream sender")
        }

        async fn stop(mut self) {
            if let Some(handle) = self.handle.take() {
                handle.abort();
                let _ = handle.await;
            }
        }
    }

    async fn owner_http_handler(
        State(state): State<Arc<OwnerHttpState>>,
        request: Request<Body>,
    ) -> Response {
        let path = request
            .uri()
            .path_and_query()
            .map(|value| value.as_str().to_owned())
            .unwrap_or_else(|| "/".into());
        state.calls.lock().unwrap().push(path.clone());
        match path.as_str() {
            "/m/notes/held-headers" => {
                if let Some(entered) = state.headers_entered.lock().unwrap().take() {
                    let _ = entered.send(());
                }
                state.headers_release.notified().await;
                (StatusCode::OK, "ok").into_response()
            }
            "/m/notes/hold" => {
                let (tx, rx) = tokio_mpsc::channel::<Result<Vec<u8>, std::io::Error>>(1);
                state.held_senders.lock().unwrap().push(tx);
                let body = Body::from_stream(stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|item| (item, rx))
                }));
                Response::builder()
                    .status(200)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(body)
                    .unwrap()
            }
            "/m/notes/stream" => {
                let (tx, rx) = tokio_mpsc::channel::<Result<Vec<u8>, std::io::Error>>(4);
                if tx.send(Ok(b"event: one\n\n".to_vec())).await.is_err() {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                *state.stream_sender.lock().unwrap() = Some(tx);
                let body = Body::from_stream(stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|item| (item, rx))
                }));
                Response::builder()
                    .status(200)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(body)
                    .unwrap()
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }

    fn owner_for_transport(
        fixture: &Arc<HostLeaseAuthorityFixture>,
        server: &OwnerHttpServer,
    ) -> FixtureOwner {
        let coordinator: Arc<FixtureCoordinator> = fixture.coordinator();
        let registry = Arc::new(ScopedHostRegistry::new());
        let target = VerifiedLocalHubTarget::from_coordinator_base(&server.base).unwrap();
        let transport = ScopedHttpTransport::new(target).unwrap();
        FixtureOwner::new_with_transport(coordinator, registry, transport)
    }

    fn module_request(relative_path: &str) -> ScopedHttpRequest {
        ScopedHttpRequest::Module {
            endpoint: ModuleEndpoint::Page {
                relative_path: relative_path.into(),
                query: None,
            },
            body: None,
        }
    }

    #[tokio::test]
    async fn owner_forget_fences_before_dispatch_and_emits_exact_scope_pending_without_ack() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let expected = activate_window(&fixture, &owner, action, intent).await;
        let mut permit = active_module_permit(&owner, intent).await;
        assert!(permit.before_native_send().is_ok());
        let calls_before = fixture.server_calls().len();

        let outcome = owner.begin_forget_with_revoke(action).unwrap();
        let ForgetProgress::Pending {
            token: Some(token),
            local_purge_complete,
            hub_revoke_complete,
        } = &outcome.progress
        else {
            panic!("combined Forget must stay pending with an exact token");
        };
        assert!(!local_purge_complete);
        assert!(!hub_revoke_complete);
        assert_eq!(token.action(), action);
        assert_eq!(token.scope(), &expected.scope);
        assert_eq!(owner.pending_forget_token(&outcome), Some(token));
        assert!(outcome.events.iter().any(|event| matches!(
            event,
            ScopedHostOwnerEvent::ForgetPending(pending)
                if pending.action == action && pending.scope == expected.scope
        )));
        assert!(outcome.events.iter().any(|event| matches!(
            event,
            ScopedHostOwnerEvent::Window(window)
                if window.window_intent == intent
                    && window.state == WindowState::Concealed
                    && window.reason == WindowEventReason::Forget
        )));
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Concealed
        );
        assert_eq!(permit.before_native_send(), Err(DispatchCancelled::Fenced));
        let err = owner
            .send_http(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: crate::scoped_host::transport::ModuleEndpoint::Page {
                        relative_path: String::new(),
                        query: None,
                    },
                    body: None,
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, ScopedHttpError::Cancelled(DispatchCancelled::Fenced)),
            "unexpected error: {err:?}"
        );
        assert_eq!(fixture.server_calls().len(), calls_before);
        assert_eq!(owner.dispatch_permit_count(intent), 0);

        // A revoke retry may complete the hub half, but local purge remains
        // honestly pending because no native checkpoint bridge exists.
        let retried = owner.retry_forget_with_revoke(action).await.unwrap();
        let ForgetProgress::Pending {
            token: Some(retried_token),
            local_purge_complete,
            ..
        } = &retried.progress
        else {
            panic!("retry must not fabricate local purge completion");
        };
        assert!(!local_purge_complete);
        assert_eq!(retried_token.scope(), &expected.scope);
        assert!(retried.events.iter().any(|event| matches!(
            event,
            ScopedHostOwnerEvent::ForgetPending(pending)
                if pending.action == action && pending.scope == expected.scope
        )));
        fixture.stop().await;
    }

    #[tokio::test]
    async fn owner_close_closes_only_the_target_slot_and_preserves_work_and_approval() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent_a = WindowIntentId::new();
        let intent_b = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let _ = activate_window(&fixture, &owner, action, intent_a).await;
        let _ = activate_window(&fixture, &owner, action, intent_b).await;
        let mut permit_b = active_module_permit(&owner, intent_b).await;
        assert!(permit_b.before_native_send().is_ok());

        let calls_before = fixture.server_calls().len();
        let closed = owner.close_window(intent_a).unwrap();
        assert_eq!(closed.window_intent, intent_a);
        assert_eq!(closed.state, WindowState::Closed);
        assert_eq!(closed.reason, WindowEventReason::Closed);
        assert_eq!(fixture.server_calls().len(), calls_before);
        assert_eq!(
            owner.window_snapshot(intent_a).unwrap().state,
            WindowState::Closed
        );
        assert_eq!(
            owner.window_snapshot(intent_b).unwrap().state,
            WindowState::Active
        );
        assert!(permit_b.before_native_send().is_ok());

        // The remembered approval still authorizes a fresh lease/window; Close
        // neither forgot nor acknowledged purge nor revoked stored work.
        let intent_c = WindowIntentId::new();
        let _ = activate_window(&fixture, &owner, action, intent_c).await;
        assert_eq!(
            owner.window_snapshot(intent_c).unwrap().state,
            WindowState::Active
        );
        drop(permit_b);
        assert_eq!(owner.dispatch_permit_count(intent_b), 0);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn owner_profile_and_connection_changes_fence_before_http_or_authority() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = active_module_permit(&owner, intent).await;
        let calls_before = fixture.server_calls().len();
        fixture.set_profile_generation(2);
        // No explicit profile_changed call: owner must observe the snapshot
        // and synchronously fence registry/windows before any HTTP send.
        let err = owner
            .send_http(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: crate::scoped_host::transport::ModuleEndpoint::Page {
                        relative_path: String::new(),
                        query: None,
                    },
                    body: None,
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, ScopedHttpError::Cancelled(DispatchCancelled::Fenced)),
            "unexpected error: {err:?}"
        );
        assert_eq!(fixture.server_calls().len(), calls_before);
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Changed
        );
        assert_eq!(owner.dispatch_permit_count(intent), 0);
        assert!(
            owner
                .authorize_request(intent, LeaseUse::Module)
                .await
                .is_err()
        );
        fixture.stop().await;

        // Connection loss with the same profile generation still fences.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = active_module_permit(&owner, intent).await;
        let calls_before = fixture.server_calls().len();
        fixture.set_snapshot(LocalConnectionSnapshot {
            profile_generation: 1,
            connection_epoch: 2,
            kind: ConnectionKind::Disconnected,
            machine: Some("studio".into()),
        });
        let err = owner
            .send_http(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: crate::scoped_host::transport::ModuleEndpoint::Page {
                        relative_path: String::new(),
                        query: None,
                    },
                    body: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ScopedHttpError::Cancelled(DispatchCancelled::Fenced)
        ));
        assert_eq!(fixture.server_calls().len(), calls_before);
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Changed
        );
        fixture.stop().await;
    }

    #[tokio::test]
    async fn owner_reconcile_remembered_keeps_copyable_window_and_allows_fresh_candidate() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let mut permit = active_module_permit(&owner, intent).await;
        assert!(permit.before_native_send().is_ok());
        let reconciled = owner.reconcile_approval(action).await.unwrap();
        assert_eq!(reconciled.result, CoordinatorReconcile::Remembered);
        assert!(reconciled.events.iter().any(|event| matches!(
            event,
            ScopedHostOwnerEvent::Window(window)
                if window.window_intent == intent
                    && window.state == WindowState::Paused
                    && window.reason == WindowEventReason::Suspended
                    && window.dom_retained
        )));
        assert!(
            !reconciled
                .events
                .iter()
                .any(|event| matches!(event, ScopedHostOwnerEvent::ForgetPending(_)))
        );
        assert_eq!(permit.before_native_send(), Err(DispatchCancelled::Fenced));
        drop(permit);
        let pending = owner.window_snapshot(intent).unwrap();
        assert_eq!(pending.state, WindowState::Paused);
        assert!(pending.last_event.dom_retained);
        assert!(pending.last_event.reason == WindowEventReason::Suspended);
        assert!(pending.candidate.is_none());
        // The action/scope were suspended reversibly, not forgotten: a fresh
        // verified candidate for the remembered approval can reopen the window.
        let _ = reattach_candidate(&fixture, &owner, action, intent).await;
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Active
        );
        fixture.stop().await;
    }

    #[tokio::test]
    async fn owner_reconcile_unverified_keeps_copyable_dom_and_does_not_retire_scope() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let mut permit = active_module_permit(&owner, intent).await;
        assert!(permit.before_native_send().is_ok());
        fixture.set_policy_deny(true);
        assert!(owner.reconcile_approval(action).await.is_err());
        assert_eq!(permit.before_native_send(), Err(DispatchCancelled::Fenced));
        drop(permit);
        let snapshot = owner.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        assert!(snapshot.last_event.dom_retained);
        assert!(snapshot.last_event.reason == WindowEventReason::Suspended);
        assert!(snapshot.candidate.is_none());
        fixture.set_policy_deny(false);
        let _ = reattach_candidate(&fixture, &owner, action, intent).await;
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Active
        );
        fixture.stop().await;

        // Missing/unverified hub list (NotRemembered) likewise stays copyable
        // in Paused state without retiring the action/scope.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let candidate_lease = fixture.lease_for(action, intent).await;
        let mut permit = active_module_permit(&owner, intent).await;
        assert!(permit.before_native_send().is_ok());
        fixture.clear_server_approvals();
        let reconciled = owner.reconcile_approval(action).await.unwrap();
        assert_eq!(reconciled.result, CoordinatorReconcile::NotRemembered);
        assert_eq!(permit.before_native_send(), Err(DispatchCancelled::Fenced));
        drop(permit);
        let snapshot = owner.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        assert!(snapshot.last_event.dom_retained);
        assert!(snapshot.last_event.reason == WindowEventReason::Suspended);
        let attempt = owner
            .prepare_candidate(intent, candidate_lease)
            .await
            .unwrap();
        owner.mark_host_ready(intent).unwrap();
        owner
            .activate_candidate(intent, confirmation(&attempt))
            .await
            .unwrap();
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Active
        );
        fixture.stop().await;
    }

    #[tokio::test]
    async fn owner_failed_revoke_suspends_without_implying_revoked_and_allows_retry() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let mut permit = active_module_permit(&owner, intent).await;
        assert!(permit.before_native_send().is_ok());
        fixture.set_policy_deny(true);
        assert!(owner.revoke_server(action).await.is_err());
        assert_eq!(permit.before_native_send(), Err(DispatchCancelled::Fenced));
        drop(permit);
        let snapshot = owner.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        assert!(snapshot.last_event.dom_retained);
        assert!(snapshot.last_event.reason == WindowEventReason::Suspended);
        fixture.set_policy_deny(false);
        // Retrying a fresh candidate must not return ScopeForgotten; local
        // authority is still remembered after the failed revoke.
        let _ = reattach_candidate(&fixture, &owner, action, intent).await;
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Active
        );
        // A successful retry with exact local authority terminal-fences the
        // target action/profile; the earlier failure was not permanent.
        let events = owner.revoke_server(action).await.unwrap();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ScopedHostOwnerEvent::Window(_)))
        );
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Concealed
        );
        fixture.stop().await;
    }

    #[tokio::test]
    async fn owner_proven_revoked_reconcile_permanently_fences_exact_scope() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let expected = activate_window(&fixture, &owner, action, intent).await;
        let pre_revoked_lease = fixture.lease_for(action, intent).await;
        let mut permit = active_module_permit(&owner, intent).await;
        assert!(permit.before_native_send().is_ok());
        let revoke_events = owner.revoke_server(action).await.unwrap();
        assert!(revoke_events.iter().any(|event| matches!(
            event,
            ScopedHostOwnerEvent::Window(window)
                if window.window_intent == intent
                    && window.state == WindowState::Concealed
                    && window.reason == WindowEventReason::Forget
        )));
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Concealed
        );
        let reconciled = owner.reconcile_approval(action).await.unwrap();
        assert!(matches!(
            reconciled.result,
            CoordinatorReconcile::Revoked(ForgetBegin::PurgePending(_))
        ));
        assert!(reconciled.events.iter().any(|event| matches!(
            event,
            ScopedHostOwnerEvent::ForgetPending(pending)
                if pending.action == action && pending.scope == expected.scope
        )));
        assert_eq!(permit.before_native_send(), Err(DispatchCancelled::Fenced));
        drop(permit);
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Concealed
        );
        // Proven revoked/ForgetPending is permanently fenced: even an already
        // issued candidate lease for this action cannot install.
        assert_eq!(
            owner
                .prepare_candidate(intent, pre_revoked_lease)
                .await
                .map(|_| ()),
            Err(ScopedHostError::ScopeForgotten)
        );
        fixture.stop().await;
    }

    #[tokio::test]
    async fn owner_http_uses_coordinator_fixed_target_and_sealed_material_only() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let expected = activate_window(&fixture, &owner, action, intent).await;
        let calls_before = fixture.server_calls().len();

        let auth = owner
            .authorize_request(intent, LeaseUse::Host)
            .await
            .unwrap();
        let permit = owner
            .begin_dispatch(&auth, DispatchRequest::active_host(None))
            .await
            .unwrap();
        let exchange = owner
            .send_http(
                permit,
                ScopedHttpRequest::Host {
                    endpoint: HostEndpoint::Session,
                    body: None,
                },
            )
            .await
            .unwrap();
        let (head, body) = owner.collect_bounded(exchange, 4096).await.unwrap();
        assert_eq!(head.status(), 200);
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["session_revision"], expected.revision);
        let calls = fixture.server_calls();
        assert_eq!(calls.len(), calls_before + 1);
        let call = &calls[calls_before];
        assert_eq!(call.path, "/__orqella/session");
        assert_eq!(call.page_host.as_deref(), Some(expected.page_host.as_str()));
        assert_eq!(call.cookie.as_deref(), Some(expected.cookie.as_str()));
        assert!(call.bootstrap.is_none());
        assert!(call.revision.is_none());
        assert!(
            !call
                .cookie
                .as_deref()
                .unwrap_or_default()
                .contains("orqella_session")
        );

        // Active Host API requests carry the exact sealed revision.
        let auth = owner
            .authorize_request(intent, LeaseUse::Host)
            .await
            .unwrap();
        let permit = owner
            .begin_dispatch(
                &auth,
                DispatchRequest::active_host(Some(expected.revision.as_str())),
            )
            .await
            .unwrap();
        let exchange = owner
            .send_http(
                permit,
                ScopedHttpRequest::Host {
                    endpoint: HostEndpoint::Info,
                    body: None,
                },
            )
            .await
            .unwrap();
        let (head, _) = owner.collect_bounded(exchange, 4096).await.unwrap();
        assert_eq!(head.status(), 200);
        let call = last_call(&fixture);
        assert_eq!(call.path, "/api/v1/info");
        assert_eq!(call.page_host.as_deref(), Some(expected.page_host.as_str()));
        assert_eq!(call.cookie.as_deref(), Some(expected.cookie.as_str()));
        assert_eq!(call.revision.as_deref(), Some(expected.revision.as_str()));
        assert!(call.bootstrap.is_none());
        assert_eq!(owner.dispatch_permit_count(intent), 0);
        fixture.stop().await;
    }
    #[tokio::test]
    async fn owner_connection_events_cancel_held_headers_and_snapshot_revalidates_after_headers() {
        // Owner authoritative profile event cancels a request waiting on headers.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = OwnerHttpServer::start().await;
        let owner = owner_for_transport(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = active_module_permit(&owner, intent).await;
        let (entered_tx, entered_rx) = oneshot::channel();
        *server.state.headers_entered.lock().unwrap() = Some(entered_tx);
        let state = server.state.clone();
        let send = owner.send_http(permit, module_request("held-headers"));
        tokio::pin!(send);
        let change = async {
            entered_rx.await.unwrap();
            fixture.set_profile_generation(2);
            owner.profile_changed(2);
            state.headers_release.notify_one();
        };
        let (result, ()) =
            tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(send, change) })
                .await
                .expect("held headers must cancel promptly");
        assert!(matches!(
            result,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert_eq!(server.call_count(), 1);
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Changed
        );
        server.stop().await;
        fixture.stop().await;

        // Snapshot change without an owner event is revalidated after the
        // header await before any exchange/response is returned.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = OwnerHttpServer::start().await;
        let owner = owner_for_transport(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = active_module_permit(&owner, intent).await;
        let (entered_tx, entered_rx) = oneshot::channel();
        *server.state.headers_entered.lock().unwrap() = Some(entered_tx);
        let state = server.state.clone();
        let send = owner.send_http(permit, module_request("held-headers"));
        tokio::pin!(send);
        let release = async {
            entered_rx.await.unwrap();
            fixture.set_profile_generation(2);
            state.headers_release.notify_one();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(send, release)
        })
        .await
        .expect("post-header revalidation must complete");
        assert!(matches!(
            result,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert_eq!(server.call_count(), 1);
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Changed
        );
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn owner_connection_events_cancel_idle_chunk_and_snapshot_revalidates_after_chunk() {
        // Owner authoritative event wakes an idle chunk wait and cancels it.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = OwnerHttpServer::start().await;
        let owner = owner_for_transport(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = active_module_permit(&owner, intent).await;
        let mut exchange = owner
            .send_http(permit, module_request("stream"))
            .await
            .unwrap();
        assert_eq!(
            owner.next_chunk(&mut exchange).await.unwrap().as_deref(),
            Some(b"event: one\n\n".as_slice())
        );
        let state = server.state.clone();
        let next = owner.next_chunk(&mut exchange);
        let change = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            fixture.set_profile_generation(2);
            owner.profile_changed(2);
            state.headers_release.notify_one();
        };
        let (result, ()) =
            tokio::time::timeout(Duration::from_secs(1), async { tokio::join!(next, change) })
                .await
                .expect("idle stream wait must cancel promptly on owner event");
        assert!(matches!(
            result,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert!(matches!(
            owner.next_chunk(&mut exchange).await,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        server.stop().await;
        fixture.stop().await;

        // If the snapshot changes while a chunk is awaited without an owner
        // event, the chunk await itself revalidates and drops the late chunk.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = OwnerHttpServer::start().await;
        let owner = owner_for_transport(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = active_module_permit(&owner, intent).await;
        let mut exchange = owner
            .send_http(permit, module_request("stream"))
            .await
            .unwrap();
        assert_eq!(
            owner.next_chunk(&mut exchange).await.unwrap().as_deref(),
            Some(b"event: one\n\n".as_slice())
        );
        let stream_sender = server.stream_sender();
        let next = owner.next_chunk(&mut exchange);
        let deliver = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            fixture.set_profile_generation(2);
            stream_sender
                .send(Ok(b"event: late\n\n".to_vec()))
                .await
                .unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(next, deliver)
        })
        .await
        .expect("post-chunk revalidation must complete");
        assert!(matches!(
            result,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Changed
        );
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn owner_connection_events_and_snapshot_revalidation_cancel_held_semaphore_wait() {
        // All 64 concurrency slots held open; an owner event cancels the 65th
        // wait without sending a request.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = OwnerHttpServer::start().await;
        let owner = owner_for_transport(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let auth = owner
            .authorize_request(intent, LeaseUse::Module)
            .await
            .unwrap();
        let mut permits = Vec::new();
        for _ in 0..64 {
            permits.push(
                owner
                    .begin_dispatch(&auth, DispatchRequest::active_module(None))
                    .await
                    .unwrap(),
            );
        }
        let exchanges = join_all(
            permits
                .into_iter()
                .map(|permit| owner.send_http(permit, module_request("hold"))),
        )
        .await;
        let exchanges: Vec<_> = exchanges
            .into_iter()
            .map(|result| result.expect("held exchange"))
            .collect();
        assert_eq!(server.call_count(), 64);
        let permit65 = owner
            .begin_dispatch(&auth, DispatchRequest::active_module(None))
            .await
            .unwrap();
        let send65 = owner.send_http(permit65, module_request("hold"));
        let trigger = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            fixture.set_profile_generation(2);
            owner.profile_changed(2);
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(send65, trigger)
        })
        .await
        .expect("held semaphore wait must cancel on owner event");
        assert!(matches!(
            result,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert_eq!(server.call_count(), 64);
        drop(exchanges);
        server.stop().await;
        fixture.stop().await;

        // Snapshot change without owner event is revalidated after acquiring a
        // released semaphore slot, before the 65th HTTP send.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = OwnerHttpServer::start().await;
        let owner = owner_for_transport(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let auth = owner
            .authorize_request(intent, LeaseUse::Module)
            .await
            .unwrap();
        let mut permits = Vec::new();
        for _ in 0..64 {
            permits.push(
                owner
                    .begin_dispatch(&auth, DispatchRequest::active_module(None))
                    .await
                    .unwrap(),
            );
        }
        let exchanges = join_all(
            permits
                .into_iter()
                .map(|permit| owner.send_http(permit, module_request("hold"))),
        )
        .await;
        let mut exchanges: Vec<_> = exchanges
            .into_iter()
            .map(|result| result.expect("held exchange"))
            .collect();
        assert_eq!(server.call_count(), 64);
        let permit65 = owner
            .begin_dispatch(&auth, DispatchRequest::active_module(None))
            .await
            .unwrap();
        let send65 = owner.send_http(permit65, module_request("hold"));
        let release_one = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            fixture.set_profile_generation(2);
            let _ = exchanges.pop();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(send65, release_one)
        })
        .await
        .expect("post-semaphore revalidation must complete");
        assert!(matches!(
            result,
            Err(ScopedHttpError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert_eq!(server.call_count(), 64);
        drop(exchanges);
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn owner_reverse_stale_snapshot_completion_cannot_supersede_newer_profile() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let _ = activate_window(&fixture, &owner, action, intent).await;

        // Observed profile moves to generation 2; open a newer synthetic
        // window bound to generation 2 to detect any stale fence regression.
        fixture.set_profile_generation(2);
        let _ = owner.sync_connection_fence();
        let newer_intent = WindowIntentId::new();
        let newer_binding = WindowBinding::new(
            Uuid::new_v4(),
            HubIdentity {
                machine: "studio".into(),
                installation: Uuid::new_v4(),
            },
            Uuid::new_v4(),
            Destination::Module { id: "notes".into() },
            2,
        )
        .unwrap();
        owner.open_window(newer_intent, newer_binding).unwrap();
        assert_eq!(
            owner.window_snapshot(newer_intent).unwrap().state,
            WindowState::New
        );

        // A late older snapshot (generation 1) and stale explicit event must
        // neither regress observed state nor fence the generation-2 window.
        fixture.set_profile_generation(1);
        assert!(owner.sync_connection_fence().is_empty());
        assert!(owner.profile_changed(1).is_empty());
        assert_eq!(
            owner.window_snapshot(newer_intent).unwrap().state,
            WindowState::New
        );
        fixture.stop().await;
    }
    #[tokio::test]
    async fn owner_held_revoke_reattach_success_fences_exact_target_not_unrelated() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let unrelated_action = fixture.remember("other").await;
        let intent = WindowIntentId::new();
        let unrelated_intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let _ = activate_window(&fixture, &owner, unrelated_action, unrelated_intent).await;
        let mut unrelated_permit = active_module_permit(&owner, unrelated_intent).await;
        assert!(unrelated_permit.before_native_send().is_ok());

        // Synthetic same-action newer-profile window must remain unrelated.
        let profile_two_intent = WindowIntentId::new();
        let profile_two_binding = WindowBinding::new(
            action,
            HubIdentity {
                machine: "studio".into(),
                installation: Uuid::new_v4(),
            },
            Uuid::new_v4(),
            Destination::Module { id: "notes".into() },
            2,
        )
        .unwrap();
        owner
            .open_window(profile_two_intent, profile_two_binding)
            .unwrap();

        let (entered_rx, release_tx) = fixture.hold_next_revoke();
        let revoke = owner.revoke_server(action);
        let reattach = async {
            entered_rx.await.unwrap();
            // A concurrent fresh candidate becomes Active while the revoke
            // response is still held by the hub.
            let _ = reattach_candidate(&fixture, &owner, action, intent).await;
            assert_eq!(
                owner.window_snapshot(intent).unwrap().state,
                WindowState::Active
            );
            let permit = active_module_permit(&owner, intent).await;
            release_tx.send(()).unwrap();
            permit
        };
        let (revoked, mut reattached_permit) =
            tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(revoke, reattach)
            })
            .await
            .expect("held revoke/reattach must complete");
        let events = revoked.unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            ScopedHostOwnerEvent::Window(window)
                if window.window_intent == intent
                    && window.state == WindowState::Concealed
                    && window.reason == WindowEventReason::Forget
        )));
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Concealed
        );
        assert_eq!(
            reattached_permit.before_native_send(),
            Err(DispatchCancelled::Fenced)
        );
        drop(reattached_permit);
        // Exact target is terminally fenced for future candidates.
        let lease = fixture.lease_for(action, intent).await;
        assert_eq!(
            owner.prepare_candidate(intent, lease).await.map(|_| ()),
            Err(ScopedHostError::ScopeForgotten)
        );
        // Unrelated action/profile windows and permits are untouched.
        assert_eq!(
            owner.window_snapshot(unrelated_intent).unwrap().state,
            WindowState::Active
        );
        assert!(unrelated_permit.before_native_send().is_ok());
        assert_eq!(
            owner.window_snapshot(profile_two_intent).unwrap().state,
            WindowState::New
        );
        drop(unrelated_permit);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn owner_reverse_same_profile_disconnect_reconnect_epoch_ordering() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let owner = owner_for(&fixture);
        let _ = activate_window(&fixture, &owner, action, intent).await;

        // Explicit disconnect event is latched at the current provider epoch
        // while the provider snapshot is still the stale same-profile Local.
        owner.connection_changed();
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Changed
        );
        assert!(owner.sync_connection_fence().is_empty());
        let blocked_intent = WindowIntentId::new();
        let blocked_binding = WindowBinding::new(
            action,
            HubIdentity {
                machine: "studio".into(),
                installation: Uuid::new_v4(),
            },
            Uuid::new_v4(),
            Destination::Module { id: "notes".into() },
            1,
        )
        .unwrap();
        assert_eq!(
            owner
                .open_window(blocked_intent, blocked_binding.clone())
                .map(|_| ()),
            Err(ScopedHostError::ProfileChanged)
        );

        // Provider observes disconnect at epoch 2; a stale same-profile Local
        // epoch-2 completion arriving afterwards is still denied.
        fixture.set_snapshot(LocalConnectionSnapshot {
            profile_generation: 1,
            connection_epoch: 2,
            kind: ConnectionKind::Disconnected,
            machine: Some("studio".into()),
        });
        let _ = owner.sync_connection_fence();
        fixture.set_snapshot(LocalConnectionSnapshot {
            profile_generation: 1,
            connection_epoch: 2,
            kind: ConnectionKind::Local,
            machine: Some("studio".into()),
        });
        assert!(owner.sync_connection_fence().is_empty());
        assert_eq!(
            owner
                .open_window(blocked_intent, blocked_binding.clone())
                .map(|_| ()),
            Err(ScopedHostError::ProfileChanged)
        );

        // Genuine reconnect advances to epoch 3 and recovers without latch.
        fixture.set_snapshot(LocalConnectionSnapshot {
            profile_generation: 1,
            connection_epoch: 3,
            kind: ConnectionKind::Local,
            machine: Some("studio".into()),
        });
        let _ = owner.sync_connection_fence();
        let reconnect_intent = WindowIntentId::new();
        let lease = fixture.lease_for(action, reconnect_intent).await;
        let binding = WindowBinding::from_lease(&lease);
        owner.open_window(reconnect_intent, binding).unwrap();
        let attempt = owner
            .prepare_candidate(reconnect_intent, lease)
            .await
            .unwrap();
        owner.mark_host_ready(reconnect_intent).unwrap();
        owner
            .activate_initial(reconnect_intent, confirmation(&attempt))
            .await
            .unwrap();
        assert_eq!(
            owner.window_snapshot(reconnect_intent).unwrap().state,
            WindowState::Active
        );
        fixture.stop().await;
    }

    #[tokio::test]
    async fn pending_forget_targets_ack_require_exact_token_and_preserve_unrelated_windows() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let owner = owner_for(&fixture);
        let action_a = fixture.remember("notes").await;
        let action_b = fixture.remember("other").await;
        let intent_a = WindowIntentId::new();
        let intent_b = WindowIntentId::new();
        activate_window(&fixture, &owner, action_a, intent_a).await;
        activate_window(&fixture, &owner, action_b, intent_b).await;

        let begin_a = owner.begin_forget_with_revoke(action_a).unwrap();
        let begin_b = owner.begin_forget_with_revoke(action_b).unwrap();
        let token_a = ForgetProgress::token(&begin_a.progress)
            .cloned()
            .expect("action a token");
        let token_b = ForgetProgress::token(&begin_b.progress)
            .cloned()
            .expect("action b token");
        assert_eq!(token_a.action(), action_a);
        assert_eq!(token_b.action(), action_b);
        assert_eq!(
            owner.window_snapshot(intent_a).unwrap().state,
            WindowState::Concealed
        );
        assert_eq!(
            owner.window_snapshot(intent_b).unwrap().state,
            WindowState::Concealed
        );

        let target_a = owner.pending_forget_target(action_a).unwrap();
        let target_b = owner.pending_forget_target(action_b).unwrap();
        assert_eq!(target_a.action, action_a);
        assert_eq!(target_b.action, action_b);
        assert!(!target_a.local_purge_complete);
        let targets = owner.pending_forget_targets().unwrap();
        assert_eq!(targets.len(), 2);
        assert!(targets.iter().any(|target| target.action == action_a));
        assert!(targets.iter().any(|target| target.action == action_b));

        // Wrong exact token/completion cannot acknowledge the other action.
        let completion_b = PurgeCompletion::from_verified_bridge(&token_b);
        assert!(
            owner
                .acknowledge_forget_purge(action_a, &token_b, &completion_b)
                .is_err()
        );
        assert!(
            !owner
                .pending_forget_target(action_a)
                .unwrap()
                .local_purge_complete
        );
        // Correct exact token marks only its own action's local half.
        let completion_a = PurgeCompletion::from_verified_bridge(&token_a);
        let ack_a = owner
            .acknowledge_forget_purge(action_a, &token_a, &completion_a)
            .unwrap();
        match ack_a.progress {
            ForgetProgress::Pending {
                local_purge_complete: true,
                hub_revoke_complete: false,
                ..
            } => {}
            other => panic!("unexpected ack progress: {other:?}"),
        }
        assert!(
            owner
                .pending_forget_target(action_a)
                .unwrap()
                .local_purge_complete
        );
        assert!(
            !owner
                .pending_forget_target(action_b)
                .unwrap()
                .local_purge_complete
        );

        // Startup fence for an already-fenced action is idempotent and emits
        // no fabricated completion for an unknown/new window.
        let fence_events = owner.fence_pending_forget(action_a, Some(token_a.scope()));
        assert!(fence_events.is_empty());
        fixture.stop().await;
    }
}
