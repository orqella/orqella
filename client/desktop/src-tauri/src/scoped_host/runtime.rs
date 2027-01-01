//! Lazy Desktop AppState runtime manager and production native-window host seam.
//!
//! One `ScopedHostRuntime` owns exactly one private `ScopedHostOwner`,
//! `ScopedHostLifecycle`, listener/profile lock and GTK/wry window host. The
//! runtime is created only by an explicit manager command or a read-only
//! startup preflight that found genuine pending combined Forget work. Clean
//! startup never opens the approval metadata store, probes the keychain,
//! creates a listener or mounts a native window.

#[cfg(test)]
use super::bridge::WindowPhase;
use super::bridge::{BackendFuture, ScopedHostBackend, WindowRecord};
use super::lease::ScopedHostError;
use super::lifecycle::{
    CommandGuard, FocusTarget, FocusTargetState, ForgetLifecycleOutcome, HiddenPurgeExecutor,
    LifecycleError, LifecycleHooks, OpenedWindow, RenewalOutcome, ScopedHostLifecycle,
};
use super::listener::{ListenerError, ScopedHostListener};
use super::owner::{ScopedHostOwner, ScopedHostOwnerEvent};
use super::profile_port::ScopedHostPortGuard;
use crate::approval_coordinator::{
    CommitOutcome, ConnectionKind, CoordinatorError, CoordinatorReconcile, LocalConnectionProbe,
    LocalConnectionSnapshot, WindowIntentId,
};
use crate::scoped_approvals::{
    ApprovalError, ApprovalPersistence, ApprovalState, ApprovalSummary, CredentialVault,
    Destination, ForgetProgress, PurgeScope,
};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

/// Synchronous profile/connection snapshot cell shared by AppState transitions
/// and the scoped owner's coordinator probe. No mutex is ever held across an
/// await. Both counters are monotonic across real transitions.
pub(crate) struct ScopedConnectionCell {
    inner: Mutex<ConnectionCellState>,
}

struct ConnectionCellState {
    snapshot: LocalConnectionSnapshot,
    local_monitor_generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalHealthUpdate {
    Unchanged,
    Lost,
    Recovered,
}

impl ScopedConnectionCell {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(ConnectionCellState {
                snapshot: LocalConnectionSnapshot {
                    profile_generation: 1,
                    connection_epoch: 0,
                    kind: ConnectionKind::Disconnected,
                    machine: None,
                },
                local_monitor_generation: 0,
            }),
        }
    }

    pub(crate) fn snapshot(&self) -> LocalConnectionSnapshot {
        self.inner
            .lock()
            .expect("scoped connection snapshot")
            .snapshot
            .clone()
    }

    pub(crate) fn bump_profile_generation(&self) -> u64 {
        let mut state = self.inner.lock().expect("scoped connection snapshot");
        state.snapshot.profile_generation = state.snapshot.profile_generation.saturating_add(1);
        // An explicit profile transition invalidates any in-flight local
        // health proof under the same short cell lock as the snapshot write.
        state.local_monitor_generation = state.local_monitor_generation.saturating_add(1);
        state.snapshot.profile_generation
    }

    pub(crate) fn publish_local(&self, machine: impl Into<String>) -> LocalConnectionSnapshot {
        let mut state = self.inner.lock().expect("scoped connection snapshot");
        state.local_monitor_generation = state.local_monitor_generation.saturating_add(1);
        state.snapshot.connection_epoch = state.snapshot.connection_epoch.saturating_add(1);
        state.snapshot.kind = ConnectionKind::Local;
        state.snapshot.machine = Some(machine.into());
        state.snapshot.clone()
    }

    pub(crate) fn publish_unavailable(
        &self,
        kind: ConnectionKind,
        machine: Option<String>,
    ) -> LocalConnectionSnapshot {
        assert_ne!(kind, ConnectionKind::Local);
        let mut state = self.inner.lock().expect("scoped connection snapshot");
        state.local_monitor_generation = state.local_monitor_generation.saturating_add(1);
        state.snapshot.connection_epoch = state.snapshot.connection_epoch.saturating_add(1);
        state.snapshot.kind = kind;
        state.snapshot.machine = machine;
        state.snapshot.clone()
    }

    fn invalidate_local_monitor(&self) -> u64 {
        let mut state = self.inner.lock().expect("scoped connection snapshot");
        state.local_monitor_generation = state.local_monitor_generation.saturating_add(1);
        state.local_monitor_generation
    }

    fn begin_local_monitor(&self, expected_machine: &str) -> Option<u64> {
        let mut state = self.inner.lock().expect("scoped connection snapshot");
        if state.snapshot.kind != ConnectionKind::Local
            || state.snapshot.machine.as_deref() != Some(expected_machine)
        {
            return None;
        }
        state.local_monitor_generation = state.local_monitor_generation.saturating_add(1);
        Some(state.local_monitor_generation)
    }

    /// Atomic monitor-version compare and connection publish under the same
    /// short lock. `None` means an explicit transition or stop invalidated this
    /// monitor while the probe was in flight; no state/callback occurs.
    fn apply_local_health_probe(
        &self,
        generation: u64,
        expected_machine: &str,
        verified_matching_identity: bool,
    ) -> Option<LocalHealthUpdate> {
        let mut state = self.inner.lock().expect("scoped connection snapshot");
        if state.local_monitor_generation != generation {
            return None;
        }
        if state.snapshot.kind == ConnectionKind::Local
            && state.snapshot.machine.as_deref() != Some(expected_machine)
        {
            return None;
        }
        let currently_local = state.snapshot.kind == ConnectionKind::Local
            && state.snapshot.machine.as_deref() == Some(expected_machine);
        if verified_matching_identity {
            if currently_local {
                return Some(LocalHealthUpdate::Unchanged);
            }
            state.snapshot.connection_epoch = state.snapshot.connection_epoch.saturating_add(1);
            state.snapshot.kind = ConnectionKind::Local;
            state.snapshot.machine = Some(expected_machine.to_owned());
            Some(LocalHealthUpdate::Recovered)
        } else if currently_local {
            state.snapshot.connection_epoch = state.snapshot.connection_epoch.saturating_add(1);
            state.snapshot.kind = ConnectionKind::Disconnected;
            state.snapshot.machine = None;
            Some(LocalHealthUpdate::Lost)
        } else {
            Some(LocalHealthUpdate::Unchanged)
        }
    }
}

impl Default for ScopedConnectionCell {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ScopedHostRuntimeError {
    UnsupportedRemote,
    Unavailable,
    InvalidInput,
    InvalidState,
    NotRemembered,
    Ambiguous,
    VaultUnavailable,
    CleanupPending,
    PendingForget {
        local_purge_complete: bool,
        hub_revoke_complete: bool,
    },
    StorageUnavailable,
    StorageCorrupt,
    ReviewExpired,
    ReviewChanged,
    UncertainCommit,
    NotPendingReview,
    ConnectionChanged,
    IdentityMismatch,
    Denied,
    NotFound,
    HiddenPurgeUnavailable,
    WindowHostUnavailable,
    ProfilePortUnavailable,
    ListenerUnavailable,
}

impl ScopedHostRuntimeError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedRemote => "unsupported_remote",
            Self::Unavailable => "unavailable",
            Self::InvalidInput => "invalid_input",
            Self::InvalidState => "invalid_state",
            Self::NotRemembered => "not_remembered",
            Self::Ambiguous => "ambiguous",
            Self::VaultUnavailable => "keychain_unavailable",
            Self::CleanupPending => "cleanup_pending",
            Self::PendingForget { .. } => "forget_pending",
            Self::StorageUnavailable => "storage_unavailable",
            Self::StorageCorrupt => "storage_corrupt",
            Self::ReviewExpired => "review_expired",
            Self::ReviewChanged => "review_changed",
            Self::UncertainCommit => "uncertain_commit",
            Self::NotPendingReview => "not_pending_review",
            Self::ConnectionChanged => "connection_changed",
            Self::IdentityMismatch => "identity_mismatch",
            Self::Denied => "denied",
            Self::NotFound => "not_found",
            Self::HiddenPurgeUnavailable => "hidden_purge_unavailable",
            Self::WindowHostUnavailable => "window_unavailable",
            Self::ProfilePortUnavailable => "profile_unavailable",
            Self::ListenerUnavailable => "unavailable",
        }
    }

    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::UnsupportedRemote => {
                "Remembered local module access is unavailable on a remote hub."
            }
            Self::Unavailable => "Remembered module access is temporarily unavailable.",
            Self::InvalidInput => "The remembered module request is invalid.",
            Self::InvalidState => "The remembered module is not in a usable state.",
            Self::NotRemembered => "This module is not remembered on this device.",
            Self::Ambiguous => {
                "More than one remembered approval matches this module; choose one explicitly."
            }
            Self::VaultUnavailable => {
                "The system keychain is locked or unavailable. Unlock it and try again; nothing was saved."
            }
            Self::CleanupPending => {
                "Saved-access cleanup is pending; retry after unlocking or repairing the keychain."
            }
            Self::PendingForget { .. } => {
                "Forget is pending; local purge or hub revocation has not completed."
            }
            Self::StorageUnavailable => "Saved remembered access is unavailable.",
            Self::StorageCorrupt => "Saved remembered access is damaged and was not modified.",
            Self::ReviewExpired => "The permission review expired; start a new review.",
            Self::ReviewChanged => {
                "The remembered app binding changed; reopen or review it explicitly."
            }
            Self::UncertainCommit => {
                "The approval commit was unconfirmed; reconcile its status before retrying."
            }
            Self::NotPendingReview => "There is no unconfirmed review to cancel.",
            Self::ConnectionChanged => "The local connection or profile changed.",
            Self::IdentityMismatch => {
                "The local service identity does not match the remembered approval."
            }
            Self::Denied => "The local hub denied the request.",
            Self::NotFound => "The remembered approval was not found.",
            Self::HiddenPurgeUnavailable => {
                "Local draft cleanup is pending because the hidden purge did not complete."
            }
            Self::WindowHostUnavailable => "The native app window could not be opened.",
            Self::ProfilePortUnavailable => "The private app-window profile is unavailable.",
            Self::ListenerUnavailable => "The private app-window listener could not start.",
        }
    }
}

impl fmt::Display for ScopedHostRuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ScopedHostRuntimeError {}

fn map_approval_error(error: ApprovalError) -> ScopedHostRuntimeError {
    match error {
        ApprovalError::VaultUnavailable => ScopedHostRuntimeError::VaultUnavailable,
        ApprovalError::CleanupPending => ScopedHostRuntimeError::CleanupPending,
        ApprovalError::StorageCorrupt => ScopedHostRuntimeError::StorageCorrupt,
        ApprovalError::StorageUnavailable | ApprovalError::AlreadyOpen | ApprovalError::Full => {
            ScopedHostRuntimeError::StorageUnavailable
        }
        ApprovalError::NotFound => ScopedHostRuntimeError::NotFound,
        ApprovalError::Forgotten | ApprovalError::ForgottenLocalOnly | ApprovalError::Retired => {
            ScopedHostRuntimeError::NotRemembered
        }
        ApprovalError::Invalid(_) => ScopedHostRuntimeError::InvalidInput,
        ApprovalError::Changed | ApprovalError::Stale => ScopedHostRuntimeError::ReviewChanged,
        ApprovalError::NotConfirmed => ScopedHostRuntimeError::NotRemembered,
    }
}

pub(crate) fn map_coordinator_error(error: CoordinatorError) -> ScopedHostRuntimeError {
    match error {
        CoordinatorError::Store(error) => map_approval_error(error),
        CoordinatorError::InvalidInput(_) => ScopedHostRuntimeError::InvalidInput,
        CoordinatorError::Unsupported | CoordinatorError::UnsupportedRemote => {
            ScopedHostRuntimeError::UnsupportedRemote
        }
        CoordinatorError::LocalUnavailable | CoordinatorError::HomeSessionInvalid => {
            ScopedHostRuntimeError::Unavailable
        }
        CoordinatorError::ConnectionChanged => ScopedHostRuntimeError::ConnectionChanged,
        CoordinatorError::IdentityMismatch => ScopedHostRuntimeError::IdentityMismatch,
        CoordinatorError::Denied => ScopedHostRuntimeError::Denied,
        CoordinatorError::Changed => ScopedHostRuntimeError::ReviewChanged,
        CoordinatorError::ReviewExpired => ScopedHostRuntimeError::ReviewExpired,
        CoordinatorError::NoPendingReview => ScopedHostRuntimeError::NotPendingReview,
        CoordinatorError::ReviewAlreadyCommitted => ScopedHostRuntimeError::UncertainCommit,
        CoordinatorError::NotRemembered => ScopedHostRuntimeError::NotRemembered,
        CoordinatorError::NotFound => ScopedHostRuntimeError::NotFound,
        CoordinatorError::BadRequest
        | CoordinatorError::RedirectBlocked
        | CoordinatorError::ResponseTooLarge
        | CoordinatorError::InvalidResponse
        | CoordinatorError::GrantExpired
        | CoordinatorError::GrantConsumed
        | CoordinatorError::GrantWindowMismatch => ScopedHostRuntimeError::Unavailable,
    }
}

fn map_lifecycle_error(error: LifecycleError) -> ScopedHostRuntimeError {
    match error {
        LifecycleError::Coordinator(error) => map_coordinator_error(error),
        LifecycleError::Host(error) => match error {
            ScopedHostError::Authority(error) => map_coordinator_error(error),
            ScopedHostError::ProfileChanged | ScopedHostError::BindingChanged => {
                ScopedHostRuntimeError::ReviewChanged
            }
            ScopedHostError::WindowClosed => ScopedHostRuntimeError::NotRemembered,
            _ => ScopedHostRuntimeError::Unavailable,
        },
        LifecycleError::Bridge(_) => ScopedHostRuntimeError::WindowHostUnavailable,
        LifecycleError::InvalidState(_) => ScopedHostRuntimeError::InvalidState,
        LifecycleError::HiddenPurge(_) => ScopedHostRuntimeError::HiddenPurgeUnavailable,
    }
}

/// Single-flight lazy runtime slot. A failure (including preflight corruption)
/// is cached so later commands never partially initialize a second store.
pub(crate) struct ScopedHostSlot<T> {
    init: AsyncMutex<SlotState<T>>,
}

enum SlotState<T> {
    Uninitialized,
    Ready(T),
    Failed(ScopedHostRuntimeError),
}

impl<T: Clone> ScopedHostSlot<T> {
    pub(crate) fn new() -> Self {
        Self {
            init: AsyncMutex::new(SlotState::Uninitialized),
        }
    }

    pub(crate) async fn ensure<F, Fut>(&self, init: F) -> Result<T, ScopedHostRuntimeError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, ScopedHostRuntimeError>>,
    {
        let mut state = self.init.lock().await;
        match &*state {
            SlotState::Ready(value) => return Ok(value.clone()),
            SlotState::Failed(error) => return Err(error.clone()),
            SlotState::Uninitialized => {}
        }
        match init().await {
            Ok(value) => {
                *state = SlotState::Ready(value.clone());
                Ok(value)
            }
            Err(error) => {
                *state = SlotState::Failed(error.clone());
                Err(error)
            }
        }
    }

    /// Run a read-only pending preflight under the same initialization lock.
    /// Clean false leaves the slot uninitialized; pending true initializes once;
    /// preflight error is cached fail-closed.
    pub(crate) async fn preflight_or_leave_lazy<F, Fut>(
        &self,
        preflight: impl FnOnce() -> Result<bool, ScopedHostRuntimeError>,
        init: F,
    ) -> Result<bool, ScopedHostRuntimeError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, ScopedHostRuntimeError>>,
    {
        let mut state = self.init.lock().await;
        match &*state {
            SlotState::Ready(_) => return Ok(true),
            SlotState::Failed(error) => return Err(error.clone()),
            SlotState::Uninitialized => {}
        }
        match preflight() {
            Ok(false) => Ok(false),
            Ok(true) => match init().await {
                Ok(value) => {
                    *state = SlotState::Ready(value);
                    Ok(true)
                }
                Err(error) => {
                    *state = SlotState::Failed(error.clone());
                    Err(error)
                }
            },
            Err(error) => {
                *state = SlotState::Failed(error.clone());
                Err(error)
            }
        }
    }

    pub(crate) async fn ready(&self) -> Option<T> {
        match &*self.init.lock().await {
            SlotState::Ready(value) => Some(value.clone()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) async fn is_initialized(&self) -> bool {
        matches!(&*self.init.lock().await, SlotState::Ready(_))
    }
}

impl<T: Clone> Default for ScopedHostSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Startup read-only metadata preflight for genuine pending combined Forget
/// work. Never creates the metadata/lock file or reads the keychain.
pub(crate) fn preflight_pending_forgets(config_dir: &Path) -> Result<bool, ScopedHostRuntimeError> {
    crate::scoped_approvals::preflight_pending_forgets(config_dir).map_err(map_approval_error)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RememberedModulePhase {
    Preparing,
    Unconfirmed,
    Uncertain,
    Remembered,
    PendingForget,
    PendingForgetCommit,
    PendingForgetRevoke,
    LocalOnly,
    Forgotten,
}

impl RememberedModulePhase {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Preparing => "preparing",
            Self::Unconfirmed => "unconfirmed",
            Self::Uncertain => "uncertain",
            Self::Remembered => "remembered",
            Self::PendingForget => "pending-forget",
            Self::PendingForgetCommit => "pending-forget-commit",
            Self::PendingForgetRevoke => "pending-forget-revoke",
            Self::LocalOnly => "local-only",
            Self::Forgotten => "forgotten",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RememberedModuleSummary {
    pub(crate) action: Uuid,
    pub(crate) module: String,
    pub(crate) label: String,
    pub(crate) phase: RememberedModulePhase,
    pub(crate) local_purge_complete: bool,
    pub(crate) hub_revoke_complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RememberedReview {
    pub(crate) action: Uuid,
    pub(crate) module: String,
    pub(crate) resource_name: String,
    pub(crate) permissions: Vec<String>,
    pub(crate) expires_in_secs: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RememberedConfirmPhase {
    Remembered,
    PendingForget,
    Uncertain,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RememberedConfirm {
    pub(crate) action: Uuid,
    pub(crate) phase: RememberedConfirmPhase,
    pub(crate) forget: Option<RememberedForgetState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RememberedReconcilePhase {
    Remembered,
    NotRemembered,
    Revoked,
    Pending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RememberedReconcile {
    pub(crate) action: Uuid,
    pub(crate) phase: RememberedReconcilePhase,
    pub(crate) forget: Option<RememberedForgetState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RememberedForgetPhase {
    Pending,
    Forgotten,
    LocalOnly,
}

impl RememberedForgetPhase {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Forgotten => "forgotten",
            Self::LocalOnly => "local-only",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RememberedForgetState {
    pub(crate) action: Uuid,
    pub(crate) phase: RememberedForgetPhase,
    pub(crate) local_purge_complete: bool,
    pub(crate) hub_revoke_complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RememberedOpenRequest {
    pub(crate) action: Option<Uuid>,
    pub(crate) module: String,
    pub(crate) duplicate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RememberedOpenState {
    Focused,
    Opened,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RememberedOpenOutcome {
    pub(crate) state: RememberedOpenState,
    pub(crate) action: Uuid,
    pub(crate) intent: WindowIntentId,
}

/// Native window factory/host seam. Production uses GTK-main-thread-confined
/// handles; tests inject a deterministic fake covering ordering/failure.
pub(crate) type WindowClosedCallback =
    Arc<dyn Fn(WindowIntentId, Arc<WindowRecord>) + Send + Sync + 'static>;
pub(crate) type WindowReopenCallback = Arc<dyn Fn(WindowIntentId) + Send + Sync + 'static>;

pub(crate) struct NativeWindowOpenRequest {
    pub(crate) intent: WindowIntentId,
    pub(crate) record: Arc<WindowRecord>,
    pub(crate) trusted_origin: String,
    pub(crate) webkit_dir: PathBuf,
    pub(crate) on_closed: WindowClosedCallback,
    pub(crate) on_reopen: WindowReopenCallback,
}

pub(crate) trait NativeWindowHost: Send + Sync + 'static {
    fn open<'a>(
        &'a self,
        request: NativeWindowOpenRequest,
    ) -> BackendFuture<'a, Result<(), String>>;
    fn present<'a>(&'a self, intent: WindowIntentId) -> BackendFuture<'a, Result<bool, String>>;
    fn close<'a>(&'a self, intent: WindowIntentId) -> BackendFuture<'a, Result<(), String>>;
    fn close_scheduled(&self, intent: WindowIntentId);
    fn close_all<'a>(&'a self) -> BackendFuture<'a, Result<(), String>>;
}

/// Bounded verified local-daemon identity probe used by the runtime-owned local
/// health monitor. Implementations must contact the real local daemon and
/// return its verified machine/installation, or fail closed.
pub(crate) trait LocalHealthProbe: Send + Sync + 'static {
    fn verify<'a>(&'a self) -> BackendFuture<'a, Result<(String, Uuid), String>>;
}

pub(crate) type RuntimeCommandGuard = CommandGuard;

async fn command_guard_allows(
    guard: Option<&RuntimeCommandGuard>,
) -> Result<(), ScopedHostRuntimeError> {
    if let Some(guard) = guard
        && !guard().await
    {
        return Err(ScopedHostRuntimeError::ConnectionChanged);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod gtk_window_host {
    use super::super::window::{CloseHook, ReopenHook, ScopedHostWindow};
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    type MainThreadJob = Box<dyn FnOnce() + Send + 'static>;
    type MainThreadRunner =
        Arc<dyn Fn(MainThreadJob) -> Result<(), String> + Send + Sync + 'static>;
    type ExtraInitScriptFactory = Arc<dyn Fn(&str) -> String + Send + Sync + 'static>;

    #[derive(Clone)]
    pub(crate) enum MainThreadDispatcher {
        App(tauri::AppHandle),
        #[cfg(test)]
        Custom(MainThreadRunner),
    }

    impl MainThreadDispatcher {
        pub(crate) fn app(app: tauri::AppHandle) -> Self {
            Self::App(app)
        }

        #[cfg(test)]
        pub(crate) fn custom(
            run: impl Fn(Box<dyn FnOnce() + Send + 'static>) -> Result<(), String>
            + Send
            + Sync
            + 'static,
        ) -> Self {
            Self::Custom(Arc::new(run))
        }

        fn run(&self, job: impl FnOnce() + Send + 'static) -> Result<(), String> {
            match self {
                Self::App(app) => app
                    .run_on_main_thread(job)
                    .map_err(|error| error.to_string()),
                #[cfg(test)]
                Self::Custom(run) => run(Box::new(job)),
            }
        }
    }

    thread_local! {
        static GTK_HOST_WINDOWS: RefCell<
            HashMap<Uuid, HashMap<WindowIntentId, Rc<ScopedHostWindow>>>,
        > = RefCell::new(HashMap::new());
    }

    pub(crate) struct GtkNativeWindowHost {
        dispatcher: MainThreadDispatcher,
        key: Uuid,
        #[cfg(test)]
        extra_init_script: Option<ExtraInitScriptFactory>,
    }

    impl GtkNativeWindowHost {
        pub(crate) fn new(app: tauri::AppHandle) -> Self {
            Self {
                dispatcher: MainThreadDispatcher::app(app),
                key: Uuid::new_v4(),
                #[cfg(test)]
                extra_init_script: None,
            }
        }

        #[cfg(test)]
        pub(crate) fn for_test(
            dispatcher: MainThreadDispatcher,
            extra_init_script: Option<ExtraInitScriptFactory>,
        ) -> Self {
            Self {
                dispatcher,
                key: Uuid::new_v4(),
                extra_init_script,
            }
        }

        fn remove_window_on_main_thread(key: Uuid, intent: WindowIntentId) {
            let window = GTK_HOST_WINDOWS.with(|slots| {
                slots
                    .borrow_mut()
                    .get_mut(&key)
                    .and_then(|windows| windows.remove(&intent))
            });
            if let Some(window) = window {
                window.close();
            }
        }

        fn close_all_on_main_thread(key: Uuid) {
            let windows = GTK_HOST_WINDOWS.with(|slots| {
                slots
                    .borrow_mut()
                    .remove(&key)
                    .map(|windows| windows.into_values().collect::<Vec<_>>())
                    .unwrap_or_default()
            });
            for window in windows {
                window.close();
            }
        }
    }

    impl NativeWindowHost for GtkNativeWindowHost {
        fn open<'a>(
            &'a self,
            request: NativeWindowOpenRequest,
        ) -> BackendFuture<'a, Result<(), String>> {
            let dispatcher = self.dispatcher.clone();
            let host_key = self.key;
            #[cfg(test)]
            let extra_factory = self.extra_init_script.clone();
            Box::pin(async move {
                let (tx, rx) = tokio::sync::oneshot::channel();
                let trusted_origin = request.trusted_origin.clone();
                #[cfg(test)]
                let extra_init_script = extra_factory.as_ref().map(|make| make(&trusted_origin));
                #[cfg(not(test))]
                let extra_init_script = None;
                let _ = &trusted_origin;
                dispatcher
                    .run(move || {
                        let result = (|| -> Result<(), String> {
                            if GTK_HOST_WINDOWS.with(|slots| {
                                slots
                                    .borrow()
                                    .get(&host_key)
                                    .is_some_and(|windows| windows.contains_key(&request.intent))
                            }) {
                                return Err("native scoped window already open".to_owned());
                            }
                            let intent = request.intent;
                            let record_for_close = request.record.clone();
                            let on_closed_request = request.on_closed.clone();
                            let close_hook: CloseHook = Arc::new(move || {
                                let removed = GTK_HOST_WINDOWS.with(|slots| {
                                    slots
                                        .borrow_mut()
                                        .get_mut(&host_key)
                                        .and_then(|windows| windows.remove(&intent))
                                });
                                drop(removed);
                                on_closed_request(intent, record_for_close.clone());
                            });
                            let reopen_cb = request.on_reopen.clone();
                            let on_reopen: ReopenHook = Arc::new(move || reopen_cb(intent));
                            let window = ScopedHostWindow::build(
                                request.record,
                                request.trusted_origin,
                                request.webkit_dir,
                                close_hook,
                                extra_init_script,
                                Some(on_reopen),
                            )
                            .map_err(|error| error.to_string())?;
                            GTK_HOST_WINDOWS.with(|slots| {
                                slots
                                    .borrow_mut()
                                    .entry(host_key)
                                    .or_default()
                                    .insert(intent, Rc::new(window));
                            });
                            Ok(())
                        })();
                        let _ = tx.send(result);
                    })
                    .map_err(|error| format!("schedule native window build: {error}"))?;
                rx.await
                    .map_err(|_| "native window build main-thread job dropped".to_owned())?
            })
        }

        fn present<'a>(
            &'a self,
            intent: WindowIntentId,
        ) -> BackendFuture<'a, Result<bool, String>> {
            let dispatcher = self.dispatcher.clone();
            let host_key = self.key;
            Box::pin(async move {
                let (tx, rx) = tokio::sync::oneshot::channel();
                dispatcher
                    .run(move || {
                        let (presented, removed) = GTK_HOST_WINDOWS.with(|slots| {
                            let mut slots = slots.borrow_mut();
                            let Some(windows) = slots.get_mut(&host_key) else {
                                return (false, None);
                            };
                            let Some(window) = windows.get(&intent).cloned() else {
                                return (false, None);
                            };
                            if window.is_closed() {
                                return (false, windows.remove(&intent));
                            }
                            if window.present() {
                                (true, None)
                            } else {
                                // Phase-fenced handles are retained for their
                                // lifecycle conceal/close path; only closed
                                // handles are pruned. Drop the last reference
                                // outside the RefCell borrow below.
                                (false, None)
                            }
                        });
                        drop(removed);
                        let _ = tx.send(presented);
                    })
                    .map_err(|error| format!("schedule native window present: {error}"))?;
                rx.await
                    .map_err(|_| "native window present main-thread job dropped".to_owned())
            })
        }

        fn close<'a>(&'a self, intent: WindowIntentId) -> BackendFuture<'a, Result<(), String>> {
            let dispatcher = self.dispatcher.clone();
            let host_key = self.key;
            Box::pin(async move {
                let (tx, rx) = tokio::sync::oneshot::channel();
                dispatcher
                    .run(move || {
                        Self::remove_window_on_main_thread(host_key, intent);
                        let _ = tx.send(());
                    })
                    .map_err(|error| format!("schedule native window close: {error}"))?;
                rx.await
                    .map_err(|_| "native window close main-thread job dropped".to_owned())
            })
        }

        fn close_scheduled(&self, intent: WindowIntentId) {
            let dispatcher = self.dispatcher.clone();
            let host_key = self.key;
            let _ = dispatcher.run(move || {
                Self::remove_window_on_main_thread(host_key, intent);
            });
        }

        fn close_all<'a>(&'a self) -> BackendFuture<'a, Result<(), String>> {
            let dispatcher = self.dispatcher.clone();
            let host_key = self.key;
            Box::pin(async move {
                let (tx, rx) = tokio::sync::oneshot::channel();
                dispatcher
                    .run(move || {
                        Self::close_all_on_main_thread(host_key);
                        let _ = tx.send(());
                    })
                    .map_err(|error| format!("schedule native window close-all: {error}"))?;
                rx.await
                    .map_err(|_| "native window close-all main-thread job dropped".to_owned())
            })
        }
    }

    impl Drop for GtkNativeWindowHost {
        fn drop(&mut self) {
            let dispatcher = self.dispatcher.clone();
            let host_key = self.key;
            let _ = dispatcher.run(move || {
                Self::close_all_on_main_thread(host_key);
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn gtk_test_window_handle(intent: WindowIntentId) -> Option<Rc<ScopedHostWindow>> {
        GTK_HOST_WINDOWS.with(|slots| {
            slots
                .borrow()
                .values()
                .find_map(|windows| windows.get(&intent).cloned())
        })
    }

    pub(crate) type ProductionNativeWindowHost = GtkNativeWindowHost;

    pub(crate) struct ProductionHiddenPurgeExecutor {
        dispatcher: MainThreadDispatcher,
    }

    impl ProductionHiddenPurgeExecutor {
        pub(crate) fn new(app: tauri::AppHandle) -> Self {
            Self {
                dispatcher: MainThreadDispatcher::app(app),
            }
        }

        #[cfg(test)]
        pub(crate) fn with_dispatcher(dispatcher: MainThreadDispatcher) -> Self {
            Self { dispatcher }
        }
    }

    impl HiddenPurgeExecutor for ProductionHiddenPurgeExecutor {
        fn purge_scope<'a>(
            &'a self,
            scope: PurgeScope,
            trusted_origin: &'a str,
            webkit_dir: &'a Path,
        ) -> BackendFuture<'a, Result<PurgeScope, String>> {
            let dispatcher = self.dispatcher.clone();
            let trusted = trusted_origin.to_owned();
            let dir = webkit_dir.to_path_buf();
            Box::pin(async move {
                let (tx, rx) = tokio::sync::oneshot::channel();
                dispatcher
                    .run(move || {
                        let result = (|| -> Result<PurgeScope, String> {
                            let host = super::super::window::PurgeHostWindow::build(&trusted, &dir)
                                .map_err(|error| error.to_string())?;
                            let result = host.purge_scope(&scope);
                            host.close();
                            result.map(|()| scope)
                        })();
                        let _ = tx.send(result);
                    })
                    .map_err(|error| format!("schedule hidden purge: {error}"))?;
                rx.await
                    .map_err(|_| "hidden purge main-thread job dropped".to_owned())?
            })
        }
    }
}

#[cfg(target_os = "linux")]
#[allow(unused_imports)]
pub(crate) use gtk_window_host::{
    GtkNativeWindowHost, MainThreadDispatcher, ProductionHiddenPurgeExecutor,
};
#[cfg(target_os = "linux")]
pub(crate) type ProductionNativeWindowHost = GtkNativeWindowHost;
#[cfg(all(test, target_os = "linux"))]
#[allow(unused_imports)]
pub(crate) use gtk_window_host::gtk_test_window_handle;

#[cfg(not(target_os = "linux"))]
pub(crate) struct ProductionNativeWindowHost;

#[cfg(not(target_os = "linux"))]
impl NativeWindowHost for ProductionNativeWindowHost {
    fn open<'a>(
        &'a self,
        _request: NativeWindowOpenRequest,
    ) -> BackendFuture<'a, Result<(), String>> {
        Box::pin(async { Err("native scoped windows are unavailable on this platform".to_owned()) })
    }

    fn present<'a>(&'a self, _intent: WindowIntentId) -> BackendFuture<'a, Result<bool, String>> {
        Box::pin(async { Ok(false) })
    }

    fn close<'a>(&'a self, _intent: WindowIntentId) -> BackendFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn close_scheduled(&self, _intent: WindowIntentId) {}

    fn close_all<'a>(&'a self) -> BackendFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn production_native_window_host(
    app: &tauri::AppHandle,
) -> Arc<ProductionNativeWindowHost> {
    Arc::new(GtkNativeWindowHost::new(app.clone()))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn production_native_window_host(
    _app: &tauri::AppHandle,
) -> Arc<ProductionNativeWindowHost> {
    Arc::new(ProductionNativeWindowHost)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn production_hidden_purge(_app: &tauri::AppHandle) -> Arc<dyn HiddenPurgeExecutor> {
    Arc::new(super::lifecycle::UnavailableHiddenPurge)
}

#[cfg(target_os = "linux")]
pub(crate) fn production_hidden_purge(app: &tauri::AppHandle) -> Arc<dyn HiddenPurgeExecutor> {
    Arc::new(ProductionHiddenPurgeExecutor::new(app.clone()))
}

/// Production runtime type stored lazily in Desktop `AppState`.
pub(crate) type ProductionScopedHostRuntime = ScopedHostRuntime<
    crate::scoped_approvals::FilePersistence,
    crate::scoped_approvals::KeyringVault,
    crate::approval_coordinator::DesktopLocalConnection,
    ProductionNativeWindowHost,
>;

struct OpeningReservation<'a> {
    hosts: &'a Mutex<HashSet<WindowIntentId>>,
    intent: WindowIntentId,
}

impl<'a> OpeningReservation<'a> {
    fn new(hosts: &'a Mutex<HashSet<WindowIntentId>>, intent: WindowIntentId) -> Self {
        hosts.lock().expect("host opening set").insert(intent);
        Self { hosts, intent }
    }
}

impl Drop for OpeningReservation<'_> {
    fn drop(&mut self) {
        self.hosts
            .lock()
            .expect("host opening set")
            .remove(&self.intent);
    }
}

struct PendingOpenedCleanup<'a> {
    lifecycle: &'a ScopedHostLifecycle,
    record: Arc<WindowRecord>,
    armed: bool,
}

impl<'a> PendingOpenedCleanup<'a> {
    fn new(lifecycle: &'a ScopedHostLifecycle, record: Arc<WindowRecord>) -> Self {
        Self {
            lifecycle,
            record,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingOpenedCleanup<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.lifecycle.handle_window_closed(&self.record);
        }
    }
}

struct PendingReviewCleanup<'a, P, V, C>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
{
    owner: &'a ScopedHostOwner<P, V, C>,
    action: Uuid,
    armed: bool,
}

impl<'a, P, V, C> PendingReviewCleanup<'a, P, V, C>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
{
    fn new(owner: &'a ScopedHostOwner<P, V, C>, action: Uuid) -> Self {
        Self {
            owner,
            action,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl<P, V, C> Drop for PendingReviewCleanup<'_, P, V, C>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
{
    fn drop(&mut self) {
        if self.armed {
            self.owner.discard_unconfirmed_review(self.action);
        }
    }
}

#[derive(Default)]
struct RuntimeTaskState {
    local_monitor: Option<tokio::task::JoinHandle<()>>,
    connection_retry: Option<tokio::task::JoinHandle<()>>,
    shutting_down: bool,
}

#[cfg(test)]
type HealthPublicationGate = (
    Option<tokio::sync::oneshot::Sender<()>>,
    Option<tokio::sync::oneshot::Receiver<()>>,
);

pub(crate) struct ScopedHostRuntime<P, V, C, H>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
    H: NativeWindowHost,
{
    owner: Arc<ScopedHostOwner<P, V, C>>,
    lifecycle: Arc<ScopedHostLifecycle>,
    window_host: Arc<H>,
    connection: Arc<ScopedConnectionCell>,
    webkit_dir: PathBuf,
    recent: Mutex<Vec<WindowIntentId>>,
    action_locks: Mutex<HashMap<Uuid, Arc<AsyncMutex<()>>>>,
    opening_hosts: Mutex<HashSet<WindowIntentId>>,
    startup_outcomes: Vec<ForgetLifecycleOutcome>,
    tasks: Mutex<RuntimeTaskState>,
    #[cfg(test)]
    local_health_publication_gate: Mutex<Option<HealthPublicationGate>>,
}

impl<P, V, C, H> ScopedHostRuntime<P, V, C, H>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
    H: NativeWindowHost,
{
    pub(crate) async fn start(
        owner: Arc<ScopedHostOwner<P, V, C>>,
        guard: ScopedHostPortGuard,
        webkit_dir: PathBuf,
        connection: Arc<ScopedConnectionCell>,
        hooks: LifecycleHooks,
        hidden_purge: Arc<dyn HiddenPurgeExecutor>,
        window_host: Arc<H>,
    ) -> Result<Self, ScopedHostRuntimeError> {
        let backend: Arc<dyn ScopedHostBackend> = owner.clone();
        let listener =
            ScopedHostListener::start(guard, backend.clone(), super::bridge::WindowTable::new())
                .await
                .map_err(|error| match error {
                    ListenerError::ProfilePort(_) => ScopedHostRuntimeError::ProfilePortUnavailable,
                    ListenerError::Bind(_) => ScopedHostRuntimeError::ListenerUnavailable,
                })?;
        let close_host = window_host.clone();
        let hooks = hooks.with_window_closed(move |intent| close_host.close_scheduled(intent));
        let lifecycle = Arc::new(ScopedHostLifecycle::new(
            listener,
            backend,
            hooks,
            hidden_purge,
        ));
        let startup_outcomes = lifecycle
            .reconcile_pending_forgets_on_startup()
            .await
            .map_err(map_lifecycle_error)?;
        lifecycle.start_background().map_err(map_lifecycle_error)?;
        Ok(Self {
            owner,
            lifecycle,
            window_host,
            connection,
            webkit_dir,
            recent: Mutex::new(Vec::new()),
            action_locks: Mutex::new(HashMap::new()),
            opening_hosts: Mutex::new(HashSet::new()),
            startup_outcomes,
            tasks: Mutex::new(RuntimeTaskState::default()),
            #[cfg(test)]
            local_health_publication_gate: Mutex::new(None),
        })
    }

    pub(crate) fn owner(&self) -> Arc<ScopedHostOwner<P, V, C>> {
        self.owner.clone()
    }

    pub(crate) fn lifecycle(&self) -> Arc<ScopedHostLifecycle> {
        self.lifecycle.clone()
    }

    pub(crate) fn trusted_origin(&self) -> &str {
        self.lifecycle.trusted_origin()
    }

    pub(crate) fn port(&self) -> u16 {
        self.lifecycle.port()
    }

    pub(crate) fn startup_cleanup_outcomes(&self) -> &[ForgetLifecycleOutcome] {
        &self.startup_outcomes
    }

    fn action_lock(&self, action: Uuid) -> Arc<AsyncMutex<()>> {
        self.action_locks
            .lock()
            .expect("scoped runtime action locks")
            .entry(action)
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    /// Bounded verified local-daemon health monitoring owned by this active
    /// runtime. Replaces any prior probe; stops on shutdown/drop or explicit
    /// connection/profile transition. Not a busy poll: sleeps `interval`
    /// between real identity checks. The probe result is applied only through
    /// an atomic cell generation check and publish under the cell's short lock.
    pub(crate) fn start_local_health_monitor(
        self: &Arc<Self>,
        expected_machine: String,
        expected_installation: Uuid,
        probe: Arc<dyn LocalHealthProbe>,
        interval: Duration,
    ) {
        self.stop_local_health_monitor();
        let Some(generation) = self.connection.begin_local_monitor(&expected_machine) else {
            return;
        };
        let weak = Arc::downgrade(self);
        let connection = self.connection.clone();
        let mut tasks = self.tasks.lock().expect("runtime tasks");
        if tasks.shutting_down {
            drop(tasks);
            self.connection.invalidate_local_monitor();
            return;
        }
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let verified = probe.verify().await;
                let verified_matching_identity = matches!(
                    &verified,
                    Ok((machine, installation))
                        if machine == &expected_machine && *installation == expected_installation
                );
                let Some(runtime) = weak.upgrade() else {
                    break;
                };
                #[cfg(test)]
                {
                    let gate = runtime
                        .local_health_publication_gate
                        .lock()
                        .expect("local health publication gate")
                        .take();
                    if let Some((entered, release)) = gate {
                        if let Some(entered) = entered {
                            let _ = entered.send(());
                        }
                        if let Some(release) = release {
                            let _ = release.await;
                        }
                    }
                }
                match connection.apply_local_health_probe(
                    generation,
                    &expected_machine,
                    verified_matching_identity,
                ) {
                    Some(LocalHealthUpdate::Unchanged) => {}
                    Some(LocalHealthUpdate::Lost) => runtime.connection_changed(),
                    Some(LocalHealthUpdate::Recovered) => {
                        runtime.sync_connection_fence();
                        runtime.schedule_connection_retry();
                    }
                    None => break,
                }
            }
        });
        tasks.local_monitor = Some(task);
    }

    pub(crate) fn stop_local_health_monitor(&self) {
        self.connection.invalidate_local_monitor();
        let task = self
            .tasks
            .lock()
            .expect("runtime tasks")
            .local_monitor
            .take();
        if let Some(task) = task {
            task.abort();
        }
    }

    #[cfg(test)]
    fn hold_next_health_publication(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self
            .local_health_publication_gate
            .lock()
            .expect("local health publication gate") = Some((Some(entered_tx), Some(release_rx)));
        (entered_rx, release_tx)
    }

    #[cfg(test)]
    fn local_monitor_finished(&self) -> bool {
        self.tasks
            .lock()
            .expect("runtime tasks")
            .local_monitor
            .as_ref()
            .is_none_or(|task| task.is_finished())
    }

    #[cfg(test)]
    fn has_connection_retry_task(&self) -> bool {
        self.tasks
            .lock()
            .expect("runtime tasks")
            .connection_retry
            .is_some()
    }

    /// Single-flight recovery retry with weak runtime capture. The owning
    /// join handle is tracked so shutdown aborts/awaits it instead of waiting
    /// on a held hub request or leaving a late local purge/ack task behind.
    pub(crate) fn schedule_connection_retry(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let mut tasks = self.tasks.lock().expect("runtime tasks");
        if tasks.shutting_down {
            return;
        }
        if tasks
            .connection_retry
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return;
        }
        let task = tokio::spawn(async move {
            let Some(runtime) = weak.upgrade() else {
                return;
            };
            let _ = runtime.retry_pending_forgets_on_connection().await;
        });
        tasks.connection_retry = Some(task);
    }

    fn apply_window_events(&self, events: Vec<super::lease::WindowEvent>) {
        let owner_events: Vec<ScopedHostOwnerEvent> = events
            .into_iter()
            .map(ScopedHostOwnerEvent::Window)
            .collect();
        self.lifecycle.apply_external_owner_events(&owner_events);
    }

    /// Explicit connection-loss fence. The AppState cell has already advanced
    /// `connection_epoch`; this synchronously fences the owner and lifecycle
    /// phases before any continued authority.
    pub(crate) fn connection_changed(&self) {
        self.apply_window_events(self.owner.connection_changed());
    }

    pub(crate) fn profile_changed(&self, generation: u64) {
        self.stop_local_health_monitor();
        self.apply_window_events(self.owner.profile_changed(generation));
    }

    pub(crate) fn sync_connection_fence(&self) {
        self.apply_window_events(self.owner.sync_connection_fence());
    }

    pub(crate) async fn poll_owner_events(&self) -> Result<(), ScopedHostRuntimeError> {
        self.lifecycle
            .poll_owner_events()
            .await
            .map_err(map_lifecycle_error)
    }

    pub(crate) async fn retry_pending_forgets_on_connection(
        &self,
    ) -> Result<Vec<ForgetLifecycleOutcome>, ScopedHostRuntimeError> {
        self.lifecycle
            .retry_pending_forgets_on_connection()
            .await
            .map_err(map_lifecycle_error)
    }

    pub(crate) async fn reconcile_pending_forgets_on_startup(
        &self,
    ) -> Result<Vec<ForgetLifecycleOutcome>, ScopedHostRuntimeError> {
        self.lifecycle
            .reconcile_pending_forgets_on_startup()
            .await
            .map_err(map_lifecycle_error)
    }

    fn reject_unsupported_remote(&self) -> Result<(), ScopedHostRuntimeError> {
        if self.connection.snapshot().kind == ConnectionKind::UnsupportedRemote {
            Err(ScopedHostRuntimeError::UnsupportedRemote)
        } else {
            Ok(())
        }
    }

    fn require_local_machine(&self) -> Result<String, ScopedHostRuntimeError> {
        let snapshot = self.connection.snapshot();
        match snapshot.kind {
            ConnectionKind::Local => snapshot
                .machine
                .filter(|machine| !machine.is_empty())
                .ok_or(ScopedHostRuntimeError::Unavailable),
            ConnectionKind::UnsupportedRemote => Err(ScopedHostRuntimeError::UnsupportedRemote),
            ConnectionKind::Disconnected => Err(ScopedHostRuntimeError::Unavailable),
        }
    }

    pub(crate) async fn list(
        &self,
    ) -> Result<Vec<RememberedModuleSummary>, ScopedHostRuntimeError> {
        self.reject_unsupported_remote()?;
        let summaries = self
            .owner
            .approval_summaries()
            .map_err(map_coordinator_error)?;
        Ok(summaries.into_iter().map(summary_to_dto).collect())
    }

    pub(crate) async fn status(
        &self,
        action: Uuid,
    ) -> Result<RememberedModuleSummary, ScopedHostRuntimeError> {
        self.reject_unsupported_remote()?;
        if action.is_nil() {
            return Err(ScopedHostRuntimeError::InvalidInput);
        }
        self.owner
            .approval_summary(action)
            .map_err(map_coordinator_error)?
            .map(summary_to_dto)
            .ok_or(ScopedHostRuntimeError::NotFound)
    }

    pub(crate) async fn review(
        &self,
        module: String,
        label: Option<String>,
    ) -> Result<RememberedReview, ScopedHostRuntimeError> {
        self.review_guarded(module, label, None).await
    }

    pub(crate) async fn review_guarded(
        &self,
        module: String,
        label: Option<String>,
        guard: Option<&RuntimeCommandGuard>,
    ) -> Result<RememberedReview, ScopedHostRuntimeError> {
        self.reject_unsupported_remote()?;
        command_guard_allows(guard).await?;
        let label = label.unwrap_or_else(|| module.clone());
        let offer = self
            .owner
            .review_module(module, label)
            .await
            .map_err(map_coordinator_error)?;
        let mut cleanup = PendingReviewCleanup::new(&self.owner, offer.action);
        command_guard_allows(guard).await?;
        cleanup.disarm();
        Ok(RememberedReview {
            action: offer.action,
            module: offer.module_id,
            resource_name: offer.resource_name,
            permissions: offer.permissions,
            expires_in_secs: offer.expires_in_secs,
        })
    }

    pub(crate) async fn confirm(
        &self,
        action: Uuid,
    ) -> Result<RememberedConfirm, ScopedHostRuntimeError> {
        self.confirm_guarded(action, None).await
    }

    pub(crate) async fn confirm_guarded(
        &self,
        action: Uuid,
        guard: Option<&RuntimeCommandGuard>,
    ) -> Result<RememberedConfirm, ScopedHostRuntimeError> {
        self.reject_unsupported_remote()?;
        if action.is_nil() {
            return Err(ScopedHostRuntimeError::InvalidInput);
        }
        if let Err(error) = command_guard_allows(guard).await {
            self.owner.discard_unconfirmed_review(action);
            return Err(error);
        }
        let outcome = self
            .owner
            .confirm_review(action)
            .await
            .map_err(map_coordinator_error)?;
        if let Err(error) = command_guard_allows(guard).await {
            self.owner.discard_unconfirmed_review(action);
            return Err(error);
        }
        match outcome {
            CommitOutcome::Remembered { action } => Ok(RememberedConfirm {
                action,
                phase: RememberedConfirmPhase::Remembered,
                forget: None,
            }),
            CommitOutcome::Uncertain { action } => Ok(RememberedConfirm {
                action,
                phase: RememberedConfirmPhase::Uncertain,
                forget: None,
            }),
            CommitOutcome::ForgottenPending { action } => {
                let forget = self.forget_state_guarded(action, guard).await?;
                Ok(RememberedConfirm {
                    action,
                    phase: RememberedConfirmPhase::PendingForget,
                    forget: Some(forget),
                })
            }
        }
    }

    pub(crate) async fn reconcile(
        &self,
        action: Uuid,
    ) -> Result<RememberedReconcile, ScopedHostRuntimeError> {
        self.reconcile_guarded(action, None).await
    }

    pub(crate) async fn reconcile_guarded(
        &self,
        action: Uuid,
        guard: Option<&RuntimeCommandGuard>,
    ) -> Result<RememberedReconcile, ScopedHostRuntimeError> {
        self.reject_unsupported_remote()?;
        if action.is_nil() {
            return Err(ScopedHostRuntimeError::InvalidInput);
        }
        command_guard_allows(guard).await?;
        let outcome = self
            .owner
            .reconcile_approval(action)
            .await
            .map_err(map_coordinator_error)?;
        let super::owner::ScopedHostReconcileOutcome { result, events } = outcome;
        self.lifecycle.apply_external_owner_events(&events);
        command_guard_allows(guard).await?;
        match result {
            CoordinatorReconcile::Remembered => Ok(RememberedReconcile {
                action,
                phase: RememberedReconcilePhase::Remembered,
                forget: None,
            }),
            CoordinatorReconcile::NotRemembered => Ok(RememberedReconcile {
                action,
                phase: RememberedReconcilePhase::NotRemembered,
                forget: None,
            }),
            CoordinatorReconcile::Revoked(_) => {
                let forget = self.forget_state_guarded(action, guard).await?;
                let phase = if forget.phase == RememberedForgetPhase::Forgotten {
                    RememberedReconcilePhase::Revoked
                } else {
                    RememberedReconcilePhase::Pending
                };
                Ok(RememberedReconcile {
                    action,
                    phase,
                    forget: Some(forget),
                })
            }
        }
    }

    pub(crate) async fn cancel(&self, action: Uuid) -> Result<(), ScopedHostRuntimeError> {
        self.cancel_guarded(action, None).await
    }

    pub(crate) async fn cancel_guarded(
        &self,
        action: Uuid,
        guard: Option<&RuntimeCommandGuard>,
    ) -> Result<(), ScopedHostRuntimeError> {
        self.reject_unsupported_remote()?;
        if action.is_nil() {
            return Err(ScopedHostRuntimeError::InvalidInput);
        }
        if let Err(error) = command_guard_allows(guard).await {
            self.owner.discard_unconfirmed_review(action);
            return Err(error);
        }
        let summary = self
            .owner
            .approval_summary(action)
            .map_err(map_coordinator_error)?
            .ok_or(ScopedHostRuntimeError::NotFound)?;
        match summary.state {
            ApprovalState::Preparing(_) | ApprovalState::Unconfirmed(_) => {
                let outcome = match self
                    .lifecycle
                    .forget_and_revoke_guarded(action, guard)
                    .await
                {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        let mapped = map_lifecycle_error(error);
                        if mapped == ScopedHostRuntimeError::ConnectionChanged {
                            self.owner.discard_unconfirmed_review(action);
                        }
                        return Err(mapped);
                    }
                };
                if let Err(error) = command_guard_allows(guard).await {
                    self.owner.discard_unconfirmed_review(action);
                    return Err(error);
                }
                match outcome.progress {
                    ForgetProgress::Forgotten => Ok(()),
                    ForgetProgress::Pending { .. } => Err(ScopedHostRuntimeError::CleanupPending),
                }
            }
            ApprovalState::UnconfirmedCommitAttempted(_) => {
                Err(ScopedHostRuntimeError::UncertainCommit)
            }
            _ => Err(ScopedHostRuntimeError::NotPendingReview),
        }
    }

    pub(crate) fn discard_pending_review(&self, action: Uuid) -> bool {
        self.owner.discard_unconfirmed_review(action)
    }

    pub(crate) async fn open(
        &self,
        request: RememberedOpenRequest,
    ) -> Result<RememberedOpenOutcome, ScopedHostRuntimeError> {
        self.open_with_guard(request, None).await
    }

    async fn open_with_guard(
        &self,
        request: RememberedOpenRequest,
        guard: Option<&RuntimeCommandGuard>,
    ) -> Result<RememberedOpenOutcome, ScopedHostRuntimeError> {
        self.reject_unsupported_remote()?;
        if request.module.is_empty() {
            return Err(ScopedHostRuntimeError::InvalidInput);
        }
        let action = match request.action {
            Some(action) if !action.is_nil() => action,
            Some(_) => return Err(ScopedHostRuntimeError::InvalidInput),
            None => self.resolve_action(&request.module)?,
        };
        command_guard_allows(guard).await?;
        let lock = self.action_lock(action);
        let _guard = lock.lock().await;
        command_guard_allows(guard).await?;
        self.sync_connection_fence();
        let purge_scope = self.verify_remembered_binding(action, &request.module)?;
        if !request.duplicate {
            command_guard_allows(guard).await?;
            if let Some(outcome) = self
                .focus_existing(action, &request.module, &purge_scope)
                .await?
            {
                command_guard_allows(guard).await?;
                return Ok(outcome);
            }
        }
        command_guard_allows(guard).await?;
        let intent = WindowIntentId::new();
        let opened = match self
            .lifecycle
            .open_initial_guarded(action, intent, guard)
            .await
        {
            Ok(opened) => opened,
            Err(error) => {
                let mapped = map_lifecycle_error(error);
                return Err(if mapped == ScopedHostRuntimeError::InvalidState {
                    ScopedHostRuntimeError::ReviewChanged
                } else {
                    mapped
                });
            }
        };
        let mut cleanup = PendingOpenedCleanup::new(&self.lifecycle, opened.record.clone());
        if let Err(error) = command_guard_allows(guard).await {
            cleanup.disarm();
            let _ = self.lifecycle.close_window(intent).await;
            return Err(error);
        }
        if let Err(error) = self.open_managed_window(&opened).await {
            cleanup.disarm();
            tracing::warn!(%error, "native scoped window build failed; closing owner slot");
            let _ = self.lifecycle.close_window(intent).await;
            return Err(ScopedHostRuntimeError::WindowHostUnavailable);
        }
        if let Err(error) = command_guard_allows(guard).await {
            cleanup.disarm();
            let _ = self.lifecycle.close_window(intent).await;
            return Err(error);
        }
        cleanup.disarm();
        self.mark_recent(intent);
        Ok(RememberedOpenOutcome {
            state: RememberedOpenState::Opened,
            action,
            intent,
        })
    }

    pub(crate) async fn open_guarded(
        &self,
        request: RememberedOpenRequest,
        guard: RuntimeCommandGuard,
    ) -> Result<RememberedOpenOutcome, ScopedHostRuntimeError> {
        self.open_with_guard(request, Some(&guard)).await
    }

    pub(crate) async fn duplicate(
        &self,
        action: Uuid,
        module: String,
    ) -> Result<RememberedOpenOutcome, ScopedHostRuntimeError> {
        self.open(RememberedOpenRequest {
            action: Some(action),
            module,
            duplicate: true,
        })
        .await
    }

    pub(crate) async fn renew(
        &self,
        intent: WindowIntentId,
    ) -> Result<RenewalOutcome, ScopedHostRuntimeError> {
        self.reject_unsupported_remote()?;
        self.lifecycle
            .renew(intent)
            .await
            .map_err(map_lifecycle_error)
    }

    pub(crate) async fn reopen(
        &self,
        old_intent: WindowIntentId,
    ) -> Result<RememberedOpenOutcome, ScopedHostRuntimeError> {
        self.reject_unsupported_remote()?;
        let action = self
            .lifecycle
            .action_for_window(old_intent)
            .ok_or(ScopedHostRuntimeError::InvalidState)?;
        let lock = self.action_lock(action);
        let _guard = lock.lock().await;
        self.sync_connection_fence();
        let opened = self
            .lifecycle
            .reopen(old_intent)
            .await
            .map_err(map_lifecycle_error)?;
        let intent = opened.intent;
        if let Err(error) = self.open_managed_window(&opened).await {
            tracing::warn!(%error, "native scoped reopened window build failed; closing owner slot");
            let _ = self.lifecycle.close_window(intent).await;
            return Err(ScopedHostRuntimeError::WindowHostUnavailable);
        }
        self.mark_recent(intent);
        Ok(RememberedOpenOutcome {
            state: RememberedOpenState::Opened,
            action,
            intent,
        })
    }

    pub(crate) async fn forget(
        &self,
        action: Uuid,
    ) -> Result<RememberedForgetState, ScopedHostRuntimeError> {
        self.forget_guarded(action, None).await
    }

    pub(crate) async fn forget_guarded(
        &self,
        action: Uuid,
        guard: Option<&RuntimeCommandGuard>,
    ) -> Result<RememberedForgetState, ScopedHostRuntimeError> {
        self.reject_unsupported_remote()?;
        if action.is_nil() {
            return Err(ScopedHostRuntimeError::InvalidInput);
        }
        command_guard_allows(guard).await?;
        let outcome = self
            .lifecycle
            .forget_and_revoke_guarded(action, guard)
            .await
            .map_err(map_lifecycle_error)?;
        command_guard_allows(guard).await?;
        Ok(forget_dto(action, outcome.progress))
    }

    pub(crate) async fn retry_forget(
        &self,
        action: Uuid,
    ) -> Result<RememberedForgetState, ScopedHostRuntimeError> {
        self.retry_forget_guarded(action, None).await
    }

    pub(crate) async fn retry_forget_guarded(
        &self,
        action: Uuid,
        guard: Option<&RuntimeCommandGuard>,
    ) -> Result<RememberedForgetState, ScopedHostRuntimeError> {
        self.reject_unsupported_remote()?;
        if action.is_nil() {
            return Err(ScopedHostRuntimeError::InvalidInput);
        }
        command_guard_allows(guard).await?;
        let outcome = self
            .lifecycle
            .retry_forget_guarded(action, guard)
            .await
            .map_err(map_lifecycle_error)?;
        command_guard_allows(guard).await?;
        Ok(forget_dto(action, outcome.progress))
    }

    async fn forget_state_guarded(
        &self,
        action: Uuid,
        guard: Option<&RuntimeCommandGuard>,
    ) -> Result<RememberedForgetState, ScopedHostRuntimeError> {
        command_guard_allows(guard).await?;
        let outcome = self
            .lifecycle
            .forget_and_revoke_guarded(action, guard)
            .await
            .map_err(map_lifecycle_error)?;
        Ok(forget_dto(action, outcome.progress))
    }

    pub(crate) async fn close_window(
        &self,
        intent: WindowIntentId,
    ) -> Result<(), ScopedHostRuntimeError> {
        self.lifecycle
            .close_window(intent)
            .await
            .map_err(map_lifecycle_error)
    }

    pub(crate) async fn shutdown(&self) {
        let (monitor, retry) = {
            let mut tasks = self.tasks.lock().expect("runtime tasks");
            tasks.shutting_down = true;
            (tasks.local_monitor.take(), tasks.connection_retry.take())
        };
        self.connection.invalidate_local_monitor();
        if let Some(task) = monitor {
            task.abort();
            let _ = task.await;
        }
        if let Some(task) = retry {
            task.abort();
            let _ = task.await;
        }
        self.lifecycle.shutdown().await;
        let _ = self.window_host.close_all().await;
    }

    fn resolve_action(&self, module: &str) -> Result<Uuid, ScopedHostRuntimeError> {
        let machine = self.require_local_machine()?;
        let summaries = self
            .owner
            .approval_summaries()
            .map_err(map_coordinator_error)?;
        let matches: Vec<Uuid> = summaries
            .into_iter()
            .filter_map(|summary| match summary.state {
                ApprovalState::Remembered { metadata, .. }
                    if metadata.hub.machine == machine
                        && metadata.destination
                            == (Destination::Module {
                                id: module.to_owned(),
                            }) =>
                {
                    Some(summary.action)
                }
                _ => None,
            })
            .collect();
        match matches.as_slice() {
            [] => Err(ScopedHostRuntimeError::NotRemembered),
            [action] => Ok(*action),
            _ => Err(ScopedHostRuntimeError::Ambiguous),
        }
    }

    fn verify_remembered_binding(
        &self,
        action: Uuid,
        module: &str,
    ) -> Result<PurgeScope, ScopedHostRuntimeError> {
        let machine = self.require_local_machine()?;
        let summary = self
            .owner
            .approval_summary(action)
            .map_err(map_coordinator_error)?
            .ok_or(ScopedHostRuntimeError::NotFound)?;
        match summary.state {
            ApprovalState::Remembered {
                metadata,
                purge_scope,
                ..
            } => {
                if metadata.hub.machine != machine
                    || metadata.destination
                        != (Destination::Module {
                            id: module.to_owned(),
                        })
                {
                    return Err(ScopedHostRuntimeError::ReviewChanged);
                }
                Ok(purge_scope)
            }
            ApprovalState::UnconfirmedCommitAttempted(_) => {
                Err(ScopedHostRuntimeError::UncertainCommit)
            }
            _ => Err(ScopedHostRuntimeError::NotRemembered),
        }
    }

    fn mark_recent(&self, intent: WindowIntentId) {
        let mut recent = self.recent.lock().expect("scoped runtime recent");
        recent.retain(|item| *item != intent);
        recent.push(intent);
        if recent.len() > 128 {
            let excess = recent.len() - 128;
            recent.drain(..excess);
        }
    }

    fn focus_target_matches(
        &self,
        intent: WindowIntentId,
        action: Uuid,
        module: &str,
        expected_scope: &PurgeScope,
        target: &FocusTarget,
    ) -> bool {
        match self
            .lifecycle
            .focus_target_state(intent, action, module, expected_scope)
        {
            FocusTargetState::Presentable(current) => {
                Arc::ptr_eq(&current.record, &target.record)
                    && current.action_epoch == target.action_epoch
                    && current.window_epoch == target.window_epoch
            }
            _ => false,
        }
    }

    async fn focus_existing(
        &self,
        action: Uuid,
        module: &str,
        expected_scope: &PurgeScope,
    ) -> Result<Option<RememberedOpenOutcome>, ScopedHostRuntimeError> {
        let live = self.lifecycle.live_windows_for_action(action, module);
        let mut candidates = Vec::new();
        let mut changed_binding = false;
        for window in live {
            match self
                .lifecycle
                .focus_target_state(window.intent, action, module, expected_scope)
            {
                FocusTargetState::Presentable(target) => {
                    candidates.push((window.intent, target));
                }
                FocusTargetState::Changed => changed_binding = true,
                FocusTargetState::Fenced => {
                    return Err(ScopedHostRuntimeError::ReviewChanged);
                }
                FocusTargetState::Gone => {}
            }
        }
        // A changed binding/window is never presented as the exact destination
        // and is never retargeted or replaced by an implicit fresh grant here.
        if changed_binding {
            return Err(ScopedHostRuntimeError::ReviewChanged);
        }
        if candidates.is_empty() {
            return Ok(None);
        }
        candidates.sort_by_key(|candidate| candidate.0.as_uuid());
        let recent = self.recent.lock().expect("scoped runtime recent").clone();
        let order: Vec<WindowIntentId> = recent.into_iter().rev().collect();
        candidates.sort_by_key(|candidate| {
            order
                .iter()
                .position(|intent| *intent == candidate.0)
                .unwrap_or(usize::MAX)
        });
        for (intent, target) in candidates {
            // Revalidate remembered identity/authority without any network
            // wait immediately before native presentation. Forget/profile can
            // still win here because it does not take the runtime action lock;
            // the lifecycle generation check and post-await revalidation below
            // ensure no false Focused result and GTK present rejects fenced
            // phases itself.
            let scope_before = self.verify_remembered_binding(action, module)?;
            if scope_before != *expected_scope {
                return Err(ScopedHostRuntimeError::ReviewChanged);
            }
            if !self.focus_target_matches(intent, action, module, expected_scope, &target) {
                return Err(ScopedHostRuntimeError::ReviewChanged);
            }
            match self.window_host.present(intent).await {
                Ok(true) => {
                    if !self.focus_target_matches(intent, action, module, expected_scope, &target) {
                        return Err(ScopedHostRuntimeError::ReviewChanged);
                    }
                    let scope_after = self.verify_remembered_binding(action, module)?;
                    if scope_after != *expected_scope {
                        return Err(ScopedHostRuntimeError::ReviewChanged);
                    }
                    self.mark_recent(intent);
                    return Ok(Some(RememberedOpenOutcome {
                        state: RememberedOpenState::Focused,
                        action,
                        intent,
                    }));
                }
                Ok(false) => {
                    match self
                        .lifecycle
                        .focus_target_state(intent, action, module, expected_scope)
                    {
                        FocusTargetState::Changed | FocusTargetState::Fenced => {
                            return Err(ScopedHostRuntimeError::ReviewChanged);
                        }
                        FocusTargetState::Gone => continue,
                        FocusTargetState::Presentable(current) => {
                            // A fresh Reopen/ordinary slot may legitimately be
                            // Attaching before the host inserts its handle; do
                            // not close a host open that is still in flight.
                            if self
                                .opening_hosts
                                .lock()
                                .expect("host opening set")
                                .contains(&intent)
                            {
                                return Err(ScopedHostRuntimeError::WindowHostUnavailable);
                            }
                            if current.window_epoch != target.window_epoch
                                || current.action_epoch != target.action_epoch
                                || !Arc::ptr_eq(&current.record, &target.record)
                            {
                                return Err(ScopedHostRuntimeError::WindowHostUnavailable);
                            }
                            // Stale lifecycle slot with no live native handle:
                            // close only the slot (no conceal/purge) and try
                            // the next exact candidate or open a fresh one.
                            let _ = self.lifecycle.close_window(intent).await;
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "could not present native scoped window");
                    return Err(ScopedHostRuntimeError::WindowHostUnavailable);
                }
            }
        }
        Ok(None)
    }

    async fn open_managed_window(&self, opened: &OpenedWindow) -> Result<(), String> {
        let _reservation = OpeningReservation::new(&self.opening_hosts, opened.intent);
        let weak_closed = Arc::downgrade(&self.lifecycle);
        let on_closed: super::runtime::WindowClosedCallback = Arc::new(move |_intent, record| {
            if let Some(lifecycle) = weak_closed.upgrade() {
                lifecycle.handle_window_closed(&record);
            }
        });
        let weak_reopen = Arc::downgrade(&self.lifecycle);
        let intent = opened.intent;
        let on_reopen: super::runtime::WindowReopenCallback = Arc::new(move |_intent| {
            if let Some(lifecycle) = weak_reopen.upgrade() {
                lifecycle.note_reopen_request(intent);
            }
        });
        self.window_host
            .open(NativeWindowOpenRequest {
                intent: opened.intent,
                record: opened.record.clone(),
                trusted_origin: self.lifecycle.trusted_origin().to_owned(),
                webkit_dir: self.webkit_dir.clone(),
                on_closed,
                on_reopen,
            })
            .await
    }
}

impl<P, V, C, H> Drop for ScopedHostRuntime<P, V, C, H>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
    H: NativeWindowHost,
{
    fn drop(&mut self) {
        self.connection.invalidate_local_monitor();
        if let Ok(mut tasks) = self.tasks.lock() {
            tasks.shutting_down = true;
            if let Some(task) = tasks.local_monitor.take() {
                task.abort();
            }
            if let Some(task) = tasks.connection_retry.take() {
                task.abort();
            }
        }
    }
}

fn summary_to_dto(summary: ApprovalSummary) -> RememberedModuleSummary {
    let action = summary.action;
    match summary.state {
        ApprovalState::Preparing(metadata) => summary_with_metadata(
            action,
            metadata,
            RememberedModulePhase::Preparing,
            false,
            false,
        ),
        ApprovalState::Unconfirmed(metadata) => summary_with_metadata(
            action,
            metadata,
            RememberedModulePhase::Unconfirmed,
            false,
            false,
        ),
        ApprovalState::UnconfirmedCommitAttempted(metadata) => summary_with_metadata(
            action,
            metadata,
            RememberedModulePhase::Uncertain,
            false,
            false,
        ),
        ApprovalState::Remembered { metadata, .. } => summary_with_metadata(
            action,
            metadata,
            RememberedModulePhase::Remembered,
            false,
            false,
        ),
        ApprovalState::ForgetPending { metadata, .. } => summary_with_metadata(
            action,
            metadata,
            RememberedModulePhase::PendingForget,
            false,
            false,
        ),
        ApprovalState::ForgetPendingCommit(metadata) => summary_with_metadata(
            action,
            metadata,
            RememberedModulePhase::PendingForgetCommit,
            false,
            false,
        ),
        ApprovalState::ForgetPendingRevoke {
            metadata,
            local_purge_complete,
            hub_revoke_complete,
            ..
        } => summary_with_metadata(
            action,
            metadata,
            RememberedModulePhase::PendingForgetRevoke,
            local_purge_complete,
            hub_revoke_complete,
        ),
        ApprovalState::ForgottenLocalOnly => RememberedModuleSummary {
            action,
            module: String::new(),
            label: String::new(),
            phase: RememberedModulePhase::LocalOnly,
            local_purge_complete: false,
            hub_revoke_complete: false,
        },
        ApprovalState::ForgottenRevoked => RememberedModuleSummary {
            action,
            module: String::new(),
            label: String::new(),
            phase: RememberedModulePhase::Forgotten,
            local_purge_complete: true,
            hub_revoke_complete: true,
        },
    }
}

fn summary_with_metadata(
    action: Uuid,
    metadata: crate::scoped_approvals::ApprovalMetadata,
    phase: RememberedModulePhase,
    local_purge_complete: bool,
    hub_revoke_complete: bool,
) -> RememberedModuleSummary {
    let module = match metadata.destination {
        Destination::Module { id } => id,
    };
    RememberedModuleSummary {
        action,
        module,
        label: metadata.label,
        phase,
        local_purge_complete,
        hub_revoke_complete,
    }
}

fn forget_dto(action: Uuid, progress: ForgetProgress) -> RememberedForgetState {
    match progress {
        ForgetProgress::Pending {
            local_purge_complete,
            hub_revoke_complete,
            ..
        } => RememberedForgetState {
            action,
            phase: RememberedForgetPhase::Pending,
            local_purge_complete,
            hub_revoke_complete,
        },
        ForgetProgress::Forgotten => RememberedForgetState {
            action,
            phase: RememberedForgetPhase::Forgotten,
            local_purge_complete: true,
            hub_revoke_complete: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Profile;
    use crate::approval_coordinator::tests::{
        FakePersistence, FakeVault, HostLeaseAuthorityFixture, StaticProbe,
    };
    use crate::scoped_host::lease::WindowState;
    use crate::scoped_host::owner::ScopedHostOwner;
    use crate::scoped_host::profile_port::{WEBKIT_PROFILE_DIR_NAME, prepare_profile_port};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::sync::oneshot;

    type TestOwner = ScopedHostOwner<FakePersistence, FakeVault, StaticProbe>;
    type TestRuntime = ScopedHostRuntime<FakePersistence, FakeVault, StaticProbe, FakeWindowHost>;

    #[derive(Default)]
    struct RecordingHiddenPurge {
        calls: Mutex<Vec<PurgeScope>>,
        fail: AtomicBool,
    }

    impl HiddenPurgeExecutor for RecordingHiddenPurge {
        fn purge_scope<'a>(
            &'a self,
            scope: PurgeScope,
            _trusted_origin: &'a str,
            _webkit_dir: &'a Path,
        ) -> BackendFuture<'a, Result<PurgeScope, String>> {
            if self.fail.load(Ordering::SeqCst) {
                return Box::pin(async { Err("injected hidden purge failure".to_owned()) });
            }
            self.calls.lock().unwrap().push(scope.clone());
            Box::pin(async move { Ok(scope) })
        }
    }

    struct FakeHostWindow {
        record: Arc<WindowRecord>,
        on_closed: WindowClosedCallback,
        #[allow(dead_code)]
        on_reopen: WindowReopenCallback,
    }

    type HeldCall = (Option<oneshot::Sender<()>>, Option<oneshot::Receiver<()>>);

    #[derive(Default)]
    struct FakeHostState {
        fail_open: bool,
        windows: HashMap<WindowIntentId, FakeHostWindow>,
        open_calls: Vec<WindowIntentId>,
        present_calls: Vec<WindowIntentId>,
        close_calls: Vec<WindowIntentId>,
        hold_next_open: Option<HeldCall>,
        hold_next_present: Option<HeldCall>,
    }

    #[derive(Default)]
    struct FakeWindowHost {
        state: Mutex<FakeHostState>,
    }

    impl FakeWindowHost {
        fn hold_next_open(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
            let (entered_tx, entered_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            self.state.lock().unwrap().hold_next_open = Some((Some(entered_tx), Some(release_rx)));
            (entered_rx, release_tx)
        }

        fn hold_next_present(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
            let (entered_tx, entered_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            self.state.lock().unwrap().hold_next_present =
                Some((Some(entered_tx), Some(release_rx)));
            (entered_rx, release_tx)
        }

        fn set_fail_open(&self, fail: bool) {
            self.state.lock().unwrap().fail_open = fail;
        }

        fn active_count(&self) -> usize {
            self.state.lock().unwrap().windows.len()
        }

        fn open_calls(&self) -> Vec<WindowIntentId> {
            self.state.lock().unwrap().open_calls.clone()
        }

        fn present_calls(&self) -> Vec<WindowIntentId> {
            self.state.lock().unwrap().present_calls.clone()
        }

        fn close_calls(&self) -> Vec<WindowIntentId> {
            self.state.lock().unwrap().close_calls.clone()
        }

        fn simulate_user_close(&self, intent: WindowIntentId) -> bool {
            let window = self.state.lock().unwrap().windows.remove(&intent);
            if let Some(window) = window {
                (window.on_closed)(intent, window.record);
                true
            } else {
                false
            }
        }
    }

    impl NativeWindowHost for FakeWindowHost {
        fn open<'a>(
            &'a self,
            request: NativeWindowOpenRequest,
        ) -> BackendFuture<'a, Result<(), String>> {
            let held = {
                let mut state = self.state.lock().unwrap();
                state.open_calls.push(request.intent);
                if state.fail_open {
                    state.fail_open = false;
                    return Box::pin(async { Err("injected window build failure".to_owned()) });
                }
                state.hold_next_open.take()
            };
            Box::pin(async move {
                if let Some((entered, release)) = held {
                    if let Some(entered) = entered {
                        let _ = entered.send(());
                    }
                    if let Some(release) = release {
                        let _ = release.await;
                    }
                }
                let mut state = self.state.lock().unwrap();
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    state.windows.entry(request.intent)
                {
                    entry.insert(FakeHostWindow {
                        record: request.record,
                        on_closed: request.on_closed,
                        on_reopen: request.on_reopen,
                    });
                    Ok(())
                } else {
                    Err("duplicate fake window".to_owned())
                }
            })
        }

        fn present<'a>(
            &'a self,
            intent: WindowIntentId,
        ) -> BackendFuture<'a, Result<bool, String>> {
            let (exists, held) = {
                let mut state = self.state.lock().unwrap();
                state.present_calls.push(intent);
                (
                    state.windows.contains_key(&intent),
                    state.hold_next_present.take(),
                )
            };
            Box::pin(async move {
                if let Some((entered, release)) = held {
                    if let Some(entered) = entered {
                        let _ = entered.send(());
                    }
                    if let Some(release) = release {
                        let _ = release.await;
                    }
                }
                Ok(exists)
            })
        }

        fn close<'a>(&'a self, intent: WindowIntentId) -> BackendFuture<'a, Result<(), String>> {
            let mut state = self.state.lock().unwrap();
            state.windows.remove(&intent);
            state.close_calls.push(intent);
            Box::pin(async { Ok(()) })
        }

        fn close_scheduled(&self, intent: WindowIntentId) {
            let mut state = self.state.lock().unwrap();
            state.windows.remove(&intent);
            state.close_calls.push(intent);
        }

        fn close_all<'a>(&'a self) -> BackendFuture<'a, Result<(), String>> {
            {
                let mut state = self.state.lock().unwrap();
                let intents: Vec<_> = state.windows.drain().map(|(intent, _)| intent).collect();
                state.close_calls.extend(intents);
            }
            Box::pin(async { Ok(()) })
        }
    }

    struct FakeLocalHealthProbe {
        result: Mutex<Result<(String, Uuid), String>>,
        calls: AtomicUsize,
    }

    impl FakeLocalHealthProbe {
        fn new(machine: &str, installation: Uuid) -> Self {
            Self {
                result: Mutex::new(Ok((machine.to_owned(), installation))),
                calls: AtomicUsize::new(0),
            }
        }

        fn set_result(&self, result: Result<(String, Uuid), String>) {
            *self.result.lock().unwrap() = result;
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl LocalHealthProbe for FakeLocalHealthProbe {
        fn verify<'a>(&'a self) -> BackendFuture<'a, Result<(String, Uuid), String>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let result = self.result.lock().unwrap().clone();
            Box::pin(async move { result })
        }
    }

    struct TestRig {
        fixture: Arc<HostLeaseAuthorityFixture>,
        owner: Arc<TestOwner>,
        runtime: Arc<TestRuntime>,
        host: Arc<FakeWindowHost>,
        hidden: Arc<RecordingHiddenPurge>,
        connection: Arc<ScopedConnectionCell>,
        acquired: Arc<AtomicUsize>,
        released: Arc<AtomicUsize>,
        root: PathBuf,
        profile_path: PathBuf,
        webkit_dir: PathBuf,
    }

    impl TestRig {
        async fn new() -> Self {
            let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
            let owner =
                Arc::new(ScopedHostOwner::new_with_new_registry(fixture.coordinator()).unwrap());
            let connection = Arc::new(ScopedConnectionCell::new());
            let snapshot = connection.publish_local("studio");
            fixture.set_snapshot(snapshot);
            let host = Arc::new(FakeWindowHost::default());
            let hidden = Arc::new(RecordingHiddenPurge::default());
            let acquired = Arc::new(AtomicUsize::new(0));
            let released = Arc::new(AtomicUsize::new(0));
            Self::start_with(fixture, owner, host, hidden, connection, acquired, released).await
        }

        async fn start_with(
            fixture: Arc<HostLeaseAuthorityFixture>,
            owner: Arc<TestOwner>,
            host: Arc<FakeWindowHost>,
            hidden: Arc<RecordingHiddenPurge>,
            connection: Arc<ScopedConnectionCell>,
            acquired: Arc<AtomicUsize>,
            released: Arc<AtomicUsize>,
        ) -> Self {
            let root = std::env::temp_dir()
                .join(format!("orqella-runtime-test-{}", Uuid::new_v4().simple()));
            std::fs::create_dir_all(&root).unwrap();
            let profile_path = root.join("profile.json");
            let webkit_dir = root.join(WEBKIT_PROFILE_DIR_NAME);
            let rig_profile_path = profile_path.clone();
            let rig_webkit_dir = webkit_dir.clone();
            let mut profile = Profile::default();
            let guard = prepare_profile_port(&mut profile, &profile_path, &webkit_dir).unwrap();
            let acquire_counter = acquired.clone();
            let release_counter = released.clone();
            let hooks = LifecycleHooks::new(
                move || {
                    acquire_counter.fetch_add(1, Ordering::SeqCst);
                },
                move || {
                    release_counter.fetch_add(1, Ordering::SeqCst);
                },
            );
            let runtime = Arc::new(
                ScopedHostRuntime::start(
                    owner.clone(),
                    guard,
                    webkit_dir,
                    connection.clone(),
                    hooks,
                    hidden.clone(),
                    host.clone(),
                )
                .await
                .expect("start scoped runtime"),
            );
            Self {
                fixture,
                owner,
                runtime,
                host,
                hidden,
                connection,
                acquired,
                released,
                root,
                profile_path: rig_profile_path,
                webkit_dir: rig_webkit_dir,
            }
        }

        async fn remember(&self, module: &str) -> Uuid {
            self.fixture.remember(module).await
        }

        async fn publish_changed_profile(&self) -> u64 {
            let generation = self.connection.bump_profile_generation();
            let snapshot = self
                .connection
                .publish_unavailable(ConnectionKind::Disconnected, None);
            self.fixture.set_snapshot(snapshot);
            self.runtime.profile_changed(generation);
            self.runtime.connection_changed();
            generation
        }

        async fn shutdown(self) {
            self.runtime.shutdown().await;
            let _ = std::fs::remove_dir_all(&self.root);
            self.fixture.stop().await;
        }
    }

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "orqella-runtime-preflight-{}",
                Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn clean_preflight_leaves_slot_lazy_and_corrupt_preflight_fails_closed() {
        let root = TempRoot::new();
        assert_eq!(preflight_pending_forgets(&root.0), Ok(false));
        assert!(!root.0.join(crate::scoped_approvals::FILE_NAME).exists());
        assert!(
            !root
                .0
                .join(crate::scoped_approvals::FILE_NAME)
                .with_extension("lock")
                .exists()
        );
        let init_calls = Arc::new(AtomicUsize::new(0));
        let slot = ScopedHostSlot::<u64>::new();
        let initialized = slot
            .preflight_or_leave_lazy(
                || preflight_pending_forgets(&root.0),
                || {
                    let init_calls = init_calls.clone();
                    async move {
                        init_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(7)
                    }
                },
            )
            .await
            .unwrap();
        assert!(!initialized);
        assert_eq!(init_calls.load(Ordering::SeqCst), 0);
        assert!(!slot.is_initialized().await);
        assert_eq!(slot.ready().await, None);

        let action = crate::scoped_approvals::write_pending_forget_fixture_for_test(&root.0);
        assert!(!action.is_nil());
        let metadata_path = root.0.join(crate::scoped_approvals::FILE_NAME);
        let before = std::fs::read(&metadata_path).unwrap();
        assert!(!metadata_path.with_extension("lock").exists());
        assert_eq!(preflight_pending_forgets(&root.0), Ok(true));
        assert_eq!(std::fs::read(&metadata_path).unwrap(), before);
        assert!(!metadata_path.with_extension("lock").exists());

        let initialized = slot
            .preflight_or_leave_lazy(
                || preflight_pending_forgets(&root.0),
                || {
                    let init_calls = init_calls.clone();
                    async move {
                        init_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(9)
                    }
                },
            )
            .await
            .unwrap();
        assert!(initialized);
        assert_eq!(init_calls.load(Ordering::SeqCst), 1);
        assert_eq!(slot.ready().await, Some(9));
        assert_eq!(
            slot.ensure(|| async {
                init_calls.fetch_add(1, Ordering::SeqCst);
                Ok(11)
            })
            .await,
            Ok(9)
        );
        assert_eq!(init_calls.load(Ordering::SeqCst), 1);

        let corrupt_root = TempRoot::new();
        std::fs::write(
            corrupt_root.0.join(crate::scoped_approvals::FILE_NAME),
            b"not valid approval metadata",
        )
        .unwrap();
        assert_eq!(
            preflight_pending_forgets(&corrupt_root.0),
            Err(ScopedHostRuntimeError::StorageCorrupt)
        );
        let failed_slot = ScopedHostSlot::<u64>::new();
        assert_eq!(
            failed_slot
                .preflight_or_leave_lazy(
                    || preflight_pending_forgets(&corrupt_root.0),
                    || async { panic!("corrupt preflight must not initialize") },
                )
                .await,
            Err(ScopedHostRuntimeError::StorageCorrupt)
        );
        assert!(!failed_slot.is_initialized().await);
        assert_eq!(
            failed_slot.ensure(|| async { Ok(3) }).await,
            Err(ScopedHostRuntimeError::StorageCorrupt)
        );
    }

    #[tokio::test]
    async fn runtime_start_runs_pending_hidden_purge_cleanup_before_mounting_windows() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let owner =
            Arc::new(ScopedHostOwner::new_with_new_registry(fixture.coordinator()).unwrap());
        let connection = Arc::new(ScopedConnectionCell::new());
        let snapshot = connection.publish_local("studio");
        fixture.set_snapshot(snapshot);
        let action = fixture.remember("notes").await;
        let begun = owner.begin_forget_with_revoke(action).unwrap();
        assert!(matches!(
            begun.progress,
            ForgetProgress::Pending {
                token: Some(_),
                local_purge_complete: false,
                ..
            }
        ));
        let host = Arc::new(FakeWindowHost::default());
        let hidden = Arc::new(RecordingHiddenPurge::default());
        let acquired = Arc::new(AtomicUsize::new(0));
        let released = Arc::new(AtomicUsize::new(0));
        let rig =
            TestRig::start_with(fixture, owner, host, hidden, connection, acquired, released).await;
        let outcomes = rig.runtime.startup_cleanup_outcomes();
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        assert_eq!(rig.hidden.calls.lock().unwrap().len(), 1);
        match &outcomes[0].progress {
            ForgetProgress::Forgotten => {}
            ForgetProgress::Pending {
                local_purge_complete,
                ..
            } => assert!(*local_purge_complete, "{outcomes:?}"),
        }
        assert_eq!(outcomes[0].error, None, "{outcomes:?}");
        assert_eq!(rig.host.active_count(), 0);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 0);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);
        assert!(rig.runtime.list().await.unwrap().is_empty());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn manager_focus_avoids_grant_duplicates_use_new_intents_and_hooks_release_once() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let first = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        assert_eq!(first.state, RememberedOpenState::Opened);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);
        assert_eq!(rig.host.active_count(), 1);
        let calls_after_first = rig.fixture.server_calls().len();
        let present_before = rig.host.present_calls();

        let focused = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        assert_eq!(
            focused,
            RememberedOpenOutcome {
                state: RememberedOpenState::Focused,
                action,
                intent: first.intent,
            }
        );
        assert_eq!(rig.fixture.server_calls().len(), calls_after_first);
        assert_eq!(rig.host.present_calls(), {
            let mut calls = present_before;
            calls.push(first.intent);
            calls
        });
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);

        let duplicate = rig.runtime.duplicate(action, "notes".into()).await.unwrap();
        assert_eq!(duplicate.state, RememberedOpenState::Opened);
        assert_ne!(duplicate.intent, first.intent);
        assert_eq!(rig.host.active_count(), 2);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 2);
        assert!(rig.fixture.server_calls().len() > calls_after_first);
        let calls_after_duplicate = rig.fixture.server_calls().len();

        // Most recently opened/focused live intent is chosen deterministically.
        let focused = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        assert_eq!(
            focused,
            RememberedOpenOutcome {
                state: RememberedOpenState::Focused,
                action,
                intent: duplicate.intent,
            }
        );
        assert_eq!(rig.fixture.server_calls().len(), calls_after_duplicate);

        // User close path releases each accepted window exactly once and keeps
        // the runtime independent of any Home/gateway owner.
        assert!(rig.host.simulate_user_close(first.intent));
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_eq!(rig.runtime.lifecycle().window_count(), 1);
        assert!(rig.host.simulate_user_close(duplicate.intent));
        assert_eq!(rig.released.load(Ordering::SeqCst), 2);
        assert_eq!(rig.runtime.lifecycle().window_count(), 0);
        rig.runtime.close_window(duplicate.intent).await.unwrap();
        assert_eq!(rig.released.load(Ordering::SeqCst), 2);
        assert!(
            rig.runtime
                .list()
                .await
                .unwrap()
                .iter()
                .any(|summary| summary.action == action
                    && summary.phase == RememberedModulePhase::Remembered)
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn window_host_failure_closes_owner_slot_and_releases_hook_once() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        rig.host.set_fail_open(true);
        assert_eq!(
            rig.runtime
                .open(RememberedOpenRequest {
                    action: Some(action),
                    module: "notes".into(),
                    duplicate: false,
                })
                .await,
            Err(ScopedHostRuntimeError::WindowHostUnavailable)
        );
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_eq!(rig.runtime.lifecycle().window_count(), 0);
        assert_eq!(rig.runtime.lifecycle().listener_state().windows.count(), 0);
        assert_eq!(rig.host.active_count(), 0);
        let failed_intent = *rig.host.open_calls().first().unwrap();
        assert_eq!(
            rig.owner.window_snapshot(failed_intent).unwrap().state,
            WindowState::Closed
        );
        // Approval remains usable; a later open succeeds with a fresh slot.
        let opened = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        assert_eq!(opened.state, RememberedOpenState::Opened);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 2);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_ne!(opened.intent, failed_intent);
        rig.host.simulate_user_close(opened.intent);
        assert_eq!(rig.released.load(Ordering::SeqCst), 2);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn profile_change_fences_before_authority_and_close_releases_once() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let opened = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        let opened_record = rig
            .runtime
            .lifecycle()
            .window_record(opened.intent)
            .unwrap();
        let calls_before = rig.fixture.server_calls().len();
        let generation = rig.publish_changed_profile().await;
        assert!(generation >= 2);
        assert_eq!(
            rig.owner.window_snapshot(opened.intent).unwrap().state,
            WindowState::Changed
        );
        assert_eq!(opened_record.phase(), WindowPhase::Changed);
        assert_eq!(rig.host.active_count(), 1);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);
        assert_eq!(rig.fixture.server_calls().len(), calls_before);
        assert_eq!(
            rig.runtime
                .open(RememberedOpenRequest {
                    action: Some(action),
                    module: "notes".into(),
                    duplicate: false,
                })
                .await,
            Err(ScopedHostRuntimeError::Unavailable)
        );
        assert_eq!(rig.fixture.server_calls().len(), calls_before);
        assert_eq!(rig.host.active_count(), 1);
        assert!(rig.host.present_calls().is_empty());

        assert!(rig.host.simulate_user_close(opened.intent));
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_eq!(rig.runtime.lifecycle().window_count(), 0);
        assert_eq!(
            rig.owner.window_snapshot(opened.intent).unwrap().state,
            WindowState::Closed
        );
        assert!(
            rig.runtime
                .list()
                .await
                .unwrap()
                .iter()
                .any(|summary| summary.action == action
                    && summary.phase == RememberedModulePhase::Remembered)
        );
        rig.runtime.close_window(opened.intent).await.unwrap();
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn remote_connection_returns_unavailable_without_focus_or_grants() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let remote = rig
            .connection
            .publish_unavailable(ConnectionKind::UnsupportedRemote, Some("remote".into()));
        rig.fixture.set_snapshot(remote);
        rig.runtime.connection_changed();
        assert_eq!(
            rig.runtime.list().await,
            Err(ScopedHostRuntimeError::UnsupportedRemote)
        );
        assert_eq!(
            rig.runtime.status(action).await,
            Err(ScopedHostRuntimeError::UnsupportedRemote)
        );
        assert_eq!(
            rig.runtime.review("notes".into(), None).await,
            Err(ScopedHostRuntimeError::UnsupportedRemote)
        );
        assert_eq!(
            rig.runtime.confirm(action).await,
            Err(ScopedHostRuntimeError::UnsupportedRemote)
        );
        assert_eq!(
            rig.runtime.reconcile(action).await,
            Err(ScopedHostRuntimeError::UnsupportedRemote)
        );
        assert_eq!(
            rig.runtime
                .open(RememberedOpenRequest {
                    action: Some(action),
                    module: "notes".into(),
                    duplicate: false,
                })
                .await,
            Err(ScopedHostRuntimeError::UnsupportedRemote)
        );
        assert_eq!(
            rig.runtime.duplicate(action, "notes".into()).await,
            Err(ScopedHostRuntimeError::UnsupportedRemote)
        );
        assert_eq!(
            rig.runtime.forget(action).await,
            Err(ScopedHostRuntimeError::UnsupportedRemote)
        );
        assert_eq!(
            rig.runtime.retry_forget(action).await,
            Err(ScopedHostRuntimeError::UnsupportedRemote)
        );
        assert!(rig.host.open_calls().is_empty());
        assert!(rig.host.present_calls().is_empty());
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 0);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn offline_forget_retry_stays_explicitly_pending_until_local_connection_returns() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        // Publish a real disconnect snapshot and synchronously fence authority.
        let offline = rig
            .connection
            .publish_unavailable(ConnectionKind::Disconnected, None);
        rig.fixture.set_snapshot(offline);
        rig.runtime.connection_changed();
        let pending = rig.runtime.forget(action).await.unwrap();
        assert_eq!(pending.phase, RememberedForgetPhase::Pending);
        assert!(pending.local_purge_complete);
        assert!(!pending.hub_revoke_complete);
        assert_eq!(rig.hidden.calls.lock().unwrap().len(), 1);
        let retry_pending = rig.runtime.retry_forget(action).await.unwrap();
        assert_eq!(retry_pending, pending);
        assert!(!retry_pending.hub_revoke_complete);

        let online = rig.connection.publish_local("studio");
        rig.fixture.set_snapshot(online);
        rig.runtime.sync_connection_fence();
        let complete = rig.runtime.retry_forget(action).await.unwrap();
        assert_eq!(complete.phase, RememberedForgetPhase::Forgotten);
        assert!(complete.local_purge_complete);
        assert!(complete.hub_revoke_complete);
        assert!(rig.runtime.list().await.unwrap().is_empty());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn keychain_failures_return_precise_states_and_pending_cleanup_is_visible() {
        let rig = TestRig::new().await;
        rig.fixture.set_vault_fail_store(true);
        assert_eq!(
            rig.runtime
                .review("notes".into(), Some("Notes".into()))
                .await,
            Err(ScopedHostRuntimeError::VaultUnavailable)
        );
        assert!(rig.runtime.list().await.unwrap().is_empty());

        rig.fixture.set_vault_fail_delete(true);
        assert_eq!(
            rig.runtime
                .review("notes".into(), Some("Notes".into()))
                .await,
            Err(ScopedHostRuntimeError::CleanupPending)
        );
        let summaries = rig.runtime.list().await.unwrap();
        assert_eq!(summaries.len(), 1, "{summaries:?}");
        assert_eq!(summaries[0].phase, RememberedModulePhase::PendingForget);
        assert!(!summaries[0].local_purge_complete);
        assert!(!summaries[0].hub_revoke_complete);
        let action = summaries[0].action;
        rig.fixture.set_vault_fail_store(false);
        rig.fixture.set_vault_fail_delete(false);
        let forgotten = rig.runtime.forget(action).await.unwrap();
        assert_eq!(forgotten.phase, RememberedForgetPhase::Forgotten);
        assert!(forgotten.local_purge_complete);
        assert!(forgotten.hub_revoke_complete);
        assert!(rig.runtime.list().await.unwrap().is_empty());
        rig.shutdown().await;
    }

    async fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if condition() {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "condition did not become true before timeout"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn held_present_vs_profile_fence_never_returns_focused() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let opened = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        let opened_record = rig
            .runtime
            .lifecycle()
            .window_record(opened.intent)
            .unwrap();
        let (entered, release) = rig.host.hold_next_present();
        let open_task = {
            let runtime = rig.runtime.clone();
            tokio::spawn(async move {
                runtime
                    .open(RememberedOpenRequest {
                        action: Some(action),
                        module: "notes".into(),
                        duplicate: false,
                    })
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .expect("present entered")
            .unwrap();
        rig.publish_changed_profile().await;
        release.send(()).unwrap();
        let result = tokio::time::timeout(Duration::from_secs(2), open_task)
            .await
            .expect("open completes")
            .unwrap();
        assert!(
            result.is_err(),
            "profile-fenced presentation must not report Focused: {result:?}"
        );
        assert_eq!(rig.host.active_count(), 1);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);
        assert_eq!(opened_record.phase(), WindowPhase::Changed);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn held_present_vs_forget_never_returns_focused_and_releases_hook_once() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let opened = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        let opened_record = rig
            .runtime
            .lifecycle()
            .window_record(opened.intent)
            .unwrap();
        let (entered, release) = rig.host.hold_next_present();
        let open_task = {
            let runtime = rig.runtime.clone();
            tokio::spawn(async move {
                runtime
                    .open(RememberedOpenRequest {
                        action: Some(action),
                        module: "notes".into(),
                        duplicate: false,
                    })
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .expect("present entered")
            .unwrap();
        let forget_task = {
            let runtime = rig.runtime.clone();
            tokio::spawn(async move { runtime.forget(action).await })
        };
        wait_until(|| rig.runtime.lifecycle().window_count() == 0).await;
        release.send(()).unwrap();
        let result = tokio::time::timeout(Duration::from_secs(2), open_task)
            .await
            .expect("open completes")
            .unwrap();
        assert!(
            result.is_err(),
            "Forgotten/concealed presentation must not report Focused: {result:?}"
        );
        let forget = tokio::time::timeout(Duration::from_secs(5), forget_task)
            .await
            .expect("forget completes")
            .unwrap()
            .expect("forget result");
        assert!(matches!(
            forget.phase,
            RememberedForgetPhase::Pending | RememberedForgetPhase::Forgotten
        ));
        assert_eq!(opened_record.phase(), WindowPhase::Disposed);
        assert_eq!(rig.host.active_count(), 0);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_eq!(rig.runtime.lifecycle().window_count(), 0);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn held_present_vs_changed_window_never_returns_focused() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let opened = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        let opened_record = rig
            .runtime
            .lifecycle()
            .window_record(opened.intent)
            .unwrap();
        let (entered, release) = rig.host.hold_next_present();
        let open_task = {
            let runtime = rig.runtime.clone();
            tokio::spawn(async move {
                runtime
                    .open(RememberedOpenRequest {
                        action: Some(action),
                        module: "notes".into(),
                        duplicate: false,
                    })
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .expect("present entered")
            .unwrap();
        rig.runtime
            .lifecycle()
            .mark_changed(opened.intent)
            .await
            .expect("mark changed");
        release.send(()).unwrap();
        let result = tokio::time::timeout(Duration::from_secs(2), open_task)
            .await
            .expect("open completes")
            .unwrap();
        assert!(
            result.is_err(),
            "Changed window must not report Focused: {result:?}"
        );
        assert_eq!(opened_record.phase(), WindowPhase::Changed);
        assert_eq!(rig.host.active_count(), 1);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn simultaneous_reopen_and_ordinary_open_keep_one_fresh_intended_slot() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let old = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        let old_record = rig.runtime.lifecycle().window_record(old.intent).unwrap();
        rig.runtime
            .lifecycle()
            .mark_changed(old.intent)
            .await
            .expect("mark changed");
        let (open_entered, open_release) = rig.host.hold_next_open();
        let reopen_task = {
            let runtime = rig.runtime.clone();
            tokio::spawn(async move { runtime.reopen(old.intent).await })
        };
        tokio::time::timeout(Duration::from_secs(2), open_entered)
            .await
            .expect("reopen host open entered")
            .unwrap();
        let fresh = rig
            .runtime
            .lifecycle()
            .live_windows_for_action(action, "notes")
            .into_iter()
            .next()
            .expect("fresh lifecycle slot");
        assert_eq!(fresh.phase, WindowPhase::Attaching);
        assert!(
            rig.runtime
                .opening_hosts
                .lock()
                .unwrap()
                .contains(&fresh.intent)
        );
        let ordinary_task = {
            let runtime = rig.runtime.clone();
            tokio::spawn(async move {
                runtime
                    .open(RememberedOpenRequest {
                        action: Some(action),
                        module: "notes".into(),
                        duplicate: false,
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        // The ordinary open is serialized behind Reopen and cannot close the
        // fresh lifecycle slot while its host window is still being inserted.
        assert_eq!(rig.runtime.lifecycle().window_count(), 1);
        assert_eq!(
            rig.runtime
                .lifecycle()
                .window_record(fresh.intent)
                .expect("fresh record still present")
                .phase(),
            WindowPhase::Attaching
        );
        open_release.send(()).unwrap();
        let reopened = tokio::time::timeout(Duration::from_secs(3), reopen_task)
            .await
            .expect("reopen completes")
            .unwrap()
            .expect("reopen succeeds");
        let ordinary = tokio::time::timeout(Duration::from_secs(3), ordinary_task)
            .await
            .expect("ordinary completes")
            .unwrap()
            .expect("ordinary open focuses fresh intended slot");
        assert_eq!(reopened.state, RememberedOpenState::Opened);
        assert_eq!(reopened.intent, fresh.intent);
        assert_eq!(ordinary.state, RememberedOpenState::Focused);
        assert_eq!(ordinary.intent, fresh.intent);
        assert_eq!(rig.runtime.lifecycle().window_count(), 1);
        assert_eq!(rig.host.active_count(), 1);
        assert_eq!(rig.host.present_calls(), vec![fresh.intent]);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 2);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_eq!(old_record.phase(), WindowPhase::Disposed);
        let released = rig.released.clone();
        rig.shutdown().await;
        assert_eq!(released.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn stale_attaching_without_in_flight_host_open_is_closed_but_in_flight_slot_is_not() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let old = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        let old_record = rig.runtime.lifecycle().window_record(old.intent).unwrap();
        rig.runtime
            .lifecycle()
            .mark_changed(old.intent)
            .await
            .expect("mark changed");
        let fresh = rig
            .runtime
            .lifecycle()
            .reopen(old.intent)
            .await
            .expect("lifecycle reopen creates attaching slot");
        let fresh_record = rig.runtime.lifecycle().window_record(fresh.intent).unwrap();
        assert_eq!(fresh_record.phase(), WindowPhase::Attaching);
        rig.runtime
            .opening_hosts
            .lock()
            .unwrap()
            .insert(fresh.intent);
        let result = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await;
        assert_eq!(result, Err(ScopedHostRuntimeError::WindowHostUnavailable));
        assert_eq!(
            rig.runtime
                .lifecycle()
                .window_record(fresh.intent)
                .expect("in-flight attaching slot must not be closed")
                .phase(),
            WindowPhase::Attaching
        );
        assert!(!rig.host.close_calls().contains(&fresh.intent));

        // Once no host open is in flight, a stale Attaching slot with no
        // native handle is closed and the ordinary open creates a fresh slot.
        rig.runtime
            .opening_hosts
            .lock()
            .unwrap()
            .remove(&fresh.intent);
        let reopened = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .expect("open replaces stale attaching slot");
        assert_eq!(reopened.state, RememberedOpenState::Opened);
        assert_ne!(reopened.intent, fresh.intent);
        assert!(
            rig.runtime
                .lifecycle()
                .window_record(fresh.intent)
                .is_none(),
            "stale lifecycle slot should be closed and removed"
        );
        assert_eq!(fresh_record.phase(), WindowPhase::Disposed);
        assert_eq!(old_record.phase(), WindowPhase::Disposed);
        assert_eq!(rig.runtime.lifecycle().window_count(), 1);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn held_present_allows_benign_attach_and_renewal_phase_transitions() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let opened = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        let record = rig
            .runtime
            .lifecycle()
            .window_record(opened.intent)
            .unwrap();
        assert_eq!(record.phase(), WindowPhase::Attaching);

        let (entered, release) = rig.host.hold_next_present();
        let open_task = {
            let runtime = rig.runtime.clone();
            tokio::spawn(async move {
                runtime
                    .open(RememberedOpenRequest {
                        action: Some(action),
                        module: "notes".into(),
                        duplicate: false,
                    })
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .expect("present entered")
            .unwrap();
        record.set_phase(WindowPhase::Open);
        release.send(()).unwrap();
        let focused = tokio::time::timeout(Duration::from_secs(2), open_task)
            .await
            .expect("open completes")
            .unwrap()
            .expect("benign attach completion keeps focus valid");
        assert_eq!(focused.state, RememberedOpenState::Focused);
        assert_eq!(focused.intent, opened.intent);
        assert_eq!(record.phase(), WindowPhase::Open);

        let (entered, release) = rig.host.hold_next_present();
        let open_task = {
            let runtime = rig.runtime.clone();
            tokio::spawn(async move {
                runtime
                    .open(RememberedOpenRequest {
                        action: Some(action),
                        module: "notes".into(),
                        duplicate: false,
                    })
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .expect("renewal present entered")
            .unwrap();
        record.set_phase(WindowPhase::Paused);
        record.set_phase(WindowPhase::Validating);
        record.set_phase(WindowPhase::Committing);
        record.set_phase(WindowPhase::Open);
        release.send(()).unwrap();
        let focused = tokio::time::timeout(Duration::from_secs(2), open_task)
            .await
            .expect("renewal open completes")
            .unwrap()
            .expect("benign renewal transition keeps focus valid");
        assert_eq!(focused.state, RememberedOpenState::Focused);
        assert_eq!(focused.intent, opened.intent);
        assert_eq!(record.phase(), WindowPhase::Open);
        assert_eq!(rig.host.present_calls().len(), 2);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn held_present_rejects_terminal_conceal_and_dispose_races() {
        for terminal in [WindowPhase::Concealed, WindowPhase::Disposed] {
            let rig = TestRig::new().await;
            let action = rig.remember("notes").await;
            let opened = rig
                .runtime
                .open(RememberedOpenRequest {
                    action: Some(action),
                    module: "notes".into(),
                    duplicate: false,
                })
                .await
                .unwrap();
            let record = rig
                .runtime
                .lifecycle()
                .window_record(opened.intent)
                .unwrap();
            let (entered, release) = rig.host.hold_next_present();
            let open_task = {
                let runtime = rig.runtime.clone();
                tokio::spawn(async move {
                    runtime
                        .open(RememberedOpenRequest {
                            action: Some(action),
                            module: "notes".into(),
                            duplicate: false,
                        })
                        .await
                })
            };
            tokio::time::timeout(Duration::from_secs(2), entered)
                .await
                .expect("present entered")
                .unwrap();
            record.set_phase(terminal);
            release.send(()).unwrap();
            let result = tokio::time::timeout(Duration::from_secs(2), open_task)
                .await
                .expect("open completes")
                .unwrap();
            assert!(
                result.is_err(),
                "terminal {terminal:?} presentation must not report Focused: {result:?}"
            );
            assert_eq!(record.phase(), terminal);
            assert_eq!(rig.host.active_count(), 1);
            assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
            assert_eq!(rig.released.load(Ordering::SeqCst), 0);
            rig.shutdown().await;
        }
    }

    async fn assert_held_health_probe_rejected(
        mode: u8,
        verified: Result<(String, Uuid), String>,
        label: &str,
    ) {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let opened = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        let record = rig
            .runtime
            .lifecycle()
            .window_record(opened.intent)
            .unwrap();
        let installation = Uuid::new_v4();
        let probe = Arc::new(FakeLocalHealthProbe::new("studio", installation));
        probe.set_result(verified);
        let (entered, release) = rig.runtime.hold_next_health_publication();
        rig.runtime.start_local_health_monitor(
            "studio".into(),
            installation,
            probe,
            Duration::from_millis(1),
        );
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .expect("health proof reached publication gate")
            .unwrap();

        let mut deferred_profile_generation = None;
        let explicit = match mode {
            0 => {
                let snapshot = rig
                    .connection
                    .publish_unavailable(ConnectionKind::Disconnected, None);
                rig.fixture.set_snapshot(snapshot.clone());
                rig.runtime.connection_changed();
                snapshot
            }
            1 => {
                let snapshot = rig
                    .connection
                    .publish_unavailable(ConnectionKind::UnsupportedRemote, Some("other".into()));
                rig.fixture.set_snapshot(snapshot.clone());
                rig.runtime.connection_changed();
                snapshot
            }
            2 => {
                let generation = rig.connection.bump_profile_generation();
                let snapshot = rig
                    .connection
                    .publish_unavailable(ConnectionKind::Disconnected, None);
                rig.fixture.set_snapshot(snapshot.clone());
                deferred_profile_generation = Some(generation);
                snapshot
            }
            3 => {
                let snapshot = rig.connection.publish_local("other");
                rig.fixture.set_snapshot(snapshot.clone());
                rig.runtime.sync_connection_fence();
                snapshot
            }
            _ => {
                rig.runtime.stop_local_health_monitor();
                let snapshot = rig
                    .connection
                    .publish_unavailable(ConnectionKind::Disconnected, None);
                rig.fixture.set_snapshot(snapshot.clone());
                rig.runtime.connection_changed();
                snapshot
            }
        };
        let _ = release.send(());
        wait_until(|| rig.runtime.local_monitor_finished()).await;
        if let Some(generation) = deferred_profile_generation {
            rig.runtime.profile_changed(generation);
            rig.runtime.connection_changed();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            rig.connection.snapshot(),
            explicit,
            "{label}: stale health result overwrote explicit connection state"
        );
        assert_eq!(
            record.phase(),
            WindowPhase::Changed,
            "{label}: explicit switch did not fence lifecycle window"
        );
        assert_eq!(
            rig.owner.window_snapshot(opened.intent).unwrap().state,
            WindowState::Changed,
            "{label}: explicit switch did not fence owner window"
        );
        assert!(
            !rig.runtime.has_connection_retry_task(),
            "{label}: rejected health result scheduled a recovery retry"
        );
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn held_health_probe_publication_never_overwrites_explicit_transitions() {
        let installation = Uuid::new_v4();
        let switches = [
            (0u8, "disconnect"),
            (1, "unsupported-remote"),
            (2, "new-profile"),
            (3, "new-local-target"),
            (4, "explicit-stop"),
        ];
        for (mode, label) in switches {
            assert_held_health_probe_rejected(
                mode,
                Ok(("studio".into(), installation)),
                &format!("stale success vs {label}"),
            )
            .await;
        }
        for (mode, label) in [(1u8, "unsupported-remote"), (3, "new-local-target")] {
            assert_held_health_probe_rejected(
                mode,
                Err("stale daemon loss".into()),
                &format!("stale failure vs {label}"),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn shutdown_during_health_recovery_retry_releases_resources_without_late_work() {
        let rig = TestRig::new().await;
        let first_action = rig.remember("notes").await;
        let second_action = rig.remember("other").await;
        let offline = rig
            .connection
            .publish_unavailable(ConnectionKind::Disconnected, None);
        rig.fixture.set_snapshot(offline);
        rig.runtime.connection_changed();
        let first_pending = rig.runtime.forget(first_action).await.unwrap();
        assert_eq!(first_pending.phase, RememberedForgetPhase::Pending);
        assert!(first_pending.local_purge_complete);
        assert!(!first_pending.hub_revoke_complete);
        let hidden_calls_after_first = rig.hidden.calls.lock().unwrap().len();
        assert_eq!(hidden_calls_after_first, 1);
        let second_begin = rig.owner.begin_forget_with_revoke(second_action).unwrap();
        assert!(matches!(
            second_begin.progress,
            ForgetProgress::Pending {
                local_purge_complete: false,
                hub_revoke_complete: false,
                ..
            }
        ));
        let targets = rig.owner.pending_forget_targets().unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].action, first_action);
        assert_eq!(targets[1].action, second_action);

        let installation = Uuid::new_v4();
        let probe = Arc::new(FakeLocalHealthProbe::new("studio", installation));
        probe.set_result(Err("disconnected".into()));
        let online = rig.connection.publish_local("studio");
        rig.fixture.set_snapshot(online);
        rig.runtime.sync_connection_fence();
        let (revoke_entered, revoke_release) = rig.fixture.hold_next_revoke();
        rig.runtime.start_local_health_monitor(
            "studio".into(),
            installation,
            probe.clone(),
            Duration::from_millis(5),
        );
        wait_until(|| rig.connection.snapshot().kind == ConnectionKind::Disconnected).await;
        let lost = rig.connection.snapshot();
        let predicted_recovery = LocalConnectionSnapshot {
            profile_generation: lost.profile_generation,
            connection_epoch: lost.connection_epoch.saturating_add(1),
            kind: ConnectionKind::Local,
            machine: Some("studio".into()),
        };
        // Production coordinator reads this same shared cell; the test
        // coordinator has a separate fixture snapshot, so mirror the exact
        // predicted recovery snapshot before releasing the healthy proof.
        rig.fixture.set_snapshot(predicted_recovery.clone());
        probe.set_result(Ok(("studio".into(), installation)));
        tokio::time::timeout(Duration::from_secs(3), revoke_entered)
            .await
            .expect("health recovery retry reached held hub revoke")
            .unwrap();
        let recovered = rig.connection.snapshot();
        assert_eq!(recovered, predicted_recovery);
        assert!(recovered.connection_epoch > lost.connection_epoch);
        let port = rig.runtime.port();

        tokio::time::timeout(Duration::from_secs(2), rig.runtime.shutdown())
            .await
            .expect("shutdown must not wait on held hub retry");

        let mut persisted: Profile =
            serde_json::from_slice(&std::fs::read(&rig.profile_path).unwrap()).unwrap();
        let guard = prepare_profile_port(&mut persisted, &rig.profile_path, &rig.webkit_dir)
            .expect("shutdown released profile lock and listener port promptly");
        assert_eq!(guard.port(), port);
        drop(guard);

        let _ = revoke_release.send(());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            rig.connection.snapshot(),
            recovered,
            "shutdown allowed late health recovery publication"
        );
        assert_eq!(
            rig.hidden.calls.lock().unwrap().len(),
            hidden_calls_after_first,
            "shutdown allowed late local purge"
        );
        let first_target = rig.owner.pending_forget_target(first_action).unwrap();
        assert!(first_target.local_purge_complete);
        assert!(!first_target.hub_revoke_complete);
        let second_target = rig.owner.pending_forget_target(second_action).unwrap();
        assert!(!second_target.local_purge_complete);
        assert!(!second_target.hub_revoke_complete);
        assert!(!rig.runtime.has_connection_retry_task());
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn canceled_open_future_retires_pending_local_slot_and_releases_hook_once() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let (entered, _release) = rig.host.hold_next_open();
        let open_task = {
            let runtime = rig.runtime.clone();
            tokio::spawn(async move {
                runtime
                    .open(RememberedOpenRequest {
                        action: Some(action),
                        module: "notes".into(),
                        duplicate: false,
                    })
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .expect("host open entered")
            .unwrap();
        open_task.abort();
        assert!(open_task.await.unwrap_err().is_cancelled());
        assert_eq!(rig.runtime.lifecycle().window_count(), 0);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        assert_eq!(rig.host.active_count(), 0);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn dropped_review_during_post_review_guard_retires_only_exact_pending_review() {
        let rig = TestRig::new().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let entered: Arc<Mutex<Option<oneshot::Sender<()>>>> =
            Arc::new(Mutex::new(Some(entered_tx)));
        let release: Arc<Mutex<Option<oneshot::Receiver<()>>>> =
            Arc::new(Mutex::new(Some(release_rx)));
        let guard: RuntimeCommandGuard = Arc::new(move || {
            let call = calls.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                return Box::pin(async { true });
            }
            let entered = entered.lock().unwrap().take();
            let release = release.lock().unwrap().take();
            Box::pin(async move {
                if let Some(entered) = entered {
                    let _ = entered.send(());
                }
                if let Some(release) = release {
                    let _ = release.await;
                }
                true
            })
        });
        let review_task = {
            let runtime = rig.runtime.clone();
            let guard = guard.clone();
            tokio::spawn(async move {
                runtime
                    .review_guarded("notes".into(), Some("Notes".into()), Some(&guard))
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), entered_rx)
            .await
            .expect("post-review guard entered")
            .unwrap();
        review_task.abort();
        assert!(review_task.await.unwrap_err().is_cancelled());
        assert!(rig.owner.approval_summaries().unwrap().is_empty());
        let _ = release_tx.send(());
        // A newer explicit review gets a distinct action and is not swept by
        // the canceled review's exact-action cleanup.
        let newer = rig
            .runtime
            .review("notes".into(), Some("Notes".into()))
            .await
            .expect("newer review");
        assert_eq!(newer.action, {
            let summaries = rig.owner.approval_summaries().unwrap();
            assert_eq!(summaries.len(), 1);
            summaries[0].action
        });
        let confirmed = rig
            .runtime
            .confirm(newer.action)
            .await
            .expect("confirm newer");
        assert_eq!(confirmed.phase, RememberedConfirmPhase::Remembered);
        assert!(matches!(
            rig.owner
                .approval_summary(newer.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Remembered { .. }
        ));
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn local_health_monitor_fences_loss_and_recovers_same_identity_without_retarget() {
        let rig = TestRig::new().await;
        let action = rig.remember("notes").await;
        let old = rig
            .runtime
            .open(RememberedOpenRequest {
                action: Some(action),
                module: "notes".into(),
                duplicate: false,
            })
            .await
            .unwrap();
        let old_record = rig.runtime.lifecycle().window_record(old.intent).unwrap();
        let installation = Uuid::new_v4();
        let probe = Arc::new(FakeLocalHealthProbe::new("studio", installation));
        rig.runtime.start_local_health_monitor(
            "studio".into(),
            installation,
            probe.clone(),
            Duration::from_millis(10),
        );
        wait_until(|| probe.calls() >= 1).await;
        let before_loss = rig.connection.snapshot();
        assert_eq!(before_loss.kind, ConnectionKind::Local);

        probe.set_result(Err("local daemon stopped".into()));
        wait_until(|| rig.connection.snapshot().kind == ConnectionKind::Disconnected).await;
        let lost = rig.connection.snapshot();
        assert!(lost.connection_epoch > before_loss.connection_epoch);
        assert_eq!(
            rig.owner.window_snapshot(old.intent).unwrap().state,
            WindowState::Changed
        );
        assert_eq!(old_record.phase(), WindowPhase::Changed);
        assert_eq!(rig.host.active_count(), 1);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(rig.released.load(Ordering::SeqCst), 0);
        assert_eq!(
            rig.runtime
                .open(RememberedOpenRequest {
                    action: Some(action),
                    module: "notes".into(),
                    duplicate: false,
                })
                .await,
            Err(ScopedHostRuntimeError::Unavailable)
        );
        assert!(rig.host.present_calls().is_empty());

        // A different daemon installation is never accepted as reconnect.
        probe.set_result(Ok(("studio".into(), Uuid::new_v4())));
        let calls_before_mismatch = probe.calls();
        wait_until(|| probe.calls() > calls_before_mismatch + 1).await;
        assert_eq!(rig.connection.snapshot().kind, ConnectionKind::Disconnected);

        probe.set_result(Ok(("studio".into(), installation)));
        wait_until(|| rig.connection.snapshot().kind == ConnectionKind::Local).await;
        let recovered = rig.connection.snapshot();
        assert!(recovered.connection_epoch > lost.connection_epoch);
        assert_eq!(recovered.machine.as_deref(), Some("studio"));
        // Mirror the production shared snapshot into the test coordinator,
        // then observe it through the owner fence.
        rig.fixture.set_snapshot(recovered);
        rig.runtime.sync_connection_fence();
        assert_eq!(old_record.phase(), WindowPhase::Changed);
        assert_eq!(
            rig.runtime
                .open(RememberedOpenRequest {
                    action: Some(action),
                    module: "notes".into(),
                    duplicate: false,
                })
                .await,
            Err(ScopedHostRuntimeError::ReviewChanged)
        );
        assert!(rig.host.present_calls().is_empty());

        let reopened = rig
            .runtime
            .reopen(old.intent)
            .await
            .expect("explicit fresh reopen after verified same-identity recovery");
        assert_eq!(reopened.state, RememberedOpenState::Opened);
        assert_ne!(reopened.intent, old.intent);
        let fresh = rig
            .runtime
            .lifecycle()
            .window_record(reopened.intent)
            .expect("fresh record");
        assert_eq!(fresh.phase(), WindowPhase::Attaching);
        assert_ne!(fresh.token, old_record.token);
        assert_eq!(old_record.phase(), WindowPhase::Disposed);
        assert_eq!(rig.runtime.lifecycle().window_count(), 1);
        assert_eq!(rig.acquired.load(Ordering::SeqCst), 2);
        assert_eq!(rig.released.load(Ordering::SeqCst), 1);
        let released = rig.released.clone();
        rig.shutdown().await;
        assert_eq!(released.load(Ordering::SeqCst), 2);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn production_gtk_host_and_hidden_purge_dispatcher_errors_and_drop_cleanup() {
        let intent = WindowIntentId::new();
        let scheduled = Arc::new(AtomicUsize::new(0));
        let dispatcher = MainThreadDispatcher::custom({
            let scheduled = scheduled.clone();
            move |_job| {
                scheduled.fetch_add(1, Ordering::SeqCst);
                Err("injected dispatcher unavailable".into())
            }
        });
        let host = GtkNativeWindowHost::for_test(dispatcher.clone(), None);
        assert!(
            host.present(intent)
                .await
                .unwrap_err()
                .contains("schedule native window present")
        );
        assert!(
            host.close(intent)
                .await
                .unwrap_err()
                .contains("schedule native window close")
        );
        assert!(
            host.close_all()
                .await
                .unwrap_err()
                .contains("schedule native window close-all")
        );
        host.close_scheduled(intent);
        let before_drop = scheduled.load(Ordering::SeqCst);
        drop(host);
        assert_eq!(scheduled.load(Ordering::SeqCst), before_drop + 1);
        let purge = ProductionHiddenPurgeExecutor::with_dispatcher(dispatcher);
        let scope = {
            use crate::scoped_approvals::{Destination, PurgeScope};
            PurgeScope {
                version: 1,
                installation: Uuid::new_v4(),
                approval: Uuid::new_v4(),
                generation: Uuid::new_v4(),
                device: Uuid::new_v4(),
                destination: Destination::Module { id: "notes".into() },
            }
        };
        assert!(
            purge
                .purge_scope(
                    scope.clone(),
                    "http://trusted.orqella.localhost:1",
                    Path::new("/tmp")
                )
                .await
                .unwrap_err()
                .contains("schedule hidden purge")
        );

        // A successful dispatch that drops the job without running it surfaces
        // the bounded "main-thread job dropped" failure paths.
        let drop_dispatcher = MainThreadDispatcher::custom(|_job| Ok(()));
        let drop_host = GtkNativeWindowHost::for_test(drop_dispatcher.clone(), None);
        assert!(
            drop_host
                .present(intent)
                .await
                .unwrap_err()
                .contains("main-thread job dropped")
        );
        assert!(
            drop_host
                .close(intent)
                .await
                .unwrap_err()
                .contains("main-thread job dropped")
        );
        assert!(
            drop_host
                .close_all()
                .await
                .unwrap_err()
                .contains("main-thread job dropped")
        );
        let drop_purge = ProductionHiddenPurgeExecutor::with_dispatcher(drop_dispatcher);
        assert!(
            drop_purge
                .purge_scope(
                    scope,
                    "http://trusted.orqella.localhost:1",
                    Path::new("/tmp")
                )
                .await
                .unwrap_err()
                .contains("main-thread job dropped")
        );
    }
}
