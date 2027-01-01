//! Native-only scoped lease ownership types. No browser/renderer credential is
//! exposed here; the sealed page cookie remains inside `SealedPageLease` and is
//! never serialized or printed.

use crate::approval_coordinator::{CoordinatorError, SealedPageLease, WindowIntentId};
use crate::scoped_approvals::{Destination, HubIdentity, PurgeScope, Receipt};
use std::fmt;
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowBinding {
    pub(crate) action: Uuid,
    pub(crate) hub: HubIdentity,
    pub(crate) device: Uuid,
    pub(crate) destination: Destination,
    pub(crate) profile_generation: u64,
}

impl WindowBinding {
    pub(crate) fn new(
        action: Uuid,
        hub: HubIdentity,
        device: Uuid,
        destination: Destination,
        profile_generation: u64,
    ) -> Result<Self, ScopedHostError> {
        let valid_destination = match &destination {
            Destination::Module { id } => !id.is_empty(),
        };
        if action.is_nil()
            || hub.installation.is_nil()
            || hub.machine.is_empty()
            || device.is_nil()
            || !valid_destination
            || profile_generation == 0
        {
            return Err(ScopedHostError::InvalidBinding);
        }
        Ok(Self {
            action,
            hub,
            device,
            destination,
            profile_generation,
        })
    }

    pub(crate) fn from_lease(lease: &SealedPageLease) -> Self {
        Self {
            action: lease.receipt().action,
            hub: lease.hub().clone(),
            device: lease.device(),
            destination: lease.destination().clone(),
            profile_generation: lease.connection_generation(),
        }
    }

    pub(crate) fn matches_lease(&self, lease: &SealedPageLease) -> Result<(), ScopedHostError> {
        if self.profile_generation != lease.connection_generation() {
            return Err(ScopedHostError::ProfileChanged);
        }
        if self.action != lease.receipt().action
            || self.hub != *lease.hub()
            || self.device != lease.device()
            || self.destination != *lease.destination()
        {
            return Err(ScopedHostError::BindingChanged);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LeaseIdentity {
    pub(crate) receipt: Receipt,
    pub(crate) purge_scope: PurgeScope,
    pub(crate) owner: String,
    pub(crate) binding: String,
}

impl LeaseIdentity {
    pub(crate) fn from_lease(lease: &SealedPageLease) -> Self {
        Self {
            receipt: lease.receipt(),
            purge_scope: lease.purge_scope().clone(),
            owner: lease.owner().to_owned(),
            binding: lease.binding().to_owned(),
        }
    }

    pub(crate) fn matches_lease(&self, lease: &SealedPageLease) -> bool {
        self.receipt == lease.receipt()
            && self.purge_scope == *lease.purge_scope()
            && self.owner == lease.owner()
            && self.binding == lease.binding()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowState {
    New,
    Active,
    Paused,
    Changed,
    Concealed,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowEventReason {
    Created,
    HostReady,
    CandidatePrepared,
    InitialActivated,
    CandidateActivated,
    CandidateRejected,
    Suspended,
    CasChanged,
    LeaseExpired,
    BindingChanged,
    ProfileChanged,
    Forget,
    Closed,
    AuthorityUnavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowEvent {
    pub(crate) window_intent: WindowIntentId,
    pub(crate) operation_generation: u64,
    pub(crate) state: WindowState,
    pub(crate) reason: WindowEventReason,
    /// Whether the future host should retain the existing DOM as a copyable
    /// paused/changed surface. No DOM implementation exists in this batch.
    pub(crate) dom_retained: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SealedLeaseSummary {
    pub(crate) lease_generation: u64,
    pub(crate) action: Uuid,
    pub(crate) hub: HubIdentity,
    pub(crate) device: Uuid,
    pub(crate) destination: Destination,
    pub(crate) receipt: Receipt,
    pub(crate) purge_scope: PurgeScope,
    pub(crate) owner: String,
    pub(crate) binding: String,
    pub(crate) session_revision: String,
    pub(crate) lease_expires_at: Instant,
}

/// Sealed native lease slot. The cookie-bearing lease is held behind an Arc
/// only so short async authority validations can borrow it after releasing the
/// registry mutex; it is never cloned into JS or any presentation shape.
pub(crate) struct SealedLeaseSlot {
    lease: Arc<SealedPageLease>,
    lease_generation: u64,
}

impl SealedLeaseSlot {
    pub(crate) fn new(lease: Arc<SealedPageLease>, lease_generation: u64) -> Self {
        Self {
            lease,
            lease_generation,
        }
    }

    pub(crate) fn lease(&self) -> &SealedPageLease {
        &self.lease
    }

    pub(crate) fn arc(&self) -> Arc<SealedPageLease> {
        self.lease.clone()
    }

    pub(crate) fn lease_generation(&self) -> u64 {
        self.lease_generation
    }

    pub(crate) fn summary(&self) -> SealedLeaseSummary {
        let lease = &self.lease;
        SealedLeaseSummary {
            lease_generation: self.lease_generation,
            action: lease.receipt().action,
            hub: lease.hub().clone(),
            device: lease.device(),
            destination: lease.destination().clone(),
            receipt: lease.receipt(),
            purge_scope: lease.purge_scope().clone(),
            owner: lease.owner().to_owned(),
            binding: lease.binding().to_owned(),
            session_revision: lease.session_revision().to_owned(),
            lease_expires_at: lease.lease_expires_at(),
        }
    }

    fn identity(&self) -> LeaseIdentity {
        LeaseIdentity::from_lease(&self.lease)
    }
}

pub(crate) struct CandidateSlot {
    lease: Arc<SealedPageLease>,
    lease_generation: u64,
    attempt_generation: u64,
    initial: bool,
}

impl CandidateSlot {
    pub(crate) fn new(
        lease: Arc<SealedPageLease>,
        lease_generation: u64,
        attempt_generation: u64,
        initial: bool,
    ) -> Self {
        Self {
            lease,
            lease_generation,
            attempt_generation,
            initial,
        }
    }

    pub(crate) fn lease(&self) -> &SealedPageLease {
        &self.lease
    }

    pub(crate) fn arc(&self) -> Arc<SealedPageLease> {
        self.lease.clone()
    }

    pub(crate) fn attempt_generation(&self) -> u64 {
        self.attempt_generation
    }

    pub(crate) fn lease_generation(&self) -> u64 {
        self.lease_generation
    }

    pub(crate) fn initial(&self) -> bool {
        self.initial
    }

    pub(crate) fn attempt(&self, window_intent: WindowIntentId) -> CandidateAttempt {
        let lease = &self.lease;
        CandidateAttempt {
            window_intent,
            attempt_generation: self.attempt_generation,
            lease_generation: self.lease_generation,
            initial: self.initial,
            action: lease.receipt().action,
            receipt: lease.receipt(),
            session_revision: lease.session_revision().to_owned(),
            purge_scope: lease.purge_scope().clone(),
            owner: lease.owner().to_owned(),
            binding: lease.binding().to_owned(),
            lease_expires_at: lease.lease_expires_at(),
        }
    }

    pub(crate) fn summary(&self) -> SealedLeaseSummary {
        SealedLeaseSlot::new(self.lease.clone(), self.lease_generation).summary()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CandidateAttempt {
    pub(crate) window_intent: WindowIntentId,
    pub(crate) attempt_generation: u64,
    pub(crate) lease_generation: u64,
    pub(crate) initial: bool,
    pub(crate) action: Uuid,
    pub(crate) receipt: Receipt,
    pub(crate) session_revision: String,
    pub(crate) purge_scope: PurgeScope,
    pub(crate) owner: String,
    pub(crate) binding: String,
    pub(crate) lease_expires_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostCasOutcome {
    Authorized,
    Changed,
    Paused,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HostCasConfirmation {
    pub(crate) window_intent: WindowIntentId,
    pub(crate) attempt_generation: u64,
    pub(crate) session_revision: String,
    pub(crate) purge_scope: PurgeScope,
    pub(crate) outcome: HostCasOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeaseRole {
    Active,
    Candidate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeaseUse {
    Host,
    Module,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LeaseAuthorization {
    window_intent: WindowIntentId,
    operation_generation: u64,
    lease_generation: u64,
    role: LeaseRole,
    use_kind: LeaseUse,
}

impl LeaseAuthorization {
    pub(crate) fn new(
        window_intent: WindowIntentId,
        operation_generation: u64,
        lease_generation: u64,
        role: LeaseRole,
        use_kind: LeaseUse,
    ) -> Self {
        Self {
            window_intent,
            operation_generation,
            lease_generation,
            role,
            use_kind,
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

    pub(crate) fn role(&self) -> LeaseRole {
        self.role
    }

    pub(crate) fn use_kind(&self) -> LeaseUse {
        self.use_kind
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowSnapshot {
    pub(crate) window_intent: WindowIntentId,
    pub(crate) state: WindowState,
    pub(crate) operation_generation: u64,
    pub(crate) host_ready: bool,
    pub(crate) active: Option<SealedLeaseSummary>,
    pub(crate) candidate: Option<CandidateAttempt>,
    pub(crate) last_event: WindowEvent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ScopedHostError {
    WindowExists,
    WindowNotFound,
    WindowClosed,
    InvalidBinding,
    InvalidState,
    CandidatePending,
    NoCandidate,
    StaleCandidate,
    WrongWindow,
    WrongWindowAck,
    CasRevisionMismatch,
    CasScopeMismatch,
    HostNotReady,
    InitialActivationRequired,
    AlreadyActivated,
    LeaseExpired,
    AuthorizationStale,
    AuthorizationWrongUse,
    BindingChanged,
    ProfileChanged,
    RequestDenied,
    ScopeForgotten,
    DispatchLimit,
    Authority(CoordinatorError),
}

impl fmt::Display for ScopedHostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowExists => f.write_str("scoped window intent already exists"),
            Self::WindowNotFound => f.write_str("scoped window was not found"),
            Self::WindowClosed => f.write_str("scoped window is closed"),
            Self::InvalidBinding => f.write_str("scoped window binding is invalid"),
            Self::InvalidState => f.write_str("scoped window state does not allow this operation"),
            Self::CandidatePending => f.write_str("a scoped candidate is already pending"),
            Self::NoCandidate => f.write_str("no scoped candidate is pending"),
            Self::StaleCandidate => f.write_str("scoped candidate attempt is stale"),
            Self::WrongWindow => f.write_str("scoped lease belongs to another window intent"),
            Self::WrongWindowAck => {
                f.write_str("scoped CAS acknowledgement belongs to another window")
            }
            Self::CasRevisionMismatch => f.write_str("scoped CAS revision does not match"),
            Self::CasScopeMismatch => f.write_str("scoped CAS purge scope does not match"),
            Self::HostNotReady => f.write_str("trusted scoped host is not ready"),
            Self::InitialActivationRequired => {
                f.write_str("initial activation must use the initial activation transaction")
            }
            Self::AlreadyActivated => f.write_str("scoped window was already initially activated"),
            Self::LeaseExpired => f.write_str("scoped page lease expired"),
            Self::AuthorizationStale => f.write_str("scoped request authorization is stale"),
            Self::AuthorizationWrongUse => {
                f.write_str("scoped candidate lease cannot authorize module I/O")
            }
            Self::BindingChanged => f.write_str("scoped approval binding changed"),
            Self::ProfileChanged => f.write_str("scoped profile or installation changed"),
            Self::RequestDenied => f.write_str("scoped request is not allowed in this state"),
            Self::ScopeForgotten => f.write_str("scoped approval purge scope is already forgotten"),
            Self::DispatchLimit => f.write_str("scoped dispatch permit limit reached"),
            Self::Authority(error) => write!(f, "scoped lease authority rejected: {error}"),
        }
    }
}

impl std::error::Error for ScopedHostError {}
