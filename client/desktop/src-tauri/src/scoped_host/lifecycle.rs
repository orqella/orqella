//! Native scoped-host lifecycle orchestration.
//!
//! Owns the accepted `ScopedHostBackend`, listener, window records, per-action
//! single-flight locks, JS control-delivery state, lifecycle hooks and
//! pending-Forget cleanup. Core authority, lease validation, D012 durable
//! Forget state and checkpoint storage remain in their existing layers; this
//! module only orders native fence/candidate/two-phase adoption/conceal/ack
//! operations and never creates a Rust checkpoint database or claims a
//! finished production AppState/UI launch.

use super::bridge::{
    BackendFuture, BridgeError, ControlMethod, ControlResult, ScopedHostBackend, WindowDescriptor,
    WindowPhase, WindowRecord,
};
use super::lease::{
    CandidateAttempt, HostCasConfirmation, HostCasOutcome, ScopedHostError, WindowBinding,
    WindowEvent, WindowEventReason, WindowState,
};
use super::listener::{ListenerError, ListenerState, ScopedHostListener};
use super::owner::ScopedHostOwnerEvent;
use crate::approval_coordinator::{CoordinatorError, WindowIntentId};
use crate::scoped_approvals::{
    ForgetProgress, ForgetRetryTarget, ForgetToken, PurgeCompletion, PurgeScope,
};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

const CONTROL_WAIT: Duration = Duration::from_secs(16);
// Registered before window/page start; therefore this native deadline expires
// no later than the Surface Host's 10 s attach timer, and handle_attach rejects
// any late message even when the polling timeout driver is delayed.
const DEFAULT_ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(test))]
const FORCE_CLOSE_WAIT: Duration = Duration::from_secs(2);
#[cfg(test)]
const FORCE_CLOSE_WAIT: Duration = Duration::from_millis(40);
const MAX_DELIVERY_ATTEMPTS: u32 = 8;
const MAX_FLUSH_STEPS: usize = 4;

#[cfg(test)]
pub(crate) struct CommitTestGate {
    reached: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
}

#[cfg(test)]
impl CommitTestGate {
    pub(crate) fn new() -> Self {
        Self {
            reached: tokio::sync::Semaphore::new(0),
            release: tokio::sync::Semaphore::new(0),
        }
    }

    pub(crate) async fn wait_reached(&self) {
        let _ = self.reached.acquire().await;
    }

    pub(crate) fn release(&self) {
        self.release.add_permits(1);
    }

    async fn wait_release(&self) {
        let _ = self.release.acquire().await;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LifecycleError {
    Coordinator(CoordinatorError),
    Host(ScopedHostError),
    Bridge(BridgeError),
    InvalidState(&'static str),
    HiddenPurge(String),
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Coordinator(error) => write!(f, "scoped lifecycle coordinator: {error}"),
            Self::Host(error) => write!(f, "scoped lifecycle host: {error}"),
            Self::Bridge(error) => write!(f, "scoped lifecycle bridge: {error}"),
            Self::InvalidState(reason) => write!(f, "scoped lifecycle state: {reason}"),
            Self::HiddenPurge(error) => write!(f, "hidden scope purge failed: {error}"),
        }
    }
}

impl std::error::Error for LifecycleError {}

impl From<CoordinatorError> for LifecycleError {
    fn from(value: CoordinatorError) -> Self {
        Self::Coordinator(value)
    }
}
impl From<ScopedHostError> for LifecycleError {
    fn from(value: ScopedHostError) -> Self {
        Self::Host(value)
    }
}
impl From<BridgeError> for LifecycleError {
    fn from(value: BridgeError) -> Self {
        Self::Bridge(value)
    }
}
impl From<ListenerError> for LifecycleError {
    fn from(value: ListenerError) -> Self {
        Self::InvalidState(match value {
            ListenerError::ProfilePort(_) => "listener profile port unavailable",
            ListenerError::Bind(_) => "listener bind unavailable",
        })
    }
}

/// Async authority revalidation callback propagated from the trusted Home
/// command boundary into stateful lifecycle stages. It must not hold a mutex
/// across its I/O; `false` stops the guarded command before its next side
/// effect.
pub(crate) type CommandGuard =
    Arc<dyn Fn() -> BackendFuture<'static, bool> + Send + Sync + 'static>;

async fn command_guard_allows(guard: Option<&CommandGuard>) -> Result<(), LifecycleError> {
    if let Some(guard) = guard
        && !guard().await
    {
        return Err(LifecycleError::Coordinator(
            CoordinatorError::ConnectionChanged,
        ));
    }
    Ok(())
}

struct OpenOwnerCleanup {
    backend: Arc<dyn ScopedHostBackend>,
    intent: WindowIntentId,
    armed: bool,
}

impl OpenOwnerCleanup {
    fn new(backend: Arc<dyn ScopedHostBackend>, intent: WindowIntentId) -> Self {
        Self {
            backend,
            intent,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OpenOwnerCleanup {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.backend.close_window(self.intent);
        }
    }
}

/// Narrow app-layer lifetime hooks. Production AppState wiring can map these
/// to `acquire_native_window`/`release_native_window` later; the harness maps
/// them to the same counters. Hidden purge hosts never call them.
#[derive(Clone)]
pub(crate) struct LifecycleHooks {
    pub(crate) on_window_acquired: Arc<dyn Fn() + Send + Sync + 'static>,
    pub(crate) on_window_released: Arc<dyn Fn() + Send + Sync + 'static>,
    pub(crate) on_window_closed: Arc<dyn Fn(WindowIntentId) + Send + Sync + 'static>,
}

impl Default for LifecycleHooks {
    fn default() -> Self {
        Self {
            on_window_acquired: Arc::new(|| {}),
            on_window_released: Arc::new(|| {}),
            on_window_closed: Arc::new(|_| {}),
        }
    }
}

impl LifecycleHooks {
    pub(crate) fn new(
        on_window_acquired: impl Fn() + Send + Sync + 'static,
        on_window_released: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            on_window_acquired: Arc::new(on_window_acquired),
            on_window_released: Arc::new(on_window_released),
            on_window_closed: Arc::new(|_| {}),
        }
    }

    pub(crate) fn with_window_closed(
        mut self,
        on_window_closed: impl Fn(WindowIntentId) + Send + Sync + 'static,
    ) -> Self {
        self.on_window_closed = Arc::new(on_window_closed);
        self
    }
}

/// Pluggable minimal hidden trusted purge consumer. Implementations run in the
/// same persistent WebKit profile/origin and must return the exact cleared
/// scope from Core `recovery-store.js` only. The default fails closed so no
/// checkpoint purge is acknowledged without real store evidence.
pub(crate) trait HiddenPurgeExecutor: Send + Sync + 'static {
    fn purge_scope<'a>(
        &'a self,
        scope: PurgeScope,
        trusted_origin: &'a str,
        webkit_dir: &'a Path,
    ) -> BackendFuture<'a, Result<PurgeScope, String>>;
}

pub(crate) struct UnavailableHiddenPurge;

impl HiddenPurgeExecutor for UnavailableHiddenPurge {
    fn purge_scope<'a>(
        &'a self,
        _scope: PurgeScope,
        _trusted_origin: &'a str,
        _webkit_dir: &'a Path,
    ) -> BackendFuture<'a, Result<PurgeScope, String>> {
        Box::pin(async { Err("hidden purge host executor is unavailable".into()) })
    }
}

#[derive(Clone)]
pub(crate) struct OpenedWindow {
    pub(crate) intent: WindowIntentId,
    pub(crate) record: Arc<WindowRecord>,
    pub(crate) action: Uuid,
    pub(crate) purge_scope: PurgeScope,
}

#[derive(Clone)]
pub(crate) struct LiveWindowInfo {
    pub(crate) intent: WindowIntentId,
    pub(crate) action: Uuid,
    pub(crate) module_id: String,
    pub(crate) phase: WindowPhase,
    pub(crate) purge_scope: PurgeScope,
}

#[derive(Clone)]
pub(crate) struct FocusTarget {
    pub(crate) record: Arc<WindowRecord>,
    pub(crate) action_epoch: u64,
    pub(crate) window_epoch: u64,
}

pub(crate) enum FocusTargetState {
    Presentable(FocusTarget),
    Changed,
    Fenced,
    Gone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RenewalOutcome {
    pub(crate) state: WindowState,
    pub(crate) revision: Option<String>,
    pub(crate) purge_scope: Option<PurgeScope>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ForgetLifecycleOutcome {
    pub(crate) progress: ForgetProgress,
    pub(crate) cleared_live: usize,
    pub(crate) hidden_purge_used: bool,
    pub(crate) error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActionToken {
    action: Uuid,
    epoch: u64,
}

#[derive(Default)]
struct DeliveryState {
    desired: Option<WindowPhase>,
    sequence: u64,
    delivered: Option<WindowPhase>,
    delivered_generation: Option<u64>,
    attempts: u32,
}

struct LifecycleWindow {
    record: Arc<WindowRecord>,
    action: Uuid,
    purge_scope: PurgeScope,
    delivery: DeliveryState,
    /// Fence/window-lifecycle epoch, distinct from the record's benign phase
    /// transition counter. Incremented when a window enters Changed,
    /// Concealed, or Disposed; normal Attaching/Open/renewal phase progress
    /// leaves it unchanged.
    window_epoch: u64,
}

struct LifecycleState {
    windows: HashMap<Uuid, LifecycleWindow>,
    action_epochs: HashMap<Uuid, u64>,
    fenced_actions: HashSet<Uuid>,
    startup_ready: bool,
    reopen_requests: Vec<WindowIntentId>,
}

impl LifecycleState {
    fn enqueue(&mut self, key: Uuid, target: WindowPhase) {
        if !matches!(
            target,
            WindowPhase::Changed | WindowPhase::Paused | WindowPhase::Concealed
        ) {
            return;
        }
        let Some(entry) = self.windows.get_mut(&key) else {
            return;
        };
        if entry.record.phase() == WindowPhase::Disposed {
            entry.delivery.desired = None;
            entry.delivery.attempts = 0;
            return;
        }
        if entry.delivery.delivered == Some(target) {
            if entry.delivery.desired == Some(target) {
                entry.delivery.desired = None;
                entry.delivery.attempts = 0;
            }
            return;
        }
        if entry.delivery.desired != Some(target) {
            entry.delivery.sequence = entry.delivery.sequence.saturating_add(1);
            entry.delivery.desired = Some(target);
            entry.delivery.attempts = 0;
        }
    }

    fn apply_phase(
        &mut self,
        intent: WindowIntentId,
        record: &Arc<WindowRecord>,
        target: WindowPhase,
    ) {
        let key = intent.as_uuid();
        if let Some(entry) = self.windows.get_mut(&key) {
            let previous = entry.record.phase();
            entry.record.set_phase(target);
            let actual = entry.record.phase();
            if actual != previous
                && matches!(
                    actual,
                    WindowPhase::Changed | WindowPhase::Concealed | WindowPhase::Disposed
                )
            {
                entry.window_epoch = entry.window_epoch.saturating_add(1);
            }
            if actual == target {
                self.enqueue(key, actual);
            }
        } else {
            record.set_phase(target);
        }
    }
}

fn phase_for_event(event: &WindowEvent) -> Option<WindowPhase> {
    match event.reason {
        WindowEventReason::Forget => Some(WindowPhase::Concealed),
        WindowEventReason::CasChanged
        | WindowEventReason::BindingChanged
        | WindowEventReason::ProfileChanged => Some(WindowPhase::Changed),
        WindowEventReason::Suspended
        | WindowEventReason::LeaseExpired
        | WindowEventReason::AuthorityUnavailable
        | WindowEventReason::CandidateRejected => Some(WindowPhase::Paused),
        WindowEventReason::Closed => Some(WindowPhase::Disposed),
        WindowEventReason::Created
        | WindowEventReason::HostReady
        | WindowEventReason::CandidatePrepared
        | WindowEventReason::InitialActivated
        | WindowEventReason::CandidateActivated => None,
    }
}

fn snapshot_target_phase(snapshot: &super::lease::WindowSnapshot) -> Option<WindowPhase> {
    match snapshot.state {
        WindowState::Changed => Some(WindowPhase::Changed),
        WindowState::Concealed => Some(WindowPhase::Concealed),
        WindowState::Closed => Some(WindowPhase::Disposed),
        WindowState::Paused if snapshot.candidate.is_none() => Some(WindowPhase::Paused),
        WindowState::New | WindowState::Active | WindowState::Paused => None,
    }
}

fn delivery_confirmed(desired: WindowPhase, outcome: &ControlResult) -> bool {
    match (desired, outcome) {
        (
            WindowPhase::Changed,
            ControlResult::MarkChanged {
                ok: true, state, ..
            },
        ) => state == "changed",
        (
            WindowPhase::Paused,
            ControlResult::Suspend {
                ok: true, state, ..
            },
        ) => state == "suspended",
        (
            WindowPhase::Concealed,
            ControlResult::Conceal {
                ok: true,
                state,
                purge_scope: Some(_),
                purge_state: Some(purge_state),
                ..
            },
        ) => state == "concealed" && purge_state == "cleared",
        _ => false,
    }
}

pub(crate) struct ScopedHostLifecycle {
    backend: Arc<dyn ScopedHostBackend>,
    listener_state: Arc<ListenerState>,
    listener: Mutex<Option<ScopedHostListener>>,
    trusted_origin: String,
    webkit_dir: Option<PathBuf>,
    coord: Mutex<LifecycleState>,
    action_locks: Mutex<HashMap<Uuid, Arc<AsyncMutex<()>>>>,
    forget_locks: Mutex<HashMap<Uuid, Arc<AsyncMutex<()>>>>,
    control_locks: Mutex<HashMap<Uuid, Arc<AsyncMutex<()>>>>,
    hooks: LifecycleHooks,
    hidden_purge: Arc<dyn HiddenPurgeExecutor>,
    poll_lock: AsyncMutex<()>,
    background: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    attach_timeout: Duration,
    #[cfg(test)]
    commit_gate: Mutex<Option<Arc<CommitTestGate>>>,
    #[cfg(test)]
    open_gate: Mutex<Option<Arc<CommitTestGate>>>,
    #[cfg(test)]
    reopen_gate: Mutex<Option<Arc<CommitTestGate>>>,
}

impl ScopedHostLifecycle {
    pub(crate) fn new(
        listener: ScopedHostListener,
        backend: Arc<dyn ScopedHostBackend>,
        hooks: LifecycleHooks,
        hidden_purge: Arc<dyn HiddenPurgeExecutor>,
    ) -> Self {
        Self::build(
            listener,
            backend,
            hooks,
            hidden_purge,
            DEFAULT_ATTACH_TIMEOUT,
        )
    }

    #[cfg(test)]
    pub(crate) fn new_with_attach_timeout(
        listener: ScopedHostListener,
        backend: Arc<dyn ScopedHostBackend>,
        hooks: LifecycleHooks,
        hidden_purge: Arc<dyn HiddenPurgeExecutor>,
        attach_timeout: Duration,
    ) -> Self {
        Self::build(listener, backend, hooks, hidden_purge, attach_timeout)
    }

    fn build(
        listener: ScopedHostListener,
        backend: Arc<dyn ScopedHostBackend>,
        hooks: LifecycleHooks,
        hidden_purge: Arc<dyn HiddenPurgeExecutor>,
        attach_timeout: Duration,
    ) -> Self {
        let listener_state = listener.state();
        let trusted_origin = listener.trusted_origin().to_owned();
        let webkit_dir = listener.webkit_dir().map(Path::to_path_buf);
        Self {
            backend,
            listener_state,
            listener: Mutex::new(Some(listener)),
            trusted_origin,
            webkit_dir,
            coord: Mutex::new(LifecycleState {
                windows: HashMap::new(),
                action_epochs: HashMap::new(),
                fenced_actions: HashSet::new(),
                startup_ready: false,
                reopen_requests: Vec::new(),
            }),
            action_locks: Mutex::new(HashMap::new()),
            forget_locks: Mutex::new(HashMap::new()),
            control_locks: Mutex::new(HashMap::new()),
            hooks,
            hidden_purge,
            poll_lock: AsyncMutex::new(()),
            background: Mutex::new(Vec::new()),
            attach_timeout,
            #[cfg(test)]
            commit_gate: Mutex::new(None),
            #[cfg(test)]
            open_gate: Mutex::new(None),
            #[cfg(test)]
            reopen_gate: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_commit_test_gate(&self, gate: Option<Arc<CommitTestGate>>) {
        *self.commit_gate.lock().expect("commit test gate") = gate;
    }

    #[cfg(test)]
    pub(crate) fn set_open_test_gate(&self, gate: Option<Arc<CommitTestGate>>) {
        *self.open_gate.lock().expect("open test gate") = gate;
    }

    #[cfg(test)]
    pub(crate) fn set_reopen_test_gate(&self, gate: Option<Arc<CommitTestGate>>) {
        *self.reopen_gate.lock().expect("reopen test gate") = gate;
    }

    #[cfg(test)]
    async fn wait_reopen_test_gate(&self) {
        let gate = self.reopen_gate.lock().expect("reopen test gate").clone();
        if let Some(gate) = gate {
            gate.reached.add_permits(1);
            gate.wait_release().await;
        }
    }

    #[cfg(test)]
    async fn wait_open_test_gate(&self) {
        let gate = self.open_gate.lock().expect("open test gate").clone();
        if let Some(gate) = gate {
            gate.reached.add_permits(1);
            gate.wait_release().await;
        }
    }

    #[cfg(test)]
    async fn wait_commit_test_gate(&self) {
        let gate = self.commit_gate.lock().expect("commit test gate").clone();
        if let Some(gate) = gate {
            gate.reached.add_permits(1);
            gate.wait_release().await;
        }
    }

    pub(crate) fn trusted_origin(&self) -> &str {
        &self.trusted_origin
    }

    pub(crate) fn port(&self) -> u16 {
        self.listener_state.port
    }

    pub(crate) fn listener_state(&self) -> Arc<ListenerState> {
        self.listener_state.clone()
    }

    pub(crate) fn webkit_dir(&self) -> Option<PathBuf> {
        self.webkit_dir.clone()
    }

    pub(crate) fn window_record(&self, intent: WindowIntentId) -> Option<Arc<WindowRecord>> {
        self.coord.lock().ok().and_then(|state| {
            state
                .windows
                .get(&intent.as_uuid())
                .map(|entry| entry.record.clone())
        })
    }

    pub(crate) fn window_count(&self) -> usize {
        self.coord
            .lock()
            .map(|state| state.windows.len())
            .unwrap_or(0)
    }

    pub(crate) fn live_windows_for_action(
        &self,
        action: Uuid,
        module_id: &str,
    ) -> Vec<LiveWindowInfo> {
        let state = self.coord.lock().expect("lifecycle state");
        state
            .windows
            .iter()
            .filter_map(|(key, entry)| {
                if entry.action != action || entry.record.descriptor.module_id != module_id {
                    return None;
                }
                let phase = entry.record.phase();
                (phase != WindowPhase::Disposed).then(|| LiveWindowInfo {
                    intent: WindowIntentId::from_uuid(*key),
                    action: entry.action,
                    module_id: entry.record.descriptor.module_id.clone(),
                    phase,
                    purge_scope: entry.purge_scope.clone(),
                })
            })
            .collect()
    }

    pub(crate) fn apply_external_owner_events(&self, events: &[ScopedHostOwnerEvent]) {
        self.apply_sync_owner_events(events);
    }
    pub(crate) fn action_for_window(&self, intent: WindowIntentId) -> Option<Uuid> {
        self.coord.lock().ok().and_then(|state| {
            state
                .windows
                .get(&intent.as_uuid())
                .map(|entry| entry.action)
        })
    }

    /// Lifecycle-generation/authority-aware focus preflight and post-present
    /// revalidation. The check is atomic under the lifecycle coordination
    /// lock; callers must still re-run it after awaiting native presentation.
    pub(crate) fn focus_target_state(
        &self,
        intent: WindowIntentId,
        action: Uuid,
        module_id: &str,
        expected_scope: &PurgeScope,
    ) -> FocusTargetState {
        let state = self.coord.lock().expect("lifecycle state");
        if !state.startup_ready || state.fenced_actions.contains(&action) {
            return FocusTargetState::Fenced;
        }
        let Some(entry) = state.windows.get(&intent.as_uuid()) else {
            return FocusTargetState::Gone;
        };
        if entry.action != action
            || entry.record.descriptor.module_id != module_id
            || entry.purge_scope != *expected_scope
        {
            return FocusTargetState::Changed;
        }
        match entry.record.phase() {
            WindowPhase::Changed => FocusTargetState::Changed,
            WindowPhase::Concealed | WindowPhase::Disposed => FocusTargetState::Gone,
            WindowPhase::Attaching
            | WindowPhase::Open
            | WindowPhase::Paused
            | WindowPhase::Validating
            | WindowPhase::Committing => FocusTargetState::Presentable(FocusTarget {
                record: entry.record.clone(),
                action_epoch: *state.action_epochs.get(&action).unwrap_or(&0),
                window_epoch: entry.window_epoch,
            }),
        }
    }

    pub(crate) fn startup_ready(&self) -> bool {
        self.coord
            .lock()
            .map(|state| state.startup_ready)
            .unwrap_or(false)
    }

    fn action_lock(&self, action: Uuid) -> Arc<AsyncMutex<()>> {
        self.action_locks
            .lock()
            .expect("action locks")
            .entry(action)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn forget_lock(&self, action: Uuid) -> Arc<AsyncMutex<()>> {
        self.forget_locks
            .lock()
            .expect("forget locks")
            .entry(action)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn control_lock(&self, intent: WindowIntentId) -> Arc<AsyncMutex<()>> {
        self.control_locks
            .lock()
            .expect("control locks")
            .entry(intent.as_uuid())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn capture_action_token(&self, action: Uuid) -> Result<ActionToken, LifecycleError> {
        let state = self.coord.lock().expect("lifecycle state");
        if !state.startup_ready {
            return Err(LifecycleError::InvalidState(
                "startup pending cleanup has not completed",
            ));
        }
        if state.fenced_actions.contains(&action) {
            return Err(LifecycleError::InvalidState("approval action is fenced"));
        }
        Ok(ActionToken {
            action,
            epoch: *state.action_epochs.get(&action).unwrap_or(&0),
        })
    }

    fn ensure_action_token(&self, token: ActionToken) -> Result<(), LifecycleError> {
        let state = self.coord.lock().expect("lifecycle state");
        if !state.startup_ready
            || state.fenced_actions.contains(&token.action)
            || *state.action_epochs.get(&token.action).unwrap_or(&0) != token.epoch
        {
            return Err(LifecycleError::InvalidState(
                "approval action generation changed",
            ));
        }
        Ok(())
    }

    fn fence_action_sync(&self, action: Uuid, events: &[ScopedHostOwnerEvent]) {
        let mut state = self.coord.lock().expect("lifecycle state");
        let epoch = state.action_epochs.entry(action).or_insert(0);
        *epoch = epoch.saturating_add(1);
        state.fenced_actions.insert(action);
        for event in events {
            if let ScopedHostOwnerEvent::Window(event) = event
                && let Some(target) = phase_for_event(event)
            {
                let record = state
                    .windows
                    .get(&event.window_intent.as_uuid())
                    .map(|entry| entry.record.clone());
                if let Some(record) = record {
                    state.apply_phase(event.window_intent, &record, target);
                }
            }
        }
    }

    fn entry(
        &self,
        intent: WindowIntentId,
    ) -> Result<(Arc<WindowRecord>, Uuid, PurgeScope), LifecycleError> {
        self.coord
            .lock()
            .expect("lifecycle state")
            .windows
            .get(&intent.as_uuid())
            .map(|entry| {
                (
                    entry.record.clone(),
                    entry.action,
                    entry.purge_scope.clone(),
                )
            })
            .ok_or(LifecycleError::InvalidState("unknown scoped window"))
    }

    fn apply_native_phase(
        &self,
        intent: WindowIntentId,
        record: &Arc<WindowRecord>,
        target: WindowPhase,
    ) -> WindowPhase {
        let mut state = self.coord.lock().expect("lifecycle state");
        state.apply_phase(intent, record, target);
        record.phase()
    }

    fn apply_sync_window_event(&self, event: &WindowEvent) {
        let Some(target) = phase_for_event(event) else {
            return;
        };
        let record = self.window_record(event.window_intent);
        if let Some(record) = record {
            let _ = self.apply_native_phase(event.window_intent, &record, target);
        }
    }

    fn apply_sync_window_events(&self, events: impl IntoIterator<Item = WindowEvent>) {
        for event in events {
            self.apply_sync_window_event(&event);
        }
    }

    fn apply_sync_owner_events(&self, events: &[ScopedHostOwnerEvent]) {
        for event in events {
            if let ScopedHostOwnerEvent::Window(event) = event {
                self.apply_sync_window_event(event);
            }
        }
    }

    fn apply_snapshot_phase(
        &self,
        intent: WindowIntentId,
        record: &Arc<WindowRecord>,
        snapshot: &super::lease::WindowSnapshot,
    ) {
        if let Some(target) = snapshot_target_phase(snapshot) {
            let _ = self.apply_native_phase(intent, record, target);
        }
    }

    fn mark_js_delivered(&self, intent: WindowIntentId, phase: WindowPhase) {
        let mut state = self.coord.lock().expect("lifecycle state");
        if let Some(entry) = state.windows.get_mut(&intent.as_uuid()) {
            entry.delivery.desired = None;
            entry.delivery.attempts = 0;
            entry.delivery.delivered = Some(phase);
            entry.delivery.delivered_generation = Some(entry.record.generation());
        }
    }

    /// Renew may skip sending a duplicate Suspend only when the lifecycle has
    /// a matching confirmed Paused delivery at the record's current native
    /// command generation with no pending/exhausted/failed command left.
    fn suspend_delivery_confirmed(
        &self,
        intent: WindowIntentId,
        record: &Arc<WindowRecord>,
    ) -> bool {
        let state = self.coord.lock().expect("lifecycle state");
        let Some(entry) = state.windows.get(&intent.as_uuid()) else {
            return false;
        };
        Arc::ptr_eq(&entry.record, record)
            && record.phase() == WindowPhase::Paused
            && record.is_attached()
            && entry.delivery.desired.is_none()
            && entry.delivery.attempts == 0
            && entry.delivery.delivered == Some(WindowPhase::Paused)
            && entry.delivery.delivered_generation == Some(record.generation())
    }

    async fn send_control_now(
        &self,
        record: &Arc<WindowRecord>,
        method: ControlMethod,
        scope: Option<&PurgeScope>,
        revision: Option<&str>,
        attempt_generation: Option<u64>,
    ) -> Result<ControlResult, BridgeError> {
        let result = tokio::time::timeout(
            CONTROL_WAIT,
            record.send_control_with(method, scope, revision, attempt_generation),
        )
        .await;
        match result {
            Ok(outcome) => outcome,
            Err(_) => {
                record.cancel_pending_control();
                Err(BridgeError::Timeout)
            }
        }
    }

    async fn send_control_serialized(
        &self,
        intent: WindowIntentId,
        record: &Arc<WindowRecord>,
        method: ControlMethod,
        scope: Option<&PurgeScope>,
        revision: Option<&str>,
        attempt_generation: Option<u64>,
    ) -> Result<ControlResult, BridgeError> {
        let lock = self.control_lock(intent);
        let _guard = lock.lock().await;
        self.send_control_now(record, method, scope, revision, attempt_generation)
            .await
    }

    async fn force_close_unattached(&self, record: &Arc<WindowRecord>, intent: WindowIntentId) {
        if record.phase() == WindowPhase::Disposed {
            self.handle_window_closed(record);
            return;
        }
        let had_hook = record.request_force_close();
        if !had_hook {
            self.handle_window_closed(record);
            return;
        }
        let deadline = Instant::now() + FORCE_CLOSE_WAIT;
        loop {
            if record.phase() == WindowPhase::Disposed || self.window_record(intent).is_none() {
                return;
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.handle_window_closed(record);
    }

    /// Flush one queued JS UI delivery. Native phase and JS-delivered phase
    /// are tracked separately, so an event whose native phase was already
    /// applied still delivers the required idempotent control. Pending work is
    /// cleared only for a matching confirmed result, a superseding newer
    /// sequence, or terminal disposal; non-matching failures remain queued for
    /// bounded later retries without a tight in-call retry loop.
    pub(crate) async fn flush_window_delivery(
        &self,
        intent: WindowIntentId,
    ) -> Result<Option<ControlResult>, LifecycleError> {
        for _ in 0..MAX_FLUSH_STEPS {
            let mut force_close = None;
            let details = {
                let mut state = self.coord.lock().expect("lifecycle state");
                let Some(entry) = state.windows.get_mut(&intent.as_uuid()) else {
                    return Ok(None);
                };
                if entry.record.phase() == WindowPhase::Disposed {
                    entry.delivery.desired = None;
                    entry.delivery.attempts = 0;
                    return Ok(None);
                }
                let Some(desired) = entry.delivery.desired else {
                    return Ok(None);
                };
                if entry.delivery.delivered == Some(desired) {
                    entry.delivery.desired = None;
                    entry.delivery.attempts = 0;
                    return Ok(None);
                }
                if !entry.record.is_attached() {
                    if desired == WindowPhase::Concealed {
                        force_close = Some(entry.record.clone());
                    }
                    None
                } else {
                    if entry.delivery.attempts >= MAX_DELIVERY_ATTEMPTS {
                        return Ok(None);
                    }
                    Some((
                        entry.record.clone(),
                        desired,
                        entry.delivery.sequence,
                        entry.purge_scope.clone(),
                    ))
                }
            };
            if let Some(record) = force_close {
                self.force_close_unattached(&record, intent).await;
                return Ok(None);
            }
            let Some((record, desired, sequence, scope)) = details else {
                return Ok(None);
            };
            let lock = self.control_lock(intent);
            let _guard = lock.lock().await;
            {
                let mut state = self.coord.lock().expect("lifecycle state");
                let Some(entry) = state.windows.get_mut(&intent.as_uuid()) else {
                    return Ok(None);
                };
                if entry.delivery.desired != Some(desired) || entry.delivery.sequence != sequence {
                    continue;
                }
                if entry.record.phase() == WindowPhase::Disposed {
                    entry.delivery.desired = None;
                    entry.delivery.attempts = 0;
                    return Ok(None);
                }
                if !entry.record.is_attached() {
                    return Ok(None);
                }
                if entry.delivery.attempts >= MAX_DELIVERY_ATTEMPTS {
                    return Ok(None);
                }
                entry.delivery.attempts = entry.delivery.attempts.saturating_add(1);
            }
            let result = match desired {
                WindowPhase::Changed => {
                    self.send_control_now(&record, ControlMethod::MarkChanged, None, None, None)
                        .await
                }
                WindowPhase::Paused => {
                    self.send_control_now(&record, ControlMethod::Suspend, None, None, None)
                        .await
                }
                WindowPhase::Concealed => {
                    self.send_control_now(&record, ControlMethod::Conceal, Some(&scope), None, None)
                        .await
                }
                _ => return Ok(None),
            };
            match result {
                Ok(outcome) => {
                    let mut state = self.coord.lock().expect("lifecycle state");
                    let Some(entry) = state.windows.get_mut(&intent.as_uuid()) else {
                        return Ok(Some(outcome));
                    };
                    if entry.delivery.sequence != sequence {
                        // A newer queued command superseded this in-flight one;
                        // ignore the old result and deliver the newer target.
                        drop(state);
                        continue;
                    }
                    if entry.record.phase() == WindowPhase::Disposed {
                        entry.delivery.desired = None;
                        entry.delivery.attempts = 0;
                        return Ok(Some(outcome));
                    }
                    if delivery_confirmed(desired, &outcome) {
                        entry.delivery.desired = None;
                        entry.delivery.attempts = 0;
                        entry.delivery.delivered = Some(desired);
                        entry.delivery.delivered_generation = Some(entry.record.generation());
                    }
                    // Non-matching result: keep desired/attempts queued for a
                    // later bounded retry (never an in-call tight loop).
                    return Ok(Some(outcome));
                }
                Err(BridgeError::Stale)
                | Err(BridgeError::Closed)
                | Err(BridgeError::NotAttached) => {
                    let mut state = self.coord.lock().expect("lifecycle state");
                    let Some(entry) = state.windows.get_mut(&intent.as_uuid()) else {
                        return Ok(None);
                    };
                    if entry.delivery.sequence != sequence {
                        drop(state);
                        continue;
                    }
                    if entry.record.phase() == WindowPhase::Disposed {
                        entry.delivery.desired = None;
                        entry.delivery.attempts = 0;
                        return Ok(None);
                    }
                    // Preserve pending desired for later retry; the attempt was
                    // already counted so repeated transport failures stay bounded.
                    return Ok(None);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(None)
    }

    async fn flush_all_window_deliveries(&self) -> Result<(), LifecycleError> {
        let intents: Vec<WindowIntentId> = {
            let state = self.coord.lock().expect("lifecycle state");
            state
                .windows
                .iter()
                .filter(|(_, entry)| {
                    entry.delivery.desired.is_some()
                        && entry.record.phase() != WindowPhase::Disposed
                })
                .map(|(key, _)| WindowIntentId::from_uuid(*key))
                .collect()
        };
        let mut first_error = None;
        for intent in intents {
            if let Err(error) = self.flush_window_delivery(intent).await
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Drain owner connection/profile fences, trigger registry lease-expiry
    /// checks, deliver queued JS pause/changed/conceal controls and enforce
    /// bounded attach timeout cleanup. Idempotent and safe for watchers/tests.
    pub(crate) async fn poll_owner_events(&self) -> Result<(), LifecycleError> {
        let _guard = self.poll_lock.lock().await;
        let mut events = self.backend.sync_connection_fence();
        let intents: Vec<WindowIntentId> = {
            let state = self.coord.lock().expect("lifecycle state");
            state
                .windows
                .keys()
                .map(|key| WindowIntentId::from_uuid(*key))
                .collect()
        };
        let mut generations = HashMap::new();
        for intent in intents {
            if let Ok(snapshot) = self.backend.window_snapshot(intent) {
                generations.insert(intent, snapshot.operation_generation);
            }
        }
        events.extend(self.backend.drain_window_events());
        for event in events {
            // A background poll can drain an old queued transition (for
            // example a renewal suspend) after lifecycle has already moved
            // the record to Validating/Committing. Ignore events older than
            // the owner's current operation generation so stale polls cannot
            // overwrite a newer phase; real fence events carry the current
            // bumped generation and still apply.
            if generations
                .get(&event.window_intent)
                .is_some_and(|generation| event.operation_generation < *generation)
            {
                continue;
            }
            self.apply_sync_window_event(&event);
        }
        let expired: Vec<(WindowIntentId, Arc<WindowRecord>)> = {
            let state = self.coord.lock().expect("lifecycle state");
            let now = Instant::now();
            state
                .windows
                .iter()
                .filter(|(_, entry)| {
                    let phase = entry.record.phase();
                    !entry.record.is_attached()
                        && phase != WindowPhase::Disposed
                        && entry.record.attach_expired(now)
                })
                .map(|(key, entry)| (WindowIntentId::from_uuid(*key), entry.record.clone()))
                .collect()
        };
        for (intent, record) in expired {
            self.force_close_unattached(&record, intent).await;
        }
        self.flush_all_window_deliveries().await
    }

    /// Start optional background owner-event/expiry loops. They only hold a
    /// weak reference and exit on lifecycle shutdown/drop.
    pub(crate) fn start_background(self: &Arc<Self>) -> Result<(), LifecycleError> {
        let mut background = self.background.lock().expect("lifecycle background");
        if !background.is_empty() {
            return Ok(());
        }
        for interval_ms in [250u64, 500u64] {
            let weak = Arc::downgrade(self);
            background.push(tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_millis(interval_ms));
                loop {
                    interval.tick().await;
                    let Some(lifecycle) = weak.upgrade() else {
                        break;
                    };
                    let _ = lifecycle.poll_owner_events().await;
                }
            }));
        }
        Ok(())
    }

    async fn open_initial_with_token(
        &self,
        action: Uuid,
        intent: WindowIntentId,
        token: ActionToken,
    ) -> Result<OpenedWindow, LifecycleError> {
        self.open_initial_with_token_guarded(action, intent, token, None)
            .await
    }

    async fn open_initial_with_token_guarded(
        &self,
        action: Uuid,
        intent: WindowIntentId,
        token: ActionToken,
        guard: Option<&CommandGuard>,
    ) -> Result<OpenedWindow, LifecycleError> {
        self.ensure_action_token(token)?;
        command_guard_allows(guard).await?;
        let grant = match self.backend.request_renewal(action, intent).await {
            Ok(grant) => grant,
            Err(error) => {
                let _ = self.poll_owner_events().await;
                return Err(error.into());
            }
        };
        self.ensure_action_token(token)?;
        command_guard_allows(guard).await?;
        if grant.action() != action || grant.window_intent() != intent {
            return Err(LifecycleError::InvalidState("renewal grant mismatch"));
        }
        let lease = match self.backend.redeem_renewal_for_host(&grant, intent).await {
            Ok(lease) => lease,
            Err(error) => {
                let _ = self.poll_owner_events().await;
                return Err(error.into());
            }
        };
        self.ensure_action_token(token)?;
        command_guard_allows(guard).await?;
        let lease_action = lease.receipt().action;
        let hub = lease.hub().machine.clone();
        let module_id = match lease.destination() {
            crate::scoped_approvals::Destination::Module { id } => id.clone(),
        };
        let scope = lease.purge_scope().clone();
        if lease_action != action || lease.window_intent() != intent || scope.version != 1 {
            return Err(LifecycleError::InvalidState("sealed lease mismatch"));
        }
        let binding = WindowBinding::from_lease(&lease);
        self.backend.open_window(intent, binding)?;
        let opened_owner = true;
        let mut owner_cleanup = OpenOwnerCleanup::new(self.backend.clone(), intent);
        let result: Result<OpenedWindow, LifecycleError> = async {
            command_guard_allows(guard).await?;
            let attempt = self.backend.prepare_candidate(intent, lease).await?;
            self.ensure_action_token(token)?;
            command_guard_allows(guard).await?;
            if attempt.window_intent != intent
                || attempt.action != action
                || attempt.purge_scope != scope
            {
                return Err(LifecycleError::InvalidState("initial candidate mismatch"));
            }
            self.backend.mark_host_ready(intent)?;
            self.backend
                .activate_initial(
                    intent,
                    HostCasConfirmation {
                        window_intent: intent,
                        attempt_generation: attempt.attempt_generation,
                        session_revision: attempt.session_revision.clone(),
                        purge_scope: attempt.purge_scope.clone(),
                        outcome: HostCasOutcome::Authorized,
                    },
                )
                .await?;
            self.ensure_action_token(token)?;
            command_guard_allows(guard).await?;
            let snapshot = self.backend.window_snapshot(intent)?;
            let active_matches = snapshot.state == WindowState::Active
                && snapshot.candidate.is_none()
                && snapshot.active.as_ref().is_some_and(|active| {
                    active.action == action
                        && active.session_revision == attempt.session_revision
                        && active.purge_scope == attempt.purge_scope
                        && active.lease_generation == attempt.lease_generation
                });
            if !active_matches {
                return Err(LifecycleError::InvalidState(
                    "initial activation was fenced before acceptance",
                ));
            }
            #[cfg(test)]
            {
                self.wait_open_test_gate().await;
                self.ensure_action_token(token)?;
                let snapshot = self.backend.window_snapshot(intent)?;
                let active_matches = snapshot.state == WindowState::Active
                    && snapshot.candidate.is_none()
                    && snapshot.active.as_ref().is_some_and(|active| {
                        active.action == action
                            && active.session_revision == attempt.session_revision
                            && active.purge_scope == attempt.purge_scope
                            && active.lease_generation == attempt.lease_generation
                    });
                if !active_matches {
                    return Err(LifecycleError::InvalidState(
                        "initial activation fenced while open was held",
                    ));
                }
            }
            command_guard_allows(guard).await?;
            let descriptor = WindowDescriptor::new(
                intent,
                hub,
                module_id,
                attempt.session_revision.clone(),
                action,
                attempt.purge_scope.clone(),
            )
            .map_err(|_| LifecycleError::InvalidState("window descriptor rejected"))?;
            let mut state = self.coord.lock().expect("lifecycle state");
            if !state.startup_ready
                || state.fenced_actions.contains(&action)
                || *state.action_epochs.get(&action).unwrap_or(&0) != token.epoch
            {
                return Err(LifecycleError::InvalidState(
                    "approval action fenced before window acceptance",
                ));
            }
            let snapshot = self.backend.window_snapshot(intent)?;
            let active_matches = snapshot.state == WindowState::Active
                && snapshot.candidate.is_none()
                && snapshot.active.as_ref().is_some_and(|active| {
                    active.action == action
                        && active.session_revision == attempt.session_revision
                        && active.purge_scope == attempt.purge_scope
                        && active.lease_generation == attempt.lease_generation
                });
            if !active_matches {
                return Err(LifecycleError::InvalidState(
                    "initial activation fenced before hook acceptance",
                ));
            }
            let record = self.listener_state.register_window(descriptor);
            record.set_attach_deadline(Some(Instant::now() + self.attach_timeout));
            state.windows.insert(
                intent.as_uuid(),
                LifecycleWindow {
                    record: record.clone(),
                    action,
                    purge_scope: scope.clone(),
                    delivery: DeliveryState::default(),
                    window_epoch: 0,
                },
            );
            (self.hooks.on_window_acquired)();
            Ok(OpenedWindow {
                intent,
                record,
                action,
                purge_scope: scope.clone(),
            })
        }
        .await;
        owner_cleanup.disarm();
        match result {
            Ok(opened) => Ok(opened),
            Err(error) => {
                if opened_owner {
                    let _ = self.backend.close_window(intent);
                    let _ = self.poll_owner_events().await;
                }
                Err(error)
            }
        }
    }

    /// Initial mount: coordinator full-proof lease redemption, native initial
    /// candidate preparation + host-ready + activation, then atomic window
    /// record registration/hook acceptance. Caller/window layer builds the real
    /// GTK window and JS attaches after the registry is active.
    pub(crate) async fn open_initial(
        &self,
        action: Uuid,
        intent: WindowIntentId,
    ) -> Result<OpenedWindow, LifecycleError> {
        self.open_initial_guarded(action, intent, None).await
    }

    pub(crate) async fn open_initial_guarded(
        &self,
        action: Uuid,
        intent: WindowIntentId,
        guard: Option<&CommandGuard>,
    ) -> Result<OpenedWindow, LifecycleError> {
        if action.is_nil() {
            return Err(LifecycleError::InvalidState("nil action"));
        }
        let lock = self.action_lock(action);
        let _guard = lock.lock().await;
        command_guard_allows(guard).await?;
        let token = self.capture_action_token(action)?;
        self.open_initial_with_token_guarded(action, intent, token, guard)
            .await
    }

    async fn reject_attempt(
        &self,
        intent: WindowIntentId,
        record: &Arc<WindowRecord>,
        attempt: &CandidateAttempt,
        outcome: HostCasOutcome,
    ) -> Result<RenewalOutcome, LifecycleError> {
        if matches!(
            record.phase(),
            WindowPhase::Changed | WindowPhase::Concealed | WindowPhase::Disposed
        ) {
            let _ = self.poll_owner_events().await;
            return Err(LifecycleError::InvalidState(
                "window fenced before candidate rejection",
            ));
        }
        let confirmation = HostCasConfirmation {
            window_intent: intent,
            attempt_generation: attempt.attempt_generation,
            session_revision: attempt.session_revision.clone(),
            purge_scope: attempt.purge_scope.clone(),
            outcome,
        };
        match self.backend.reject_candidate(intent, confirmation) {
            Ok(event) => {
                self.apply_sync_window_event(&event);
                let _ = self.flush_window_delivery(intent).await;
                let snapshot = self.backend.window_snapshot(intent)?;
                self.apply_snapshot_phase(intent, record, &snapshot);
                let _ = self.flush_window_delivery(intent).await;
                Ok(RenewalOutcome {
                    state: snapshot.state,
                    revision: None,
                    purge_scope: None,
                })
            }
            Err(error) => {
                let _ = self.poll_owner_events().await;
                if let Ok(snapshot) = self.backend.window_snapshot(intent) {
                    self.apply_snapshot_phase(intent, record, &snapshot);
                }
                let _ = self.flush_window_delivery(intent).await;
                Err(LifecycleError::Host(error))
            }
        }
    }

    async fn fence_changed_after_commit(
        &self,
        intent: WindowIntentId,
        record: &Arc<WindowRecord>,
    ) -> Result<(), LifecycleError> {
        record.cancel_pending_control();
        if let Ok(snapshot) = self.backend.window_snapshot(intent) {
            self.apply_snapshot_phase(intent, record, &snapshot);
        }
        if matches!(
            record.phase(),
            WindowPhase::Concealed | WindowPhase::Disposed
        ) {
            let _ = self.flush_window_delivery(intent).await;
            return Ok(());
        }
        if let Ok(event) = self.backend.fence_window_changed(intent) {
            self.apply_sync_window_event(&event);
        }
        if let Ok(snapshot) = self.backend.window_snapshot(intent) {
            self.apply_snapshot_phase(intent, record, &snapshot);
        }
        if !matches!(
            record.phase(),
            WindowPhase::Concealed | WindowPhase::Disposed
        ) && record.phase() != WindowPhase::Changed
        {
            let _ = self.apply_native_phase(intent, record, WindowPhase::Changed);
        }
        let _ = self.flush_window_delivery(intent).await;
        Ok(())
    }

    async fn fence_paused_after_commit(
        &self,
        intent: WindowIntentId,
        record: &Arc<WindowRecord>,
    ) -> Result<(), LifecycleError> {
        record.cancel_pending_control();
        if let Ok(snapshot) = self.backend.window_snapshot(intent) {
            self.apply_snapshot_phase(intent, record, &snapshot);
        }
        if matches!(
            record.phase(),
            WindowPhase::Changed | WindowPhase::Concealed | WindowPhase::Disposed
        ) {
            let _ = self.flush_window_delivery(intent).await;
            return Ok(());
        }
        if let Ok(event) = self.backend.suspend_window(intent) {
            self.apply_sync_window_event(&event);
        }
        if let Ok(snapshot) = self.backend.window_snapshot(intent) {
            self.apply_snapshot_phase(intent, record, &snapshot);
        }
        if !matches!(
            record.phase(),
            WindowPhase::Changed | WindowPhase::Concealed | WindowPhase::Disposed
        ) {
            let _ = self.apply_native_phase(intent, record, WindowPhase::Paused);
        }
        let _ = self.flush_window_delivery(intent).await;
        Ok(())
    }

    /// Two-phase renewal with retained DOM: native suspend/fence before JS
    /// suspend; candidate proof only on exact revision; verifyAdopt probes;
    /// native activate_candidate CAS; Committing phase keeps module/work I/O
    /// barred until exact CommitAdopt ack; only successful commit opens module
    /// routes and marks JS active.
    pub(crate) async fn renew(
        &self,
        intent: WindowIntentId,
    ) -> Result<RenewalOutcome, LifecycleError> {
        let entry = self.entry(intent)?;
        let action = entry.1;
        let lock = self.action_lock(action);
        let _guard = lock.lock().await;
        let token = self.capture_action_token(action)?;
        let (record, action, expected_scope) = self.entry(intent)?;
        self.ensure_action_token(token)?;
        if matches!(
            record.phase(),
            WindowPhase::Changed | WindowPhase::Concealed | WindowPhase::Disposed
        ) {
            return Err(LifecycleError::InvalidState("renew window state"));
        }
        let snapshot = self.backend.window_snapshot(intent)?;
        if !matches!(snapshot.state, WindowState::Active | WindowState::Paused) {
            self.apply_snapshot_phase(intent, &record, &snapshot);
            let _ = self.flush_window_delivery(intent).await;
            return Err(LifecycleError::InvalidState("renew authority state"));
        }
        if snapshot.candidate.is_some() {
            return Err(LifecycleError::InvalidState("candidate already pending"));
        }

        let suspend_event = self.backend.suspend_window(intent)?;
        self.apply_sync_window_event(&suspend_event);
        if record.phase() != WindowPhase::Paused {
            let _ = self.apply_native_phase(intent, &record, WindowPhase::Paused);
        }
        let suspend_outcome = self.flush_window_delivery(intent).await;
        self.ensure_action_token(token)?;
        match suspend_outcome {
            Ok(Some(ControlResult::Suspend { ok: true, state })) if state == "suspended" => {}
            Ok(None) if self.suspend_delivery_confirmed(intent, &record) => {
                // Confirmed JS-paused delivery at the current native command
                // generation; renewal can proceed without a duplicate Suspend.
            }
            Ok(_) => {
                let _ = self.poll_owner_events().await;
                if matches!(
                    record.phase(),
                    WindowPhase::Changed | WindowPhase::Concealed | WindowPhase::Disposed
                ) {
                    return Err(LifecycleError::InvalidState("renew interrupted"));
                }
                return Err(LifecycleError::InvalidState(
                    "surface host suspend rejected",
                ));
            }
            Err(error) => {
                let _ = self.poll_owner_events().await;
                if matches!(
                    record.phase(),
                    WindowPhase::Changed | WindowPhase::Concealed | WindowPhase::Disposed
                ) {
                    return Err(LifecycleError::InvalidState("renew interrupted"));
                }
                return Err(error);
            }
        }
        self.ensure_action_token(token)?;
        let snapshot = self.backend.window_snapshot(intent)?;
        if snapshot.state != WindowState::Paused || record.phase() != WindowPhase::Paused {
            self.apply_snapshot_phase(intent, &record, &snapshot);
            let _ = self.flush_window_delivery(intent).await;
            return Err(LifecycleError::InvalidState(
                "renew authority state changed",
            ));
        }

        let grant = match self.backend.request_renewal(action, intent).await {
            Ok(grant) => grant,
            Err(error) => {
                let _ = self.poll_owner_events().await;
                return Err(error.into());
            }
        };
        self.ensure_action_token(token)?;
        if grant.action() != action || grant.window_intent() != intent {
            return Err(LifecycleError::InvalidState("renewal grant mismatch"));
        }
        let lease = match self.backend.redeem_renewal_for_host(&grant, intent).await {
            Ok(lease) => lease,
            Err(error) => {
                let _ = self.poll_owner_events().await;
                return Err(error.into());
            }
        };
        self.ensure_action_token(token)?;
        if lease.receipt().action != action
            || lease.window_intent() != intent
            || lease.purge_scope() != &expected_scope
        {
            return Err(LifecycleError::InvalidState("candidate lease mismatch"));
        }
        let attempt = match self.backend.prepare_candidate(intent, lease).await {
            Ok(attempt) => attempt,
            Err(error) => {
                let _ = self.poll_owner_events().await;
                if let Ok(snapshot) = self.backend.window_snapshot(intent) {
                    self.apply_snapshot_phase(intent, &record, &snapshot);
                }
                let _ = self.flush_window_delivery(intent).await;
                return Err(error.into());
            }
        };
        self.ensure_action_token(token)?;
        if attempt.window_intent != intent
            || attempt.action != action
            || attempt.purge_scope != expected_scope
        {
            return self
                .reject_attempt(intent, &record, &attempt, HostCasOutcome::Changed)
                .await;
        }
        if matches!(
            record.phase(),
            WindowPhase::Changed | WindowPhase::Concealed | WindowPhase::Disposed
        ) {
            let _ = self.poll_owner_events().await;
            return Err(LifecycleError::InvalidState(
                "window fenced before validation",
            ));
        }
        let snapshot = self.backend.window_snapshot(intent)?;
        let candidate_matches = snapshot.state == WindowState::Paused
            && snapshot.candidate.as_ref().is_some_and(|candidate| {
                candidate.attempt_generation == attempt.attempt_generation
                    && candidate.session_revision == attempt.session_revision
                    && candidate.purge_scope == attempt.purge_scope
            });
        if record.phase() != WindowPhase::Paused || !candidate_matches {
            let _ = self.poll_owner_events().await;
            self.apply_snapshot_phase(intent, &record, &snapshot);
            let _ = self.flush_window_delivery(intent).await;
            return Err(LifecycleError::InvalidState(
                "candidate preparation superseded",
            ));
        }
        self.apply_native_phase(intent, &record, WindowPhase::Validating);
        if record.phase() != WindowPhase::Validating {
            let _ = self.poll_owner_events().await;
            return Err(LifecycleError::InvalidState(
                "window fenced before validation",
            ));
        }
        let verification = self
            .send_control_serialized(
                intent,
                &record,
                ControlMethod::VerifyAdopt,
                Some(&attempt.purge_scope),
                Some(&attempt.session_revision),
                Some(attempt.attempt_generation),
            )
            .await;
        self.ensure_action_token(token)?;
        if record.phase() != WindowPhase::Validating {
            let _ = self.poll_owner_events().await;
            let _ = self.flush_window_delivery(intent).await;
            return Err(LifecycleError::InvalidState(
                "window fenced during validation",
            ));
        }
        let verified = match verification {
            Ok(ControlResult::VerifyAdopt {
                ok: true,
                state,
                revision: Some(revision),
                purge_scope: Some(scope),
                ..
            }) if state == "candidate_verified"
                && revision == attempt.session_revision
                && scope == attempt.purge_scope =>
            {
                true
            }
            Ok(ControlResult::VerifyAdopt {
                ok: false, state, ..
            }) => {
                let outcome = if state == "changed" {
                    HostCasOutcome::Changed
                } else {
                    HostCasOutcome::Paused
                };
                return self
                    .reject_attempt(intent, &record, &attempt, outcome)
                    .await;
            }
            Ok(_) | Err(_) => {
                return self
                    .reject_attempt(intent, &record, &attempt, HostCasOutcome::Paused)
                    .await;
            }
        };
        let _ = verified;
        self.ensure_action_token(token)?;
        if record.phase() != WindowPhase::Validating {
            let _ = self.poll_owner_events().await;
            return Err(LifecycleError::InvalidState(
                "window fenced before activation",
            ));
        }
        let snapshot = self.backend.window_snapshot(intent)?;
        let candidate_matches = snapshot.state == WindowState::Paused
            && snapshot.candidate.as_ref().is_some_and(|candidate| {
                candidate.attempt_generation == attempt.attempt_generation
                    && candidate.session_revision == attempt.session_revision
                    && candidate.purge_scope == attempt.purge_scope
            });
        if !candidate_matches {
            let _ = self.poll_owner_events().await;
            self.apply_snapshot_phase(intent, &record, &snapshot);
            let _ = self.flush_window_delivery(intent).await;
            return Err(LifecycleError::InvalidState("stale candidate verification"));
        }
        match self
            .backend
            .activate_candidate(
                intent,
                HostCasConfirmation {
                    window_intent: intent,
                    attempt_generation: attempt.attempt_generation,
                    session_revision: attempt.session_revision.clone(),
                    purge_scope: attempt.purge_scope.clone(),
                    outcome: HostCasOutcome::Authorized,
                },
            )
            .await
        {
            Ok(event) => self.apply_sync_window_event(&event),
            Err(error) => {
                let _ = self.poll_owner_events().await;
                if let Ok(snapshot) = self.backend.window_snapshot(intent) {
                    self.apply_snapshot_phase(intent, &record, &snapshot);
                    if snapshot.state == WindowState::Paused && snapshot.candidate.is_some() {
                        let _ = self
                            .reject_attempt(intent, &record, &attempt, HostCasOutcome::Paused)
                            .await;
                    }
                }
                return Err(error.into());
            }
        }
        self.ensure_action_token(token)?;
        if matches!(
            record.phase(),
            WindowPhase::Changed | WindowPhase::Concealed | WindowPhase::Disposed
        ) {
            let _ = self.poll_owner_events().await;
            return Err(LifecycleError::InvalidState(
                "window fenced during activation",
            ));
        }
        let snapshot = self.backend.window_snapshot(intent)?;
        let active_matches = snapshot.state == WindowState::Active
            && snapshot.candidate.is_none()
            && snapshot.active.as_ref().is_some_and(|active| {
                active.action == action
                    && active.session_revision == attempt.session_revision
                    && active.purge_scope == attempt.purge_scope
                    && active.lease_generation == attempt.lease_generation
            });
        if !active_matches {
            let _ = self.poll_owner_events().await;
            self.apply_snapshot_phase(intent, &record, &snapshot);
            let _ = self.flush_window_delivery(intent).await;
            return Err(LifecycleError::InvalidState(
                "candidate activation mismatch",
            ));
        }
        if record.phase() != WindowPhase::Validating {
            let _ = self.poll_owner_events().await;
            return Err(LifecycleError::InvalidState("window fenced before commit"));
        }
        // Explicit Committing phase keeps module/work HTTP/WS barred until
        // exact CommitAdopt success; active trusted-host read/proof routes stay
        // available so Kit watches/validation cannot deadlock during commit.
        self.apply_native_phase(intent, &record, WindowPhase::Committing);
        if record.phase() != WindowPhase::Committing {
            let _ = self.poll_owner_events().await;
            return Err(LifecycleError::InvalidState("window fenced before commit"));
        }
        #[cfg(test)]
        {
            self.wait_commit_test_gate().await;
            self.ensure_action_token(token)?;
            if record.phase() != WindowPhase::Committing {
                let _ = self.poll_owner_events().await;
                let _ = self.flush_window_delivery(intent).await;
                return Err(LifecycleError::InvalidState(
                    "window fenced while commit was held",
                ));
            }
        }
        let commit_result = self
            .send_control_serialized(
                intent,
                &record,
                ControlMethod::CommitAdopt,
                Some(&attempt.purge_scope),
                Some(&attempt.session_revision),
                Some(attempt.attempt_generation),
            )
            .await;
        self.ensure_action_token(token)?;
        match commit_result {
            Ok(ControlResult::CommitAdopt {
                ok: true,
                state,
                revision: Some(revision),
                purge_scope: Some(scope),
                ..
            }) if state == "authorized"
                && revision == attempt.session_revision
                && scope == attempt.purge_scope =>
            {
                // Atomic acceptance: token, owner snapshot, bridge phase and
                // JS-delivered Open are updated under the lifecycle lock so a
                // concurrent Forget/profile fence either serializes before
                // (rejecting acceptance) or after (queueing its control).
                enum CommitAcceptance {
                    Open,
                    Fenced,
                    ActivationMismatch,
                }
                let acceptance = {
                    let mut state = self.coord.lock().expect("lifecycle state");
                    let token_ok = state.startup_ready
                        && !state.fenced_actions.contains(&action)
                        && *state.action_epochs.get(&action).unwrap_or(&0) == token.epoch;
                    if !token_ok || record.phase() != WindowPhase::Committing {
                        CommitAcceptance::Fenced
                    } else {
                        let snapshot = self.backend.window_snapshot(intent).ok();
                        let active_matches = snapshot.is_some_and(|snapshot| {
                            snapshot.state == WindowState::Active
                                && snapshot.candidate.is_none()
                                && snapshot.active.as_ref().is_some_and(|active| {
                                    active.action == action
                                        && active.session_revision == attempt.session_revision
                                        && active.purge_scope == attempt.purge_scope
                                        && active.lease_generation == attempt.lease_generation
                                })
                        });
                        if !active_matches {
                            CommitAcceptance::ActivationMismatch
                        } else {
                            state.apply_phase(intent, &record, WindowPhase::Open);
                            if record.phase() == WindowPhase::Open {
                                if let Some(entry) = state.windows.get_mut(&intent.as_uuid()) {
                                    entry.delivery.desired = None;
                                    entry.delivery.attempts = 0;
                                    entry.delivery.delivered = Some(WindowPhase::Open);
                                    entry.delivery.delivered_generation =
                                        Some(entry.record.generation());
                                }
                                CommitAcceptance::Open
                            } else {
                                CommitAcceptance::Fenced
                            }
                        }
                    }
                };
                match acceptance {
                    CommitAcceptance::Open => Ok(RenewalOutcome {
                        state: WindowState::Active,
                        revision: Some(revision),
                        purge_scope: Some(scope),
                    }),
                    CommitAcceptance::Fenced => {
                        let _ = self.poll_owner_events().await;
                        let _ = self.flush_window_delivery(intent).await;
                        Err(LifecycleError::InvalidState(
                            "window fenced before commit acceptance",
                        ))
                    }
                    CommitAcceptance::ActivationMismatch => {
                        let _ = self.poll_owner_events().await;
                        self.fence_changed_after_commit(intent, &record).await?;
                        Err(LifecycleError::InvalidState(
                            "candidate activation changed during commit",
                        ))
                    }
                }
            }
            Ok(ControlResult::CommitAdopt {
                ok: false, state, ..
            }) if state == "changed" => {
                self.fence_changed_after_commit(intent, &record).await?;
                if matches!(
                    record.phase(),
                    WindowPhase::Concealed | WindowPhase::Disposed
                ) {
                    return Err(LifecycleError::InvalidState(
                        "window fenced during adoption commit",
                    ));
                }
                Ok(RenewalOutcome {
                    state: WindowState::Changed,
                    revision: None,
                    purge_scope: None,
                })
            }
            Ok(ControlResult::CommitAdopt {
                ok: false, state, ..
            }) if matches!(state.as_str(), "paused" | "concealed" | "disposed") => {
                self.fence_paused_after_commit(intent, &record).await?;
                if matches!(
                    record.phase(),
                    WindowPhase::Concealed | WindowPhase::Disposed | WindowPhase::Changed
                ) {
                    if let Ok(snapshot) = self.backend.window_snapshot(intent) {
                        self.apply_snapshot_phase(intent, &record, &snapshot);
                    }
                    let _ = self.flush_window_delivery(intent).await;
                    if record.phase() == WindowPhase::Changed {
                        return Ok(RenewalOutcome {
                            state: WindowState::Changed,
                            revision: None,
                            purge_scope: None,
                        });
                    }
                    return Err(LifecycleError::InvalidState(
                        "window fenced during adoption commit",
                    ));
                }
                Ok(RenewalOutcome {
                    state: WindowState::Paused,
                    revision: None,
                    purge_scope: None,
                })
            }
            _ => {
                self.ensure_action_token(token)?;
                if matches!(
                    record.phase(),
                    WindowPhase::Concealed | WindowPhase::Disposed
                ) {
                    let _ = self.poll_owner_events().await;
                    return Err(LifecycleError::InvalidState(
                        "window fenced during adoption commit",
                    ));
                }
                self.fence_changed_after_commit(intent, &record).await?;
                if matches!(
                    record.phase(),
                    WindowPhase::Concealed | WindowPhase::Disposed
                ) {
                    return Err(LifecycleError::InvalidState(
                        "window fenced during adoption commit",
                    ));
                }
                Ok(RenewalOutcome {
                    state: WindowState::Changed,
                    revision: None,
                    purge_scope: None,
                })
            }
        }
    }

    pub(crate) async fn mark_changed(
        &self,
        intent: WindowIntentId,
    ) -> Result<RenewalOutcome, LifecycleError> {
        let (_, action, _) = self.entry(intent)?;
        let lock = self.action_lock(action);
        let _guard = lock.lock().await;
        let token = self.capture_action_token(action)?;
        let (record, _, _) = self.entry(intent)?;
        self.ensure_action_token(token)?;
        let event = self.backend.fence_window_changed(intent)?;
        self.apply_sync_window_event(&event);
        let _ = self.flush_window_delivery(intent).await;
        self.ensure_action_token(token)?;
        let snapshot = self.backend.window_snapshot(intent)?;
        self.apply_snapshot_phase(intent, &record, &snapshot);
        let _ = self.flush_window_delivery(intent).await;
        Ok(RenewalOutcome {
            state: snapshot.state,
            revision: None,
            purge_scope: None,
        })
    }

    pub(crate) fn note_reopen_request(&self, intent: WindowIntentId) {
        let mut state = self.coord.lock().expect("lifecycle state");
        if !state.reopen_requests.contains(&intent) {
            state.reopen_requests.push(intent);
        }
    }

    pub(crate) fn take_reopen_requests(&self) -> Vec<WindowIntentId> {
        std::mem::take(&mut self.coord.lock().expect("lifecycle state").reopen_requests)
    }

    /// Explicit confirmed Reopen: create a fresh intent/token/record from a
    /// fresh coordinator lease and close the old Changed owner slot without
    /// conceal/purge. The old record is never retargeted; a concurrent close
    /// or Forget aborts and releases the new record/hook exactly once.
    pub(crate) async fn reopen(
        &self,
        old_intent: WindowIntentId,
    ) -> Result<OpenedWindow, LifecycleError> {
        let old = self.entry(old_intent)?;
        let action = old.1;
        let lock = self.action_lock(action);
        let _guard = lock.lock().await;
        let token = self.capture_action_token(action)?;
        let (old_record, _, _) = self.entry(old_intent)?;
        let snapshot = self.backend.window_snapshot(old_intent)?;
        if old_record.phase() != WindowPhase::Changed || snapshot.state != WindowState::Changed {
            return Err(LifecycleError::InvalidState(
                "reopen requires a changed window",
            ));
        }
        let fresh_intent = WindowIntentId::new();
        let opened = self
            .open_initial_with_token(action, fresh_intent, token)
            .await?;
        #[cfg(test)]
        {
            self.wait_reopen_test_gate().await;
        }
        let removed_old = {
            let mut state = self.coord.lock().expect("lifecycle state");
            let token_ok = state.startup_ready
                && !state.fenced_actions.contains(&token.action)
                && *state.action_epochs.get(&token.action).unwrap_or(&0) == token.epoch;
            let old_ok = state
                .windows
                .get(&old_intent.as_uuid())
                .is_some_and(|entry| {
                    entry.record.phase() == WindowPhase::Changed
                        && Arc::ptr_eq(&entry.record, &old_record)
                });
            // Reading the old owner snapshot can itself synchronously apply a
            // profile/connection fence to every registry slot, including the
            // freshly opened window. Revalidate both old and fresh snapshots
            // plus fresh lifecycle identity/phase before accepting.
            let owner_ok = self
                .backend
                .window_snapshot(old_intent)
                .is_ok_and(|snapshot| snapshot.state == WindowState::Changed);
            let fresh_entry_ok = state
                .windows
                .get(&fresh_intent.as_uuid())
                .is_some_and(|entry| {
                    Arc::ptr_eq(&entry.record, &opened.record)
                        && entry.action == action
                        && entry.purge_scope == opened.purge_scope
                        && entry.record.phase() == WindowPhase::Attaching
                });
            let fresh_owner_ok = fresh_entry_ok
                && self
                    .backend
                    .window_snapshot(fresh_intent)
                    .is_ok_and(|snapshot| {
                        snapshot.state == WindowState::Active
                            && snapshot.candidate.is_none()
                            && snapshot.active.as_ref().is_some_and(|active| {
                                active.action == action
                                    && active.session_revision
                                        == opened.record.descriptor.active_revision
                                    && active.purge_scope == opened.purge_scope
                            })
                    });
            let fresh_ok = fresh_entry_ok
                && fresh_owner_ok
                && state
                    .windows
                    .get(&fresh_intent.as_uuid())
                    .is_some_and(|entry| {
                        Arc::ptr_eq(&entry.record, &opened.record)
                            && entry.record.phase() == WindowPhase::Attaching
                    });
            if token_ok && old_ok && owner_ok && fresh_ok {
                Some(state.windows.remove(&old_intent.as_uuid()))
            } else {
                None
            }
        };
        let Some(removed_old) = removed_old else {
            let _ = self.close_window(fresh_intent).await;
            return Err(LifecycleError::InvalidState(
                "reopen superseded by Forget, profile/owner fence or old-window close",
            ));
        };
        if removed_old.is_some() {
            let _ = self.backend.close_window(old_intent);
            old_record.dispose();
            self.listener_state.windows.unregister(&old_record);
            (self.hooks.on_window_released)();
            (self.hooks.on_window_closed)(old_intent);
        }
        self.coord
            .lock()
            .expect("lifecycle state")
            .reopen_requests
            .retain(|intent| *intent != old_intent);
        Ok(opened)
    }

    async fn run_hidden_purge(&self, scope: &PurgeScope) -> Result<(), LifecycleError> {
        let webkit_dir = self
            .webkit_dir
            .as_deref()
            .ok_or_else(|| LifecycleError::HiddenPurge("profile directory unavailable".into()))?;
        let returned = self
            .hidden_purge
            .purge_scope(scope.clone(), &self.trusted_origin, webkit_dir)
            .await
            .map_err(LifecycleError::HiddenPurge)?;
        if returned != *scope {
            return Err(LifecycleError::HiddenPurge(
                "hidden purge scope mismatch".into(),
            ));
        }
        Ok(())
    }

    async fn conceal_matching_windows(&self, action: Uuid, token: &ForgetToken) -> ClearedWindows {
        let scope = token.scope().clone();
        let targets: Vec<(WindowIntentId, Arc<WindowRecord>)> = {
            let mut state = self.coord.lock().expect("lifecycle state");
            let keys: Vec<Uuid> = state
                .windows
                .iter()
                .filter(|(_, entry)| {
                    entry.action == action
                        && entry.purge_scope == scope
                        && entry.record.phase() != WindowPhase::Disposed
                })
                .map(|(key, _)| *key)
                .collect();
            let mut targets = Vec::with_capacity(keys.len());
            for key in keys {
                if let Some(entry) = state.windows.get(&key) {
                    let intent = WindowIntentId::from_uuid(key);
                    let record = entry.record.clone();
                    state.apply_phase(intent, &record, WindowPhase::Concealed);
                    targets.push((intent, record));
                }
            }
            targets
        };
        let total_matching = targets.len();
        let mut cleared_live = 0usize;
        for (intent, record) in targets {
            record.cancel_pending_control();
            if !record.is_attached() {
                self.force_close_unattached(&record, intent).await;
                continue;
            }
            let result = self.flush_window_delivery(intent).await;
            match result {
                Ok(Some(ControlResult::Conceal {
                    ok: true,
                    state,
                    purge_scope: Some(returned_scope),
                    purge_state: Some(purge_state),
                    ..
                })) if state == "concealed"
                    && returned_scope == scope
                    && purge_state == "cleared" =>
                {
                    cleared_live += 1;
                }
                _ => {
                    record.cancel_pending_control();
                    self.force_close_unattached(&record, intent).await;
                }
            }
        }
        ClearedWindows {
            total_matching,
            cleared_live,
        }
    }

    async fn retry_hub_after_local(
        &self,
        action: Uuid,
        progress: ForgetProgress,
        guard: Option<&CommandGuard>,
    ) -> Result<ForgetProgress, LifecycleError> {
        if !matches!(
            progress,
            ForgetProgress::Pending {
                local_purge_complete: true,
                hub_revoke_complete: false,
                ..
            }
        ) {
            return Ok(progress);
        }
        command_guard_allows(guard).await?;
        let mut current = progress;
        if let Ok(outcome) = self.backend.retry_forget_with_revoke(action).await {
            self.apply_sync_owner_events(&outcome.events);
            current = outcome.progress;
        }
        command_guard_allows(guard).await?;
        Ok(current)
    }

    async fn resolve_forget_progress(
        &self,
        action: Uuid,
        progress: ForgetProgress,
        prior_error: Option<String>,
        guard: Option<&CommandGuard>,
    ) -> Result<ForgetLifecycleOutcome, LifecycleError> {
        let mut error = prior_error;
        match progress {
            ForgetProgress::Forgotten => Ok(ForgetLifecycleOutcome {
                progress: ForgetProgress::Forgotten,
                cleared_live: 0,
                hidden_purge_used: false,
                error,
            }),
            ForgetProgress::Pending {
                token: Some(token), ..
            } => {
                let target = match self.backend.pending_forget_target(action) {
                    Ok(target) => target,
                    Err(failure) => {
                        error = Some(format!("pending forget target unavailable: {failure}"));
                        return Ok(ForgetLifecycleOutcome {
                            progress: ForgetProgress::Pending {
                                token: Some(token),
                                local_purge_complete: false,
                                hub_revoke_complete: false,
                            },
                            cleared_live: 0,
                            hidden_purge_used: false,
                            error,
                        });
                    }
                };
                if target.action != action || target.token.as_ref() != Some(&token) {
                    error = Some("pending forget token does not match durable target".into());
                    return Ok(ForgetLifecycleOutcome {
                        progress: ForgetProgress::Pending {
                            token: Some(token),
                            local_purge_complete: target.local_purge_complete,
                            hub_revoke_complete: target.hub_revoke_complete,
                        },
                        cleared_live: 0,
                        hidden_purge_used: false,
                        error,
                    });
                }
                match self
                    .complete_forget_token(action, &token, &target, guard)
                    .await
                {
                    Ok(mut outcome) => {
                        if outcome.error.is_none() {
                            outcome.error = error;
                        }
                        Ok(outcome)
                    }
                    Err(LifecycleError::Coordinator(CoordinatorError::ConnectionChanged)) => Err(
                        LifecycleError::Coordinator(CoordinatorError::ConnectionChanged),
                    ),
                    Err(failure) => Ok(ForgetLifecycleOutcome {
                        progress: ForgetProgress::Pending {
                            token: Some(token),
                            local_purge_complete: target.local_purge_complete,
                            hub_revoke_complete: target.hub_revoke_complete,
                        },
                        cleared_live: 0,
                        hidden_purge_used: false,
                        error: Some(failure.to_string()),
                    }),
                }
            }
            ForgetProgress::Pending { token: None, .. } => {
                command_guard_allows(guard).await?;
                match self.backend.retry_forget_with_revoke(action).await {
                    Ok(retry) => {
                        self.apply_sync_owner_events(&retry.events);
                        let _ = self.flush_all_window_deliveries().await;
                        match retry.progress {
                            ForgetProgress::Pending { token: Some(_), .. } => {
                                Box::pin(self.resolve_forget_progress(
                                    action,
                                    retry.progress,
                                    error,
                                    guard,
                                ))
                                .await
                            }
                            other => Ok(ForgetLifecycleOutcome {
                                progress: other,
                                cleared_live: 0,
                                hidden_purge_used: false,
                                error,
                            }),
                        }
                    }
                    Err(failure) => {
                        if error.is_none() {
                            error = Some(format!("receipt-less Forget retry failed: {failure}"));
                        }
                        Ok(ForgetLifecycleOutcome {
                            progress: ForgetProgress::Pending {
                                token: None,
                                local_purge_complete: false,
                                hub_revoke_complete: false,
                            },
                            cleared_live: 0,
                            hidden_purge_used: false,
                            error,
                        })
                    }
                }
            }
        }
    }

    async fn complete_forget_token(
        &self,
        action: Uuid,
        token: &ForgetToken,
        target: &ForgetRetryTarget,
        guard: Option<&CommandGuard>,
    ) -> Result<ForgetLifecycleOutcome, LifecycleError> {
        if target.action != action || token.action() != action {
            return Err(LifecycleError::InvalidState("forget action mismatch"));
        }
        let scope = token.scope().clone();
        let mut progress = ForgetProgress::Pending {
            token: Some(token.clone()),
            local_purge_complete: target.local_purge_complete,
            hub_revoke_complete: target.hub_revoke_complete,
        };
        let mut cleared_live = 0usize;
        let mut hidden_purge_used = false;
        let mut error = None;
        if !target.local_purge_complete {
            command_guard_allows(guard).await?;
            let cleared = self.conceal_matching_windows(action, token).await;
            cleared_live = cleared.cleared_live;
            let mut evidence =
                cleared.total_matching > 0 && cleared.cleared_live == cleared.total_matching;
            if !evidence {
                command_guard_allows(guard).await?;
                match self.run_hidden_purge(&scope).await {
                    Ok(()) => {
                        evidence = true;
                        hidden_purge_used = true;
                    }
                    Err(hidden_error) => {
                        error = Some(hidden_error.to_string());
                    }
                }
            }
            if evidence {
                command_guard_allows(guard).await?;
                let completion = PurgeCompletion::from_verified_bridge(token);
                match self
                    .backend
                    .acknowledge_forget_purge(action, token, &completion)
                {
                    Ok(ack) => {
                        self.apply_sync_owner_events(&ack.events);
                        progress = ack.progress;
                    }
                    Err(failure) => {
                        error = Some(format!("local Forget ack failed: {failure}"));
                    }
                }
            }
            if error.is_none() {
                progress = self.retry_hub_after_local(action, progress, guard).await?;
            }
        } else {
            progress = self.retry_hub_after_local(action, progress, guard).await?;
        }
        let _ = self.flush_all_window_deliveries().await;
        Ok(ForgetLifecycleOutcome {
            progress,
            cleared_live,
            hidden_purge_used,
            error,
        })
    }

    /// Explicit Forget: synchronously fences coordinator/registry + lifecycle
    /// action generation + bridge phases before any await, never serialized
    /// behind long network/action locks. Then commands exact-scope conceal to
    /// every live same-scope sibling, validates exact Core-store evidence,
    /// constructs PurgeCompletion only from the durable exact ForgetToken,
    /// acknowledges locally independent of network, then retries hub revoke.
    pub(crate) async fn forget_and_revoke(
        &self,
        action: Uuid,
    ) -> Result<ForgetLifecycleOutcome, LifecycleError> {
        self.forget_and_revoke_guarded(action, None).await
    }

    pub(crate) async fn forget_and_revoke_guarded(
        &self,
        action: Uuid,
        guard: Option<&CommandGuard>,
    ) -> Result<ForgetLifecycleOutcome, LifecycleError> {
        if action.is_nil() {
            return Err(LifecycleError::InvalidState("nil action"));
        }
        command_guard_allows(guard).await?;
        let outcome = self.backend.begin_forget_with_revoke(action)?;
        self.fence_action_sync(action, &outcome.events);
        let lock = self.forget_lock(action);
        let _guard = lock.lock().await;
        command_guard_allows(guard).await?;
        let result = self
            .resolve_forget_progress(action, outcome.progress, None, guard)
            .await?;
        let _ = self.flush_all_window_deliveries().await;
        Ok(result)
    }

    /// Startup pending cleanup: enumerates durable pending targets, replays
    /// fences for every target before accepting any window, processes every
    /// target collecting per-target failures, and only then opens the startup
    /// gate. Receipt-less reconciliation adopting a token immediately completes
    /// local purge/ack in the same pass.
    pub(crate) async fn reconcile_pending_forgets_on_startup(
        &self,
    ) -> Result<Vec<ForgetLifecycleOutcome>, LifecycleError> {
        let targets = self.backend.pending_forget_targets()?;
        let mut outcomes = Vec::new();
        for target in targets {
            let action = target.action;
            let lock = self.forget_lock(action);
            let _guard = lock.lock().await;
            let scope = target.token.as_ref().map(ForgetToken::scope);
            let events: Vec<ScopedHostOwnerEvent> = self
                .backend
                .fence_pending_forget(action, scope)
                .into_iter()
                .map(ScopedHostOwnerEvent::Window)
                .collect();
            self.fence_action_sync(action, &events);
            let outcome = self
                .resolve_forget_progress(action, progress_from_target(&target), None, None)
                .await?;
            outcomes.push(outcome);
        }
        self.coord.lock().expect("lifecycle state").startup_ready = true;
        let _ = self.flush_all_window_deliveries().await;
        Ok(outcomes)
    }

    /// Explicit single-action retry for the next UI flow. Uses the same
    /// durable D012 pending target/fence/hidden-purge/ack/hub path as
    /// connection/startup retry; never fabricates completion or retries a
    /// non-pending action blindly.
    pub(crate) async fn retry_forget(
        &self,
        action: Uuid,
    ) -> Result<ForgetLifecycleOutcome, LifecycleError> {
        self.retry_forget_guarded(action, None).await
    }

    pub(crate) async fn retry_forget_guarded(
        &self,
        action: Uuid,
        guard: Option<&CommandGuard>,
    ) -> Result<ForgetLifecycleOutcome, LifecycleError> {
        if action.is_nil() {
            return Err(LifecycleError::InvalidState("nil action"));
        }
        command_guard_allows(guard).await?;
        let lock = self.forget_lock(action);
        let _guard = lock.lock().await;
        command_guard_allows(guard).await?;
        let target = self.backend.pending_forget_target(action)?;
        if target.action != action {
            return Err(LifecycleError::InvalidState("forget target mismatch"));
        }
        let events: Vec<ScopedHostOwnerEvent> = self
            .backend
            .fence_pending_forget(action, target.token.as_ref().map(ForgetToken::scope))
            .into_iter()
            .map(ScopedHostOwnerEvent::Window)
            .collect();
        self.fence_action_sync(action, &events);
        let outcome = self
            .resolve_forget_progress(action, progress_from_target(&target), None, guard)
            .await?;
        let _ = self.flush_all_window_deliveries().await;
        Ok(outcome)
    }

    /// Retry durable pending hub halves when connection becomes usable again;
    /// local purge/ack is idempotent and never repeated after durable
    /// completion. Receipt-less reconciliation completing adopts token in pass.
    pub(crate) async fn retry_pending_forgets_on_connection(
        &self,
    ) -> Result<Vec<ForgetLifecycleOutcome>, LifecycleError> {
        let targets = self.backend.pending_forget_targets()?;
        let mut outcomes = Vec::new();
        for target in targets {
            let action = target.action;
            let lock = self.forget_lock(action);
            let _guard = lock.lock().await;
            let events: Vec<ScopedHostOwnerEvent> = self
                .backend
                .fence_pending_forget(action, target.token.as_ref().map(ForgetToken::scope))
                .into_iter()
                .map(ScopedHostOwnerEvent::Window)
                .collect();
            self.fence_action_sync(action, &events);
            outcomes.push(
                self.resolve_forget_progress(action, progress_from_target(&target), None, None)
                    .await?,
            );
        }
        let _ = self.flush_all_window_deliveries().await;
        Ok(outcomes)
    }

    /// Native close path used by the GTK close/destroy hook. Closes only the
    /// target owner slot, unregisters the bridge record and releases the
    /// lifetime hook once; checkpoints/approvals/pending Forget are untouched.
    pub(crate) fn handle_window_closed(&self, record: &Arc<WindowRecord>) {
        let intent = record.descriptor.window_intent;
        record.dispose();
        let _ = self.backend.close_window(intent);
        self.listener_state.windows.unregister(record);
        let removed = self
            .coord
            .lock()
            .expect("lifecycle state")
            .windows
            .remove(&intent.as_uuid());
        if removed.is_some() {
            (self.hooks.on_window_released)();
            (self.hooks.on_window_closed)(intent);
        }
    }

    pub(crate) async fn close_window(&self, intent: WindowIntentId) -> Result<(), LifecycleError> {
        let record = self.window_record(intent);
        if let Some(record) = &record {
            record.dispose();
        }
        let _ = self.backend.close_window(intent);
        if let Some(record) = &record {
            self.listener_state.windows.unregister(record);
        }
        let removed = self
            .coord
            .lock()
            .expect("lifecycle state")
            .windows
            .remove(&intent.as_uuid());
        if removed.is_some() {
            (self.hooks.on_window_released)();
            (self.hooks.on_window_closed)(intent);
        }
        Ok(())
    }

    /// Shutdown releases listener/lock/tasks without deleting WebKit profile
    /// or pending metadata. Any still-live windows are closed as slots without
    /// conceal/purge; pending cleanup remains durable for next startup.
    pub(crate) async fn shutdown(&self) {
        let intents: Vec<WindowIntentId> = {
            let state = self.coord.lock().expect("lifecycle state");
            state
                .windows
                .keys()
                .map(|key| WindowIntentId::from_uuid(*key))
                .collect()
        };
        for intent in intents {
            let _ = self.close_window(intent).await;
        }
        {
            let mut background = self.background.lock().expect("lifecycle background");
            for task in background.drain(..) {
                task.abort();
            }
        }
        let listener = self.listener.lock().expect("lifecycle listener").take();
        if let Some(listener) = listener {
            listener.shutdown().await;
        }
    }
}

struct ClearedWindows {
    total_matching: usize,
    cleared_live: usize,
}

fn progress_from_target(target: &ForgetRetryTarget) -> ForgetProgress {
    ForgetProgress::Pending {
        token: target.token.clone(),
        local_purge_complete: target.local_purge_complete,
        hub_revoke_complete: target.hub_revoke_complete,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Profile;
    use crate::approval_coordinator::tests::{
        FakePersistence, FakeVault, HostLeaseAuthorityFixture, StaticProbe,
    };
    use crate::scoped_host::bridge::WindowTable;
    use crate::scoped_host::listener::ScopedHostListener;
    use crate::scoped_host::owner::ScopedHostOwner;
    use crate::scoped_host::profile_port::{WEBKIT_PROFILE_DIR_NAME, prepare_profile_port};
    use serde_json::{Value, json};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;

    type TestOwner = ScopedHostOwner<FakePersistence, FakeVault, StaticProbe>;
    type TestLifecycle = Arc<ScopedHostLifecycle>;

    struct Rig {
        fixture: Arc<HostLeaseAuthorityFixture>,
        owner: Arc<TestOwner>,
        lifecycle: TestLifecycle,
        root: PathBuf,
        acquired: Arc<AtomicUsize>,
        released: Arc<AtomicUsize>,
        clock: Arc<Mutex<Instant>>,
    }

    impl Rig {
        async fn new() -> Self {
            Self::configured(
                Arc::new(UnavailableHiddenPurge),
                DEFAULT_ATTACH_TIMEOUT,
                true,
            )
            .await
        }

        async fn with_hidden(hidden: Arc<dyn HiddenPurgeExecutor>) -> Self {
            Self::configured(hidden, DEFAULT_ATTACH_TIMEOUT, true).await
        }

        async fn configured(
            hidden: Arc<dyn HiddenPurgeExecutor>,
            attach_timeout: Duration,
            reconcile: bool,
        ) -> Self {
            let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
            let coordinator = fixture.coordinator();
            let clock = Arc::new(Mutex::new(Instant::now()));
            let clock_for_owner = clock.clone();
            let owner = Arc::new(
                ScopedHostOwner::new_with_test_clock(coordinator, move || {
                    *clock_for_owner.lock().expect("test clock")
                })
                .unwrap(),
            );
            let backend: Arc<dyn ScopedHostBackend> = owner.clone();
            let root = std::env::temp_dir().join(format!(
                "orqella-lifecycle-test-{}",
                Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let profile_path = root.join("profile.json");
            let webkit_dir = root.join(WEBKIT_PROFILE_DIR_NAME);
            let mut profile = Profile::default();
            let guard = prepare_profile_port(&mut profile, &profile_path, &webkit_dir).unwrap();
            let listener = ScopedHostListener::start(guard, backend.clone(), WindowTable::new())
                .await
                .unwrap();
            let acquired = Arc::new(AtomicUsize::new(0));
            let released = Arc::new(AtomicUsize::new(0));
            let acquired_for_hook = acquired.clone();
            let released_for_hook = released.clone();
            let hooks = LifecycleHooks::new(
                move || {
                    acquired_for_hook.fetch_add(1, Ordering::SeqCst);
                },
                move || {
                    released_for_hook.fetch_add(1, Ordering::SeqCst);
                },
            );
            let lifecycle = Arc::new(ScopedHostLifecycle::new_with_attach_timeout(
                listener,
                backend,
                hooks,
                hidden,
                attach_timeout,
            ));
            if reconcile {
                lifecycle
                    .reconcile_pending_forgets_on_startup()
                    .await
                    .expect("empty startup cleanup");
            }
            Self {
                fixture,
                owner,
                lifecycle,
                root,
                acquired,
                released,
                clock,
            }
        }

        fn attach(&self, record: &Arc<WindowRecord>) {
            let attach = json!({
                "v": crate::scoped_host::assets::BRIDGE_PROTOCOL,
                "token": record.token,
                "id": "attach-1",
                "op": "attach",
                "state": {
                    "phase": "authorized", "paused": false, "changed": false,
                    "concealed": false, "disposed": false,
                },
            });
            assert!(record.handle_js_message(&attach.to_string()).is_some());
            assert_eq!(record.phase(), WindowPhase::Open);
        }

        fn control_channel(&self, record: &Arc<WindowRecord>) -> mpsc::UnboundedReceiver<String> {
            let (tx, rx) = mpsc::unbounded_channel();
            record.set_ui_dispatcher(Arc::new(move |script| {
                let _ = tx.send(script);
            }));
            rx
        }

        async fn open(
            &self,
            action: Uuid,
            intent: WindowIntentId,
        ) -> (Arc<WindowRecord>, mpsc::UnboundedReceiver<String>) {
            let opened = self
                .lifecycle
                .open_initial(action, intent)
                .await
                .expect("open initial");
            self.attach(&opened.record);
            let rx = self.control_channel(&opened.record);
            (opened.record, rx)
        }

        async fn shutdown(self) {
            self.lifecycle.shutdown().await;
            let _ = std::fs::remove_dir_all(&self.root);
            self.fixture.stop().await;
        }
    }

    fn delivered(script: &str) -> Value {
        let prefix = format!("window.{}(", super::super::bridge::NATIVE_DELIVER_FUNCTION);
        let json = script
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(");"))
            .expect("delivered call wrapper");
        serde_json::from_str(json).unwrap()
    }

    fn reply(record: &Arc<WindowRecord>, message: &Value, result: Value) {
        let envelope = json!({
            "v": crate::scoped_host::assets::BRIDGE_PROTOCOL,
            "token": record.token,
            "id": message["id"],
            "op": "control.result",
            "ok": true,
            "result": result,
        });
        assert!(record.handle_js_message(&envelope.to_string()).is_none());
    }

    async fn next_control(rx: &mut mpsc::UnboundedReceiver<String>, method: &str) -> Value {
        let script = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("control timeout")
            .expect("control channel closed");
        let message = delivered(&script);
        assert_eq!(message["method"], method, "{message}");
        message
    }

    #[tokio::test]
    async fn renewal_fences_native_before_js_and_activates_before_commit() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        let task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.renew(intent).await })
        };
        let suspend = next_control(&mut ui, "suspend").await;
        // Native registry was already fenced before the JS suspend message.
        assert_eq!(
            rig.owner.window_snapshot(intent).unwrap().state,
            WindowState::Paused
        );
        assert_eq!(record.phase(), WindowPhase::Paused);
        reply(&record, &suspend, json!({"ok": true, "state": "suspended"}));
        let verify = next_control(&mut ui, "verifyAdopt").await;
        let snapshot = rig.owner.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        let candidate = snapshot.candidate.clone().expect("candidate prepared");
        assert_eq!(record.phase(), WindowPhase::Validating);
        assert_eq!(
            verify["args"]["scope"],
            serde_json::to_value(&candidate.purge_scope).unwrap()
        );
        reply(
            &record,
            &verify,
            json!({
                "ok": true, "state": "candidate_verified",
                "revision": candidate.session_revision,
                "purgeScope": candidate.purge_scope,
                "attemptGeneration": candidate.attempt_generation,
            }),
        );
        let commit = next_control(&mut ui, "commitAdopt").await;
        let snapshot = rig.owner.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Active);
        assert_eq!(
            snapshot.active.as_ref().unwrap().session_revision,
            candidate.session_revision
        );
        assert_eq!(record.phase(), WindowPhase::Committing);
        assert_eq!(
            commit["args"]["attemptGeneration"],
            candidate.attempt_generation
        );
        assert_eq!(commit["args"]["revision"], candidate.session_revision);
        assert_eq!(
            commit["args"]["scope"],
            serde_json::to_value(&candidate.purge_scope).unwrap()
        );
        reply(
            &record,
            &commit,
            json!({
                "ok": true, "state": "authorized",
                "revision": candidate.session_revision,
                "purgeScope": candidate.purge_scope,
                "attemptGeneration": candidate.attempt_generation,
            }),
        );
        let outcome = task.await.unwrap().expect("renewal");
        assert_eq!(outcome.state, WindowState::Active);
        assert_eq!(
            outcome.revision.as_deref(),
            Some(candidate.session_revision.as_str())
        );
        assert!(ui.try_recv().is_err());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn forget_during_verify_handoff_cancels_pending_and_never_activates() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        let renew_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.renew(intent).await })
        };
        let suspend = next_control(&mut ui, "suspend").await;
        reply(&record, &suspend, json!({"ok": true, "state": "suspended"}));
        let verify = next_control(&mut ui, "verifyAdopt").await;
        assert_eq!(record.phase(), WindowPhase::Validating);
        let scope = rig
            .owner
            .window_snapshot(intent)
            .unwrap()
            .candidate
            .expect("candidate")
            .purge_scope;
        let forget_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.forget_and_revoke(action).await })
        };
        let conceal = next_control(&mut ui, "conceal").await;
        assert_eq!(record.phase(), WindowPhase::Concealed);
        assert_eq!(
            rig.owner.window_snapshot(intent).unwrap().state,
            WindowState::Concealed
        );
        reply(
            &record,
            &conceal,
            json!({
                "ok": true, "state": "concealed",
                "purgeScope": scope, "purgeState": "cleared",
            }),
        );
        let renew_result = renew_task.await.unwrap();
        assert!(
            renew_result.is_err(),
            "stale verify must not activate: {renew_result:?}"
        );
        let forget = forget_task.await.unwrap().expect("forget");
        match forget.progress {
            ForgetProgress::Pending {
                local_purge_complete: true,
                ..
            }
            | ForgetProgress::Forgotten => {}
            other => panic!("unexpected forget progress: {other:?}"),
        }
        assert_eq!(forget.cleared_live, 1);
        assert_eq!(record.phase(), WindowPhase::Concealed);
        assert!(
            ui.try_recv().is_err(),
            "no commit control may be emitted after Forget fence"
        );
        let _ = verify;
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn close_during_verify_and_commit_cancels_handoff_without_resume() {
        for close_in_commit in [false, true] {
            let rig = Rig::new().await;
            let action = rig.fixture.remember("notes").await;
            let intent = WindowIntentId::new();
            let (record, mut ui) = rig.open(action, intent).await;
            let renew_task = {
                let lifecycle = rig.lifecycle.clone();
                tokio::spawn(async move { lifecycle.renew(intent).await })
            };
            let suspend = next_control(&mut ui, "suspend").await;
            reply(&record, &suspend, json!({"ok": true, "state": "suspended"}));
            let verify = next_control(&mut ui, "verifyAdopt").await;
            let candidate = rig
                .owner
                .window_snapshot(intent)
                .unwrap()
                .candidate
                .expect("candidate");
            if close_in_commit {
                reply(
                    &record,
                    &verify,
                    json!({
                        "ok": true, "state": "candidate_verified",
                        "revision": candidate.session_revision,
                        "purgeScope": candidate.purge_scope,
                        "attemptGeneration": candidate.attempt_generation,
                    }),
                );
                let commit = next_control(&mut ui, "commitAdopt").await;
                assert_eq!(record.phase(), WindowPhase::Committing);
                rig.lifecycle.close_window(intent).await.unwrap();
                assert_eq!(record.phase(), WindowPhase::Disposed);
                let renew_result = renew_task.await.unwrap();
                assert!(
                    renew_result.is_err()
                        || renew_result.as_ref().unwrap().state != WindowState::Active,
                    "close during commit must not remain active: {renew_result:?}"
                );
                let _ = commit;
            } else {
                rig.lifecycle.close_window(intent).await.unwrap();
                assert_eq!(record.phase(), WindowPhase::Disposed);
                let renew_result = renew_task.await.unwrap();
                assert!(
                    renew_result.is_err(),
                    "close during verify: {renew_result:?}"
                );
                let _ = verify;
            }
            assert_eq!(
                rig.owner.window_snapshot(intent).unwrap().state,
                WindowState::Closed
            );
            assert_eq!(rig.lifecycle.window_count(), 0);
            rig.shutdown().await;
        }
    }

    struct CountingPurge(Arc<std::sync::atomic::AtomicUsize>);

    impl HiddenPurgeExecutor for CountingPurge {
        fn purge_scope<'a>(
            &'a self,
            _scope: PurgeScope,
            _trusted_origin: &'a str,
            _webkit_dir: &'a Path,
        ) -> BackendFuture<'a, Result<PurgeScope, String>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { panic!("hidden purge must not run for receipt-less pending") })
        }
    }

    struct PendingCommitBackend {
        actions: Vec<Uuid>,
        fail_action: Option<Uuid>,
        adoption: Option<(ForgetRetryTarget, ForgetProgress)>,
        ack_progress: Option<ForgetProgress>,
        retries: std::sync::atomic::AtomicUsize,
        fences: std::sync::atomic::AtomicUsize,
        ack_calls: std::sync::atomic::AtomicUsize,
    }

    impl PendingCommitBackend {
        fn tokenless_target(&self, action: Uuid) -> ForgetRetryTarget {
            if let Some((target, _)) = &self.adoption
                && target.action == action
            {
                return ForgetRetryTarget {
                    action,
                    token: None,
                    metadata: target.metadata.clone(),
                    device: target.device,
                    receipt: None,
                    local_purge_complete: false,
                    hub_revoke_complete: false,
                };
            }
            ForgetRetryTarget {
                action,
                token: None,
                metadata: crate::scoped_approvals::ApprovalMetadata {
                    hub: crate::scoped_approvals::HubIdentity {
                        machine: "studio".into(),
                        installation: Uuid::new_v4(),
                    },
                    destination: crate::scoped_approvals::Destination::Module {
                        id: "notes".into(),
                    },
                    label: "pending".into(),
                    created_at_ms: 1,
                },
                device: Uuid::new_v4(),
                receipt: None,
                local_purge_complete: false,
                hub_revoke_complete: false,
            }
        }
    }

    impl ScopedHostBackend for PendingCommitBackend {
        fn authorize_request<'a>(
            &'a self,
            _window_intent: WindowIntentId,
            _use_kind: crate::scoped_host::lease::LeaseUse,
        ) -> BackendFuture<'a, Result<crate::scoped_host::lease::LeaseAuthorization, ScopedHostError>>
        {
            Box::pin(async { Err(ScopedHostError::RequestDenied) })
        }
        fn begin_dispatch<'a>(
            &'a self,
            _authorization: &'a crate::scoped_host::lease::LeaseAuthorization,
            _request: crate::scoped_host::dispatch::DispatchRequest<'a>,
        ) -> BackendFuture<'a, Result<crate::scoped_host::dispatch::DispatchPermit, ScopedHostError>>
        {
            Box::pin(async { Err(ScopedHostError::RequestDenied) })
        }
        fn send_http<'a>(
            &'a self,
            _permit: crate::scoped_host::dispatch::DispatchPermit,
            _request: crate::scoped_host::transport::ScopedHttpRequest,
        ) -> BackendFuture<
            'a,
            Result<
                crate::scoped_host::transport::ScopedHttpExchange,
                crate::scoped_host::transport::ScopedHttpError,
            >,
        > {
            Box::pin(async { panic!("unused") })
        }
        fn head<'a>(
            &'a self,
            _exchange: &'a mut crate::scoped_host::transport::ScopedHttpExchange,
        ) -> BackendFuture<
            'a,
            Result<
                crate::scoped_host::transport::ScopedResponseHead,
                crate::scoped_host::transport::ScopedHttpError,
            >,
        > {
            Box::pin(async { panic!("unused") })
        }
        fn next_chunk<'a>(
            &'a self,
            _exchange: &'a mut crate::scoped_host::transport::ScopedHttpExchange,
        ) -> BackendFuture<
            'a,
            Result<Option<Vec<u8>>, crate::scoped_host::transport::ScopedHttpError>,
        > {
            Box::pin(async { panic!("unused") })
        }
        fn open_socket<'a>(
            &'a self,
            _permit: crate::scoped_host::dispatch::DispatchPermit,
            _request: crate::scoped_host::socket::ScopedSocketRequest,
        ) -> BackendFuture<
            'a,
            Result<
                crate::scoped_host::socket::ScopedSocket,
                crate::scoped_host::socket::ScopedSocketError,
            >,
        > {
            Box::pin(async { panic!("unused") })
        }
        fn window_snapshot(
            &self,
            _window_intent: WindowIntentId,
        ) -> Result<super::super::lease::WindowSnapshot, ScopedHostError> {
            Err(ScopedHostError::WindowNotFound)
        }
        fn open_window(
            &self,
            _window_intent: WindowIntentId,
            _binding: WindowBinding,
        ) -> Result<super::super::lease::WindowSnapshot, ScopedHostError> {
            Err(ScopedHostError::RequestDenied)
        }
        fn mark_host_ready(
            &self,
            _window_intent: WindowIntentId,
        ) -> Result<WindowEvent, ScopedHostError> {
            Err(ScopedHostError::RequestDenied)
        }
        fn prepare_candidate<'a>(
            &'a self,
            _window_intent: WindowIntentId,
            _lease: crate::approval_coordinator::SealedPageLease,
        ) -> BackendFuture<'a, Result<CandidateAttempt, ScopedHostError>> {
            Box::pin(async { panic!("unused") })
        }
        fn activate_initial<'a>(
            &'a self,
            _window_intent: WindowIntentId,
            _confirmation: HostCasConfirmation,
        ) -> BackendFuture<'a, Result<WindowEvent, ScopedHostError>> {
            Box::pin(async { panic!("unused") })
        }
        fn activate_candidate<'a>(
            &'a self,
            _window_intent: WindowIntentId,
            _confirmation: HostCasConfirmation,
        ) -> BackendFuture<'a, Result<WindowEvent, ScopedHostError>> {
            Box::pin(async { panic!("unused") })
        }
        fn reject_candidate(
            &self,
            _window_intent: WindowIntentId,
            _confirmation: HostCasConfirmation,
        ) -> Result<WindowEvent, ScopedHostError> {
            Err(ScopedHostError::RequestDenied)
        }
        fn fence_window_changed(
            &self,
            _window_intent: WindowIntentId,
        ) -> Result<WindowEvent, ScopedHostError> {
            Err(ScopedHostError::RequestDenied)
        }
        fn request_renewal<'a>(
            &'a self,
            _action: Uuid,
            _window_intent: WindowIntentId,
        ) -> BackendFuture<
            'a,
            Result<crate::approval_coordinator::NativeRenewalGrant, CoordinatorError>,
        > {
            Box::pin(async { panic!("unused") })
        }
        fn redeem_renewal_for_host<'a>(
            &'a self,
            _grant: &'a crate::approval_coordinator::NativeRenewalGrant,
            _window_intent: WindowIntentId,
        ) -> BackendFuture<'a, Result<crate::approval_coordinator::SealedPageLease, CoordinatorError>>
        {
            Box::pin(async { panic!("unused") })
        }
        fn begin_forget_with_revoke(
            &self,
            _action: Uuid,
        ) -> Result<crate::scoped_host::owner::ScopedHostForgetOutcome, CoordinatorError> {
            panic!("unused")
        }
        fn retry_forget_with_revoke<'a>(
            &'a self,
            action: Uuid,
        ) -> BackendFuture<
            'a,
            Result<crate::scoped_host::owner::ScopedHostForgetOutcome, CoordinatorError>,
        > {
            self.retries.fetch_add(1, Ordering::SeqCst);
            if self.fail_action == Some(action) {
                return Box::pin(async { Err(CoordinatorError::LocalUnavailable) });
            }
            let progress = if let Some((target, adopted)) = &self.adoption
                && target.action == action
            {
                let count = self.retries.load(Ordering::SeqCst);
                if count == 1 {
                    adopted.clone()
                } else {
                    ForgetProgress::Pending {
                        token: target.token.clone(),
                        local_purge_complete: true,
                        hub_revoke_complete: false,
                    }
                }
            } else {
                ForgetProgress::Pending {
                    token: None,
                    local_purge_complete: false,
                    hub_revoke_complete: false,
                }
            };
            Box::pin(async move {
                Ok(crate::scoped_host::owner::ScopedHostForgetOutcome {
                    progress,
                    events: Vec::new(),
                })
            })
        }
        fn acknowledge_forget_purge(
            &self,
            _action: Uuid,
            _token: &ForgetToken,
            _completion: &PurgeCompletion,
        ) -> Result<crate::scoped_host::owner::ScopedHostForgetOutcome, CoordinatorError> {
            self.ack_calls.fetch_add(1, Ordering::SeqCst);
            let progress = self
                .ack_progress
                .clone()
                .ok_or(CoordinatorError::InvalidInput("unexpected ack"))?;
            Ok(crate::scoped_host::owner::ScopedHostForgetOutcome {
                progress,
                events: Vec::new(),
            })
        }
        fn pending_forget_target(
            &self,
            action: Uuid,
        ) -> Result<ForgetRetryTarget, CoordinatorError> {
            if let Some((target, _)) = &self.adoption
                && target.action == action
            {
                return Ok(target.clone());
            }
            Ok(self.tokenless_target(action))
        }
        fn pending_forget_targets(&self) -> Result<Vec<ForgetRetryTarget>, CoordinatorError> {
            Ok(self
                .actions
                .iter()
                .map(|action| self.tokenless_target(*action))
                .collect())
        }
        fn fence_pending_forget(
            &self,
            _action: Uuid,
            _scope: Option<&PurgeScope>,
        ) -> Vec<WindowEvent> {
            self.fences
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Vec::new()
        }
        fn sync_connection_fence(&self) -> Vec<WindowEvent> {
            Vec::new()
        }
        fn drain_window_events(&self) -> Vec<WindowEvent> {
            Vec::new()
        }
        fn close_window(
            &self,
            _window_intent: WindowIntentId,
        ) -> Result<WindowEvent, ScopedHostError> {
            Err(ScopedHostError::WindowNotFound)
        }
        fn suspend_window(
            &self,
            _window_intent: WindowIntentId,
        ) -> Result<WindowEvent, ScopedHostError> {
            Err(ScopedHostError::WindowNotFound)
        }
    }

    #[tokio::test]
    async fn startup_receiptless_pending_commit_reconciles_without_purge_or_ack() {
        let action = Uuid::new_v4();
        let backend = Arc::new(PendingCommitBackend {
            actions: vec![action],
            fail_action: None,
            adoption: None,
            ack_progress: None,
            retries: std::sync::atomic::AtomicUsize::new(0),
            fences: std::sync::atomic::AtomicUsize::new(0),
            ack_calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let dyn_backend: Arc<dyn ScopedHostBackend> = backend.clone();
        let root = std::env::temp_dir().join(format!(
            "orqella-lifecycle-pending-commit-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut profile = Profile::default();
        let guard = prepare_profile_port(
            &mut profile,
            &root.join("profile.json"),
            &root.join(WEBKIT_PROFILE_DIR_NAME),
        )
        .unwrap();
        let listener = ScopedHostListener::start(guard, dyn_backend.clone(), WindowTable::new())
            .await
            .unwrap();
        let hidden_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let lifecycle = ScopedHostLifecycle::new(
            listener,
            dyn_backend,
            LifecycleHooks::default(),
            Arc::new(CountingPurge(hidden_calls.clone())),
        );
        assert!(!lifecycle.startup_ready());
        assert!(matches!(
            lifecycle.open_initial(action, WindowIntentId::new()).await,
            Err(LifecycleError::InvalidState(_))
        ));
        let outcomes = lifecycle
            .reconcile_pending_forgets_on_startup()
            .await
            .expect("pending commit cleanup");
        assert_eq!(outcomes.len(), 1);
        assert!(lifecycle.startup_ready());
        match &outcomes[0].progress {
            ForgetProgress::Pending {
                token: None,
                local_purge_complete: false,
                hub_revoke_complete: false,
            } => {}
            other => panic!("unexpected receipt-less progress: {other:?}"),
        }
        assert_eq!(backend.fences.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(backend.retries.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(hidden_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        lifecycle.shutdown().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn startup_pending_without_hidden_purge_stays_durable_pending() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let _ = rig.fixture.lease_for(action, WindowIntentId::new()).await;
        rig.owner.begin_forget_with_revoke(action).unwrap();
        let target = rig.owner.pending_forget_target(action).unwrap();
        assert!(!target.local_purge_complete);
        let outcomes = rig
            .lifecycle
            .reconcile_pending_forgets_on_startup()
            .await
            .expect("startup cleanup");
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].error.is_some());
        assert!(outcomes[0].progress.local_authority_retired());
        match &outcomes[0].progress {
            ForgetProgress::Pending {
                token: Some(_),
                local_purge_complete: false,
                ..
            } => {}
            other => panic!("must remain pending without exact store evidence: {other:?}"),
        }
        assert!(
            !rig.owner
                .pending_forget_target(action)
                .unwrap()
                .local_purge_complete
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn startup_collects_per_target_failures_and_gates_until_all_fenced() {
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let backend = Arc::new(PendingCommitBackend {
            actions: vec![first, second],
            fail_action: Some(first),
            adoption: None,
            ack_progress: None,
            retries: AtomicUsize::new(0),
            fences: AtomicUsize::new(0),
            ack_calls: AtomicUsize::new(0),
        });
        let dyn_backend: Arc<dyn ScopedHostBackend> = backend.clone();
        let root = std::env::temp_dir().join(format!(
            "orqella-lifecycle-multi-pending-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut profile = Profile::default();
        let guard = prepare_profile_port(
            &mut profile,
            &root.join("profile.json"),
            &root.join(WEBKIT_PROFILE_DIR_NAME),
        )
        .unwrap();
        let listener = ScopedHostListener::start(guard, dyn_backend.clone(), WindowTable::new())
            .await
            .unwrap();
        let hidden_calls = Arc::new(AtomicUsize::new(0));
        let lifecycle = ScopedHostLifecycle::new(
            listener,
            dyn_backend,
            LifecycleHooks::default(),
            Arc::new(CountingPurge(hidden_calls.clone())),
        );
        assert!(!lifecycle.startup_ready());
        let outcomes = lifecycle
            .reconcile_pending_forgets_on_startup()
            .await
            .expect("multi-target cleanup");
        assert_eq!(outcomes.len(), 2);
        assert!(lifecycle.startup_ready());
        assert!(outcomes[0].error.is_some());
        assert!(outcomes[1].error.is_none());
        assert_eq!(backend.fences.load(Ordering::SeqCst), 2);
        assert_eq!(hidden_calls.load(Ordering::SeqCst), 0);
        lifecycle.shutdown().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn receiptless_retry_adopting_token_completes_local_purge_and_ack_same_pass() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let begun = fixture
            .coordinator()
            .begin_forget_with_revoke(action)
            .unwrap();
        let token = match begun.token() {
            Some(token) => token.clone(),
            None => panic!("expected pending token"),
        };
        let target = fixture.coordinator().pending_forget_target(action).unwrap();
        assert_eq!(target.token.as_ref(), Some(&token));
        let adopted_progress = ForgetProgress::Pending {
            token: Some(token.clone()),
            local_purge_complete: false,
            hub_revoke_complete: false,
        };
        let backend = Arc::new(PendingCommitBackend {
            actions: vec![action],
            fail_action: None,
            adoption: Some((target, adopted_progress)),
            ack_progress: Some(ForgetProgress::Pending {
                token: Some(token.clone()),
                local_purge_complete: true,
                hub_revoke_complete: false,
            }),
            retries: AtomicUsize::new(0),
            fences: AtomicUsize::new(0),
            ack_calls: AtomicUsize::new(0),
        });
        let dyn_backend: Arc<dyn ScopedHostBackend> = backend.clone();
        let root = std::env::temp_dir().join(format!(
            "orqella-lifecycle-adopt-pending-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut profile = Profile::default();
        let guard = prepare_profile_port(
            &mut profile,
            &root.join("profile.json"),
            &root.join(WEBKIT_PROFILE_DIR_NAME),
        )
        .unwrap();
        let listener = ScopedHostListener::start(guard, dyn_backend.clone(), WindowTable::new())
            .await
            .unwrap();
        let hidden_calls = Arc::new(AtomicUsize::new(0));
        let lifecycle = ScopedHostLifecycle::new(
            listener,
            dyn_backend,
            LifecycleHooks::default(),
            Arc::new(EchoScopePurge(hidden_calls.clone())),
        );
        let outcomes = lifecycle
            .reconcile_pending_forgets_on_startup()
            .await
            .expect("receiptless adoption cleanup");
        assert_eq!(outcomes.len(), 1);
        let outcome = &outcomes[0];
        assert!(outcome.hidden_purge_used);
        assert_eq!(hidden_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.ack_calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            outcome.progress,
            ForgetProgress::Pending {
                local_purge_complete: true,
                ..
            }
        ));
        assert_eq!(outcome.error, None);
        lifecycle.shutdown().await;
        let _ = std::fs::remove_dir_all(&root);
        fixture.stop().await;
    }

    struct EchoScopePurge(Arc<AtomicUsize>);

    impl HiddenPurgeExecutor for EchoScopePurge {
        fn purge_scope<'a>(
            &'a self,
            scope: PurgeScope,
            _trusted_origin: &'a str,
            _webkit_dir: &'a Path,
        ) -> BackendFuture<'a, Result<PurgeScope, String>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(scope) })
        }
    }

    #[tokio::test]
    async fn same_native_phase_profile_event_still_delivers_changed_control_idempotently() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        record.set_phase(WindowPhase::Changed);
        let event = WindowEvent {
            window_intent: intent,
            operation_generation: record.generation(),
            state: WindowState::Changed,
            reason: WindowEventReason::ProfileChanged,
            dom_retained: true,
        };
        rig.lifecycle.apply_sync_window_event(&event);
        let flush = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.flush_window_delivery(intent).await })
        };
        let changed = next_control(&mut ui, "markChanged").await;
        reply(&record, &changed, json!({"ok": true, "state": "changed"}));
        let delivered = flush.await.unwrap().unwrap();
        assert!(matches!(
            delivered,
            Some(ControlResult::MarkChanged { ok: true, .. })
        ));
        assert_eq!(record.phase(), WindowPhase::Changed);
        rig.lifecycle.apply_sync_window_event(&event);
        assert!(
            rig.lifecycle
                .flush_window_delivery(intent)
                .await
                .unwrap()
                .is_none()
        );
        assert!(ui.try_recv().is_err());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn owner_profile_fence_delivers_mark_changed_to_live_js_channel() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        rig.fixture.set_profile_generation(2);
        let poll = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.poll_owner_events().await })
        };
        let changed = next_control(&mut ui, "markChanged").await;
        reply(&record, &changed, json!({"ok": true, "state": "changed"}));
        poll.await.unwrap().unwrap();
        assert_eq!(record.phase(), WindowPhase::Changed);
        assert_eq!(
            rig.owner.window_snapshot(intent).unwrap().state,
            WindowState::Changed
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn held_open_vs_forget_aborts_without_registration_or_hook_leak() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let gate = Arc::new(CommitTestGate::new());
        rig.lifecycle.set_open_test_gate(Some(gate.clone()));
        let intent = WindowIntentId::new();
        let open_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.open_initial(action, intent).await })
        };
        gate.wait_reached().await;
        assert_eq!(
            rig.owner.window_snapshot(intent).unwrap().state,
            WindowState::Active
        );
        assert_eq!(rig.lifecycle.window_count(), 0);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 0);
        let forget = rig.lifecycle.forget_and_revoke(action).await.unwrap();
        assert_eq!(forget.cleared_live, 0);
        assert!(
            forget.error.is_some(),
            "hidden purge unavailable remains pending"
        );
        gate.release();
        assert!(open_task.await.unwrap().is_err());
        assert_eq!(rig.lifecycle.window_count(), 0);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 0);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);
        assert_eq!(
            rig.owner.window_snapshot(intent).unwrap().state,
            WindowState::Closed
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn held_commit_vs_forget_cancels_commit_and_delivers_conceal() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        let gate = Arc::new(CommitTestGate::new());
        rig.lifecycle.set_commit_test_gate(Some(gate.clone()));
        let renew_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.renew(intent).await })
        };
        let suspend = next_control(&mut ui, "suspend").await;
        reply(&record, &suspend, json!({"ok": true, "state": "suspended"}));
        let verify = next_control(&mut ui, "verifyAdopt").await;
        let candidate = rig
            .owner
            .window_snapshot(intent)
            .unwrap()
            .candidate
            .expect("candidate");
        reply(
            &record,
            &verify,
            json!({
                "ok": true, "state": "candidate_verified",
                "revision": candidate.session_revision,
                "purgeScope": candidate.purge_scope,
                "attemptGeneration": candidate.attempt_generation,
            }),
        );
        gate.wait_reached().await;
        assert_eq!(record.phase(), WindowPhase::Committing);
        assert_eq!(
            rig.owner.window_snapshot(intent).unwrap().state,
            WindowState::Active
        );
        let forget_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.forget_and_revoke(action).await })
        };
        let conceal = next_control(&mut ui, "conceal").await;
        assert_eq!(
            conceal["args"]["scope"],
            serde_json::to_value(&candidate.purge_scope).unwrap()
        );
        assert_eq!(record.phase(), WindowPhase::Concealed);
        reply(
            &record,
            &conceal,
            json!({
                "ok": true, "state": "concealed",
                "purgeScope": candidate.purge_scope,
                "purgeState": "cleared",
            }),
        );
        let forget = forget_task.await.unwrap().unwrap();
        assert_eq!(forget.cleared_live, 1);
        gate.release();
        let renew_result = renew_task.await.unwrap();
        assert!(
            renew_result.is_err(),
            "held commit must not resume: {renew_result:?}"
        );
        assert_eq!(record.phase(), WindowPhase::Concealed);
        assert_eq!(
            rig.owner.window_snapshot(intent).unwrap().state,
            WindowState::Concealed
        );
        assert!(
            ui.try_recv().is_err(),
            "no commit control after Forget fence"
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn profile_fence_during_verify_cancels_adoption_and_delivers_changed() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        let renew_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.renew(intent).await })
        };
        let suspend = next_control(&mut ui, "suspend").await;
        reply(&record, &suspend, json!({"ok": true, "state": "suspended"}));
        let verify = next_control(&mut ui, "verifyAdopt").await;
        rig.fixture.set_profile_generation(2);
        let poll_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.poll_owner_events().await })
        };
        let changed = next_control(&mut ui, "markChanged").await;
        reply(&record, &changed, json!({"ok": true, "state": "changed"}));
        poll_task.await.unwrap().unwrap();
        let renew_result = renew_task.await.unwrap();
        assert!(
            renew_result.is_err(),
            "profile fence must cancel verify: {renew_result:?}"
        );
        assert_eq!(record.phase(), WindowPhase::Changed);
        assert_eq!(
            rig.owner.window_snapshot(intent).unwrap().state,
            WindowState::Changed
        );
        let _ = verify;
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn unattached_matching_window_is_force_closed_before_hidden_purge_and_ack() {
        let hidden_calls = Arc::new(AtomicUsize::new(0));
        let rig = Rig::with_hidden(Arc::new(EchoScopePurge(hidden_calls.clone()))).await;
        let action = rig.fixture.remember("notes").await;
        let opened = rig
            .lifecycle
            .open_initial(action, WindowIntentId::new())
            .await
            .expect("open initial without attach");
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert!(!opened.record.is_attached());
        assert_eq!(rig.lifecycle.window_count(), 1);
        let outcome = rig.lifecycle.forget_and_revoke(action).await.unwrap();
        assert_eq!(outcome.cleared_live, 0);
        assert!(outcome.hidden_purge_used);
        assert_eq!(hidden_calls.load(Ordering::SeqCst), 1);
        assert_eq!(outcome.error, None);
        assert!(matches!(
            outcome.progress,
            ForgetProgress::Pending {
                local_purge_complete: true,
                ..
            } | ForgetProgress::Forgotten
        ));
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_eq!(rig.lifecycle.window_count(), 0);
        assert_eq!(opened.record.phase(), WindowPhase::Disposed);
        assert_eq!(
            rig.owner.window_snapshot(opened.intent).unwrap().state,
            WindowState::Closed
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn bounded_attach_timeout_closes_phantom_window_and_releases_hook() {
        let rig = Rig::configured(
            Arc::new(UnavailableHiddenPurge),
            Duration::from_millis(5),
            true,
        )
        .await;
        let action = rig.fixture.remember("notes").await;
        let opened = rig
            .lifecycle
            .open_initial(action, WindowIntentId::new())
            .await
            .expect("open initial without attach");
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.lifecycle.window_count(), 1);
        tokio::time::sleep(Duration::from_millis(20)).await;
        rig.lifecycle.poll_owner_events().await.unwrap();
        assert_eq!(rig.lifecycle.window_count(), 0);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_eq!(opened.record.phase(), WindowPhase::Disposed);
        assert_eq!(
            rig.owner.window_snapshot(opened.intent).unwrap().state,
            WindowState::Closed
        );
        rig.shutdown().await;
    }

    fn attach_js_message(record: &Arc<WindowRecord>) -> String {
        json!({
            "v": crate::scoped_host::assets::BRIDGE_PROTOCOL,
            "token": record.token,
            "id": "attach-late",
            "op": "attach",
            "state": {
                "phase": "authorized", "paused": false, "changed": false,
                "concealed": false, "disposed": false,
            },
        })
        .to_string()
    }

    async fn changed_attached_window(
        rig: &Rig,
    ) -> (
        Uuid,
        WindowIntentId,
        Arc<WindowRecord>,
        mpsc::UnboundedReceiver<String>,
    ) {
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        let mark_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.mark_changed(intent).await })
        };
        let changed = next_control(&mut ui, "markChanged").await;
        reply(&record, &changed, json!({"ok": true, "state": "changed"}));
        let outcome = mark_task.await.unwrap().unwrap();
        assert_eq!(outcome.state, WindowState::Changed);
        assert_eq!(record.phase(), WindowPhase::Changed);
        (action, intent, record, ui)
    }

    #[tokio::test]
    async fn attach_deadline_force_closes_profile_changed_unattached_window_once() {
        let rig = Rig::configured(
            Arc::new(UnavailableHiddenPurge),
            Duration::from_millis(60),
            true,
        )
        .await;
        let action = rig.fixture.remember("notes").await;
        let opened = rig
            .lifecycle
            .open_initial(action, WindowIntentId::new())
            .await
            .expect("open unattached");
        assert!(!opened.record.is_attached());
        rig.fixture.set_profile_generation(2);
        rig.lifecycle.poll_owner_events().await.unwrap();
        assert_eq!(opened.record.phase(), WindowPhase::Changed);
        assert_eq!(rig.lifecycle.window_count(), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);
        tokio::time::sleep(Duration::from_millis(90)).await;
        let ack: Value = serde_json::from_str(
            &opened
                .record
                .handle_js_message(&attach_js_message(&opened.record))
                .unwrap()
                .to_string(),
        )
        .unwrap();
        assert_eq!(ack["ok"], false);
        assert_eq!(
            ack["error"],
            "This scoped host window attach deadline elapsed."
        );
        assert!(!opened.record.is_attached());
        rig.lifecycle.poll_owner_events().await.unwrap();
        assert_eq!(rig.lifecycle.window_count(), 0);
        assert_eq!(rig.lifecycle.listener_state().windows.count(), 0);
        assert_eq!(opened.record.phase(), WindowPhase::Disposed);
        assert_eq!(
            rig.owner.window_snapshot(opened.intent).unwrap().state,
            WindowState::Closed
        );
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        // A late native destroy/close callback cannot release the hook twice.
        rig.lifecycle.handle_window_closed(&opened.record);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        let acquired = rig.acquired.clone();
        let released = rig.released.clone();
        rig.shutdown().await;
        assert_eq!(acquired.load(Ordering::SeqCst), 1);
        assert_eq!(released.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn attach_deadline_force_closes_expired_paused_window_and_releases_hook_once() {
        let rig = Rig::configured(
            Arc::new(UnavailableHiddenPurge),
            Duration::from_millis(180),
            true,
        )
        .await;
        let action = rig.fixture.remember("notes").await;
        let opened = rig
            .lifecycle
            .open_initial(action, WindowIntentId::new())
            .await
            .expect("open unattached");
        // A non-responsive native force-close hook exercises the bounded
        // fallback cleanup path; late GTK destroy callbacks are simulated too.
        opened.record.set_force_close_hook(Arc::new(|| {}));
        *rig.clock.lock().unwrap() = Instant::now() + Duration::from_secs(400);
        rig.lifecycle.poll_owner_events().await.unwrap();
        assert_eq!(opened.record.phase(), WindowPhase::Paused);
        assert_eq!(rig.lifecycle.window_count(), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);
        tokio::time::sleep(Duration::from_millis(230)).await;
        let ack: Value = serde_json::from_str(
            &opened
                .record
                .handle_js_message(&attach_js_message(&opened.record))
                .unwrap()
                .to_string(),
        )
        .unwrap();
        assert_eq!(ack["ok"], false);
        assert!(!opened.record.is_attached());
        rig.lifecycle.poll_owner_events().await.unwrap();
        assert_eq!(rig.lifecycle.window_count(), 0);
        assert_eq!(rig.lifecycle.listener_state().windows.count(), 0);
        assert_eq!(opened.record.phase(), WindowPhase::Disposed);
        assert_eq!(
            rig.owner.window_snapshot(opened.intent).unwrap().state,
            WindowState::Closed
        );
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        rig.lifecycle.handle_window_closed(&opened.record);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        let released = rig.released.clone();
        rig.shutdown().await;
        assert_eq!(released.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn late_attach_is_rejected_before_timeout_driver_runs() {
        let rig = Rig::configured(
            Arc::new(UnavailableHiddenPurge),
            Duration::from_millis(40),
            true,
        )
        .await;
        let action = rig.fixture.remember("notes").await;
        let opened = rig
            .lifecycle
            .open_initial(action, WindowIntentId::new())
            .await
            .expect("open unattached");
        assert_eq!(opened.record.phase(), WindowPhase::Attaching);
        tokio::time::sleep(Duration::from_millis(70)).await;
        let ack: Value = serde_json::from_str(
            &opened
                .record
                .handle_js_message(&attach_js_message(&opened.record))
                .unwrap()
                .to_string(),
        )
        .unwrap();
        assert_eq!(ack["ok"], false);
        assert!(!opened.record.is_attached());
        assert_eq!(opened.record.phase(), WindowPhase::Attaching);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);
        rig.lifecycle.poll_owner_events().await.unwrap();
        assert_eq!(rig.lifecycle.window_count(), 0);
        assert_eq!(rig.lifecycle.listener_state().windows.count(), 0);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_eq!(
            rig.owner.window_snapshot(opened.intent).unwrap().state,
            WindowState::Closed
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn reopen_profile_fence_after_fresh_open_cleans_fresh_record_and_hook() {
        let rig = Rig::new().await;
        let (_action, old_intent, old_record, _old_ui) = changed_attached_window(&rig).await;
        let gate = Arc::new(CommitTestGate::new());
        rig.lifecycle.set_reopen_test_gate(Some(gate.clone()));
        let reopen_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.reopen(old_intent).await })
        };
        gate.wait_reached().await;
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 2);
        let (fresh_intent, fresh_record) = {
            let state = rig.lifecycle.coord.lock().unwrap();
            state
                .windows
                .iter()
                .find(|(key, _)| **key != old_intent.as_uuid())
                .map(|(key, entry)| (WindowIntentId::from_uuid(*key), entry.record.clone()))
                .expect("fresh record")
        };
        // The next old-owner snapshot inside reopen triggers this profile fence.
        rig.fixture.set_profile_generation(2);
        gate.release();
        assert!(reopen_task.await.unwrap().is_err());
        assert_eq!(fresh_record.phase(), WindowPhase::Disposed);
        assert_eq!(
            rig.owner.window_snapshot(fresh_intent).unwrap().state,
            WindowState::Closed
        );
        assert_eq!(old_record.phase(), WindowPhase::Changed);
        assert_eq!(rig.lifecycle.window_count(), 1);
        assert_eq!(rig.lifecycle.listener_state().windows.count(), 1);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 2);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        rig.lifecycle.handle_window_closed(&fresh_record);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        rig.lifecycle.set_reopen_test_gate(None);
        let acquired = rig.acquired.clone();
        let released = rig.released.clone();
        rig.shutdown().await;
        assert_eq!(acquired.load(Ordering::SeqCst), 2);
        assert_eq!(released.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn reopen_close_after_fresh_open_cleans_fresh_record_and_hook() {
        let rig = Rig::new().await;
        let (_action, old_intent, _old_record, _old_ui) = changed_attached_window(&rig).await;
        let gate = Arc::new(CommitTestGate::new());
        rig.lifecycle.set_reopen_test_gate(Some(gate.clone()));
        let reopen_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.reopen(old_intent).await })
        };
        gate.wait_reached().await;
        let (fresh_intent, fresh_record) = {
            let state = rig.lifecycle.coord.lock().unwrap();
            state
                .windows
                .iter()
                .find(|(key, _)| **key != old_intent.as_uuid())
                .map(|(key, entry)| (WindowIntentId::from_uuid(*key), entry.record.clone()))
                .expect("fresh record")
        };
        rig.lifecycle.close_window(old_intent).await.unwrap();
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        gate.release();
        assert!(reopen_task.await.unwrap().is_err());
        assert_eq!(fresh_record.phase(), WindowPhase::Disposed);
        assert_eq!(
            rig.owner.window_snapshot(fresh_intent).unwrap().state,
            WindowState::Closed
        );
        assert_eq!(rig.lifecycle.window_count(), 0);
        assert_eq!(rig.lifecycle.listener_state().windows.count(), 0);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 2);
        assert_eq!(rig.released.load(Ordering::SeqCst), 2);
        rig.lifecycle.handle_window_closed(&fresh_record);
        assert_eq!(rig.released.load(Ordering::SeqCst), 2);
        rig.lifecycle.set_reopen_test_gate(None);
        let acquired = rig.acquired.clone();
        let released = rig.released.clone();
        rig.shutdown().await;
        assert_eq!(acquired.load(Ordering::SeqCst), 2);
        assert_eq!(released.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn reopen_forget_after_fresh_open_cleans_fresh_record_and_hook() {
        let rig = Rig::new().await;
        let (action, old_intent, _old_record, mut old_ui) = changed_attached_window(&rig).await;
        let gate = Arc::new(CommitTestGate::new());
        rig.lifecycle.set_reopen_test_gate(Some(gate.clone()));
        let reopen_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.reopen(old_intent).await })
        };
        gate.wait_reached().await;
        let (_fresh_intent, fresh_record) = {
            let state = rig.lifecycle.coord.lock().unwrap();
            state
                .windows
                .iter()
                .find(|(key, _)| **key != old_intent.as_uuid())
                .map(|(key, entry)| (WindowIntentId::from_uuid(*key), entry.record.clone()))
                .expect("fresh record")
        };
        let forget_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.forget_and_revoke(action).await })
        };
        let conceal = next_control(&mut old_ui, "conceal").await;
        let scope = conceal["args"]["scope"].clone();
        reply(
            &rig.lifecycle.window_record(old_intent).unwrap(),
            &conceal,
            json!({
                "ok": true, "state": "concealed",
                "purgeScope": scope, "purgeState": "cleared",
            }),
        );
        let forget = forget_task.await.unwrap().unwrap();
        assert_eq!(forget.cleared_live, 1);
        assert_eq!(fresh_record.phase(), WindowPhase::Disposed);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_eq!(rig.lifecycle.window_count(), 1);
        gate.release();
        assert!(reopen_task.await.unwrap().is_err());
        assert_eq!(fresh_record.phase(), WindowPhase::Disposed);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_eq!(rig.lifecycle.window_count(), 1);
        rig.lifecycle.handle_window_closed(&fresh_record);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        rig.lifecycle.set_reopen_test_gate(None);
        let acquired = rig.acquired.clone();
        let released = rig.released.clone();
        rig.shutdown().await;
        assert_eq!(acquired.load(Ordering::SeqCst), 2);
        assert_eq!(released.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn delivery_nonmatching_failure_is_preserved_and_corrected_retry_succeeds() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        let event = WindowEvent {
            window_intent: intent,
            operation_generation: record.generation(),
            state: WindowState::Changed,
            reason: WindowEventReason::ProfileChanged,
            dom_retained: true,
        };
        rig.lifecycle.apply_sync_window_event(&event);
        let first = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.flush_window_delivery(intent).await })
        };
        let changed = next_control(&mut ui, "markChanged").await;
        reply(&record, &changed, json!({"ok": false, "state": "paused"}));
        let outcome = first.await.unwrap().unwrap();
        assert!(matches!(
            outcome,
            Some(ControlResult::MarkChanged { ok: false, state }) if state == "paused"
        ));
        // Non-matching failure returns without tight-looping and leaves pending.
        assert!(ui.try_recv().is_err());
        {
            let state = rig.lifecycle.coord.lock().unwrap();
            let entry = state.windows.get(&intent.as_uuid()).unwrap();
            assert_eq!(entry.delivery.desired, Some(WindowPhase::Changed));
            assert_eq!(entry.delivery.attempts, 1);
            assert_eq!(entry.delivery.delivered, None);
        }
        let retry = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.flush_window_delivery(intent).await })
        };
        let again = next_control(&mut ui, "markChanged").await;
        reply(&record, &again, json!({"ok": true, "state": "changed"}));
        let outcome = retry.await.unwrap().unwrap();
        assert!(matches!(
            outcome,
            Some(ControlResult::MarkChanged { ok: true, state }) if state == "changed"
        ));
        assert_eq!(record.phase(), WindowPhase::Changed);
        assert!(
            rig.lifecycle
                .flush_window_delivery(intent)
                .await
                .unwrap()
                .is_none()
        );
        assert!(ui.try_recv().is_err());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn delivery_newer_command_supersedes_inflight_matching_result() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        let event = WindowEvent {
            window_intent: intent,
            operation_generation: record.generation(),
            state: WindowState::Changed,
            reason: WindowEventReason::ProfileChanged,
            dom_retained: true,
        };
        rig.lifecycle.apply_sync_window_event(&event);
        let flush = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.flush_window_delivery(intent).await })
        };
        let old = next_control(&mut ui, "markChanged").await;
        // Supersede while the old control is in flight (synthetic enqueue keeps
        // the old record generation valid so its matching result is delivered).
        rig.lifecycle
            .coord
            .lock()
            .unwrap()
            .enqueue(intent.as_uuid(), WindowPhase::Concealed);
        reply(&record, &old, json!({"ok": true, "state": "changed"}));
        let newer = next_control(&mut ui, "conceal").await;
        let scope = newer["args"]["scope"].clone();
        reply(
            &record,
            &newer,
            json!({
                "ok": true, "state": "concealed",
                "purgeScope": scope, "purgeState": "cleared",
            }),
        );
        let outcome = flush.await.unwrap().unwrap();
        assert!(matches!(
            outcome,
            Some(ControlResult::Conceal { ok: true, state, .. }) if state == "concealed"
        ));
        {
            let state = rig.lifecycle.coord.lock().unwrap();
            let entry = state.windows.get(&intent.as_uuid()).unwrap();
            assert_eq!(entry.delivery.desired, None);
            assert_eq!(entry.delivery.delivered, Some(WindowPhase::Concealed));
            assert_eq!(entry.delivery.sequence, 2);
            assert_eq!(entry.delivery.attempts, 0);
        }
        assert!(ui.try_recv().is_err());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn delivery_retries_are_bounded_and_terminal_disposal_clears_pending() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        let event = WindowEvent {
            window_intent: intent,
            operation_generation: record.generation(),
            state: WindowState::Changed,
            reason: WindowEventReason::ProfileChanged,
            dom_retained: true,
        };
        rig.lifecycle.apply_sync_window_event(&event);
        for attempt in 1..=MAX_DELIVERY_ATTEMPTS {
            let flush = {
                let lifecycle = rig.lifecycle.clone();
                tokio::spawn(async move { lifecycle.flush_window_delivery(intent).await })
            };
            let changed = next_control(&mut ui, "markChanged").await;
            reply(&record, &changed, json!({"ok": false, "state": "paused"}));
            let outcome = flush.await.unwrap().unwrap();
            assert!(matches!(
                outcome,
                Some(ControlResult::MarkChanged { ok: false, state }) if state == "paused"
            ));
            assert!(ui.try_recv().is_err());
            let state = rig.lifecycle.coord.lock().unwrap();
            let entry = state.windows.get(&intent.as_uuid()).unwrap();
            assert_eq!(entry.delivery.desired, Some(WindowPhase::Changed));
            assert_eq!(entry.delivery.attempts, attempt);
        }
        assert!(
            rig.lifecycle
                .flush_window_delivery(intent)
                .await
                .unwrap()
                .is_none()
        );
        assert!(ui.try_recv().is_err());
        record.set_phase(WindowPhase::Disposed);
        assert!(
            rig.lifecycle
                .flush_window_delivery(intent)
                .await
                .unwrap()
                .is_none()
        );
        {
            let state = rig.lifecycle.coord.lock().unwrap();
            let entry = state.windows.get(&intent.as_uuid()).unwrap();
            assert_eq!(entry.delivery.desired, None);
            assert_eq!(entry.delivery.attempts, 0);
        }
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn renew_failed_suspend_delivery_never_verifies_or_activates() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        let before_generation = rig
            .owner
            .window_snapshot(intent)
            .unwrap()
            .active
            .unwrap()
            .lease_generation;
        let renew_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.renew(intent).await })
        };
        let first = next_control(&mut ui, "suspend").await;
        reply(&record, &first, json!({"ok": false, "state": "paused"}));
        // renew's failure branch polls pending delivery once; reject that retry too.
        let retry = next_control(&mut ui, "suspend").await;
        reply(&record, &retry, json!({"ok": false, "state": "paused"}));
        let result = renew_task.await.unwrap();
        assert!(
            result.is_err(),
            "failed Suspend must not enter verification: {result:?}"
        );
        assert_eq!(record.phase(), WindowPhase::Paused);
        let snapshot = rig.owner.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        assert!(snapshot.candidate.is_none());
        assert_eq!(snapshot.active.unwrap().lease_generation, before_generation);
        assert!(
            ui.try_recv().is_err(),
            "no verify/activate after failed suspend"
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn renew_exhausted_suspend_delivery_never_verifies_or_activates() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        let before_generation = rig
            .owner
            .window_snapshot(intent)
            .unwrap()
            .active
            .unwrap()
            .lease_generation;
        let event = rig.owner.suspend_window(intent).unwrap();
        rig.lifecycle.apply_sync_window_event(&event);
        for attempt in 1..=MAX_DELIVERY_ATTEMPTS {
            let flush = {
                let lifecycle = rig.lifecycle.clone();
                tokio::spawn(async move { lifecycle.flush_window_delivery(intent).await })
            };
            let suspend = next_control(&mut ui, "suspend").await;
            reply(&record, &suspend, json!({"ok": false, "state": "paused"}));
            let outcome = flush.await.unwrap().unwrap();
            assert!(matches!(
                outcome,
                Some(ControlResult::Suspend { ok: false, state }) if state == "paused"
            ));
            let state = rig.lifecycle.coord.lock().unwrap();
            let entry = state.windows.get(&intent.as_uuid()).unwrap();
            assert_eq!(entry.delivery.desired, Some(WindowPhase::Paused));
            assert_eq!(entry.delivery.attempts, attempt);
        }
        assert_eq!(record.phase(), WindowPhase::Paused);
        assert!(!rig.lifecycle.suspend_delivery_confirmed(intent, &record));
        let renew_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.renew(intent).await })
        };
        if let Ok(Some(script)) = tokio::time::timeout(Duration::from_millis(250), ui.recv()).await
        {
            renew_task.abort();
            let message = delivered(&script);
            panic!("exhausted Suspend emitted unexpected control: {message}");
        }
        let result = tokio::time::timeout(Duration::from_secs(2), renew_task)
            .await
            .expect("renew returns after exhausted suspend")
            .unwrap();
        assert!(
            result.is_err(),
            "exhausted Suspend must not enter verification: {result:?}"
        );
        assert_eq!(record.phase(), WindowPhase::Paused);
        let snapshot = rig.owner.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        assert!(snapshot.candidate.is_none());
        assert_eq!(snapshot.active.unwrap().lease_generation, before_generation);
        assert!(ui.try_recv().is_err());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn renew_confirmed_delivered_paused_idempotently_proceeds_without_resuspend() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, mut ui) = rig.open(action, intent).await;
        let event = rig.owner.suspend_window(intent).unwrap();
        rig.lifecycle.apply_sync_window_event(&event);
        let flush = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.flush_window_delivery(intent).await })
        };
        let suspend = next_control(&mut ui, "suspend").await;
        reply(&record, &suspend, json!({"ok": true, "state": "suspended"}));
        let delivered = flush.await.unwrap().unwrap();
        assert!(matches!(
            delivered,
            Some(ControlResult::Suspend { ok: true, state }) if state == "suspended"
        ));
        assert_eq!(record.phase(), WindowPhase::Paused);
        assert!(rig.lifecycle.suspend_delivery_confirmed(intent, &record));

        let renew_task = {
            let lifecycle = rig.lifecycle.clone();
            tokio::spawn(async move { lifecycle.renew(intent).await })
        };
        // Confirmed Paused delivery at this generation skips duplicate Suspend.
        let verify = next_control(&mut ui, "verifyAdopt").await;
        let snapshot = rig.owner.window_snapshot(intent).unwrap();
        assert_eq!(snapshot.state, WindowState::Paused);
        let candidate = snapshot.candidate.clone().expect("candidate prepared");
        assert_eq!(record.phase(), WindowPhase::Validating);
        assert_eq!(
            verify["args"]["scope"],
            serde_json::to_value(&candidate.purge_scope).unwrap()
        );
        reply(
            &record,
            &verify,
            json!({
                "ok": true, "state": "candidate_verified",
                "revision": candidate.session_revision,
                "purgeScope": candidate.purge_scope,
                "attemptGeneration": candidate.attempt_generation,
            }),
        );
        let commit = next_control(&mut ui, "commitAdopt").await;
        reply(
            &record,
            &commit,
            json!({
                "ok": true, "state": "authorized",
                "revision": candidate.session_revision,
                "purgeScope": candidate.purge_scope,
                "attemptGeneration": candidate.attempt_generation,
            }),
        );
        let outcome = renew_task.await.unwrap().expect("idempotent renewal");
        assert_eq!(outcome.state, WindowState::Active);
        assert_eq!(record.phase(), WindowPhase::Open);
        assert!(ui.try_recv().is_err());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn poll_ignores_stale_queued_suspend_after_newer_candidate_generation() {
        let rig = Rig::new().await;
        let action = rig.fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let (record, _ui) = rig.open(action, intent).await;
        let _stale_suspend = rig.owner.suspend_window(intent).unwrap();
        let lease = rig.fixture.lease_for(action, intent).await;
        let _attempt = rig.owner.prepare_candidate(intent, lease).await.unwrap();
        record.set_phase(WindowPhase::Validating);
        rig.lifecycle.poll_owner_events().await.unwrap();
        assert_eq!(record.phase(), WindowPhase::Validating);
        rig.shutdown().await;
    }
}
