//! Native scoped host bridge state and trusted-top adapter injection.
//!
//! The adapter is injected only into the trusted top document's main frame;
//! the native handler and delivery shim live in a separate isolated content
//! world injected only into the top frame. The same-window MessagePort
//! handshake between them is observable by other scripts in the trusted top
//! main world and is not treated as secret there. The boundary is the pinned
//! trusted top script closure versus module/work subframes; no untrusted
//! top-page scripts are supported. Transport requests use per-window
//! capability URLs handled by the native listener; only attach/control
//! envelopes use the narrow script-message handler. No page cookie or lease
//! material ever enters JS.

use super::assets::BRIDGE_PROTOCOL;
use super::dispatch::{DispatchPermit, DispatchRequest};
use super::lease::{
    CandidateAttempt, HostCasConfirmation, LeaseAuthorization, LeaseUse, ScopedHostError,
    WindowBinding, WindowEvent, WindowSnapshot,
};
use super::owner::{ScopedHostForgetOutcome, ScopedHostOwner};
use super::socket::{ScopedSocket, ScopedSocketError, ScopedSocketRequest};
use super::transport::{
    ScopedHttpError, ScopedHttpExchange, ScopedHttpRequest, ScopedResponseHead, valid_module_id,
};
use crate::approval_coordinator::{
    CoordinatorError, LocalConnectionProbe, NativeRenewalGrant, SealedPageLease, WindowIntentId,
};
use crate::scoped_approvals::{
    ApprovalPersistence, CredentialVault, Destination, ForgetRetryTarget, ForgetToken,
    PurgeCompletion, PurgeScope,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) type BackendFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type UiDeliver = Arc<dyn Fn(String) + Send + Sync + 'static>;

const MAX_CONTROL_MESSAGE_BYTES: usize = 64 * 1024;
const CONTROL_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const HANDLER_NAME: &str = "orqellaScopedHost";
pub(crate) const NATIVE_WORLD_NAME: &str = "orqella-scoped-native-v1";
pub(crate) const NATIVE_DELIVER_FUNCTION: &str = "__orqellaScopedNativeDeliver";

/// Narrow crate-private backend seam over the accepted combined owner. The
/// listener and window harness never reach around this to coordinator state.
pub(crate) trait ScopedHostBackend: Send + Sync + 'static {
    fn authorize_request<'a>(
        &'a self,
        window_intent: WindowIntentId,
        use_kind: LeaseUse,
    ) -> BackendFuture<'a, Result<LeaseAuthorization, ScopedHostError>>;
    fn begin_dispatch<'a>(
        &'a self,
        authorization: &'a LeaseAuthorization,
        request: DispatchRequest<'a>,
    ) -> BackendFuture<'a, Result<DispatchPermit, ScopedHostError>>;
    fn send_http<'a>(
        &'a self,
        permit: DispatchPermit,
        request: ScopedHttpRequest,
    ) -> BackendFuture<'a, Result<ScopedHttpExchange, ScopedHttpError>>;
    fn head<'a>(
        &'a self,
        exchange: &'a mut ScopedHttpExchange,
    ) -> BackendFuture<'a, Result<ScopedResponseHead, ScopedHttpError>>;
    fn next_chunk<'a>(
        &'a self,
        exchange: &'a mut ScopedHttpExchange,
    ) -> BackendFuture<'a, Result<Option<Vec<u8>>, ScopedHttpError>>;
    fn open_socket<'a>(
        &'a self,
        permit: DispatchPermit,
        request: ScopedSocketRequest,
    ) -> BackendFuture<'a, Result<ScopedSocket, ScopedSocketError>>;
    fn window_snapshot(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowSnapshot, ScopedHostError>;
    fn open_window(
        &self,
        window_intent: WindowIntentId,
        binding: WindowBinding,
    ) -> Result<WindowSnapshot, ScopedHostError>;
    fn mark_host_ready(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError>;
    fn prepare_candidate<'a>(
        &'a self,
        window_intent: WindowIntentId,
        lease: SealedPageLease,
    ) -> BackendFuture<'a, Result<CandidateAttempt, ScopedHostError>>;
    fn activate_initial<'a>(
        &'a self,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> BackendFuture<'a, Result<WindowEvent, ScopedHostError>>;
    fn activate_candidate<'a>(
        &'a self,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> BackendFuture<'a, Result<WindowEvent, ScopedHostError>>;
    fn reject_candidate(
        &self,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> Result<WindowEvent, ScopedHostError>;
    fn fence_window_changed(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError>;
    fn request_renewal<'a>(
        &'a self,
        action: Uuid,
        window_intent: WindowIntentId,
    ) -> BackendFuture<'a, Result<NativeRenewalGrant, CoordinatorError>>;
    fn redeem_renewal_for_host<'a>(
        &'a self,
        grant: &'a NativeRenewalGrant,
        window_intent: WindowIntentId,
    ) -> BackendFuture<'a, Result<SealedPageLease, CoordinatorError>>;
    fn begin_forget_with_revoke(
        &self,
        action: Uuid,
    ) -> Result<ScopedHostForgetOutcome, CoordinatorError>;
    fn retry_forget_with_revoke<'a>(
        &'a self,
        action: Uuid,
    ) -> BackendFuture<'a, Result<ScopedHostForgetOutcome, CoordinatorError>>;
    fn acknowledge_forget_purge(
        &self,
        action: Uuid,
        token: &ForgetToken,
        completion: &PurgeCompletion,
    ) -> Result<ScopedHostForgetOutcome, CoordinatorError>;
    fn pending_forget_target(&self, action: Uuid) -> Result<ForgetRetryTarget, CoordinatorError>;
    fn pending_forget_targets(&self) -> Result<Vec<ForgetRetryTarget>, CoordinatorError>;
    fn fence_pending_forget(&self, action: Uuid, scope: Option<&PurgeScope>) -> Vec<WindowEvent>;
    fn sync_connection_fence(&self) -> Vec<WindowEvent>;
    fn drain_window_events(&self) -> Vec<WindowEvent>;
    fn close_window(&self, window_intent: WindowIntentId) -> Result<WindowEvent, ScopedHostError>;
    fn suspend_window(&self, window_intent: WindowIntentId)
    -> Result<WindowEvent, ScopedHostError>;
}

impl<P, V, C> ScopedHostBackend for ScopedHostOwner<P, V, C>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
{
    fn authorize_request<'a>(
        &'a self,
        window_intent: WindowIntentId,
        use_kind: LeaseUse,
    ) -> BackendFuture<'a, Result<LeaseAuthorization, ScopedHostError>> {
        Box::pin(
            async move { ScopedHostOwner::authorize_request(self, window_intent, use_kind).await },
        )
    }

    fn begin_dispatch<'a>(
        &'a self,
        authorization: &'a LeaseAuthorization,
        request: DispatchRequest<'a>,
    ) -> BackendFuture<'a, Result<DispatchPermit, ScopedHostError>> {
        Box::pin(async move { ScopedHostOwner::begin_dispatch(self, authorization, request).await })
    }

    fn send_http<'a>(
        &'a self,
        permit: DispatchPermit,
        request: ScopedHttpRequest,
    ) -> BackendFuture<'a, Result<ScopedHttpExchange, ScopedHttpError>> {
        Box::pin(async move { ScopedHostOwner::send_http(self, permit, request).await })
    }

    fn head<'a>(
        &'a self,
        exchange: &'a mut ScopedHttpExchange,
    ) -> BackendFuture<'a, Result<ScopedResponseHead, ScopedHttpError>> {
        Box::pin(async move { ScopedHostOwner::head(self, exchange) })
    }

    fn next_chunk<'a>(
        &'a self,
        exchange: &'a mut ScopedHttpExchange,
    ) -> BackendFuture<'a, Result<Option<Vec<u8>>, ScopedHttpError>> {
        Box::pin(async move { ScopedHostOwner::next_chunk(self, exchange).await })
    }

    fn open_socket<'a>(
        &'a self,
        permit: DispatchPermit,
        request: ScopedSocketRequest,
    ) -> BackendFuture<'a, Result<ScopedSocket, ScopedSocketError>> {
        Box::pin(async move { ScopedHostOwner::open_socket(self, permit, request).await })
    }

    fn window_snapshot(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowSnapshot, ScopedHostError> {
        ScopedHostOwner::window_snapshot(self, window_intent)
    }

    fn open_window(
        &self,
        window_intent: WindowIntentId,
        binding: WindowBinding,
    ) -> Result<WindowSnapshot, ScopedHostError> {
        ScopedHostOwner::open_window(self, window_intent, binding)
    }

    fn mark_host_ready(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError> {
        ScopedHostOwner::mark_host_ready(self, window_intent)
    }

    fn prepare_candidate<'a>(
        &'a self,
        window_intent: WindowIntentId,
        lease: SealedPageLease,
    ) -> BackendFuture<'a, Result<CandidateAttempt, ScopedHostError>> {
        Box::pin(
            async move { ScopedHostOwner::prepare_candidate(self, window_intent, lease).await },
        )
    }

    fn activate_initial<'a>(
        &'a self,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> BackendFuture<'a, Result<WindowEvent, ScopedHostError>> {
        Box::pin(async move {
            ScopedHostOwner::activate_initial(self, window_intent, confirmation).await
        })
    }

    fn activate_candidate<'a>(
        &'a self,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> BackendFuture<'a, Result<WindowEvent, ScopedHostError>> {
        Box::pin(async move {
            ScopedHostOwner::activate_candidate(self, window_intent, confirmation).await
        })
    }

    fn reject_candidate(
        &self,
        window_intent: WindowIntentId,
        confirmation: HostCasConfirmation,
    ) -> Result<WindowEvent, ScopedHostError> {
        ScopedHostOwner::reject_candidate(self, window_intent, confirmation)
    }

    fn fence_window_changed(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError> {
        ScopedHostOwner::fence_window_changed(self, window_intent)
    }

    fn request_renewal<'a>(
        &'a self,
        action: Uuid,
        window_intent: WindowIntentId,
    ) -> BackendFuture<'a, Result<NativeRenewalGrant, CoordinatorError>> {
        Box::pin(async move { ScopedHostOwner::request_renewal(self, action, window_intent).await })
    }

    fn redeem_renewal_for_host<'a>(
        &'a self,
        grant: &'a NativeRenewalGrant,
        window_intent: WindowIntentId,
    ) -> BackendFuture<'a, Result<SealedPageLease, CoordinatorError>> {
        Box::pin(async move {
            ScopedHostOwner::redeem_renewal_for_host(self, grant, window_intent).await
        })
    }

    fn begin_forget_with_revoke(
        &self,
        action: Uuid,
    ) -> Result<ScopedHostForgetOutcome, CoordinatorError> {
        ScopedHostOwner::begin_forget_with_revoke(self, action)
    }

    fn retry_forget_with_revoke<'a>(
        &'a self,
        action: Uuid,
    ) -> BackendFuture<'a, Result<ScopedHostForgetOutcome, CoordinatorError>> {
        Box::pin(async move { ScopedHostOwner::retry_forget_with_revoke(self, action).await })
    }

    fn acknowledge_forget_purge(
        &self,
        action: Uuid,
        token: &ForgetToken,
        completion: &PurgeCompletion,
    ) -> Result<ScopedHostForgetOutcome, CoordinatorError> {
        ScopedHostOwner::acknowledge_forget_purge(self, action, token, completion)
    }

    fn pending_forget_target(&self, action: Uuid) -> Result<ForgetRetryTarget, CoordinatorError> {
        ScopedHostOwner::pending_forget_target(self, action)
    }

    fn pending_forget_targets(&self) -> Result<Vec<ForgetRetryTarget>, CoordinatorError> {
        ScopedHostOwner::pending_forget_targets(self)
    }

    fn fence_pending_forget(&self, action: Uuid, scope: Option<&PurgeScope>) -> Vec<WindowEvent> {
        ScopedHostOwner::fence_pending_forget(self, action, scope)
    }

    fn sync_connection_fence(&self) -> Vec<WindowEvent> {
        ScopedHostOwner::sync_connection_fence(self)
    }

    fn drain_window_events(&self) -> Vec<WindowEvent> {
        ScopedHostOwner::drain_window_events(self)
    }

    fn close_window(&self, window_intent: WindowIntentId) -> Result<WindowEvent, ScopedHostError> {
        ScopedHostOwner::close_window(self, window_intent)
    }

    fn suspend_window(
        &self,
        window_intent: WindowIntentId,
    ) -> Result<WindowEvent, ScopedHostError> {
        ScopedHostOwner::suspend_window(self, window_intent)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BridgeError {
    Closed,
    NotAttached,
    AlreadyPending,
    InvalidRequest(&'static str),
    InvalidResult,
    Rejected(String),
    Stale,
    Timeout,
    Unavailable,
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("scoped host window is closed"),
            Self::NotAttached => f.write_str("scoped host bridge is not attached"),
            Self::AlreadyPending => f.write_str("a scoped host control command is already pending"),
            Self::InvalidRequest(reason) => {
                write!(f, "invalid scoped host control request: {reason}")
            }
            Self::InvalidResult => f.write_str("scoped host control result was invalid"),
            Self::Rejected(_) => f.write_str("scoped host control method was rejected"),
            Self::Stale => f.write_str("scoped host control result is stale"),
            Self::Timeout => f.write_str("scoped host control command timed out"),
            Self::Unavailable => f.write_str("scoped host bridge is unavailable"),
        }
    }
}

impl std::error::Error for BridgeError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowDescriptor {
    pub(crate) window_intent: WindowIntentId,
    pub(crate) hub: String,
    pub(crate) machine: String,
    pub(crate) module_id: String,
    /// Initial verified revision; runtime dispatch must use the owner snapshot
    /// so renewal candidates/active revisions cannot be stale.
    pub(crate) active_revision: String,
    pub(crate) action: Uuid,
    pub(crate) purge_scope: PurgeScope,
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value != "local"
        && value
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphanumeric())
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
}

fn valid_revision(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl WindowDescriptor {
    pub(crate) fn new(
        window_intent: WindowIntentId,
        hub: String,
        module_id: String,
        active_revision: String,
        action: Uuid,
        purge_scope: PurgeScope,
    ) -> Result<Self, BridgeError> {
        if !valid_identifier(&hub)
            || !valid_module_id(&module_id)
            || !valid_revision(&active_revision)
            || action.is_nil()
            || purge_scope.version != 1
            || purge_scope.installation.is_nil()
            || purge_scope.approval.is_nil()
            || purge_scope.generation.is_nil()
            || purge_scope.device.is_nil()
            || purge_scope.destination
                != (Destination::Module {
                    id: module_id.clone(),
                })
        {
            return Err(BridgeError::InvalidRequest("window descriptor"));
        }
        Ok(Self {
            window_intent,
            machine: hub.clone(),
            hub,
            module_id,
            active_revision,
            action,
            purge_scope,
        })
    }

    pub(crate) fn trusted_origin(&self, port: u16) -> String {
        format!("{}:{port}", super::profile_port::TRUSTED_ORIGIN_PREFIX)
    }

    pub(crate) fn destination_value(&self) -> Value {
        json!({
            "version": 1,
            "hub": self.hub,
            "kind": "module",
            "node": "local",
            "machine": self.machine,
            "module": self.module_id,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowPhase {
    Attaching,
    Open,
    Paused,
    Validating,
    Committing,
    Changed,
    Concealed,
    Disposed,
}

impl WindowPhase {
    pub(crate) fn is_closed(self) -> bool {
        self == Self::Disposed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlMethod {
    Suspend,
    VerifyAdopt,
    CommitAdopt,
    MarkChanged,
    Conceal,
    Dispose,
}

impl ControlMethod {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Suspend => "suspend",
            Self::VerifyAdopt => "verifyAdopt",
            Self::CommitAdopt => "commitAdopt",
            Self::MarkChanged => "markChanged",
            Self::Conceal => "conceal",
            Self::Dispose => "dispose",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ControlResult {
    Suspend {
        ok: bool,
        state: String,
    },
    VerifyAdopt {
        ok: bool,
        state: String,
        changed: Option<bool>,
        revision: Option<String>,
        purge_scope: Option<PurgeScope>,
    },
    CommitAdopt {
        ok: bool,
        state: String,
        changed: Option<bool>,
        revision: Option<String>,
        purge_scope: Option<PurgeScope>,
    },
    MarkChanged {
        ok: bool,
        state: String,
    },
    Conceal {
        ok: bool,
        state: String,
        retryable: bool,
        purge_scope: Option<PurgeScope>,
        purge_state: Option<String>,
    },
    Dispose {
        ok: bool,
        state: String,
    },
}

impl ControlResult {
    pub(crate) fn ok(&self) -> bool {
        match self {
            Self::Suspend { ok, .. }
            | Self::VerifyAdopt { ok, .. }
            | Self::CommitAdopt { ok, .. }
            | Self::MarkChanged { ok, .. }
            | Self::Conceal { ok, .. }
            | Self::Dispose { ok, .. } => *ok,
        }
    }

    pub(crate) fn state(&self) -> &str {
        match self {
            Self::Suspend { state, .. }
            | Self::VerifyAdopt { state, .. }
            | Self::CommitAdopt { state, .. }
            | Self::MarkChanged { state, .. }
            | Self::Conceal { state, .. }
            | Self::Dispose { state, .. } => state,
        }
    }
}

struct PendingControl {
    id: String,
    method: ControlMethod,
    generation: u64,
    expected_phase: WindowPhase,
    expected_scope: Option<PurgeScope>,
    expected_revision: Option<String>,
    expected_attempt_generation: Option<u64>,
    result: tokio::sync::oneshot::Sender<Result<ControlResult, BridgeError>>,
}

pub(crate) struct WindowRecord {
    pub(crate) descriptor: WindowDescriptor,
    pub(crate) token: String,
    pub(crate) work_token: String,
    pub(crate) suffix: String,
    phase: Mutex<WindowPhase>,
    generation: AtomicU64,
    next_command: AtomicU64,
    attached: AtomicBool,
    pending: Mutex<Option<PendingControl>>,
    ui: Mutex<Option<UiDeliver>>,
    attach_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    attach_deadline: Mutex<Option<Instant>>,
    force_close: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    attach_state: Mutex<Option<Value>>,
    navigation_violations: AtomicUsize,
}

impl fmt::Debug for WindowRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowRecord")
            .field("window_intent", &self.descriptor.window_intent)
            .field("module_id", &self.descriptor.module_id)
            .field("token", &"[redacted]")
            .field("work_token", &"[redacted]")
            .field("phase", &self.phase())
            .finish()
    }
}

impl WindowRecord {
    pub(crate) fn new(descriptor: WindowDescriptor) -> Arc<Self> {
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let work_token = Uuid::new_v4().simple().to_string();
        let suffix = format!(".w-{work_token}.modules.orqella.localhost");
        Arc::new(Self {
            descriptor,
            token,
            work_token,
            suffix,
            phase: Mutex::new(WindowPhase::Attaching),
            generation: AtomicU64::new(0),
            next_command: AtomicU64::new(1),
            attached: AtomicBool::new(false),
            pending: Mutex::new(None),
            ui: Mutex::new(None),
            attach_hook: Mutex::new(None),
            attach_deadline: Mutex::new(None),
            force_close: Mutex::new(None),
            attach_state: Mutex::new(None),
            navigation_violations: AtomicUsize::new(0),
        })
    }

    pub(crate) fn phase(&self) -> WindowPhase {
        *self.phase.lock().expect("scoped window phase")
    }

    pub(crate) fn set_phase(&self, phase: WindowPhase) {
        let changed = {
            let mut current = self.phase.lock().expect("scoped window phase");
            if *current == phase {
                false
            } else {
                let allowed = match *current {
                    WindowPhase::Disposed => false,
                    WindowPhase::Changed => {
                        matches!(phase, WindowPhase::Concealed | WindowPhase::Disposed)
                    }
                    WindowPhase::Concealed => phase == WindowPhase::Disposed,
                    WindowPhase::Attaching
                    | WindowPhase::Open
                    | WindowPhase::Paused
                    | WindowPhase::Validating
                    | WindowPhase::Committing => true,
                };
                if allowed {
                    *current = phase;
                    self.generation.fetch_add(1, Ordering::SeqCst);
                    true
                } else {
                    false
                }
            }
        };
        if changed {
            self.cancel_pending_control();
        }
    }

    pub(crate) fn cancel_pending_control(&self) {
        let pending = self.pending.lock().expect("scoped window pending").take();
        if let Some(pending) = pending {
            let _ = pending.result.send(Err(BridgeError::Stale));
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub(crate) fn is_attached(&self) -> bool {
        self.attached.load(Ordering::SeqCst)
    }

    pub(crate) fn attach_state(&self) -> Option<Value> {
        self.attach_state.lock().expect("attach state").clone()
    }

    pub(crate) fn navigation_violations(&self) -> usize {
        self.navigation_violations.load(Ordering::SeqCst)
    }

    pub(crate) fn note_navigation_violation(&self) {
        self.navigation_violations.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn set_ui_dispatcher(&self, deliver: UiDeliver) {
        *self.ui.lock().expect("scoped window ui") = Some(deliver);
    }

    pub(crate) fn set_attach_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.attach_hook.lock().expect("scoped attach hook") = Some(hook);
    }

    /// Native attach deadline recorded when the lifecycle registers a window.
    /// `handle_attach` consults this directly so a late attach message is
    /// rejected even if the lifecycle timeout driver has not run yet.
    pub(crate) fn set_attach_deadline(&self, deadline: Option<Instant>) {
        *self.attach_deadline.lock().expect("scoped attach deadline") = deadline;
    }

    pub(crate) fn attach_deadline(&self) -> Option<Instant> {
        *self.attach_deadline.lock().expect("scoped attach deadline")
    }

    pub(crate) fn attach_expired(&self, now: Instant) -> bool {
        self.attach_deadline()
            .is_some_and(|deadline| now >= deadline)
    }

    pub(crate) fn set_force_close_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.force_close.lock().expect("scoped force close hook") = Some(hook);
    }

    /// Fail-closed native destroy request used when a concealed window does
    /// not return exact Core-store evidence. Safe if no window is attached or
    /// the hook already fired.
    pub(crate) fn request_force_close(&self) -> bool {
        let hook = self
            .force_close
            .lock()
            .expect("scoped force close hook")
            .take();
        if let Some(hook) = hook {
            hook();
            true
        } else {
            false
        }
    }

    pub(crate) fn dispose(&self) {
        let mut phase = self.phase.lock().expect("scoped window phase");
        if *phase != WindowPhase::Disposed {
            *phase = WindowPhase::Disposed;
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
        drop(phase);
        self.attached.store(false, Ordering::SeqCst);
        self.cancel_pending_control();
        *self.ui.lock().expect("scoped window ui") = None;
        *self.attach_hook.lock().expect("scoped attach hook") = None;
    }

    pub(crate) fn coerce_closed_by_owner(&self) {
        let mut phase = self.phase.lock().expect("scoped window phase");
        if *phase != WindowPhase::Disposed {
            *phase = WindowPhase::Disposed;
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
        drop(phase);
        self.attached.store(false, Ordering::SeqCst);
        self.cancel_pending_control();
        *self.ui.lock().expect("scoped window ui") = None;
        *self.attach_hook.lock().expect("scoped attach hook") = None;
    }

    /// Process one bounded JSON message from `orqellaScopedHost`. Returns a
    /// message value that the GTK handler should immediately deliver back to
    /// the top-frame isolated-world shim (currently only `attach.ack`). Wrong
    /// tokens and malformed/stale control results are silently ignored.
    pub(crate) fn handle_js_message(&self, raw: &str) -> Option<Value> {
        if raw.len() > MAX_CONTROL_MESSAGE_BYTES {
            return None;
        }
        let value: Value = serde_json::from_str(raw).ok()?;
        let object = value.as_object()?;
        if object.get("v").and_then(Value::as_u64) != Some(u64::from(BRIDGE_PROTOCOL)) {
            return None;
        }
        let token = object.get("token").and_then(Value::as_str)?;
        if !constant_time_eq(token.as_bytes(), self.token.as_bytes()) {
            return None;
        }
        let op = object.get("op").and_then(Value::as_str)?;
        match op {
            "attach" => self.handle_attach(object),
            "control.result" => {
                self.handle_control_result(object);
                None
            }
            _ => None,
        }
    }

    fn handle_attach(&self, object: &serde_json::Map<String, Value>) -> Option<Value> {
        if !exact_keys(object, &["v", "token", "id", "op", "state"]) {
            return None;
        }
        let id = object.get("id").and_then(Value::as_str)?;
        if !id.starts_with("attach-")
            || id.len() > 128
            || id
                .bytes()
                .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
        {
            return None;
        }
        let state = object.get("state")?.as_object()?;
        if !exact_keys(
            state,
            &["phase", "paused", "changed", "concealed", "disposed"],
        ) {
            return None;
        }
        let phase = state.get("phase").and_then(Value::as_str)?;
        if ![
            "starting",
            "exchanging",
            "authorized",
            "reconnecting",
            "locked",
            "closed",
        ]
        .contains(&phase)
        {
            return None;
        }
        if ["paused", "changed", "concealed", "disposed"]
            .iter()
            .any(|key| state.get(*key).and_then(Value::as_bool).is_none())
        {
            return None;
        }
        let expired = self.attach_expired(Instant::now());
        let accepted = {
            let mut current = self.phase.lock().expect("scoped window phase");
            if *current == WindowPhase::Attaching && !expired {
                *current = WindowPhase::Open;
                self.generation.fetch_add(1, Ordering::SeqCst);
                self.attached.store(true, Ordering::SeqCst);
                *self.attach_state.lock().expect("attach state") = Some(json!({
                    "phase": phase,
                    "paused": state.get("paused").and_then(Value::as_bool),
                    "changed": state.get("changed").and_then(Value::as_bool),
                    "concealed": state.get("concealed").and_then(Value::as_bool),
                    "disposed": state.get("disposed").and_then(Value::as_bool),
                }));
                true
            } else {
                false
            }
        };
        if accepted {
            let hook = self.attach_hook.lock().expect("scoped attach hook").take();
            if let Some(hook) = hook {
                hook();
            }
            Some(json!({
                "v": BRIDGE_PROTOCOL,
                "token": self.token,
                "id": id,
                "op": "attach.ack",
                "ok": true,
            }))
        } else {
            Some(json!({
                "v": BRIDGE_PROTOCOL,
                "token": self.token,
                "id": id,
                "op": "attach.ack",
                "ok": false,
                "error": if expired {
                    "This scoped host window attach deadline elapsed."
                } else {
                    "This scoped host window is already attached or no longer attachable."
                },
            }))
        }
    }

    fn handle_control_result(&self, object: &serde_json::Map<String, Value>) {
        let Some(id) = object.get("id").and_then(Value::as_str) else {
            return;
        };
        let Some(op) = object.get("op").and_then(Value::as_str) else {
            return;
        };
        if op != "control.result" {
            return;
        }
        let Some(ok) = object.get("ok").and_then(Value::as_bool) else {
            return;
        };
        let has_result = object.contains_key("result");
        let has_error = object.contains_key("error");
        let base_keys = ["v", "token", "id", "op", "ok"];
        let envelope = object.len() == base_keys.len() + 1
            && object
                .keys()
                .all(|key| base_keys.contains(&key.as_str()) || key == "result" || key == "error");
        if !envelope || has_result == has_error || (ok && !has_result) || (!ok && !has_error) {
            self.fail_current(id);
            return;
        }
        let pending = {
            let mut slot = self.pending.lock().expect("scoped window pending");
            let matches = slot.as_ref().is_some_and(|pending| pending.id == id);
            if !matches {
                return;
            }
            slot.take().expect("pending checked")
        };
        let generation = self.generation.load(Ordering::SeqCst);
        let outcome = if generation != pending.generation
            || self.phase() != pending.expected_phase
            || self.phase() == WindowPhase::Disposed
        {
            Err(BridgeError::Stale)
        } else if !ok {
            let error = object
                .get("error")
                .and_then(Value::as_str)
                .filter(|text| text.len() <= 1024 && !text.bytes().any(|b| b.is_ascii_control()))
                .map(str::to_owned);
            match error {
                Some(error) => Err(BridgeError::Rejected(error)),
                None => Err(BridgeError::InvalidResult),
            }
        } else if !has_result {
            Err(BridgeError::InvalidResult)
        } else {
            validate_control_result(
                pending.method,
                true,
                object.get("result"),
                pending.expected_scope.as_ref(),
                pending.expected_revision.as_deref(),
                pending.expected_attempt_generation,
            )
        };
        let _ = pending.result.send(outcome);
    }

    fn fail_current(&self, id: &str) {
        let mut slot = self.pending.lock().expect("scoped window pending");
        if slot.as_ref().is_some_and(|pending| pending.id == id)
            && let Some(pending) = slot.take()
        {
            let _ = pending.result.send(Err(BridgeError::InvalidResult));
        }
    }

    pub(crate) async fn send_control(
        &self,
        method: ControlMethod,
        scope: Option<&PurgeScope>,
    ) -> Result<ControlResult, BridgeError> {
        self.send_control_with(method, scope, None, None).await
    }

    pub(crate) async fn send_control_with(
        &self,
        method: ControlMethod,
        scope: Option<&PurgeScope>,
        expected_revision: Option<&str>,
        expected_attempt_generation: Option<u64>,
    ) -> Result<ControlResult, BridgeError> {
        if self.phase() == WindowPhase::Disposed {
            return Err(BridgeError::Closed);
        }
        if !self.is_attached() {
            return Err(BridgeError::NotAttached);
        }
        let scope_required = matches!(
            method,
            ControlMethod::Conceal | ControlMethod::VerifyAdopt | ControlMethod::CommitAdopt
        );
        let revision_required = matches!(
            method,
            ControlMethod::VerifyAdopt | ControlMethod::CommitAdopt
        );
        if scope_required && scope.is_none() {
            return Err(BridgeError::InvalidRequest(
                "control requires the exact scope",
            ));
        }
        if !scope_required && scope.is_some() {
            return Err(BridgeError::InvalidRequest("unexpected control scope"));
        }
        if revision_required {
            if !expected_revision.is_some_and(valid_revision) {
                return Err(BridgeError::InvalidRequest(
                    "control requires the expected revision",
                ));
            }
            if expected_attempt_generation.is_none() {
                return Err(BridgeError::InvalidRequest(
                    "control requires the expected attempt generation",
                ));
            }
        } else {
            if expected_revision.is_some() {
                return Err(BridgeError::InvalidRequest("unexpected control revision"));
            }
            if expected_attempt_generation.is_some() {
                return Err(BridgeError::InvalidRequest(
                    "unexpected control attempt generation",
                ));
            }
        }
        let args = match method {
            ControlMethod::Conceal => {
                let scope = scope.ok_or(BridgeError::InvalidResult)?;
                json!({
                    "scope": serde_json::to_value(scope).map_err(|_| BridgeError::InvalidResult)?
                })
            }
            ControlMethod::VerifyAdopt => {
                let scope = scope.ok_or(BridgeError::InvalidResult)?;
                json!({
                    "scope": serde_json::to_value(scope).map_err(|_| BridgeError::InvalidResult)?,
                    "attemptGeneration": expected_attempt_generation.ok_or(BridgeError::InvalidResult)?,
                })
            }
            ControlMethod::CommitAdopt => {
                let scope = scope.ok_or(BridgeError::InvalidResult)?;
                json!({
                    "scope": serde_json::to_value(scope).map_err(|_| BridgeError::InvalidResult)?,
                    "revision": expected_revision.ok_or(BridgeError::InvalidResult)?,
                    "attemptGeneration": expected_attempt_generation.ok_or(BridgeError::InvalidResult)?,
                })
            }
            _ => json!({}),
        };
        let id = format!("cmd-{}", self.next_command.fetch_add(1, Ordering::SeqCst));
        let generation = self.generation.load(Ordering::SeqCst);
        let expected_phase = self.phase();
        let (tx, rx) = tokio::sync::oneshot::channel();
        {
            let mut slot = self.pending.lock().expect("scoped window pending");
            if slot.is_some() {
                return Err(BridgeError::AlreadyPending);
            }
            *slot = Some(PendingControl {
                id: id.clone(),
                method,
                generation,
                expected_phase,
                expected_scope: scope.cloned(),
                expected_revision: expected_revision.map(str::to_owned),
                expected_attempt_generation,
                result: tx,
            });
        }
        let message = json!({
            "v": BRIDGE_PROTOCOL,
            "token": self.token,
            "id": id,
            "op": "control",
            "method": method.as_str(),
            "args": args,
        });
        let deliver = self.ui.lock().expect("scoped window ui").clone();
        let Some(deliver) = deliver else {
            self.take_pending_if(&id);
            return Err(BridgeError::Unavailable);
        };
        let script = deliver_call_script(&self.token, &message)?;
        deliver(script);
        let result = tokio::time::timeout(CONTROL_TIMEOUT, rx).await;
        match result {
            Ok(Ok(outcome)) => {
                if self.generation.load(Ordering::SeqCst) != generation
                    || self.phase() != expected_phase
                    || self.phase() == WindowPhase::Disposed
                {
                    return Err(BridgeError::Stale);
                }
                if method == ControlMethod::Suspend
                    && let Ok(value) = &outcome
                    && value.ok()
                    && value.state() == "suspended"
                {
                    // A paused Core Surface Host must not leave native module
                    // I/O open. Lifecycle normally sets Paused before sending;
                    // this is defensive for standalone callers.
                    if self.phase() != WindowPhase::Paused {
                        self.set_phase(WindowPhase::Paused);
                    }
                }
                outcome
            }
            Ok(Err(_)) => {
                self.take_pending_if(&id);
                Err(BridgeError::Closed)
            }
            Err(_) => {
                self.take_pending_if(&id);
                Err(BridgeError::Timeout)
            }
        }
    }

    pub(crate) fn deliver_script(&self, message: &Value) -> Result<String, BridgeError> {
        deliver_call_script(&self.token, message)
    }

    fn take_pending_if(&self, id: &str) {
        let mut slot = self.pending.lock().expect("scoped window pending");
        if slot.as_ref().is_some_and(|pending| pending.id == id) {
            *slot = None;
        }
    }
}

fn exact_keys(object: &serde_json::Map<String, Value>, keys: &[&str]) -> bool {
    object.len() == keys.len() && keys.iter().all(|key| object.contains_key(*key))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

fn valid_state_name(state: &str) -> bool {
    !state.is_empty()
        && state.len() <= 32
        && [
            "starting",
            "exchanging",
            "authorized",
            "reconnecting",
            "locked",
            "closed",
            "active",
            "paused",
            "suspended",
            "blocked",
            "changed",
            "concealed",
            "disposed",
            "candidate_verified",
        ]
        .contains(&state)
}

fn validate_control_result(
    method: ControlMethod,
    ok: bool,
    result: Option<&Value>,
    expected_scope: Option<&PurgeScope>,
    expected_revision: Option<&str>,
    expected_attempt_generation: Option<u64>,
) -> Result<ControlResult, BridgeError> {
    if !ok {
        return Err(BridgeError::Rejected("control method failed".to_owned()));
    }
    let object = result
        .and_then(Value::as_object)
        .ok_or(BridgeError::InvalidResult)?;
    let state = object
        .get("state")
        .and_then(Value::as_str)
        .filter(|state| valid_state_name(state))
        .ok_or(BridgeError::InvalidResult)?
        .to_owned();
    let ok = object
        .get("ok")
        .and_then(Value::as_bool)
        .ok_or(BridgeError::InvalidResult)?;

    let validate_failure_shape = |allowed_states: &[&str],
                                  changed_required_for_changed: bool|
     -> Result<Option<bool>, BridgeError> {
        let allowed_keys = ["ok", "state", "changed", "attemptGeneration"];
        if object.len() > allowed_keys.len()
            || !object
                .keys()
                .all(|key| allowed_keys.contains(&key.as_str()))
            || !allowed_states.contains(&state.as_str())
        {
            return Err(BridgeError::InvalidResult);
        }
        let changed = match object.get("changed") {
            Some(value) => Some(value.as_bool().ok_or(BridgeError::InvalidResult)?),
            None => None,
        };
        if state == "changed" {
            if changed == Some(false) || (changed_required_for_changed && changed != Some(true)) {
                return Err(BridgeError::InvalidResult);
            }
        } else if changed == Some(true) {
            return Err(BridgeError::InvalidResult);
        }
        Ok(changed)
    };

    match method {
        ControlMethod::Suspend => {
            if !exact_keys(object, &["ok", "state"]) {
                return Err(BridgeError::InvalidResult);
            }
            if ok && state != "suspended" {
                return Err(BridgeError::InvalidResult);
            }
            if !ok && !["changed", "paused", "concealed", "disposed"].contains(&state.as_str()) {
                return Err(BridgeError::InvalidResult);
            }
            Ok(ControlResult::Suspend { ok, state })
        }
        ControlMethod::VerifyAdopt => {
            if expected_scope.is_none()
                || expected_revision.is_none()
                || expected_attempt_generation.is_none()
            {
                return Err(BridgeError::InvalidResult);
            }
            if !ok {
                let changed = validate_failure_shape(&["changed", "paused"], false)?;
                let echoed_generation = object
                    .get("attemptGeneration")
                    .and_then(Value::as_u64)
                    .ok_or(BridgeError::InvalidResult)?;
                if Some(echoed_generation) != expected_attempt_generation {
                    return Err(BridgeError::InvalidResult);
                }
                return Ok(ControlResult::VerifyAdopt {
                    ok: false,
                    state,
                    changed,
                    revision: None,
                    purge_scope: None,
                });
            }
            if !exact_keys(
                object,
                &["ok", "state", "revision", "purgeScope", "attemptGeneration"],
            ) || state != "candidate_verified"
            {
                return Err(BridgeError::InvalidResult);
            }
            let echoed_generation = object
                .get("attemptGeneration")
                .and_then(Value::as_u64)
                .ok_or(BridgeError::InvalidResult)?;
            if Some(echoed_generation) != expected_attempt_generation {
                return Err(BridgeError::InvalidResult);
            }
            let revision = object
                .get("revision")
                .and_then(Value::as_str)
                .filter(|revision| valid_revision(revision))
                .ok_or(BridgeError::InvalidResult)?;
            if let Some(expected) = expected_revision
                && revision != expected
            {
                return Err(BridgeError::InvalidResult);
            }
            let scope: PurgeScope = object
                .get("purgeScope")
                .cloned()
                .and_then(|value| serde_json::from_value(value).ok())
                .ok_or(BridgeError::InvalidResult)?;
            if scope.version != 1 || Some(&scope) != expected_scope {
                return Err(BridgeError::InvalidResult);
            }
            Ok(ControlResult::VerifyAdopt {
                ok: true,
                state,
                changed: None,
                revision: Some(revision.to_owned()),
                purge_scope: Some(scope),
            })
        }
        ControlMethod::CommitAdopt => {
            if expected_scope.is_none()
                || expected_revision.is_none()
                || expected_attempt_generation.is_none()
            {
                return Err(BridgeError::InvalidResult);
            }
            if !ok {
                let changed =
                    validate_failure_shape(&["changed", "paused", "concealed", "disposed"], false)?;
                let echoed_generation = object
                    .get("attemptGeneration")
                    .and_then(Value::as_u64)
                    .ok_or(BridgeError::InvalidResult)?;
                if Some(echoed_generation) != expected_attempt_generation {
                    return Err(BridgeError::InvalidResult);
                }
                return Ok(ControlResult::CommitAdopt {
                    ok: false,
                    state,
                    changed,
                    revision: None,
                    purge_scope: None,
                });
            }
            if !exact_keys(
                object,
                &["ok", "state", "revision", "purgeScope", "attemptGeneration"],
            ) || state != "authorized"
            {
                return Err(BridgeError::InvalidResult);
            }
            let echoed_generation = object
                .get("attemptGeneration")
                .and_then(Value::as_u64)
                .ok_or(BridgeError::InvalidResult)?;
            if Some(echoed_generation) != expected_attempt_generation {
                return Err(BridgeError::InvalidResult);
            }
            let revision = object
                .get("revision")
                .and_then(Value::as_str)
                .filter(|revision| valid_revision(revision))
                .ok_or(BridgeError::InvalidResult)?;
            if let Some(expected) = expected_revision
                && revision != expected
            {
                return Err(BridgeError::InvalidResult);
            }
            let scope: PurgeScope = object
                .get("purgeScope")
                .cloned()
                .and_then(|value| serde_json::from_value(value).ok())
                .ok_or(BridgeError::InvalidResult)?;
            if scope.version != 1 || Some(&scope) != expected_scope {
                return Err(BridgeError::InvalidResult);
            }
            Ok(ControlResult::CommitAdopt {
                ok: true,
                state,
                changed: None,
                revision: Some(revision.to_owned()),
                purge_scope: Some(scope),
            })
        }
        ControlMethod::MarkChanged => {
            if !exact_keys(object, &["ok", "state"]) {
                return Err(BridgeError::InvalidResult);
            }
            if ok {
                if state != "changed" {
                    return Err(BridgeError::InvalidResult);
                }
            } else if !["changed", "paused", "concealed", "disposed"].contains(&state.as_str()) {
                return Err(BridgeError::InvalidResult);
            }
            Ok(ControlResult::MarkChanged { ok, state })
        }
        ControlMethod::Conceal => {
            let allowed = ["ok", "state", "retryable", "purgeScope", "purgeState"];
            if !object.keys().all(|key| allowed.contains(&key.as_str()))
                || object.len() < 2
                || object.len() > allowed.len()
            {
                return Err(BridgeError::InvalidResult);
            }
            if !["concealed", "disposed"].contains(&state.as_str()) {
                return Err(BridgeError::InvalidResult);
            }
            let retryable = match object.get("retryable") {
                Some(value) => value.as_bool().ok_or(BridgeError::InvalidResult)?,
                None => false,
            };
            if !ok {
                if object.contains_key("purgeScope") || object.contains_key("purgeState") {
                    return Err(BridgeError::InvalidResult);
                }
                return Ok(ControlResult::Conceal {
                    ok: false,
                    state,
                    retryable,
                    purge_scope: None,
                    purge_state: None,
                });
            }
            if state != "concealed"
                || retryable
                || object.get("purgeState").and_then(Value::as_str) != Some("cleared")
            {
                return Err(BridgeError::InvalidResult);
            }
            let scope_value = object.get("purgeScope").ok_or(BridgeError::InvalidResult)?;
            let scope: PurgeScope = serde_json::from_value(scope_value.clone())
                .map_err(|_| BridgeError::InvalidResult)?;
            if scope.version != 1 || Some(&scope) != expected_scope {
                return Err(BridgeError::InvalidResult);
            }
            Ok(ControlResult::Conceal {
                ok: true,
                state,
                retryable: false,
                purge_scope: Some(scope),
                purge_state: Some("cleared".to_owned()),
            })
        }
        ControlMethod::Dispose => {
            if !exact_keys(object, &["ok", "state"]) {
                return Err(BridgeError::InvalidResult);
            }
            if ok && state != "disposed" {
                return Err(BridgeError::InvalidResult);
            }
            Ok(ControlResult::Dispose { ok, state })
        }
    }
}

fn deliver_call_script(token: &str, message: &Value) -> Result<String, BridgeError> {
    if message.get("token").and_then(Value::as_str) != Some(token) {
        return Err(BridgeError::InvalidResult);
    }
    let literal = serde_json::to_string(message).map_err(|_| BridgeError::InvalidResult)?;
    Ok(format!("window.{NATIVE_DELIVER_FUNCTION}({literal});"))
}

pub(crate) struct WindowTable {
    by_token: Mutex<HashMap<String, Arc<WindowRecord>>>,
    by_work: Mutex<HashMap<String, Arc<WindowRecord>>>,
}

impl Default for WindowTable {
    fn default() -> Self {
        Self {
            by_token: Mutex::new(HashMap::new()),
            by_work: Mutex::new(HashMap::new()),
        }
    }
}

impl WindowTable {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn register(&self, record: Arc<WindowRecord>) {
        self.by_token
            .lock()
            .expect("scoped tokens")
            .insert(record.token.clone(), record.clone());
        self.by_work
            .lock()
            .expect("scoped work tokens")
            .insert(record.work_token.clone(), record);
    }

    pub(crate) fn lookup_token(&self, token: &str) -> Option<Arc<WindowRecord>> {
        if token.len() != 64 {
            return None;
        }
        let record = self
            .by_token
            .lock()
            .expect("scoped tokens")
            .get(token)
            .cloned()?;
        (record.phase() != WindowPhase::Disposed).then_some(record)
    }

    pub(crate) fn lookup_work(&self, work_token: &str) -> Option<Arc<WindowRecord>> {
        if work_token.len() != 32 {
            return None;
        }
        let record = self
            .by_work
            .lock()
            .expect("scoped work tokens")
            .get(work_token)
            .cloned()?;
        (record.phase() != WindowPhase::Disposed).then_some(record)
    }

    pub(crate) fn unregister(&self, record: &WindowRecord) {
        self.by_token
            .lock()
            .expect("scoped tokens")
            .remove(&record.token);
        self.by_work
            .lock()
            .expect("scoped work tokens")
            .remove(&record.work_token);
    }

    pub(crate) fn count(&self) -> usize {
        self.by_token.lock().expect("scoped tokens").len()
    }
}

impl WindowDescriptor {
    pub(crate) fn supports_work_host(&self, hostname: &str, work_token: &str) -> bool {
        let Some(rest) = hostname.strip_suffix(".modules.orqella.localhost") else {
            return false;
        };
        let Some((label, token)) = rest.rsplit_once(".w-") else {
            return false;
        };
        if token != work_token || !label.starts_with("m-") {
            return false;
        }
        let mut pieces = label.split('-');
        let Some("m") = pieces.next() else {
            return false;
        };
        let (Some(label_hex), Some(partition), None) =
            (pieces.next(), pieces.next(), pieces.next())
        else {
            return false;
        };
        label_hex.len() == 16
            && partition.len() == 24
            && label_hex
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            && partition
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    }
}

/// Generate the main-frame-only adapter bootstrap script. The token only lives
/// in this main-world closure and in the top-frame-only isolated-world shim;
/// the native script-message handler itself is registered only in the isolated
/// content world and is never exposed to the page or module main worlds.
/// The same-window MessagePort handshake is visible to other scripts in the
/// trusted top main world and is not a secret channel there; the boundary is
/// the pinned trusted top script closure versus module/work subframes, and no
/// untrusted top-page scripts are supported.
pub(crate) fn adapter_script(record: &WindowRecord, trusted_origin: &str) -> String {
    let token = serde_json::to_string(&record.token).expect("token serializes");
    let trusted = serde_json::to_string(trusted_origin).expect("origin serializes");
    let destination = serde_json::to_string(&record.descriptor.destination_value())
        .expect("destination serializes");
    let suffix = serde_json::to_string(&record.suffix).expect("suffix serializes");
    ADAPTER_TEMPLATE
        .replace("__TOKEN__", &token)
        .replace("__TRUSTED_ORIGIN__", &trusted)
        .replace("__DESTINATION__", &destination)
        .replace("__SUFFIX__", &suffix)
        .replace("__PROTOCOL__", &BRIDGE_PROTOCOL.to_string())
}

/// Generate the top-frame-only isolated content-world shim. It is the only
/// script that can reach the in-world native message handler and it forwards
/// bounded envelopes over a same-window MessagePort handshake to the trusted
/// main-world adapter. That handshake is observable by other scripts in the
/// trusted top main world and is not private from them; the boundary is the
/// pinned trusted top script closure versus module/work subframes (no
/// untrusted top-page scripts are supported), and module frames receive neither
/// this script nor the isolated-world handler.
pub(crate) fn native_shim_script(record: &WindowRecord, trusted_origin: &str) -> String {
    let token = serde_json::to_string(&record.token).expect("token serializes");
    let trusted = serde_json::to_string(trusted_origin).expect("origin serializes");
    let handler = serde_json::to_string(HANDLER_NAME).expect("handler serializes");
    NATIVE_SHIM_TEMPLATE
        .replace("__TOKEN__", &token)
        .replace("__TRUSTED_ORIGIN__", &trusted)
        .replace("__HANDLER__", &handler)
        .replace("__PROTOCOL__", &BRIDGE_PROTOCOL.to_string())
}

const ADAPTER_TEMPLATE: &str = r##"(() => {
  "use strict";
  const token = __TOKEN__;
  const trustedOrigin = __TRUSTED_ORIGIN__;
  const destination = Object.freeze(__DESTINATION__);
  const suffix = __SUFFIX__;
  const protocol = __PROTOCOL__;
  if (window.top !== window || location.origin !== trustedOrigin) return;
  if (Object.getOwnPropertyDescriptor(window, "__orqellaScopedHostV1")) return;
  if (typeof token !== "string" || !/^[0-9a-f]{64}$/.test(token)) return;
  if (!destination || typeof destination !== "object" || destination.kind !== "module" ||
      destination.node !== "local" || destination.machine !== destination.hub ||
      typeof destination.module !== "string") return;
  const moduleId = destination.module;
  const forbiddenHeaders = new Set([
    "cookie", "authorization", "proxy-authorization", "x-orqella-page-host",
    "x-orqella-bootstrap", "x-orqella-admin-token", "origin", "referer",
  ]);
  const cleanPath = (value) => {
    if (typeof value !== "string" || value.length === 0 || value.length > 4096 ||
        !value.startsWith("/") || value.startsWith("//") || value.includes("\\") ||
        value.includes("#") || /[\u0000-\u001f\u007f]/.test(value)) return "";
    const raw = value.split("?", 1)[0];
    if (raw.split("/").some(part => part === "." || part === "..")) return "";
    let decoded = raw;
    for (let pass = 0; pass < 2 && decoded.includes("%"); pass += 1) {
      if (/%(?:2f|5c|00)/i.test(decoded)) return "";
      let next;
      try { next = decodeURIComponent(decoded); } catch (_) { return ""; }
      if (next === decoded) break;
      decoded = next;
    }
    if (/[%\\\u0000-\u001f\u007f]/.test(decoded)) return "";
    if (decoded.split("/").some(part => part === "." || part === "..")) return "";
    const query = value.includes("?") ? value.slice(value.indexOf("?") + 1) : "";
    if (query && (query.length > 2048 || /[\u0000-\u001f\u007f#\\]/.test(query))) return "";
    return value;
  };
  const hostPathAllowed = (value) => {
    const clean = cleanPath(value);
    if (!clean) return "";
    const pathname = clean.split("?", 1)[0];
    if (pathname === "/__orqella/session") return clean;
    if (pathname.startsWith("/api/v1/") && pathname.length > "/api/v1/".length &&
        !pathname.startsWith("/api/v1//")) return clean;
    return "";
  };
  const sharedPath = (pathname) => pathname === "/assets/theme.css" ||
    pathname === "/assets/module.css" || pathname === "/assets/logo.png" ||
    pathname.startsWith("/assets/themes/");
  const modulePathAllowed = (value, socket) => {
    const clean = cleanPath(value);
    if (!clean) return "";
    const pathname = clean.split("?", 1)[0];
    const query = clean.includes("?") ? clean.slice(clean.indexOf("?") + 1) : "";
    for (const [key] of new URLSearchParams(query)) {
      if (key.startsWith("__orqella") && !(socket && key === "__orqella_ws")) return "";
    }
    if (sharedPath(pathname)) return socket ? "" : clean;
    const prefix = `/m/${encodeURIComponent(moduleId)}`;
    if (!socket) {
      if (pathname === prefix || pathname.startsWith(`${prefix}/`)) return clean;
      return "";
    }
    const wsPrefix = `${prefix}/ws`;
    if (pathname === wsPrefix || pathname.startsWith(`${wsPrefix}/`)) return clean;
    return "";
  };
  const copyOptions = (options) => {
    if (options === undefined) options = {};
    if (!options || typeof options !== "object" || Array.isArray(options)) {
      throw new TypeError("Invalid scoped request options.");
    }
    const out = {};
    for (const key of ["method", "headers", "body", "signal", "cache", "keepalive"]) {
      if (options[key] !== undefined) out[key] = options[key];
    }
    if (options.headers !== undefined) {
      const headers = new Headers(options.headers);
      for (const [name] of headers) {
        if (forbiddenHeaders.has(name.toLowerCase())) {
          throw new TypeError("Forbidden scoped request header.");
        }
      }
      out.headers = headers;
    }
    out.cache = out.cache ?? "no-store";
    out.credentials = "same-origin";
    out.redirect = "error";
    return out;
  };
  const transport = (path, options) => {
    const clean = hostPathAllowed(path);
    if (!clean) return Promise.reject(new Error("Invalid scoped host path."));
    return fetch(`/__orqella/scoped/${token}/host${clean}`, copyOptions(options));
  };
  const moduleFetch = (path, options) => {
    const clean = modulePathAllowed(path, false);
    if (!clean) return Promise.reject(new Error("Invalid scoped module path."));
    return fetch(`/__orqella/scoped/${token}/module${clean}`, copyOptions(options));
  };
  const moduleSocket = (path, protocols, options) => {
    const clean = modulePathAllowed(path, true);
    if (!clean) throw new TypeError("Invalid scoped module socket path.");
    const list = protocols === undefined ? [] : Array.isArray(protocols) ? protocols : [protocols];
    if (list.length > 32) throw new TypeError("Too many subprotocols.");
    let total = 0;
    for (const name of list) {
      if (typeof name !== "string" || name.length === 0 || name.length > 1024 ||
          /[^\x21-\x7e]/.test(name) || name.includes(",")) {
        throw new TypeError("Invalid subprotocol.");
      }
      total += name.length;
    }
    if (total > 4096) throw new TypeError("Subprotocols exceed bound.");
    if (options !== undefined && (!options || typeof options !== "object" || Array.isArray(options))) {
      throw new TypeError("Invalid socket options.");
    }
    const signal = options?.signal;
    if (signal !== undefined && !(signal instanceof AbortSignal)) {
      throw new TypeError("Invalid socket signal.");
    }
    const target = `ws://${location.host}/__orqella/scoped/${token}/module${clean}`;
    const socket = list.length ? new WebSocket(target, list) : new WebSocket(target);
    if (signal) {
      const abort = () => { try { socket.close(); } catch (_) {} };
      if (signal.aborted) abort();
      else signal.addEventListener("abort", abort, { once: true });
    }
    return socket;
  };
  let control = null;
  let attached = false;
  let attachPending = null;
  let sequence = 0;
  let nativePort = null;
  let readyTimer = null;
  const outbox = [];
  const installPort = (port) => {
    if (nativePort) return;
    nativePort = port;
    if (readyTimer !== null) { clearInterval(readyTimer); readyTimer = null; }
    nativePort.onmessage = (event) => { bridgeDeliver(event.data); };
    nativePort.start?.();
    for (const value of outbox.splice(0, outbox.length)) nativePort.postMessage(value);
  };
  const post = (value) => {
    if (nativePort) {
      nativePort.postMessage(value);
    } else if (outbox.length < 32) {
      outbox.push(value);
    } else {
      throw new Error("Native scoped host channel is unavailable.");
    }
  };
  const announce = () => {
    if (nativePort) return;
    try {
      window.postMessage({ type: "orqella-scoped-bridge-main-ready" }, location.origin);
    } catch (_) {}
  };
  window.addEventListener("message", (event) => {
    if (nativePort || event.source !== window || event.origin !== location.origin) return;
    const data = event.data;
    if (!data || typeof data !== "object" || data.type !== "orqella-scoped-bridge-iso-ready") return;
    try {
      const channel = new MessageChannel();
      window.postMessage({ type: "orqella-scoped-bridge-port" }, location.origin, [channel.port2]);
      installPort(channel.port1);
    } catch (_) {}
  });
  announce();
  readyTimer = setInterval(announce, 25);
  const stateSnapshot = () => {
    const state = control?.state;
    if (!state || typeof state !== "object" || Array.isArray(state)) {
      throw new Error("Invalid Surface Host state.");
    }
    return {
      phase: typeof state.phase === "string" ? state.phase.slice(0, 32) : "closed",
      paused: state.paused === true,
      changed: state.changed === true,
      concealed: state.concealed === true,
      disposed: state.disposed === true,
    };
  };
  const attach = (next) => {
    if (attached || attachPending) {
      return Promise.reject(new Error("This scoped host adapter is already attached."));
    }
    if (!next || typeof next !== "object" ||
        !["suspend", "verifyAdopt", "commitAdopt", "markChanged", "conceal", "dispose"]
          .every(name => typeof next[name] === "function")) {
      return Promise.reject(new Error("Invalid Surface Host control."));
    }
    control = next;
    const id = `attach-${++sequence}`;
    return new Promise((resolve, reject) => {
      attachPending = { id, resolve, reject };
      try {
        post({ v: protocol, token, id, op: "attach", state: stateSnapshot() });
      } catch (error) {
        attachPending = null;
        reject(error);
      }
    });
  };
  const bridgeDeliver = (message) => {
    if (!message || typeof message !== "object" || Array.isArray(message)) return;
    if (message.v !== protocol || message.token !== token || typeof message.id !== "string") return;
    if (message.op === "attach.ack") {
      if (!attachPending || message.id !== attachPending.id) return;
      const pending = attachPending;
      attachPending = null;
      if (message.ok === true) {
        attached = true;
        pending.resolve();
      } else {
        pending.reject(new Error(typeof message.error === "string"
          ? message.error.slice(0, 512) : "Scoped host attach was rejected."));
      }
      return;
    }
    if (message.op === "control") {
      if (!attached || !control ||
          !["suspend", "verifyAdopt", "commitAdopt", "markChanged", "conceal", "dispose"]
            .includes(message.method)) return;
      const id = message.id;
      const args = message.args && typeof message.args === "object" && !Array.isArray(message.args)
        ? message.args : {};
      const reply = (payload) => {
        try { post({ v: protocol, token, id, op: "control.result", ...payload }); } catch (_) {}
      };
      try {
        let pending;
        if (message.method === "conceal") pending = control.conceal(args.scope);
        else if (message.method === "verifyAdopt")
          pending = control.verifyAdopt(args.scope, args.attemptGeneration);
        else if (message.method === "commitAdopt")
          pending = control.commitAdopt(args.scope, args.revision, args.attemptGeneration);
        else if (message.method === "markChanged") pending = control.markChanged();
        else pending = control[message.method]();
        Promise.resolve(pending).then(value => {
          let safe;
          try { safe = JSON.parse(JSON.stringify(value === undefined ? {} : value)); }
          catch (_) { return reply({ ok: false, error: "Invalid control result." }); }
          if (!safe || typeof safe !== "object" || Array.isArray(safe)) {
            return reply({ ok: false, error: "Invalid control result." });
          }
          reply({ ok: true, result: safe });
        }, error => reply({
          ok: false,
          error: typeof error?.message === "string"
            ? error.message.slice(0, 512) : "Control method failed.",
        }));
      } catch (error) {
        reply({
          ok: false,
          error: typeof error?.message === "string"
            ? error.message.slice(0, 512) : "Control method failed.",
        });
      }
    }
  };
  const moduleTransport = Object.freeze({ fetch: moduleFetch, socket: moduleSocket });
  const adapter = Object.freeze({
    version: 1,
    owner: window,
    origin: location.origin,
    destination,
    moduleOriginSuffix: suffix,
    transport,
    moduleTransport,
    attach,
  });
  Object.defineProperty(window, "__orqellaScopedHostV1", {
    value: adapter, writable: false, configurable: false, enumerable: false,
  });
})();"##;

const NATIVE_SHIM_TEMPLATE: &str = r##"(() => {
  "use strict";
  const token = __TOKEN__;
  const trustedOrigin = __TRUSTED_ORIGIN__;
  const handlerName = __HANDLER__;
  const protocol = __PROTOCOL__;
  if (window.top !== window || location.origin !== trustedOrigin) return;
  if (Object.getOwnPropertyDescriptor(window, "__orqellaScopedNativeDeliver")) return;
  const handler = window.webkit?.messageHandlers?.[handlerName];
  if (!handler || typeof handler.postMessage !== "function") return;
  let nativePort = null;
  const sendNative = (value) => {
    if (!value || typeof value !== "object" || Array.isArray(value) ||
        value.v !== protocol || value.token !== token ||
        typeof value.id !== "string" || typeof value.op !== "string") return;
    try { handler.postMessage(JSON.stringify(value)); } catch (_) {}
  };
  window.addEventListener("message", (event) => {
    if (nativePort || event.source !== window || event.origin !== location.origin) return;
    const data = event.data;
    if (!data || typeof data !== "object" || data.type !== "orqella-scoped-bridge-port") return;
    const port = event.ports?.[0];
    if (!port) return;
    nativePort = port;
    nativePort.onmessage = (messageEvent) => { sendNative(messageEvent.data); };
    nativePort.start?.();
  });
  window.addEventListener("message", (event) => {
    if (nativePort || event.source !== window || event.origin !== location.origin) return;
    const data = event.data;
    if (data && typeof data === "object" && data.type === "orqella-scoped-bridge-main-ready") {
      try { window.postMessage({ type: "orqella-scoped-bridge-iso-ready" }, location.origin); } catch (_) {}
    }
  });
  const deliver = (message) => {
    if (!message || typeof message !== "object" || Array.isArray(message) ||
        message.v !== protocol || message.token !== token ||
        typeof message.id !== "string" || typeof message.op !== "string") return;
    if (!nativePort) return;
    try { nativePort.postMessage(message); } catch (_) {}
  };
  Object.defineProperty(window, "__orqellaScopedNativeDeliver", {
    value: deliver, writable: false, configurable: false, enumerable: false,
  });
  try { window.postMessage({ type: "orqella-scoped-bridge-iso-ready" }, location.origin); } catch (_) {}
})();"##;

/// Navigation policy for the trusted top window and its per-window work
/// origins. WebKitGTK does not expose a source-frame identity on
/// NavigationAction, so navigation actions are limited to exact trusted/work
/// origins and ResponsePolicyDecision::is_main_frame_main_resource enforces
/// that only the trusted origin can commit as the main-frame main resource.
/// Every trusted-host response (assets, capability responses, errors, empty
/// responses and OPTIONS/405 paths) carries central CSP `frame-ancestors
/// 'none'` and `X-Frame-Options: DENY` so no trusted response can be embedded
/// in a frame.
pub(crate) fn navigation_allowed(
    value: &str,
    trusted_origin: &str,
    descriptor: &WindowDescriptor,
    work_token: &str,
    port: u16,
) -> bool {
    let Some(url) = http_url_for_port(value, port) else {
        return false;
    };
    url_is_trusted(&url, trusted_origin) || url_is_work(&url, descriptor, work_token, port)
}

/// Frame-aware response policy using the supported WebKitGTK
/// `ResponsePolicyDecision::is_main_frame_main_resource()` callback. Main-frame
/// main resources must be the exact trusted origin; non-main responses may
/// only be trusted subresources/fetches (the trusted top is still protected
/// from framing by CSP/X-Frame-Options) or this window's exact work origin.
pub(crate) fn response_policy_allowed(
    main_frame_main_resource: bool,
    uri: &str,
    trusted_origin: &str,
    descriptor: &WindowDescriptor,
    work_token: &str,
    port: u16,
) -> bool {
    let Some(url) = http_url_for_port(uri, port) else {
        if main_frame_main_resource {
            return false;
        }
        // Non-navigation subresources such as data:/blob: images may appear
        // inside an already approved document; frame navigations to them are
        // still rejected by navigation_allowed.
        return uri.starts_with("data:") || uri.starts_with("blob:");
    };
    let trusted = url_is_trusted(&url, trusted_origin);
    if main_frame_main_resource {
        return trusted;
    }
    trusted || url_is_work(&url, descriptor, work_token, port)
}

fn http_url_for_port(value: &str, port: u16) -> Option<url::Url> {
    let url = url::Url::parse(value).ok()?;
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port() != Some(port)
    {
        return None;
    }
    Some(url)
}

fn url_is_trusted(url: &url::Url, trusted_origin: &str) -> bool {
    url.origin().ascii_serialization() == trusted_origin
}

fn url_is_work(url: &url::Url, descriptor: &WindowDescriptor, work_token: &str, port: u16) -> bool {
    if url.port() != Some(port) {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    host == host.to_ascii_lowercase() && descriptor.supports_work_host(host, work_token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scoped_approvals::{Destination, PurgeScope};
    use uuid::Uuid;

    fn descriptor() -> WindowDescriptor {
        WindowDescriptor::new(
            WindowIntentId::new(),
            "studio".into(),
            "sample".into(),
            "a".repeat(64),
            Uuid::new_v4(),
            scope("sample"),
        )
        .unwrap()
    }

    fn record() -> Arc<WindowRecord> {
        WindowRecord::new(descriptor())
    }

    fn attach_message(record: &WindowRecord, id: &str) -> String {
        json!({
            "v": BRIDGE_PROTOCOL,
            "token": record.token,
            "id": id,
            "op": "attach",
            "state": {
                "phase": "authorized",
                "paused": false,
                "changed": false,
                "concealed": false,
                "disposed": false,
            }
        })
        .to_string()
    }

    fn scope(module: &str) -> PurgeScope {
        PurgeScope {
            version: 1,
            installation: Uuid::new_v4(),
            approval: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            device: Uuid::new_v4(),
            destination: Destination::Module {
                id: module.to_owned(),
            },
        }
    }

    #[test]
    fn window_tokens_are_exact_and_descriptor_rejects_bad_fields() {
        let record = record();
        assert_eq!(record.token.len(), 64);
        assert!(
            record
                .token
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_eq!(record.work_token.len(), 32);
        assert_eq!(
            record.suffix,
            format!(".w-{}.modules.orqella.localhost", record.work_token)
        );
        assert!(record.descriptor.supports_work_host(
            &format!(
                "m-0123456789abcdef-0123456789abcdef01234567.w-{}.modules.orqella.localhost",
                record.work_token
            ),
            &record.work_token
        ));
        assert!(!record.descriptor.supports_work_host(
            &format!(
                "m-0123456789abcdef-0123456789abcdef01234567.w-{}.modules.orqella.localhost",
                "0".repeat(32)
            ),
            &record.work_token
        ));
        assert!(
            WindowDescriptor::new(
                WindowIntentId::new(),
                "studio".into(),
                "../bad".into(),
                "a".repeat(64),
                Uuid::new_v4(),
                scope("sample"),
            )
            .is_err()
        );
        assert!(
            WindowDescriptor::new(
                WindowIntentId::new(),
                "studio".into(),
                "sample".into(),
                "A".repeat(64),
                Uuid::new_v4(),
                scope("sample"),
            )
            .is_err()
        );
    }

    #[test]
    fn adapter_script_injects_exact_frozen_contract_and_hides_token_from_globals() {
        let record = record();
        let origin = record.descriptor.trusted_origin(31940);
        let script = adapter_script(&record, &origin);
        assert!(script.contains("\"owner\": window") || script.contains("owner: window"));
        assert!(script.contains("Object.freeze"));
        assert!(script.contains("__orqellaScopedHostV1"));
        assert!(!script.contains("__orqellaScopedHostBridgeDeliver"));
        assert!(!script.contains("webkit.messageHandlers"));
        assert!(script.contains("orqella-scoped-bridge-port"));
        assert!(script.contains(&record.token));
        assert!(script.contains(&record.suffix));
        assert!(script.contains("\"module\":\"sample\""));
        assert!(!script.contains("document.cookie"));
        assert!(!script.contains("localStorage"));
        let shim = native_shim_script(&record, &origin);
        assert!(shim.contains("__orqellaScopedNativeDeliver"));
        assert!(shim.contains("messageHandlers"));
        assert!(shim.contains("orqella-scoped-bridge-main-ready"));
        assert!(shim.contains(HANDLER_NAME));
        let delivered = deliver_call_script(
            &record.token,
            &json!({"v":BRIDGE_PROTOCOL,"token":record.token,"id":"cmd-1","op":"control","method":"suspend","args":{}}),
        )
        .unwrap();
        assert!(delivered.starts_with("window.__orqellaScopedNativeDeliver("));
        assert!(
            deliver_call_script(
                "0".repeat(64).as_str(),
                &json!({"v":BRIDGE_PROTOCOL,"token":record.token})
            )
            .is_err()
        );
    }

    #[test]
    fn attach_is_main_token_bound_once_and_bad_tokens_are_silently_dropped() {
        let record = record();
        let mut bad: Value = serde_json::from_str(&attach_message(&record, "attach-1")).unwrap();
        bad["token"] = json!("0".repeat(64));
        assert!(record.handle_js_message(&bad.to_string()).is_none());
        assert!(!record.is_attached());

        let ack = record
            .handle_js_message(&attach_message(&record, "attach-1"))
            .unwrap();
        assert_eq!(ack["op"], "attach.ack");
        assert_eq!(ack["ok"], true);
        assert_eq!(ack["id"], "attach-1");
        assert!(record.is_attached());
        assert_eq!(record.phase(), WindowPhase::Open);

        // A second attach with the same token is rejected rather than reset.
        let second = record
            .handle_js_message(&attach_message(&record, "attach-2"))
            .unwrap();
        assert_eq!(second["ok"], false);
        assert_eq!(record.phase(), WindowPhase::Open);

        // Malformed/oversized/invalid state messages are dropped.
        assert!(
            record
                .handle_js_message(r#"{"v":1,"token":"bad"}"#)
                .is_none()
        );
        assert!(record.handle_js_message(&"x".repeat(70 * 1024)).is_none());
        let mut invalid: Value =
            serde_json::from_str(&attach_message(&record, "attach-3")).unwrap();
        invalid["extra"] = json!(true);
        assert!(record.handle_js_message(&invalid.to_string()).is_none());

        // Native deadline rejects attach even before any timeout driver runs.
        let late_record = self::record();
        late_record.set_attach_deadline(Some(Instant::now() - Duration::from_millis(1)));
        let late_ack = late_record
            .handle_js_message(&attach_message(&late_record, "attach-late"))
            .unwrap();
        assert_eq!(late_ack["ok"], false);
        assert!(!late_record.is_attached());
        assert_eq!(late_record.phase(), WindowPhase::Attaching);
    }

    #[test]
    fn control_result_validation_is_exact_and_conceal_requires_matching_scope() {
        let expected = scope("sample");
        let wrong = scope("sample");
        let result = json!({
            "ok": true, "state": "concealed",
            "purgeState": "cleared",
            "purgeScope": expected,
        });
        let validated = validate_control_result(
            ControlMethod::Conceal,
            true,
            Some(&result),
            Some(&expected),
            None,
            None,
        )
        .unwrap();
        assert!(validated.ok());
        match validated {
            ControlResult::Conceal {
                purge_scope: Some(scope),
                purge_state: Some(state),
                ..
            } => {
                assert_eq!(scope, expected);
                assert_eq!(state, "cleared");
            }
            other => panic!("unexpected {other:?}"),
        }
        // The legacy bare Surface Host result must fail closed.
        assert_eq!(
            validate_control_result(
                ControlMethod::Conceal,
                true,
                Some(&json!({"ok": true, "state": "concealed"})),
                Some(&expected),
                None,
                None,
            ),
            Err(BridgeError::InvalidResult)
        );
        assert_eq!(
            validate_control_result(
                ControlMethod::Conceal,
                true,
                Some(&json!({
                    "ok": true, "state": "concealed",
                    "purgeState": "cleared", "purgeScope": wrong,
                })),
                Some(&expected),
                None,
                None,
            ),
            Err(BridgeError::InvalidResult)
        );
        assert_eq!(
            validate_control_result(
                ControlMethod::Conceal,
                true,
                Some(&json!({
                    "ok": true, "state": "concealed",
                    "purgeState": "pending", "purgeScope": expected,
                })),
                Some(&expected),
                None,
                None,
            ),
            Err(BridgeError::InvalidResult)
        );
        assert_eq!(
            validate_control_result(
                ControlMethod::Dispose,
                true,
                Some(&json!({"ok": true, "state": "authorized"})),
                None,
                None,
                None,
            ),
            Err(BridgeError::InvalidResult)
        );
    }

    #[test]
    fn only_current_pending_id_is_accepted_and_stale_results_are_ignored() {
        let record = record();
        assert!(!record.attached.load(Ordering::SeqCst));
        let _ = record.handle_js_message(&attach_message(&record, "attach-1"));
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        record.pending.lock().unwrap().replace(PendingControl {
            id: "cmd-current".into(),
            method: ControlMethod::Suspend,
            generation: record.generation(),
            expected_phase: record.phase(),
            expected_scope: None,
            expected_revision: None,
            expected_attempt_generation: None,
            result: tx,
        });
        let stale = json!({
            "v": BRIDGE_PROTOCOL, "token": record.token, "id": "cmd-old",
            "op": "control.result", "ok": true,
            "result": {"ok": true, "state": "suspended"}
        })
        .to_string();
        assert!(record.handle_js_message(&stale).is_none());
        assert!(rx.try_recv().is_err());
        let current = json!({
            "v": BRIDGE_PROTOCOL, "token": record.token, "id": "cmd-current",
            "op": "control.result", "ok": true,
            "result": {"ok": true, "state": "suspended"}
        })
        .to_string();
        assert!(record.handle_js_message(&current).is_none());
        let result = rx.try_recv().unwrap().unwrap();
        assert_eq!(result.state(), "suspended");
        assert!(record.pending.lock().unwrap().is_none());

        // Wrong token is ignored even with the matching pending id.
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        record.pending.lock().unwrap().replace(PendingControl {
            id: "cmd-2".into(),
            method: ControlMethod::Dispose,
            generation: record.generation(),
            expected_phase: record.phase(),
            expected_scope: None,
            expected_revision: None,
            expected_attempt_generation: None,
            result: tx,
        });
        let wrong = json!({
            "v": BRIDGE_PROTOCOL, "token": "0".repeat(64), "id": "cmd-2",
            "op": "control.result", "ok": true,
            "result": {"ok": true, "state": "disposed"}
        })
        .to_string();
        assert!(record.handle_js_message(&wrong).is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn verify_commit_mark_changed_results_are_exact_and_revision_scope_bound() {
        let expected = scope("sample");
        let revision = "b".repeat(64);
        let success = json!({
            "ok": true, "state": "candidate_verified",
            "revision": revision, "purgeScope": expected,
            "attemptGeneration": 7,
        });
        let verified = validate_control_result(
            ControlMethod::VerifyAdopt,
            true,
            Some(&success),
            Some(&expected),
            Some(&revision),
            Some(7),
        )
        .unwrap();
        assert!(verified.ok());
        assert_eq!(verified.state(), "candidate_verified");
        assert_eq!(
            validate_control_result(
                ControlMethod::VerifyAdopt,
                true,
                Some(&success),
                Some(&expected),
                Some(&"c".repeat(64)),
                Some(7),
            ),
            Err(BridgeError::InvalidResult)
        );
        assert_eq!(
            validate_control_result(
                ControlMethod::VerifyAdopt,
                true,
                Some(&success),
                Some(&expected),
                Some(&revision),
                None,
            ),
            Err(BridgeError::InvalidResult)
        );
        assert_eq!(
            validate_control_result(
                ControlMethod::VerifyAdopt,
                true,
                Some(&success),
                Some(&expected),
                Some(&revision),
                Some(8),
            ),
            Err(BridgeError::InvalidResult)
        );
        assert_eq!(
            validate_control_result(
                ControlMethod::VerifyAdopt,
                true,
                Some(&json!({"ok": false, "state": "changed", "changed": true, "attemptGeneration": 7})),
                Some(&expected),
                Some(&revision),
                Some(7),
            )
            .unwrap()
            .state(),
            "changed"
        );
        assert_eq!(
            validate_control_result(
                ControlMethod::VerifyAdopt,
                true,
                Some(
                    &json!({"ok": false, "state": "paused", "changed": true, "attemptGeneration": 7})
                ),
                Some(&expected),
                Some(&revision),
                Some(7),
            ),
            Err(BridgeError::InvalidResult)
        );
        let commit_success = json!({
            "ok": true, "state": "authorized",
            "revision": revision, "purgeScope": expected,
            "attemptGeneration": 7,
        });
        assert!(
            validate_control_result(
                ControlMethod::CommitAdopt,
                true,
                Some(&commit_success),
                Some(&expected),
                Some(&revision),
                Some(7),
            )
            .unwrap()
            .ok()
        );
        assert_eq!(
            validate_control_result(
                ControlMethod::CommitAdopt,
                true,
                Some(&commit_success),
                Some(&scope("sample")),
                Some(&revision),
                Some(7),
            ),
            Err(BridgeError::InvalidResult)
        );
        assert_eq!(
            validate_control_result(
                ControlMethod::MarkChanged,
                true,
                Some(&json!({"ok": true, "state": "changed"})),
                None,
                None,
                None,
            )
            .unwrap()
            .state(),
            "changed"
        );
        assert_eq!(
            validate_control_result(
                ControlMethod::MarkChanged,
                true,
                Some(&json!({"ok": true, "state": "paused"})),
                None,
                None,
                None,
            ),
            Err(BridgeError::InvalidResult)
        );
    }

    #[test]
    fn phase_change_cancels_pending_control_and_late_success_cannot_restore() {
        let record = record();
        let _ = record.handle_js_message(&attach_message(&record, "attach-1"));
        record.set_phase(WindowPhase::Validating);
        let expected = scope("sample");
        let revision = "b".repeat(64);
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        record.pending.lock().unwrap().replace(PendingControl {
            id: "cmd-verify".into(),
            method: ControlMethod::VerifyAdopt,
            generation: record.generation(),
            expected_phase: WindowPhase::Validating,
            expected_scope: Some(expected.clone()),
            expected_revision: Some(revision.clone()),
            expected_attempt_generation: Some(4),
            result: tx,
        });
        record.set_phase(WindowPhase::Concealed);
        assert!(matches!(rx.try_recv(), Ok(Err(BridgeError::Stale))));
        assert!(record.pending.lock().unwrap().is_none());
        let late = json!({
            "v": BRIDGE_PROTOCOL, "token": record.token, "id": "cmd-verify",
            "op": "control.result", "ok": true,
            "result": {
                "ok": true, "state": "candidate_verified",
                "revision": revision, "purgeScope": expected,
                "attemptGeneration": 4,
            }
        })
        .to_string();
        assert!(record.handle_js_message(&late).is_none());
        assert_eq!(record.phase(), WindowPhase::Concealed);
        // A second control cannot be accepted after disposition/phase fence.
        assert!(record.pending.lock().unwrap().is_none());
    }

    #[test]
    fn table_lookup_requires_exact_token_and_drops_disposed_windows() {
        let table = WindowTable::new();
        let record = record();
        table.register(record.clone());
        assert_eq!(table.count(), 1);
        assert!(table.lookup_token(&record.token).is_some());
        assert!(table.lookup_token(&record.token[..63]).is_none());
        assert!(table.lookup_work(&record.work_token).is_some());
        assert!(table.lookup_work("0".repeat(32).as_str()).is_none());
        record.dispose();
        assert!(table.lookup_token(&record.token).is_none());
        assert!(table.lookup_work(&record.work_token).is_none());
        table.unregister(&record);
        assert_eq!(table.count(), 0);
    }

    #[test]
    fn navigation_policy_allows_only_exact_trusted_or_window_work_origin() {
        let descriptor = descriptor();
        let work_token = "0123456789abcdef0123456789abcdef";
        let trusted = "http://trusted.orqella.localhost:31940";
        let work = format!(
            "http://m-0123456789abcdef-0123456789abcdef01234567.w-{work_token}.modules.orqella.localhost:31940"
        );
        assert!(navigation_allowed(
            trusted,
            trusted,
            &descriptor,
            work_token,
            31940
        ));
        assert!(navigation_allowed(
            &format!("{trusted}/__orqella/view/v1"),
            trusted,
            &descriptor,
            work_token,
            31940
        ));
        assert!(navigation_allowed(
            &format!("{work}/module-bootstrap.html?module=sample"),
            trusted,
            &descriptor,
            work_token,
            31940
        ));
        for bad in [
            format!("{work}/").replace(work_token, "ffffffffffffffffffffffffffffffff"),
            format!("{work}/").replace(":31940", ":31941"),
            format!("{work}/").replace("m-0123456789abcdef", "x-0123456789abcdef"),
            format!("{work}/").replace("http://", "https://"),
            "http://trusted.orqella.localhost:31941/".into(),
            "http://evil.orqella.localhost:31940/".into(),
            "file:///etc/passwd".into(),
            "about:blank".into(),
            "http://user@trusted.orqella.localhost:31940/".into(),
        ] {
            assert!(
                !navigation_allowed(&bad, trusted, &descriptor, work_token, 31940),
                "unexpectedly allowed {bad}"
            );
        }
    }

    #[test]
    fn response_policy_distinguishes_main_frame_from_subresources_and_work() {
        let descriptor = descriptor();
        let work_token = "0123456789abcdef0123456789abcdef";
        let trusted = "http://trusted.orqella.localhost:31940";
        let work = format!(
            "http://m-0123456789abcdef-0123456789abcdef01234567.w-{work_token}.modules.orqella.localhost:31940"
        );
        assert!(response_policy_allowed(
            true,
            trusted,
            trusted,
            &descriptor,
            work_token,
            31940
        ));
        assert!(response_policy_allowed(
            true,
            &format!("{trusted}/__orqella/view/v1"),
            trusted,
            &descriptor,
            work_token,
            31940
        ));
        assert!(!response_policy_allowed(
            true,
            &format!("{work}/module-bootstrap.html"),
            trusted,
            &descriptor,
            work_token,
            31940
        ));
        assert!(!response_policy_allowed(
            true,
            "http://evil.orqella.localhost:31940/",
            trusted,
            &descriptor,
            work_token,
            31940
        ));
        assert!(response_policy_allowed(
            false,
            &format!("{work}/module-bootstrap.html"),
            trusted,
            &descriptor,
            work_token,
            31940
        ));
        assert!(response_policy_allowed(
            false,
            &format!("{trusted}/__orqella/view-assets/host.js"),
            trusted,
            &descriptor,
            work_token,
            31940
        ));
        assert!(!response_policy_allowed(
            false,
            "http://evil.orqella.localhost:31940/file",
            trusted,
            &descriptor,
            work_token,
            31940
        ));
        assert!(!response_policy_allowed(
            false,
            &format!("{work}/").replace(work_token, "ffffffffffffffffffffffffffffffff"),
            trusted,
            &descriptor,
            work_token,
            31940
        ));
    }
}
