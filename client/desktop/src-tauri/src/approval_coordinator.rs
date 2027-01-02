//! Native local-daemon approval coordinator for the bounded Desktop module slice.
//!
//! The coordinator owns one `ScopedApprovals` store and performs explicit
//! review, commit, reconciliation, server revoke and renewal grant issuance
//! against the local daemon only. It exposes no Tauri command, UI, window host
//! or advertised capability. Remote paths return `UnsupportedRemote`; no Serve
//! identity is fabricated.
//!
//! Guarantees:
//! - identity preflight (fresh local bootstrap + machine + installation and
//!   profile generation) happens before any keychain credential read/store;
//! - review/commit/list/revoke use a native-only Home cookie container, while
//!   renewal uses a separate cookie-free client;
//! - review results are retained for explicit confirmation only; commit is
//!   attempted once and uncertain results require read-only reconciliation;
//! - registry locks are never held across network waits; local Forget retires
//!   pending work immediately and late completions revalidate before use;
//! - renewal output is an opaque validated native grant bound to operation,
//!   exact target/device/hub, window-intent identity, connection generation and
//!   deadline; secrets are never logged, serialized or put in Debug output.
#![allow(dead_code)]

use super::scoped_approvals::{
    ApprovalError, ApprovalPersistence, ApprovalState, ApprovalSummary, CommitReceiptOutcome,
    CredentialVault, Destination, FilePersistence, ForgetBegin, ForgetProgress, ForgetRetryTarget,
    ForgetToken, HubIdentity, KeyringVault, Operation, PurgeCompletion, PurgeScope, Receipt,
    ReconcileOutcome, ScopedApprovals, VerifiedApproval, VerifiedReview,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub type CoordFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const MAX_SMALL_RESPONSE: usize = 16 * 1024;
// Core's ApprovalStore file is bounded by `src/approvals.rs` `MAX_BYTES =
// 8 * 1024 * 1024`. The list response serializes only a principal-filtered
// subset of Approval objects (no credential_hash or store-file wrapper), so
// every valid Core list response is strictly below that documented bound.
const MAX_LIST_RESPONSE: usize = 8 * 1024 * 1024;
const MAX_LABEL_BYTES: usize = 200;
const MAX_REVIEW_TTL_SECS: u64 = 120;
const MAX_GRANT_TTL_SECS: u64 = 30;
const LEASE_EXPIRES_SECS: u64 = 300;
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoordinatorError {
    Store(ApprovalError),
    InvalidInput(&'static str),
    Unsupported,
    UnsupportedRemote,
    LocalUnavailable,
    ConnectionChanged,
    IdentityMismatch,
    Denied,
    Changed,
    BadRequest,
    RedirectBlocked,
    ResponseTooLarge,
    InvalidResponse,
    ReviewExpired,
    GrantExpired,
    GrantConsumed,
    GrantWindowMismatch,
    HomeSessionInvalid,
    NoPendingReview,
    ReviewAlreadyCommitted,
    NotFound,
    NotRemembered,
}

impl From<ApprovalError> for CoordinatorError {
    fn from(error: ApprovalError) -> Self {
        Self::Store(error)
    }
}

impl fmt::Display for CoordinatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(f, "approval store: {error}"),
            Self::InvalidInput(reason) => {
                write!(f, "invalid approval coordinator input: {reason}")
            }
            Self::Unsupported => {
                f.write_str("remembered local approvals are unavailable on this hub")
            }
            Self::UnsupportedRemote => {
                f.write_str("remote remembered approvals are not available in this slice")
            }
            Self::LocalUnavailable => f.write_str("local Orqella daemon is unavailable"),
            Self::ConnectionChanged => f.write_str("local connection or profile changed"),
            Self::IdentityMismatch => f.write_str("local hub identity does not match"),
            Self::Denied => f.write_str("approval request was denied"),
            Self::Changed => f.write_str("approval destination or review changed"),
            Self::BadRequest => f.write_str("approval request was invalid"),
            Self::RedirectBlocked => f.write_str("hub redirect was refused"),
            Self::ResponseTooLarge => f.write_str("hub approval response exceeded its limit"),
            Self::InvalidResponse => f.write_str("hub approval response was invalid"),
            Self::ReviewExpired => f.write_str("review expired before confirmation"),
            Self::GrantExpired => f.write_str("renewal grant expired"),
            Self::GrantConsumed => f.write_str("renewal grant was already consumed"),
            Self::GrantWindowMismatch => f.write_str("renewal grant window intent does not match"),
            Self::HomeSessionInvalid => {
                f.write_str("native Home session was invalidated; retry explicitly")
            }
            Self::NoPendingReview => {
                f.write_str("no reviewed destination is awaiting confirmation")
            }
            Self::ReviewAlreadyCommitted => {
                f.write_str("review commit was already attempted; reconcile before retrying")
            }
            Self::NotFound => f.write_str("approval was not found"),
            Self::NotRemembered => f.write_str("approval is not remembered"),
        }
    }
}

impl std::error::Error for CoordinatorError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalCallError {
    LocalUnavailable,
    UnsupportedRemote,
    ConnectionChanged,
    Uncertain,
    RedirectBlocked,
    ResponseTooLarge,
    InvalidResponse,
    Unauthorized,
    Status(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionKind {
    Local,
    UnsupportedRemote,
    Disconnected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalConnectionSnapshot {
    pub profile_generation: u64,
    /// Monotonic provider connection-transition version. Every actual
    /// disconnect/reconnect/identity transition must advance this value; stale
    /// snapshots with equal or lower versions are rejected by the scoped owner.
    pub connection_epoch: u64,
    pub kind: ConnectionKind,
    pub machine: Option<String>,
}

impl LocalConnectionSnapshot {
    fn require_local(&self) -> Result<(), CoordinatorError> {
        match self.kind {
            ConnectionKind::Local => {
                if self.machine.as_deref().is_some_and(valid_identifier) {
                    Ok(())
                } else {
                    Err(CoordinatorError::LocalUnavailable)
                }
            }
            ConnectionKind::UnsupportedRemote => Err(CoordinatorError::UnsupportedRemote),
            ConnectionKind::Disconnected => Err(CoordinatorError::LocalUnavailable),
        }
    }
}

/// Exact non-secret target captured before a hub revoke network request and
/// returned with its proven success for the owner's guarded post-result fence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeRevokeTarget {
    pub(crate) action: Uuid,
    pub(crate) operation: Operation,
    pub(crate) profile_generation: u64,
    pub(crate) hub: HubIdentity,
    pub(crate) device: Uuid,
    pub(crate) destination: Destination,
    pub(crate) receipt: Receipt,
    pub(crate) purge_scope: Option<PurgeScope>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeRevokeSuccess {
    pub(crate) target: NativeRevokeTarget,
    /// True only when the local remembered operation/receipt/scope/hub/device
    /// still exactly match the captured target after the hub acknowledged
    /// revocation. A false value requires conservative paused/reconcile repair.
    pub(crate) exact_authority: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedLocalIdentity {
    pub machine: String,
    pub installation: Uuid,
    pub profile_generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowIntentId(Uuid);

impl WindowIntentId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn from_uuid(value: Uuid) -> Self {
        Self(value)
    }

    pub fn as_uuid(&self) -> Uuid {
        self.0
    }
}

impl Default for WindowIntentId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewOffer {
    pub action: Uuid,
    pub module_id: String,
    pub resource_name: String,
    pub permissions: Vec<String>,
    pub expires_in_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitOutcome {
    Remembered {
        action: Uuid,
    },
    Uncertain {
        action: Uuid,
    },
    /// The commit response proved success after combined Forget was already
    /// pending; its receipt was adopted for revocation/purge, not remembered.
    ForgottenPending {
        action: Uuid,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoordinatorReconcile {
    Remembered,
    Revoked(ForgetBegin),
    NotRemembered,
}

/// Opaque validated native renewal grant. It carries non-serializable,
/// redacted secret material for the future native window host; it is bound to
/// the approval operation, exact target/device/hub, window intent, connection
/// generation and short code deadline.
pub struct NativeRenewalGrant {
    id: Uuid,
    operation: Operation,
    hub: HubIdentity,
    device: Uuid,
    destination: Destination,
    receipt: Receipt,
    window_intent: WindowIntentId,
    connection_generation: u64,
    origin: String,
    title: String,
    code: String,
    deadline: Instant,
    lease_expires_at: Instant,
}

impl NativeRenewalGrant {
    pub fn action(&self) -> Uuid {
        self.operation.action()
    }

    pub fn local_generation(&self) -> u64 {
        self.operation.local_generation()
    }

    pub fn hub(&self) -> &HubIdentity {
        &self.hub
    }

    pub fn device(&self) -> Uuid {
        self.device
    }

    pub fn destination(&self) -> &Destination {
        &self.destination
    }

    pub fn window_intent(&self) -> WindowIntentId {
        self.window_intent
    }

    pub fn connection_generation(&self) -> u64 {
        self.connection_generation
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn lease_expires_at(&self) -> Instant {
        self.lease_expires_at
    }

    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub fn is_valid(&self) -> bool {
        Instant::now() < self.deadline
    }
}

/// Opaque single-use native redemption request returned only by
/// `consume_renewal_grant`. It is not serializable, cloneable or leaky in
/// Debug output; only a future native host in this crate can read the code.
pub struct NativeRedemptionRequest {
    grant_id: Uuid,
    action: Uuid,
    window_intent: WindowIntentId,
    origin: String,
    code: String,
    deadline: Instant,
}

impl NativeRedemptionRequest {
    pub fn action(&self) -> Uuid {
        self.action
    }

    pub fn window_intent(&self) -> WindowIntentId {
        self.window_intent
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn is_valid(&self) -> bool {
        Instant::now() < self.deadline
    }

    pub(crate) fn grant_id(&self) -> Uuid {
        self.grant_id
    }

    /// Only a future native window host in this crate may read the page code.
    /// Before making the single actual redemption network request, the host
    /// must revalidate this request's deadline and the current coordinator
    /// operation/identity/window intent (for example via the coordinator's
    /// current-operation/identity checks); it must never cache, serialize,
    /// log or replay the code or redemption request.
    pub(crate) fn native_redemption_code(&self) -> &str {
        &self.code
    }
}

impl fmt::Debug for NativeRedemptionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeRedemptionRequest")
            .field("grant_id", &self.grant_id)
            .field("action", &self.action)
            .field("window_intent", &self.window_intent)
            .field("origin", &self.origin)
            .field("deadline", &self.deadline)
            .field("code", &"[redacted]")
            .finish()
    }
}

/// Native-only sealed page cookie captured from the single scoped-page
/// redemption response. It is never serializable, cloneable, logged or placed
/// in Debug output. Future native jar code may read it only server-side.
struct SealedPageCookie(String);

struct ScopedPageRequestContext<'a> {
    page_host: &'a str,
    cookie: &'a SealedPageCookie,
    revision: Option<&'a str>,
}

impl SealedPageCookie {
    fn expose_pair(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SealedPageCookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Opaque sealed candidate page lease returned only by
/// `redeem_renewal_for_host`. It binds the native-only page cookie to exact
/// hub/device/destination/receipt/purge scope, recovery owner/binding and the
/// session revision verified by read-only proof. It is not the active lease
/// and cannot be serialized or cloned into a renderer; future activation is a
/// separate coordinator/native-jar CAS.
pub(crate) struct SealedPageLease {
    page_host: String,
    cookie: SealedPageCookie,
    hub: HubIdentity,
    device: Uuid,
    destination: Destination,
    receipt: Receipt,
    purge_scope: PurgeScope,
    owner: String,
    binding: String,
    session_revision: String,
    window_intent: WindowIntentId,
    connection_generation: u64,
    lease_expires_at: Instant,
}

impl SealedPageLease {
    pub(crate) fn page_host(&self) -> &str {
        &self.page_host
    }

    /// Only future native server-side jar/proxy code may read this sealed page
    /// cookie pair. It must never be sent to JS, serialized or logged.
    pub(crate) fn native_page_cookie(&self) -> &str {
        self.cookie.expose_pair()
    }

    pub(crate) fn hub(&self) -> &HubIdentity {
        &self.hub
    }

    pub(crate) fn device(&self) -> Uuid {
        self.device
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

    pub(crate) fn window_intent(&self) -> WindowIntentId {
        self.window_intent
    }

    pub(crate) fn connection_generation(&self) -> u64 {
        self.connection_generation
    }

    pub(crate) fn lease_expires_at(&self) -> Instant {
        self.lease_expires_at
    }
}

impl fmt::Debug for SealedPageLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealedPageLease")
            .field("page_host", &self.page_host)
            .field("cookie", &"[redacted]")
            .field("hub", &self.hub)
            .field("device", &self.device)
            .field("destination", &self.destination)
            .field("receipt", &self.receipt)
            .field("purge_scope", &self.purge_scope)
            .field("owner", &self.owner)
            .field("binding", &self.binding)
            .field("session_revision", &self.session_revision)
            .field("window_intent", &self.window_intent)
            .field("connection_generation", &self.connection_generation)
            .field("lease_expires_at", &self.lease_expires_at)
            .finish()
    }
}

/// Native-only authority validation seam for the future scoped-host lease
/// registry. The registry may revalidate a sealed lease before candidate/
/// active transitions and again at request dispatch/stream lifetime without
/// reading credentials or duplicating coordinator store logic.
pub(crate) trait NativeLeaseAuthority: Send + Sync {
    fn validate_native_lease<'a>(
        &'a self,
        lease: &'a SealedPageLease,
    ) -> CoordFuture<'a, Result<(), CoordinatorError>>;
}

impl fmt::Debug for NativeRenewalGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeRenewalGrant")
            .field("action", &self.action())
            .field("local_generation", &self.local_generation())
            .field("hub", &self.hub)
            .field("device", &self.device)
            .field("destination", &self.destination)
            .field("window_intent", &self.window_intent)
            .field("connection_generation", &self.connection_generation)
            .field("origin", &self.origin)
            .field("title", &self.title)
            .field("deadline", &self.deadline)
            .field("lease_expires_at", &self.lease_expires_at)
            .field("code", &"[redacted]")
            .finish()
    }
}

// Exact request/response wire DTOs. Credential-bearing requests intentionally
// have no Debug implementation and are never logged.
#[derive(Clone, Debug, Serialize)]
struct ReviewRequestDto {
    machine: String,
    destination: Destination,
    device: Uuid,
    action: Uuid,
    label: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityReplyDto {
    machine: String,
    installation: Uuid,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewResourceDto {
    name: String,
    permissions: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewReplyDto {
    review: Uuid,
    action: Uuid,
    device: Uuid,
    machine: String,
    destination: Destination,
    resource: ReviewResourceDto,
    expires_in_secs: u64,
}

#[derive(Clone, Serialize)]
struct CommitRequestDto {
    review: Uuid,
    credential: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitReplyDto {
    receipt: Receipt,
}

#[derive(Clone, Serialize)]
struct RenewRequestDto {
    receipt: Receipt,
    credential: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RenewReplyDto {
    title: String,
    expires_in_secs: u64,
    lease_expires_in_secs: u64,
    origin: String,
    code: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeReplyDto {
    ok: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BootstrapReplyDto {
    ok: bool,
    privileged: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionStatusDto {
    authenticated: bool,
    privileged: bool,
    dashboard: bool,
    session_revision: Option<String>,
    tailnet: bool,
    reconnect_required: bool,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListReplyDto {
    approvals: Vec<ListedApprovalDto>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListedApprovalDto {
    receipt: Receipt,
    scope: ListedScopeDto,
    label: String,
    created_at: String,
    revoked_at: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListedScopeDto {
    owner: ListedOwnerDto,
    target: ListedTargetDto,
    resource: ListedResourceDto,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListedOwnerDto {
    principal: [u8; 32],
    device: Uuid,
    transport: ListedTransportDto,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListedTargetDto {
    machine: String,
    transport: ListedTransportDto,
}

#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ListedTransportDto {
    Local,
    Tailnet {
        node: String,
    },
    Pair {
        credential: String,
        node: Option<String>,
    },
}

#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ListedResourceDto {
    Module {
        id: String,
        approval: String,
    },
    App {
        mount: String,
        binding: String,
    },
    Board {
        id: String,
        epoch: Uuid,
        cards: Vec<ListedCardDto>,
    },
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListedCardDto {
    target: ListedTargetDto,
    module: String,
    approval: String,
}

const MAX_SCOPED_PAGE_INFO_RESPONSE: usize = 64 * 1024;
const MAX_SCOPED_PAGE_MODULES_RESPONSE: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedSessionDto {
    privileged: bool,
    dashboard: bool,
    session_revision: Option<String>,
    #[serde(default)]
    reconnect_required: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
struct ScopedInfoDto {
    config: ScopedInfoConfigDto,
    page: ScopedInfoPageDto,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedInfoConfigDto {
    machine_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedInfoPageDto {
    module: String,
    node: String,
}

#[derive(Clone, Debug, Deserialize)]
struct ScopedModuleRowDto {
    id: String,
    enabled: bool,
    has_page: bool,
    instance_id: Option<Uuid>,
    grant_ids: BTreeMap<String, Uuid>,
    #[serde(default)]
    remote_node: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedOwnerRecoveryDto {
    owner: String,
    #[serde(rename = "purgeScope")]
    purge_scope: PurgeScope,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedModuleRecoveryDto {
    owner: String,
    binding: String,
    #[serde(rename = "purgeScope")]
    purge_scope: PurgeScope,
}

#[derive(Serialize)]
struct ScopedRecoveryTargetDto {
    node: &'static str,
    machine: String,
    module: String,
}

#[derive(Serialize)]
struct ScopedRecoveryExpectedDto {
    instance: Uuid,
    grants: BTreeMap<String, Uuid>,
}

#[derive(Serialize)]
struct ScopedRecoveryRequestDto {
    target: ScopedRecoveryTargetDto,
    expected: ScopedRecoveryExpectedDto,
}

/// Response DTOs exposed to the transport boundary; semantic validation stays
/// in the coordinator.
#[derive(Clone, Debug)]
pub struct ReviewRequest {
    machine: String,
    destination: Destination,
    device: Uuid,
    action: Uuid,
    label: String,
}

#[derive(Clone, Debug)]
pub struct ReviewReply {
    review: Uuid,
    action: Uuid,
    device: Uuid,
    machine: String,
    destination: Destination,
    resource_name: String,
    permissions: Vec<String>,
    expires_in_secs: u64,
}

pub struct CommitRequest {
    review: Uuid,
    credential: String,
}

#[derive(Clone, Debug)]
pub struct CommitReply {
    receipt: Receipt,
}

pub struct RenewRequest {
    receipt: Receipt,
    credential: String,
}

#[derive(Clone, Debug)]
pub struct RenewReply {
    title: String,
    expires_in_secs: u64,
    lease_expires_in_secs: u64,
    origin: String,
    code: String,
}

#[derive(Clone, Debug)]
pub struct RevokeReply {
    ok: bool,
}

#[derive(Clone)]
pub struct ListReply {
    approvals: Vec<ListedApprovalDto>,
}

/// Injected local-daemon transport and connection-identity boundary.
pub trait LocalConnectionProbe: Send + Sync {
    fn snapshot(&self) -> LocalConnectionSnapshot;
    fn verify_identity(&self) -> CoordFuture<'_, Result<VerifiedLocalIdentity, CoordinatorError>>;
}

pub trait LocalHubTransport: Send + Sync {
    fn snapshot(&self) -> LocalConnectionSnapshot;
    /// Fixed local daemon base target used by production host dispatch.
    /// Non-production/fake transports default to unavailable so no arbitrary
    /// target is assumed.
    fn local_hub_base(&self) -> Option<String> {
        None
    }
    fn verify_identity(&self) -> CoordFuture<'_, Result<VerifiedLocalIdentity, CoordinatorError>>;
    fn review<'a>(
        &'a self,
        identity: &'a VerifiedLocalIdentity,
        request: &'a ReviewRequest,
    ) -> CoordFuture<'a, Result<ReviewReply, LocalCallError>>;
    fn commit<'a>(
        &'a self,
        identity: &'a VerifiedLocalIdentity,
        request: &'a CommitRequest,
    ) -> CoordFuture<'a, Result<CommitReply, LocalCallError>>;
    fn list<'a>(
        &'a self,
        identity: &'a VerifiedLocalIdentity,
    ) -> CoordFuture<'a, Result<ListReply, LocalCallError>>;
    fn revoke<'a>(
        &'a self,
        identity: &'a VerifiedLocalIdentity,
        receipt: Receipt,
    ) -> CoordFuture<'a, Result<RevokeReply, LocalCallError>>;
    fn renew<'a>(
        &'a self,
        identity: &'a VerifiedLocalIdentity,
        request: &'a RenewRequest,
    ) -> CoordFuture<'a, Result<RenewReply, LocalCallError>>;
}

/// Production adapter around the existing Desktop local probes. The snapshot
/// closure is supplied by the future app-state wiring; identity checks reuse
/// `local_bootstrap_token`, `probe_hub_with_bootstrap`, and the identity
/// endpoint with the same bootstrap capability.
pub struct DesktopLocalConnection {
    snapshot: Box<dyn Fn() -> LocalConnectionSnapshot + Send + Sync>,
}

impl DesktopLocalConnection {
    pub fn new(snapshot: impl Fn() -> LocalConnectionSnapshot + Send + Sync + 'static) -> Self {
        Self {
            snapshot: Box::new(snapshot),
        }
    }
}

impl LocalConnectionProbe for DesktopLocalConnection {
    fn snapshot(&self) -> LocalConnectionSnapshot {
        (self.snapshot)()
    }

    fn verify_identity(&self) -> CoordFuture<'_, Result<VerifiedLocalIdentity, CoordinatorError>> {
        Box::pin(async move {
            let before = (self.snapshot)();
            before.require_local()?;
            let expected_machine = before
                .machine
                .clone()
                .ok_or(CoordinatorError::LocalUnavailable)?;
            let token = super::local_bootstrap_token().ok_or(CoordinatorError::LocalUnavailable)?;
            let base = super::local_hub();
            let info = super::probe_hub_with_bootstrap(&base, &token)
                .await
                .map_err(|_| CoordinatorError::LocalUnavailable)?;
            if !info
                .platform
                .features
                .iter()
                .any(|feature| feature == "views.approvals.local.v1")
            {
                return Err(CoordinatorError::Unsupported);
            }
            if info.config.machine_id.trim().is_empty()
                || info.config.machine_id != expected_machine
            {
                return Err(CoordinatorError::IdentityMismatch);
            }
            let client = build_local_client().map_err(|_| CoordinatorError::LocalUnavailable)?;
            let reply = fetch_local_identity(&client, &base, &token)
                .await
                .map_err(map_identity_call_error)?;
            if reply.machine != info.config.machine_id
                || reply.machine != expected_machine
                || reply.installation.is_nil()
            {
                return Err(CoordinatorError::IdentityMismatch);
            }
            let after = (self.snapshot)();
            after.require_local()?;
            if before.profile_generation != after.profile_generation
                || before.machine != after.machine
            {
                return Err(CoordinatorError::ConnectionChanged);
            }
            Ok(VerifiedLocalIdentity {
                machine: reply.machine,
                installation: reply.installation,
                profile_generation: before.profile_generation,
            })
        })
    }
}

#[derive(Clone)]
struct HomeSessionUse {
    profile_generation: u64,
    installation: Uuid,
    base_url: String,
    auth_fingerprint: u64,
    cookie: String,
    revision: String,
}

struct HomeSessionState {
    profile_generation: u64,
    installation: Uuid,
    base_url: String,
    auth_fingerprint: u64,
    cookie: String,
    revision: String,
    expires_at: Instant,
    created_at: Instant,
}

fn auth_fingerprint(token: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    token.hash(&mut hasher);
    hasher.finish()
}

const DEFAULT_HOME_SESSION_LIFETIME_SECS: u64 = 24 * 60 * 60;

/// Production local-daemon transport. It keeps a separate native Home cookie
/// container for review/commit/list/revoke and a distinct renewal client that
/// never attaches the Home cookie. Redirects are never followed and all
/// response bodies are bounded before parsing.
pub struct LocalDaemonTransport<C: LocalConnectionProbe> {
    probe: C,
    base_url: Box<dyn Fn() -> String + Send + Sync>,
    bootstrap_token: Box<dyn Fn() -> Option<String> + Send + Sync>,
    home_client: reqwest::Client,
    renew_client: reqwest::Client,
    page_client: reqwest::Client,
    home_session: Mutex<Option<HomeSessionState>>,
}

impl<C: LocalConnectionProbe> LocalDaemonTransport<C> {
    pub fn new(
        probe: C,
        base_url: impl Fn() -> String + Send + Sync + 'static,
        bootstrap_token: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) -> Result<Self, CoordinatorError> {
        let home_client = build_local_client().map_err(|_| CoordinatorError::LocalUnavailable)?;
        let renew_client = build_local_client().map_err(|_| CoordinatorError::LocalUnavailable)?;
        let page_client = build_local_client().map_err(|_| CoordinatorError::LocalUnavailable)?;
        Ok(Self {
            probe,
            base_url: Box::new(base_url),
            bootstrap_token: Box::new(bootstrap_token),
            home_client,
            renew_client,
            page_client,
            home_session: Mutex::new(None),
        })
    }

    pub fn production(probe: C) -> Result<Self, CoordinatorError> {
        Self::new(probe, super::local_hub, super::local_bootstrap_token)
    }

    fn ensure_current(&self, identity: &VerifiedLocalIdentity) -> Result<(), LocalCallError> {
        let snapshot = self.probe.snapshot();
        match snapshot.kind {
            ConnectionKind::Local => {}
            ConnectionKind::UnsupportedRemote => return Err(LocalCallError::UnsupportedRemote),
            ConnectionKind::Disconnected => return Err(LocalCallError::LocalUnavailable),
        }
        if snapshot.profile_generation != identity.profile_generation
            || snapshot.machine.as_deref() != Some(identity.machine.as_str())
        {
            return Err(LocalCallError::ConnectionChanged);
        }
        Ok(())
    }

    fn base(&self) -> String {
        (self.base_url)().trim_end_matches('/').to_owned()
    }

    fn bootstrap(&self) -> Result<String, LocalCallError> {
        (self.bootstrap_token)()
            .filter(|token| !token.trim().is_empty())
            .ok_or(LocalCallError::LocalUnavailable)
    }

    async fn ensure_home_session(
        &self,
        identity: &VerifiedLocalIdentity,
    ) -> Result<HomeSessionUse, LocalCallError> {
        self.ensure_current(identity)?;
        let base = self.base();
        let token = self.bootstrap()?;
        let fingerprint = auth_fingerprint(&token);
        let now = Instant::now();
        {
            let current = self
                .home_session
                .lock()
                .map_err(|_| LocalCallError::LocalUnavailable)?;
            if let Some(session) = current.as_ref()
                && session.profile_generation == identity.profile_generation
                && session.installation == identity.installation
                && session.base_url == base
                && session.auth_fingerprint == fingerprint
                && now < session.expires_at
            {
                return Ok(HomeSessionUse {
                    profile_generation: session.profile_generation,
                    installation: session.installation,
                    base_url: session.base_url.clone(),
                    auth_fingerprint: session.auth_fingerprint,
                    cookie: session.cookie.clone(),
                    revision: session.revision.clone(),
                });
            }
        }
        let started_at = Instant::now();
        let (bootstrap_body, received_cookie) = execute_local_with_cookie(
            &self.home_client,
            reqwest::Method::POST,
            format!("{base}/__orqella/bootstrap"),
            vec![
                ("x-orqella", "1".to_owned()),
                ("x-orqella-bootstrap", token.clone()),
            ],
            None,
            MAX_SMALL_RESPONSE,
        )
        .await?;
        let received_cookie = received_cookie.ok_or(LocalCallError::InvalidResponse)?;
        if received_cookie.pair.is_empty() {
            return Err(LocalCallError::InvalidResponse);
        }
        let body = parse_json::<BootstrapReplyDto>(&bootstrap_body)?;
        if !body.ok || !body.privileged {
            return Err(LocalCallError::InvalidResponse);
        }
        let session = execute_local(
            &self.home_client,
            reqwest::Method::GET,
            format!("{base}/__orqella/session"),
            vec![
                ("x-orqella", "1".to_owned()),
                ("cookie", received_cookie.pair.clone()),
            ],
            None,
            MAX_SMALL_RESPONSE,
        )
        .await?;
        let status = parse_json::<SessionStatusDto>(&session)?;
        let revision = status
            .session_revision
            .filter(|value| valid_session_revision(value))
            .ok_or(LocalCallError::InvalidResponse)?;
        if !status.authenticated
            || !status.privileged
            || !status.dashboard
            || status.reconnect_required
        {
            return Err(LocalCallError::InvalidResponse);
        }
        let lifetime = received_cookie
            .max_age_secs
            .unwrap_or(DEFAULT_HOME_SESSION_LIFETIME_SECS);
        let expires_at = started_at + Duration::from_secs(lifetime);
        let use_now = HomeSessionUse {
            profile_generation: identity.profile_generation,
            installation: identity.installation,
            base_url: base.clone(),
            auth_fingerprint: fingerprint,
            cookie: received_cookie.pair.clone(),
            revision: revision.clone(),
        };
        let mut current = self
            .home_session
            .lock()
            .map_err(|_| LocalCallError::LocalUnavailable)?;
        if let Some(existing) = current.as_ref()
            && existing.created_at > started_at
            && Instant::now() < existing.expires_at
        {
            // A concurrent newer bootstrap already replaced the cache. Keep it
            // instead of regressing; if it belongs to another identity, this
            // older request may still use its own freshly acquired session
            // without overwriting the newer cache.
            if existing.profile_generation == use_now.profile_generation
                && existing.installation == use_now.installation
                && existing.base_url == use_now.base_url
                && existing.auth_fingerprint == use_now.auth_fingerprint
            {
                return Ok(HomeSessionUse {
                    profile_generation: existing.profile_generation,
                    installation: existing.installation,
                    base_url: existing.base_url.clone(),
                    auth_fingerprint: existing.auth_fingerprint,
                    cookie: existing.cookie.clone(),
                    revision: existing.revision.clone(),
                });
            }
            return Ok(use_now);
        }
        *current = Some(HomeSessionState {
            profile_generation: use_now.profile_generation,
            installation: use_now.installation,
            base_url: use_now.base_url.clone(),
            auth_fingerprint: use_now.auth_fingerprint,
            cookie: use_now.cookie.clone(),
            revision: use_now.revision.clone(),
            expires_at,
            created_at: started_at,
        });
        Ok(use_now)
    }

    fn invalidate_home_session_if_matches(&self, session: &HomeSessionUse) {
        let Ok(mut current) = self.home_session.lock() else {
            return;
        };
        let matches = current.as_ref().is_some_and(|cached| {
            cached.cookie == session.cookie
                && cached.revision == session.revision
                && cached.profile_generation == session.profile_generation
                && cached.installation == session.installation
                && cached.base_url == session.base_url
                && cached.auth_fingerprint == session.auth_fingerprint
        });
        if matches {
            *current = None;
        }
    }

    async fn home_write_post(
        &self,
        identity: &VerifiedLocalIdentity,
        path: &str,
        body: Vec<u8>,
        max: usize,
    ) -> Result<Vec<u8>, LocalCallError> {
        self.ensure_current(identity)?;
        let session = self.ensure_home_session(identity).await?;
        let result = execute_local(
            &self.home_client,
            reqwest::Method::POST,
            format!("{}{}", self.base(), path),
            vec![
                ("x-orqella", "1".to_owned()),
                ("x-orqella-session-revision", session.revision.clone()),
                ("cookie", session.cookie.clone()),
            ],
            Some(body),
            max,
        )
        .await;
        if matches!(result, Err(LocalCallError::Unauthorized)) {
            // Exact-entry invalidation only; a newer concurrent bootstrap must
            // survive this old response. Never replay a write here.
            self.invalidate_home_session_if_matches(&session);
        }
        result
    }

    async fn list_with_session(&self, session: &HomeSessionUse) -> Result<Vec<u8>, LocalCallError> {
        execute_local(
            &self.home_client,
            reqwest::Method::GET,
            format!("{}/api/v1/views/approvals", self.base()),
            vec![
                ("x-orqella", "1".to_owned()),
                ("x-orqella-session-revision", session.revision.clone()),
                ("cookie", session.cookie.clone()),
            ],
            None,
            MAX_LIST_RESPONSE,
        )
        .await
    }

    async fn redeem_scoped_page(
        &self,
        identity: &VerifiedLocalIdentity,
        page_host: &str,
        code: &str,
    ) -> Result<SealedPageCookie, LocalCallError> {
        self.ensure_current(identity)?;
        let url = format!("{}/?__orqella_access={}", self.base(), code);
        let response = self
            .page_client
            .get(url)
            .header("x-orqella", "1")
            .header("x-orqella-page-host", page_host)
            .send()
            .await
            .map_err(|_| LocalCallError::Uncertain)?;
        let status = response.status();
        if status != reqwest::StatusCode::SEE_OTHER {
            if status.is_redirection() {
                return Err(LocalCallError::RedirectBlocked);
            }
            return Err(match status {
                reqwest::StatusCode::UNAUTHORIZED => LocalCallError::Unauthorized,
                _ if status.is_success() => LocalCallError::InvalidResponse,
                _ => LocalCallError::Status(status.as_u16()),
            });
        }
        let mut locations = response.headers().get_all(reqwest::header::LOCATION).iter();
        let Some(location) = locations.next() else {
            return Err(LocalCallError::RedirectBlocked);
        };
        if locations.next().is_some() || location.to_str().ok() != Some("/") {
            return Err(LocalCallError::RedirectBlocked);
        }
        let cookie = parse_scoped_page_cookie(response.headers())?;
        let _ = bounded_body(response, MAX_SMALL_RESPONSE).await?;
        Ok(cookie)
    }

    async fn scoped_page_json<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        context: ScopedPageRequestContext<'_>,
        body: Option<Vec<u8>>,
        max: usize,
    ) -> Result<T, LocalCallError> {
        let mut headers = vec![
            ("x-orqella", "1".to_owned()),
            ("x-orqella-page-host", context.page_host.to_owned()),
            ("cookie", context.cookie.expose_pair().to_owned()),
        ];
        if let Some(revision) = context.revision {
            headers.push(("x-orqella-session-revision", revision.to_owned()));
        }
        let bytes = execute_local(
            &self.page_client,
            method,
            format!("{}{}", self.base(), path),
            headers,
            body,
            max,
        )
        .await?;
        parse_json(&bytes)
    }

    async fn scoped_page_session(
        &self,
        page_host: &str,
        cookie: &SealedPageCookie,
    ) -> Result<ScopedSessionDto, LocalCallError> {
        self.scoped_page_json(
            reqwest::Method::GET,
            "/__orqella/session",
            ScopedPageRequestContext {
                page_host,
                cookie,
                revision: None,
            },
            None,
            MAX_SMALL_RESPONSE,
        )
        .await
    }

    async fn scoped_page_info(
        &self,
        page_host: &str,
        cookie: &SealedPageCookie,
        revision: &str,
    ) -> Result<ScopedInfoDto, LocalCallError> {
        self.scoped_page_json(
            reqwest::Method::GET,
            "/api/v1/info",
            ScopedPageRequestContext {
                page_host,
                cookie,
                revision: Some(revision),
            },
            None,
            MAX_SCOPED_PAGE_INFO_RESPONSE,
        )
        .await
    }

    async fn scoped_page_modules(
        &self,
        page_host: &str,
        cookie: &SealedPageCookie,
        revision: &str,
    ) -> Result<Vec<ScopedModuleRowDto>, LocalCallError> {
        self.scoped_page_json(
            reqwest::Method::GET,
            "/api/v1/nodes/local/modules",
            ScopedPageRequestContext {
                page_host,
                cookie,
                revision: Some(revision),
            },
            None,
            MAX_SCOPED_PAGE_MODULES_RESPONSE,
        )
        .await
    }

    async fn scoped_page_recovery(
        &self,
        page_host: &str,
        cookie: &SealedPageCookie,
        revision: &str,
    ) -> Result<ScopedOwnerRecoveryDto, LocalCallError> {
        self.scoped_page_json(
            reqwest::Method::GET,
            "/api/v1/views/recovery",
            ScopedPageRequestContext {
                page_host,
                cookie,
                revision: Some(revision),
            },
            None,
            MAX_SMALL_RESPONSE,
        )
        .await
    }

    async fn scoped_page_module_recovery(
        &self,
        page_host: &str,
        cookie: &SealedPageCookie,
        revision: &str,
        request: &ScopedRecoveryRequestDto,
    ) -> Result<ScopedModuleRecoveryDto, LocalCallError> {
        let body = serialize_json(request)?;
        self.scoped_page_json(
            reqwest::Method::POST,
            "/api/v1/views/module/recovery",
            ScopedPageRequestContext {
                page_host,
                cookie,
                revision: Some(revision),
            },
            Some(body),
            MAX_SMALL_RESPONSE,
        )
        .await
    }
}

fn parse_scoped_page_cookie(
    headers: &reqwest::header::HeaderMap,
) -> Result<SealedPageCookie, LocalCallError> {
    let mut values = headers.get_all(reqwest::header::SET_COOKIE).iter();
    let Some(value) = values.next() else {
        return Err(LocalCallError::InvalidResponse);
    };
    if values.next().is_some() {
        return Err(LocalCallError::InvalidResponse);
    }
    let value = value
        .to_str()
        .map_err(|_| LocalCallError::InvalidResponse)?;
    if value.is_empty()
        || value.len() > 512
        || value
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b',')
    {
        return Err(LocalCallError::InvalidResponse);
    }
    let mut parts = value.split(';');
    let pair = parts.next().ok_or(LocalCallError::InvalidResponse)?.trim();
    let token = pair
        .strip_prefix("orqella_app_access=")
        .ok_or(LocalCallError::InvalidResponse)?;
    if !valid_hex_component(token, 32) {
        return Err(LocalCallError::InvalidResponse);
    }
    let mut path = false;
    let mut http_only = false;
    let mut same_site = false;
    for part in parts {
        match part.trim() {
            "Path=/" if !path => path = true,
            "HttpOnly" if !http_only => http_only = true,
            "SameSite=Strict" if !same_site => same_site = true,
            _ => return Err(LocalCallError::InvalidResponse),
        }
    }
    if !path || !http_only || !same_site {
        return Err(LocalCallError::InvalidResponse);
    }
    Ok(SealedPageCookie(pair.to_owned()))
}

fn build_local_client() -> Result<reqwest::Client, ()> {
    reqwest::Client::builder()
        .tls_certs_only([])
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|_| ())
}

async fn execute_local(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: String,
    headers: Vec<(&'static str, String)>,
    body: Option<Vec<u8>>,
    max: usize,
) -> Result<Vec<u8>, LocalCallError> {
    let mut request = client.request(method, url);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if let Some(body) = body {
        request = request
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body);
    }
    let response = request
        .send()
        .await
        .map_err(|_| LocalCallError::Uncertain)?;
    let status = response.status();
    if status.is_redirection() {
        return Err(LocalCallError::RedirectBlocked);
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(LocalCallError::Unauthorized);
    }
    if !status.is_success() {
        return Err(LocalCallError::Status(status.as_u16()));
    }
    bounded_body(response, max).await
}

async fn bounded_body(
    mut response: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, LocalCallError> {
    if response
        .content_length()
        .is_some_and(|length| length > max as u64)
    {
        return Err(LocalCallError::ResponseTooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| LocalCallError::Uncertain)?
    {
        if body.len().saturating_add(chunk.len()) > max {
            return Err(LocalCallError::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn parse_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, LocalCallError> {
    serde_json::from_slice(body).map_err(|_| LocalCallError::InvalidResponse)
}

fn serialize_json<T: Serialize>(value: &T) -> Result<Vec<u8>, LocalCallError> {
    serde_json::to_vec(value).map_err(|_| LocalCallError::InvalidResponse)
}

struct ReceivedSessionCookie {
    pair: String,
    max_age_secs: Option<u64>,
}

fn received_session_cookie(headers: &reqwest::header::HeaderMap) -> Option<ReceivedSessionCookie> {
    for value in headers.get_all(reqwest::header::SET_COOKIE).iter() {
        let Ok(value) = value.to_str() else {
            continue;
        };
        let mut parts = value.split(';');
        let pair = parts.next()?.trim();
        if !pair.starts_with("orqella_session=") {
            continue;
        }
        let max_age_secs = parts.find_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            name.eq_ignore_ascii_case("max-age")
                .then(|| value.trim().parse::<u64>().ok())
                .flatten()
        });
        return Some(ReceivedSessionCookie {
            pair: pair.to_owned(),
            max_age_secs,
        });
    }
    None
}

async fn execute_local_with_cookie(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: String,
    headers: Vec<(&'static str, String)>,
    body: Option<Vec<u8>>,
    max: usize,
) -> Result<(Vec<u8>, Option<ReceivedSessionCookie>), LocalCallError> {
    let mut request = client.request(method, url);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if let Some(body) = body {
        request = request
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body);
    }
    let response = request
        .send()
        .await
        .map_err(|_| LocalCallError::Uncertain)?;
    let status = response.status();
    let cookie = received_session_cookie(response.headers());
    if status.is_redirection() {
        return Err(LocalCallError::RedirectBlocked);
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(LocalCallError::Unauthorized);
    }
    if !status.is_success() {
        return Err(LocalCallError::Status(status.as_u16()));
    }
    let body = bounded_body(response, max).await?;
    Ok((body, cookie))
}

async fn fetch_local_identity(
    client: &reqwest::Client,
    base: &str,
    token: &str,
) -> Result<IdentityReplyDto, LocalCallError> {
    let (body, _) = execute_local_with_cookie(
        client,
        reqwest::Method::GET,
        format!("{base}/__orqella/approvals/v1/identity"),
        vec![
            ("x-orqella", "1".to_owned()),
            ("x-orqella-bootstrap", token.to_owned()),
        ],
        None,
        MAX_SMALL_RESPONSE,
    )
    .await?;
    parse_json(&body)
}

/// Real verified local-daemon identity probe used by the runtime-owned local
/// health monitor. It performs the same bounded identity GET and validation as
/// the coordinator without reading or writing the OS keychain.
pub(crate) async fn verify_local_daemon_identity(
    base: &str,
    bootstrap: &str,
) -> Result<(String, uuid::Uuid), CoordinatorError> {
    let client = build_local_client().map_err(|_| CoordinatorError::LocalUnavailable)?;
    let reply = fetch_local_identity(&client, base, bootstrap)
        .await
        .map_err(map_identity_call_error)?;
    if reply.machine.trim().is_empty() || reply.installation.is_nil() {
        return Err(CoordinatorError::InvalidResponse);
    }
    Ok((reply.machine, reply.installation))
}

impl<C: LocalConnectionProbe> LocalHubTransport for LocalDaemonTransport<C> {
    fn snapshot(&self) -> LocalConnectionSnapshot {
        self.probe.snapshot()
    }

    fn local_hub_base(&self) -> Option<String> {
        Some(self.base())
    }

    fn verify_identity(&self) -> CoordFuture<'_, Result<VerifiedLocalIdentity, CoordinatorError>> {
        self.probe.verify_identity()
    }

    fn review<'a>(
        &'a self,
        identity: &'a VerifiedLocalIdentity,
        request: &'a ReviewRequest,
    ) -> CoordFuture<'a, Result<ReviewReply, LocalCallError>> {
        Box::pin(async move {
            let body = serialize_json(&ReviewRequestDto {
                machine: request.machine.clone(),
                destination: request.destination.clone(),
                device: request.device,
                action: request.action,
                label: request.label.clone(),
            })?;
            let bytes = self
                .home_write_post(
                    identity,
                    "/api/v1/views/approvals/review",
                    body,
                    MAX_SMALL_RESPONSE,
                )
                .await?;
            let reply: ReviewReplyDto = parse_json(&bytes)?;
            Ok(ReviewReply {
                review: reply.review,
                action: reply.action,
                device: reply.device,
                machine: reply.machine,
                destination: reply.destination,
                resource_name: reply.resource.name,
                permissions: reply.resource.permissions,
                expires_in_secs: reply.expires_in_secs,
            })
        })
    }

    fn commit<'a>(
        &'a self,
        identity: &'a VerifiedLocalIdentity,
        request: &'a CommitRequest,
    ) -> CoordFuture<'a, Result<CommitReply, LocalCallError>> {
        Box::pin(async move {
            let body = serialize_json(&CommitRequestDto {
                review: request.review,
                credential: request.credential.clone(),
            })?;
            let bytes = self
                .home_write_post(
                    identity,
                    "/api/v1/views/approvals/commit",
                    body,
                    MAX_SMALL_RESPONSE,
                )
                .await?;
            let reply: CommitReplyDto = parse_json(&bytes)?;
            Ok(CommitReply {
                receipt: reply.receipt,
            })
        })
    }

    fn list<'a>(
        &'a self,
        identity: &'a VerifiedLocalIdentity,
    ) -> CoordFuture<'a, Result<ListReply, LocalCallError>> {
        Box::pin(async move {
            self.ensure_current(identity)?;
            let mut session = self.ensure_home_session(identity).await?;
            let mut result = self.list_with_session(&session).await;
            if matches!(result, Err(LocalCallError::Unauthorized)) {
                self.invalidate_home_session_if_matches(&session);
                // The list endpoint is a bounded safe read; one fresh
                // bootstrap/session retry is permitted. Writes never retry.
                self.ensure_current(identity)?;
                session = self.ensure_home_session(identity).await?;
                result = self.list_with_session(&session).await;
                if matches!(result, Err(LocalCallError::Unauthorized)) {
                    self.invalidate_home_session_if_matches(&session);
                }
            }
            let bytes = result?;
            let reply: ListReplyDto = parse_json(&bytes)?;
            Ok(ListReply {
                approvals: reply.approvals,
            })
        })
    }

    fn revoke<'a>(
        &'a self,
        identity: &'a VerifiedLocalIdentity,
        receipt: Receipt,
    ) -> CoordFuture<'a, Result<RevokeReply, LocalCallError>> {
        Box::pin(async move {
            self.ensure_current(identity)?;
            let body = serialize_json(&receipt)?;
            let bytes = self
                .home_write_post(
                    identity,
                    "/api/v1/views/approvals/revoke",
                    body,
                    MAX_SMALL_RESPONSE,
                )
                .await?;
            let reply: RevokeReplyDto = parse_json(&bytes)?;
            Ok(RevokeReply { ok: reply.ok })
        })
    }

    fn renew<'a>(
        &'a self,
        identity: &'a VerifiedLocalIdentity,
        request: &'a RenewRequest,
    ) -> CoordFuture<'a, Result<RenewReply, LocalCallError>> {
        Box::pin(async move {
            self.ensure_current(identity)?;
            let token = self.bootstrap()?;
            let body = serialize_json(&RenewRequestDto {
                receipt: request.receipt,
                credential: request.credential.clone(),
            })?;
            // Separate client and explicit header set: no Home cookie is ever
            // attached to renewal requests.
            let bytes = execute_local(
                &self.renew_client,
                reqwest::Method::POST,
                format!("{}/__orqella/approvals/v1/renew", self.base()),
                vec![
                    ("x-orqella", "1".to_owned()),
                    ("x-orqella-bootstrap", token),
                ],
                Some(body),
                MAX_SMALL_RESPONSE,
            )
            .await?;
            let reply: RenewReplyDto = parse_json(&bytes)?;
            Ok(RenewReply {
                title: reply.title,
                expires_in_secs: reply.expires_in_secs,
                lease_expires_in_secs: reply.lease_expires_in_secs,
                origin: reply.origin,
                code: reply.code,
            })
        })
    }
}

#[derive(Clone)]
struct PendingReview {
    operation: Operation,
    verified: VerifiedReview,
    connection: VerifiedLocalIdentity,
    deadline: Instant,
}

struct CoordinatorState<P: ApprovalPersistence, V: CredentialVault> {
    store: ScopedApprovals<P, V>,
    pending_reviews: BTreeMap<Uuid, PendingReview>,
    commit_attempts: BTreeSet<Uuid>,
    consumed_grants: BTreeMap<Uuid, Instant>,
    forget_locks: BTreeMap<Uuid, Arc<tokio::sync::Mutex<()>>>,
}

pub struct ApprovalCoordinator<P: ApprovalPersistence, V: CredentialVault, T: LocalHubTransport> {
    state: Mutex<CoordinatorState<P, V>>,
    transport: T,
    clock: Box<dyn Fn() -> Instant + Send + Sync>,
}

/// Drop guard for an in-flight explicit review. If the request future is
/// dropped/canceled before the pending review is accepted, retire only that
/// exact unconfirmed local record/credential; never touch a committed action.
struct ReviewCleanup<'a, P, V, T>
where
    P: ApprovalPersistence,
    V: CredentialVault,
    T: LocalHubTransport,
{
    coordinator: &'a ApprovalCoordinator<P, V, T>,
    action: Uuid,
    armed: bool,
}

impl<P, V, T> Drop for ReviewCleanup<'_, P, V, T>
where
    P: ApprovalPersistence,
    V: CredentialVault,
    T: LocalHubTransport,
{
    fn drop(&mut self) {
        if self.armed {
            self.coordinator.cleanup_unconfirmed(self.action);
        }
    }
}

impl<P: ApprovalPersistence, V: CredentialVault, T: LocalHubTransport>
    ApprovalCoordinator<P, V, T>
{
    pub fn open_with(persistence: P, vault: V, transport: T) -> Result<Self, CoordinatorError> {
        Self::open_with_clock(persistence, vault, transport, Instant::now)
    }

    fn open_with_clock(
        persistence: P,
        vault: V,
        transport: T,
        clock: impl Fn() -> Instant + Send + Sync + 'static,
    ) -> Result<Self, CoordinatorError> {
        let store = ScopedApprovals::open_with(persistence, vault)?;
        Ok(Self {
            state: Mutex::new(CoordinatorState {
                store,
                pending_reviews: BTreeMap::new(),
                commit_attempts: BTreeSet::new(),
                consumed_grants: BTreeMap::new(),
                forget_locks: BTreeMap::new(),
            }),
            transport,
            clock: Box::new(clock),
        })
    }

    fn now(&self) -> Instant {
        (self.clock)()
    }

    /// Fixed coordinator-verified local daemon base for native scoped-host
    /// dispatch. Returns None for non-production transports/fixtures that do
    /// not expose a fixed local target.
    pub(crate) fn native_local_hub_base(&self) -> Option<String> {
        self.transport.local_hub_base()
    }

    /// Current local connection snapshot for the combined scoped-host owner's
    /// synchronous profile/connection fence. This exposes only the existing
    /// non-secret profile generation/machine/connection kind.
    pub(crate) fn native_connection_snapshot(&self) -> LocalConnectionSnapshot {
        self.transport.snapshot()
    }

    /// Non-secret local remembered-approval summaries for the native manager.
    /// Uses only the in-memory durable store; no keychain read or network.
    pub(crate) fn approval_summaries(&self) -> Result<Vec<ApprovalSummary>, CoordinatorError> {
        let state = self.lock_state();
        Ok(state.store.list()?)
    }

    pub(crate) fn approval_summary(
        &self,
        action: Uuid,
    ) -> Result<Option<ApprovalSummary>, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let state = self.lock_state();
        Ok(state.store.describe(action)?)
    }

    /// Retire a pending explicit review that was never confirmed. Local-only:
    /// no network, no hub revoke and no action on any already-authoritative
    /// commit/remembered record.
    pub(crate) fn discard_unconfirmed_review(&self, action: Uuid) -> bool {
        if action.is_nil() {
            return false;
        }
        let mut state = self.lock_state();
        let pending = state.pending_reviews.remove(&action).is_some();
        let unconfirmed = matches!(
            state
                .store
                .describe(action)
                .ok()
                .flatten()
                .map(|summary| summary.state),
            Some(ApprovalState::Unconfirmed(_))
        );
        cleanup_unconfirmed(&mut state.store, action);
        pending || unconfirmed
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CoordinatorState<P, V>> {
        let now = self.now();
        let mut state = self.state.lock().expect("approval coordinator");
        // A consumed grant may be pruned only once its recorded deadline has
        // passed, at which point replay is rejected as expired; during its
        // validity window the ID must remain to preserve single-use semantics.
        state.consumed_grants.retain(|_, deadline| now < *deadline);
        state
    }

    pub async fn review_module(
        &self,
        module_id: String,
        label: String,
    ) -> Result<ReviewOffer, CoordinatorError> {
        validate_module_id(&module_id)?;
        validate_label(&label)?;
        let (_snapshot, verified) = self.fresh_identity().await?;
        let action;
        let operation;
        let device;
        {
            let mut state = self.lock_state();
            self.ensure_current(&verified)?;
            let prepared = state.store.prepare(
                HubIdentity {
                    machine: verified.machine.clone(),
                    installation: verified.installation,
                },
                Destination::Module {
                    id: module_id.clone(),
                },
                label.clone(),
            )?;
            action = prepared.action;
            device = prepared.device;
            operation = state.store.operation(action)?;
        }
        let request = ReviewRequest {
            machine: verified.machine.clone(),
            destination: Destination::Module {
                id: module_id.clone(),
            },
            device,
            action,
            label,
        };
        let mut cleanup = ReviewCleanup {
            coordinator: self,
            action,
            armed: true,
        };
        let review_started = self.now();
        let reply = match self.transport.review(&verified, &request).await {
            Ok(reply) => reply,
            Err(error) => {
                self.cleanup_unconfirmed(action);
                cleanup.armed = false;
                return Err(map_call_error(error));
            }
        };
        let validated = match validate_review_reply(&verified, device, action, &module_id, reply) {
            Ok(validated) => validated,
            Err(error) => {
                self.cleanup_unconfirmed(action);
                cleanup.armed = false;
                return Err(error);
            }
        };
        let (offer, verified_review) = validated;
        let deadline = review_started + Duration::from_secs(offer.expires_in_secs);
        if self.now() >= deadline {
            self.cleanup_unconfirmed(action);
            cleanup.armed = false;
            return Err(CoordinatorError::ReviewExpired);
        }
        {
            let mut state = self.lock_state();
            if self.ensure_current(&verified).is_err() {
                cleanup_unconfirmed(&mut state.store, action);
                cleanup.armed = false;
                return Err(CoordinatorError::ConnectionChanged);
            }
            if let Err(error) = state.store.validate_operation(&operation) {
                cleanup.armed = false;
                return Err(CoordinatorError::Store(error));
            }
            if state.pending_reviews.contains_key(&action) {
                cleanup_unconfirmed(&mut state.store, action);
                cleanup.armed = false;
                return Err(CoordinatorError::InvalidResponse);
            }
            let resource_name = offer.resource_name;
            let permissions = offer.permissions;
            let expires_in_secs = offer.expires_in_secs;
            state.pending_reviews.insert(
                action,
                PendingReview {
                    operation,
                    verified: verified_review,
                    connection: verified,
                    deadline,
                },
            );
            cleanup.armed = false;
            Ok(ReviewOffer {
                action,
                module_id,
                resource_name,
                permissions,
                expires_in_secs,
            })
        }
    }

    pub async fn confirm_review(&self, action: Uuid) -> Result<CommitOutcome, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let (_snapshot, verified) = self.fresh_identity().await?;
        let (operation, commit_request) = {
            let mut state = self.lock_state();
            let Some(pending) = state.pending_reviews.get(&action).cloned() else {
                let durable_attempt = matches!(
                    state.store.describe(action)?.map(|summary| summary.state),
                    Some(ApprovalState::UnconfirmedCommitAttempted(_))
                );
                if state.commit_attempts.contains(&action) || durable_attempt {
                    return Err(CoordinatorError::ReviewAlreadyCommitted);
                }
                return Err(CoordinatorError::NoPendingReview);
            };
            if pending.deadline <= self.now() {
                state.pending_reviews.remove(&action);
                cleanup_unconfirmed(&mut state.store, action);
                return Err(CoordinatorError::ReviewExpired);
            }
            if pending.connection != verified || self.ensure_current(&verified).is_err() {
                state.pending_reviews.remove(&action);
                cleanup_unconfirmed(&mut state.store, action);
                return Err(CoordinatorError::ConnectionChanged);
            }
            if state.commit_attempts.contains(&action) {
                return Err(CoordinatorError::ReviewAlreadyCommitted);
            }
            let operation = state.store.operation(action)?;
            if operation != pending.operation {
                state.pending_reviews.remove(&action);
                return Err(CoordinatorError::Store(ApprovalError::Stale));
            }
            let authorization = state
                .store
                .authorize_commit(&pending.operation, &pending.verified)?;
            // Durably distinguish "commit may have reached the hub" before the
            // one request is sent. A crash/restart or lost response can now
            // reconcile by exact action instead of assuming no approval exists.
            let operation = state
                .store
                .mark_commit_attempt(action, &pending.operation)?;
            state.pending_reviews.remove(&action);
            state.commit_attempts.insert(action);
            (
                operation,
                CommitRequest {
                    review: authorization.review,
                    credential: authorization.credential().expose().to_owned(),
                },
            )
        };
        match self.transport.commit(&verified, &commit_request).await {
            Ok(reply) => {
                let mut state = self.lock_state();
                if self.ensure_current(&verified).is_err() {
                    return Err(CoordinatorError::ConnectionChanged);
                }
                match state
                    .store
                    .record_commit_receipt(action, &operation, reply.receipt)
                {
                    Ok(CommitReceiptOutcome::Remembered) => {
                        state.commit_attempts.remove(&action);
                        state.pending_reviews.remove(&action);
                        Ok(CommitOutcome::Remembered { action })
                    }
                    Ok(CommitReceiptOutcome::ForgetPending(_)) => {
                        state.commit_attempts.remove(&action);
                        state.pending_reviews.remove(&action);
                        Ok(CommitOutcome::ForgottenPending { action })
                    }
                    Err(error) => {
                        state.commit_attempts.insert(action);
                        Err(CoordinatorError::Store(error))
                    }
                }
            }
            Err(error) => {
                if commit_failure_is_definite(&error) {
                    let mapped = map_call_error(error);
                    self.cleanup_after_definite_commit_failure(action, Some(&operation));
                    Err(mapped)
                } else {
                    // Keep the durable/in-memory may-have-committed marker;
                    // only exact-action reconciliation may resolve it.
                    Ok(CommitOutcome::Uncertain { action })
                }
            }
        }
    }

    pub async fn reconcile_approval(
        &self,
        action: Uuid,
    ) -> Result<CoordinatorReconcile, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let (_snapshot, verified) = self.fresh_identity().await?;
        let (operation, metadata, device) = {
            let state = self.lock_state();
            self.ensure_current(&verified)?;
            let summary = state
                .store
                .describe(action)?
                .ok_or(CoordinatorError::NotFound)?;
            let metadata = match &summary.state {
                ApprovalState::Unconfirmed(metadata)
                | ApprovalState::UnconfirmedCommitAttempted(metadata)
                | ApprovalState::Remembered { metadata, .. } => metadata.clone(),
                _ => return Err(CoordinatorError::NotRemembered),
            };
            if metadata.hub
                != (HubIdentity {
                    machine: verified.machine.clone(),
                    installation: verified.installation,
                })
            {
                return Err(CoordinatorError::IdentityMismatch);
            }
            let operation = state.store.operation(action)?;
            (operation, metadata, state.store.device())
        };
        let list = match self.transport.list(&verified).await {
            Ok(list) => list,
            Err(error) => return Err(map_call_error(error)),
        };
        let mut matches = list
            .approvals
            .iter()
            .filter(|item| item.receipt.action == action);
        let Some(listed) = matches.next() else {
            let state = self.lock_state();
            self.ensure_current(&verified)?;
            state.store.validate_operation(&operation)?;
            return Ok(CoordinatorReconcile::NotRemembered);
        };
        if matches.next().is_some() {
            return Err(CoordinatorError::InvalidResponse);
        }
        let verified_approval =
            validate_listed_approval(&verified, &metadata, device, action, listed)?;
        let mut state = self.lock_state();
        self.ensure_current(&verified)?;
        match state
            .store
            .accept_reconciled(&operation, &verified_approval)
        {
            Ok(ReconcileOutcome::Remembered) => {
                state.commit_attempts.remove(&action);
                Ok(CoordinatorReconcile::Remembered)
            }
            Ok(ReconcileOutcome::Revoked(begin)) => {
                state.commit_attempts.remove(&action);
                state.pending_reviews.remove(&action);
                Ok(CoordinatorReconcile::Revoked(begin))
            }
            Err(error) => Err(CoordinatorError::Store(error)),
        }
    }

    /// Explicit hub-side revocation. This does not itself remove local
    /// authority or purge local checkpoints; observe `revoked_at` through
    /// reconciliation to drive the local tombstone/purge flow.
    pub async fn revoke_server(&self, action: Uuid) -> Result<(), CoordinatorError> {
        self.revoke_server_with_target(action).await.map(|_| ())
    }

    /// Crate-private revoke entrypoint that captures the exact local target
    /// before network I/O and returns it only after the hub acknowledged
    /// revocation, with a post-reply exact-authority guard for the owner.
    pub(crate) async fn revoke_server_with_target(
        &self,
        action: Uuid,
    ) -> Result<NativeRevokeSuccess, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let (_snapshot, verified) = self.fresh_identity().await?;
        let target = {
            let state = self.lock_state();
            self.ensure_current(&verified)?;
            let summary = state
                .store
                .describe(action)?
                .ok_or(CoordinatorError::NotFound)?;
            let (metadata, receipt, purge_scope) = match &summary.state {
                ApprovalState::Remembered {
                    metadata,
                    receipt,
                    purge_scope,
                } => (metadata, *receipt, Some(purge_scope.clone())),
                ApprovalState::ForgetPending {
                    metadata,
                    receipt: Some(receipt),
                    purge_scope,
                } => (metadata, *receipt, purge_scope.clone()),
                _ => return Err(CoordinatorError::NotRemembered),
            };
            if metadata.hub
                != (HubIdentity {
                    machine: verified.machine.clone(),
                    installation: verified.installation,
                })
            {
                return Err(CoordinatorError::IdentityMismatch);
            }
            NativeRevokeTarget {
                action,
                operation: state.store.operation(action)?,
                profile_generation: verified.profile_generation,
                hub: metadata.hub.clone(),
                device: state.store.device(),
                destination: metadata.destination.clone(),
                receipt,
                purge_scope,
            }
        };
        let reply = match self.transport.revoke(&verified, target.receipt).await {
            Ok(reply) => reply,
            Err(error) => return Err(map_call_error(error)),
        };
        if !reply.ok {
            return Err(CoordinatorError::InvalidResponse);
        }
        self.ensure_current(&verified)?;
        let exact_authority = {
            let state = self.lock_state();
            self.ensure_current(&verified)?;
            match state
                .store
                .describe(action)
                .ok()
                .flatten()
                .map(|summary| summary.state)
            {
                Some(ApprovalState::Remembered {
                    metadata,
                    receipt,
                    purge_scope,
                }) => {
                    target
                        .purge_scope
                        .as_ref()
                        .is_some_and(|scope| *scope == purge_scope)
                        && metadata.hub == target.hub
                        && metadata.destination == target.destination
                        && receipt == target.receipt
                        && state.store.device() == target.device
                        && state.store.operation(action).ok().as_ref() == Some(&target.operation)
                        && target.profile_generation == verified.profile_generation
                }
                _ => false,
            }
        };
        Ok(NativeRevokeSuccess {
            target,
            exact_authority,
        })
    }

    /// Explicit local Forget. Returns a retained pending purge token for
    /// remembered approvals and never fakes checkpoint-purge completion.
    pub fn forget(&self, action: Uuid) -> Result<ForgetBegin, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let mut state = self.lock_state();
        state.pending_reviews.remove(&action);
        state.commit_attempts.remove(&action);
        Ok(state.store.begin_forget(action)?)
    }

    /// Explicit user Forget: durably persist the exact immutable receipt/hub/
    /// device/scope and pending hub-revoke intent, retire local authority and
    /// return exact-scope local purge work. No hub request is made here; an
    /// offline/missing Home session leaves the same retryable pending state.
    pub fn begin_forget_with_revoke(
        &self,
        action: Uuid,
    ) -> Result<ForgetProgress, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let mut state = self.lock_state();
        state.pending_reviews.remove(&action);
        // Keep commit_attempts: an in-flight/late commit may finish after
        // combined Forget starts and must adopt its receipt rather than
        // resurrect remembered authority.
        Ok(state.store.begin_combined_forget(action)?)
    }

    /// Read-only view of one durable combined-Forget pending target. No
    /// network or connection-usability gate is applied: pending local purge
    /// work and offline hub retry remain observable after restart.
    pub(crate) fn pending_forget_target(
        &self,
        action: Uuid,
    ) -> Result<ForgetRetryTarget, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let state = self.lock_state();
        Ok(state.store.combined_forget_target(action)?)
    }

    /// Enumerate durable combined-Forget pending targets (`ForgetPendingRevoke`
    /// and receipt-less `ForgetPendingCommit`) in store order. This performs
    /// no network work and never fabricates a token/scope for receipt-less
    /// intents.
    pub(crate) fn pending_forget_targets(
        &self,
    ) -> Result<Vec<ForgetRetryTarget>, CoordinatorError> {
        let state = self.lock_state();
        let summaries = state.store.list()?;
        let mut targets = Vec::new();
        for summary in summaries {
            if matches!(
                summary.state,
                ApprovalState::ForgetPendingCommit(_) | ApprovalState::ForgetPendingRevoke { .. }
            ) {
                targets.push(state.store.combined_forget_target(summary.action)?);
            }
        }
        Ok(targets)
    }

    /// Record the native checkpoint bridge's verified durable purge completion
    /// independently of hub revocation. A stale/wrong completion never marks
    /// the local half complete and no hub request is made here.
    pub fn acknowledge_forget_purge(
        &self,
        action: Uuid,
        token: &ForgetToken,
        completion: &PurgeCompletion,
    ) -> Result<ForgetProgress, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let mut state = self.lock_state();
        state.pending_reviews.remove(&action);
        Ok(state
            .store
            .acknowledge_combined_purge(action, token, completion)?)
    }

    /// Explicit retry of the pending half of a combined Forget using a fresh
    /// verified local identity and native Home session. Per-action retries are
    /// single-flight. A matching approvals-list entry is reconciled before one
    /// idempotent revoke mutation; receipt-less may-have-committed intents
    /// reconcile by exact action and never finalize while commit is in flight.
    pub async fn retry_forget_with_revoke(
        &self,
        action: Uuid,
    ) -> Result<ForgetProgress, CoordinatorError> {
        if action.is_nil() {
            return Err(CoordinatorError::InvalidInput("action"));
        }
        let retry_lock = {
            let mut state = self.lock_state();
            state
                .forget_locks
                .entry(action)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _retry_guard = retry_lock.lock().await;

        let target = {
            let mut state = self.lock_state();
            let summary = state
                .store
                .describe(action)?
                .ok_or(CoordinatorError::NotFound)?;
            match &summary.state {
                ApprovalState::ForgetPending {
                    receipt: Some(_),
                    purge_scope: Some(_),
                    ..
                }
                | ApprovalState::ForgetPendingCommit(_)
                | ApprovalState::ForgetPendingRevoke { .. }
                | ApprovalState::ForgottenRevoked
                | ApprovalState::ForgottenLocalOnly => {
                    // Upgrades an older scoped local-only tombstone
                    // conservatively; old finalized local-only records return
                    // a distinct error and are never promoted to D012 done.
                    match state.store.begin_combined_forget(action)? {
                        ForgetProgress::Forgotten => return Ok(ForgetProgress::Forgotten),
                        ForgetProgress::Pending { .. } => {}
                    }
                }
                _ => return Err(CoordinatorError::NotRemembered),
            }
            state.pending_reviews.remove(&action);
            state.store.combined_forget_target(action)?
        };
        if target.hub_revoke_complete {
            return Ok(progress_from_target(&target));
        }

        let (_snapshot, verified) = self.fresh_identity().await?;
        {
            let state = self.lock_state();
            self.ensure_current(&verified)?;
            self.ensure_forget_identity(&verified, &target)?;
            let current = state.store.combined_forget_target(action)?;
            if current != target {
                return Err(CoordinatorError::Changed);
            }
            if current.hub_revoke_complete {
                return Ok(progress_from_target(&current));
            }
        }

        // Reconcile before any revoke mutation. A missing list, transient
        // network/Home-auth failure, or non-matching response never proves
        // revocation and never triggers a blind revoke retry.
        let list = match self.transport.list(&verified).await {
            Ok(list) => list,
            Err(LocalCallError::ConnectionChanged) => {
                return Err(CoordinatorError::ConnectionChanged);
            }
            Err(LocalCallError::UnsupportedRemote) => {
                return Err(CoordinatorError::UnsupportedRemote);
            }
            Err(_) => return self.pending_forget_progress(action),
        };
        self.ensure_current(&verified)?;

        let receipt = if target.receipt.is_none() {
            // Receipt-less may-have-committed intent: match by exact action and
            // validate full scope before adopting a receipt.
            let mut matches = list
                .approvals
                .iter()
                .filter(|item| item.receipt.action == action);
            let Some(listed) = matches.next() else {
                // Absence in one list response, timing, or empty in-memory
                // tracking cannot prove a delayed/spawn_blocking commit will
                // not become visible later. Stay durably pending with local
                // authority retired and remote status unresolved; never invent
                // a receipt/scope or finalize as complete.
                let state = self.lock_state();
                self.ensure_current(&verified)?;
                let current = state.store.combined_forget_target(action)?;
                return Ok(progress_from_target(&current));
            };
            if matches.next().is_some() {
                return Err(CoordinatorError::InvalidResponse);
            }
            let listed = validate_listed_approval(
                &verified,
                &target.metadata,
                target.device,
                action,
                listed,
            )?;
            let (current, adopted) = {
                let mut state = self.lock_state();
                self.ensure_current(&verified)?;
                let before = state.store.combined_forget_target(action)?;
                let adopted = before.receipt.is_none();
                if adopted {
                    state.store.adopt_combined_receipt(action, listed.receipt)?;
                }
                (state.store.combined_forget_target(action)?, adopted)
            };
            let Some(current_receipt) = current.receipt else {
                return Err(CoordinatorError::Changed);
            };
            if current_receipt != listed.receipt {
                return Err(CoordinatorError::Changed);
            }
            let _ = adopted;
            if listed.revoked {
                return self.confirm_hub_revoke_and_progress(action, current_receipt, &verified);
            }
            current_receipt
        } else {
            let expected = target.receipt.ok_or(CoordinatorError::Changed)?;
            let mut matches = list
                .approvals
                .iter()
                .filter(|item| item.receipt == expected);
            let Some(listed) = matches.next() else {
                return self.pending_forget_progress(action);
            };
            if matches.next().is_some() {
                return Err(CoordinatorError::InvalidResponse);
            }
            let listed = validate_listed_approval(
                &verified,
                &target.metadata,
                target.device,
                action,
                listed,
            )?;
            if listed.revoked {
                return self.confirm_hub_revoke_and_progress(action, expected, &verified);
            }
            expected
        };

        match self.transport.revoke(&verified, receipt).await {
            Ok(reply) if reply.ok => {
                self.ensure_current(&verified)?;
                self.confirm_hub_revoke_and_progress(action, receipt, &verified)
            }
            Ok(_) => self.pending_forget_progress(action),
            Err(LocalCallError::ConnectionChanged) => Err(CoordinatorError::ConnectionChanged),
            Err(LocalCallError::UnsupportedRemote) => Err(CoordinatorError::UnsupportedRemote),
            // Offline, response loss/uncertain, missing/expired native Home
            // auth or a denied revoke leave the durable pending record visible
            // for a later explicit retry/reconciliation.
            Err(_) => self.pending_forget_progress(action),
        }
    }

    fn ensure_forget_identity(
        &self,
        verified: &VerifiedLocalIdentity,
        target: &ForgetRetryTarget,
    ) -> Result<(), CoordinatorError> {
        if target.metadata.hub
            != (HubIdentity {
                machine: verified.machine.clone(),
                installation: verified.installation,
            })
        {
            return Err(CoordinatorError::IdentityMismatch);
        }
        Ok(())
    }

    fn pending_forget_progress(&self, action: Uuid) -> Result<ForgetProgress, CoordinatorError> {
        let state = self.lock_state();
        Ok(progress_from_target(
            &state.store.combined_forget_target(action)?,
        ))
    }

    fn confirm_hub_revoke_and_progress(
        &self,
        action: Uuid,
        receipt: Receipt,
        verified: &VerifiedLocalIdentity,
    ) -> Result<ForgetProgress, CoordinatorError> {
        let mut state = self.lock_state();
        self.ensure_current(verified)?;
        Ok(state.store.confirm_hub_revoke(action, receipt)?)
    }

    /// Request one validated native renewal grant for an explicit window-intent
    /// identity. No Home cookie is used; a held response is revalidated against
    /// the captured operation and connection generation before a grant exists.
    pub async fn request_renewal(
        &self,
        action: Uuid,
        window_intent: WindowIntentId,
    ) -> Result<NativeRenewalGrant, CoordinatorError> {
        if action.is_nil() || window_intent.as_uuid().is_nil() {
            return Err(CoordinatorError::InvalidInput("renewal intent"));
        }
        let (_snapshot, verified) = self.fresh_identity().await?;
        let (operation, hub, device, destination, receipt, credential) = {
            let mut state = self.lock_state();
            self.ensure_current(&verified)?;
            let summary = state
                .store
                .describe(action)?
                .ok_or(CoordinatorError::NotFound)?;
            let (metadata, receipt) = match &summary.state {
                ApprovalState::Remembered {
                    metadata, receipt, ..
                } => (metadata.clone(), *receipt),
                _ => return Err(CoordinatorError::NotRemembered),
            };
            let hub = HubIdentity {
                machine: verified.machine.clone(),
                installation: verified.installation,
            };
            if metadata.hub != hub {
                return Err(CoordinatorError::IdentityMismatch);
            }
            validate_module_destination(&metadata.destination)?;
            let operation = state.store.operation(action)?;
            let authorization = state.store.authorize_renew(&operation)?;
            let credential = authorization.credential().expose().to_owned();
            if authorization.hub != hub
                || authorization.destination != metadata.destination
                || authorization.device != state.store.device()
                || authorization.receipt != receipt
            {
                return Err(CoordinatorError::Changed);
            }
            (
                operation,
                hub,
                authorization.device,
                authorization.destination,
                authorization.receipt,
                credential,
            )
        };
        self.ensure_current(&verified)?;
        let renew_started = self.now();
        let reply = match self
            .transport
            .renew(
                &verified,
                &RenewRequest {
                    receipt,
                    credential,
                },
            )
            .await
        {
            Ok(reply) => reply,
            Err(error) => return Err(map_call_error(error)),
        };
        let (title, origin, code, expires_in_secs) = validate_renew_reply(&reply, &destination)?;
        let deadline = renew_started + Duration::from_secs(expires_in_secs);
        let lease_expires_at = renew_started + Duration::from_secs(LEASE_EXPIRES_SECS);
        if self.now() >= deadline {
            return Err(CoordinatorError::GrantExpired);
        }
        {
            let state = self.lock_state();
            self.ensure_current(&verified)?;
            state.store.validate_operation(&operation)?;
            let summary = state
                .store
                .describe(action)?
                .ok_or(CoordinatorError::NotFound)?;
            match &summary.state {
                ApprovalState::Remembered {
                    metadata,
                    receipt: current,
                    ..
                } if metadata.hub == hub
                    && metadata.destination == destination
                    && *current == receipt => {}
                _ => return Err(CoordinatorError::Changed),
            }
        }
        Ok(NativeRenewalGrant {
            id: Uuid::new_v4(),
            operation,
            hub,
            device,
            destination,
            receipt,
            window_intent,
            connection_generation: verified.profile_generation,
            origin,
            title,
            code,
            deadline,
            lease_expires_at,
        })
    }

    /// Consume one opaque renewal grant exactly once under fresh connection
    /// identity, current approval operation/profile/window intent and deadline.
    /// Local Forget or a profile/connection change invalidates grants without
    /// returning their code; repeat consumption is rejected.
    pub async fn consume_renewal_grant(
        &self,
        grant: &NativeRenewalGrant,
        window_intent: WindowIntentId,
    ) -> Result<NativeRedemptionRequest, CoordinatorError> {
        {
            let state = self.lock_state();
            if self.now() >= grant.deadline {
                return Err(CoordinatorError::GrantExpired);
            }
            if window_intent != grant.window_intent {
                return Err(CoordinatorError::GrantWindowMismatch);
            }
            if state.consumed_grants.contains_key(&grant.id) {
                return Err(CoordinatorError::GrantConsumed);
            }
        }
        let (_snapshot, verified) = self.fresh_identity().await?;
        let mut state = self.lock_state();
        if state.consumed_grants.contains_key(&grant.id) {
            return Err(CoordinatorError::GrantConsumed);
        }
        if self.now() >= grant.deadline {
            return Err(CoordinatorError::GrantExpired);
        }
        if window_intent != grant.window_intent {
            return Err(CoordinatorError::GrantWindowMismatch);
        }
        self.ensure_current(&verified)?;
        if grant.connection_generation != verified.profile_generation
            || grant.hub.machine != verified.machine
            || grant.hub.installation != verified.installation
        {
            return Err(CoordinatorError::ConnectionChanged);
        }
        state.store.validate_operation(&grant.operation)?;
        let summary = state
            .store
            .describe(grant.action())?
            .ok_or(CoordinatorError::NotFound)?;
        match &summary.state {
            ApprovalState::Remembered {
                metadata, receipt, ..
            } if metadata.hub == grant.hub
                && metadata.destination == grant.destination
                && *receipt == grant.receipt
                && grant.device == state.store.device() => {}
            _ => return Err(CoordinatorError::Changed),
        }
        if self.now() >= grant.deadline {
            return Err(CoordinatorError::GrantExpired);
        }
        state.consumed_grants.insert(grant.id, grant.deadline);
        Ok(NativeRedemptionRequest {
            grant_id: grant.id,
            action: grant.action(),
            window_intent: grant.window_intent,
            origin: grant.origin.clone(),
            code: grant.code.clone(),
            deadline: grant.deadline,
        })
    }

    fn validate_redemption_authority_in_state(
        &self,
        state: &CoordinatorState<P, V>,
        grant: &NativeRenewalGrant,
        window_intent: WindowIntentId,
        verified: &VerifiedLocalIdentity,
        check_deadline: bool,
    ) -> Result<PurgeScope, CoordinatorError> {
        if window_intent != grant.window_intent {
            return Err(CoordinatorError::GrantWindowMismatch);
        }
        if check_deadline && self.now() >= grant.deadline {
            return Err(CoordinatorError::GrantExpired);
        }
        self.ensure_current(verified)?;
        if grant.connection_generation != verified.profile_generation
            || grant.hub.machine != verified.machine
            || grant.hub.installation != verified.installation
        {
            return Err(CoordinatorError::ConnectionChanged);
        }
        state.store.validate_operation(&grant.operation)?;
        let summary = state
            .store
            .describe(grant.action())?
            .ok_or(CoordinatorError::NotFound)?;
        match summary.state {
            ApprovalState::Remembered {
                metadata,
                receipt,
                purge_scope,
            } if metadata.hub == grant.hub
                && metadata.destination == grant.destination
                && receipt == grant.receipt
                && grant.device == state.store.device()
                && purge_scope.version == 1
                && purge_scope.installation == verified.installation
                && purge_scope.device == grant.device
                && purge_scope.approval == receipt.id
                && purge_scope.generation == receipt.generation
                && purge_scope.destination == grant.destination =>
            {
                Ok(purge_scope)
            }
            _ => Err(CoordinatorError::Changed),
        }
    }

    fn revalidate_redemption_authority(
        &self,
        grant: &NativeRenewalGrant,
        window_intent: WindowIntentId,
        verified: &VerifiedLocalIdentity,
    ) -> Result<PurgeScope, CoordinatorError> {
        let state = self.lock_state();
        self.validate_redemption_authority_in_state(&state, grant, window_intent, verified, false)
    }

    /// Narrow crate-private authority check for a sealed native lease. Fresh
    /// identity/profile/installation validation precedes an exact current
    /// Remembered operation/metadata/receipt/purge-scope/device check. The store
    /// lock is held only after the awaited identity probe and never over
    /// network I/O.
    pub(crate) async fn validate_native_lease_authority(
        &self,
        lease: &SealedPageLease,
    ) -> Result<(), CoordinatorError> {
        if self.now() >= lease.lease_expires_at {
            return Err(CoordinatorError::GrantExpired);
        }
        let (_snapshot, verified) = self.fresh_identity().await?;
        if verified.profile_generation != lease.connection_generation
            || verified.machine != lease.hub.machine
            || verified.installation != lease.hub.installation
        {
            return Err(CoordinatorError::ConnectionChanged);
        }
        if self.now() >= lease.lease_expires_at {
            return Err(CoordinatorError::GrantExpired);
        }
        let state = self.lock_state();
        self.ensure_current(&verified)?;
        let operation = state.store.operation(lease.receipt.action)?;
        state.store.validate_operation(&operation)?;
        let summary = state
            .store
            .describe(lease.receipt.action)?
            .ok_or(CoordinatorError::NotFound)?;
        match summary.state {
            ApprovalState::Remembered {
                metadata,
                receipt,
                purge_scope,
            } if metadata.hub == lease.hub
                && metadata.destination == lease.destination
                && receipt == lease.receipt
                && lease.device == state.store.device()
                && purge_scope == lease.purge_scope
                && purge_scope.version == 1
                && purge_scope.installation == verified.installation
                && purge_scope.device == lease.device
                && purge_scope.approval == receipt.id
                && purge_scope.generation == receipt.generation
                && purge_scope.destination == lease.destination =>
            {
                Ok(())
            }
            _ => Err(CoordinatorError::Changed),
        }
    }

    async fn fresh_identity(
        &self,
    ) -> Result<(LocalConnectionSnapshot, VerifiedLocalIdentity), CoordinatorError> {
        let before = self.transport.snapshot();
        before.require_local()?;
        let verified = self.transport.verify_identity().await?;
        validate_local_identity(&before, &verified)?;
        let after = self.transport.snapshot();
        after.require_local()?;
        if before.profile_generation != after.profile_generation
            || before.machine != after.machine
            || verified.profile_generation != before.profile_generation
        {
            return Err(CoordinatorError::ConnectionChanged);
        }
        Ok((before, verified))
    }

    fn ensure_current(&self, verified: &VerifiedLocalIdentity) -> Result<(), CoordinatorError> {
        let snapshot = self.transport.snapshot();
        snapshot.require_local()?;
        if snapshot.profile_generation != verified.profile_generation
            || snapshot.machine.as_deref() != Some(verified.machine.as_str())
        {
            return Err(CoordinatorError::ConnectionChanged);
        }
        Ok(())
    }

    fn cleanup_unconfirmed(&self, action: Uuid) {
        let mut state = self.lock_state();
        cleanup_unconfirmed(&mut state.store, action);
    }

    fn cleanup_after_definite_commit_failure(&self, action: Uuid, operation: Option<&Operation>) {
        let mut state = self.lock_state();
        state.commit_attempts.remove(&action);
        state.pending_reviews.remove(&action);
        let summary = state
            .store
            .describe(action)
            .ok()
            .flatten()
            .map(|summary| summary.state);
        match summary {
            Some(ApprovalState::Unconfirmed(_)) => cleanup_unconfirmed(&mut state.store, action),
            Some(ApprovalState::UnconfirmedCommitAttempted(_)) => {
                if let Some(operation) = operation {
                    let _ = state.store.cleanup_unconfirmed_attempt(action, operation);
                }
            }
            _ => {}
        }
    }
}

impl
    ApprovalCoordinator<FilePersistence, KeyringVault, LocalDaemonTransport<DesktopLocalConnection>>
{
    /// Production local constructor (compile-wired; no Tauri command/UI yet).
    /// The caller supplies the app/profile generation snapshot closure; future
    /// wiring in `lib.rs` can derive it from `AppState::session` and the active
    /// local mode without adding another authority source.
    pub fn open_local(
        config_dir: &Path,
        snapshot: impl Fn() -> LocalConnectionSnapshot + Send + Sync + 'static,
    ) -> Result<Self, CoordinatorError> {
        let persistence = FilePersistence::new(config_dir.join(super::scoped_approvals::FILE_NAME));
        let vault = KeyringVault;
        let probe = DesktopLocalConnection::new(snapshot);
        let transport = LocalDaemonTransport::production(probe)?;
        Self::open_with(persistence, vault, transport)
    }
}

impl<P: ApprovalPersistence, V: CredentialVault, C: LocalConnectionProbe>
    ApprovalCoordinator<P, V, LocalDaemonTransport<C>>
{
    /// Coordinator-owned native-host redemption prerequisite. Consumes the
    /// opaque renewal grant exactly once after fresh identity/current
    /// operation/window/deadline checks, performs at most one cookie-free
    /// scoped-page redemption, captures the page cookie native-only, and then
    /// runs a read-only revision-bound session/info/module-recovery proof.
    /// Authority is rechecked after every awaited stage. The returned sealed
    /// lease is only a candidate; no activation or renderer exposure occurs.
    pub(crate) async fn redeem_renewal_for_host(
        &self,
        grant: &NativeRenewalGrant,
        window_intent: WindowIntentId,
    ) -> Result<SealedPageLease, CoordinatorError> {
        if window_intent != grant.window_intent {
            return Err(CoordinatorError::GrantWindowMismatch);
        }
        if self.now() >= grant.deadline {
            return Err(CoordinatorError::GrantExpired);
        }
        if self.now() >= grant.lease_expires_at {
            return Err(CoordinatorError::GrantExpired);
        }
        let page_host = scoped_page_host(&grant.origin)
            .ok_or(CoordinatorError::InvalidResponse)?
            .to_owned();
        {
            let state = self.lock_state();
            if state.consumed_grants.contains_key(&grant.id) {
                return Err(CoordinatorError::GrantConsumed);
            }
        }
        let (_snapshot, verified) = self.fresh_identity().await?;
        {
            let mut state = self.lock_state();
            if state.consumed_grants.contains_key(&grant.id) {
                return Err(CoordinatorError::GrantConsumed);
            }
            let _ = self.validate_redemption_authority_in_state(
                &state,
                grant,
                window_intent,
                &verified,
                true,
            )?;
            if self.now() >= grant.lease_expires_at {
                return Err(CoordinatorError::GrantExpired);
            }
            // Consume immediately before the one allowed redemption request.
            // Every failure/uncertainty after this point leaves the grant
            // consumed with no automatic replay.
            state.consumed_grants.insert(grant.id, grant.deadline);
        }

        let cookie = match self
            .transport
            .redeem_scoped_page(&verified, &page_host, &grant.code)
            .await
        {
            Ok(cookie) => cookie,
            Err(error) => return Err(map_call_error(error)),
        };
        let _ = self.revalidate_redemption_authority(grant, window_intent, &verified)?;

        let session = match self
            .transport
            .scoped_page_session(&page_host, &cookie)
            .await
        {
            Ok(session) => session,
            Err(error) => return Err(map_call_error(error)),
        };
        let _ = self.revalidate_redemption_authority(grant, window_intent, &verified)?;
        let revision = validate_scoped_session(&session)?;

        let info = match self
            .transport
            .scoped_page_info(&page_host, &cookie, &revision)
            .await
        {
            Ok(info) => info,
            Err(error) => return Err(map_call_error(error)),
        };
        let _ = self.revalidate_redemption_authority(grant, window_intent, &verified)?;
        validate_scoped_info(&info, grant)?;

        let modules = match self
            .transport
            .scoped_page_modules(&page_host, &cookie, &revision)
            .await
        {
            Ok(modules) => modules,
            Err(error) => return Err(map_call_error(error)),
        };
        let _ = self.revalidate_redemption_authority(grant, window_intent, &verified)?;
        let (instance, grants) = validate_scoped_modules(&modules, grant)?;

        let page_recovery = match self
            .transport
            .scoped_page_recovery(&page_host, &cookie, &revision)
            .await
        {
            Ok(recovery) => recovery,
            Err(error) => return Err(map_call_error(error)),
        };
        let mut expected_scope =
            self.revalidate_redemption_authority(grant, window_intent, &verified)?;
        validate_scoped_owner_recovery(&page_recovery, &expected_scope)?;
        let owner = page_recovery.owner;

        let Destination::Module { id: module_id } = &grant.destination;
        let recovery_request = ScopedRecoveryRequestDto {
            target: ScopedRecoveryTargetDto {
                node: "local",
                machine: grant.hub.machine.clone(),
                module: module_id.clone(),
            },
            expected: ScopedRecoveryExpectedDto { instance, grants },
        };
        let module_recovery = match self
            .transport
            .scoped_page_module_recovery(&page_host, &cookie, &revision, &recovery_request)
            .await
        {
            Ok(recovery) => recovery,
            Err(error) => return Err(map_call_error(error)),
        };
        expected_scope = self.revalidate_redemption_authority(grant, window_intent, &verified)?;
        validate_scoped_module_recovery(&module_recovery, &owner, &expected_scope)?;
        let binding = module_recovery.binding;

        let final_session = match self
            .transport
            .scoped_page_session(&page_host, &cookie)
            .await
        {
            Ok(session) => session,
            Err(error) => return Err(map_call_error(error)),
        };
        expected_scope = self.revalidate_redemption_authority(grant, window_intent, &verified)?;
        let final_revision = validate_scoped_session(&final_session)?;
        if final_revision != revision {
            return Err(CoordinatorError::Changed);
        }
        // Final expiry guard after every proof await, immediately before the
        // candidate can be handed to future activation code.
        if self.now() >= grant.lease_expires_at {
            return Err(CoordinatorError::GrantExpired);
        }

        Ok(SealedPageLease {
            page_host,
            cookie,
            hub: grant.hub.clone(),
            device: grant.device,
            destination: grant.destination.clone(),
            receipt: grant.receipt,
            purge_scope: expected_scope,
            owner,
            binding,
            session_revision: revision,
            window_intent,
            connection_generation: verified.profile_generation,
            lease_expires_at: grant.lease_expires_at,
        })
    }
}

impl<P, V, T> NativeLeaseAuthority for ApprovalCoordinator<P, V, T>
where
    P: ApprovalPersistence + Send + Sync,
    V: CredentialVault + Send + Sync,
    T: LocalHubTransport,
{
    fn validate_native_lease<'a>(
        &'a self,
        lease: &'a SealedPageLease,
    ) -> CoordFuture<'a, Result<(), CoordinatorError>> {
        Box::pin(async move { self.validate_native_lease_authority(lease).await })
    }
}

fn cleanup_unconfirmed<P: ApprovalPersistence, V: CredentialVault>(
    store: &mut ScopedApprovals<P, V>,
    action: Uuid,
) {
    let Ok(Some(summary)) = store.describe(action) else {
        return;
    };
    if matches!(summary.state, ApprovalState::Unconfirmed(_)) {
        let _ = store.begin_forget(action);
    }
}

fn validate_local_identity(
    snapshot: &LocalConnectionSnapshot,
    verified: &VerifiedLocalIdentity,
) -> Result<(), CoordinatorError> {
    if !valid_identifier(&verified.machine) || verified.installation.is_nil() {
        return Err(CoordinatorError::IdentityMismatch);
    }
    if snapshot.machine.as_deref() != Some(verified.machine.as_str())
        || verified.profile_generation != snapshot.profile_generation
    {
        return Err(CoordinatorError::IdentityMismatch);
    }
    Ok(())
}

fn validate_module_destination(destination: &Destination) -> Result<(), CoordinatorError> {
    match destination {
        Destination::Module { id } => validate_module_id(id),
    }
}

fn validate_module_id(id: &str) -> Result<(), CoordinatorError> {
    if valid_identifier(id) {
        Ok(())
    } else {
        Err(CoordinatorError::InvalidInput("module id"))
    }
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphanumeric())
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        })
        && value != "local"
}

fn validate_label(label: &str) -> Result<(), CoordinatorError> {
    if label.len() <= MAX_LABEL_BYTES && !label.chars().any(char::is_control) {
        Ok(())
    } else {
        Err(CoordinatorError::InvalidInput("label"))
    }
}

fn valid_session_revision(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_hex_component(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn scoped_page_host(origin: &str) -> Option<&str> {
    let host = origin.strip_prefix("http://")?;
    let label = host.strip_suffix(".pages.orqella.invalid")?;
    valid_hex_component(label, 48).then_some(host)
}

fn valid_grant_origin(origin: &str) -> bool {
    scoped_page_host(origin).is_some()
}

fn valid_digest(value: &str) -> bool {
    valid_hex_component(value, 64)
}

fn validate_scoped_session(session: &ScopedSessionDto) -> Result<String, CoordinatorError> {
    if !session.privileged || !session.dashboard || session.reconnect_required == Some(true) {
        return Err(CoordinatorError::InvalidResponse);
    }
    session
        .session_revision
        .clone()
        .filter(|revision| valid_session_revision(revision))
        .ok_or(CoordinatorError::InvalidResponse)
}

fn validate_scoped_info(
    info: &ScopedInfoDto,
    grant: &NativeRenewalGrant,
) -> Result<(), CoordinatorError> {
    let Destination::Module { id } = &grant.destination;
    if info.config.machine_id != grant.hub.machine
        || info.page.node != "local"
        || info.page.module != *id
    {
        return Err(CoordinatorError::Changed);
    }
    Ok(())
}

fn validate_scoped_modules(
    modules: &[ScopedModuleRowDto],
    grant: &NativeRenewalGrant,
) -> Result<(Uuid, BTreeMap<String, Uuid>), CoordinatorError> {
    let Destination::Module { id } = &grant.destination;
    let mut matches = modules.iter().filter(|row| row.id == *id);
    let Some(row) = matches.next() else {
        return Err(CoordinatorError::Changed);
    };
    if matches.next().is_some()
        || !row.enabled
        || !row.has_page
        || row
            .remote_node
            .as_deref()
            .is_some_and(|node| node != "local")
    {
        return Err(CoordinatorError::Changed);
    }
    let Some(instance) = row.instance_id.filter(|instance| !instance.is_nil()) else {
        return Err(CoordinatorError::Changed);
    };
    if row.grant_ids.values().any(Uuid::is_nil) {
        return Err(CoordinatorError::InvalidResponse);
    }
    Ok((instance, row.grant_ids.clone()))
}

fn validate_scoped_owner_recovery(
    recovery: &ScopedOwnerRecoveryDto,
    expected_scope: &PurgeScope,
) -> Result<(), CoordinatorError> {
    if !valid_digest(&recovery.owner) {
        return Err(CoordinatorError::InvalidResponse);
    }
    if recovery.purge_scope != *expected_scope {
        return Err(CoordinatorError::Changed);
    }
    Ok(())
}

fn validate_scoped_module_recovery(
    recovery: &ScopedModuleRecoveryDto,
    expected_owner: &str,
    expected_scope: &PurgeScope,
) -> Result<(), CoordinatorError> {
    if !valid_digest(&recovery.owner)
        || recovery.owner != expected_owner
        || !valid_digest(&recovery.binding)
    {
        return Err(CoordinatorError::InvalidResponse);
    }
    if recovery.purge_scope != *expected_scope {
        return Err(CoordinatorError::Changed);
    }
    Ok(())
}

fn validate_review_reply(
    verified: &VerifiedLocalIdentity,
    device: Uuid,
    action: Uuid,
    module_id: &str,
    reply: ReviewReply,
) -> Result<(ReviewOffer, VerifiedReview), CoordinatorError> {
    if reply.review.is_nil()
        || reply.action != action
        || reply.device != device
        || reply.machine != verified.machine
        || reply.destination
            != (Destination::Module {
                id: module_id.to_owned(),
            })
        || reply.expires_in_secs == 0
        || reply.expires_in_secs > MAX_REVIEW_TTL_SECS
    {
        return Err(CoordinatorError::InvalidResponse);
    }
    if reply.resource_name.is_empty()
        || reply.resource_name.len() > 512
        || reply.resource_name.chars().any(char::is_control)
        || reply.permissions.len() > 256
        || reply.permissions.iter().any(|permission| {
            permission.is_empty()
                || permission.len() > 256
                || permission.chars().any(char::is_control)
        })
    {
        return Err(CoordinatorError::InvalidResponse);
    }
    let offer = ReviewOffer {
        action,
        module_id: module_id.to_owned(),
        resource_name: reply.resource_name,
        permissions: reply.permissions,
        expires_in_secs: reply.expires_in_secs,
    };
    let verified_review = VerifiedReview {
        review: reply.review,
        action: reply.action,
        device: reply.device,
        machine: reply.machine,
        destination: reply.destination,
        expires_in_secs: reply.expires_in_secs,
    };
    Ok((offer, verified_review))
}

fn validate_renew_reply(
    reply: &RenewReply,
    destination: &Destination,
) -> Result<(String, String, String, u64), CoordinatorError> {
    let Destination::Module { id } = destination;
    if !valid_identifier(id)
        || reply.title.is_empty()
        || reply.title.len() > 512
        || reply.title.chars().any(char::is_control)
        || reply.lease_expires_in_secs != LEASE_EXPIRES_SECS
        || reply.expires_in_secs == 0
        || reply.expires_in_secs > MAX_GRANT_TTL_SECS
        || !valid_grant_origin(&reply.origin)
        || !valid_hex_component(&reply.code, 32)
    {
        return Err(CoordinatorError::InvalidResponse);
    }
    Ok((
        reply.title.clone(),
        reply.origin.clone(),
        reply.code.clone(),
        reply.expires_in_secs,
    ))
}

fn valid_text_field(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

fn validate_listed_approval(
    verified: &VerifiedLocalIdentity,
    metadata: &super::scoped_approvals::ApprovalMetadata,
    device: Uuid,
    action: Uuid,
    listed: &ListedApprovalDto,
) -> Result<VerifiedApproval, CoordinatorError> {
    let Destination::Module { id: module_id } = &metadata.destination;
    if listed.receipt.action != action
        || listed.receipt.installation != verified.installation
        || listed.receipt.id.is_nil()
        || listed.receipt.generation.is_nil()
        || listed.scope.owner.device != device
        || listed.scope.owner.principal == [0; 32]
        || !matches!(listed.scope.owner.transport, ListedTransportDto::Local)
        || listed.scope.target.machine != verified.machine
        || !matches!(listed.scope.target.transport, ListedTransportDto::Local)
    {
        return Err(CoordinatorError::Changed);
    }
    let ListedResourceDto::Module {
        id: resource_id,
        approval,
    } = &listed.scope.resource
    else {
        return Err(CoordinatorError::Changed);
    };
    if resource_id != module_id || !valid_text_field(approval, 512) {
        return Err(CoordinatorError::Changed);
    }
    if !listed.label.is_empty()
        && (listed.label.len() > MAX_LABEL_BYTES || listed.label.chars().any(char::is_control))
    {
        return Err(CoordinatorError::InvalidResponse);
    }
    if !valid_text_field(&listed.created_at, 128)
        || listed
            .revoked_at
            .as_deref()
            .is_some_and(|value| !valid_text_field(value, 128))
    {
        return Err(CoordinatorError::InvalidResponse);
    }
    Ok(VerifiedApproval {
        receipt: listed.receipt,
        device,
        machine: verified.machine.clone(),
        destination: metadata.destination.clone(),
        revoked: listed.revoked_at.is_some(),
    })
}

fn progress_from_target(target: &ForgetRetryTarget) -> ForgetProgress {
    ForgetProgress::Pending {
        token: target.token.clone(),
        local_purge_complete: target.local_purge_complete,
        hub_revoke_complete: target.hub_revoke_complete,
    }
}

fn map_identity_call_error(error: LocalCallError) -> CoordinatorError {
    match error {
        LocalCallError::LocalUnavailable | LocalCallError::Uncertain => {
            CoordinatorError::LocalUnavailable
        }
        LocalCallError::UnsupportedRemote => CoordinatorError::UnsupportedRemote,
        LocalCallError::ConnectionChanged => CoordinatorError::ConnectionChanged,
        LocalCallError::RedirectBlocked => CoordinatorError::RedirectBlocked,
        LocalCallError::ResponseTooLarge => CoordinatorError::ResponseTooLarge,
        LocalCallError::InvalidResponse => CoordinatorError::InvalidResponse,
        LocalCallError::Unauthorized | LocalCallError::Status(401 | 403) => {
            CoordinatorError::IdentityMismatch
        }
        LocalCallError::Status(_) => CoordinatorError::LocalUnavailable,
    }
}

fn map_call_error(error: LocalCallError) -> CoordinatorError {
    match error {
        LocalCallError::LocalUnavailable | LocalCallError::Uncertain => {
            CoordinatorError::LocalUnavailable
        }
        LocalCallError::UnsupportedRemote => CoordinatorError::UnsupportedRemote,
        LocalCallError::ConnectionChanged => CoordinatorError::ConnectionChanged,
        LocalCallError::RedirectBlocked => CoordinatorError::RedirectBlocked,
        LocalCallError::ResponseTooLarge => CoordinatorError::ResponseTooLarge,
        LocalCallError::InvalidResponse => CoordinatorError::InvalidResponse,
        LocalCallError::Unauthorized | LocalCallError::Status(401) => {
            CoordinatorError::HomeSessionInvalid
        }
        LocalCallError::Status(403) => CoordinatorError::Denied,
        LocalCallError::Status(400) => CoordinatorError::BadRequest,
        LocalCallError::Status(404) => CoordinatorError::NotFound,
        LocalCallError::Status(409) => CoordinatorError::Changed,
        LocalCallError::Status(_) => CoordinatorError::LocalUnavailable,
    }
}

fn commit_failure_is_definite(error: &LocalCallError) -> bool {
    matches!(
        error,
        LocalCallError::Unauthorized
            | LocalCallError::Status(400 | 401 | 403 | 404 | 409 | 422 | 429)
            | LocalCallError::RedirectBlocked
            | LocalCallError::UnsupportedRemote
            | LocalCallError::ConnectionChanged
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::scoped_approvals::{
        ApprovalPersistence, CheckpointPurge, CredentialVault, PersistenceError, PurgeError,
        SecretCredential, VaultError,
    };
    use axum::extract::State;
    use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use std::collections::{BTreeMap, HashMap};
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    #[derive(Default)]
    struct VaultState {
        entries: BTreeMap<Uuid, SecretCredential>,
        fail_load: bool,
        fail_store: bool,
        fail_delete: bool,
        loads: usize,
        stores: usize,
        deletes: usize,
    }

    #[derive(Clone)]
    pub(crate) struct FakeVault {
        state: Arc<StdMutex<VaultState>>,
        events: Arc<StdMutex<Vec<String>>>,
    }

    impl FakeVault {
        pub(crate) fn new(events: Arc<StdMutex<Vec<String>>>) -> Self {
            Self {
                state: Arc::new(StdMutex::new(VaultState::default())),
                events,
            }
        }

        fn loads(&self) -> usize {
            self.state.lock().unwrap().loads
        }

        fn stores(&self) -> usize {
            self.state.lock().unwrap().stores
        }

        pub(crate) fn set_fail_load(&self, fail: bool) {
            self.state.lock().unwrap().fail_load = fail;
        }

        pub(crate) fn set_fail_store(&self, fail: bool) {
            self.state.lock().unwrap().fail_store = fail;
        }

        pub(crate) fn set_fail_delete(&self, fail: bool) {
            self.state.lock().unwrap().fail_delete = fail;
        }
    }

    impl CredentialVault for FakeVault {
        fn store(&mut self, action: Uuid, credential: &SecretCredential) -> Result<(), VaultError> {
            self.events.lock().unwrap().push("vault-store".into());
            let mut state = self.state.lock().unwrap();
            state.stores += 1;
            if state.fail_store {
                return Err(VaultError::Unavailable);
            }
            state.entries.insert(action, credential.clone());
            Ok(())
        }

        fn load(&mut self, action: Uuid) -> Result<Option<SecretCredential>, VaultError> {
            self.events.lock().unwrap().push("vault-load".into());
            let mut state = self.state.lock().unwrap();
            state.loads += 1;
            if state.fail_load {
                return Err(VaultError::Unavailable);
            }
            Ok(state.entries.get(&action).cloned())
        }

        fn delete(&mut self, action: Uuid) -> Result<(), VaultError> {
            self.events.lock().unwrap().push("vault-delete".into());
            let mut state = self.state.lock().unwrap();
            state.deletes += 1;
            if state.fail_delete {
                return Err(VaultError::Unavailable);
            }
            state.entries.remove(&action);
            Ok(())
        }
    }

    struct PersistState {
        bytes: Option<Vec<u8>>,
        fail_save: bool,
    }

    #[derive(Clone)]
    pub(crate) struct FakePersistence(Arc<StdMutex<PersistState>>);

    impl FakePersistence {
        fn new() -> Self {
            Self(Arc::new(StdMutex::new(PersistState {
                bytes: None,
                fail_save: false,
            })))
        }
    }

    impl ApprovalPersistence for FakePersistence {
        fn load(&mut self) -> Result<Option<Vec<u8>>, PersistenceError> {
            Ok(self.0.lock().unwrap().bytes.clone())
        }

        fn save(&mut self, bytes: &[u8]) -> Result<(), PersistenceError> {
            let mut state = self.0.lock().unwrap();
            if state.fail_save {
                return Err(PersistenceError::Unavailable);
            }
            state.bytes = Some(bytes.to_vec());
            Ok(())
        }
    }

    #[derive(Clone, Debug)]
    struct FakeCall {
        method: &'static str,
        cookie: Option<String>,
        revision: Option<String>,
        bootstrap: Option<String>,
        credential_present: bool,
        action: Option<Uuid>,
        review: Option<Uuid>,
        receipt: Option<Receipt>,
    }

    struct Hold<T> {
        entered: Option<oneshot::Sender<()>>,
        response: Option<oneshot::Receiver<Result<T, LocalCallError>>>,
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum ReviewTamper {
        #[default]
        None,
        Action,
        Device,
        Machine,
        Destination,
        Expiry,
        Resource,
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum CommitTamper {
        #[default]
        None,
        Installation,
        Action,
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum RenewTamper {
        #[default]
        None,
        Origin,
        Code,
        Lease,
        Expiry,
        Title,
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum ListTamper {
        #[default]
        None,
        Device,
        Machine,
        Module,
        ResourceKind,
        OwnerTransport,
    }

    struct FakeTransportState {
        snapshot: LocalConnectionSnapshot,
        identity: Result<VerifiedLocalIdentity, CoordinatorError>,
        identity_calls: usize,
        calls: Vec<FakeCall>,
        last_review_action: Option<Uuid>,
        last_review_device: Option<Uuid>,
        last_review_machine: Option<String>,
        last_review_destination: Option<Destination>,
        last_receipt: Option<Receipt>,
        review_tamper: ReviewTamper,
        review_error: Option<LocalCallError>,
        review_hold: Option<Hold<ReviewReply>>,
        commit_tamper: CommitTamper,
        commit_error: Option<LocalCallError>,
        commit_hold: Option<Hold<CommitReply>>,
        lose_commit_response: bool,
        delayed_commit_receipt: Option<Receipt>,
        list_reply: ListReply,
        list_error: Option<LocalCallError>,
        list_hold: Option<Hold<ListReply>>,
        list_tamper: ListTamper,
        revoke_ok: bool,
        revoke_error: Option<LocalCallError>,
        revoke_lost: bool,
        renew_reply: RenewReply,
        renew_error: Option<LocalCallError>,
        renew_tamper: RenewTamper,
        renew_hold: Option<Hold<RenewReply>>,
    }

    #[derive(Clone)]
    struct FakeTransport {
        state: Arc<StdMutex<FakeTransportState>>,
        events: Arc<StdMutex<Vec<String>>>,
    }

    fn test_identity() -> VerifiedLocalIdentity {
        VerifiedLocalIdentity {
            machine: "studio".into(),
            installation: Uuid::new_v4(),
            profile_generation: 1,
        }
    }

    fn test_installation() -> Uuid {
        Uuid::new_v4()
    }

    fn test_snapshot(generation: u64) -> LocalConnectionSnapshot {
        LocalConnectionSnapshot {
            profile_generation: generation,
            connection_epoch: generation,
            kind: ConnectionKind::Local,
            machine: Some("studio".into()),
        }
    }

    fn default_renew_reply() -> RenewReply {
        RenewReply {
            title: "Notes".into(),
            expires_in_secs: MAX_GRANT_TTL_SECS,
            lease_expires_in_secs: LEASE_EXPIRES_SECS,
            origin: format!("http://{}.pages.orqella.invalid", "a".repeat(48)),
            code: "b".repeat(32),
        }
    }

    fn review_reply_from(identity: &VerifiedLocalIdentity, request: &ReviewRequest) -> ReviewReply {
        ReviewReply {
            review: Uuid::new_v4(),
            action: request.action,
            device: request.device,
            machine: identity.machine.clone(),
            destination: request.destination.clone(),
            resource_name: "Notes".into(),
            permissions: vec!["storage".into()],
            expires_in_secs: MAX_REVIEW_TTL_SECS,
        }
    }

    impl FakeTransport {
        fn new(events: Arc<StdMutex<Vec<String>>>) -> Self {
            let identity = VerifiedLocalIdentity {
                machine: "studio".into(),
                installation: test_installation(),
                profile_generation: 1,
            };
            let default_list =
                list_reply_for(&identity, Uuid::new_v4(), Uuid::new_v4(), "notes", None);
            Self {
                state: Arc::new(StdMutex::new(FakeTransportState {
                    snapshot: test_snapshot(1),
                    identity: Ok(identity),
                    identity_calls: 0,
                    calls: Vec::new(),
                    last_review_action: None,
                    last_review_device: None,
                    last_review_machine: None,
                    last_review_destination: None,
                    last_receipt: None,
                    review_tamper: ReviewTamper::None,
                    review_error: None,
                    review_hold: None,
                    commit_tamper: CommitTamper::None,
                    commit_error: None,
                    commit_hold: None,
                    lose_commit_response: false,
                    delayed_commit_receipt: None,
                    list_reply: default_list,
                    list_error: Some(LocalCallError::Uncertain),
                    list_hold: None,
                    list_tamper: ListTamper::None,
                    revoke_ok: true,
                    revoke_error: None,
                    revoke_lost: false,
                    renew_reply: default_renew_reply(),
                    renew_error: None,
                    renew_tamper: RenewTamper::None,
                    renew_hold: None,
                })),
                events,
            }
        }

        fn identity(&self) -> VerifiedLocalIdentity {
            self.state.lock().unwrap().identity.clone().unwrap()
        }

        fn calls(&self) -> Vec<FakeCall> {
            self.state.lock().unwrap().calls.clone()
        }

        fn call_count(&self, method: &str) -> usize {
            self.calls()
                .iter()
                .filter(|call| call.method == method)
                .count()
        }

        fn last_receipt(&self) -> Option<Receipt> {
            self.state.lock().unwrap().last_receipt
        }

        fn last_action(&self) -> Option<Uuid> {
            self.state.lock().unwrap().last_review_action
        }

        fn last_revoke_receipt(&self) -> Option<Receipt> {
            self.calls()
                .iter()
                .rev()
                .find(|call| call.method == "revoke")
                .and_then(|call| call.receipt)
        }

        fn set_identity(&self, identity: Result<VerifiedLocalIdentity, CoordinatorError>) {
            self.state.lock().unwrap().identity = identity;
        }

        fn set_snapshot(&self, snapshot: LocalConnectionSnapshot) {
            self.state.lock().unwrap().snapshot = snapshot;
        }

        fn publish_delayed_commit(
            &self,
            identity: &VerifiedLocalIdentity,
            device: Uuid,
            module: &str,
        ) -> Receipt {
            let mut state = self.state.lock().unwrap();
            let receipt = state
                .delayed_commit_receipt
                .take()
                .expect("expected delayed server commit receipt");
            state.list_error = None;
            state.revoke_error = None;
            state.revoke_ok = true;
            state.list_reply = list_reply_for_receipt(identity, receipt, device, module, None);
            receipt
        }
    }

    fn list_reply_for(
        identity: &VerifiedLocalIdentity,
        action: Uuid,
        device: Uuid,
        module: &str,
        revoked_at: Option<&str>,
    ) -> ListReply {
        list_reply_for_receipt(
            identity,
            Receipt {
                installation: identity.installation,
                id: Uuid::new_v4(),
                generation: Uuid::new_v4(),
                action,
            },
            device,
            module,
            revoked_at,
        )
    }

    fn list_reply_for_receipt(
        identity: &VerifiedLocalIdentity,
        receipt: Receipt,
        device: Uuid,
        module: &str,
        revoked_at: Option<&str>,
    ) -> ListReply {
        let value = serde_json::json!({
            "approvals": [{
                "receipt": receipt,
                "scope": {
                    "owner": {
                        "principal": vec![1_u8; 32],
                        "device": device,
                        "transport": {"kind": "local"}
                    },
                    "target": {
                        "machine": identity.machine,
                        "transport": {"kind": "local"}
                    },
                    "resource": {
                        "kind": "module",
                        "id": module,
                        "approval": "a".repeat(64)
                    }
                },
                "label": "Notes",
                "created_at": "2026-12-31T00:00:00.000Z",
                "revoked_at": revoked_at
            }]
        });
        let dto: ListReplyDto = serde_json::from_value(value).unwrap();
        ListReply {
            approvals: dto.approvals,
        }
    }

    fn tamper_list(
        reply: ListReply,
        tamper: ListTamper,
        original: &VerifiedLocalIdentity,
    ) -> ListReply {
        let mut reply = reply;
        if let Some(item) = reply.approvals.first_mut() {
            match tamper {
                ListTamper::None => {}
                ListTamper::Device => item.scope.owner.device = Uuid::new_v4(),
                ListTamper::Machine => item.scope.target.machine = "other".into(),
                ListTamper::Module => {
                    item.scope.resource = ListedResourceDto::Module {
                        id: "other".into(),
                        approval: "a".repeat(64),
                    };
                }
                ListTamper::ResourceKind => {
                    item.scope.resource = ListedResourceDto::App {
                        mount: "notes".into(),
                        binding: "a".repeat(64),
                    };
                }
                ListTamper::OwnerTransport => {
                    item.scope.owner.transport = ListedTransportDto::Tailnet {
                        node: "node".into(),
                    };
                }
            }
            let _ = original;
        }
        reply
    }

    impl LocalHubTransport for FakeTransport {
        fn snapshot(&self) -> LocalConnectionSnapshot {
            self.state.lock().unwrap().snapshot.clone()
        }

        fn verify_identity(
            &self,
        ) -> CoordFuture<'_, Result<VerifiedLocalIdentity, CoordinatorError>> {
            let (result, events) = {
                let mut state = self.state.lock().unwrap();
                state.identity_calls += 1;
                let result = state.identity.clone();
                drop(state);
                self.events.lock().unwrap().push("identity".into());
                (result, self.events.clone())
            };
            let _ = events;
            Box::pin(async move { result })
        }

        fn review<'a>(
            &'a self,
            identity: &'a VerifiedLocalIdentity,
            request: &'a ReviewRequest,
        ) -> CoordFuture<'a, Result<ReviewReply, LocalCallError>> {
            let (hold, result) = {
                let mut state = self.state.lock().unwrap();
                state.calls.push(FakeCall {
                    method: "review",
                    cookie: Some("home-cookie".into()),
                    revision: Some("a".repeat(64)),
                    bootstrap: None,
                    credential_present: false,
                    action: Some(request.action),
                    review: None,
                    receipt: None,
                });
                state.last_review_action = Some(request.action);
                state.last_review_device = Some(request.device);
                state.last_review_machine = Some(request.machine.clone());
                state.last_review_destination = Some(request.destination.clone());
                self.events.lock().unwrap().push("review".into());
                let hold = state.review_hold.take();
                let result = if let Some(error) = state.review_error.clone() {
                    Err(error)
                } else {
                    let mut reply = review_reply_from(identity, request);
                    match state.review_tamper {
                        ReviewTamper::None => {}
                        ReviewTamper::Action => reply.action = Uuid::new_v4(),
                        ReviewTamper::Device => reply.device = Uuid::new_v4(),
                        ReviewTamper::Machine => reply.machine = "other".into(),
                        ReviewTamper::Destination => {
                            reply.destination = Destination::Module { id: "other".into() }
                        }
                        ReviewTamper::Expiry => reply.expires_in_secs = 121,
                        ReviewTamper::Resource => {
                            reply.permissions = vec!["bad\npermission".into()]
                        }
                    }
                    Ok(reply)
                };
                (hold, result)
            };
            Box::pin(async move {
                if let Some(hold) = hold {
                    if let Some(entered) = hold.entered {
                        let _ = entered.send(());
                    }
                    if let Some(response) = hold.response {
                        return response.await.unwrap_or(Err(LocalCallError::Uncertain));
                    }
                    return Err(LocalCallError::Uncertain);
                }
                result
            })
        }

        fn commit<'a>(
            &'a self,
            identity: &'a VerifiedLocalIdentity,
            request: &'a CommitRequest,
        ) -> CoordFuture<'a, Result<CommitReply, LocalCallError>> {
            let (hold, result) = {
                let mut state = self.state.lock().unwrap();
                let action_before = state.last_review_action;
                state.calls.push(FakeCall {
                    method: "commit",
                    cookie: Some("home-cookie".into()),
                    revision: Some("a".repeat(64)),
                    bootstrap: None,
                    credential_present: !request.credential.is_empty(),
                    action: action_before,
                    review: Some(request.review),
                    receipt: None,
                });
                self.events.lock().unwrap().push("commit".into());
                let hold = state.commit_hold.take();
                let result = if let Some(error) = state.commit_error.clone() {
                    Err(error)
                } else if let Some(action) = state.last_review_action {
                    let mut receipt = Receipt {
                        installation: identity.installation,
                        id: Uuid::new_v4(),
                        generation: Uuid::new_v4(),
                        action,
                    };
                    match state.commit_tamper {
                        CommitTamper::None => {}
                        CommitTamper::Installation => {
                            receipt.installation = Uuid::new_v4();
                        }
                        CommitTamper::Action => receipt.action = Uuid::new_v4(),
                    }
                    state.last_receipt = Some(receipt);
                    if state.lose_commit_response {
                        // Simulate a server-side commit that survives lost
                        // response/process restart and becomes visible later.
                        state.delayed_commit_receipt = Some(receipt);
                        Err(LocalCallError::Uncertain)
                    } else {
                        Ok(CommitReply { receipt })
                    }
                } else {
                    Err(LocalCallError::InvalidResponse)
                };
                (hold, result)
            };
            Box::pin(async move {
                if let Some(hold) = hold {
                    if let Some(entered) = hold.entered {
                        let _ = entered.send(());
                    }
                    if let Some(response) = hold.response {
                        return response.await.unwrap_or(Err(LocalCallError::Uncertain));
                    }
                    return Err(LocalCallError::Uncertain);
                }
                result
            })
        }

        fn list<'a>(
            &'a self,
            _identity: &'a VerifiedLocalIdentity,
        ) -> CoordFuture<'a, Result<ListReply, LocalCallError>> {
            let (hold, result) = {
                let mut state = self.state.lock().unwrap();
                state.calls.push(FakeCall {
                    method: "list",
                    cookie: Some("home-cookie".into()),
                    revision: Some("a".repeat(64)),
                    bootstrap: None,
                    credential_present: false,
                    action: None,
                    review: None,
                    receipt: None,
                });
                self.events.lock().unwrap().push("list".into());
                let hold = state.list_hold.take();
                let result = if let Some(error) = state.list_error.clone() {
                    Err(error)
                } else if state.list_tamper != ListTamper::None {
                    let original = state.identity.clone().ok();
                    let reply = state.list_reply.clone();
                    if let Some(identity) = original.as_ref() {
                        Ok(tamper_list(reply, state.list_tamper, identity))
                    } else {
                        Ok(reply)
                    }
                } else {
                    Ok(state.list_reply.clone())
                };
                (hold, result)
            };
            Box::pin(async move {
                if let Some(hold) = hold {
                    if let Some(entered) = hold.entered {
                        let _ = entered.send(());
                    }
                    if let Some(response) = hold.response {
                        return response.await.unwrap_or(Err(LocalCallError::Uncertain));
                    }
                    return Err(LocalCallError::Uncertain);
                }
                result
            })
        }

        fn revoke<'a>(
            &'a self,
            identity: &'a VerifiedLocalIdentity,
            receipt: Receipt,
        ) -> CoordFuture<'a, Result<RevokeReply, LocalCallError>> {
            let result = {
                let mut state = self.state.lock().unwrap();
                state.calls.push(FakeCall {
                    method: "revoke",
                    cookie: Some("home-cookie".into()),
                    revision: Some("a".repeat(64)),
                    bootstrap: None,
                    credential_present: false,
                    action: Some(receipt.action),
                    review: None,
                    receipt: Some(receipt),
                });
                self.events.lock().unwrap().push("revoke".into());
                let _ = identity;
                if state.revoke_lost {
                    state.revoke_lost = false;
                    for approval in &mut state.list_reply.approvals {
                        if approval.receipt == receipt {
                            approval.revoked_at = Some("2026-12-31T00:00:00.000Z".into());
                        }
                    }
                    Err(LocalCallError::Uncertain)
                } else if let Some(error) = state.revoke_error.clone() {
                    Err(error)
                } else {
                    Ok(RevokeReply {
                        ok: state.revoke_ok,
                    })
                }
            };
            Box::pin(async move { result })
        }

        fn renew<'a>(
            &'a self,
            _identity: &'a VerifiedLocalIdentity,
            request: &'a RenewRequest,
        ) -> CoordFuture<'a, Result<RenewReply, LocalCallError>> {
            let (hold, result) = {
                let mut state = self.state.lock().unwrap();
                state.calls.push(FakeCall {
                    method: "renew",
                    // The renewal boundary has no Home cookie container.
                    cookie: None,
                    revision: None,
                    bootstrap: Some("bootstrap-token".into()),
                    credential_present: !request.credential.is_empty(),
                    action: Some(request.receipt.action),
                    review: None,
                    receipt: Some(request.receipt),
                });
                self.events.lock().unwrap().push("renew".into());
                let hold = state.renew_hold.take();
                let result = if let Some(error) = state.renew_error.clone() {
                    Err(error)
                } else {
                    let mut reply = state.renew_reply.clone();
                    match state.renew_tamper {
                        RenewTamper::None => {}
                        RenewTamper::Origin => {
                            reply.origin = "http://evil.example/pages.orqella.invalid".into()
                        }
                        RenewTamper::Code => reply.code = "z".repeat(32),
                        RenewTamper::Lease => reply.lease_expires_in_secs = 299,
                        RenewTamper::Expiry => reply.expires_in_secs = 31,
                        RenewTamper::Title => reply.title = "bad\ntitle".into(),
                    }
                    Ok(reply)
                };
                (hold, result)
            };
            Box::pin(async move {
                if let Some(hold) = hold {
                    if let Some(entered) = hold.entered {
                        let _ = entered.send(());
                    }
                    if let Some(response) = hold.response {
                        return response.await.unwrap_or(Err(LocalCallError::Uncertain));
                    }
                    return Err(LocalCallError::Uncertain);
                }
                result
            })
        }
    }

    struct Fixture {
        events: Arc<StdMutex<Vec<String>>>,
        persistence: FakePersistence,
        vault: FakeVault,
        transport: FakeTransport,
        coordinator: Arc<ApprovalCoordinator<FakePersistence, FakeVault, FakeTransport>>,
    }

    impl Fixture {
        fn new() -> Self {
            let events = Arc::new(StdMutex::new(Vec::new()));
            let persistence = FakePersistence::new();
            let vault = FakeVault::new(events.clone());
            let transport = FakeTransport::new(events.clone());
            let coordinator = Arc::new(
                ApprovalCoordinator::open_with(
                    persistence.clone(),
                    vault.clone(),
                    transport.clone(),
                )
                .unwrap(),
            );
            Self {
                events,
                persistence,
                vault,
                transport,
                coordinator,
            }
        }

        fn describe_via_store(&self, action: Uuid) -> ApprovalState {
            self.coordinator
                .state
                .lock()
                .unwrap()
                .store
                .describe(action)
                .unwrap()
                .unwrap()
                .state
        }

        fn restart(&mut self) {
            self.coordinator = Arc::new(
                ApprovalCoordinator::open_with(
                    self.persistence.clone(),
                    self.vault.clone(),
                    self.transport.clone(),
                )
                .unwrap(),
            );
        }

        async fn remember(&self, module: &str) -> (Uuid, Receipt) {
            let offer = self
                .coordinator
                .review_module(module.into(), "Notes".into())
                .await
                .unwrap();
            let outcome = self.coordinator.confirm_review(offer.action).await.unwrap();
            assert_eq!(
                outcome,
                CommitOutcome::Remembered {
                    action: offer.action
                }
            );
            let receipt = self.transport.last_receipt().unwrap();
            (offer.action, receipt)
        }
    }

    fn fixture_with_clock(clock: Arc<StdMutex<Instant>>) -> Fixture {
        let events = Arc::new(StdMutex::new(Vec::new()));
        let persistence = FakePersistence::new();
        let vault = FakeVault::new(events.clone());
        let transport = FakeTransport::new(events.clone());
        let clock_handle = clock.clone();
        let coordinator = Arc::new(
            ApprovalCoordinator::open_with_clock(
                persistence.clone(),
                vault.clone(),
                transport.clone(),
                move || *clock_handle.lock().unwrap(),
            )
            .unwrap(),
        );
        Fixture {
            events,
            persistence,
            vault,
            transport,
            coordinator,
        }
    }

    /// Clearly labelled test fake for the future native checkpoint bridge. It
    /// constructs a completion only inside `CheckpointPurge::fence_and_purge`.
    #[derive(Default)]
    struct FakeBridgePurge {
        calls: Vec<ForgetToken>,
    }

    impl CheckpointPurge for FakeBridgePurge {
        fn fence_and_purge(&mut self, token: &ForgetToken) -> Result<PurgeCompletion, PurgeError> {
            self.calls.push(token.clone());
            Ok(PurgeCompletion::fake_bridge(token))
        }
    }

    #[tokio::test]
    async fn local_review_commit_and_renew_are_explicit_and_cookie_independent() {
        let fixture = Fixture::new();
        let offer = fixture
            .coordinator
            .review_module("notes".into(), "Notes".into())
            .await
            .unwrap();
        assert_eq!(offer.module_id, "notes");
        assert_eq!(offer.resource_name, "Notes");
        assert_eq!(offer.permissions, vec!["storage".to_string()]);
        assert_eq!(fixture.transport.call_count("commit"), 0);
        assert!(matches!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .store
                .describe(offer.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Unconfirmed(_)
        ));
        let events = fixture.events.lock().unwrap().clone();
        let identity_at = events.iter().position(|event| event == "identity").unwrap();
        let store_at = events
            .iter()
            .position(|event| event == "vault-store")
            .unwrap();
        assert!(identity_at < store_at);

        let outcome = fixture
            .coordinator
            .confirm_review(offer.action)
            .await
            .unwrap();
        assert_eq!(
            outcome,
            CommitOutcome::Remembered {
                action: offer.action
            }
        );
        assert_eq!(fixture.transport.call_count("commit"), 1);
        let remember_events = fixture.events.lock().unwrap().clone();
        let identity_at = remember_events.len()
            - 1
            - remember_events
                .iter()
                .rev()
                .position(|event| event == "identity")
                .unwrap();
        let load_at = remember_events
            .iter()
            .rposition(|event| event == "vault-load")
            .unwrap();
        assert!(identity_at < load_at);

        let intent = WindowIntentId::from_uuid(Uuid::new_v4());
        let grant = fixture
            .coordinator
            .request_renewal(offer.action, intent)
            .await
            .unwrap();
        assert_eq!(grant.action(), offer.action);
        assert_eq!(grant.hub().machine, "studio");
        assert_eq!(
            grant.destination(),
            &Destination::Module { id: "notes".into() }
        );
        assert_eq!(grant.window_intent(), intent);
        assert_eq!(grant.connection_generation(), 1);
        assert_eq!(
            grant.origin(),
            format!("http://{}.pages.orqella.invalid", "a".repeat(48))
        );
        assert_eq!(grant.title(), "Notes");
        assert!(grant.is_valid());
        assert!(grant.remaining() <= Duration::from_secs(MAX_GRANT_TTL_SECS));
        let debug = format!("{grant:?}");
        assert!(!debug.contains(&"b".repeat(32)));
        assert!(debug.contains("[redacted]"));
        let wrong_window = WindowIntentId::new();
        assert_eq!(
            fixture
                .coordinator
                .consume_renewal_grant(&grant, wrong_window)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantWindowMismatch)
        );
        let redemption = fixture
            .coordinator
            .consume_renewal_grant(&grant, intent)
            .await
            .unwrap();
        assert_eq!(redemption.action(), offer.action);
        assert_eq!(redemption.window_intent(), intent);
        assert_eq!(redemption.origin(), grant.origin());
        assert_eq!(redemption.native_redemption_code(), "b".repeat(32));
        assert!(!format!("{redemption:?}").contains(&"b".repeat(32)));
        assert_eq!(
            fixture
                .coordinator
                .consume_renewal_grant(&grant, intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantConsumed)
        );
        let calls = fixture.transport.calls();
        let home_calls: Vec<_> = calls
            .iter()
            .filter(|call| matches!(call.method, "review" | "commit" | "list" | "revoke"))
            .collect();
        assert!(!home_calls.is_empty());
        assert!(
            home_calls
                .iter()
                .all(|call| call.cookie.as_deref() == Some("home-cookie"))
        );
        let renew = calls.iter().find(|call| call.method == "renew").unwrap();
        assert_eq!(renew.cookie, None);
        assert_eq!(renew.bootstrap.as_deref(), Some("bootstrap-token"));
        assert!(renew.credential_present);
        assert!(renew.receipt.is_some());
    }

    #[tokio::test]
    async fn identity_mismatch_precedes_keychain_reads_and_remote_is_unavailable() {
        let fixture = Fixture::new();
        let (action, _receipt) = fixture.remember("notes").await;
        let mut wrong = fixture.transport.identity();
        wrong.machine = "other".into();
        fixture.transport.set_identity(Ok(wrong.clone()));
        let loads = fixture.vault.loads();
        let renew_calls = fixture.transport.call_count("renew");
        assert_eq!(
            fixture
                .coordinator
                .request_renewal(action, WindowIntentId::new())
                .await
                .map(|_| ()),
            Err(CoordinatorError::IdentityMismatch)
        );
        assert_eq!(fixture.vault.loads(), loads);
        assert_eq!(fixture.transport.call_count("renew"), renew_calls);
        assert!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .store
                .describe(action)
                .unwrap()
                .is_some()
        );

        // Review identity mismatch does not create a local intent or touch the keychain.
        let stores = fixture.vault.stores();
        let review_calls = fixture.transport.call_count("review");
        assert_eq!(
            fixture
                .coordinator
                .review_module("other".into(), "Other".into())
                .await
                .map(|_| ()),
            Err(CoordinatorError::IdentityMismatch)
        );
        assert_eq!(fixture.vault.stores(), stores);
        assert_eq!(fixture.transport.call_count("review"), review_calls);

        // Pending review confirmation fails before reading the credential.
        fixture
            .transport
            .set_identity(Ok(fixture.transport.identity()));
        // Rebuild a valid identity matching snapshot.
        let good = VerifiedLocalIdentity {
            machine: "studio".into(),
            installation: fixture.transport.identity().installation,
            profile_generation: 1,
        };
        fixture.transport.set_identity(Ok(good.clone()));
        let offer = fixture
            .coordinator
            .review_module("notes".into(), "Notes".into())
            .await
            .unwrap();
        fixture
            .transport
            .set_identity(Err(CoordinatorError::LocalUnavailable));
        let loads = fixture.vault.loads();
        let commits = fixture.transport.call_count("commit");
        assert_eq!(
            fixture.coordinator.confirm_review(offer.action).await,
            Err(CoordinatorError::LocalUnavailable)
        );
        assert_eq!(fixture.vault.loads(), loads);
        assert_eq!(fixture.transport.call_count("commit"), commits);

        // Unsupported remote snapshot is rejected before identity/network/keychain.
        fixture.transport.set_identity(Ok(good));
        fixture.transport.set_snapshot(LocalConnectionSnapshot {
            profile_generation: 1,
            connection_epoch: 2,
            kind: ConnectionKind::UnsupportedRemote,
            machine: Some("studio".into()),
        });
        let identity_calls = fixture.transport.state.lock().unwrap().identity_calls;
        let loads = fixture.vault.loads();
        assert_eq!(
            fixture
                .coordinator
                .request_renewal(action, WindowIntentId::new())
                .await
                .map(|_| ()),
            Err(CoordinatorError::UnsupportedRemote)
        );
        assert_eq!(
            fixture.transport.state.lock().unwrap().identity_calls,
            identity_calls
        );
        assert_eq!(fixture.vault.loads(), loads);
        assert_eq!(
            fixture
                .coordinator
                .review_module("notes".into(), "Notes".into())
                .await
                .map(|_| ()),
            Err(CoordinatorError::UnsupportedRemote)
        );
        assert_eq!(
            fixture
                .coordinator
                .reconcile_approval(action)
                .await
                .map(|_| ()),
            Err(CoordinatorError::UnsupportedRemote)
        );
        assert_eq!(
            fixture.coordinator.revoke_server(action).await,
            Err(CoordinatorError::UnsupportedRemote)
        );
        assert_eq!(fixture.vault.loads(), loads);
        assert!(matches!(
            fixture.coordinator.forget(action).unwrap(),
            ForgetBegin::PurgePending(_)
        ));
    }

    #[tokio::test]
    async fn held_review_response_is_discarded_after_local_forget() {
        let fixture = Fixture::new();
        let (entered_tx, entered_rx) = oneshot::channel();
        let (response_tx, response_rx) = oneshot::channel();
        fixture.transport.state.lock().unwrap().review_hold = Some(Hold {
            entered: Some(entered_tx),
            response: Some(response_rx),
        });
        let coordinator = fixture.coordinator.clone();
        let identity = fixture.transport.identity();
        let review = tokio::spawn(async move {
            coordinator
                .review_module("notes".into(), "Notes".into())
                .await
        });
        entered_rx.await.unwrap();
        let action = fixture.transport.last_action().unwrap();
        let device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        assert_eq!(
            fixture.coordinator.forget(action).unwrap(),
            ForgetBegin::LegacyNoCheckpointFinalized
        );
        assert!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .pending_reviews
                .is_empty()
        );
        let reply = ReviewReply {
            review: Uuid::new_v4(),
            action,
            device,
            machine: identity.machine,
            destination: Destination::Module { id: "notes".into() },
            resource_name: "Notes".into(),
            permissions: vec!["storage".into()],
            expires_in_secs: MAX_REVIEW_TTL_SECS,
        };
        let _ = response_tx.send(Ok(reply));
        assert!(matches!(
            review.await.unwrap(),
            Err(CoordinatorError::Store(
                ApprovalError::Forgotten | ApprovalError::Stale
            ))
        ));
        assert!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .store
                .list()
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn canceled_review_future_retires_unconfirmed_local_record() {
        let fixture = Fixture::new();
        let (entered_tx, entered_rx) = oneshot::channel();
        let (_response_tx, response_rx) = oneshot::channel();
        fixture.transport.state.lock().unwrap().review_hold = Some(Hold {
            entered: Some(entered_tx),
            response: Some(response_rx),
        });
        let coordinator = fixture.coordinator.clone();
        let review = tokio::spawn(async move {
            coordinator
                .review_module("notes".into(), "Notes".into())
                .await
        });
        entered_rx.await.unwrap();
        let action = fixture.transport.last_action().unwrap();
        review.abort();
        assert!(review.await.unwrap_err().is_cancelled());
        assert!(fixture.coordinator.approval_summaries().unwrap().is_empty());
        assert!(matches!(
            fixture.describe_via_store(action),
            ApprovalState::ForgottenLocalOnly
        ));
        assert!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .pending_reviews
                .is_empty()
        );
    }

    #[tokio::test]
    async fn discard_unconfirmed_review_preserves_newer_review_and_d012_uncertainty() {
        let fixture = Fixture::new();
        let first = fixture
            .coordinator
            .review_module("notes".into(), "Notes".into())
            .await
            .unwrap();
        let second = fixture
            .coordinator
            .review_module("other".into(), "Other".into())
            .await
            .unwrap();
        assert_ne!(first.action, second.action);
        assert!(fixture.coordinator.discard_unconfirmed_review(first.action));
        assert!(matches!(
            fixture.describe_via_store(first.action),
            ApprovalState::ForgottenLocalOnly
        ));
        assert!(matches!(
            fixture.describe_via_store(second.action),
            ApprovalState::Unconfirmed(_)
        ));
        assert!(matches!(
            fixture
                .coordinator
                .confirm_review(second.action)
                .await
                .unwrap(),
            CommitOutcome::Remembered { action } if action == second.action
        ));
        assert!(
            !fixture
                .coordinator
                .discard_unconfirmed_review(second.action)
        );
        assert!(matches!(
            fixture.describe_via_store(second.action),
            ApprovalState::Remembered { .. }
        ));

        let uncertain = fixture
            .coordinator
            .review_module("third".into(), "Third".into())
            .await
            .unwrap();
        fixture.transport.state.lock().unwrap().lose_commit_response = true;
        assert!(matches!(
            fixture
                .coordinator
                .confirm_review(uncertain.action)
                .await
                .unwrap(),
            CommitOutcome::Uncertain { action } if action == uncertain.action
        ));
        assert!(
            !fixture
                .coordinator
                .discard_unconfirmed_review(uncertain.action)
        );
        assert!(matches!(
            fixture.describe_via_store(uncertain.action),
            ApprovalState::UnconfirmedCommitAttempted(_)
        ));
    }

    #[tokio::test]
    async fn held_renewal_response_is_discarded_after_local_forget() {
        let fixture = Fixture::new();
        let (action_a, _) = fixture.remember("notes").await;
        let (action_b, _) = fixture.remember("other").await;
        let (entered_tx, entered_rx) = oneshot::channel();
        let (response_tx, response_rx) = oneshot::channel();
        fixture.transport.state.lock().unwrap().renew_hold = Some(Hold {
            entered: Some(entered_tx),
            response: Some(response_rx),
        });
        let coordinator = fixture.coordinator.clone();
        let identity = fixture.transport.identity();
        let renew = tokio::spawn(async move {
            coordinator
                .request_renewal(action_a, WindowIntentId::new())
                .await
        });
        entered_rx.await.unwrap();
        let forgot = fixture.coordinator.forget(action_a).unwrap();
        let token = match forgot {
            ForgetBegin::PurgePending(token) => token,
            other => panic!("expected pending purge token, got {other:?}"),
        };
        assert_eq!(token.action(), action_a);
        let pending = fixture
            .coordinator
            .state
            .lock()
            .unwrap()
            .store
            .describe(action_a)
            .unwrap()
            .unwrap();
        match pending.state {
            ApprovalState::ForgetPending {
                receipt: Some(_),
                purge_scope: Some(scope),
                ..
            } => assert_eq!(scope, *token.scope()),
            other => panic!("expected retained pending scope, got {other:?}"),
        }
        // Valid-looking late response must be discarded because the operation
        // was retired by Forget while the network wait was outstanding.
        let response = Ok(default_renew_reply());
        let _ = response_tx.send(response);
        let result = renew.await.unwrap();
        assert!(matches!(
            result,
            Err(CoordinatorError::Store(
                ApprovalError::Forgotten | ApprovalError::Stale
            ))
        ));
        // Sibling approval is unaffected and can still renew after Forget.
        let mut renew_reply = default_renew_reply();
        renew_reply.title = "Other".into();
        fixture.transport.state.lock().unwrap().renew_reply = renew_reply;
        let grant = fixture
            .coordinator
            .request_renewal(action_b, WindowIntentId::new())
            .await
            .unwrap();
        assert_eq!(grant.action(), action_b);
        let _ = identity;
    }

    #[tokio::test]
    async fn held_review_and_renew_after_profile_switch_are_discarded() {
        let fixture = Fixture::new();
        let (entered_tx, entered_rx) = oneshot::channel();
        let (response_tx, response_rx) = oneshot::channel();
        fixture.transport.state.lock().unwrap().review_hold = Some(Hold {
            entered: Some(entered_tx),
            response: Some(response_rx),
        });
        let coordinator = fixture.coordinator.clone();
        let identity = fixture.transport.identity();
        let review = tokio::spawn(async move {
            coordinator
                .review_module("notes".into(), "Notes".into())
                .await
        });
        entered_rx.await.unwrap();
        let action = fixture.transport.last_action().unwrap();
        fixture.transport.set_snapshot(test_snapshot(2));
        let reply = ReviewReply {
            review: Uuid::new_v4(),
            action,
            device: fixture
                .transport
                .state
                .lock()
                .unwrap()
                .last_review_device
                .unwrap(),
            machine: identity.machine.clone(),
            destination: Destination::Module { id: "notes".into() },
            resource_name: "Notes".into(),
            permissions: vec!["storage".into()],
            expires_in_secs: MAX_REVIEW_TTL_SECS,
        };
        let _ = response_tx.send(Ok(reply));
        assert_eq!(
            review.await.unwrap().map(|_| ()),
            Err(CoordinatorError::ConnectionChanged)
        );
        assert!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .store
                .list()
                .unwrap()
                .is_empty()
        );
        assert!(fixture.coordinator.confirm_review(action).await.is_err());
        assert!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .pending_reviews
                .is_empty()
        );

        // Restore generation and create a remembered approval, then hold renew
        // across another profile generation change.
        fixture.transport.set_snapshot(test_snapshot(1));
        let (action, _) = fixture.remember("notes").await;
        let (entered_tx, entered_rx) = oneshot::channel();
        let (response_tx, response_rx) = oneshot::channel();
        fixture.transport.state.lock().unwrap().renew_hold = Some(Hold {
            entered: Some(entered_tx),
            response: Some(response_rx),
        });
        let coordinator = fixture.coordinator.clone();
        let renew = tokio::spawn(async move {
            coordinator
                .request_renewal(action, WindowIntentId::new())
                .await
        });
        entered_rx.await.unwrap();
        fixture.transport.set_snapshot(test_snapshot(2));
        let _ = response_tx.send(Ok(default_renew_reply()));
        assert_eq!(
            renew.await.unwrap().map(|_| ()),
            Err(CoordinatorError::ConnectionChanged)
        );
        assert!(matches!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .store
                .describe(action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Remembered { .. }
        ));
    }

    #[tokio::test]
    async fn uncertain_commit_reconciles_without_replay_and_transient_list_does_not_revoke() {
        let fixture = Fixture::new();
        let offer = fixture
            .coordinator
            .review_module("notes".into(), "Notes".into())
            .await
            .unwrap();
        fixture.transport.state.lock().unwrap().commit_error = Some(LocalCallError::Uncertain);
        assert_eq!(
            fixture.coordinator.confirm_review(offer.action).await,
            Ok(CommitOutcome::Uncertain {
                action: offer.action
            })
        );
        assert_eq!(fixture.transport.call_count("commit"), 1);
        assert_eq!(
            fixture.coordinator.confirm_review(offer.action).await,
            Err(CoordinatorError::ReviewAlreadyCommitted)
        );
        assert_eq!(fixture.transport.call_count("commit"), 1);
        let identity = fixture.transport.identity();
        let device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        let receipt = Receipt {
            installation: identity.installation,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            action: offer.action,
        };
        fixture.transport.state.lock().unwrap().list_error = None;
        fixture.transport.state.lock().unwrap().list_reply =
            list_reply_for_receipt(&identity, receipt, device, "notes", None);
        assert_eq!(
            fixture.coordinator.reconcile_approval(offer.action).await,
            Ok(CoordinatorReconcile::Remembered)
        );
        assert_eq!(fixture.transport.call_count("commit"), 1);
        assert!(matches!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .store
                .describe(offer.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Remembered { .. }
        ));

        // A transient list failure must not be interpreted as revocation.
        fixture.transport.state.lock().unwrap().commit_error = None;
        let (other_action, other_receipt) = fixture.remember("other").await;
        let other_device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        fixture.transport.state.lock().unwrap().list_error = Some(LocalCallError::Uncertain);
        assert_eq!(
            fixture.coordinator.reconcile_approval(other_action).await,
            Err(CoordinatorError::LocalUnavailable)
        );
        assert!(matches!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .store
                .describe(other_action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Remembered { .. }
        ));
        fixture.transport.state.lock().unwrap().list_error = None;
        fixture.transport.state.lock().unwrap().list_reply = list_reply_for_receipt(
            &identity,
            other_receipt,
            other_device,
            "other",
            Some("2026-12-31T00:00:00.000Z"),
        );
        let reconciled = fixture
            .coordinator
            .reconcile_approval(other_action)
            .await
            .unwrap();
        let token = match reconciled {
            CoordinatorReconcile::Revoked(ForgetBegin::PurgePending(token)) => token,
            other => panic!("expected observed revocation pending token, got {other:?}"),
        };
        assert_eq!(token.action(), other_action);
        // Observed revocation only begins local Forget; no bridge completion is faked.
        assert!(matches!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .store
                .describe(other_action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::ForgetPending {
                receipt: Some(_),
                purge_scope: Some(_),
                ..
            }
        ));
    }

    #[tokio::test]
    async fn local_forget_and_explicit_server_revoke_remain_distinct() {
        let fixture = Fixture::new();
        let (forget_action, _) = fixture.remember("notes").await;
        let (revoke_action, revoke_receipt) = fixture.remember("other").await;
        let calls_before = fixture.transport.calls().len();
        let token = match fixture.coordinator.forget(forget_action).unwrap() {
            ForgetBegin::PurgePending(token) => token,
            other => panic!("expected pending purge token, got {other:?}"),
        };
        assert_eq!(token.action(), forget_action);
        let after_forget = fixture.transport.calls();
        assert!(
            after_forget[calls_before..]
                .iter()
                .all(|call| call.method != "revoke")
        );
        fixture
            .coordinator
            .revoke_server(revoke_action)
            .await
            .unwrap();
        let calls = fixture.transport.calls();
        let revoke = calls
            .iter()
            .rev()
            .find(|call| call.method == "revoke")
            .unwrap();
        assert_eq!(revoke.receipt, Some(revoke_receipt));
        assert_eq!(revoke.cookie.as_deref(), Some("home-cookie"));
        // Explicit server revoke does not locally forget/purge by itself.
        assert!(matches!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .store
                .describe(revoke_action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Remembered { .. }
        ));
        // Observing revoked_at through reconciliation drives local pending Forget.
        fixture.transport.state.lock().unwrap().list_error = None;
        let stored_device = fixture.coordinator.state.lock().unwrap().store.device();
        fixture.transport.state.lock().unwrap().list_reply = list_reply_for_receipt(
            &fixture.transport.identity(),
            revoke_receipt,
            stored_device,
            "other",
            Some("2026-12-31T00:00:00.000Z"),
        );
        assert!(matches!(
            fixture
                .coordinator
                .reconcile_approval(revoke_action)
                .await
                .unwrap(),
            CoordinatorReconcile::Revoked(ForgetBegin::PurgePending(_))
        ));
        assert!(matches!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .store
                .describe(revoke_action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::ForgetPending { .. }
        ));
    }

    #[tokio::test]
    async fn malformed_and_mismatched_review_commit_renew_and_list_responses_fail_closed() {
        for tamper in [
            ReviewTamper::Action,
            ReviewTamper::Device,
            ReviewTamper::Machine,
            ReviewTamper::Destination,
            ReviewTamper::Expiry,
            ReviewTamper::Resource,
        ] {
            let fixture = Fixture::new();
            fixture.transport.state.lock().unwrap().review_tamper = tamper;
            assert_eq!(
                fixture
                    .coordinator
                    .review_module("notes".into(), "Notes".into())
                    .await
                    .map(|_| ()),
                Err(CoordinatorError::InvalidResponse)
            );
            assert!(
                fixture
                    .coordinator
                    .state
                    .lock()
                    .unwrap()
                    .store
                    .list()
                    .unwrap()
                    .is_empty()
            );
            assert!(fixture.vault.state.lock().unwrap().entries.is_empty());
        }

        for tamper in [CommitTamper::Installation, CommitTamper::Action] {
            let fixture = Fixture::new();
            let offer = fixture
                .coordinator
                .review_module("notes".into(), "Notes".into())
                .await
                .unwrap();
            fixture.transport.state.lock().unwrap().commit_tamper = tamper;
            assert!(matches!(
                fixture.coordinator.confirm_review(offer.action).await,
                Err(CoordinatorError::Store(ApprovalError::Changed))
            ));
            assert!(matches!(
                fixture
                    .coordinator
                    .state
                    .lock()
                    .unwrap()
                    .store
                    .describe(offer.action)
                    .unwrap()
                    .unwrap()
                    .state,
                ApprovalState::UnconfirmedCommitAttempted(_)
            ));
            // Commit was attempted; no automatic replay.
            assert_eq!(fixture.transport.call_count("commit"), 1);
        }

        for tamper in [
            RenewTamper::Origin,
            RenewTamper::Code,
            RenewTamper::Lease,
            RenewTamper::Expiry,
            RenewTamper::Title,
        ] {
            let fixture = Fixture::new();
            let (action, _) = fixture.remember("notes").await;
            fixture.transport.state.lock().unwrap().renew_tamper = tamper;
            assert_eq!(
                fixture
                    .coordinator
                    .request_renewal(action, WindowIntentId::new())
                    .await
                    .map(|_| ()),
                Err(CoordinatorError::InvalidResponse)
            );
            assert!(matches!(
                fixture
                    .coordinator
                    .state
                    .lock()
                    .unwrap()
                    .store
                    .describe(action)
                    .unwrap()
                    .unwrap()
                    .state,
                ApprovalState::Remembered { .. }
            ));
        }

        for tamper in [
            ListTamper::Device,
            ListTamper::Machine,
            ListTamper::Module,
            ListTamper::ResourceKind,
            ListTamper::OwnerTransport,
        ] {
            let fixture = Fixture::new();
            let (action, receipt) = fixture.remember("notes").await;
            let identity = fixture.transport.identity();
            let device = fixture.coordinator.state.lock().unwrap().store.device();
            fixture.transport.state.lock().unwrap().list_error = None;
            fixture.transport.state.lock().unwrap().list_reply =
                list_reply_for_receipt(&identity, receipt, device, "notes", None);
            fixture.transport.state.lock().unwrap().list_tamper = tamper;
            assert_eq!(
                fixture.coordinator.reconcile_approval(action).await,
                Err(CoordinatorError::Changed)
            );
            assert!(matches!(
                fixture
                    .coordinator
                    .state
                    .lock()
                    .unwrap()
                    .store
                    .describe(action)
                    .unwrap()
                    .unwrap()
                    .state,
                ApprovalState::Remembered { .. }
            ));
        }
    }

    pub(crate) struct StaticProbe {
        snapshot: Arc<StdMutex<LocalConnectionSnapshot>>,
        identity: VerifiedLocalIdentity,
    }

    impl LocalConnectionProbe for StaticProbe {
        fn snapshot(&self) -> LocalConnectionSnapshot {
            self.snapshot.lock().unwrap().clone()
        }

        fn verify_identity(
            &self,
        ) -> CoordFuture<'_, Result<VerifiedLocalIdentity, CoordinatorError>> {
            let identity = self.identity.clone();
            Box::pin(async move { Ok(identity) })
        }
    }

    #[derive(Clone)]
    pub(crate) struct ServerCall {
        pub(crate) path: String,
        pub(crate) cookie: Option<String>,
        pub(crate) bootstrap: Option<String>,
        pub(crate) revision: Option<String>,
        pub(crate) page_host: Option<String>,
    }

    struct ListHold {
        cookie: String,
        entered: Option<oneshot::Sender<()>>,
        release: Option<oneshot::Receiver<()>>,
    }

    struct Gate {
        entered: Option<oneshot::Sender<()>>,
        release: Option<oneshot::Receiver<()>>,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum RedemptionFault {
        #[default]
        None,
        MissingCookie,
        MalformedCookie,
        MultipleCookie,
        BadLocation,
        MissingLocation,
        MultipleLocation,
        Redirect302,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum ScopedProofFault {
        #[default]
        None,
        WrongScope,
        WrongModuleScope,
        RevisionChanges,
        MalformedOwner,
        OwnerMismatch,
        MalformedBinding,
        InfoMachineMismatch,
        ModuleMissing,
        ModuleDisabled,
        ModuleEmptyInstance,
        ModuleDuplicate,
    }

    struct ServerState {
        calls: Vec<ServerCall>,
        reviews: HashMap<Uuid, serde_json::Value>,
        approvals: Vec<serde_json::Value>,
        installation: Uuid,
        active_cookie: String,
        active_revision: String,
        bootstrap_count: usize,
        max_age_secs: u64,
        policy_deny: bool,
        redirect_review: bool,
        oversized_list: bool,
        redirect_hit: usize,
        hold_list: Option<ListHold>,
        commit_gate: Option<Gate>,
        revoke_gate: Option<Gate>,
        page_host: String,
        page_cookie: String,
        page_revision: String,
        page_owner: String,
        page_binding: String,
        page_instance: Uuid,
        page_grants: BTreeMap<String, Uuid>,
        renew_code: String,
        redemption_fault: RedemptionFault,
        redemption_gate: Option<Gate>,
        info_gate: Option<Gate>,
        scoped_proof_fault: ScopedProofFault,
        scoped_session_calls: usize,
        renew_receipt: Option<Receipt>,
    }

    fn new_server_state(installation: Uuid) -> ServerState {
        ServerState {
            calls: Vec::new(),
            reviews: HashMap::new(),
            approvals: Vec::new(),
            installation,
            active_cookie: "orqella_session=home-cookie".into(),
            active_revision: "a".repeat(64),
            bootstrap_count: 0,
            max_age_secs: 86_400,
            policy_deny: false,
            redirect_review: false,
            oversized_list: false,
            redirect_hit: 0,
            hold_list: None,
            commit_gate: None,
            revoke_gate: None,
            page_host: format!("{}.pages.orqella.invalid", "a".repeat(48)),
            page_cookie: "c".repeat(32),
            page_revision: "d".repeat(64),
            page_owner: "e".repeat(64),
            page_binding: "f".repeat(64),
            page_instance: Uuid::new_v4(),
            page_grants: BTreeMap::from([("storage".to_owned(), Uuid::new_v4())]),
            renew_code: "b".repeat(32),
            redemption_fault: RedemptionFault::None,
            redemption_gate: None,
            info_gate: None,
            scoped_proof_fault: ScopedProofFault::None,
            scoped_session_calls: 0,
            renew_receipt: None,
        }
    }

    fn server_headers(
        headers: &HeaderMap,
    ) -> (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) {
        (
            headers
                .get("cookie")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            headers
                .get("x-orqella-bootstrap")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            headers
                .get("x-orqella-session-revision")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            headers
                .get("x-orqella-page-host")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
        )
    }

    fn record_server_call(state: &Arc<StdMutex<ServerState>>, path: &str, headers: &HeaderMap) {
        let (cookie, bootstrap, revision, page_host) = server_headers(headers);
        state.lock().unwrap().calls.push(ServerCall {
            path: path.to_owned(),
            cookie,
            bootstrap,
            revision,
            page_host,
        });
    }

    fn scoped_headers_valid(
        state: &ServerState,
        headers: &HeaderMap,
        require_revision: bool,
    ) -> bool {
        let expected_cookie = format!("orqella_app_access={}", state.page_cookie);
        headers.get("x-orqella").and_then(|v| v.to_str().ok()) == Some("1")
            && headers
                .get("x-orqella-page-host")
                .and_then(|v| v.to_str().ok())
                == Some(state.page_host.as_str())
            && headers.get("cookie").and_then(|v| v.to_str().ok()) == Some(expected_cookie.as_str())
            && !headers.contains_key("x-orqella-bootstrap")
            && !headers.contains_key("authorization")
            && (!require_revision
                || headers
                    .get("x-orqella-session-revision")
                    .and_then(|v| v.to_str().ok())
                    == Some(state.page_revision.as_str()))
    }

    fn scoped_approval(state: &ServerState) -> Option<&serde_json::Value> {
        state
            .renew_receipt
            .and_then(|receipt| {
                state.approvals.iter().find(|approval| {
                    serde_json::from_value::<Receipt>(approval["receipt"].clone()).ok()
                        == Some(receipt)
                })
            })
            .or_else(|| state.approvals.last())
    }

    fn scoped_module_id(state: &ServerState) -> String {
        scoped_approval(state)
            .and_then(|approval| approval["scope"]["resource"]["id"].as_str())
            .unwrap_or("notes")
            .to_owned()
    }

    fn scoped_purge_scope(state: &ServerState) -> serde_json::Value {
        let approval = scoped_approval(state).expect("approval");
        let receipt: Receipt =
            serde_json::from_value(approval["receipt"].clone()).expect("receipt");
        let device = approval["scope"]["owner"]["device"]
            .as_str()
            .expect("device");
        let module = approval["scope"]["resource"]["id"]
            .as_str()
            .expect("module");
        serde_json::json!({
            "version": 1,
            "installation": receipt.installation,
            "approval": receipt.id,
            "generation": receipt.generation,
            "device": device,
            "destination": {"kind": "module", "id": module}
        })
    }

    fn json_response(value: serde_json::Value, cookie: Option<&str>) -> Response {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        if let Some(cookie) = cookie {
            headers.insert(header::SET_COOKIE, HeaderValue::from_str(cookie).unwrap());
        }
        (StatusCode::OK, headers, value.to_string()).into_response()
    }

    fn unauthorized_response(headers: &HeaderMap, session_changed: bool) -> Response {
        let mut response = (
            StatusCode::UNAUTHORIZED,
            if session_changed {
                "dashboard session changed"
            } else {
                "an Orqella session is required"
            },
        )
            .into_response();
        if session_changed {
            response.headers_mut().insert(
                "x-orqella-error",
                HeaderValue::from_static("session_changed"),
            );
        }
        let _ = headers;
        response
    }

    fn policy_denied_response() -> Response {
        let mut response = (StatusCode::FORBIDDEN, "approval_unavailable").into_response();
        response.headers_mut().insert(
            "x-orqella-error",
            HeaderValue::from_static("approval_unavailable"),
        );
        response
    }

    fn session_gate(state: &ServerState, headers: &HeaderMap) -> Option<Response> {
        let cookie = headers.get("cookie").and_then(|value| value.to_str().ok());
        let revision = headers
            .get("x-orqella-session-revision")
            .and_then(|value| value.to_str().ok());
        if cookie != Some(state.active_cookie.as_str()) {
            return Some(unauthorized_response(headers, false));
        }
        if revision != Some(state.active_revision.as_str()) {
            return Some(unauthorized_response(headers, true));
        }
        if state.policy_deny {
            return Some(policy_denied_response());
        }
        None
    }

    async fn bootstrap_handler(State(state): State<Arc<StdMutex<ServerState>>>) -> Response {
        let mut current = state.lock().unwrap();
        current.bootstrap_count += 1;
        let cookie = if current.bootstrap_count == 1 {
            "orqella_session=home-cookie".to_owned()
        } else {
            format!("orqella_session=home-{}", current.bootstrap_count)
        };
        current.active_cookie = cookie.clone();
        current.active_revision = "a".repeat(64);
        let max_age = current.max_age_secs;
        drop(current);
        json_response(
            serde_json::json!({"ok": true, "privileged": true}),
            Some(&format!("{cookie}; Path=/; HttpOnly; Max-Age={max_age}")),
        )
    }

    async fn session_handler(
        State(state): State<Arc<StdMutex<ServerState>>>,
        headers: HeaderMap,
    ) -> Response {
        record_server_call(&state, "/__orqella/session", &headers);
        let mut current = state.lock().unwrap();
        if headers.contains_key("x-orqella-page-host") {
            if !scoped_headers_valid(&current, &headers, false) {
                return StatusCode::FORBIDDEN.into_response();
            }
            current.scoped_session_calls += 1;
            let revision = if matches!(
                current.scoped_proof_fault,
                ScopedProofFault::RevisionChanges
            ) && current.scoped_session_calls > 1
            {
                "8".repeat(64)
            } else {
                current.page_revision.clone()
            };
            drop(current);
            return json_response(
                serde_json::json!({
                    "privileged": true, "dashboard": true,
                    "session_revision": revision
                }),
                None,
            );
        }
        if headers.get("cookie").and_then(|value| value.to_str().ok())
            != Some(current.active_cookie.as_str())
        {
            return unauthorized_response(&headers, false);
        }
        let revision = current.active_revision.clone();
        drop(current);
        json_response(
            serde_json::json!({
                "authenticated": true, "privileged": true, "dashboard": true,
                "session_revision": revision, "tailnet": false, "reconnect_required": false
            }),
            None,
        )
    }

    async fn scoped_redemption_handler(
        State(state): State<Arc<StdMutex<ServerState>>>,
        headers: HeaderMap,
        uri: Uri,
    ) -> Response {
        record_server_call(&state, "/__orqella/redeem", &headers);
        let gate = {
            let mut current = state.lock().unwrap();
            let expected_query = format!("__orqella_access={}", current.renew_code);
            if headers.contains_key("cookie")
                || headers.contains_key("x-orqella-bootstrap")
                || headers.contains_key("authorization")
                || headers.get("x-orqella").and_then(|v| v.to_str().ok()) != Some("1")
                || headers
                    .get("x-orqella-page-host")
                    .and_then(|v| v.to_str().ok())
                    != Some(current.page_host.as_str())
                || uri.query() != Some(expected_query.as_str())
            {
                return StatusCode::FORBIDDEN.into_response();
            }
            current.redemption_gate.take()
        };
        if let Some(gate) = gate {
            if let Some(entered) = gate.entered {
                let _ = entered.send(());
            }
            if let Some(release) = gate.release {
                let _ = release.await;
            }
        }
        let (fault, valid_cookie) = {
            let current = state.lock().unwrap();
            (
                current.redemption_fault,
                format!(
                    "orqella_app_access={}; Path=/; HttpOnly; SameSite=Strict",
                    current.page_cookie
                ),
            )
        };
        let (status, locations, cookies) = match fault {
            RedemptionFault::None => (StatusCode::SEE_OTHER, vec!["/"], vec![valid_cookie]),
            RedemptionFault::MissingCookie => (StatusCode::SEE_OTHER, vec!["/"], vec![]),
            RedemptionFault::MalformedCookie => (
                StatusCode::SEE_OTHER,
                vec!["/"],
                vec!["orqella_app_access=not-a-token; Path=/; HttpOnly; SameSite=Strict".into()],
            ),
            RedemptionFault::MultipleCookie => (
                StatusCode::SEE_OTHER,
                vec!["/"],
                vec![
                    valid_cookie,
                    format!(
                        "orqella_app_access={}; Path=/; HttpOnly; SameSite=Strict",
                        "9".repeat(32)
                    ),
                ],
            ),
            RedemptionFault::BadLocation => {
                (StatusCode::SEE_OTHER, vec!["/other"], vec![valid_cookie])
            }
            RedemptionFault::MissingLocation => (StatusCode::SEE_OTHER, vec![], vec![valid_cookie]),
            RedemptionFault::MultipleLocation => (
                StatusCode::SEE_OTHER,
                vec!["/", "/other"],
                vec![valid_cookie],
            ),
            RedemptionFault::Redirect302 => (StatusCode::FOUND, vec!["/"], vec![valid_cookie]),
        };
        let mut response = status.into_response();
        for location in locations {
            response
                .headers_mut()
                .append(header::LOCATION, HeaderValue::from_static(location));
        }
        for cookie in cookies {
            response
                .headers_mut()
                .append(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
        }
        response
    }

    async fn scoped_info_handler(
        State(state): State<Arc<StdMutex<ServerState>>>,
        headers: HeaderMap,
    ) -> Response {
        record_server_call(&state, "/api/v1/info", &headers);
        let gate = {
            let mut current = state.lock().unwrap();
            if !scoped_headers_valid(&current, &headers, true) {
                return StatusCode::FORBIDDEN.into_response();
            }
            current.info_gate.take()
        };
        if let Some(gate) = gate {
            if let Some(entered) = gate.entered {
                let _ = entered.send(());
            }
            if let Some(release) = gate.release {
                let _ = release.await;
            }
        }
        let current = state.lock().unwrap();
        let module = scoped_module_id(&current);
        let machine = if matches!(
            current.scoped_proof_fault,
            ScopedProofFault::InfoMachineMismatch
        ) {
            "other"
        } else {
            "studio"
        };
        drop(current);
        json_response(
            serde_json::json!({
                "api": {"current": "v1"},
                "sdk_protocol": 1,
                "broker_protocol": 1,
                "platform": {"features": []},
                "config": {"machine_id": machine},
                "page": {"module": module, "node": "local"},
                "theme": {"id": "nocturne", "color_scheme": "dark", "stamp": "fixture"}
            }),
            None,
        )
    }

    async fn scoped_modules_handler(
        State(state): State<Arc<StdMutex<ServerState>>>,
        headers: HeaderMap,
    ) -> Response {
        record_server_call(&state, "/api/v1/nodes/local/modules", &headers);
        let current = state.lock().unwrap();
        if !scoped_headers_valid(&current, &headers, true) {
            return StatusCode::FORBIDDEN.into_response();
        }
        let module = scoped_module_id(&current);
        let instance = current.page_instance;
        let grants = current.page_grants.clone();
        let fault = current.scoped_proof_fault;
        let mut row = serde_json::json!({
            "id": module,
            "name": "Notes",
            "version": "1.0.0",
            "enabled": true,
            "has_page": true,
            "instance_id": instance,
            "grant_ids": grants,
            "permission_revision": "0".repeat(64)
        });
        let modules = match fault {
            ScopedProofFault::ModuleMissing => serde_json::json!([]),
            ScopedProofFault::ModuleDisabled => {
                row["enabled"] = serde_json::json!(false);
                serde_json::json!([row])
            }
            ScopedProofFault::ModuleEmptyInstance => {
                row["instance_id"] = serde_json::Value::Null;
                serde_json::json!([row])
            }
            ScopedProofFault::ModuleDuplicate => serde_json::json!([row.clone(), row]),
            _ => serde_json::json!([row]),
        };
        drop(current);
        json_response(modules, None)
    }

    async fn scoped_owner_recovery_handler(
        State(state): State<Arc<StdMutex<ServerState>>>,
        headers: HeaderMap,
    ) -> Response {
        record_server_call(&state, "/api/v1/views/recovery", &headers);
        let current = state.lock().unwrap();
        if !scoped_headers_valid(&current, &headers, true) {
            return StatusCode::FORBIDDEN.into_response();
        }
        let owner = if matches!(current.scoped_proof_fault, ScopedProofFault::MalformedOwner) {
            "not-a-digest".to_owned()
        } else {
            current.page_owner.clone()
        };
        let mut scope = scoped_purge_scope(&current);
        if matches!(current.scoped_proof_fault, ScopedProofFault::WrongScope) {
            scope["generation"] = serde_json::json!(Uuid::new_v4());
        }
        drop(current);
        json_response(
            serde_json::json!({"owner": owner, "purgeScope": scope}),
            None,
        )
    }

    async fn scoped_module_recovery_handler(
        State(state): State<Arc<StdMutex<ServerState>>>,
        headers: HeaderMap,
        Json(body): Json<serde_json::Value>,
    ) -> Response {
        record_server_call(&state, "/api/v1/views/module/recovery", &headers);
        let current = state.lock().unwrap();
        if !scoped_headers_valid(&current, &headers, true) {
            return StatusCode::FORBIDDEN.into_response();
        }
        let module = scoped_module_id(&current);
        let expected = serde_json::json!({
            "target": {"node": "local", "machine": "studio", "module": module},
            "expected": {"instance": current.page_instance, "grants": current.page_grants}
        });
        if body != expected {
            return StatusCode::CONFLICT.into_response();
        }
        let owner = if matches!(current.scoped_proof_fault, ScopedProofFault::OwnerMismatch) {
            "1".repeat(64)
        } else {
            current.page_owner.clone()
        };
        let binding = if matches!(
            current.scoped_proof_fault,
            ScopedProofFault::MalformedBinding
        ) {
            "not-a-binding".to_owned()
        } else {
            current.page_binding.clone()
        };
        let mut scope = scoped_purge_scope(&current);
        if matches!(
            current.scoped_proof_fault,
            ScopedProofFault::WrongModuleScope
        ) {
            scope["generation"] = serde_json::json!(Uuid::new_v4());
        }
        drop(current);
        json_response(
            serde_json::json!({
                "owner": owner, "binding": binding, "purgeScope": scope
            }),
            None,
        )
    }

    async fn review_handler(
        State(state): State<Arc<StdMutex<ServerState>>>,
        headers: HeaderMap,
        Json(body): Json<serde_json::Value>,
    ) -> Response {
        record_server_call(&state, "/api/v1/views/approvals/review", &headers);
        if let Some(response) = session_gate(&state.lock().unwrap(), &headers) {
            return response;
        }
        if state.lock().unwrap().redirect_review {
            let mut response = StatusCode::FOUND.into_response();
            response.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_static("http://127.0.0.1:9/other"),
            );
            return response;
        }
        let id = Uuid::new_v4();
        state.lock().unwrap().reviews.insert(id, body.clone());
        json_response(
            serde_json::json!({
                "review": id,
                "action": body["action"],
                "device": body["device"],
                "machine": body["machine"],
                "destination": body["destination"],
                "resource": {"name": "Notes", "permissions": ["storage"]},
                "expires_in_secs": 120
            }),
            None,
        )
    }

    async fn commit_handler(
        State(state): State<Arc<StdMutex<ServerState>>>,
        headers: HeaderMap,
        Json(body): Json<serde_json::Value>,
    ) -> Response {
        record_server_call(&state, "/api/v1/views/approvals/commit", &headers);
        if let Some(response) = session_gate(&state.lock().unwrap(), &headers) {
            return response;
        }
        let gate = state.lock().unwrap().commit_gate.take();
        if let Some(gate) = gate {
            if let Some(entered) = gate.entered {
                let _ = entered.send(());
            }
            if let Some(release) = gate.release {
                let _ = release.await;
            }
        }
        let review = body["review"]
            .as_str()
            .and_then(|value| Uuid::parse_str(value).ok());
        let review_body = review.and_then(|id| state.lock().unwrap().reviews.get(&id).cloned());
        let Some(review_body) = review_body else {
            return StatusCode::CONFLICT.into_response();
        };
        let action = Uuid::parse_str(review_body["action"].as_str().unwrap()).unwrap();
        let device = Uuid::parse_str(review_body["device"].as_str().unwrap()).unwrap();
        let machine = review_body["machine"].as_str().unwrap().to_owned();
        let module = review_body["destination"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let installation = state.lock().unwrap().installation;
        let receipt = Receipt {
            installation,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            action,
        };
        let approval = serde_json::json!({
            "receipt": receipt,
            "scope": {
                "owner": {"principal": vec![1_u8; 32], "device": device, "transport": {"kind": "local"}},
                "target": {"machine": machine, "transport": {"kind": "local"}},
                "resource": {"kind": "module", "id": module, "approval": "a".repeat(64)}
            },
            "label": "Notes",
            "created_at": "2026-12-31T00:00:00.000Z",
            "revoked_at": null
        });
        state.lock().unwrap().approvals.push(approval);
        json_response(serde_json::json!({"receipt": receipt}), None)
    }

    async fn list_handler(
        State(state): State<Arc<StdMutex<ServerState>>>,
        headers: HeaderMap,
    ) -> Response {
        record_server_call(&state, "/api/v1/views/approvals", &headers);
        if let Some(response) = session_gate(&state.lock().unwrap(), &headers) {
            return response;
        }
        let cookie = headers.get("cookie").and_then(|value| value.to_str().ok());
        let hold = {
            let mut current = state.lock().unwrap();
            match current.hold_list.take() {
                Some(held) if Some(held.cookie.as_str()) == cookie => Some(held),
                Some(held) => {
                    current.hold_list = Some(held);
                    None
                }
                None => None,
            }
        };
        if let Some(hold) = hold {
            if let Some(entered) = hold.entered {
                let _ = entered.send(());
            }
            if let Some(release) = hold.release {
                let _ = release.await;
            }
            return unauthorized_response(&headers, true);
        }
        if state.lock().unwrap().oversized_list {
            return json_response(
                serde_json::json!({"approvals": "x".repeat(MAX_LIST_RESPONSE + 1)}),
                None,
            );
        }
        let approvals = state.lock().unwrap().approvals.clone();
        json_response(serde_json::json!({"approvals": approvals}), None)
    }

    async fn revoke_handler(
        State(state): State<Arc<StdMutex<ServerState>>>,
        headers: HeaderMap,
        Json(body): Json<serde_json::Value>,
    ) -> Response {
        record_server_call(&state, "/api/v1/views/approvals/revoke", &headers);
        if let Some(response) = session_gate(&state.lock().unwrap(), &headers) {
            return response;
        }
        let gate = state.lock().unwrap().revoke_gate.take();
        if let Some(gate) = gate {
            if let Some(entered) = gate.entered {
                let _ = entered.send(());
            }
            if let Some(release) = gate.release {
                let _ = release.await;
            }
        }
        let receipt: Receipt = serde_json::from_value(body).unwrap();
        for approval in &mut state.lock().unwrap().approvals {
            if approval["receipt"] == serde_json::to_value(receipt).unwrap() {
                approval["revoked_at"] =
                    serde_json::Value::String("2026-12-31T00:00:00.000Z".into());
            }
        }
        json_response(serde_json::json!({"ok": true}), None)
    }

    async fn renew_handler(
        State(state): State<Arc<StdMutex<ServerState>>>,
        headers: HeaderMap,
        Json(body): Json<serde_json::Value>,
    ) -> Response {
        record_server_call(&state, "/__orqella/approvals/v1/renew", &headers);
        let (page_host, code) = {
            let mut current = state.lock().unwrap();
            if let Ok(receipt) = serde_json::from_value::<Receipt>(body["receipt"].clone()) {
                current.renew_receipt = Some(receipt);
            }
            (current.page_host.clone(), current.renew_code.clone())
        };
        json_response(
            serde_json::json!({
                "title": "Notes",
                "expires_in_secs": 30,
                "lease_expires_in_secs": 300,
                "origin": format!("http://{page_host}"),
                "code": code
            }),
            None,
        )
    }

    async fn other_handler(State(state): State<Arc<StdMutex<ServerState>>>) -> Response {
        state.lock().unwrap().redirect_hit += 1;
        StatusCode::OK.into_response()
    }

    async fn start_test_server(
        installation: Uuid,
    ) -> (
        Arc<StdMutex<ServerState>>,
        String,
        tokio::task::JoinHandle<()>,
    ) {
        let server_state = Arc::new(StdMutex::new(new_server_state(installation)));
        let app = Router::new()
            .route("/", get(scoped_redemption_handler))
            .route("/__orqella/bootstrap", post(bootstrap_handler))
            .route("/__orqella/session", get(session_handler))
            .route("/api/v1/info", get(scoped_info_handler))
            .route("/api/v1/nodes/local/modules", get(scoped_modules_handler))
            .route("/api/v1/views/recovery", get(scoped_owner_recovery_handler))
            .route(
                "/api/v1/views/module/recovery",
                post(scoped_module_recovery_handler),
            )
            .route("/api/v1/views/approvals/review", post(review_handler))
            .route("/api/v1/views/approvals/commit", post(commit_handler))
            .route("/api/v1/views/approvals", get(list_handler))
            .route("/api/v1/views/approvals/revoke", post(revoke_handler))
            .route("/__orqella/approvals/v1/renew", post(renew_handler))
            .route("/other", get(other_handler))
            .with_state(server_state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (server_state, format!("http://{address}"), handle)
    }

    struct ProductionRedemptionFixture {
        server_state: Arc<StdMutex<ServerState>>,
        coordinator:
            Arc<ApprovalCoordinator<FakePersistence, FakeVault, LocalDaemonTransport<StaticProbe>>>,
        action: Uuid,
        intent: WindowIntentId,
        grant: NativeRenewalGrant,
        snapshot: Arc<StdMutex<LocalConnectionSnapshot>>,
        handle: tokio::task::JoinHandle<()>,
    }

    async fn production_redemption_fixture() -> ProductionRedemptionFixture {
        production_redemption_fixture_with_clock(Arc::new(StdMutex::new(Instant::now()))).await
    }

    async fn production_redemption_fixture_with_clock(
        clock: Arc<StdMutex<Instant>>,
    ) -> ProductionRedemptionFixture {
        let installation = Uuid::new_v4();
        let identity = VerifiedLocalIdentity {
            machine: "studio".into(),
            installation,
            profile_generation: 1,
        };
        let (server_state, base, handle) = start_test_server(installation).await;
        let snapshot = Arc::new(StdMutex::new(test_snapshot(1)));
        let probe = StaticProbe {
            snapshot: snapshot.clone(),
            identity: identity.clone(),
        };
        let base_for_transport = base.clone();
        let transport = LocalDaemonTransport::new(
            probe,
            move || base_for_transport.clone(),
            || Some("bootstrap-token".into()),
        )
        .unwrap();
        let events = Arc::new(StdMutex::new(Vec::new()));
        let vault = FakeVault::new(events);
        let clock_handle = clock.clone();
        let coordinator = Arc::new(
            ApprovalCoordinator::open_with_clock(
                FakePersistence::new(),
                vault,
                transport,
                move || *clock_handle.lock().unwrap(),
            )
            .unwrap(),
        );
        let offer = coordinator
            .review_module("notes".into(), "Notes".into())
            .await
            .unwrap();
        assert_eq!(
            coordinator.confirm_review(offer.action).await.unwrap(),
            CommitOutcome::Remembered {
                action: offer.action
            }
        );
        let intent = WindowIntentId::new();
        let grant = coordinator
            .request_renewal(offer.action, intent)
            .await
            .unwrap();
        ProductionRedemptionFixture {
            server_state,
            coordinator,
            action: offer.action,
            intent,
            grant,
            snapshot,
            handle,
        }
    }

    /// Crate-test-only authority fixture: a real production coordinator wired
    /// to the isolated fake scoped-page daemon. It yields real sealed proof
    /// leases for scoped_host tests without making a public lease constructor.
    pub(crate) struct HostLeaseAuthorityFixture {
        coordinator:
            Arc<ApprovalCoordinator<FakePersistence, FakeVault, LocalDaemonTransport<StaticProbe>>>,
        snapshot: Arc<StdMutex<LocalConnectionSnapshot>>,
        vault: FakeVault,
        server_state: Arc<StdMutex<ServerState>>,
        base: String,
        handle: StdMutex<Option<tokio::task::JoinHandle<()>>>,
    }

    impl HostLeaseAuthorityFixture {
        pub(crate) async fn new() -> Self {
            let installation = Uuid::new_v4();
            let identity = VerifiedLocalIdentity {
                machine: "studio".into(),
                installation,
                profile_generation: 1,
            };
            let (server_state, base, handle) = start_test_server(installation).await;
            let snapshot = Arc::new(StdMutex::new(test_snapshot(1)));
            let probe = StaticProbe {
                snapshot: snapshot.clone(),
                identity,
            };
            let base_for_transport = base.clone();
            let transport = LocalDaemonTransport::new(
                probe,
                move || base_for_transport.clone(),
                || Some("bootstrap-token".into()),
            )
            .unwrap();
            let events = Arc::new(StdMutex::new(Vec::new()));
            let vault = FakeVault::new(events);
            let coordinator = Arc::new(
                ApprovalCoordinator::open_with(FakePersistence::new(), vault.clone(), transport)
                    .unwrap(),
            );
            Self {
                coordinator,
                snapshot,
                vault,
                server_state,
                base,
                handle: StdMutex::new(Some(handle)),
            }
        }

        pub(crate) fn coordinator(
            &self,
        ) -> Arc<ApprovalCoordinator<FakePersistence, FakeVault, LocalDaemonTransport<StaticProbe>>>
        {
            self.coordinator.clone()
        }

        pub(crate) fn set_profile_generation(&self, generation: u64) {
            *self.snapshot.lock().unwrap() = test_snapshot(generation);
        }

        pub(crate) fn set_snapshot(&self, snapshot: LocalConnectionSnapshot) {
            *self.snapshot.lock().unwrap() = snapshot;
        }

        pub(crate) fn snapshot(&self) -> LocalConnectionSnapshot {
            self.snapshot.lock().unwrap().clone()
        }

        pub(crate) fn set_vault_fail_load(&self, fail: bool) {
            self.vault.set_fail_load(fail);
        }

        pub(crate) fn set_vault_fail_store(&self, fail: bool) {
            self.vault.set_fail_store(fail);
        }

        pub(crate) fn set_vault_fail_delete(&self, fail: bool) {
            self.vault.set_fail_delete(fail);
        }

        pub(crate) fn set_policy_deny(&self, deny: bool) {
            self.server_state.lock().unwrap().policy_deny = deny;
        }

        pub(crate) fn clear_server_approvals(&self) {
            self.server_state.lock().unwrap().approvals.clear();
        }

        pub(crate) fn hold_next_revoke(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
            let (entered_tx, entered_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            self.server_state.lock().unwrap().revoke_gate = Some(Gate {
                entered: Some(entered_tx),
                release: Some(release_rx),
            });
            (entered_rx, release_tx)
        }

        pub(crate) fn hold_next_commit(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
            let (entered_tx, entered_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            self.server_state.lock().unwrap().commit_gate = Some(Gate {
                entered: Some(entered_tx),
                release: Some(release_rx),
            });
            (entered_rx, release_tx)
        }

        pub(crate) fn server_calls(&self) -> Vec<ServerCall> {
            self.server_state.lock().unwrap().calls.clone()
        }

        pub(crate) async fn remember(&self, module: &str) -> Uuid {
            let offer = self
                .coordinator
                .review_module(module.into(), "Notes".into())
                .await
                .unwrap();
            assert_eq!(
                self.coordinator.confirm_review(offer.action).await.unwrap(),
                CommitOutcome::Remembered {
                    action: offer.action
                }
            );
            offer.action
        }

        pub(crate) async fn lease_for(
            &self,
            action: Uuid,
            intent: WindowIntentId,
        ) -> SealedPageLease {
            let grant = self
                .coordinator
                .request_renewal(action, intent)
                .await
                .unwrap();
            self.coordinator
                .redeem_renewal_for_host(&grant, intent)
                .await
                .unwrap()
        }

        pub(crate) async fn stop(&self) {
            let handle = self.handle.lock().unwrap().take();
            if let Some(handle) = handle {
                handle.abort();
                let _ = handle.await;
            }
        }
    }

    impl NativeLeaseAuthority for HostLeaseAuthorityFixture {
        fn validate_native_lease<'a>(
            &'a self,
            lease: &'a SealedPageLease,
        ) -> CoordFuture<'a, Result<(), CoordinatorError>> {
            self.coordinator.validate_native_lease(lease)
        }
    }

    /// Crate-test-only authority fixture wired to an externally managed
    /// disposable real Core daemon (no fake page daemon and no keychain use).
    /// Used by the ignored real backend WebSocket integration journey.
    pub(crate) struct ExternalRealDaemonFixture {
        coordinator:
            Arc<ApprovalCoordinator<FakePersistence, FakeVault, LocalDaemonTransport<StaticProbe>>>,
    }

    impl ExternalRealDaemonFixture {
        pub(crate) async fn from_env() -> Self {
            let base = std::env::var("ORQELLA_TEST_DAEMON_URL").unwrap();
            let bootstrap = std::env::var("ORQELLA_TEST_BOOTSTRAP_TOKEN").unwrap();
            let machine = std::env::var("ORQELLA_TEST_MACHINE").unwrap();
            let client = build_local_client().unwrap();
            let identity_reply = fetch_local_identity(&client, &base, &bootstrap)
                .await
                .unwrap();
            assert_eq!(identity_reply.machine, machine);
            let identity = VerifiedLocalIdentity {
                machine: machine.clone(),
                installation: identity_reply.installation,
                profile_generation: 1,
            };
            let snapshot = Arc::new(StdMutex::new(LocalConnectionSnapshot {
                profile_generation: 1,
                connection_epoch: 1,
                kind: ConnectionKind::Local,
                machine: Some(machine),
            }));
            let probe = StaticProbe { snapshot, identity };
            let fixed_base = base.clone();
            let fixed_bootstrap = bootstrap.clone();
            let transport = LocalDaemonTransport::new(
                probe,
                move || fixed_base.clone(),
                move || Some(fixed_bootstrap.clone()),
            )
            .unwrap();
            let events = Arc::new(StdMutex::new(Vec::new()));
            let vault = FakeVault::new(events);
            let coordinator = Arc::new(
                ApprovalCoordinator::open_with(FakePersistence::new(), vault, transport).unwrap(),
            );
            Self { coordinator }
        }

        pub(crate) fn coordinator(
            &self,
        ) -> Arc<ApprovalCoordinator<FakePersistence, FakeVault, LocalDaemonTransport<StaticProbe>>>
        {
            self.coordinator.clone()
        }

        pub(crate) async fn remember(&self, module: &str) -> Uuid {
            let offer = self
                .coordinator
                .review_module(module.into(), "Real Socket Echo".into())
                .await
                .unwrap();
            assert_eq!(
                self.coordinator.confirm_review(offer.action).await.unwrap(),
                CommitOutcome::Remembered {
                    action: offer.action
                }
            );
            offer.action
        }

        pub(crate) async fn lease_for(
            &self,
            action: Uuid,
            intent: WindowIntentId,
        ) -> SealedPageLease {
            let grant = self
                .coordinator
                .request_renewal(action, intent)
                .await
                .unwrap();
            self.coordinator
                .redeem_renewal_for_host(&grant, intent)
                .await
                .unwrap()
        }
    }

    /// Crate-test-only real-daemon fixture with durable temp-file approval
    /// persistence and a switchable local base URL for offline hub-retry
    /// coverage. Credentials still use the injected fake vault; no real OS
    /// keychain/user data is touched.
    pub(crate) struct PersistentExternalRealDaemonFixture {
        coordinator:
            Arc<ApprovalCoordinator<FilePersistence, FakeVault, LocalDaemonTransport<StaticProbe>>>,
        base: Arc<StdMutex<String>>,
        snapshot: Arc<StdMutex<LocalConnectionSnapshot>>,
    }

    impl PersistentExternalRealDaemonFixture {
        pub(crate) async fn from_env(config_dir: &std::path::Path) -> Self {
            let base = std::env::var("ORQELLA_TEST_DAEMON_URL").unwrap();
            let bootstrap = std::env::var("ORQELLA_TEST_BOOTSTRAP_TOKEN").unwrap();
            let machine = std::env::var("ORQELLA_TEST_MACHINE").unwrap();
            let client = build_local_client().unwrap();
            let identity_reply = fetch_local_identity(&client, &base, &bootstrap)
                .await
                .unwrap();
            assert_eq!(identity_reply.machine, machine);
            let identity = VerifiedLocalIdentity {
                machine: machine.clone(),
                installation: identity_reply.installation,
                profile_generation: 1,
            };
            let snapshot = Arc::new(StdMutex::new(LocalConnectionSnapshot {
                profile_generation: 1,
                connection_epoch: 1,
                kind: ConnectionKind::Local,
                machine: Some(machine),
            }));
            let probe = StaticProbe {
                snapshot: snapshot.clone(),
                identity,
            };
            let base_state = Arc::new(StdMutex::new(base));
            let base_for_transport = base_state.clone();
            let fixed_bootstrap = bootstrap;
            let transport = LocalDaemonTransport::new(
                probe,
                move || base_for_transport.lock().unwrap().clone(),
                move || Some(fixed_bootstrap.clone()),
            )
            .unwrap();
            let events = Arc::new(StdMutex::new(Vec::new()));
            let vault = FakeVault::new(events);
            std::fs::create_dir_all(config_dir).unwrap();
            let persistence =
                FilePersistence::new(config_dir.join(crate::scoped_approvals::FILE_NAME));
            let coordinator =
                Arc::new(ApprovalCoordinator::open_with(persistence, vault, transport).unwrap());
            Self {
                coordinator,
                base: base_state,
                snapshot,
            }
        }

        pub(crate) fn coordinator(
            &self,
        ) -> Arc<ApprovalCoordinator<FilePersistence, FakeVault, LocalDaemonTransport<StaticProbe>>>
        {
            self.coordinator.clone()
        }

        pub(crate) fn set_offline(&self, offline: bool) {
            let online = std::env::var("ORQELLA_TEST_DAEMON_URL").unwrap();
            *self.base.lock().unwrap() = if offline {
                "http://127.0.0.1:9".into()
            } else {
                online
            };
        }

        pub(crate) fn set_profile_generation(&self, generation: u64) {
            self.snapshot.lock().unwrap().profile_generation = generation;
        }

        pub(crate) fn set_connection_kind(&self, kind: ConnectionKind) {
            let mut snapshot = self.snapshot.lock().unwrap();
            snapshot.kind = kind;
            snapshot.connection_epoch = snapshot.connection_epoch.saturating_add(1);
        }

        pub(crate) async fn remember(&self, module: &str) -> Uuid {
            let offer = self
                .coordinator
                .review_module(module.into(), "Real Scoped Lifecycle".into())
                .await
                .unwrap();
            assert_eq!(
                self.coordinator.confirm_review(offer.action).await.unwrap(),
                CommitOutcome::Remembered {
                    action: offer.action
                }
            );
            offer.action
        }
    }

    fn scoped_proof_call<'a>(calls: &'a [ServerCall], path: &str) -> Vec<&'a ServerCall> {
        calls
            .iter()
            .filter(|call| call.path == path && call.page_host.is_some())
            .collect()
    }

    #[tokio::test]
    async fn host_redemption_returns_sealed_candidate_with_exact_proof_and_no_home_cookie() {
        let fixture = production_redemption_fixture().await;
        let calls_before = fixture.server_state.lock().unwrap().calls.len();

        // Wrong window does not consume the grant or issue any HTTP request.
        assert_eq!(
            fixture
                .coordinator
                .redeem_renewal_for_host(&fixture.grant, WindowIntentId::new())
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantWindowMismatch)
        );
        assert_eq!(
            fixture.server_state.lock().unwrap().calls.len(),
            calls_before
        );

        let candidate = fixture
            .coordinator
            .redeem_renewal_for_host(&fixture.grant, fixture.intent)
            .await
            .unwrap();
        let expected_page_cookie = {
            let state = fixture.server_state.lock().unwrap();
            let expected_scope: PurgeScope =
                serde_json::from_value(scoped_purge_scope(&state)).unwrap();
            assert_eq!(candidate.page_host(), state.page_host);
            assert_eq!(candidate.hub(), fixture.grant.hub());
            assert_eq!(candidate.device(), fixture.grant.device());
            assert_eq!(candidate.destination(), fixture.grant.destination());
            assert_eq!(candidate.receipt(), fixture.grant.receipt);
            assert_eq!(candidate.purge_scope(), &expected_scope);
            assert_eq!(candidate.owner(), state.page_owner);
            assert_eq!(candidate.binding(), state.page_binding);
            assert_eq!(candidate.session_revision(), state.page_revision);
            assert_eq!(candidate.window_intent(), fixture.intent);
            assert_eq!(
                candidate.connection_generation(),
                fixture.grant.connection_generation()
            );
            assert_eq!(
                candidate.lease_expires_at(),
                fixture.grant.lease_expires_at()
            );
            assert!(candidate.lease_expires_at() > Instant::now());
            let expected_cookie = format!("orqella_app_access={}", state.page_cookie);
            assert_eq!(candidate.native_page_cookie(), expected_cookie);
            let debug = format!("{candidate:?}");
            assert!(!debug.contains(&state.page_cookie));
            assert!(!debug.contains("orqella_app_access"));
            expected_cookie
        };
        let (page_host, page_revision, calls) = {
            let state = fixture.server_state.lock().unwrap();
            (
                state.page_host.clone(),
                state.page_revision.clone(),
                state.calls[calls_before..].to_vec(),
            )
        };
        let redemption: Vec<_> = calls
            .iter()
            .filter(|call| call.path == "/__orqella/redeem")
            .collect();
        assert_eq!(redemption.len(), 1);
        assert_eq!(redemption[0].cookie, None);
        assert_eq!(redemption[0].bootstrap, None);
        assert_eq!(redemption[0].page_host.as_deref(), Some(page_host.as_str()));
        // Every awaited proof request is cookie-free relative to Home: only the
        // sealed page cookie may appear, and no bootstrap credential is sent.
        assert!(calls.iter().all(|call| {
            call.bootstrap.is_none()
                && call
                    .cookie
                    .as_deref()
                    .is_none_or(|cookie| cookie == expected_page_cookie)
        }));
        let sessions = scoped_proof_call(&calls, "/__orqella/session");
        assert_eq!(sessions.len(), 2);
        assert!(sessions.iter().all(|call| {
            call.cookie.as_deref() == Some(expected_page_cookie.as_str())
                && call.revision.is_none()
                && call.page_host.as_deref() == Some(page_host.as_str())
        }));
        for path in [
            "/api/v1/info",
            "/api/v1/nodes/local/modules",
            "/api/v1/views/recovery",
            "/api/v1/views/module/recovery",
        ] {
            let entries = scoped_proof_call(&calls, path);
            assert_eq!(entries.len(), 1, "missing/duplicate {path}");
            assert!(
                entries.iter().all(|call| {
                    call.cookie.as_deref() == Some(expected_page_cookie.as_str())
                        && call.revision.as_deref() == Some(page_revision.as_str())
                        && call.page_host.as_deref() == Some(page_host.as_str())
                }),
                "wrong scoped headers on {path}"
            );
        }
        assert!(calls.iter().all(|call| call.path != "/__orqella/bootstrap"));

        // Consumed grant cannot replay another redemption or proof workflow.
        let calls_after = fixture.server_state.lock().unwrap().calls.len();
        assert_eq!(
            fixture
                .coordinator
                .redeem_renewal_for_host(&fixture.grant, fixture.intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantConsumed)
        );
        assert_eq!(
            fixture.server_state.lock().unwrap().calls.len(),
            calls_after
        );
        fixture.handle.abort();
    }

    #[tokio::test]
    async fn host_redemption_rejects_expired_and_already_consumed_grants_without_network() {
        let mut fixture = production_redemption_fixture().await;
        fixture.grant.deadline = Instant::now() - Duration::from_secs(1);
        let calls_before = fixture.server_state.lock().unwrap().calls.len();
        assert_eq!(
            fixture
                .coordinator
                .redeem_renewal_for_host(&fixture.grant, fixture.intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantExpired)
        );
        assert_eq!(
            fixture.server_state.lock().unwrap().calls.len(),
            calls_before
        );
        fixture.handle.abort();

        let fixture = production_redemption_fixture().await;
        let calls_before = fixture.server_state.lock().unwrap().calls.len();
        let _request = fixture
            .coordinator
            .consume_renewal_grant(&fixture.grant, fixture.intent)
            .await
            .unwrap();
        assert_eq!(
            fixture.server_state.lock().unwrap().calls.len(),
            calls_before
        );
        assert_eq!(
            fixture
                .coordinator
                .redeem_renewal_for_host(&fixture.grant, fixture.intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantConsumed)
        );
        assert_eq!(
            fixture.server_state.lock().unwrap().calls.len(),
            calls_before
        );
        fixture.handle.abort();
    }

    #[tokio::test]
    async fn host_redemption_uncertain_network_failure_consumes_grant_without_replay() {
        let fixture = production_redemption_fixture().await;
        // Stop the disposable fake daemon and join the cancelled task so the
        // listener is deterministically closed before the request.
        fixture.handle.abort();
        assert!(fixture.handle.await.unwrap_err().is_cancelled());
        assert_eq!(
            fixture
                .coordinator
                .redeem_renewal_for_host(&fixture.grant, fixture.intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::LocalUnavailable)
        );
        // The consumed grant cannot replay redemption once connectivity returns.
        assert_eq!(
            fixture
                .coordinator
                .redeem_renewal_for_host(&fixture.grant, fixture.intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantConsumed)
        );
        assert!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .consumed_grants
                .contains_key(&fixture.grant.id)
        );
    }

    #[tokio::test]
    async fn host_redemption_rejects_cookie_and_redirect_faults_without_proof_or_replay() {
        for (fault, expected) in [
            (
                RedemptionFault::MissingCookie,
                CoordinatorError::InvalidResponse,
            ),
            (
                RedemptionFault::MalformedCookie,
                CoordinatorError::InvalidResponse,
            ),
            (
                RedemptionFault::MultipleCookie,
                CoordinatorError::InvalidResponse,
            ),
            (
                RedemptionFault::BadLocation,
                CoordinatorError::RedirectBlocked,
            ),
            (
                RedemptionFault::MissingLocation,
                CoordinatorError::RedirectBlocked,
            ),
            (
                RedemptionFault::MultipleLocation,
                CoordinatorError::RedirectBlocked,
            ),
            (
                RedemptionFault::Redirect302,
                CoordinatorError::RedirectBlocked,
            ),
        ] {
            let fixture = production_redemption_fixture().await;
            fixture.server_state.lock().unwrap().redemption_fault = fault;
            let calls_before = fixture.server_state.lock().unwrap().calls.len();
            assert_eq!(
                fixture
                    .coordinator
                    .redeem_renewal_for_host(&fixture.grant, fixture.intent)
                    .await
                    .map(|_| ()),
                Err(expected),
                "fault {fault:?}"
            );
            let calls = fixture.server_state.lock().unwrap().calls.clone();
            let new_calls = &calls[calls_before..];
            assert_eq!(
                new_calls
                    .iter()
                    .filter(|call| call.path == "/__orqella/redeem")
                    .count(),
                1,
                "fault {fault:?}"
            );
            assert!(new_calls.iter().all(|call| !matches!(
                call.path.as_str(),
                "/__orqella/session"
                    | "/api/v1/info"
                    | "/api/v1/nodes/local/modules"
                    | "/api/v1/views/recovery"
                    | "/api/v1/views/module/recovery"
            )));
            let calls_after = calls.len();
            // The failed/uncertain redemption consumed the grant; no replay.
            assert_eq!(
                fixture
                    .coordinator
                    .redeem_renewal_for_host(&fixture.grant, fixture.intent)
                    .await
                    .map(|_| ()),
                Err(CoordinatorError::GrantConsumed)
            );
            assert_eq!(
                fixture.server_state.lock().unwrap().calls.len(),
                calls_after
            );
            fixture.handle.abort();
        }
    }

    #[tokio::test]
    async fn host_redemption_rejects_unexpected_proof_scope_without_candidate() {
        let fixture = production_redemption_fixture().await;
        fixture.server_state.lock().unwrap().scoped_proof_fault = ScopedProofFault::WrongScope;
        let calls_before = fixture.server_state.lock().unwrap().calls.len();
        assert_eq!(
            fixture
                .coordinator
                .redeem_renewal_for_host(&fixture.grant, fixture.intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::Changed)
        );
        let calls = fixture.server_state.lock().unwrap().calls.clone();
        let new_calls = &calls[calls_before..];
        assert_eq!(
            new_calls
                .iter()
                .filter(|call| call.path == "/__orqella/redeem")
                .count(),
            1
        );
        assert_eq!(
            scoped_proof_call(new_calls, "/api/v1/views/recovery").len(),
            1
        );
        assert!(scoped_proof_call(new_calls, "/api/v1/views/module/recovery").is_empty());
        let calls_after = calls.len();
        assert_eq!(
            fixture
                .coordinator
                .redeem_renewal_for_host(&fixture.grant, fixture.intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantConsumed)
        );
        assert_eq!(
            fixture.server_state.lock().unwrap().calls.len(),
            calls_after
        );
        fixture.handle.abort();
    }

    #[tokio::test]
    async fn host_redemption_rejects_proof_revision_owner_binding_scope_and_module_shape_faults() {
        for (fault, expected) in [
            (ScopedProofFault::RevisionChanges, CoordinatorError::Changed),
            (
                ScopedProofFault::InfoMachineMismatch,
                CoordinatorError::Changed,
            ),
            (
                ScopedProofFault::MalformedOwner,
                CoordinatorError::InvalidResponse,
            ),
            (
                ScopedProofFault::OwnerMismatch,
                CoordinatorError::InvalidResponse,
            ),
            (
                ScopedProofFault::MalformedBinding,
                CoordinatorError::InvalidResponse,
            ),
            (
                ScopedProofFault::WrongModuleScope,
                CoordinatorError::Changed,
            ),
            (ScopedProofFault::ModuleMissing, CoordinatorError::Changed),
            (ScopedProofFault::ModuleDisabled, CoordinatorError::Changed),
            (
                ScopedProofFault::ModuleEmptyInstance,
                CoordinatorError::Changed,
            ),
            (ScopedProofFault::ModuleDuplicate, CoordinatorError::Changed),
        ] {
            let fixture = production_redemption_fixture().await;
            fixture.server_state.lock().unwrap().scoped_proof_fault = fault;
            let calls_before = fixture.server_state.lock().unwrap().calls.len();
            assert_eq!(
                fixture
                    .coordinator
                    .redeem_renewal_for_host(&fixture.grant, fixture.intent)
                    .await
                    .map(|_| ()),
                Err(expected),
                "fault {fault:?}"
            );
            let calls = fixture.server_state.lock().unwrap().calls.clone();
            let new_calls = &calls[calls_before..];
            assert_eq!(
                new_calls
                    .iter()
                    .filter(|call| call.path == "/__orqella/redeem")
                    .count(),
                1,
                "fault {fault:?}"
            );
            assert!(
                new_calls.iter().all(|call| call.bootstrap.is_none()),
                "fault {fault:?}"
            );
            let calls_after = calls.len();
            assert_eq!(
                fixture
                    .coordinator
                    .redeem_renewal_for_host(&fixture.grant, fixture.intent)
                    .await
                    .map(|_| ()),
                Err(CoordinatorError::GrantConsumed),
                "fault {fault:?} must not replay"
            );
            assert_eq!(
                fixture.server_state.lock().unwrap().calls.len(),
                calls_after,
                "fault {fault:?} sent extra HTTP"
            );
            fixture.handle.abort();
            let _ = fixture.handle.await;
        }
    }

    #[tokio::test]
    async fn held_proof_clock_expiry_after_awaits_returns_no_candidate() {
        let clock = Arc::new(StdMutex::new(Instant::now()));
        let fixture = production_redemption_fixture_with_clock(clock.clone()).await;
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        fixture.server_state.lock().unwrap().info_gate = Some(Gate {
            entered: Some(entered_tx),
            release: Some(release_rx),
        });
        let calls_before = fixture.server_state.lock().unwrap().calls.len();
        let grant = Arc::new(fixture.grant);
        let expires_at = grant.lease_expires_at;
        let coordinator = fixture.coordinator.clone();
        let intent = fixture.intent;
        let task =
            tokio::spawn(async move { coordinator.redeem_renewal_for_host(&grant, intent).await });
        entered_rx.await.unwrap();
        *clock.lock().unwrap() = expires_at + Duration::from_secs(1);
        let _ = release_tx.send(());
        assert_eq!(
            task.await.unwrap().map(|_| ()),
            Err(CoordinatorError::GrantExpired)
        );
        let calls = fixture.server_state.lock().unwrap().calls.clone();
        let new_calls = &calls[calls_before..];
        assert_eq!(
            new_calls
                .iter()
                .filter(|call| call.path == "/__orqella/redeem")
                .count(),
            1
        );
        assert_eq!(scoped_proof_call(new_calls, "/__orqella/session").len(), 2);
        assert_eq!(
            scoped_proof_call(new_calls, "/api/v1/views/module/recovery").len(),
            1
        );
        fixture.handle.abort();
        let _ = fixture.handle.await;
    }

    #[tokio::test]
    async fn held_host_redemption_is_discarded_after_forget_profile_change_or_proof_forget() {
        // Held redemption response then Forget.
        let fixture = production_redemption_fixture().await;
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        fixture.server_state.lock().unwrap().redemption_gate = Some(Gate {
            entered: Some(entered_tx),
            release: Some(release_rx),
        });
        let calls_before = fixture.server_state.lock().unwrap().calls.len();
        let grant = Arc::new(fixture.grant);
        let coordinator = fixture.coordinator.clone();
        let intent = fixture.intent;
        let task =
            tokio::spawn(async move { coordinator.redeem_renewal_for_host(&grant, intent).await });
        entered_rx.await.unwrap();
        fixture
            .coordinator
            .begin_forget_with_revoke(fixture.action)
            .unwrap();
        let _ = release_tx.send(());
        assert!(matches!(
            task.await.unwrap().map(|_| ()),
            Err(CoordinatorError::Store(
                ApprovalError::Forgotten | ApprovalError::Retired
            ))
        ));
        {
            let state = fixture.server_state.lock().unwrap();
            let new_calls = &state.calls[calls_before..];
            assert_eq!(
                new_calls
                    .iter()
                    .filter(|call| call.path == "/__orqella/redeem")
                    .count(),
                1
            );
            assert!(scoped_proof_call(new_calls, "/__orqella/session").is_empty());
            assert!(
                new_calls
                    .iter()
                    .all(|call| !call.path.starts_with("/api/v1/"))
            );
        }
        fixture.handle.abort();

        // Held redemption response then profile generation change.
        let fixture = production_redemption_fixture().await;
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        fixture.server_state.lock().unwrap().redemption_gate = Some(Gate {
            entered: Some(entered_tx),
            release: Some(release_rx),
        });
        let calls_before = fixture.server_state.lock().unwrap().calls.len();
        let grant = Arc::new(fixture.grant);
        let coordinator = fixture.coordinator.clone();
        let intent = fixture.intent;
        let task =
            tokio::spawn(async move { coordinator.redeem_renewal_for_host(&grant, intent).await });
        entered_rx.await.unwrap();
        *fixture.snapshot.lock().unwrap() = test_snapshot(2);
        let _ = release_tx.send(());
        assert_eq!(
            task.await.unwrap().map(|_| ()),
            Err(CoordinatorError::ConnectionChanged)
        );
        {
            let state = fixture.server_state.lock().unwrap();
            let new_calls = &state.calls[calls_before..];
            assert_eq!(
                new_calls
                    .iter()
                    .filter(|call| call.path == "/__orqella/redeem")
                    .count(),
                1
            );
            assert!(scoped_proof_call(new_calls, "/__orqella/session").is_empty());
            assert!(
                new_calls
                    .iter()
                    .all(|call| !call.path.starts_with("/api/v1/"))
            );
        }
        fixture.handle.abort();

        // Held proof stage (info) then Forget: authority is rechecked after
        // every awaited stage, so no later proof request or candidate occurs.
        let fixture = production_redemption_fixture().await;
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        fixture.server_state.lock().unwrap().info_gate = Some(Gate {
            entered: Some(entered_tx),
            release: Some(release_rx),
        });
        let calls_before = fixture.server_state.lock().unwrap().calls.len();
        let grant = Arc::new(fixture.grant);
        let coordinator = fixture.coordinator.clone();
        let intent = fixture.intent;
        let task =
            tokio::spawn(async move { coordinator.redeem_renewal_for_host(&grant, intent).await });
        entered_rx.await.unwrap();
        fixture
            .coordinator
            .begin_forget_with_revoke(fixture.action)
            .unwrap();
        let _ = release_tx.send(());
        assert!(matches!(
            task.await.unwrap().map(|_| ()),
            Err(CoordinatorError::Store(
                ApprovalError::Forgotten | ApprovalError::Retired
            ))
        ));
        {
            let state = fixture.server_state.lock().unwrap();
            let new_calls = &state.calls[calls_before..];
            assert_eq!(
                new_calls
                    .iter()
                    .filter(|call| call.path == "/__orqella/redeem")
                    .count(),
                1
            );
            assert_eq!(scoped_proof_call(new_calls, "/__orqella/session").len(), 1);
            assert_eq!(scoped_proof_call(new_calls, "/api/v1/info").len(), 1);
            assert!(scoped_proof_call(new_calls, "/api/v1/nodes/local/modules").is_empty());
            assert!(scoped_proof_call(new_calls, "/api/v1/views/recovery").is_empty());
            assert!(scoped_proof_call(new_calls, "/api/v1/views/module/recovery").is_empty());
        }
        fixture.handle.abort();
    }

    #[tokio::test]
    async fn combined_forget_persists_intent_purges_and_revokes_independently_across_restart() {
        let mut fixture = Fixture::new();
        let (action, receipt) = fixture.remember("notes").await;
        let (other, other_receipt) = fixture.remember("other").await;
        let device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        let intent = WindowIntentId::new();
        let stale_grant = fixture
            .coordinator
            .request_renewal(action, intent)
            .await
            .unwrap();
        let stale_offer = fixture
            .coordinator
            .review_module("stale".into(), "Stale".into())
            .await
            .unwrap();
        let calls_before = fixture.transport.calls().len();
        let token = match fixture
            .coordinator
            .begin_forget_with_revoke(action)
            .unwrap()
        {
            ForgetProgress::Pending {
                token: Some(token),
                local_purge_complete: false,
                hub_revoke_complete: false,
            } => token,
            other => panic!("expected pending combined Forget, got {other:?}"),
        };
        assert_eq!(token.action(), action);
        assert!(matches!(
            fixture.describe_via_store(action),
            ApprovalState::ForgetPendingRevoke {
                local_purge_complete: false,
                hub_revoke_complete: false,
                ..
            }
        ));
        let started = fixture.transport.calls();
        assert!(
            started[calls_before..]
                .iter()
                .all(|call| !matches!(call.method, "list" | "revoke"))
        );
        assert!(
            !fixture
                .vault
                .state
                .lock()
                .unwrap()
                .entries
                .contains_key(&action)
        );
        assert!(matches!(
            fixture
                .coordinator
                .consume_renewal_grant(&stale_grant, intent)
                .await,
            Err(CoordinatorError::Store(ApprovalError::Forgotten))
        ));
        assert!(matches!(
            fixture.coordinator.request_renewal(action, intent).await,
            Err(CoordinatorError::NotRemembered)
        ));
        assert_eq!(
            fixture
                .coordinator
                .begin_forget_with_revoke(stale_offer.action)
                .unwrap(),
            ForgetProgress::Forgotten
        );
        assert_eq!(
            fixture.coordinator.confirm_review(stale_offer.action).await,
            Err(CoordinatorError::NoPendingReview)
        );
        assert!(matches!(
            fixture.describe_via_store(other),
            ApprovalState::Remembered { receipt: r, .. } if r == other_receipt
        ));
        assert!(
            fixture
                .vault
                .state
                .lock()
                .unwrap()
                .entries
                .contains_key(&other)
        );
        // Close/restart without Forget preserves approval and credential.
        fixture.restart();
        assert!(matches!(
            fixture.describe_via_store(other),
            ApprovalState::Remembered { .. }
        ));
        assert!(
            fixture
                .vault
                .state
                .lock()
                .unwrap()
                .entries
                .contains_key(&other)
        );

        let mut bridge = FakeBridgePurge::default();
        let completion = bridge.fence_and_purge(&token).unwrap();
        assert!(matches!(
            fixture
                .coordinator
                .acknowledge_forget_purge(action, &token, &completion)
                .unwrap(),
            ForgetProgress::Pending {
                local_purge_complete: true,
                hub_revoke_complete: false,
                ..
            }
        ));
        fixture.restart();
        assert!(matches!(
            fixture.describe_via_store(action),
            ApprovalState::ForgetPendingRevoke {
                local_purge_complete: true,
                hub_revoke_complete: false,
                ..
            }
        ));

        fixture.transport.state.lock().unwrap().list_error = Some(LocalCallError::Unauthorized);
        let revokes_before = fixture.transport.call_count("revoke");
        assert!(matches!(
            fixture
                .coordinator
                .retry_forget_with_revoke(action)
                .await
                .unwrap(),
            ForgetProgress::Pending {
                local_purge_complete: true,
                hub_revoke_complete: false,
                ..
            }
        ));
        assert_eq!(fixture.transport.call_count("revoke"), revokes_before);

        let identity = fixture.transport.identity();
        let list = list_reply_for_receipt(&identity, receipt, device, "notes", None);
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.list_reply = list;
            state.revoke_ok = true;
        }
        assert_eq!(
            fixture
                .coordinator
                .retry_forget_with_revoke(action)
                .await
                .unwrap(),
            ForgetProgress::Forgotten
        );
        assert_eq!(fixture.transport.call_count("revoke"), revokes_before + 1);
        assert_eq!(fixture.transport.last_revoke_receipt().unwrap(), receipt);
        assert_eq!(
            fixture.describe_via_store(action),
            ApprovalState::ForgottenRevoked
        );
        let calls_done = fixture.transport.calls().len();
        assert_eq!(
            fixture
                .coordinator
                .retry_forget_with_revoke(action)
                .await
                .unwrap(),
            ForgetProgress::Forgotten
        );
        assert_eq!(fixture.transport.calls().len(), calls_done);
        assert!(matches!(
            fixture.describe_via_store(other),
            ApprovalState::Remembered { .. }
        ));
        assert!(
            !fixture
                .vault
                .state
                .lock()
                .unwrap()
                .entries
                .contains_key(&action)
        );
    }

    #[tokio::test]
    async fn combined_forget_reconciles_lost_revoke_response_without_replaying_revoke() {
        let mut fixture = Fixture::new();
        let (action, receipt) = fixture.remember("notes").await;
        let device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        let token = match fixture
            .coordinator
            .begin_forget_with_revoke(action)
            .unwrap()
        {
            ForgetProgress::Pending {
                token: Some(token), ..
            } => token,
            other => panic!("expected pending, got {other:?}"),
        };
        let mut bridge = FakeBridgePurge::default();
        let completion = bridge.fence_and_purge(&token).unwrap();
        fixture
            .coordinator
            .acknowledge_forget_purge(action, &token, &completion)
            .unwrap();
        let identity = fixture.transport.identity();
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.list_reply = list_reply_for_receipt(&identity, receipt, device, "notes", None);
            state.revoke_lost = true;
        }
        let revokes_before = fixture.transport.call_count("revoke");
        assert!(matches!(
            fixture
                .coordinator
                .retry_forget_with_revoke(action)
                .await
                .unwrap(),
            ForgetProgress::Pending {
                local_purge_complete: true,
                hub_revoke_complete: false,
                ..
            }
        ));
        assert_eq!(fixture.transport.call_count("revoke"), revokes_before + 1);
        fixture.restart();
        assert_eq!(
            fixture
                .coordinator
                .retry_forget_with_revoke(action)
                .await
                .unwrap(),
            ForgetProgress::Forgotten
        );
        assert_eq!(fixture.transport.call_count("revoke"), revokes_before + 1);

        let (observed, observed_receipt) = fixture.remember("observed").await;
        let observed_device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        let observed_token = match fixture
            .coordinator
            .begin_forget_with_revoke(observed)
            .unwrap()
        {
            ForgetProgress::Pending {
                token: Some(token), ..
            } => token,
            other => panic!("expected pending, got {other:?}"),
        };
        let observed_completion = bridge.fence_and_purge(&observed_token).unwrap();
        fixture
            .coordinator
            .acknowledge_forget_purge(observed, &observed_token, &observed_completion)
            .unwrap();
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.list_reply = list_reply_for_receipt(
                &identity,
                observed_receipt,
                observed_device,
                "observed",
                Some("2026-12-31T00:00:00.000Z"),
            );
        }
        let revokes_before_observed = fixture.transport.call_count("revoke");
        assert_eq!(
            fixture
                .coordinator
                .retry_forget_with_revoke(observed)
                .await
                .unwrap(),
            ForgetProgress::Forgotten
        );
        assert_eq!(
            fixture.transport.call_count("revoke"),
            revokes_before_observed
        );
    }

    #[tokio::test]
    async fn combined_forget_offline_revoke_after_local_purge_retries_without_finalizing_early() {
        let mut fixture = Fixture::new();
        let (action, receipt) = fixture.remember("notes").await;
        let device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        let token = match fixture
            .coordinator
            .begin_forget_with_revoke(action)
            .unwrap()
        {
            ForgetProgress::Pending {
                token: Some(token), ..
            } => token,
            other => panic!("expected pending, got {other:?}"),
        };
        let mut bridge = FakeBridgePurge::default();
        let completion = bridge.fence_and_purge(&token).unwrap();
        fixture
            .coordinator
            .acknowledge_forget_purge(action, &token, &completion)
            .unwrap();
        let identity = fixture.transport.identity();
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.list_reply = list_reply_for_receipt(&identity, receipt, device, "notes", None);
            state.revoke_error = Some(LocalCallError::LocalUnavailable);
        }
        let revokes_before = fixture.transport.call_count("revoke");
        assert!(matches!(
            fixture
                .coordinator
                .retry_forget_with_revoke(action)
                .await
                .unwrap(),
            ForgetProgress::Pending {
                local_purge_complete: true,
                hub_revoke_complete: false,
                ..
            }
        ));
        assert_eq!(fixture.transport.call_count("revoke"), revokes_before + 1);
        assert_eq!(
            fixture.describe_via_store(action),
            ApprovalState::ForgetPendingRevoke {
                metadata: match fixture.describe_via_store(action) {
                    ApprovalState::ForgetPendingRevoke { metadata, .. } => metadata,
                    _ => unreachable!(),
                },
                receipt,
                purge_scope: token.scope().clone(),
                local_purge_complete: true,
                hub_revoke_complete: false,
            }
        );
        fixture.restart();
        fixture.transport.state.lock().unwrap().revoke_error = None;
        assert_eq!(
            fixture
                .coordinator
                .retry_forget_with_revoke(action)
                .await
                .unwrap(),
            ForgetProgress::Forgotten
        );
        assert_eq!(fixture.transport.call_count("revoke"), revokes_before + 2);
        assert_eq!(fixture.transport.last_revoke_receipt().unwrap(), receipt);
    }

    #[tokio::test]
    async fn combined_forget_hub_first_then_local_purge_needs_no_second_revoke_and_identity_changes_stop_network()
     {
        let mut fixture = Fixture::new();
        let (hub_first, receipt) = fixture.remember("notes").await;
        let device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        let token = match fixture
            .coordinator
            .begin_forget_with_revoke(hub_first)
            .unwrap()
        {
            ForgetProgress::Pending {
                token: Some(token), ..
            } => token,
            other => panic!("expected pending, got {other:?}"),
        };
        let identity = fixture.transport.identity();
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.list_reply = list_reply_for_receipt(&identity, receipt, device, "notes", None);
            state.revoke_ok = true;
        }
        assert!(matches!(
            fixture
                .coordinator
                .retry_forget_with_revoke(hub_first)
                .await
                .unwrap(),
            ForgetProgress::Pending {
                local_purge_complete: false,
                hub_revoke_complete: true,
                ..
            }
        ));
        fixture.restart();
        let calls_after_revoke = fixture.transport.calls().len();
        let mut bridge = FakeBridgePurge::default();
        let completion = bridge.fence_and_purge(&token).unwrap();
        assert_eq!(
            fixture
                .coordinator
                .acknowledge_forget_purge(hub_first, &token, &completion)
                .unwrap(),
            ForgetProgress::Forgotten
        );
        assert_eq!(fixture.transport.calls().len(), calls_after_revoke);

        let (identity_action, _) = fixture.remember("identity").await;
        let identity_token = match fixture
            .coordinator
            .begin_forget_with_revoke(identity_action)
            .unwrap()
        {
            ForgetProgress::Pending {
                token: Some(token), ..
            } => token,
            other => panic!("expected pending, got {other:?}"),
        };
        let identity_completion = bridge.fence_and_purge(&identity_token).unwrap();
        fixture
            .coordinator
            .acknowledge_forget_purge(identity_action, &identity_token, &identity_completion)
            .unwrap();
        let calls_before = fixture.transport.calls().len();
        fixture.transport.state.lock().unwrap().identity = Err(CoordinatorError::ConnectionChanged);
        assert_eq!(
            fixture
                .coordinator
                .retry_forget_with_revoke(identity_action)
                .await,
            Err(CoordinatorError::ConnectionChanged)
        );
        assert_eq!(fixture.transport.calls().len(), calls_before);
        assert!(matches!(
            fixture.describe_via_store(identity_action),
            ApprovalState::ForgetPendingRevoke {
                local_purge_complete: true,
                hub_revoke_complete: false,
                ..
            }
        ));
        fixture.transport.state.lock().unwrap().identity = Ok(VerifiedLocalIdentity {
            machine: identity.machine.clone(),
            installation: Uuid::new_v4(),
            profile_generation: identity.profile_generation,
        });
        assert_eq!(
            fixture
                .coordinator
                .retry_forget_with_revoke(identity_action)
                .await,
            Err(CoordinatorError::IdentityMismatch)
        );
        assert_eq!(fixture.transport.calls().len(), calls_before);
        fixture.transport.state.lock().unwrap().identity = Ok(identity.clone());
        let identity_receipt = fixture.transport.last_receipt().unwrap();
        let identity_device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.list_reply = list_reply_for_receipt(
                &identity,
                identity_receipt,
                identity_device,
                "identity",
                None,
            );
            state.revoke_ok = true;
        }
        assert_eq!(
            fixture
                .coordinator
                .retry_forget_with_revoke(identity_action)
                .await
                .unwrap(),
            ForgetProgress::Forgotten
        );
    }

    #[tokio::test]
    async fn combined_forget_reconciles_uncertain_commit_by_action_for_remembered_revoked_and_absent_hub_states()
     {
        async fn uncertain_offer(fixture: &mut Fixture) -> (Uuid, Uuid) {
            let offer = fixture
                .coordinator
                .review_module("notes".into(), "Notes".into())
                .await
                .unwrap();
            let device = fixture
                .transport
                .state
                .lock()
                .unwrap()
                .last_review_device
                .unwrap();
            fixture.transport.state.lock().unwrap().commit_error = Some(LocalCallError::Uncertain);
            assert_eq!(
                fixture
                    .coordinator
                    .confirm_review(offer.action)
                    .await
                    .unwrap(),
                CommitOutcome::Uncertain {
                    action: offer.action
                }
            );
            assert!(matches!(
                fixture.describe_via_store(offer.action),
                ApprovalState::UnconfirmedCommitAttempted(_)
            ));
            // Durable marker survives restart even though in-memory attempts do not.
            let commits_before = fixture.transport.call_count("commit");
            fixture.restart();
            assert_eq!(
                fixture.coordinator.confirm_review(offer.action).await,
                Err(CoordinatorError::ReviewAlreadyCommitted)
            );
            assert_eq!(fixture.transport.call_count("commit"), commits_before);
            (offer.action, device)
        }

        // Lost commit response, hub actually remembered: combined Forget adopts
        // exact receipt by action, revokes, and needs the local purge ack too.
        let mut fixture = Fixture::new();
        let (action, device) = uncertain_offer(&mut fixture).await;
        let identity = fixture.transport.identity();
        let receipt = Receipt {
            installation: identity.installation,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            action,
        };
        fixture.transport.state.lock().unwrap().last_receipt = Some(receipt);
        let pending = fixture
            .coordinator
            .begin_forget_with_revoke(action)
            .unwrap();
        assert!(matches!(
            pending,
            ForgetProgress::Pending {
                token: None,
                local_purge_complete: false,
                hub_revoke_complete: false
            }
        ));
        assert!(matches!(
            fixture.describe_via_store(action),
            ApprovalState::ForgetPendingCommit(_)
        ));
        assert!(
            !fixture
                .vault
                .state
                .lock()
                .unwrap()
                .entries
                .contains_key(&action)
        );
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.revoke_error = None;
            state.revoke_ok = true;
            state.list_reply = list_reply_for_receipt(&identity, receipt, device, "notes", None);
        }
        let revokes_before = fixture.transport.call_count("revoke");
        let adopted = fixture
            .coordinator
            .retry_forget_with_revoke(action)
            .await
            .unwrap();
        let token = match adopted {
            ForgetProgress::Pending {
                token: Some(token),
                local_purge_complete: false,
                hub_revoke_complete: true,
            } => token,
            other => panic!("expected adopted pending token, got {other:?}"),
        };
        assert_eq!(token.scope().approval, receipt.id);
        assert_eq!(token.scope().generation, receipt.generation);
        assert_eq!(fixture.transport.call_count("revoke"), revokes_before + 1);
        assert_eq!(fixture.transport.last_revoke_receipt().unwrap(), receipt);
        let mut bridge = FakeBridgePurge::default();
        let completion = bridge.fence_and_purge(&token).unwrap();
        assert_eq!(
            fixture
                .coordinator
                .acknowledge_forget_purge(action, &token, &completion)
                .unwrap(),
            ForgetProgress::Forgotten
        );
        assert_eq!(
            fixture.describe_via_store(action),
            ApprovalState::ForgottenRevoked
        );

        // Hub list already shows the matching uncertain commit revoked: adopt
        // receipt and complete without another revoke call.
        let mut fixture = Fixture::new();
        let (action, device) = uncertain_offer(&mut fixture).await;
        let identity = fixture.transport.identity();
        let receipt = Receipt {
            installation: identity.installation,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            action,
        };
        fixture
            .coordinator
            .begin_forget_with_revoke(action)
            .unwrap();
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.revoke_ok = true;
            state.list_reply = list_reply_for_receipt(
                &identity,
                receipt,
                device,
                "notes",
                Some("2026-12-31T00:00:00.000Z"),
            );
        }
        let revoked_before = fixture.transport.call_count("revoke");
        let adopted = fixture
            .coordinator
            .retry_forget_with_revoke(action)
            .await
            .unwrap();
        let token = match adopted {
            ForgetProgress::Pending {
                token: Some(token),
                local_purge_complete: false,
                hub_revoke_complete: true,
            } => token,
            other => panic!("expected revoked adoption, got {other:?}"),
        };
        assert_eq!(fixture.transport.call_count("revoke"), revoked_before);
        let completion = bridge.fence_and_purge(&token).unwrap();
        assert_eq!(
            fixture
                .coordinator
                .acknowledge_forget_purge(action, &token, &completion)
                .unwrap(),
            ForgetProgress::Forgotten
        );

        // Absent list, elapsed time, and empty in-memory tracking never prove
        // that a delayed commit cannot appear later. Keep durable pending with
        // authority retired and remote status unresolved; do not invent a
        // receipt/scope or report Forgotten.
        let mut fixture = Fixture::new();
        let (action, _) = uncertain_offer(&mut fixture).await;
        fixture
            .coordinator
            .begin_forget_with_revoke(action)
            .unwrap();
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.list_reply = ListReply {
                approvals: Vec::new(),
            };
        }
        let revokes_before = fixture.transport.call_count("revoke");
        for _ in 0..2 {
            let pending = fixture
                .coordinator
                .retry_forget_with_revoke(action)
                .await
                .unwrap();
            assert_eq!(
                pending,
                ForgetProgress::Pending {
                    token: None,
                    local_purge_complete: false,
                    hub_revoke_complete: false,
                }
            );
            assert!(pending.local_authority_retired());
            assert!(pending.remote_status_unresolved());
            assert!(matches!(
                fixture.describe_via_store(action),
                ApprovalState::ForgetPendingCommit(_)
            ));
        }
        assert_eq!(fixture.transport.call_count("revoke"), revokes_before);
    }

    #[tokio::test]
    async fn combined_forget_held_commit_and_absent_list_wait_for_late_commit_receipt() {
        let fixture = Fixture::new();
        let offer = fixture
            .coordinator
            .review_module("notes".into(), "Notes".into())
            .await
            .unwrap();
        let device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        let identity = fixture.transport.identity();
        let receipt = Receipt {
            installation: identity.installation,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            action: offer.action,
        };
        let (entered_tx, entered_rx) = oneshot::channel();
        let (response_tx, response_rx) = oneshot::channel();
        fixture.transport.state.lock().unwrap().commit_hold = Some(Hold {
            entered: Some(entered_tx),
            response: Some(response_rx),
        });
        let coordinator = fixture.coordinator.clone();
        let commit_task =
            tokio::spawn(async move { coordinator.confirm_review(offer.action).await });
        entered_rx.await.unwrap();
        let pending = fixture
            .coordinator
            .begin_forget_with_revoke(offer.action)
            .unwrap();
        assert!(matches!(
            pending,
            ForgetProgress::Pending {
                token: None,
                local_purge_complete: false,
                hub_revoke_complete: false
            }
        ));
        assert!(matches!(
            fixture.describe_via_store(offer.action),
            ApprovalState::ForgetPendingCommit(_)
        ));
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.list_reply = ListReply {
                approvals: Vec::new(),
            };
        }
        let revokes_before = fixture.transport.call_count("revoke");
        // An absent list while the commit can still arrive is not proof;
        // remain pending without inventing a receipt or completion.
        let still_pending = fixture
            .coordinator
            .retry_forget_with_revoke(offer.action)
            .await
            .unwrap();
        assert!(matches!(
            still_pending,
            ForgetProgress::Pending {
                token: None,
                local_purge_complete: false,
                hub_revoke_complete: false
            }
        ));
        assert!(matches!(
            fixture.describe_via_store(offer.action),
            ApprovalState::ForgetPendingCommit(_)
        ));
        assert_eq!(fixture.transport.call_count("revoke"), revokes_before);

        // The late commit response carries a successful receipt. It is adopted
        // into pending Forget, never remembered, and the commit caller is not
        // told the approval was restored.
        response_tx
            .send(Ok(CommitReply { receipt }))
            .expect("late commit response");
        assert_eq!(
            commit_task.await.unwrap(),
            Ok(CommitOutcome::ForgottenPending {
                action: offer.action
            })
        );
        assert!(matches!(
            fixture.describe_via_store(offer.action),
            ApprovalState::ForgetPendingRevoke {
                local_purge_complete: false,
                hub_revoke_complete: false,
                receipt: r,
                ..
            } if r == receipt
        ));
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.revoke_error = None;
            state.revoke_ok = true;
            state.list_reply = list_reply_for_receipt(&identity, receipt, device, "notes", None);
        }
        let revoked = fixture
            .coordinator
            .retry_forget_with_revoke(offer.action)
            .await
            .unwrap();
        let token = match revoked {
            ForgetProgress::Pending {
                token: Some(token),
                local_purge_complete: false,
                hub_revoke_complete: true,
            } => token,
            other => panic!("expected exact pending token after late commit, got {other:?}"),
        };
        let mut bridge = FakeBridgePurge::default();
        let completion = bridge.fence_and_purge(&token).unwrap();
        assert_eq!(
            fixture
                .coordinator
                .acknowledge_forget_purge(offer.action, &token, &completion)
                .unwrap(),
            ForgetProgress::Forgotten
        );
        assert_eq!(
            fixture.describe_via_store(offer.action),
            ApprovalState::ForgottenRevoked
        );
    }

    #[tokio::test]
    async fn combined_forget_delayed_server_commit_absent_list_stays_pending_until_receipt_visible()
    {
        let mut fixture = Fixture::new();
        let offer = fixture
            .coordinator
            .review_module("notes".into(), "Notes".into())
            .await
            .unwrap();
        let device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        let identity = fixture.transport.identity();
        fixture.transport.state.lock().unwrap().lose_commit_response = true;
        assert_eq!(
            fixture.coordinator.confirm_review(offer.action).await,
            Ok(CommitOutcome::Uncertain {
                action: offer.action
            })
        );
        assert_eq!(fixture.transport.call_count("commit"), 1);
        assert!(matches!(
            fixture.describe_via_store(offer.action),
            ApprovalState::UnconfirmedCommitAttempted(_)
        ));

        // Lost response and coordinator process restart: the server-side commit
        // is still delayed/not yet visible, and local memory has no commit task.
        fixture.restart();
        let pending = fixture
            .coordinator
            .begin_forget_with_revoke(offer.action)
            .unwrap();
        assert_eq!(
            pending,
            ForgetProgress::Pending {
                token: None,
                local_purge_complete: false,
                hub_revoke_complete: false,
            }
        );
        assert!(pending.local_authority_retired());
        assert!(pending.remote_status_unresolved());
        assert!(matches!(
            fixture.describe_via_store(offer.action),
            ApprovalState::ForgetPendingCommit(_)
        ));
        assert!(
            !fixture
                .vault
                .state
                .lock()
                .unwrap()
                .entries
                .contains_key(&offer.action)
        );
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.list_reply = ListReply {
                approvals: Vec::new(),
            };
        }
        let revokes_before = fixture.transport.call_count("revoke");
        let absent = fixture
            .coordinator
            .retry_forget_with_revoke(offer.action)
            .await
            .unwrap();
        assert_eq!(absent, pending);
        assert!(matches!(
            fixture.describe_via_store(offer.action),
            ApprovalState::ForgetPendingCommit(_)
        ));
        assert_eq!(fixture.transport.call_count("revoke"), revokes_before);

        // Changed local identity stops before list/revoke and preserves the
        // same durable pending state.
        let lists_before = fixture.transport.call_count("list");
        fixture.transport.set_identity(Ok(VerifiedLocalIdentity {
            machine: identity.machine.clone(),
            installation: Uuid::new_v4(),
            profile_generation: identity.profile_generation,
        }));
        assert_eq!(
            fixture
                .coordinator
                .retry_forget_with_revoke(offer.action)
                .await,
            Err(CoordinatorError::IdentityMismatch)
        );
        assert_eq!(fixture.transport.call_count("list"), lists_before);
        assert!(matches!(
            fixture.describe_via_store(offer.action),
            ApprovalState::ForgetPendingCommit(_)
        ));
        fixture.transport.set_identity(Ok(identity.clone()));

        // Only now does the delayed hub commit become visible. Reconciliation
        // adopts its exact receipt, revokes once, and requires exact purge ack.
        let receipt = fixture
            .transport
            .publish_delayed_commit(&identity, device, "notes");
        let adopted = fixture
            .coordinator
            .retry_forget_with_revoke(offer.action)
            .await
            .unwrap();
        let token = match adopted {
            ForgetProgress::Pending {
                token: Some(token),
                local_purge_complete: false,
                hub_revoke_complete: true,
            } => token,
            other => panic!("expected exact adopted pending token, got {other:?}"),
        };
        assert_eq!(token.action(), offer.action);
        assert_eq!(token.scope().approval, receipt.id);
        assert_eq!(token.scope().generation, receipt.generation);
        assert_eq!(fixture.transport.call_count("revoke"), revokes_before + 1);
        assert_eq!(fixture.transport.last_revoke_receipt().unwrap(), receipt);
        let mut bridge = FakeBridgePurge::default();
        let completion = bridge.fence_and_purge(&token).unwrap();
        assert_eq!(
            fixture
                .coordinator
                .acknowledge_forget_purge(offer.action, &token, &completion)
                .unwrap(),
            ForgetProgress::Forgotten
        );
        assert_eq!(
            fixture.describe_via_store(offer.action),
            ApprovalState::ForgottenRevoked
        );
        assert_eq!(fixture.transport.call_count("commit"), 1);
    }

    #[tokio::test]
    async fn concurrent_combined_retries_are_single_flight_and_issue_one_revoke() {
        let fixture = Fixture::new();
        let (action, receipt) = fixture.remember("notes").await;
        let device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        let token = match fixture
            .coordinator
            .begin_forget_with_revoke(action)
            .unwrap()
        {
            ForgetProgress::Pending {
                token: Some(token), ..
            } => token,
            other => panic!("expected exact pending token, got {other:?}"),
        };
        let mut bridge = FakeBridgePurge::default();
        let completion = bridge.fence_and_purge(&token).unwrap();
        fixture
            .coordinator
            .acknowledge_forget_purge(action, &token, &completion)
            .unwrap();
        let identity = fixture.transport.identity();
        let (entered_tx, entered_rx) = oneshot::channel();
        let (response_tx, response_rx) = oneshot::channel();
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.revoke_error = None;
            state.revoke_ok = true;
            state.list_reply = list_reply_for_receipt(&identity, receipt, device, "notes", None);
            state.list_hold = Some(Hold {
                entered: Some(entered_tx),
                response: Some(response_rx),
            });
        }
        let first = {
            let coordinator = fixture.coordinator.clone();
            tokio::spawn(async move { coordinator.retry_forget_with_revoke(action).await })
        };
        entered_rx.await.unwrap();
        let list_count_at_hold = fixture.transport.call_count("list");
        let second = {
            let coordinator = fixture.coordinator.clone();
            tokio::spawn(async move { coordinator.retry_forget_with_revoke(action).await })
        };
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(fixture.transport.call_count("list"), list_count_at_hold);
        assert!(
            response_tx
                .send(Ok(list_reply_for_receipt(
                    &identity, receipt, device, "notes", None,
                )))
                .is_ok()
        );
        assert_eq!(first.await.unwrap(), Ok(ForgetProgress::Forgotten));
        assert_eq!(second.await.unwrap(), Ok(ForgetProgress::Forgotten));
        assert_eq!(fixture.transport.call_count("list"), list_count_at_hold);
        assert_eq!(fixture.transport.call_count("revoke"), 1);
    }

    #[tokio::test]
    async fn combined_forget_save_failure_retires_in_process_and_retries_after_restart_without_resurrection()
     {
        let mut fixture = Fixture::new();
        let (action, _) = fixture.remember("notes").await;
        fixture.persistence.0.lock().unwrap().fail_save = true;
        assert!(matches!(
            fixture.coordinator.begin_forget_with_revoke(action),
            Err(CoordinatorError::Store(ApprovalError::StorageUnavailable))
        ));
        // The durable file still holds Remembered because save failed, the
        // credential remains, but in-process authority is already retired.
        assert!(matches!(
            fixture.describe_via_store(action),
            ApprovalState::Remembered { .. }
        ));
        assert!(
            fixture
                .vault
                .state
                .lock()
                .unwrap()
                .entries
                .contains_key(&action)
        );
        assert!(matches!(
            fixture
                .coordinator
                .request_renewal(action, WindowIntentId::new())
                .await,
            Err(CoordinatorError::Store(ApprovalError::Retired))
        ));
        assert_eq!(fixture.transport.call_count("list"), 0);
        assert_eq!(fixture.transport.call_count("revoke"), 0);

        // After restart the unchanged durable Remembered slot is retried only
        // by explicit Forget again; clearing the save failure persists intent.
        fixture.restart();
        fixture.persistence.0.lock().unwrap().fail_save = false;
        let token = match fixture
            .coordinator
            .begin_forget_with_revoke(action)
            .unwrap()
        {
            ForgetProgress::Pending {
                token: Some(token), ..
            } => token,
            other => panic!("expected exact pending token, got {other:?}"),
        };
        assert_eq!(token.action(), action);
        assert!(matches!(
            fixture.describe_via_store(action),
            ApprovalState::ForgetPendingRevoke { .. }
        ));
        assert!(
            !fixture
                .vault
                .state
                .lock()
                .unwrap()
                .entries
                .contains_key(&action)
        );

        // In-process retry after a failed earlier save also resumes cleanly.
        let (other, _) = fixture.remember("other").await;
        fixture.persistence.0.lock().unwrap().fail_save = true;
        assert!(matches!(
            fixture.coordinator.begin_forget_with_revoke(other),
            Err(CoordinatorError::Store(ApprovalError::StorageUnavailable))
        ));
        fixture.persistence.0.lock().unwrap().fail_save = false;
        assert!(matches!(
            fixture.coordinator.begin_forget_with_revoke(other),
            Ok(ForgetProgress::Pending { token: Some(_), .. })
        ));
    }

    #[tokio::test]
    async fn legacy_local_only_completion_is_distinguishable_and_old_pending_upgrades() {
        let fixture = Fixture::new();
        let (legacy_done, _) = fixture.remember("legacy-done").await;
        let (legacy_pending, legacy_receipt) = fixture.remember("legacy-pending").await;
        {
            let mut state = fixture.coordinator.state.lock().unwrap();
            let token = match state.store.begin_forget(legacy_done).unwrap() {
                ForgetBegin::PurgePending(token) => token,
                other => panic!("expected old local pending, got {other:?}"),
            };
            let mut bridge = FakeBridgePurge::default();
            let completion = bridge.fence_and_purge(&token).unwrap();
            state.store.finalize_forget(&token, &completion).unwrap();
            let _ = state.store.begin_forget(legacy_pending).unwrap();
        }
        assert_eq!(
            fixture.describe_via_store(legacy_done),
            ApprovalState::ForgottenLocalOnly
        );
        let calls_before = fixture.transport.calls().len();
        assert_eq!(
            fixture
                .coordinator
                .retry_forget_with_revoke(legacy_done)
                .await,
            Err(CoordinatorError::Store(ApprovalError::ForgottenLocalOnly))
        );
        assert_eq!(fixture.transport.calls().len(), calls_before);

        // Old pending tombstone retains hub metadata/receipt/scope, so explicit
        // combined retry upgrades it conservatively and requires both halves.
        let upgraded = fixture
            .coordinator
            .retry_forget_with_revoke(legacy_pending)
            .await
            .unwrap();
        let token = match upgraded {
            ForgetProgress::Pending {
                token: Some(token),
                local_purge_complete: false,
                hub_revoke_complete: false,
            } => token,
            other => panic!("expected upgraded exact pending token, got {other:?}"),
        };
        assert!(matches!(
            fixture.describe_via_store(legacy_pending),
            ApprovalState::ForgetPendingRevoke {
                local_purge_complete: false,
                hub_revoke_complete: false,
                receipt: r,
                ..
            } if r == legacy_receipt
        ));
        let device = fixture
            .transport
            .state
            .lock()
            .unwrap()
            .last_review_device
            .unwrap();
        let identity = fixture.transport.identity();
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.list_error = None;
            state.revoke_error = None;
            state.revoke_ok = true;
            state.list_reply =
                list_reply_for_receipt(&identity, legacy_receipt, device, "legacy-pending", None);
        }
        let mut bridge = FakeBridgePurge::default();
        let completion = bridge.fence_and_purge(&token).unwrap();
        assert!(matches!(
            fixture
                .coordinator
                .acknowledge_forget_purge(legacy_pending, &token, &completion)
                .unwrap(),
            ForgetProgress::Pending {
                local_purge_complete: true,
                hub_revoke_complete: false,
                ..
            }
        ));
        assert_eq!(
            fixture
                .coordinator
                .retry_forget_with_revoke(legacy_pending)
                .await
                .unwrap(),
            ForgetProgress::Forgotten
        );
        assert_eq!(
            fixture.describe_via_store(legacy_pending),
            ApprovalState::ForgottenRevoked
        );
        assert_eq!(fixture.transport.call_count("revoke"), 1);
    }

    #[tokio::test]
    #[ignore = "requires a disposable ORQELLA_TEST_DAEMON_URL, ORQELLA_TEST_BOOTSTRAP_TOKEN, ORQELLA_TEST_MODULE, ORQELLA_TEST_MACHINE"]
    async fn disposable_real_daemon_local_coordinator_journey() {
        let base = std::env::var("ORQELLA_TEST_DAEMON_URL").unwrap();
        let bootstrap = std::env::var("ORQELLA_TEST_BOOTSTRAP_TOKEN").unwrap();
        let module = std::env::var("ORQELLA_TEST_MODULE").unwrap();
        let machine = std::env::var("ORQELLA_TEST_MACHINE").unwrap();
        let client = build_local_client().unwrap();
        let identity_reply = fetch_local_identity(&client, &base, &bootstrap)
            .await
            .unwrap();
        assert_eq!(identity_reply.machine, machine);
        let identity = VerifiedLocalIdentity {
            machine,
            installation: identity_reply.installation,
            profile_generation: 1,
        };
        let snapshot = Arc::new(StdMutex::new(LocalConnectionSnapshot {
            profile_generation: 1,
            connection_epoch: 1,
            kind: ConnectionKind::Local,
            machine: Some(identity.machine.clone()),
        }));
        let probe = StaticProbe {
            snapshot,
            identity: identity.clone(),
        };
        let fixed_base = base.clone();
        let fixed_bootstrap = bootstrap.clone();
        let transport = LocalDaemonTransport::new(
            probe,
            move || fixed_base.clone(),
            move || Some(fixed_bootstrap.clone()),
        )
        .unwrap();
        let events = Arc::new(StdMutex::new(Vec::new()));
        let vault = FakeVault::new(events);
        let coordinator = Arc::new(
            ApprovalCoordinator::open_with(FakePersistence::new(), vault, transport).unwrap(),
        );
        let offer = coordinator
            .review_module(module.clone(), "Disposable Probe".into())
            .await
            .unwrap();
        assert_eq!(offer.module_id, module);
        assert_eq!(
            coordinator.confirm_review(offer.action).await.unwrap(),
            CommitOutcome::Remembered {
                action: offer.action
            }
        );
        let intent = WindowIntentId::new();
        let grant = coordinator
            .request_renewal(offer.action, intent)
            .await
            .unwrap();
        assert_eq!(grant.action(), offer.action);
        assert_eq!(grant.destination(), &Destination::Module { id: module });
        assert!(grant.is_valid());
        assert!(valid_grant_origin(grant.origin()));
        let redemption = coordinator
            .consume_renewal_grant(&grant, intent)
            .await
            .unwrap();
        assert!(valid_hex_component(redemption.native_redemption_code(), 32));
        assert!(!format!("{redemption:?}").contains(redemption.native_redemption_code()));
        assert_eq!(
            coordinator
                .consume_renewal_grant(&grant, intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantConsumed)
        );
        // Coordinator-owned host redemption against the real disposable daemon:
        // one cookie-free redemption, exact candidate proof, no replay.
        let host_intent = WindowIntentId::new();
        let host_grant = coordinator
            .request_renewal(offer.action, host_intent)
            .await
            .unwrap();
        let lease = coordinator
            .redeem_renewal_for_host(&host_grant, host_intent)
            .await
            .unwrap();
        assert_eq!(lease.hub(), host_grant.hub());
        assert_eq!(lease.device(), host_grant.device());
        assert_eq!(lease.destination(), host_grant.destination());
        assert_eq!(lease.receipt(), host_grant.receipt);
        assert_eq!(lease.window_intent(), host_intent);
        assert_eq!(lease.connection_generation(), identity.profile_generation);
        assert_eq!(lease.purge_scope().installation, identity.installation);
        assert_eq!(lease.purge_scope().device, host_grant.device());
        assert_eq!(lease.purge_scope().destination, *host_grant.destination());
        assert!(valid_digest(lease.owner()));
        assert!(valid_digest(lease.binding()));
        assert!(valid_session_revision(lease.session_revision()));
        assert!(
            lease
                .native_page_cookie()
                .starts_with("orqella_app_access=")
        );
        let debug = format!("{lease:?}");
        assert!(!debug.contains("orqella_app_access"));
        assert_eq!(
            coordinator
                .redeem_renewal_for_host(&host_grant, host_intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantConsumed)
        );
        assert_eq!(
            coordinator.reconcile_approval(offer.action).await.unwrap(),
            CoordinatorReconcile::Remembered
        );
        coordinator.revoke_server(offer.action).await.unwrap();
        assert!(matches!(
            coordinator.reconcile_approval(offer.action).await.unwrap(),
            CoordinatorReconcile::Revoked(ForgetBegin::PurgePending(_))
        ));
        // Local Forget only retains the pending token; no checkpoint bridge completes it.
        assert!(matches!(
            coordinator.forget(offer.action).unwrap(),
            ForgetBegin::PurgePending(_)
        ));
    }

    #[tokio::test]
    #[ignore = "requires a disposable ORQELLA_TEST_DAEMON_URL, ORQELLA_TEST_BOOTSTRAP_TOKEN, ORQELLA_TEST_MODULE, ORQELLA_TEST_MACHINE"]
    async fn disposable_real_daemon_scoped_host_transport_uses_sealed_page_proof() {
        use crate::scoped_host::dispatch::{
            CandidateProofEndpoint, DispatchCancelled, DispatchRequest,
        };
        use crate::scoped_host::owner::ScopedHostOwner;
        use crate::scoped_host::transport::{HostEndpoint, ModuleEndpoint, ScopedHttpRequest};
        use crate::scoped_host::{
            HostCasConfirmation, HostCasOutcome, LeaseUse, WindowBinding, WindowState,
        };

        let base = std::env::var("ORQELLA_TEST_DAEMON_URL").unwrap();
        let bootstrap = std::env::var("ORQELLA_TEST_BOOTSTRAP_TOKEN").unwrap();
        let module = std::env::var("ORQELLA_TEST_MODULE").unwrap();
        let machine = std::env::var("ORQELLA_TEST_MACHINE").unwrap();
        let client = build_local_client().unwrap();
        let identity_reply = fetch_local_identity(&client, &base, &bootstrap)
            .await
            .unwrap();
        assert_eq!(identity_reply.machine, machine);
        let identity = VerifiedLocalIdentity {
            machine: machine.clone(),
            installation: identity_reply.installation,
            profile_generation: 1,
        };
        let snapshot = Arc::new(StdMutex::new(LocalConnectionSnapshot {
            profile_generation: 1,
            connection_epoch: 1,
            kind: ConnectionKind::Local,
            machine: Some(identity.machine.clone()),
        }));
        let probe = StaticProbe { snapshot, identity };
        let fixed_base = base.clone();
        let fixed_bootstrap = bootstrap.clone();
        let transport = LocalDaemonTransport::new(
            probe,
            move || fixed_base.clone(),
            move || Some(fixed_bootstrap.clone()),
        )
        .unwrap();
        let events = Arc::new(StdMutex::new(Vec::new()));
        let vault = FakeVault::new(events);
        let coordinator = Arc::new(
            ApprovalCoordinator::open_with(FakePersistence::new(), vault, transport).unwrap(),
        );
        let offer = coordinator
            .review_module(module.clone(), "Disposable Transport Probe".into())
            .await
            .unwrap();
        assert_eq!(
            coordinator.confirm_review(offer.action).await.unwrap(),
            CommitOutcome::Remembered {
                action: offer.action
            }
        );
        let owner = ScopedHostOwner::new_with_new_registry(coordinator.clone()).unwrap();
        let intent = WindowIntentId::new();
        let grant = owner.request_renewal(offer.action, intent).await.unwrap();
        let lease = owner.redeem_renewal_for_host(&grant, intent).await.unwrap();
        let revision = lease.session_revision().to_owned();
        let binding = WindowBinding::from_lease(&lease);
        owner.open_window(intent, binding).unwrap();
        let attempt = owner.prepare_candidate(intent, lease).await.unwrap();
        owner.mark_host_ready(intent).unwrap();
        owner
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
            .await
            .unwrap();
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Active
        );

        // Real disposable Core scoped page request with the sealed page cookie,
        // page host and revision. A missing/wrong credential or revision is
        // denied by Core before this 200 page body is returned.
        let module_auth = owner
            .authorize_request(intent, LeaseUse::Module)
            .await
            .unwrap();
        let permit = owner
            .begin_dispatch(&module_auth, DispatchRequest::active_module(None))
            .await
            .unwrap();
        let exchange = owner
            .send_http(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: ModuleEndpoint::Page {
                        relative_path: String::new(),
                        query: None,
                    },
                    body: None,
                },
            )
            .await
            .unwrap();
        let (head, body) = owner
            .collect_bounded(exchange, 2 * 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(head.status(), 200);
        assert!(!body.is_empty());
        assert_eq!(owner.dispatch_permit_count(intent), 0);

        // Active Host API proof request carries the exact revision.
        let host_auth = owner
            .authorize_request(intent, LeaseUse::Host)
            .await
            .unwrap();
        let permit = owner
            .begin_dispatch(
                &host_auth,
                DispatchRequest::active_host(Some(revision.as_str())),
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
        let (head, body) = owner.collect_bounded(exchange, 64 * 1024).await.unwrap();
        assert_eq!(head.status(), 200);
        let info: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(info["config"]["machine_id"], machine.as_str());
        assert_eq!(owner.dispatch_permit_count(intent), 0);

        // Real scoped module inventory/access revision, RPC POST, and
        // module-access required-after query against Core's actual parser.
        let permit = owner
            .begin_dispatch(
                &host_auth,
                DispatchRequest::active_host(Some(revision.as_str())),
            )
            .await
            .unwrap();
        let exchange = owner
            .send_http(
                permit,
                ScopedHttpRequest::Host {
                    endpoint: HostEndpoint::Modules,
                    body: None,
                },
            )
            .await
            .unwrap();
        let (head, body) = owner.collect_bounded(exchange, 512 * 1024).await.unwrap();
        assert_eq!(head.status(), 200);
        let rows: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == module.as_str())
            .expect("real module row");
        let instance_id = row["instance_id"].as_str().unwrap().to_owned();
        let grant_ids = row["grant_ids"].clone();
        let access_revision: Uuid = serde_json::from_value(row["access_revision"].clone()).unwrap();
        assert!(!access_revision.is_nil());

        let rpc_body = serde_json::to_vec(&serde_json::json!({
            "method": "module.info",
            "params": {},
            "instance_id": instance_id,
            "grant_ids": grant_ids
        }))
        .unwrap();
        let module_auth = owner
            .authorize_request(intent, LeaseUse::Module)
            .await
            .unwrap();
        let permit = owner
            .begin_dispatch(
                &module_auth,
                DispatchRequest::active_module(Some(revision.as_str())),
            )
            .await
            .unwrap();
        let exchange = owner
            .send_http(
                permit,
                ScopedHttpRequest::Module {
                    endpoint: ModuleEndpoint::Rpc,
                    body: Some(rpc_body),
                },
            )
            .await
            .unwrap();
        let (head, body) = owner.collect_bounded(exchange, 64 * 1024).await.unwrap();
        assert_eq!(head.status(), 200);
        let rpc: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(rpc["ok"], true);
        assert_eq!(rpc["result"]["id"], module.as_str());

        let permit = owner
            .begin_dispatch(
                &host_auth,
                DispatchRequest::active_host(Some(revision.as_str())),
            )
            .await
            .unwrap();
        let exchange = owner
            .send_http(
                permit,
                ScopedHttpRequest::Host {
                    endpoint: HostEndpoint::ModuleAccess {
                        after: access_revision,
                    },
                    body: None,
                },
            )
            .await
            .unwrap();
        let (head, body) = tokio::time::timeout(
            Duration::from_secs(5),
            owner.collect_bounded(exchange, 4096),
        )
        .await
        .expect("bounded module-access wait")
        .unwrap();
        assert_eq!(head.status(), 200);
        let access: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            serde_json::from_value::<Uuid>(access["revision"].clone()).unwrap(),
            access_revision
        );

        // Candidate-proof read-only transport route against the actual module
        // fixture using a fresh sealed proof lease and exact revision.
        let candidate_intent = WindowIntentId::new();
        let grant = owner
            .request_renewal(offer.action, candidate_intent)
            .await
            .unwrap();
        let lease = owner
            .redeem_renewal_for_host(&grant, candidate_intent)
            .await
            .unwrap();
        let candidate_revision = lease.session_revision().to_owned();
        let binding = WindowBinding::from_lease(&lease);
        owner.open_window(candidate_intent, binding).unwrap();
        let _attempt = owner
            .prepare_candidate(candidate_intent, lease)
            .await
            .unwrap();
        let candidate_auth = owner
            .authorize_request(candidate_intent, LeaseUse::Host)
            .await
            .unwrap();
        let recovery_body = serde_json::to_vec(&serde_json::json!({
            "target": {"node": "local", "machine": machine, "module": module},
            "expected": {"instance": instance_id, "grants": grant_ids}
        }))
        .unwrap();
        let permit = owner
            .begin_dispatch(
                &candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::ModuleRecovery,
                    Some(candidate_revision.as_str()),
                ),
            )
            .await
            .unwrap();
        let exchange = owner
            .send_http(
                permit,
                ScopedHttpRequest::CandidateProof {
                    endpoint: CandidateProofEndpoint::ModuleRecovery,
                    body: Some(recovery_body),
                },
            )
            .await
            .unwrap();
        let (head, body) = owner.collect_bounded(exchange, 64 * 1024).await.unwrap();
        assert_eq!(head.status(), 200);
        let recovery: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(recovery["owner"].as_str().is_some());
        assert!(recovery["binding"].as_str().is_some());
        assert!(recovery["purgeScope"].is_object());

        // A real Core module-access long-poll (bounded internally to ~2s) is
        // cancelled promptly by an owner authoritative connection event.
        let permit = owner
            .begin_dispatch(
                &host_auth,
                DispatchRequest::active_host(Some(revision.as_str())),
            )
            .await
            .unwrap();
        let send = owner.send_http(
            permit,
            ScopedHttpRequest::Host {
                endpoint: HostEndpoint::ModuleAccess {
                    after: access_revision,
                },
                body: None,
            },
        );
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            owner.connection_changed();
        };
        let (result, ()) =
            tokio::time::timeout(Duration::from_secs(1), async { tokio::join!(send, cancel) })
                .await
                .expect("real module-access wait must cancel promptly on owner event");
        assert!(matches!(
            result,
            Err(crate::scoped_host::transport::ScopedHttpError::Cancelled(
                DispatchCancelled::Fenced
            ))
        ));
        assert_eq!(owner.dispatch_permit_count(intent), 0);
    }

    #[tokio::test]
    async fn renewal_grant_is_single_use_and_invalidated_by_forget_profile_and_expiry() {
        // Wrong window does not consume the grant; correct consumption is single-use.
        let fixture = Fixture::new();
        let (action, _) = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let grant = fixture
            .coordinator
            .request_renewal(action, intent)
            .await
            .unwrap();
        assert_eq!(
            fixture
                .coordinator
                .consume_renewal_grant(&grant, WindowIntentId::new())
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantWindowMismatch)
        );
        let redemption = fixture
            .coordinator
            .consume_renewal_grant(&grant, intent)
            .await
            .unwrap();
        assert_eq!(redemption.action(), action);
        assert_eq!(redemption.window_intent(), intent);
        assert_eq!(redemption.native_redemption_code(), "b".repeat(32));
        assert!(!format!("{redemption:?}").contains(&"b".repeat(32)));
        assert_eq!(
            fixture
                .coordinator
                .consume_renewal_grant(&grant, intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantConsumed)
        );

        // Local Forget invalidates an already-issued grant at consumption.
        let fixture = Fixture::new();
        let (action, _) = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let grant = fixture
            .coordinator
            .request_renewal(action, intent)
            .await
            .unwrap();
        assert!(matches!(
            fixture.coordinator.forget(action).unwrap(),
            ForgetBegin::PurgePending(_)
        ));
        assert!(matches!(
            fixture
                .coordinator
                .consume_renewal_grant(&grant, intent)
                .await,
            Err(CoordinatorError::Store(
                ApprovalError::Forgotten | ApprovalError::Stale
            ))
        ));

        // Profile/connection generation change invalidates a held valid grant.
        let fixture = Fixture::new();
        let (action, _) = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let grant = fixture
            .coordinator
            .request_renewal(action, intent)
            .await
            .unwrap();
        let mut next_identity = fixture.transport.identity();
        next_identity.profile_generation = 2;
        fixture.transport.set_identity(Ok(next_identity));
        fixture.transport.set_snapshot(test_snapshot(2));
        assert_eq!(
            fixture
                .coordinator
                .consume_renewal_grant(&grant, intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::ConnectionChanged)
        );

        // Expired grant is rejected even before fresh identity work.
        let fixture = Fixture::new();
        let (action, _) = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let mut grant = fixture
            .coordinator
            .request_renewal(action, intent)
            .await
            .unwrap();
        grant.deadline = Instant::now() - Duration::from_secs(1);
        assert_eq!(
            fixture
                .coordinator
                .consume_renewal_grant(&grant, intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantExpired)
        );

        // Expiry starts before the renew request: a delayed response beyond its
        // TTL does not produce a valid grant on response arrival.
        let fixture = Fixture::new();
        let (action, _) = fixture.remember("notes").await;
        let (entered_tx, entered_rx) = oneshot::channel();
        let (response_tx, response_rx) = oneshot::channel();
        {
            let mut state = fixture.transport.state.lock().unwrap();
            state.renew_reply.expires_in_secs = 1;
            state.renew_hold = Some(Hold {
                entered: Some(entered_tx),
                response: Some(response_rx),
            });
        }
        let coordinator = fixture.coordinator.clone();
        let renew = tokio::spawn(async move {
            coordinator
                .request_renewal(action, WindowIntentId::new())
                .await
        });
        entered_rx.await.unwrap();
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        let mut delayed_reply = default_renew_reply();
        delayed_reply.expires_in_secs = 1;
        let _ = response_tx.send(Ok(delayed_reply));
        assert_eq!(
            renew.await.unwrap().map(|_| ()),
            Err(CoordinatorError::GrantExpired)
        );
    }

    #[tokio::test]
    async fn production_transport_recovers_stale_home_session_without_replaying_writes() {
        let installation = Uuid::new_v4();
        let identity = VerifiedLocalIdentity {
            machine: "studio".into(),
            installation,
            profile_generation: 1,
        };
        let (server_state, base, handle) = start_test_server(installation).await;
        let snapshot = Arc::new(StdMutex::new(test_snapshot(1)));
        let probe = StaticProbe { snapshot, identity };
        let transport = LocalDaemonTransport::new(
            probe,
            move || base.clone(),
            || Some("bootstrap-token".into()),
        )
        .unwrap();
        let events = Arc::new(StdMutex::new(Vec::new()));
        let vault = FakeVault::new(events);
        let coordinator = Arc::new(
            ApprovalCoordinator::open_with(FakePersistence::new(), vault, transport).unwrap(),
        );
        let offer = coordinator
            .review_module("notes".into(), "Notes".into())
            .await
            .unwrap();
        assert_eq!(
            coordinator.confirm_review(offer.action).await.unwrap(),
            CommitOutcome::Remembered {
                action: offer.action
            }
        );
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 1);

        // Policy denial (403) must not discard the valid cached Home session.
        server_state.lock().unwrap().policy_deny = true;
        assert_eq!(
            coordinator.revoke_server(offer.action).await,
            Err(CoordinatorError::Denied)
        );
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 1);
        server_state.lock().unwrap().policy_deny = false;
        coordinator.revoke_server(offer.action).await.unwrap();
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 1);

        // Invalid session (401) on a write clears the cache but never retries
        // the write in the same call; the next explicit attempt bootstraps fresh.
        let revokes_before = server_state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.path == "/api/v1/views/approvals/revoke")
            .count();
        server_state.lock().unwrap().active_cookie = "orqella_session=expired".into();
        assert_eq!(
            coordinator.revoke_server(offer.action).await,
            Err(CoordinatorError::HomeSessionInvalid)
        );
        let revokes_after = {
            let state = server_state.lock().unwrap();
            assert_eq!(state.bootstrap_count, 1);
            state
                .calls
                .iter()
                .filter(|call| call.path == "/api/v1/views/approvals/revoke")
                .count()
        };
        assert_eq!(revokes_after, revokes_before + 1);
        coordinator.revoke_server(offer.action).await.unwrap();
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 2);

        // Revision invalidation on a safe list read may refresh once and recover.
        server_state.lock().unwrap().active_revision = "b".repeat(64);
        assert!(matches!(
            coordinator.reconcile_approval(offer.action).await.unwrap(),
            CoordinatorReconcile::Revoked(ForgetBegin::PurgePending(_))
        ));
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 3);

        // Commit with an invalid session is attempted once only, with no replay.
        let offer = coordinator
            .review_module("second".into(), "Second".into())
            .await
            .unwrap();
        let commits_before = server_state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.path == "/api/v1/views/approvals/commit")
            .count();
        server_state.lock().unwrap().active_cookie = "orqella_session=expired-commit".into();
        assert_eq!(
            coordinator.confirm_review(offer.action).await,
            Err(CoordinatorError::HomeSessionInvalid)
        );
        let commits_after = {
            let state = server_state.lock().unwrap();
            assert_eq!(state.bootstrap_count, 3);
            state
                .calls
                .iter()
                .filter(|call| call.path == "/api/v1/views/approvals/commit")
                .count()
        };
        assert_eq!(commits_after, commits_before + 1);
        // A subsequent explicit review recovers using fresh bootstrap.
        let recovered = coordinator
            .review_module("third".into(), "Third".into())
            .await
            .unwrap();
        assert_eq!(recovered.module_id, "third");
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 4);
        handle.abort();
    }

    #[tokio::test]
    async fn production_transport_handles_installation_replacement_lifetime_and_concurrent_cache() {
        // Installation replacement with the same profile generation uses a new
        // cache identity and fresh Home bootstrap.
        let installation = Uuid::new_v4();
        let (server_state, base, handle) = start_test_server(installation).await;
        let identity = VerifiedLocalIdentity {
            machine: "studio".into(),
            installation,
            profile_generation: 1,
        };
        let transport = LocalDaemonTransport::new(
            StaticProbe {
                snapshot: Arc::new(StdMutex::new(test_snapshot(1))),
                identity: identity.clone(),
            },
            {
                let base = base.clone();
                move || base.clone()
            },
            || Some("bootstrap-token".into()),
        )
        .unwrap();
        transport.list(&identity).await.unwrap();
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 1);
        let replacement = VerifiedLocalIdentity {
            machine: "studio".into(),
            installation: Uuid::new_v4(),
            profile_generation: 1,
        };
        transport.list(&replacement).await.unwrap();
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 2);
        handle.abort();

        // Session lifetime (Max-Age=0) forces re-bootstrap on next request.
        let installation = Uuid::new_v4();
        let (server_state, base, handle) = start_test_server(installation).await;
        server_state.lock().unwrap().max_age_secs = 0;
        let identity = VerifiedLocalIdentity {
            machine: "studio".into(),
            installation,
            profile_generation: 1,
        };
        let transport = LocalDaemonTransport::new(
            StaticProbe {
                snapshot: Arc::new(StdMutex::new(test_snapshot(1))),
                identity: identity.clone(),
            },
            {
                let base = base.clone();
                move || base.clone()
            },
            || Some("bootstrap-token".into()),
        )
        .unwrap();
        transport.list(&identity).await.unwrap();
        transport.list(&identity).await.unwrap();
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 2);
        handle.abort();

        // Concurrent old response vs newer cached session: old 401 must not
        // clear the replacement cache or loop bootstrap.
        let installation = Uuid::new_v4();
        let (server_state, base, handle) = start_test_server(installation).await;
        let identity = VerifiedLocalIdentity {
            machine: "studio".into(),
            installation,
            profile_generation: 1,
        };
        let transport = Arc::new(
            LocalDaemonTransport::new(
                StaticProbe {
                    snapshot: Arc::new(StdMutex::new(test_snapshot(1))),
                    identity: identity.clone(),
                },
                {
                    let base = base.clone();
                    move || base.clone()
                },
                || Some("bootstrap-token".into()),
            )
            .unwrap(),
        );
        transport.list(&identity).await.unwrap();
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 1);
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        server_state.lock().unwrap().hold_list = Some(ListHold {
            cookie: "orqella_session=home-cookie".into(),
            entered: Some(entered_tx),
            release: Some(release_rx),
        });
        let old_transport = transport.clone();
        let old_identity = identity.clone();
        let old = tokio::spawn(async move { old_transport.list(&old_identity).await });
        entered_rx.await.unwrap();
        server_state.lock().unwrap().active_cookie = "orqella_session=expired".into();
        // Second request uses the old cookie, sees 401, refreshes once to home-2.
        transport.list(&identity).await.unwrap();
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 2);
        let _ = release_tx.send(());
        old.await.unwrap().unwrap();
        // The old response invalidated only its old entry; the newer cache is
        // retained and reused without another bootstrap.
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 2);
        transport.list(&identity).await.unwrap();
        assert_eq!(server_state.lock().unwrap().bootstrap_count, 2);
        handle.abort();
    }

    #[tokio::test]
    async fn consumed_grant_ids_prune_only_after_deadline_and_concurrent_consume_is_single_use() {
        let clock = Arc::new(StdMutex::new(Instant::now()));
        let fixture = fixture_with_clock(clock.clone());
        let (action, _) = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let base = Instant::now();
        *clock.lock().unwrap() = base;
        let grant = fixture
            .coordinator
            .request_renewal(action, intent)
            .await
            .unwrap();
        assert_eq!(
            grant.deadline(),
            base + Duration::from_secs(MAX_GRANT_TTL_SECS)
        );
        let _ = fixture
            .coordinator
            .consume_renewal_grant(&grant, intent)
            .await
            .unwrap();
        assert_eq!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .consumed_grants
                .len(),
            1
        );
        // During validity the consumed ID must remain so replay is rejected.
        *clock.lock().unwrap() = grant.deadline() - Duration::from_secs(1);
        assert_eq!(
            fixture
                .coordinator
                .consume_renewal_grant(&grant, intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantConsumed)
        );
        assert_eq!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .consumed_grants
                .len(),
            1
        );
        // After the recorded deadline the ID is pruned; replay remains expired.
        *clock.lock().unwrap() = grant.deadline() + Duration::from_secs(1);
        assert_eq!(
            fixture
                .coordinator
                .consume_renewal_grant(&grant, intent)
                .await
                .map(|_| ()),
            Err(CoordinatorError::GrantExpired)
        );
        assert!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .consumed_grants
                .is_empty()
        );

        // Concurrent consumption of the same grant has exactly one winner.
        let fixture = Fixture::new();
        let (action, _) = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let grant = fixture
            .coordinator
            .request_renewal(action, intent)
            .await
            .unwrap();
        let (first, second) = tokio::join!(
            fixture.coordinator.consume_renewal_grant(&grant, intent),
            fixture.coordinator.consume_renewal_grant(&grant, intent)
        );
        let successes = [first.is_ok(), second.is_ok()]
            .into_iter()
            .filter(|ok| *ok)
            .count();
        assert_eq!(successes, 1);
        let loser = if first.is_err() { first } else { second };
        assert_eq!(loser.map(|_| ()), Err(CoordinatorError::GrantConsumed));
        assert_eq!(
            fixture
                .coordinator
                .state
                .lock()
                .unwrap()
                .consumed_grants
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn production_transport_accepts_core_bounded_large_list_and_rejects_oversized() {
        let installation = Uuid::new_v4();
        let identity = VerifiedLocalIdentity {
            machine: "studio".into(),
            installation,
            profile_generation: 1,
        };
        let (server_state, base, handle) = start_test_server(installation).await;
        let transport = LocalDaemonTransport::new(
            StaticProbe {
                snapshot: Arc::new(StdMutex::new(test_snapshot(1))),
                identity: identity.clone(),
            },
            {
                let base = base.clone();
                move || base.clone()
            },
            || Some("bootstrap-token".into()),
        )
        .unwrap();
        let events = Arc::new(StdMutex::new(Vec::new()));
        let vault = FakeVault::new(events);
        let coordinator = Arc::new(
            ApprovalCoordinator::open_with(FakePersistence::new(), vault, transport).unwrap(),
        );
        let offer = coordinator
            .review_module("notes".into(), "Notes".into())
            .await
            .unwrap();
        assert_eq!(
            coordinator.confirm_review(offer.action).await.unwrap(),
            CommitOutcome::Remembered {
                action: offer.action
            }
        );
        let device = coordinator.state.lock().unwrap().store.device();
        let target = server_state.lock().unwrap().approvals[0].clone();
        let mut approvals = vec![target];
        for index in 0..1800usize {
            let receipt = Receipt {
                installation,
                id: Uuid::new_v4(),
                generation: Uuid::new_v4(),
                action: Uuid::new_v4(),
            };
            approvals.push(serde_json::json!({
                "receipt": receipt,
                "scope": {
                    "owner": {
                        "principal": vec![1_u8; 32],
                        "device": device,
                        "transport": {"kind": "local"}
                    },
                    "target": {
                        "machine": identity.machine,
                        "transport": {"kind": "local"}
                    },
                    "resource": {
                        "kind": "module",
                        "id": format!("mod-{index}"),
                        "approval": "a".repeat(64)
                    }
                },
                "label": "L".repeat(200),
                "created_at": "2026-12-31T00:00:00.000Z",
                "revoked_at": "2026-12-31T00:00:00.000Z"
            }));
        }
        let list_size = serde_json::to_vec(&serde_json::json!({"approvals": &approvals}))
            .unwrap()
            .len();
        let store_records: Vec<_> = approvals
            .iter()
            .map(|approval| {
                serde_json::json!({
                    "approval": approval,
                    "credential_hash": "0".repeat(64)
                })
            })
            .collect();
        let store_size = serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "installation": installation,
            "machine": identity.machine,
            "records": store_records
        }))
        .unwrap()
        .len();
        assert!(approvals.len() <= 4096);
        assert!(list_size > 512 * 1024);
        assert!(list_size <= MAX_LIST_RESPONSE);
        assert!(store_size <= 8 * 1024 * 1024);
        server_state.lock().unwrap().approvals = approvals;
        assert_eq!(
            coordinator.reconcile_approval(offer.action).await.unwrap(),
            CoordinatorReconcile::Remembered
        );
        server_state.lock().unwrap().oversized_list = true;
        assert_eq!(
            coordinator.reconcile_approval(offer.action).await,
            Err(CoordinatorError::ResponseTooLarge)
        );
        handle.abort();
    }

    #[tokio::test]
    async fn production_transport_separates_home_cookie_from_renewal_and_bounds_responses() {
        let installation = Uuid::new_v4();
        let identity = VerifiedLocalIdentity {
            machine: "studio".into(),
            installation,
            profile_generation: 1,
        };
        let (server_state, base, handle) = start_test_server(installation).await;
        let snapshot = Arc::new(StdMutex::new(test_snapshot(1)));
        let probe = StaticProbe {
            snapshot: snapshot.clone(),
            identity: identity.clone(),
        };
        let transport = LocalDaemonTransport::new(
            probe,
            move || base.clone(),
            || Some("bootstrap-token".into()),
        )
        .unwrap();
        let events = Arc::new(StdMutex::new(Vec::new()));
        let vault = FakeVault::new(events.clone());
        let coordinator = Arc::new(
            ApprovalCoordinator::open_with(FakePersistence::new(), vault, transport).unwrap(),
        );
        let offer = coordinator
            .review_module("notes".into(), "Notes".into())
            .await
            .unwrap();
        assert_eq!(
            coordinator.confirm_review(offer.action).await.unwrap(),
            CommitOutcome::Remembered {
                action: offer.action
            }
        );
        let intent = WindowIntentId::new();
        let grant = coordinator
            .request_renewal(offer.action, intent)
            .await
            .unwrap();
        let redemption = coordinator
            .consume_renewal_grant(&grant, intent)
            .await
            .unwrap();
        assert_eq!(redemption.native_redemption_code(), "b".repeat(32));
        assert!(!format!("{redemption:?}").contains(&"b".repeat(32)));
        assert_eq!(
            coordinator.reconcile_approval(offer.action).await.unwrap(),
            CoordinatorReconcile::Remembered
        );
        coordinator.revoke_server(offer.action).await.unwrap();
        assert!(matches!(
            coordinator.reconcile_approval(offer.action).await.unwrap(),
            CoordinatorReconcile::Revoked(ForgetBegin::PurgePending(_))
        ));

        let calls = server_state.lock().unwrap().calls.clone();
        let find = |path: &str| -> Vec<ServerCall> {
            calls
                .iter()
                .filter(|called| called.path == path)
                .map(|called| ServerCall {
                    path: called.path.clone(),
                    cookie: called.cookie.clone(),
                    bootstrap: called.bootstrap.clone(),
                    revision: called.revision.clone(),
                    page_host: called.page_host.clone(),
                })
                .collect()
        };
        let expected_revision = "a".repeat(64);
        for path in [
            "/api/v1/views/approvals/review",
            "/api/v1/views/approvals/commit",
            "/api/v1/views/approvals",
            "/api/v1/views/approvals/revoke",
        ] {
            let entries = find(path);
            assert!(!entries.is_empty(), "missing {path}");
            assert!(entries.iter().all(|entry| {
                entry.cookie.as_deref() == Some("orqella_session=home-cookie")
                    && entry.revision.as_deref() == Some(expected_revision.as_str())
            }));
        }
        assert!(
            find("/__orqella/session")
                .iter()
                .all(|entry| entry.cookie.as_deref() == Some("orqella_session=home-cookie"))
        );
        let renew = find("/__orqella/approvals/v1/renew");
        assert!(!renew.is_empty());
        assert!(renew.iter().all(|entry| entry.cookie.is_none()
            && entry.bootstrap.as_deref() == Some("bootstrap-token")
            && entry.revision.is_none()));

        server_state.lock().unwrap().redirect_review = true;
        assert_eq!(
            coordinator
                .review_module("other".into(), "Other".into())
                .await
                .map(|_| ()),
            Err(CoordinatorError::RedirectBlocked)
        );
        assert_eq!(server_state.lock().unwrap().redirect_hit, 0);

        let (second_action, _) = {
            server_state.lock().unwrap().redirect_review = false;
            let offer = coordinator
                .review_module("second".into(), "Second".into())
                .await
                .unwrap();
            assert_eq!(
                coordinator.confirm_review(offer.action).await.unwrap(),
                CommitOutcome::Remembered {
                    action: offer.action
                }
            );
            (offer.action, ())
        };
        server_state.lock().unwrap().oversized_list = true;
        assert_eq!(
            coordinator.reconcile_approval(second_action).await,
            Err(CoordinatorError::ResponseTooLarge)
        );
        let _ = snapshot;
        handle.abort();
    }
}
