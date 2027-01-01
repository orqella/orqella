//! Native remembered-approval ownership and private storage foundation.
//!
//! This module is intentionally not wired to a Tauri command, window or
//! transport yet. It owns only the durable local registry slot and the OS
//! keychain boundary for the first Desktop local-module slice:
//!
//! - A pending review/commit intent is stored in an additive, versioned,
//!   private metadata file (`scoped-approvals-v1.json`) in the existing Desktop
//!   config directory. That file never contains the renewal credential.
//! - The renewal credential lives only in the injected [`CredentialVault`].
//!   Production uses [`KeyringVault`], which reuses the existing
//!   [`super::keyring_entry`] API; there is no plaintext file fallback.
//! - Each durable record is a local registry slot keyed by its opaque action
//!   UUID. Its local `generation` is a mutation/operation-fencing counter for
//!   this registry only; it is deliberately separate from the hub receipt's
//!   `generation` and from any live session revision owned by a future view
//!   transport.
//! - Forget writes an immutable-scope credential-free tombstone and removes
//!   the keychain credential, then keeps that exact scope until a caller
//!   confirms a durable checkpoint fence+purge and supplies a matching typed
//!   completion to `finalize_forget`. Legacy/unconfirmed intents with no
//!   receipt take an explicit no-checkpoint finalize path.
//! - Production file storage holds an exclusive lifetime OS file lock beside
//!   the metadata file, independent of the Tauri single-instance plugin, so a
//!   second owner refuses instead of overwriting newer state with stale memory.
//! - A prepare that cannot confirm keychain storage first remains in a
//!   non-authoritative `preparing` intent and, when possible, persists a
//!   credential-free cleanup-pending tombstone; a reboot cannot turn an
//!   uncertain prepare into usable authority.
//! - The owner performs no network I/O and accepts only caller-verified review,
//!   receipt and reconciliation values. Callers must construct the `Verified*`
//!   values only after checking the hub/transport identity.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub const FILE_NAME: &str = "scoped-approvals-v1.json";
const SCHEMA_VERSION: u32 = 1;
const MAX_RECORDS: usize = 4096;
const MAX_ACTIVE_APPROVALS: usize = 256;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_LABEL_BYTES: usize = 200;
const MAX_REVIEW_TTL_SECS: u64 = 120;

/// Non-secret identity of one hub approval installation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubIdentity {
    pub machine: String,
    pub installation: Uuid,
}

/// Local-module destination supported by the first native slice. Unknown or
/// future kinds fail deserialization instead of being guessed or retargeted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Destination {
    Module { id: String },
}

/// Server-issued approval receipt. `generation` is hub metadata; it is never
/// used as the local registry generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub installation: Uuid,
    pub id: Uuid,
    pub generation: Uuid,
    pub action: Uuid,
}

/// Exact checkpoint-purge scope derived from the verified remembered approval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PurgeScope {
    pub version: u32,
    pub installation: Uuid,
    pub approval: Uuid,
    pub generation: Uuid,
    pub device: Uuid,
    pub destination: Destination,
}

/// Exact non-secret token authorizing finalization of one pending scoped
/// Forget. It is bound to the action, the tombstone local generation, device
/// and exact derived purge scope; a stale or retargeted token is rejected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgetToken {
    action: Uuid,
    local_generation: u64,
    device: Uuid,
    scope: PurgeScope,
}

impl ForgetToken {
    pub fn action(&self) -> Uuid {
        self.action
    }

    pub fn local_generation(&self) -> u64 {
        self.local_generation
    }

    pub fn device(&self) -> Uuid {
        self.device
    }

    pub fn scope(&self) -> &PurgeScope {
        &self.scope
    }
}

/// Verified completion of a durable checkpoint fence+purge for one token.
/// The native checkpoint bridge does not exist yet; callers/tests supply an
/// implementation of [`CheckpointPurge`] or construct this only after the
/// exact scope is durably fenced and purged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PurgeCompletion {
    action: Uuid,
    local_generation: u64,
    device: Uuid,
    scope: PurgeScope,
}

impl PurgeCompletion {
    /// Native checkpoint bridge boundary. Only a real future bridge (or an
    /// explicitly labelled test fake implementing `CheckpointPurge`) may turn
    /// a verified durable fence+purge into this receipt; it is not a public
    /// presentation constructor.
    pub(crate) fn from_verified_bridge(token: &ForgetToken) -> Self {
        Self {
            action: token.action,
            local_generation: token.local_generation,
            device: token.device,
            scope: token.scope.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn fake_bridge(token: &ForgetToken) -> Self {
        Self::from_verified_bridge(token)
    }

    fn matches(&self, token: &ForgetToken) -> bool {
        self.action == token.action
            && self.local_generation == token.local_generation
            && self.device == token.device
            && self.scope == token.scope
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PurgeError {
    Unavailable,
    Changed,
}

/// Injected durable checkpoint purge boundary. A future native bridge will
/// fence and purge the token's exact scope and return a completion only after
/// the operation is durable and idempotent for the same token/scope.
pub trait CheckpointPurge {
    fn fence_and_purge(&mut self, token: &ForgetToken) -> Result<PurgeCompletion, PurgeError>;
}

/// Non-secret presentation metadata for one local approval record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalMetadata {
    pub hub: HubIdentity,
    pub destination: Destination,
    pub label: String,
    pub created_at_ms: u64,
}

/// Immutable exact server-revoke intent persisted before local authority or
/// credential is removed. It survives local purge completion and restart so
/// the matching hub approval can be retried or reconciled safely.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerRevokeIntent {
    receipt: Receipt,
    hub: HubIdentity,
    device: Uuid,
    scope: PurgeScope,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum Record {
    Preparing {
        action: Uuid,
        local_generation: u64,
        metadata: ApprovalMetadata,
    },
    /// Legacy unmarked review-pending record from older storage. A commit may
    /// have been sent without leaving an attempt marker, so this record is
    /// conservatively treated as may-have-committed and is never blindly
    /// replayed or cancelled as provably never sent.
    Unconfirmed {
        action: Uuid,
        local_generation: u64,
        metadata: ApprovalMetadata,
    },
    /// Fresh review-pending record durably created by this version before any
    /// commit attempt can be marked. It is provably never sent until
    /// `mark_commit_attempt` atomically transitions it, so clean local
    /// cancellation/no-checkpoint Forget is safe only for this record.
    UnconfirmedNeverSent {
        action: Uuid,
        local_generation: u64,
        metadata: ApprovalMetadata,
    },
    /// Durable marker written before any commit request is sent. If the
    /// process dies or the response is lost, a matching hub approval may
    /// exist even though no receipt was received locally.
    UnconfirmedCommitAttempted {
        action: Uuid,
        local_generation: u64,
        metadata: ApprovalMetadata,
    },
    Remembered {
        action: Uuid,
        local_generation: u64,
        metadata: ApprovalMetadata,
        receipt: Receipt,
    },
    ForgetPending {
        action: Uuid,
        local_generation: u64,
        metadata: ApprovalMetadata,
        receipt: Option<Receipt>,
        purge_scope: Option<PurgeScope>,
    },
    /// Explicit durable never-sent cleanup tombstone created by this version
    /// after a prepare failure or known-never-sent clean cancellation. Older
    /// unscoped `ForgetPending { None, None }` storage is ambiguous and is not
    /// treated as this safe marker.
    ForgetPendingNeverSent {
        action: Uuid,
        local_generation: u64,
        metadata: ApprovalMetadata,
    },
    /// Combined Forget started from a may-have-committed intent whose receipt
    /// is not yet known. Local authority is retired and the credential is
    /// removed, but remote status stays unresolved: every absent list stays
    /// durably pending until a later retry finds the exact action receipt,
    /// adopts its exact scope, revokes, and completes the local purge half.
    /// No timing or in-memory state can prove the hub never received commit.
    ForgetPendingCommit {
        action: Uuid,
        local_generation: u64,
        metadata: ApprovalMetadata,
    },
    /// Explicit combined Forget: immutable server-revoke intent is durable
    /// before credential/authority removal. Local purge and hub revoke proceed
    /// independently and both flags must be durable before finalization.
    ForgetPendingRevoke {
        action: Uuid,
        local_generation: u64,
        metadata: ApprovalMetadata,
        intent: ServerRevokeIntent,
        local_purge_complete: bool,
        hub_revoke_complete: bool,
    },
    Forgotten {
        action: Uuid,
        local_generation: u64,
        /// Retained exact token of a finalized scoped Forget so same-token
        /// retries are idempotent; `None` is the legacy no-checkpoint path.
        finalized: Option<ForgetToken>,
    },
    /// Finalized combined Forget whose matching hub approval was also verified
    /// revoked (directly or through a matching list). Kept distinct from the
    /// legacy local-only Forgotten record so upgrade/retry never misclassifies
    /// an older local finalization as complete combined Forget.
    ForgottenRevoked {
        action: Uuid,
        local_generation: u64,
        finalized: ForgetToken,
    },
}

impl Record {
    fn action(&self) -> Uuid {
        match self {
            Self::Preparing { action, .. }
            | Self::Unconfirmed { action, .. }
            | Self::UnconfirmedNeverSent { action, .. }
            | Self::UnconfirmedCommitAttempted { action, .. }
            | Self::Remembered { action, .. }
            | Self::ForgetPending { action, .. }
            | Self::ForgetPendingNeverSent { action, .. }
            | Self::ForgetPendingCommit { action, .. }
            | Self::ForgetPendingRevoke { action, .. }
            | Self::Forgotten { action, .. }
            | Self::ForgottenRevoked { action, .. } => *action,
        }
    }

    fn local_generation(&self) -> u64 {
        match self {
            Self::Preparing {
                local_generation, ..
            }
            | Self::Unconfirmed {
                local_generation, ..
            }
            | Self::UnconfirmedNeverSent {
                local_generation, ..
            }
            | Self::UnconfirmedCommitAttempted {
                local_generation, ..
            }
            | Self::Remembered {
                local_generation, ..
            }
            | Self::ForgetPending {
                local_generation, ..
            }
            | Self::ForgetPendingNeverSent {
                local_generation, ..
            }
            | Self::ForgetPendingCommit {
                local_generation, ..
            }
            | Self::ForgetPendingRevoke {
                local_generation, ..
            }
            | Self::Forgotten {
                local_generation, ..
            }
            | Self::ForgottenRevoked {
                local_generation, ..
            } => *local_generation,
        }
    }

    fn metadata(&self) -> Option<&ApprovalMetadata> {
        match self {
            Self::Preparing { metadata, .. }
            | Self::Unconfirmed { metadata, .. }
            | Self::UnconfirmedNeverSent { metadata, .. }
            | Self::UnconfirmedCommitAttempted { metadata, .. }
            | Self::Remembered { metadata, .. }
            | Self::ForgetPending { metadata, .. }
            | Self::ForgetPendingNeverSent { metadata, .. }
            | Self::ForgetPendingCommit { metadata, .. }
            | Self::ForgetPendingRevoke { metadata, .. } => Some(metadata),
            Self::Forgotten { .. } | Self::ForgottenRevoked { .. } => None,
        }
    }

    fn validate(&self, device: Uuid) -> Result<(), ApprovalError> {
        let action = self.action();
        if action.is_nil() || self.local_generation() == 0 {
            return Err(ApprovalError::Invalid("invalid approval record"));
        }
        match self {
            Self::Preparing { metadata, .. }
            | Self::Unconfirmed { metadata, .. }
            | Self::UnconfirmedNeverSent { metadata, .. }
            | Self::UnconfirmedCommitAttempted { metadata, .. }
            | Self::ForgetPendingNeverSent { metadata, .. }
            | Self::ForgetPendingCommit { metadata, .. } => metadata.validate(),
            Self::Remembered {
                metadata, receipt, ..
            } => {
                metadata.validate()?;
                validate_receipt_for(receipt, action, &metadata.hub)
            }
            Self::ForgetPending {
                metadata,
                receipt,
                purge_scope,
                ..
            } => {
                metadata.validate()?;
                match (receipt, purge_scope) {
                    (None, None) => Ok(()),
                    (Some(receipt), Some(scope)) => {
                        validate_receipt_for(receipt, action, &metadata.hub)?;
                        validate_purge_scope(scope)?;
                        if purge_scope_for(device, metadata, *receipt)? != *scope {
                            return Err(ApprovalError::Invalid("forget scope"));
                        }
                        Ok(())
                    }
                    _ => Err(ApprovalError::Invalid("forget scope")),
                }
            }
            Self::ForgetPendingRevoke {
                metadata,
                intent,
                local_purge_complete,
                hub_revoke_complete,
                ..
            } => {
                metadata.validate()?;
                validate_receipt_for(&intent.receipt, action, &metadata.hub)?;
                validate_hub(&intent.hub)?;
                validate_purge_scope(&intent.scope)?;
                if intent.hub != metadata.hub
                    || intent.device != device
                    || intent.scope.device != device
                    || purge_scope_for(device, metadata, intent.receipt)? != intent.scope
                {
                    return Err(ApprovalError::Invalid("revoke intent"));
                }
                let _ = (local_purge_complete, hub_revoke_complete);
                Ok(())
            }
            Self::Forgotten {
                finalized: None, ..
            } => Ok(()),
            Self::Forgotten {
                local_generation,
                finalized: Some(token),
                ..
            }
            | Self::ForgottenRevoked {
                local_generation,
                finalized: token,
                ..
            } => {
                if token.action != action
                    || token.device != device
                    || token.local_generation == 0
                    || token.local_generation.checked_add(1) != Some(*local_generation)
                {
                    return Err(ApprovalError::Invalid("forgotten token"));
                }
                validate_purge_scope(&token.scope)?;
                if token.scope.device != device {
                    return Err(ApprovalError::Invalid("forgotten scope"));
                }
                Ok(())
            }
        }
    }

    /// One receipt identity per record for cross-record duplicate checks.
    /// Remembered and scoped ForgetPending records retain a Receipt; finalized
    /// scoped tombstones retain its immutable approval/generation in the
    /// finalized token. A ForgetPending record stores both receipt and
    /// purge_scope for the same approval, so it contributes only one identity.
    fn receipt_identity(&self) -> Option<(Uuid, Uuid)> {
        match self {
            Self::Remembered { receipt, .. }
            | Self::ForgetPending {
                receipt: Some(receipt),
                ..
            } => Some((receipt.id, receipt.generation)),
            Self::ForgetPendingRevoke { intent, .. } => {
                Some((intent.receipt.id, intent.receipt.generation))
            }
            Self::Forgotten {
                finalized: Some(token),
                ..
            }
            | Self::ForgottenRevoked {
                finalized: token, ..
            } => Some((token.scope.approval, token.scope.generation)),
            Self::Preparing { .. }
            | Self::Unconfirmed { .. }
            | Self::UnconfirmedNeverSent { .. }
            | Self::UnconfirmedCommitAttempted { .. }
            | Self::ForgetPending { receipt: None, .. }
            | Self::ForgetPendingNeverSent { .. }
            | Self::ForgetPendingCommit { .. }
            | Self::Forgotten {
                finalized: None, ..
            } => None,
        }
    }

    fn summary(&self, device: Uuid) -> Result<ApprovalSummary, ApprovalError> {
        let action = self.action();
        let state = match self {
            Self::Preparing { metadata, .. } => ApprovalState::Preparing(metadata.clone()),
            Self::UnconfirmedNeverSent { metadata, .. } => {
                ApprovalState::Unconfirmed(metadata.clone())
            }
            // Older unmarked plain `Unconfirmed` may have sent a commit without
            // leaving a marker; expose it conservatively, not as safe-un sent.
            Self::Unconfirmed { metadata, .. }
            | Self::UnconfirmedCommitAttempted { metadata, .. } => {
                ApprovalState::UnconfirmedCommitAttempted(metadata.clone())
            }
            Self::Remembered {
                metadata, receipt, ..
            } => ApprovalState::Remembered {
                metadata: metadata.clone(),
                receipt: *receipt,
                purge_scope: purge_scope_for(device, metadata, *receipt)?,
            },
            Self::ForgetPendingNeverSent { metadata, .. } => ApprovalState::ForgetPending {
                metadata: metadata.clone(),
                receipt: None,
                purge_scope: None,
            },
            Self::ForgetPending {
                metadata,
                receipt: Some(receipt),
                purge_scope: Some(scope),
                ..
            } => ApprovalState::ForgetPending {
                metadata: metadata.clone(),
                receipt: Some(*receipt),
                purge_scope: Some(scope.clone()),
            },
            // Older unscoped ForgetPending storage may derive from an older
            // unmarked Unconfirmed that had a commit in flight. Present it
            // conservatively as may-have-committed, never as safe cleanup.
            Self::ForgetPending {
                metadata,
                receipt: None,
                purge_scope: None,
                ..
            }
            | Self::ForgetPendingCommit { metadata, .. } => {
                ApprovalState::ForgetPendingCommit(metadata.clone())
            }
            Self::ForgetPendingRevoke {
                metadata,
                intent,
                local_purge_complete,
                hub_revoke_complete,
                ..
            } => ApprovalState::ForgetPendingRevoke {
                metadata: metadata.clone(),
                receipt: intent.receipt,
                purge_scope: intent.scope.clone(),
                local_purge_complete: *local_purge_complete,
                hub_revoke_complete: *hub_revoke_complete,
            },
            Self::ForgetPending { .. } => return Err(ApprovalError::StorageCorrupt),
            Self::Forgotten { .. } => ApprovalState::ForgottenLocalOnly,
            Self::ForgottenRevoked { .. } => ApprovalState::ForgottenRevoked,
        };
        Ok(ApprovalSummary { action, state })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreData {
    version: u32,
    device: Uuid,
    records: Vec<Record>,
}

impl StoreData {
    fn validate(&self) -> Result<(), ApprovalError> {
        if self.version != SCHEMA_VERSION || self.device.is_nil() {
            return Err(ApprovalError::Invalid("unsupported approval storage"));
        }
        if self.records.len() > MAX_RECORDS {
            return Err(ApprovalError::Full);
        }
        let mut actions = BTreeSet::new();
        let mut receipt_ids = BTreeSet::new();
        let mut receipt_generations = BTreeSet::new();
        let mut active = 0usize;
        for record in &self.records {
            if !actions.insert(record.action()) {
                return Err(ApprovalError::Invalid("duplicate approval action"));
            }
            if matches!(
                record,
                Record::Unconfirmed { .. }
                    | Record::UnconfirmedNeverSent { .. }
                    | Record::UnconfirmedCommitAttempted { .. }
                    | Record::Remembered { .. }
            ) {
                active += 1;
                if active > MAX_ACTIVE_APPROVALS {
                    return Err(ApprovalError::Full);
                }
            }
            record.validate(self.device)?;
            if let Some((id, generation)) = record.receipt_identity()
                && (!receipt_ids.insert(id) || !receipt_generations.insert(generation))
            {
                return Err(ApprovalError::Invalid("duplicate receipt identity"));
            }
        }
        Ok(())
    }
}

/// Read-only startup preflight for durable combined-Forget work.
///
/// Reads an existing metadata file with the same symlink/size/schema checks
/// as `FilePersistence::load`, without creating the file/directory/lock,
/// changing permissions, mutating records or touching the keychain. Returns
/// `true` only for combined Forget records that lifecycle startup cleanup can
/// drive; a missing file is a clean no-op.
pub(crate) fn preflight_pending_forgets(directory: &Path) -> Result<bool, ApprovalError> {
    let path = directory.join(FILE_NAME);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(ApprovalError::StorageUnavailable),
    };
    if !metadata.is_file() || metadata.len() > MAX_BYTES as u64 {
        return Err(ApprovalError::StorageCorrupt);
    }
    let bytes = std::fs::read(&path).map_err(|_| ApprovalError::StorageUnavailable)?;
    if bytes.len() > MAX_BYTES {
        return Err(ApprovalError::StorageCorrupt);
    }
    let data: StoreData =
        serde_json::from_slice(&bytes).map_err(|_| ApprovalError::StorageCorrupt)?;
    data.validate().map_err(|_| ApprovalError::StorageCorrupt)?;
    Ok(data.records.iter().any(|record| {
        matches!(
            record,
            Record::ForgetPendingCommit { .. } | Record::ForgetPendingRevoke { .. }
        )
    }))
}

#[cfg(test)]
pub(crate) fn write_pending_forget_fixture_for_test(directory: &Path) -> Uuid {
    let action = Uuid::new_v4();
    let device = Uuid::new_v4();
    let installation = Uuid::new_v4();
    let metadata = ApprovalMetadata {
        hub: HubIdentity {
            machine: "studio".into(),
            installation,
        },
        destination: Destination::Module { id: "notes".into() },
        label: "Notes".into(),
        created_at_ms: 1,
    };
    let receipt = Receipt {
        installation,
        id: Uuid::new_v4(),
        generation: Uuid::new_v4(),
        action,
    };
    let scope = purge_scope_for(device, &metadata, receipt).unwrap();
    let record = Record::ForgetPendingRevoke {
        action,
        local_generation: 2,
        metadata: metadata.clone(),
        intent: ServerRevokeIntent {
            receipt,
            hub: metadata.hub,
            device,
            scope,
        },
        local_purge_complete: false,
        hub_revoke_complete: false,
    };
    let data = StoreData {
        version: SCHEMA_VERSION,
        device,
        records: vec![record],
    };
    data.validate().unwrap();
    crate::create_private_dir(directory).unwrap();
    std::fs::write(
        directory.join(FILE_NAME),
        serde_json::to_vec_pretty(&data).unwrap(),
    )
    .unwrap();
    action
}

/// Non-secret presentation state exposed to a future native UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApprovalState {
    Preparing(ApprovalMetadata),
    /// Fresh review-pending intent explicitly marked as never sent by this
    /// version. Safe clean cancellation is allowed only for this state.
    Unconfirmed(ApprovalMetadata),
    /// Commit request may have been sent (including older unmarked plain
    /// `unconfirmed` storage). Survive restart and reconcile by exact action
    /// rather than assuming no hub approval exists or replaying commit.
    UnconfirmedCommitAttempted(ApprovalMetadata),
    Remembered {
        metadata: ApprovalMetadata,
        receipt: Receipt,
        purge_scope: PurgeScope,
    },
    ForgetPending {
        metadata: ApprovalMetadata,
        receipt: Option<Receipt>,
        purge_scope: Option<PurgeScope>,
    },
    /// Combined Forget awaiting exact-action receipt reconciliation after a
    /// may-have-committed intent. Local authority is retired and the
    /// credential is removed, but remote approval status remains unresolved;
    /// an absent list never proves completion.
    ForgetPendingCommit(ApprovalMetadata),
    /// Explicit combined Forget progress; both flags are durable and the
    /// record stays visible/retryable until local purge and hub revoke finish.
    ForgetPendingRevoke {
        metadata: ApprovalMetadata,
        receipt: Receipt,
        purge_scope: PurgeScope,
        local_purge_complete: bool,
        hub_revoke_complete: bool,
    },
    /// Older internal local-only Forget with no verified combined hub
    /// revocation. Distinct from D012 completion.
    ForgottenLocalOnly,
    /// D012 completion with local durable purge and verified hub revoke/list.
    ForgottenRevoked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSummary {
    pub action: Uuid,
    pub state: ApprovalState,
}

/// Result of persisting a new local intent. It contains no credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedApproval {
    pub action: Uuid,
    pub device: Uuid,
}

/// Opaque operation fence captured before asynchronous review, commit or
/// renewal work. Completion must present the same action and local generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operation {
    action: Uuid,
    local_generation: u64,
}

impl Operation {
    pub fn action(&self) -> Uuid {
        self.action
    }

    pub fn local_generation(&self) -> u64 {
        self.local_generation
    }
}

/// Result of a caller-verified review response. Callers must verify the hub
/// transport and identity before constructing this value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedReview {
    pub review: Uuid,
    pub action: Uuid,
    pub device: Uuid,
    pub machine: String,
    pub destination: Destination,
    pub expires_in_secs: u64,
}

/// Result of a caller-verified approvals list/reconciliation response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedApproval {
    pub receipt: Receipt,
    pub device: Uuid,
    pub machine: String,
    pub destination: Destination,
    pub revoked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReconcileOutcome {
    Remembered,
    Revoked(ForgetBegin),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForgetBegin {
    /// A remembered approval's immutable scope is pending external durable
    /// checkpoint fence+purge; finalize only with this token and its matching
    /// completion.
    PurgePending(ForgetToken),
    /// Explicit legacy/unconfirmed no-checkpoint path: no receipt or checkpoint
    /// scope exists, so authority removal, credential cleanup and finalization
    /// completed without an external purge.
    LegacyNoCheckpointFinalized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForgetOutcome {
    Forgotten,
}

/// Durable combined Forget progress returned to the native host/UI. Pending
/// records remain stored with enough exact metadata to resume after restart.
/// Every `Pending` result has already retired local authority and best-effort
/// removed the local credential. A `None` token means the commit may have been
/// sent and no exact receipt/scope is known yet: the local checkpoint purge
/// cannot name a lease/token, and remote status is unresolved until a retry
/// matches the exact action receipt. `local_purge_complete == false` therefore
/// does not mean local authority is still live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForgetProgress {
    Pending {
        /// Present only once the exact hub receipt is known and its immutable
        /// purge scope has been derived; `None` is receipt-less may-have-committed
        /// reconciliation with authority already retired.
        token: Option<ForgetToken>,
        /// Whether the exact-token durable checkpoint purge was acknowledged.
        local_purge_complete: bool,
        /// Whether matching hub revocation (or observed already-revoked state)
        /// was verified. False means remote status is unresolved/Pending.
        hub_revoke_complete: bool,
    },
    Forgotten,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitReceiptOutcome {
    Remembered,
    ForgetPending(ForgetProgress),
}

/// Non-secret exact target captured under the store lock before a network
/// retry. The coordinator releases the lock and revalidates before commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgetRetryTarget {
    pub action: Uuid,
    pub token: Option<ForgetToken>,
    pub metadata: ApprovalMetadata,
    pub device: Uuid,
    pub receipt: Option<Receipt>,
    pub local_purge_complete: bool,
    pub hub_revoke_complete: bool,
}

impl ForgetProgress {
    pub fn token(&self) -> Option<&ForgetToken> {
        match self {
            Self::Pending { token, .. } => token.as_ref(),
            Self::Forgotten => None,
        }
    }

    pub fn pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    /// Every successful begin/retry/ack result has retired local authority,
    /// including receipt-less may-have-committed pending Forget.
    pub fn local_authority_retired(&self) -> bool {
        matches!(self, Self::Pending { .. } | Self::Forgotten)
    }

    /// Remote hub status is resolved only after matched revocation evidence or
    /// an explicitly safe known-never-sent completion. Receipt-less pending
    /// always reports unresolved remote status.
    pub fn remote_status_unresolved(&self) -> bool {
        matches!(
            self,
            Self::Pending {
                hub_revoke_complete: false,
                ..
            }
        )
    }
}

/// Credential-bearing material returned only to the trusted native transport
/// that sends the explicit review commit. Its `Debug` output is redacted and
/// it is deliberately not serializable or cloneable through presentation
/// types.
pub struct CommitAuthorization {
    pub review: Uuid,
    pub action: Uuid,
    pub device: Uuid,
    pub hub: HubIdentity,
    pub destination: Destination,
    credential: SecretCredential,
}

impl CommitAuthorization {
    pub fn credential(&self) -> &SecretCredential {
        &self.credential
    }
}

impl fmt::Debug for CommitAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommitAuthorization")
            .field("review", &self.review)
            .field("action", &self.action)
            .field("device", &self.device)
            .field("hub", &self.hub)
            .field("destination", &self.destination)
            .field("credential", &"[redacted]")
            .finish()
    }
}

/// Credential-bearing material returned only to the trusted native transport
/// for an explicit scoped renewal. No window or WebView receives this value.
pub struct RenewAuthorization {
    pub action: Uuid,
    pub device: Uuid,
    pub hub: HubIdentity,
    pub destination: Destination,
    pub receipt: Receipt,
    credential: SecretCredential,
}

impl RenewAuthorization {
    pub fn credential(&self) -> &SecretCredential {
        &self.credential
    }
}

impl fmt::Debug for RenewAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RenewAuthorization")
            .field("action", &self.action)
            .field("device", &self.device)
            .field("hub", &self.hub)
            .field("destination", &self.destination)
            .field("receipt", &self.receipt)
            .field("credential", &"[redacted]")
            .finish()
    }
}

/// A 43-character URL-safe no-padding base64 credential. No `Serialize` or
/// `Deserialize` impl is provided, and `Debug` never prints the value.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretCredential(String);

impl SecretCredential {
    /// Only the trusted native owner/transport may expose this value, and only
    /// for the explicit commit or renewal request body.
    pub fn expose(&self) -> &str {
        &self.0
    }

    fn generate() -> Self {
        // `uuid` supplies OS-backed randomness without adding a dependency.
        // Two v4 UUIDs contain 244 random bits, ample for a 256-bit credential.
        let mut bytes = [0u8; 32];
        bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        Self(encode_base64url_no_pad(&bytes))
    }

    fn parse(value: &str) -> Option<Self> {
        if value.len() != 43 {
            return None;
        }
        if !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return None;
        }
        // A 32-byte value leaves two zero padding bits in the final symbol.
        let last = base64url_index(*value.as_bytes().last()?)?;
        (last & 0b11 == 0).then(|| Self(value.to_owned()))
    }
}

impl fmt::Debug for SecretCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

fn encode_base64url_no_pad(bytes: &[u8; 32]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(43);
    let mut index = 0usize;
    while index + 3 <= bytes.len() {
        let value = (u32::from(bytes[index]) << 16)
            | (u32::from(bytes[index + 1]) << 8)
            | u32::from(bytes[index + 2]);
        out.push(ALPHABET[((value >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((value >> 12) & 63) as usize] as char);
        out.push(ALPHABET[((value >> 6) & 63) as usize] as char);
        out.push(ALPHABET[(value & 63) as usize] as char);
        index += 3;
    }
    let remaining = bytes.len() - index;
    if remaining == 1 {
        let value = u32::from(bytes[index]) << 16;
        out.push(ALPHABET[((value >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((value >> 12) & 63) as usize] as char);
    } else if remaining == 2 {
        let value = (u32::from(bytes[index]) << 16) | (u32::from(bytes[index + 1]) << 8);
        out.push(ALPHABET[((value >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((value >> 12) & 63) as usize] as char);
        out.push(ALPHABET[((value >> 6) & 63) as usize] as char);
    }
    out
}

fn base64url_index(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultError {
    Unavailable,
    Invalid,
}

/// Private credential boundary. Tests inject an in-memory implementation;
/// production uses [`KeyringVault`].
pub trait CredentialVault {
    fn store(&mut self, action: Uuid, credential: &SecretCredential) -> Result<(), VaultError>;
    fn load(&mut self, action: Uuid) -> Result<Option<SecretCredential>, VaultError>;
    fn delete(&mut self, action: Uuid) -> Result<(), VaultError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistenceError {
    Unavailable,
    Corrupt,
    Locked,
}

/// Private metadata-file boundary. Tests inject an in-memory implementation;
/// production uses [`FilePersistence`], which reuses the existing atomic
/// private config-file pattern.
pub trait ApprovalPersistence {
    fn load(&mut self) -> Result<Option<Vec<u8>>, PersistenceError>;
    fn save(&mut self, bytes: &[u8]) -> Result<(), PersistenceError>;
}

/// Production keychain backend built on the existing Desktop
/// `keyring_entry` helper. It has no plaintext fallback.
pub struct KeyringVault;

fn keyring_credential_key(action: Uuid) -> String {
    format!("scoped-approval-v1-{action}")
}

impl CredentialVault for KeyringVault {
    fn store(&mut self, action: Uuid, credential: &SecretCredential) -> Result<(), VaultError> {
        super::keyring_entry(&keyring_credential_key(action))
            .map_err(|_| VaultError::Unavailable)?
            .set_password(credential.expose())
            .map_err(|_| VaultError::Unavailable)
    }

    fn load(&mut self, action: Uuid) -> Result<Option<SecretCredential>, VaultError> {
        let entry = super::keyring_entry(&keyring_credential_key(action))
            .map_err(|_| VaultError::Unavailable)?;
        match entry.get_password() {
            Ok(value) => SecretCredential::parse(&value)
                .map(Some)
                .ok_or(VaultError::Invalid),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(VaultError::Unavailable),
        }
    }

    fn delete(&mut self, action: Uuid) -> Result<(), VaultError> {
        let entry = super::keyring_entry(&keyring_credential_key(action))
            .map_err(|_| VaultError::Unavailable)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(VaultError::Unavailable),
        }
    }
}

/// Atomic private metadata file using the same write-temp/sync/rename and
/// 0600/0700 permissions as the existing Desktop profile storage. It also
/// holds an exclusive lifetime OS lock beside the metadata file (the same
/// `File::try_lock` primitive used by Core's approval store), independent of
/// the Tauri single-instance plugin, so a second owner refuses before loading.
pub struct FilePersistence {
    path: PathBuf,
    _lock: Option<std::fs::File>,
}

impl FilePersistence {
    pub fn new(path: PathBuf) -> Self {
        Self { path, _lock: None }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn ensure_lock(&mut self) -> Result<(), PersistenceError> {
        if self._lock.is_some() {
            return Ok(());
        }
        let parent = self.path.parent().ok_or(PersistenceError::Unavailable)?;
        super::create_private_dir(parent).map_err(|_| PersistenceError::Unavailable)?;
        let lock_path = self.path.with_extension("lock");
        match std::fs::symlink_metadata(&lock_path) {
            Ok(metadata) if !metadata.is_file() => return Err(PersistenceError::Unavailable),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(PersistenceError::Unavailable),
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(&lock_path)
            .map_err(|_| PersistenceError::Unavailable)?;
        if !file
            .metadata()
            .map(|metadata| metadata.is_file())
            .unwrap_or(false)
        {
            return Err(PersistenceError::Unavailable);
        }
        let _ = super::set_private_file(&lock_path);
        match file.try_lock() {
            Ok(()) => {
                self._lock = Some(file);
                Ok(())
            }
            Err(std::fs::TryLockError::WouldBlock) => Err(PersistenceError::Locked),
            Err(std::fs::TryLockError::Error(_)) => Err(PersistenceError::Unavailable),
        }
    }
}

impl ApprovalPersistence for FilePersistence {
    fn load(&mut self) -> Result<Option<Vec<u8>>, PersistenceError> {
        self.ensure_lock()?;
        match std::fs::symlink_metadata(&self.path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(PersistenceError::Unavailable),
            Ok(metadata) => {
                if !metadata.is_file() || metadata.len() > MAX_BYTES as u64 {
                    return Err(PersistenceError::Corrupt);
                }
                let _ = super::set_private_file(&self.path);
                let bytes = std::fs::read(&self.path).map_err(|_| PersistenceError::Unavailable)?;
                if bytes.len() > MAX_BYTES {
                    return Err(PersistenceError::Corrupt);
                }
                Ok(Some(bytes))
            }
        }
    }

    fn save(&mut self, bytes: &[u8]) -> Result<(), PersistenceError> {
        self.ensure_lock()?;
        if bytes.len() > MAX_BYTES {
            return Err(PersistenceError::Unavailable);
        }
        let parent = self.path.parent().ok_or(PersistenceError::Unavailable)?;
        super::create_private_dir(parent).map_err(|_| PersistenceError::Unavailable)?;
        let temporary = self
            .path
            .with_extension(format!("tmp.{}", Uuid::new_v4().simple()));
        let result = (|| -> std::io::Result<()> {
            super::write_private_file(&temporary, bytes)?;
            std::fs::File::options()
                .write(true)
                .open(&temporary)?
                .sync_all()?;
            std::fs::rename(&temporary, &self.path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
            return Err(PersistenceError::Unavailable);
        }
        #[cfg(unix)]
        if let Ok(directory) = std::fs::File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalError {
    Invalid(&'static str),
    NotFound,
    Forgotten,
    ForgottenLocalOnly,
    Changed,
    Stale,
    Retired,
    NotConfirmed,
    Full,
    VaultUnavailable,
    StorageUnavailable,
    StorageCorrupt,
    AlreadyOpen,
    CleanupPending,
}

impl fmt::Display for ApprovalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "invalid approval input: {reason}"),
            Self::NotFound => f.write_str("approval was not found"),
            Self::Forgotten => f.write_str("approval was forgotten"),
            Self::ForgottenLocalOnly => {
                f.write_str("only a legacy local Forget exists; hub revocation was not verified")
            }
            Self::Changed => f.write_str("approval identity or scope changed"),
            Self::Stale => f.write_str("approval changed while the operation was in progress"),
            Self::Retired => f.write_str("approval authority was retired; retry Forget"),
            Self::NotConfirmed => f.write_str("approval was not confirmed"),
            Self::Full => f.write_str("saved approvals are full"),
            Self::VaultUnavailable => f.write_str("OS keychain is unavailable"),
            Self::StorageUnavailable => f.write_str("approval storage is unavailable"),
            Self::StorageCorrupt => f.write_str("saved approvals are damaged"),
            Self::AlreadyOpen => f.write_str("saved approvals are already open by another owner"),
            Self::CleanupPending => f.write_str("approval cleanup is pending; retry Forget"),
        }
    }
}

impl std::error::Error for ApprovalError {}

fn validate_identifier(value: &str) -> Result<(), ApprovalError> {
    if value.is_empty() || value.len() > 96 {
        return Err(ApprovalError::Invalid("identifier length"));
    }
    let first = value.chars().next().unwrap_or('-');
    if !first.is_ascii_alphanumeric() {
        return Err(ApprovalError::Invalid("identifier start"));
    }
    if !value
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'))
    {
        return Err(ApprovalError::Invalid("identifier characters"));
    }
    Ok(())
}

fn validate_hub(hub: &HubIdentity) -> Result<(), ApprovalError> {
    validate_identifier(&hub.machine)?;
    if hub.machine == "local" {
        return Err(ApprovalError::Invalid("hub machine"));
    }
    if hub.installation.is_nil() {
        return Err(ApprovalError::Invalid("hub installation"));
    }
    Ok(())
}

fn validate_destination(destination: &Destination) -> Result<(), ApprovalError> {
    match destination {
        Destination::Module { id } => validate_identifier(id),
    }
}

fn validate_label(label: &str) -> Result<(), ApprovalError> {
    if label.len() > MAX_LABEL_BYTES || label.chars().any(char::is_control) {
        return Err(ApprovalError::Invalid("label"));
    }
    Ok(())
}

impl ApprovalMetadata {
    fn validate(&self) -> Result<(), ApprovalError> {
        validate_hub(&self.hub)?;
        validate_destination(&self.destination)?;
        validate_label(&self.label)?;
        if self.created_at_ms == 0 {
            return Err(ApprovalError::Invalid("creation time"));
        }
        Ok(())
    }
}

fn validate_receipt_format(receipt: &Receipt) -> Result<(), ApprovalError> {
    if receipt.installation.is_nil()
        || receipt.id.is_nil()
        || receipt.generation.is_nil()
        || receipt.action.is_nil()
    {
        return Err(ApprovalError::Invalid("receipt"));
    }
    Ok(())
}

fn validate_receipt_for(
    receipt: &Receipt,
    action: Uuid,
    hub: &HubIdentity,
) -> Result<(), ApprovalError> {
    validate_receipt_format(receipt)?;
    if receipt.action != action || receipt.installation != hub.installation {
        return Err(ApprovalError::Changed);
    }
    Ok(())
}

fn validate_purge_scope(scope: &PurgeScope) -> Result<(), ApprovalError> {
    if scope.version != 1
        || scope.installation.is_nil()
        || scope.approval.is_nil()
        || scope.generation.is_nil()
        || scope.device.is_nil()
    {
        return Err(ApprovalError::Invalid("purge scope"));
    }
    validate_destination(&scope.destination)
}

fn purge_scope_for(
    device: Uuid,
    metadata: &ApprovalMetadata,
    receipt: Receipt,
) -> Result<PurgeScope, ApprovalError> {
    validate_receipt_for(&receipt, receipt.action, &metadata.hub)?;
    if device.is_nil() {
        return Err(ApprovalError::Invalid("device"));
    }
    let scope = PurgeScope {
        version: 1,
        installation: receipt.installation,
        approval: receipt.id,
        generation: receipt.generation,
        device,
        destination: metadata.destination.clone(),
    };
    validate_purge_scope(&scope)?;
    Ok(scope)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(1)
        .max(1)
}

/// Native remembered-approval owner and private store. All operations are
/// explicit; opening the store or performing review/commit never creates an
/// approval automatically.
pub struct ScopedApprovals<P, V> {
    persistence: P,
    vault: V,
    data: StoreData,
    /// Actions whose authority was retired in this process after a failed
    /// tombstone write or pending cleanup. Other approvals stay independent.
    retired: BTreeSet<Uuid>,
}

impl ScopedApprovals<FilePersistence, KeyringVault> {
    /// Production constructor for a Desktop config directory. Storage remains
    /// additive: it uses `scoped-approvals-v1.json` and never migrates or
    /// rewrites the existing `profile.json`.
    pub fn open(directory: &Path) -> Result<Self, ApprovalError> {
        Self::open_with(
            FilePersistence::new(directory.join(FILE_NAME)),
            KeyringVault,
        )
    }
}

impl<P: ApprovalPersistence, V: CredentialVault> ScopedApprovals<P, V> {
    pub fn open_with(mut persistence: P, vault: V) -> Result<Self, ApprovalError> {
        let data = match persistence.load().map_err(persistence_error)? {
            Some(bytes) => {
                if bytes.len() > MAX_BYTES {
                    return Err(ApprovalError::StorageCorrupt);
                }
                let data: StoreData =
                    serde_json::from_slice(&bytes).map_err(|_| ApprovalError::StorageCorrupt)?;
                data.validate().map_err(|_| ApprovalError::StorageCorrupt)?;
                data
            }
            None => {
                let data = StoreData {
                    version: SCHEMA_VERSION,
                    device: Uuid::new_v4(),
                    records: Vec::new(),
                };
                data.validate()?;
                let bytes =
                    serde_json::to_vec(&data).map_err(|_| ApprovalError::StorageUnavailable)?;
                persistence
                    .save(&bytes)
                    .map_err(|_| ApprovalError::StorageUnavailable)?;
                data
            }
        };
        Ok(Self {
            persistence,
            vault,
            data,
            retired: BTreeSet::new(),
        })
    }

    pub fn device(&self) -> Uuid {
        self.data.device
    }

    pub fn list(&self) -> Result<Vec<ApprovalSummary>, ApprovalError> {
        self.data
            .records
            .iter()
            .filter(|record| {
                !matches!(
                    record,
                    Record::Forgotten { .. } | Record::ForgottenRevoked { .. }
                )
            })
            .map(|record| record.summary(self.data.device))
            .collect()
    }

    pub fn describe(&self, action: Uuid) -> Result<Option<ApprovalSummary>, ApprovalError> {
        if action.is_nil() {
            return Err(ApprovalError::Invalid("action"));
        }
        self.data
            .records
            .iter()
            .find(|record| record.action() == action)
            .map(|record| record.summary(self.data.device))
            .transpose()
    }

    /// Persist a new unconfirmed intent and store its credential only in the
    /// vault. The caller performs this only after an explicit user review.
    pub fn prepare(
        &mut self,
        hub: HubIdentity,
        destination: Destination,
        label: String,
    ) -> Result<PreparedApproval, ApprovalError> {
        validate_hub(&hub)?;
        validate_destination(&destination)?;
        validate_label(&label)?;
        let active = self
            .data
            .records
            .iter()
            .filter(|record| {
                matches!(
                    record,
                    Record::Unconfirmed { .. }
                        | Record::UnconfirmedNeverSent { .. }
                        | Record::UnconfirmedCommitAttempted { .. }
                        | Record::Remembered { .. }
                )
            })
            .count();
        if self.data.records.len() >= MAX_RECORDS || active >= MAX_ACTIVE_APPROVALS {
            return Err(ApprovalError::Full);
        }
        let action = Uuid::new_v4();
        let metadata = ApprovalMetadata {
            hub,
            destination,
            label,
            created_at_ms: now_ms(),
        };
        metadata.validate()?;
        let credential = SecretCredential::generate();
        let mut next = self.data.clone();
        next.records.push(Record::Preparing {
            action,
            local_generation: 1,
            metadata: metadata.clone(),
        });
        // Persist a non-authoritative Preparing intent first. Only a successful
        // keychain store may promote it to Unconfirmed; an uncertain prepare
        // can never look usable after a restart even if cleanup persistence
        // itself cannot be written.
        self.save_next(next)?;
        if self.vault.store(action, &credential).is_err() {
            let deleted = self.vault.delete(action).is_ok();
            if deleted {
                let mut rolled_back = self.data.clone();
                rolled_back
                    .records
                    .retain(|record| record.action() != action);
                if self.save_next(rolled_back).is_ok() {
                    return Err(ApprovalError::VaultUnavailable);
                }
            }
            self.retired.insert(action);
            let _ = self.persist_cleanup_intent(action);
            return Err(ApprovalError::CleanupPending);
        }
        let index = self.index_of(action)?;
        let mut confirmed = self.data.clone();
        confirmed.records[index] = Record::UnconfirmedNeverSent {
            action,
            local_generation: 2,
            metadata,
        };
        if self.save_next(confirmed).is_ok() {
            return Ok(PreparedApproval {
                action,
                device: self.data.device,
            });
        }
        // The credential was stored but the intent could not be promoted.
        // Clean it up if possible; otherwise persist a credential-free
        // cleanup-pending tombstone (or retain the safe Preparing intent).
        if self.vault.delete(action).is_err() {
            self.retired.insert(action);
            let _ = self.persist_cleanup_intent(action);
            return Err(ApprovalError::CleanupPending);
        }
        let mut rolled_back = self.data.clone();
        rolled_back
            .records
            .retain(|record| record.action() != action);
        if self.save_next(rolled_back).is_ok() {
            return Err(ApprovalError::StorageUnavailable);
        }
        self.retired.insert(action);
        let _ = self.persist_cleanup_intent(action);
        Err(ApprovalError::CleanupPending)
    }

    /// Best-effort durable credential-free cleanup intent for an uncertain
    /// prepare. If this write also fails, the existing durable Preparing
    /// record is already non-authoritative and cannot be used after restart.
    fn persist_cleanup_intent(&mut self, action: Uuid) -> Result<(), ApprovalError> {
        let index = self.index_of(action)?;
        let record = self.data.records[index].clone();
        let (local_generation, metadata) = match record {
            Record::Preparing {
                local_generation,
                metadata,
                ..
            }
            | Record::UnconfirmedNeverSent {
                local_generation,
                metadata,
                ..
            } => (local_generation, metadata),
            Record::ForgetPendingNeverSent { .. } => return Ok(()),
            _ => return Ok(()),
        };
        let mut next = self.data.clone();
        next.records[index] = Record::ForgetPendingNeverSent {
            action,
            local_generation: local_generation.saturating_add(1),
            metadata,
        };
        self.save_next(next)
    }

    /// Capture the current local generation before asynchronous work.
    pub fn operation(&self, action: Uuid) -> Result<Operation, ApprovalError> {
        if action.is_nil() {
            return Err(ApprovalError::Invalid("action"));
        }
        let record = self.find(action)?;
        self.check_active(record)?;
        Ok(Operation {
            action,
            local_generation: record.local_generation(),
        })
    }

    /// Validate a caller-verified review result and return the one-shot
    /// authorization needed to send the explicit commit request.
    pub fn authorize_commit(
        &mut self,
        operation: &Operation,
        review: &VerifiedReview,
    ) -> Result<CommitAuthorization, ApprovalError> {
        if review.review.is_nil()
            || review.action.is_nil()
            || review.device.is_nil()
            || review.expires_in_secs == 0
            || review.expires_in_secs > MAX_REVIEW_TTL_SECS
        {
            return Err(ApprovalError::Invalid("review"));
        }
        validate_identifier(&review.machine)?;
        validate_destination(&review.destination)?;
        let record = self.find(operation.action)?.clone();
        self.check_operation(&record, operation)?;
        let Record::UnconfirmedNeverSent { metadata, .. } = &record else {
            return Err(ApprovalError::Changed);
        };
        if review.action != operation.action
            || review.device != self.data.device
            || review.machine != metadata.hub.machine
            || review.destination != metadata.destination
        {
            return Err(ApprovalError::Changed);
        }
        let hub = metadata.hub.clone();
        let destination = metadata.destination.clone();
        let credential = self.load_credential(operation.action)?;
        Ok(CommitAuthorization {
            review: review.review,
            action: operation.action,
            device: self.data.device,
            hub,
            destination,
            credential,
        })
    }

    /// Confirm a caller-verified commit receipt. Reconciliation retries the
    /// same receipt idempotently; replacing it or retargeting its action is
    /// refused.
    pub fn confirm_receipt(
        &mut self,
        operation: &Operation,
        receipt: Receipt,
    ) -> Result<(), ApprovalError> {
        validate_receipt_format(&receipt)?;
        let index = self.index_of(operation.action)?;
        let record = self.data.records[index].clone();
        self.check_active(&record)?;
        let metadata = record.metadata().cloned().ok_or(ApprovalError::NotFound)?;
        validate_receipt_for(&receipt, operation.action, &metadata.hub)?;
        match record {
            Record::Unconfirmed {
                local_generation, ..
            }
            | Record::UnconfirmedNeverSent {
                local_generation, ..
            }
            | Record::UnconfirmedCommitAttempted {
                local_generation, ..
            } => {
                if local_generation != operation.local_generation {
                    return Err(ApprovalError::Stale);
                }
                let mut next = self.data.clone();
                next.records[index] = Record::Remembered {
                    action: operation.action,
                    local_generation: local_generation.saturating_add(1),
                    metadata,
                    receipt,
                };
                self.save_next(next)
            }
            Record::Remembered {
                receipt: existing, ..
            } => {
                if existing == receipt {
                    Ok(())
                } else {
                    Err(ApprovalError::Changed)
                }
            }
            Record::Preparing { .. } => Err(ApprovalError::NotConfirmed),
            Record::ForgetPending { .. }
            | Record::ForgetPendingNeverSent { .. }
            | Record::ForgetPendingCommit { .. }
            | Record::ForgetPendingRevoke { .. }
            | Record::Forgotten { .. }
            | Record::ForgottenRevoked { .. } => Err(ApprovalError::Forgotten),
        }
    }

    /// Accept a caller-verified approvals list/reconciliation record. Exact
    /// device, hub, destination and receipt identity must match; observed
    /// revocation follows the same authority-first Forget path.
    pub fn accept_reconciled(
        &mut self,
        operation: &Operation,
        approval: &VerifiedApproval,
    ) -> Result<ReconcileOutcome, ApprovalError> {
        validate_receipt_format(&approval.receipt)?;
        if approval.device.is_nil() {
            return Err(ApprovalError::Invalid("device"));
        }
        validate_identifier(&approval.machine)?;
        validate_destination(&approval.destination)?;
        let record = self.find(operation.action)?.clone();
        self.check_operation(&record, operation)?;
        let metadata = record.metadata().cloned().ok_or(ApprovalError::NotFound)?;
        validate_receipt_for(&approval.receipt, operation.action, &metadata.hub)?;
        if approval.device != self.data.device
            || approval.machine != metadata.hub.machine
            || approval.destination != metadata.destination
        {
            return Err(ApprovalError::Changed);
        }
        if let Record::Remembered {
            receipt: existing, ..
        } = &record
            && *existing != approval.receipt
        {
            return Err(ApprovalError::Changed);
        }
        if approval.revoked {
            if matches!(
                record,
                Record::Unconfirmed { .. } | Record::UnconfirmedCommitAttempted { .. }
            ) {
                self.confirm_receipt(operation, approval.receipt)?;
                let updated = self.operation(operation.action)?;
                return Ok(ReconcileOutcome::Revoked(
                    self.begin_forget(updated.action)?,
                ));
            }
            return Ok(ReconcileOutcome::Revoked(
                self.begin_forget(operation.action)?,
            ));
        }
        self.confirm_receipt(operation, approval.receipt)?;
        Ok(ReconcileOutcome::Remembered)
    }

    /// Return renewal material only for a confirmed, current local slot. The
    /// credential is read from the keychain; a missing or unavailable keychain
    /// fails closed without changing the recoverable metadata.
    pub fn authorize_renew(
        &mut self,
        operation: &Operation,
    ) -> Result<RenewAuthorization, ApprovalError> {
        let record = self.find(operation.action)?.clone();
        self.check_operation(&record, operation)?;
        let Record::Remembered {
            metadata, receipt, ..
        } = record
        else {
            return Err(ApprovalError::NotConfirmed);
        };
        let credential = self.load_credential(operation.action)?;
        Ok(RenewAuthorization {
            action: operation.action,
            device: self.data.device,
            hub: metadata.hub,
            destination: metadata.destination,
            receipt,
            credential,
        })
    }

    /// Check that an operation completed after asynchronous review, commit or
    /// renewal work still refers to the same live local registry slot.
    pub fn validate_operation(&self, operation: &Operation) -> Result<(), ApprovalError> {
        let record = self.find(operation.action)?;
        self.check_operation(record, operation)
    }

    /// Explicit Forget phase 1: durably write an immutable-scope,
    /// credential-free tombstone (removing authority), then delete the
    /// keychain credential. Remembered approvals return a typed token and keep
    /// their exact receipt/purge scope until [`Self::finalize_forget`] receives
    /// matching durable checkpoint completion. Only durable known-never-sent
    /// records (Preparing/fresh UnconfirmedNeverSent/ForgetPendingNeverSent)
    /// take the explicit no-checkpoint branch; legacy unmarked Unconfirmed and
    /// unscoped ForgetPending are conservatively rejected.
    pub fn begin_forget(&mut self, action: Uuid) -> Result<ForgetBegin, ApprovalError> {
        if action.is_nil() {
            return Err(ApprovalError::Invalid("action"));
        }
        let index = self.index_of(action)?;
        match self.data.records[index].clone() {
            Record::Forgotten { .. } | Record::ForgottenRevoked { .. } => {
                Err(ApprovalError::Forgotten)
            }
            // Legacy unmarked Unconfirmed and attempted commits are
            // conservatively may-have-committed: no local clean cancellation.
            Record::Unconfirmed { .. } | Record::UnconfirmedCommitAttempted { .. } => {
                Err(ApprovalError::Changed)
            }
            Record::ForgetPendingCommit { .. } | Record::ForgetPendingRevoke { .. } => {
                Err(ApprovalError::Forgotten)
            }
            Record::ForgetPending {
                metadata,
                receipt,
                purge_scope,
                local_generation,
                ..
            } => match (receipt, purge_scope) {
                (Some(receipt), Some(scope)) => {
                    self.retired.insert(action);
                    if purge_scope_for(self.data.device, &metadata, receipt)? != scope {
                        return Err(ApprovalError::Invalid("forget scope"));
                    }
                    if self.vault.delete(action).is_err() {
                        return Err(ApprovalError::CleanupPending);
                    }
                    Ok(ForgetBegin::PurgePending(ForgetToken {
                        action,
                        local_generation,
                        device: self.data.device,
                        scope,
                    }))
                }
                // Older unscoped ForgetPending may derive from an unmarked
                // Unconfirmed; conservatively do not finalize locally.
                (None, None) => Err(ApprovalError::Changed),
                _ => Err(ApprovalError::StorageCorrupt),
            },
            Record::Preparing { .. }
            | Record::UnconfirmedNeverSent { .. }
            | Record::ForgetPendingNeverSent { .. } => {
                self.finalize_legacy_no_checkpoint(index, action)
            }
            Record::Remembered {
                metadata,
                receipt,
                local_generation,
                ..
            } => {
                self.retired.insert(action);
                let scope = purge_scope_for(self.data.device, &metadata, receipt)?;
                let mut next = self.data.clone();
                next.records[index] = Record::ForgetPending {
                    action,
                    local_generation: local_generation.saturating_add(1),
                    metadata,
                    receipt: Some(receipt),
                    purge_scope: Some(scope.clone()),
                };
                self.save_next(next)?;
                if self.vault.delete(action).is_err() {
                    return Err(ApprovalError::CleanupPending);
                }
                let tombstone_generation = self.data.records[index].local_generation();
                Ok(ForgetBegin::PurgePending(ForgetToken {
                    action,
                    local_generation: tombstone_generation,
                    device: self.data.device,
                    scope,
                }))
            }
        }
    }

    /// Explicit legacy/unconfirmed no-checkpoint branch. It still writes a
    /// credential-free tombstone before keychain cleanup, then finalizes with
    /// the explicit no-token/no-scope marker.
    fn finalize_legacy_no_checkpoint(
        &mut self,
        index: usize,
        action: Uuid,
    ) -> Result<ForgetBegin, ApprovalError> {
        self.retired.insert(action);
        let record = self.data.records[index].clone();
        if !matches!(record, Record::ForgetPendingNeverSent { .. }) {
            let metadata = record.metadata().cloned().ok_or(ApprovalError::NotFound)?;
            let mut next = self.data.clone();
            next.records[index] = Record::ForgetPendingNeverSent {
                action,
                local_generation: record.local_generation().saturating_add(1),
                metadata,
            };
            self.save_next(next)?;
        }
        if self.vault.delete(action).is_err() {
            return Err(ApprovalError::CleanupPending);
        }
        let current_generation = self.data.records[index].local_generation();
        let mut next = self.data.clone();
        next.records[index] = Record::Forgotten {
            action,
            local_generation: current_generation.saturating_add(1),
            finalized: None,
        };
        if self.save_next(next).is_err() {
            return Err(ApprovalError::CleanupPending);
        }
        self.retired.remove(&action);
        Ok(ForgetBegin::LegacyNoCheckpointFinalized)
    }

    /// Explicit user Forget phase 1: durably persist the exact immutable
    /// receipt/hub/device/scope and pending hub-revoke intent before deleting
    /// the credential or retiring authority. Returns exact-scope local purge
    /// work; hub revoke is retried separately with fresh identity/Home auth.
    pub fn begin_combined_forget(&mut self, action: Uuid) -> Result<ForgetProgress, ApprovalError> {
        if action.is_nil() {
            return Err(ApprovalError::Invalid("action"));
        }
        let index = self.index_of(action)?;
        match self.data.records[index].clone() {
            Record::Remembered {
                metadata,
                receipt,
                local_generation,
                ..
            } => {
                let scope = purge_scope_for(self.data.device, &metadata, receipt)?;
                let intent = ServerRevokeIntent {
                    receipt,
                    hub: metadata.hub.clone(),
                    device: self.data.device,
                    scope,
                };
                // Retire local use before persistence so a failed save cannot
                // leave authority usable in this process; the credential is
                // deleted only after the durable intent commits.
                self.retired.insert(action);
                let mut next = self.data.clone();
                next.records[index] = Record::ForgetPendingRevoke {
                    action,
                    local_generation: local_generation.saturating_add(1),
                    metadata,
                    intent,
                    local_purge_complete: false,
                    hub_revoke_complete: false,
                };
                self.save_next(next)?;
                let _ = self.vault.delete(action);
                self.combined_forget_progress(action)
            }
            Record::Unconfirmed {
                metadata,
                local_generation,
                ..
            }
            | Record::UnconfirmedCommitAttempted {
                metadata,
                local_generation,
                ..
            }
            | Record::ForgetPending {
                metadata,
                local_generation,
                receipt: None,
                purge_scope: None,
                ..
            } => {
                self.retired.insert(action);
                let mut next = self.data.clone();
                next.records[index] = Record::ForgetPendingCommit {
                    action,
                    local_generation: local_generation.saturating_add(1),
                    metadata,
                };
                self.save_next(next)?;
                let _ = self.vault.delete(action);
                self.combined_forget_progress(action)
            }
            Record::ForgetPendingCommit { .. } => {
                self.retired.insert(action);
                let _ = self.vault.delete(action);
                self.combined_forget_progress(action)
            }
            Record::ForgetPendingRevoke { .. } => {
                self.retired.insert(action);
                let _ = self.vault.delete(action);
                self.combined_forget_progress(action)
            }
            Record::ForgetPending {
                metadata,
                receipt: Some(receipt),
                purge_scope: Some(scope),
                local_generation,
                ..
            } => {
                if purge_scope_for(self.data.device, &metadata, receipt)? != scope {
                    return Err(ApprovalError::Invalid("forget scope"));
                }
                let intent = ServerRevokeIntent {
                    receipt,
                    hub: metadata.hub.clone(),
                    device: self.data.device,
                    scope,
                };
                self.retired.insert(action);
                let mut next = self.data.clone();
                // Upgrade an older local-only tombstone conservatively: the
                // hub revoke is required and a local purge ack must be newly
                // confirmed even if an older process believed it was done.
                next.records[index] = Record::ForgetPendingRevoke {
                    action,
                    local_generation,
                    metadata,
                    intent,
                    local_purge_complete: false,
                    hub_revoke_complete: false,
                };
                self.save_next(next)?;
                let _ = self.vault.delete(action);
                self.combined_forget_progress(action)
            }
            Record::Preparing { .. }
            | Record::UnconfirmedNeverSent { .. }
            | Record::ForgetPendingNeverSent { .. } => match self.begin_forget(action)? {
                ForgetBegin::LegacyNoCheckpointFinalized => Ok(ForgetProgress::Forgotten),
                ForgetBegin::PurgePending(_) => Err(ApprovalError::Changed),
            },
            Record::ForgetPending { .. } => Err(ApprovalError::StorageCorrupt),
            Record::ForgottenRevoked { .. } => Ok(ForgetProgress::Forgotten),
            // An older local-only finalized record is not silently promoted
            // to complete combined Forget: no hub-revoke proof exists and the
            // old final record no longer retains the hub machine identity.
            Record::Forgotten { .. } => Err(ApprovalError::ForgottenLocalOnly),
        }
    }

    /// Return the exact non-secret retry target for a combined Forget pending
    /// hub revocation. Old local-only pending tombstones are upgraded only via
    /// `begin_combined_forget`, never silently classified complete here.
    pub fn combined_forget_target(&self, action: Uuid) -> Result<ForgetRetryTarget, ApprovalError> {
        if action.is_nil() {
            return Err(ApprovalError::Invalid("action"));
        }
        let record = self.find(action)?;
        match record {
            Record::ForgetPendingCommit { metadata, .. } => Ok(ForgetRetryTarget {
                action,
                token: None,
                metadata: metadata.clone(),
                device: self.data.device,
                receipt: None,
                local_purge_complete: false,
                hub_revoke_complete: false,
            }),
            Record::ForgetPendingRevoke {
                local_generation,
                metadata,
                intent,
                local_purge_complete,
                hub_revoke_complete,
                ..
            } => {
                let token = ForgetToken {
                    action,
                    local_generation: *local_generation,
                    device: self.data.device,
                    scope: intent.scope.clone(),
                };
                Ok(ForgetRetryTarget {
                    action,
                    token: Some(token),
                    metadata: metadata.clone(),
                    device: self.data.device,
                    receipt: Some(intent.receipt),
                    local_purge_complete: *local_purge_complete,
                    hub_revoke_complete: *hub_revoke_complete,
                })
            }
            _ => Err(ApprovalError::Changed),
        }
    }

    /// Acknowledge the native checkpoint bridge's verified durable purge
    /// receipt. This changes only the local-purge half; Forgotten is recorded
    /// only if the matching hub revocation was already verified as well.
    pub fn acknowledge_combined_purge(
        &mut self,
        action: Uuid,
        token: &ForgetToken,
        completion: &PurgeCompletion,
    ) -> Result<ForgetProgress, ApprovalError> {
        if action.is_nil()
            || token.action.is_nil()
            || token.device.is_nil()
            || token.local_generation == 0
        {
            return Err(ApprovalError::Invalid("forget token"));
        }
        validate_purge_scope(&token.scope)?;
        let index = self.index_of(action)?;
        match self.data.records[index].clone() {
            Record::ForgetPendingRevoke {
                metadata,
                intent,
                local_generation,
                local_purge_complete,
                hub_revoke_complete,
                ..
            } => {
                if token.action != action
                    || token.device != self.data.device
                    || token.local_generation != local_generation
                    || token.scope != intent.scope
                    || intent.device != self.data.device
                    || intent.hub != metadata.hub
                    || purge_scope_for(self.data.device, &metadata, intent.receipt)? != intent.scope
                {
                    return Err(ApprovalError::Changed);
                }
                if !completion.matches(token) {
                    return Err(ApprovalError::Changed);
                }
                if !local_purge_complete {
                    let mut next = self.data.clone();
                    next.records[index] = Record::ForgetPendingRevoke {
                        action,
                        local_generation,
                        metadata,
                        intent,
                        local_purge_complete: true,
                        hub_revoke_complete,
                    };
                    self.save_next(next)?;
                }
                self.combined_forget_progress(action)
            }
            Record::ForgottenRevoked { finalized, .. }
                if finalized == *token && completion.matches(token) =>
            {
                Ok(ForgetProgress::Forgotten)
            }
            _ => Err(ApprovalError::Changed),
        }
    }

    /// Record a verified matching hub revoke/already-revoked observation.
    /// The caller must have verified the exact receipt through the hub API or
    /// a matching approvals-list entry before calling this store boundary.
    pub fn confirm_hub_revoke(
        &mut self,
        action: Uuid,
        receipt: Receipt,
    ) -> Result<ForgetProgress, ApprovalError> {
        if action.is_nil() {
            return Err(ApprovalError::Invalid("action"));
        }
        let index = self.index_of(action)?;
        match self.data.records[index].clone() {
            Record::ForgetPendingRevoke {
                local_generation,
                metadata,
                intent,
                local_purge_complete,
                hub_revoke_complete,
                ..
            } => {
                if receipt != intent.receipt
                    || intent.hub != metadata.hub
                    || intent.device != self.data.device
                    || purge_scope_for(self.data.device, &metadata, receipt)? != intent.scope
                {
                    return Err(ApprovalError::Changed);
                }
                if !hub_revoke_complete {
                    let mut next = self.data.clone();
                    next.records[index] = Record::ForgetPendingRevoke {
                        action,
                        local_generation,
                        metadata,
                        intent,
                        local_purge_complete,
                        hub_revoke_complete: true,
                    };
                    self.save_next(next)?;
                }
                self.combined_forget_progress(action)
            }
            Record::ForgottenRevoked { finalized, .. }
                if finalized.action == action
                    && finalized.scope.approval == receipt.id
                    && finalized.scope.generation == receipt.generation
                    && finalized.scope.device == self.data.device
                    && finalized.device == self.data.device =>
            {
                Ok(ForgetProgress::Forgotten)
            }
            _ => Err(ApprovalError::Changed),
        }
    }

    fn combined_forget_progress(&mut self, action: Uuid) -> Result<ForgetProgress, ApprovalError> {
        let index = self.index_of(action)?;
        match self.data.records[index].clone() {
            Record::ForgetPendingCommit { .. } => Ok(ForgetProgress::Pending {
                token: None,
                local_purge_complete: false,
                hub_revoke_complete: false,
            }),
            Record::ForgetPendingRevoke {
                local_generation,
                intent,
                local_purge_complete,
                hub_revoke_complete,
                ..
            } => {
                let token = ForgetToken {
                    action,
                    local_generation,
                    device: self.data.device,
                    scope: intent.scope,
                };
                if local_purge_complete && hub_revoke_complete {
                    if self.vault.delete(action).is_err() {
                        return Err(ApprovalError::CleanupPending);
                    }
                    let mut next = self.data.clone();
                    next.records[index] = Record::ForgottenRevoked {
                        action,
                        local_generation: local_generation.saturating_add(1),
                        finalized: token,
                    };
                    self.save_next(next)?;
                    self.retired.remove(&action);
                    Ok(ForgetProgress::Forgotten)
                } else {
                    Ok(ForgetProgress::Pending {
                        token: Some(token),
                        local_purge_complete,
                        hub_revoke_complete,
                    })
                }
            }
            Record::ForgottenRevoked { .. } => Ok(ForgetProgress::Forgotten),
            _ => Err(ApprovalError::Changed),
        }
    }

    /// Write the durable commit-attempt marker before any commit request is
    /// sent. The returned operation is the new fence for a possible receipt.
    pub fn mark_commit_attempt(
        &mut self,
        action: Uuid,
        operation: &Operation,
    ) -> Result<Operation, ApprovalError> {
        let index = self.index_of(action)?;
        let record = self.data.records[index].clone();
        self.check_operation(&record, operation)?;
        let Record::UnconfirmedNeverSent {
            local_generation,
            metadata,
            ..
        } = record
        else {
            return Err(ApprovalError::Changed);
        };
        let next_generation = local_generation.saturating_add(1);
        let mut next = self.data.clone();
        next.records[index] = Record::UnconfirmedCommitAttempted {
            action,
            local_generation: next_generation,
            metadata,
        };
        self.save_next(next)?;
        Ok(Operation {
            action,
            local_generation: next_generation,
        })
    }

    /// Remove a definitively failed (never-committed) attempt record after
    /// credential cleanup. A concurrent combined Forget keeps its own pending
    /// record instead; only the exact attempted marker is cleaned here.
    pub fn cleanup_unconfirmed_attempt(
        &mut self,
        action: Uuid,
        operation: &Operation,
    ) -> Result<(), ApprovalError> {
        let index = self.index_of(action)?;
        let record = self.data.records[index].clone();
        if !matches!(record, Record::UnconfirmedCommitAttempted { .. })
            || record.action() != operation.action
            || record.local_generation() != operation.local_generation
        {
            return Ok(());
        }
        if self.vault.delete(action).is_err() {
            return Err(ApprovalError::CleanupPending);
        }
        let mut next = self.data.clone();
        next.records.remove(index);
        self.save_next(next)?;
        self.retired.remove(&action);
        Ok(())
    }

    /// Adopt a verified matching hub receipt into a receipt-less combined
    /// Forget reconciled by exact action. The rollback-safe transition keeps
    /// the same pending local generation and exact derived purge scope.
    pub fn adopt_combined_receipt(
        &mut self,
        action: Uuid,
        receipt: Receipt,
    ) -> Result<ForgetProgress, ApprovalError> {
        let index = self.index_of(action)?;
        let record = self.data.records[index].clone();
        let Record::ForgetPendingCommit {
            local_generation,
            metadata,
            ..
        } = record
        else {
            return Err(ApprovalError::Changed);
        };
        validate_receipt_for(&receipt, action, &metadata.hub)?;
        let scope = purge_scope_for(self.data.device, &metadata, receipt)?;
        let intent = ServerRevokeIntent {
            receipt,
            hub: metadata.hub.clone(),
            device: self.data.device,
            scope,
        };
        let mut next = self.data.clone();
        next.records[index] = Record::ForgetPendingRevoke {
            action,
            local_generation,
            metadata,
            intent,
            local_purge_complete: false,
            hub_revoke_complete: false,
        };
        self.save_next(next)?;
        self.combined_forget_progress(action)
    }

    /// Record the hub's commit receipt after the network call. If combined
    /// Forget was started while the commit was in flight, adopt the receipt
    /// into its pending intent instead of resurrecting remembered authority.
    pub fn record_commit_receipt(
        &mut self,
        action: Uuid,
        operation: &Operation,
        receipt: Receipt,
    ) -> Result<CommitReceiptOutcome, ApprovalError> {
        validate_receipt_format(&receipt)?;
        if operation.action() != action {
            return Err(ApprovalError::Changed);
        }
        let index = self.index_of(action)?;
        let record = self.data.records[index].clone();
        let metadata = record.metadata().cloned().ok_or(ApprovalError::NotFound)?;
        validate_receipt_for(&receipt, action, &metadata.hub)?;
        match record {
            Record::UnconfirmedCommitAttempted { .. } => {
                self.confirm_receipt(operation, receipt)?;
                Ok(CommitReceiptOutcome::Remembered)
            }
            Record::ForgetPendingCommit { .. } => {
                let progress = self.adopt_combined_receipt(action, receipt)?;
                Ok(CommitReceiptOutcome::ForgetPending(progress))
            }
            Record::ForgetPendingRevoke { intent, .. } if intent.receipt == receipt => Ok(
                CommitReceiptOutcome::ForgetPending(self.combined_forget_progress(action)?),
            ),
            _ => Err(ApprovalError::Changed),
        }
    }

    /// Explicit Forget phase 2: finalize a pending scoped Forget only after
    /// the exact token's durable checkpoint fence+purge completion is supplied.
    /// Same-token retries are idempotent; mismatched, stale or retargeted
    /// tokens/completions are refused and the scope metadata remains pending.
    pub fn finalize_forget(
        &mut self,
        token: &ForgetToken,
        completion: &PurgeCompletion,
    ) -> Result<ForgetOutcome, ApprovalError> {
        if token.action.is_nil() || token.device.is_nil() || token.local_generation == 0 {
            return Err(ApprovalError::Invalid("forget token"));
        }
        validate_purge_scope(&token.scope)?;
        let index = self.index_of(token.action)?;
        match self.data.records[index].clone() {
            Record::Forgotten {
                finalized: Some(previous),
                ..
            } => {
                if previous == *token && completion.matches(token) {
                    Ok(ForgetOutcome::Forgotten)
                } else {
                    Err(ApprovalError::Stale)
                }
            }
            Record::ForgottenRevoked { finalized, .. } => {
                if finalized == *token && completion.matches(token) {
                    Ok(ForgetOutcome::Forgotten)
                } else {
                    Err(ApprovalError::Stale)
                }
            }
            Record::ForgetPendingRevoke { .. } => Err(ApprovalError::Changed),
            Record::Forgotten {
                finalized: None, ..
            } => Err(ApprovalError::Stale),
            Record::ForgetPending {
                metadata,
                receipt: Some(receipt),
                purge_scope: Some(scope),
                local_generation,
                ..
            } => {
                if token.device != self.data.device
                    || scope != token.scope
                    || purge_scope_for(self.data.device, &metadata, receipt)? != token.scope
                {
                    return Err(ApprovalError::Changed);
                }
                if local_generation != token.local_generation {
                    return Err(ApprovalError::Stale);
                }
                if !completion.matches(token) {
                    return Err(ApprovalError::Changed);
                }
                self.retired.insert(token.action);
                // Re-delete idempotently so a token reconstructed after a
                // crash between tombstone and keychain cleanup cannot finalize
                // while the credential still exists.
                if self.vault.delete(token.action).is_err() {
                    return Err(ApprovalError::CleanupPending);
                }
                let mut next = self.data.clone();
                next.records[index] = Record::Forgotten {
                    action: token.action,
                    local_generation: local_generation.saturating_add(1),
                    finalized: Some(token.clone()),
                };
                self.save_next(next)?;
                self.retired.remove(&token.action);
                Ok(ForgetOutcome::Forgotten)
            }
            _ => Err(ApprovalError::Changed),
        }
    }

    fn find(&self, action: Uuid) -> Result<&Record, ApprovalError> {
        self.data
            .records
            .iter()
            .find(|record| record.action() == action)
            .ok_or(ApprovalError::NotFound)
    }

    fn index_of(&self, action: Uuid) -> Result<usize, ApprovalError> {
        self.data
            .records
            .iter()
            .position(|record| record.action() == action)
            .ok_or(ApprovalError::NotFound)
    }

    fn check_active(&self, record: &Record) -> Result<(), ApprovalError> {
        if matches!(
            record,
            Record::ForgetPending { .. }
                | Record::ForgetPendingNeverSent { .. }
                | Record::ForgetPendingCommit { .. }
                | Record::ForgetPendingRevoke { .. }
                | Record::Forgotten { .. }
                | Record::ForgottenRevoked { .. }
        ) {
            return Err(ApprovalError::Forgotten);
        }
        if self.retired.contains(&record.action()) {
            return Err(ApprovalError::Retired);
        }
        if matches!(record, Record::Preparing { .. }) {
            return Err(ApprovalError::NotConfirmed);
        }
        Ok(())
    }

    fn check_operation(&self, record: &Record, operation: &Operation) -> Result<(), ApprovalError> {
        self.check_active(record)?;
        if record.action() != operation.action
            || record.local_generation() != operation.local_generation
        {
            return Err(ApprovalError::Stale);
        }
        Ok(())
    }

    fn load_credential(&mut self, action: Uuid) -> Result<SecretCredential, ApprovalError> {
        match self.vault.load(action) {
            Ok(Some(credential)) => Ok(credential),
            Ok(None) | Err(VaultError::Unavailable) | Err(VaultError::Invalid) => {
                Err(ApprovalError::VaultUnavailable)
            }
        }
    }

    fn save_next(&mut self, next: StoreData) -> Result<(), ApprovalError> {
        next.validate()?;
        let bytes = serde_json::to_vec(&next).map_err(|_| ApprovalError::StorageUnavailable)?;
        if bytes.len() > MAX_BYTES {
            return Err(ApprovalError::Full);
        }
        self.persistence
            .save(&bytes)
            .map_err(|_| ApprovalError::StorageUnavailable)?;
        self.data = next;
        Ok(())
    }
}

fn persistence_error(error: PersistenceError) -> ApprovalError {
    match error {
        PersistenceError::Unavailable => ApprovalError::StorageUnavailable,
        PersistenceError::Corrupt => ApprovalError::StorageCorrupt,
        PersistenceError::Locked => ApprovalError::AlreadyOpen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct VaultState {
        entries: std::collections::BTreeMap<Uuid, SecretCredential>,
        fail_load: bool,
        fail_load_invalid: bool,
        fail_store: bool,
        fail_delete: bool,
        stores: usize,
        loads: usize,
        deletes: usize,
    }

    #[derive(Clone, Default)]
    struct FakeVault(Rc<RefCell<VaultState>>);

    impl CredentialVault for FakeVault {
        fn store(&mut self, action: Uuid, credential: &SecretCredential) -> Result<(), VaultError> {
            let mut state = self.0.borrow_mut();
            state.stores += 1;
            if state.fail_store {
                return Err(VaultError::Unavailable);
            }
            state.entries.insert(action, credential.clone());
            Ok(())
        }

        fn load(&mut self, action: Uuid) -> Result<Option<SecretCredential>, VaultError> {
            let mut state = self.0.borrow_mut();
            state.loads += 1;
            if state.fail_load {
                return Err(VaultError::Unavailable);
            }
            if state.fail_load_invalid {
                return Err(VaultError::Invalid);
            }
            Ok(state.entries.get(&action).cloned())
        }

        fn delete(&mut self, action: Uuid) -> Result<(), VaultError> {
            let mut state = self.0.borrow_mut();
            state.deletes += 1;
            if state.fail_delete {
                return Err(VaultError::Unavailable);
            }
            state.entries.remove(&action);
            Ok(())
        }
    }

    #[derive(Default)]
    struct PersistState {
        bytes: Option<Vec<u8>>,
        fail_load: Option<PersistenceError>,
        fail_save: bool,
        fail_save_at: BTreeSet<usize>,
        save_calls: usize,
    }

    #[derive(Clone, Default)]
    struct FakePersistence(Rc<RefCell<PersistState>>);

    impl ApprovalPersistence for FakePersistence {
        fn load(&mut self) -> Result<Option<Vec<u8>>, PersistenceError> {
            let state = self.0.borrow();
            if let Some(error) = state.fail_load {
                return Err(error);
            }
            Ok(state.bytes.clone())
        }

        fn save(&mut self, bytes: &[u8]) -> Result<(), PersistenceError> {
            let mut state = self.0.borrow_mut();
            state.save_calls += 1;
            if state.fail_save || state.fail_save_at.contains(&state.save_calls) {
                return Err(PersistenceError::Unavailable);
            }
            state.bytes = Some(bytes.to_vec());
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakePurge {
        fail: Option<PurgeError>,
        purged: Vec<PurgeScope>,
    }

    impl CheckpointPurge for FakePurge {
        fn fence_and_purge(&mut self, token: &ForgetToken) -> Result<PurgeCompletion, PurgeError> {
            if let Some(error) = self.fail {
                return Err(error);
            }
            self.purged.push(token.scope().clone());
            Ok(PurgeCompletion::fake_bridge(token))
        }
    }

    fn purge_and_finalize(
        store: &mut ScopedApprovals<FakePersistence, FakeVault>,
        token: &ForgetToken,
        purge: &mut FakePurge,
    ) -> Result<ForgetOutcome, ApprovalError> {
        let completion = purge
            .fence_and_purge(token)
            .map_err(|_| ApprovalError::CleanupPending)?;
        store.finalize_forget(token, &completion)
    }

    fn purge_pending(
        fixture: &mut Fixture,
        action: Uuid,
        purge: &mut FakePurge,
    ) -> Result<ForgetOutcome, ApprovalError> {
        match fixture.store.begin_forget(action)? {
            ForgetBegin::PurgePending(token) => {
                let completion = purge
                    .fence_and_purge(&token)
                    .map_err(|_| ApprovalError::CleanupPending)?;
                fixture.store.finalize_forget(&token, &completion)
            }
            ForgetBegin::LegacyNoCheckpointFinalized => Ok(ForgetOutcome::Forgotten),
        }
    }

    struct Fixture {
        persistence: FakePersistence,
        vault: FakeVault,
        store: ScopedApprovals<FakePersistence, FakeVault>,
    }

    impl Fixture {
        fn new() -> Self {
            let persistence = FakePersistence::default();
            let vault = FakeVault::default();
            let store = ScopedApprovals::open_with(persistence.clone(), vault.clone()).unwrap();
            Self {
                persistence,
                vault,
                store,
            }
        }

        fn reopen(&mut self) {
            self.store =
                ScopedApprovals::open_with(self.persistence.clone(), self.vault.clone()).unwrap();
        }
    }

    fn hub() -> HubIdentity {
        HubIdentity {
            machine: "studio".into(),
            installation: Uuid::new_v4(),
        }
    }

    fn module(id: &str) -> Destination {
        Destination::Module { id: id.into() }
    }

    fn prepare(fixture: &mut Fixture, id: &str, label: &str) -> PreparedApproval {
        fixture
            .store
            .prepare(hub(), module(id), label.into())
            .unwrap()
    }

    fn prepared_and_remembered(
        fixture: &mut Fixture,
        id: &str,
        label: &str,
    ) -> (Uuid, Operation, Receipt) {
        let hub = hub();
        let prepared = fixture
            .store
            .prepare(hub.clone(), module(id), label.into())
            .unwrap();
        let operation = fixture.store.operation(prepared.action).unwrap();
        let review = VerifiedReview {
            review: Uuid::new_v4(),
            action: prepared.action,
            device: fixture.store.device(),
            machine: hub.machine.clone(),
            destination: module(id),
            expires_in_secs: 120,
        };
        let _commit = fixture.store.authorize_commit(&operation, &review).unwrap();
        let receipt = Receipt {
            installation: hub.installation,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            action: prepared.action,
        };
        fixture.store.confirm_receipt(&operation, receipt).unwrap();
        let operation = fixture.store.operation(prepared.action).unwrap();
        (prepared.action, operation, receipt)
    }

    fn receipt_for(hub: &HubIdentity, action: Uuid) -> Receipt {
        Receipt {
            installation: hub.installation,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            action,
        }
    }

    #[test]
    fn credentials_are_redacted_and_metadata_never_contains_secrets() {
        let credential = SecretCredential::generate();
        assert_eq!(credential.expose().len(), 43);
        assert_eq!(format!("{credential:?}"), "[redacted]");
        assert!(SecretCredential::parse(credential.expose()).is_some());
        assert_ne!(SecretCredential::generate().expose(), credential.expose());

        let mut fixture = Fixture::new();
        let hub = hub();
        let prepared = fixture
            .store
            .prepare(hub.clone(), module("notes"), "Notes".into())
            .unwrap();
        let operation = fixture.store.operation(prepared.action).unwrap();
        let review = VerifiedReview {
            review: Uuid::new_v4(),
            action: prepared.action,
            device: fixture.store.device(),
            machine: hub.machine.clone(),
            destination: module("notes"),
            expires_in_secs: 120,
        };
        let commit = fixture.store.authorize_commit(&operation, &review).unwrap();
        let secret = commit.credential().expose().to_owned();
        assert!(!format!("{commit:?}").contains(&secret));
        let receipt = receipt_for(&hub, prepared.action);
        fixture.store.confirm_receipt(&operation, receipt).unwrap();
        let renewal = fixture
            .store
            .authorize_renew(&fixture.store.operation(prepared.action).unwrap())
            .unwrap();
        assert!(!format!("{renewal:?}").contains(&secret));
        assert_eq!(renewal.credential().expose(), secret);

        let raw = fixture.persistence.0.borrow().bytes.clone().unwrap();
        let text = String::from_utf8(raw).unwrap();
        assert!(!text.contains(&secret));
        assert!(!text.contains("\"credential\""));
        let summaries = fixture.store.list().unwrap();
        let serialized = serde_json::to_string(&summaries).unwrap();
        assert!(!serialized.contains(&secret));
        assert!(!serialized.contains("credential"));
        assert!(fixture.store.describe(prepared.action).unwrap().is_some());
    }

    #[test]
    fn known_never_sent_unconfirmed_forget_uses_explicit_no_checkpoint_branch() {
        let mut fixture = Fixture::new();
        let hub = hub();
        let prepared = fixture
            .store
            .prepare(hub, module("notes"), "Notes".into())
            .unwrap();
        assert!(
            fixture
                .vault
                .0
                .borrow()
                .entries
                .contains_key(&prepared.action)
        );
        assert_eq!(
            fixture.store.begin_forget(prepared.action),
            Ok(ForgetBegin::LegacyNoCheckpointFinalized)
        );
        assert!(
            !fixture
                .vault
                .0
                .borrow()
                .entries
                .contains_key(&prepared.action)
        );
        assert_eq!(
            fixture
                .store
                .describe(prepared.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::ForgottenLocalOnly
        );
        assert_eq!(fixture.store.list().unwrap().len(), 0);
        assert_eq!(
            fixture.store.begin_forget(prepared.action),
            Err(ApprovalError::Forgotten)
        );
    }

    #[test]
    fn legacy_plain_unconfirmed_is_conservatively_may_have_committed() {
        // Older storage could have sent a commit without recording an attempt.
        // Plain phase "unconfirmed" must never be treated as provably never sent.
        let device = Uuid::new_v4();
        let hub = hub();
        let action = Uuid::new_v4();
        let metadata = ApprovalMetadata {
            hub: hub.clone(),
            destination: module("notes"),
            label: "Notes".into(),
            created_at_ms: 1,
        };
        let data = StoreData {
            version: SCHEMA_VERSION,
            device,
            records: vec![Record::Unconfirmed {
                action,
                local_generation: 2,
                metadata: metadata.clone(),
            }],
        };
        let json = serde_json::to_value(&data).unwrap();
        assert_eq!(json["records"][0]["phase"], "unconfirmed");
        let persistence = FakePersistence::default();
        persistence.0.borrow_mut().bytes = Some(serde_json::to_vec(&json).unwrap());
        let mut store = ScopedApprovals::open_with(persistence, FakeVault::default()).unwrap();
        assert_eq!(
            store.describe(action).unwrap().unwrap().state,
            ApprovalState::UnconfirmedCommitAttempted(metadata)
        );
        let operation = store.operation(action).unwrap();
        let review = VerifiedReview {
            review: Uuid::new_v4(),
            action,
            device,
            machine: hub.machine.clone(),
            destination: module("notes"),
            expires_in_secs: 120,
        };
        assert_eq!(
            store.authorize_commit(&operation, &review).map(|_| ()),
            Err(ApprovalError::Changed)
        );
        assert_eq!(
            store.mark_commit_attempt(action, &operation),
            Err(ApprovalError::Changed)
        );
        // No safe clean cancellation/no-checkpoint finalization.
        assert_eq!(store.begin_forget(action), Err(ApprovalError::Changed));
        let pending = store.begin_combined_forget(action).unwrap();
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
            store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPendingCommit(_)
        ));
        assert_eq!(store.begin_forget(action), Err(ApprovalError::Forgotten));

        // Older unscoped ForgetPending may derive from an old unmarked
        // Unconfirmed after a commit was sent; it is likewise conservative.
        let legacy_pending_device = Uuid::new_v4();
        let legacy_pending_action = Uuid::new_v4();
        let legacy_pending = StoreData {
            version: SCHEMA_VERSION,
            device: legacy_pending_device,
            records: vec![Record::ForgetPending {
                action: legacy_pending_action,
                local_generation: 3,
                metadata: ApprovalMetadata {
                    hub: hub.clone(),
                    destination: module("notes"),
                    label: "Old pending".into(),
                    created_at_ms: 1,
                },
                receipt: None,
                purge_scope: None,
            }],
        };
        let pending_json = serde_json::to_value(&legacy_pending).unwrap();
        assert_eq!(pending_json["records"][0]["phase"], "forget_pending");
        let pending_persistence = FakePersistence::default();
        pending_persistence.0.borrow_mut().bytes = Some(serde_json::to_vec(&pending_json).unwrap());
        let mut pending_store =
            ScopedApprovals::open_with(pending_persistence, FakeVault::default()).unwrap();
        assert!(matches!(
            pending_store
                .describe(legacy_pending_action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::ForgetPendingCommit(_)
        ));
        assert_eq!(
            pending_store.begin_forget(legacy_pending_action),
            Err(ApprovalError::Changed)
        );
        assert_eq!(
            pending_store
                .begin_combined_forget(legacy_pending_action)
                .unwrap(),
            ForgetProgress::Pending {
                token: None,
                local_purge_complete: false,
                hub_revoke_complete: false,
            }
        );
        assert!(matches!(
            pending_store
                .describe(legacy_pending_action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::ForgetPendingCommit(_)
        ));
        pending_store
            .begin_forget(legacy_pending_action)
            .expect_err("pending may-have-committed state cannot legacy-finalize");
    }

    #[test]
    fn review_and_commit_are_explicit_and_exact_identity_cannot_be_retargeted() {
        let mut fixture = Fixture::new();
        let hub = hub();
        let prepared = fixture
            .store
            .prepare(hub.clone(), module("notes"), "Notes".into())
            .unwrap();
        let operation = fixture.store.operation(prepared.action).unwrap();
        let review = VerifiedReview {
            review: Uuid::new_v4(),
            action: prepared.action,
            device: fixture.store.device(),
            machine: hub.machine.clone(),
            destination: module("notes"),
            expires_in_secs: 120,
        };
        let mut wrong_hub = review.clone();
        wrong_hub.machine = "other".into();
        assert_eq!(
            fixture
                .store
                .authorize_commit(&operation, &wrong_hub)
                .map(|_| ()),
            Err(ApprovalError::Changed)
        );
        let mut wrong_device = review.clone();
        wrong_device.device = Uuid::new_v4();
        assert_eq!(
            fixture
                .store
                .authorize_commit(&operation, &wrong_device)
                .map(|_| ()),
            Err(ApprovalError::Changed)
        );
        let mut wrong_destination = review.clone();
        wrong_destination.destination = module("other");
        assert_eq!(
            fixture
                .store
                .authorize_commit(&operation, &wrong_destination)
                .map(|_| ()),
            Err(ApprovalError::Changed)
        );
        let mut wrong_action = review.clone();
        wrong_action.action = Uuid::new_v4();
        assert_eq!(
            fixture
                .store
                .authorize_commit(&operation, &wrong_action)
                .map(|_| ()),
            Err(ApprovalError::Changed)
        );
        let mut expired = review.clone();
        expired.expires_in_secs = 121;
        assert_eq!(
            fixture
                .store
                .authorize_commit(&operation, &expired)
                .map(|_| ()),
            Err(ApprovalError::Invalid("review"))
        );
        match &fixture.store.list().unwrap()[0].state {
            ApprovalState::Unconfirmed(metadata) => {
                assert_eq!(metadata.hub, hub);
                assert_eq!(metadata.destination, module("notes"));
                assert_eq!(metadata.label, "Notes");
                assert!(metadata.created_at_ms > 0);
            }
            other => panic!("expected unconfirmed, got {other:?}"),
        }

        let commit = fixture.store.authorize_commit(&operation, &review).unwrap();
        assert_eq!(commit.review, review.review);
        assert_eq!(commit.hub, hub);
        assert_eq!(commit.device, fixture.store.device());

        let mut wrong_installation = receipt_for(&hub, prepared.action);
        wrong_installation.installation = Uuid::new_v4();
        assert_eq!(
            fixture
                .store
                .confirm_receipt(&operation, wrong_installation),
            Err(ApprovalError::Changed)
        );
        let mut wrong_receipt_action = receipt_for(&hub, prepared.action);
        wrong_receipt_action.action = Uuid::new_v4();
        assert_eq!(
            fixture
                .store
                .confirm_receipt(&operation, wrong_receipt_action),
            Err(ApprovalError::Changed)
        );
        let receipt = receipt_for(&hub, prepared.action);
        fixture.store.confirm_receipt(&operation, receipt).unwrap();
        fixture.store.confirm_receipt(&operation, receipt).unwrap();
        let replacement = receipt_for(&hub, prepared.action);
        assert_eq!(
            fixture.store.confirm_receipt(&operation, replacement),
            Err(ApprovalError::Changed)
        );
        let renewed = fixture
            .store
            .authorize_renew(&fixture.store.operation(prepared.action).unwrap())
            .unwrap();
        assert_eq!(renewed.receipt, receipt);
        assert_eq!(renewed.credential().expose(), commit.credential().expose());
        assert_eq!(
            fixture.store.authorize_renew(&operation).map(|_| ()),
            Err(ApprovalError::Stale)
        );
    }

    #[test]
    fn canonical_identifiers_and_scope_are_validated_before_storage() {
        let mut fixture = Fixture::new();
        let hub = hub();
        for machine in ["", "local", "../bad", "bad id", &"a".repeat(97)] {
            let mut bad_hub = hub.clone();
            bad_hub.machine = machine.into();
            assert!(matches!(
                fixture
                    .store
                    .prepare(bad_hub, module("notes"), "Notes".into()),
                Err(ApprovalError::Invalid(_))
            ));
        }
        let mut nil_installation = hub.clone();
        nil_installation.installation = Uuid::nil();
        assert!(matches!(
            fixture
                .store
                .prepare(nil_installation, module("notes"), "Notes".into()),
            Err(ApprovalError::Invalid(_))
        ));
        for id in ["", "../bad", "-bad", "bad id", &"a".repeat(97)] {
            assert!(matches!(
                fixture
                    .store
                    .prepare(hub.clone(), module(id), "Notes".into()),
                Err(ApprovalError::Invalid(_))
            ));
        }
        for label in ["bad\nlabel", &"x".repeat(201)] {
            assert!(matches!(
                fixture
                    .store
                    .prepare(hub.clone(), module("notes"), label.into()),
                Err(ApprovalError::Invalid(_))
            ));
        }
        assert_eq!(fixture.store.list().unwrap().len(), 0);
        assert_eq!(fixture.vault.0.borrow().stores, 0);
        assert_eq!(fixture.persistence.0.borrow().save_calls, 1);
    }

    #[test]
    fn partial_keychain_failure_cleans_up_or_retains_recoverable_intent() {
        let mut fixture = Fixture::new();
        let hub = hub();
        fixture.vault.0.borrow_mut().fail_store = true;
        assert_eq!(
            fixture
                .store
                .prepare(hub.clone(), module("notes"), "Notes".into()),
            Err(ApprovalError::VaultUnavailable)
        );
        assert_eq!(fixture.store.list().unwrap().len(), 0);
        assert_eq!(fixture.vault.0.borrow().entries.len(), 0);
        fixture.vault.0.borrow_mut().fail_store = false;

        fixture.vault.0.borrow_mut().fail_store = true;
        fixture.vault.0.borrow_mut().fail_delete = true;
        assert_eq!(
            fixture
                .store
                .prepare(hub.clone(), module("notes"), "Notes".into()),
            Err(ApprovalError::CleanupPending)
        );
        let pending = fixture.store.list().unwrap();
        assert_eq!(pending.len(), 1);
        let action = pending[0].action;
        match &pending[0].state {
            ApprovalState::ForgetPending {
                receipt,
                purge_scope,
                ..
            } => {
                assert_eq!(*receipt, None);
                assert_eq!(*purge_scope, None);
            }
            other => panic!("expected durable cleanup intent, got {other:?}"),
        }
        assert_eq!(
            fixture.store.operation(action),
            Err(ApprovalError::Forgotten)
        );
        fixture.reopen();
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPending {
                receipt: None,
                purge_scope: None,
                ..
            }
        ));
        assert_eq!(
            fixture.store.operation(action),
            Err(ApprovalError::Forgotten)
        );
        assert_eq!(
            fixture.store.begin_forget(action),
            Err(ApprovalError::CleanupPending)
        );
        fixture.vault.0.borrow_mut().fail_store = false;
        fixture.vault.0.borrow_mut().fail_delete = false;
        assert_eq!(
            fixture.store.begin_forget(action),
            Ok(ForgetBegin::LegacyNoCheckpointFinalized)
        );
        assert_eq!(fixture.store.list().unwrap().len(), 0);
        assert_eq!(fixture.vault.0.borrow().entries.len(), 0);
    }

    #[test]
    fn uncertain_prepare_never_becomes_authority_after_restart() {
        // Keychain store succeeds, but promotion to Unconfirmed fails and both
        // keychain cleanup and cleanup-tombstone persistence fail. The durable
        // Preparing intent is non-authoritative after restart.
        let mut fixture = Fixture::new();
        let first_hub = hub();
        let saves = fixture.persistence.0.borrow().save_calls;
        fixture
            .persistence
            .0
            .borrow_mut()
            .fail_save_at
            .extend([saves + 2, saves + 3]);
        let mut vault = fixture.vault.0.borrow_mut();
        vault.fail_delete = true;
        drop(vault);
        assert_eq!(
            fixture
                .store
                .prepare(first_hub, module("notes"), "Notes".into()),
            Err(ApprovalError::CleanupPending)
        );
        fixture.persistence.0.borrow_mut().fail_save_at.clear();
        assert!(!fixture.vault.0.borrow().entries.is_empty());
        fixture.reopen();
        let action = fixture.store.list().unwrap()[0].action;
        assert!(matches!(
            fixture.store.list().unwrap()[0].state,
            ApprovalState::Preparing(_)
        ));
        assert_eq!(
            fixture.store.operation(action),
            Err(ApprovalError::NotConfirmed)
        );
        fixture.vault.0.borrow_mut().fail_delete = false;
        // `begin_forget` handles non-authoritative preparing intents with the
        // explicit legacy no-checkpoint cleanup path.
        assert_eq!(
            fixture.store.begin_forget(action),
            Ok(ForgetBegin::LegacyNoCheckpointFinalized)
        );
        assert_eq!(fixture.store.list().unwrap().len(), 0);
        assert!(fixture.vault.0.borrow().entries.is_empty());

        // Keychain store fails, cleanup delete succeeds, but both rollback and
        // cleanup-intent writes fail. The durable Preparing intent still cannot
        // authorize anything after restart.
        let mut fixture = Fixture::new();
        let second_hub = hub();
        let saves = fixture.persistence.0.borrow().save_calls;
        fixture
            .persistence
            .0
            .borrow_mut()
            .fail_save_at
            .extend([saves + 2, saves + 3]);
        fixture.vault.0.borrow_mut().fail_store = true;
        assert_eq!(
            fixture
                .store
                .prepare(second_hub, module("notes"), "Notes".into()),
            Err(ApprovalError::CleanupPending)
        );
        fixture.persistence.0.borrow_mut().fail_save_at.clear();
        fixture.vault.0.borrow_mut().fail_store = false;
        fixture.reopen();
        let action = fixture.store.list().unwrap()[0].action;
        assert!(matches!(
            fixture.store.list().unwrap()[0].state,
            ApprovalState::Preparing(_)
        ));
        assert_eq!(
            fixture.store.operation(action),
            Err(ApprovalError::NotConfirmed)
        );
        assert_eq!(
            fixture.store.begin_forget(action),
            Ok(ForgetBegin::LegacyNoCheckpointFinalized)
        );
        assert_eq!(fixture.store.list().unwrap().len(), 0);
        assert!(fixture.vault.0.borrow().entries.is_empty());

        // Keychain store succeeds, promotion fails, keychain cleanup fails, but
        // the cleanup-pending tombstone write succeeds. Restart sees a
        // credential-free pending tombstone rather than preparing/unconfirmed.
        let mut fixture = Fixture::new();
        let third_hub = hub();
        let saves = fixture.persistence.0.borrow().save_calls;
        fixture
            .persistence
            .0
            .borrow_mut()
            .fail_save_at
            .insert(saves + 2);
        fixture.vault.0.borrow_mut().fail_delete = true;
        assert_eq!(
            fixture
                .store
                .prepare(third_hub, module("notes"), "Notes".into()),
            Err(ApprovalError::CleanupPending)
        );
        fixture.persistence.0.borrow_mut().fail_save_at.clear();
        assert!(!fixture.vault.0.borrow().entries.is_empty());
        fixture.reopen();
        let action = fixture.store.list().unwrap()[0].action;
        assert!(matches!(
            fixture.store.list().unwrap()[0].state,
            ApprovalState::ForgetPending {
                receipt: None,
                purge_scope: None,
                ..
            }
        ));
        assert_eq!(
            fixture.store.operation(action),
            Err(ApprovalError::Forgotten)
        );
        fixture.vault.0.borrow_mut().fail_delete = false;
        assert_eq!(
            fixture.store.begin_forget(action),
            Ok(ForgetBegin::LegacyNoCheckpointFinalized)
        );
        assert!(fixture.vault.0.borrow().entries.is_empty());
        assert_eq!(fixture.store.list().unwrap().len(), 0);
    }

    #[test]
    fn partial_keychain_and_metadata_failures_are_fail_closed_and_recoverable() {
        let mut fixture = Fixture::new();
        let hub = hub();

        // Metadata write failure during prepare never touches the keychain.
        fixture.persistence.0.borrow_mut().fail_save = true;
        assert_eq!(
            fixture
                .store
                .prepare(hub.clone(), module("notes"), "Notes".into()),
            Err(ApprovalError::StorageUnavailable)
        );
        assert_eq!(fixture.vault.0.borrow().stores, 0);
        assert_eq!(fixture.store.list().unwrap().len(), 0);
        fixture.persistence.0.borrow_mut().fail_save = false;

        let prepared = fixture
            .store
            .prepare(hub.clone(), module("notes"), "Notes".into())
            .unwrap();
        let operation = fixture.store.operation(prepared.action).unwrap();
        let review = VerifiedReview {
            review: Uuid::new_v4(),
            action: prepared.action,
            device: fixture.store.device(),
            machine: hub.machine.clone(),
            destination: module("notes"),
            expires_in_secs: 120,
        };
        let credential = fixture
            .store
            .authorize_commit(&operation, &review)
            .unwrap()
            .credential()
            .expose()
            .to_owned();
        let receipt = receipt_for(&hub, prepared.action);

        // Failed confirmation preserves the pending intent and credential.
        fixture.persistence.0.borrow_mut().fail_save = true;
        assert_eq!(
            fixture.store.confirm_receipt(&operation, receipt),
            Err(ApprovalError::StorageUnavailable)
        );
        fixture.persistence.0.borrow_mut().fail_save = false;
        let retained = fixture.store.describe(prepared.action).unwrap().unwrap();
        assert!(matches!(retained.state, ApprovalState::Unconfirmed(_)));
        assert_eq!(
            fixture
                .vault
                .0
                .borrow()
                .entries
                .get(&prepared.action)
                .map(|value| value.expose() == credential),
            Some(true)
        );
        fixture.store.confirm_receipt(&operation, receipt).unwrap();
        let remembered = fixture.store.describe(prepared.action).unwrap().unwrap();
        assert!(matches!(remembered.state, ApprovalState::Remembered { .. }));

        // Unavailable keychain fails renewal closed without deleting metadata.
        fixture.vault.0.borrow_mut().fail_load = true;
        let renew_op = fixture.store.operation(prepared.action).unwrap();
        assert_eq!(
            fixture.store.authorize_renew(&renew_op).map(|_| ()),
            Err(ApprovalError::VaultUnavailable)
        );
        assert!(matches!(
            fixture
                .store
                .describe(prepared.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Remembered { .. }
        ));
        fixture.vault.0.borrow_mut().fail_load = false;
        assert_eq!(
            fixture
                .store
                .authorize_renew(&renew_op)
                .unwrap()
                .credential()
                .expose(),
            credential
        );

        // Failed tombstone write keeps the remembered metadata/credential but
        // retires authority in this process; retry converges and B survives.
        let (other_action, other_op, _) = prepared_and_remembered(&mut fixture, "other", "Other");
        let other_credential = fixture
            .store
            .authorize_renew(&other_op)
            .unwrap()
            .credential()
            .expose()
            .to_owned();
        fixture.persistence.0.borrow_mut().fail_save = true;
        assert_eq!(
            fixture.store.begin_forget(prepared.action),
            Err(ApprovalError::StorageUnavailable)
        );
        fixture.persistence.0.borrow_mut().fail_save = false;
        assert_eq!(
            fixture.store.authorize_renew(&renew_op).map(|_| ()),
            Err(ApprovalError::Retired)
        );
        assert!(matches!(
            fixture
                .store
                .describe(prepared.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Remembered { .. }
        ));
        assert_eq!(
            fixture
                .store
                .authorize_renew(&other_op)
                .unwrap()
                .credential()
                .expose(),
            other_credential
        );
        let mut purge = FakePurge::default();
        let token = match fixture.store.begin_forget(prepared.action).unwrap() {
            ForgetBegin::PurgePending(token) => token,
            other => panic!("expected scoped forget pending, got {other:?}"),
        };
        assert_eq!(
            fixture
                .store
                .describe(prepared.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::ForgetPending {
                metadata: match &remembered.state {
                    ApprovalState::Remembered { metadata, .. } => metadata.clone(),
                    _ => unreachable!(),
                },
                receipt: Some(receipt),
                purge_scope: Some(token.scope().clone()),
            }
        );
        assert_eq!(
            purge_and_finalize(&mut fixture.store, &token, &mut purge),
            Ok(ForgetOutcome::Forgotten)
        );
        assert_eq!(
            fixture
                .store
                .describe(prepared.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::ForgottenLocalOnly
        );
        assert!(fixture.store.describe(other_action).unwrap().is_some());

        // Failed final metadata write after credential deletion leaves a
        // retryable pending tombstone with immutable scope; restart retry with
        // the same token converges.
        let (third_action, _, third_receipt) =
            prepared_and_remembered(&mut fixture, "third", "Third");
        let token = match fixture.store.begin_forget(third_action).unwrap() {
            ForgetBegin::PurgePending(token) => token,
            other => panic!("expected scoped forget pending, got {other:?}"),
        };
        assert!(!fixture.vault.0.borrow().entries.contains_key(&third_action));
        let pending = fixture.store.describe(third_action).unwrap().unwrap();
        match pending.state {
            ApprovalState::ForgetPending {
                receipt: Some(receipt),
                purge_scope: Some(scope),
                ..
            } => {
                assert_eq!(receipt, third_receipt);
                assert_eq!(scope, *token.scope());
            }
            other => panic!("expected forget pending with scope, got {other:?}"),
        }
        fixture.persistence.0.borrow_mut().fail_save = true;
        let completion = PurgeCompletion::fake_bridge(&token);
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Err(ApprovalError::StorageUnavailable)
        );
        fixture.persistence.0.borrow_mut().fail_save = false;
        assert!(matches!(
            fixture.store.describe(third_action).unwrap().unwrap().state,
            ApprovalState::ForgetPending {
                receipt: Some(_),
                purge_scope: Some(_),
                ..
            }
        ));
        fixture.reopen();
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Ok(ForgetOutcome::Forgotten)
        );
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Ok(ForgetOutcome::Forgotten)
        );
        assert_eq!(
            fixture.store.describe(third_action).unwrap().unwrap().state,
            ApprovalState::ForgottenLocalOnly
        );
        assert_eq!(
            fixture
                .store
                .authorize_renew(&other_op)
                .unwrap()
                .credential()
                .expose(),
            other_credential
        );
    }

    #[test]
    fn forget_retains_immutable_scope_until_durable_purge_completion_and_finalizes_once() {
        let mut fixture = Fixture::new();
        let (action, operation, receipt) = prepared_and_remembered(&mut fixture, "notes", "Notes");
        let before = fixture.store.describe(action).unwrap().unwrap();
        let ApprovalState::Remembered {
            metadata,
            purge_scope,
            ..
        } = before.state
        else {
            panic!("expected remembered");
        };
        assert_eq!(purge_scope.installation, receipt.installation);
        assert_eq!(purge_scope.approval, receipt.id);
        assert_eq!(purge_scope.generation, receipt.generation);
        assert_eq!(purge_scope.device, fixture.store.device());
        assert_eq!(purge_scope.destination, module("notes"));

        let (other_action, other_op, _) = prepared_and_remembered(&mut fixture, "other", "Other");
        let other_credential = fixture
            .store
            .authorize_renew(&other_op)
            .unwrap()
            .credential()
            .expose()
            .to_owned();

        let deletes = fixture.vault.0.borrow().deletes;
        fixture.vault.0.borrow_mut().fail_delete = true;
        assert_eq!(
            fixture.store.begin_forget(action),
            Err(ApprovalError::CleanupPending)
        );
        assert_eq!(fixture.vault.0.borrow().deletes, deletes + 1);
        // The tombstone is durable, exact scope metadata survives, and
        // authority is already gone before keychain cleanup succeeds.
        let pending = fixture.store.describe(action).unwrap().unwrap();
        match pending.state {
            ApprovalState::ForgetPending {
                metadata: pending_metadata,
                receipt: Some(pending_receipt),
                purge_scope: Some(pending_scope),
            } => {
                assert_eq!(pending_metadata, metadata);
                assert_eq!(pending_receipt, receipt);
                assert_eq!(pending_scope, purge_scope);
            }
            other => panic!("expected forget pending, got {other:?}"),
        }
        assert!(fixture.vault.0.borrow().entries.contains_key(&action));
        assert_eq!(
            fixture.store.authorize_renew(&operation).map(|_| ()),
            Err(ApprovalError::Forgotten)
        );
        assert_eq!(
            fixture
                .store
                .authorize_commit(
                    &operation,
                    &VerifiedReview {
                        review: Uuid::new_v4(),
                        action,
                        device: fixture.store.device(),
                        machine: metadata.hub.machine.clone(),
                        destination: metadata.destination.clone(),
                        expires_in_secs: 120,
                    }
                )
                .map(|_| ()),
            Err(ApprovalError::Forgotten)
        );

        // Independent approval remains usable while cleanup is pending.
        assert_eq!(
            fixture
                .store
                .authorize_renew(&other_op)
                .unwrap()
                .credential()
                .expose(),
            other_credential
        );
        assert!(fixture.store.describe(other_action).unwrap().is_some());

        // Restart sees the credential-free pending tombstone, not an active
        // approval, and cannot renew despite the still-present keychain entry.
        fixture.reopen();
        assert_eq!(
            fixture.store.authorize_renew(&operation).map(|_| ()),
            Err(ApprovalError::Forgotten)
        );
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPending {
                receipt: Some(_),
                purge_scope: Some(_),
                ..
            }
        ));
        fixture.vault.0.borrow_mut().fail_delete = false;
        let token = match fixture.store.begin_forget(action).unwrap() {
            ForgetBegin::PurgePending(token) => token,
            other => panic!("expected scoped forget pending, got {other:?}"),
        };
        assert_eq!(token.action(), action);
        assert_eq!(token.device(), fixture.store.device());
        assert_eq!(token.scope(), &purge_scope);
        assert!(token.local_generation() > 0);
        // Same-action retry before purge returns the identical token without
        // clearing the pending scope.
        match fixture.store.begin_forget(action) {
            Ok(ForgetBegin::PurgePending(retry)) => assert_eq!(retry, token),
            other => panic!("expected idempotent pending retry, got {other:?}"),
        }
        assert!(!fixture.vault.0.borrow().entries.contains_key(&action));

        // Durable purge failure or mismatched/stale tokens/completions must
        // leave the immutable scope pending.
        let mut purge = FakePurge {
            fail: Some(PurgeError::Unavailable),
            ..Default::default()
        };
        assert_eq!(
            purge_and_finalize(&mut fixture.store, &token, &mut purge),
            Err(ApprovalError::CleanupPending)
        );
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPending {
                receipt: Some(_),
                purge_scope: Some(_),
                ..
            }
        ));
        purge.fail = None;

        let stale = ForgetToken {
            local_generation: token.local_generation() + 1,
            ..token.clone()
        };
        assert_eq!(
            fixture
                .store
                .finalize_forget(&stale, &PurgeCompletion::fake_bridge(&stale)),
            Err(ApprovalError::Stale)
        );
        let wrong_device = ForgetToken {
            device: Uuid::new_v4(),
            ..token.clone()
        };
        assert_eq!(
            fixture
                .store
                .finalize_forget(&wrong_device, &PurgeCompletion::fake_bridge(&wrong_device)),
            Err(ApprovalError::Changed)
        );
        let wrong_scope = ForgetToken {
            scope: PurgeScope {
                destination: module("other"),
                ..token.scope().clone()
            },
            ..token.clone()
        };
        assert_eq!(
            fixture
                .store
                .finalize_forget(&wrong_scope, &PurgeCompletion::fake_bridge(&wrong_scope)),
            Err(ApprovalError::Changed)
        );
        let wrong_action = ForgetToken {
            action: Uuid::new_v4(),
            ..token.clone()
        };
        assert_eq!(
            fixture
                .store
                .finalize_forget(&wrong_action, &PurgeCompletion::fake_bridge(&wrong_action)),
            Err(ApprovalError::NotFound)
        );
        assert_eq!(
            fixture
                .store
                .finalize_forget(&token, &PurgeCompletion::fake_bridge(&stale)),
            Err(ApprovalError::Changed)
        );
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPending {
                receipt: Some(pending_receipt),
                purge_scope: Some(pending_scope),
                ..
            } if pending_receipt == receipt && pending_scope == purge_scope
        ));

        // Injected durable purge completion allows finalization; same-token
        // retries are idempotent, including after restart.
        let completion = purge.fence_and_purge(&token).unwrap();
        assert_eq!(purge.purged, vec![purge_scope.clone()]);
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Ok(ForgetOutcome::Forgotten)
        );
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Ok(ForgetOutcome::Forgotten)
        );
        assert_eq!(
            fixture
                .store
                .finalize_forget(&token, &PurgeCompletion::fake_bridge(&stale)),
            Err(ApprovalError::Stale)
        );
        assert_eq!(
            fixture.store.begin_forget(action),
            Err(ApprovalError::Forgotten)
        );
        assert_eq!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgottenLocalOnly
        );
        assert_eq!(fixture.store.list().unwrap().len(), 1);
        fixture.reopen();
        assert_eq!(
            fixture.store.authorize_renew(&operation).map(|_| ()),
            Err(ApprovalError::Forgotten)
        );
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Ok(ForgetOutcome::Forgotten)
        );
        assert_eq!(
            fixture
                .store
                .authorize_renew(&other_op)
                .unwrap()
                .credential()
                .expose(),
            other_credential
        );
    }

    #[test]
    fn stale_late_review_commit_and_renew_completions_cannot_resurrect_forgotten_approvals() {
        let mut fixture = Fixture::new();
        let hub = hub();
        let prepared = fixture
            .store
            .prepare(hub.clone(), module("notes"), "Notes".into())
            .unwrap();
        let operation = fixture.store.operation(prepared.action).unwrap();
        let review = VerifiedReview {
            review: Uuid::new_v4(),
            action: prepared.action,
            device: fixture.store.device(),
            machine: hub.machine.clone(),
            destination: module("notes"),
            expires_in_secs: 120,
        };
        let credential = fixture
            .store
            .authorize_commit(&operation, &review)
            .unwrap()
            .credential()
            .expose()
            .to_owned();
        let receipt = receipt_for(&hub, prepared.action);
        fixture.store.confirm_receipt(&operation, receipt).unwrap();
        let renew_op = fixture.store.operation(prepared.action).unwrap();
        let _in_flight = fixture.store.authorize_renew(&renew_op).unwrap();
        let mut purge = FakePurge::default();
        assert_eq!(
            purge_pending(&mut fixture, prepared.action, &mut purge),
            Ok(ForgetOutcome::Forgotten)
        );

        // Late review completion cannot obtain a credential.
        assert!(matches!(
            fixture.store.authorize_commit(&operation, &review),
            Err(ApprovalError::Forgotten | ApprovalError::Stale)
        ));
        // Late commit/reconciliation completion cannot confirm authority.
        let late_receipt = receipt_for(&hub, prepared.action);
        assert!(matches!(
            fixture.store.confirm_receipt(&operation, late_receipt),
            Err(ApprovalError::Forgotten | ApprovalError::Stale)
        ));
        assert!(matches!(
            fixture.store.accept_reconciled(
                &operation,
                &VerifiedApproval {
                    receipt: late_receipt,
                    device: fixture.store.device(),
                    machine: hub.machine.clone(),
                    destination: module("notes"),
                    revoked: false,
                }
            ),
            Err(ApprovalError::Forgotten | ApprovalError::Stale)
        ));
        // Late in-flight renewal result is fenced and the credential is gone.
        assert!(matches!(
            fixture.store.validate_operation(&renew_op),
            Err(ApprovalError::Forgotten | ApprovalError::Stale)
        ));
        assert_eq!(
            fixture
                .store
                .describe(prepared.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::ForgottenLocalOnly
        );
        assert!(
            !fixture
                .vault
                .0
                .borrow()
                .entries
                .contains_key(&prepared.action)
        );
        assert_eq!(
            fixture
                .persistence
                .0
                .borrow()
                .bytes
                .as_ref()
                .map(|bytes| String::from_utf8_lossy(bytes).contains(&credential)),
            Some(false)
        );
    }

    #[test]
    fn reconciliation_requires_exact_scope_and_observed_revocation_removes_authority() {
        let mut fixture = Fixture::new();
        let hub = hub();
        let prepared = fixture
            .store
            .prepare(hub.clone(), module("notes"), "Notes".into())
            .unwrap();
        let operation = fixture.store.operation(prepared.action).unwrap();
        let receipt = receipt_for(&hub, prepared.action);
        let base = VerifiedApproval {
            receipt,
            device: fixture.store.device(),
            machine: hub.machine.clone(),
            destination: module("notes"),
            revoked: false,
        };
        let mut wrong_device = base.clone();
        wrong_device.device = Uuid::new_v4();
        assert_eq!(
            fixture.store.accept_reconciled(&operation, &wrong_device),
            Err(ApprovalError::Changed)
        );
        let mut wrong_machine = base.clone();
        wrong_machine.machine = "other".into();
        assert_eq!(
            fixture.store.accept_reconciled(&operation, &wrong_machine),
            Err(ApprovalError::Changed)
        );
        let mut wrong_destination = base.clone();
        wrong_destination.destination = module("other");
        assert_eq!(
            fixture
                .store
                .accept_reconciled(&operation, &wrong_destination),
            Err(ApprovalError::Changed)
        );
        let others = prepare(&mut fixture, "other", "Other");
        assert_eq!(
            fixture.store.accept_reconciled(&operation, &base),
            Ok(ReconcileOutcome::Remembered)
        );
        let remembered_op = fixture.store.operation(prepared.action).unwrap();
        let mut replacement = base.clone();
        replacement.receipt = receipt_for(&hub, prepared.action);
        assert_eq!(
            fixture
                .store
                .accept_reconciled(&remembered_op, &replacement),
            Err(ApprovalError::Changed)
        );
        let mut revoked = base.clone();
        revoked.revoked = true;
        let token = match fixture.store.accept_reconciled(&remembered_op, &revoked) {
            Ok(ReconcileOutcome::Revoked(ForgetBegin::PurgePending(token))) => token,
            other => panic!("expected revoked scoped forget, got {other:?}"),
        };
        // Scope survives until purged/finalized; sibling approval is untouched.
        assert!(matches!(
            fixture
                .store
                .describe(prepared.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::ForgetPending {
                receipt: Some(_),
                purge_scope: Some(_),
                ..
            }
        ));
        let mut purge = FakePurge::default();
        let completion = purge.fence_and_purge(&token).unwrap();
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Ok(ForgetOutcome::Forgotten)
        );
        assert_eq!(
            fixture
                .store
                .describe(prepared.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::ForgottenLocalOnly
        );
        assert!(
            !fixture
                .vault
                .0
                .borrow()
                .entries
                .contains_key(&prepared.action)
        );
        assert!(fixture.store.describe(others.action).unwrap().is_some());
    }

    #[test]
    fn restart_keeps_device_metadata_and_generation_fences() {
        let mut fixture = Fixture::new();
        let original_device = fixture.store.device();
        let (action, operation, receipt) = prepared_and_remembered(&mut fixture, "notes", "Notes");
        let credential = fixture
            .store
            .authorize_renew(&operation)
            .unwrap()
            .credential()
            .expose()
            .to_owned();
        fixture.reopen();
        assert_eq!(fixture.store.device(), original_device);
        let described = fixture.store.describe(action).unwrap().unwrap();
        assert!(matches!(
            described.state,
            ApprovalState::Remembered { receipt: current, .. } if current == receipt
        ));
        assert_eq!(
            fixture
                .store
                .authorize_renew(&operation)
                .unwrap()
                .credential()
                .expose(),
            credential
        );
        let mut next = fixture.store.describe(action).unwrap().unwrap();
        if let ApprovalState::Remembered { metadata, .. } = &mut next.state {
            metadata.label = "Changed".into();
        }
        // The persisted original is unchanged; reopening never silently
        // migrates or mutates existing user storage.
        fixture.reopen();
        match fixture.store.describe(action).unwrap().unwrap().state {
            ApprovalState::Remembered { metadata, .. } => assert_eq!(metadata.label, "Notes"),
            other => panic!("expected remembered, got {other:?}"),
        }
    }

    #[test]
    fn damaged_or_unsupported_storage_fails_closed_and_is_preserved() {
        let persistence = FakePersistence::default();
        persistence.0.borrow_mut().bytes = Some(b"{\"version\":99,\"device\":\"x\"}".to_vec());
        let vault = FakeVault::default();
        let error = match ScopedApprovals::open_with(persistence.clone(), vault.clone()) {
            Ok(_) => panic!("damaged storage must fail closed"),
            Err(error) => error,
        };
        assert_eq!(error, ApprovalError::StorageCorrupt);
        assert_eq!(
            persistence.0.borrow().bytes.as_deref(),
            Some(b"{\"version\":99,\"device\":\"x\"}".as_slice())
        );

        let unavailable = FakePersistence::default();
        unavailable.0.borrow_mut().fail_load = Some(PersistenceError::Unavailable);
        assert!(matches!(
            ScopedApprovals::open_with(unavailable, vault),
            Err(ApprovalError::StorageUnavailable)
        ));

        let mut fixture = Fixture::new();
        let hub = hub();
        let prepared = fixture
            .store
            .prepare(hub.clone(), module("notes"), "Notes".into())
            .unwrap();
        let operation = fixture.store.operation(prepared.action).unwrap();
        let review = VerifiedReview {
            review: Uuid::new_v4(),
            action: prepared.action,
            device: fixture.store.device(),
            machine: hub.machine,
            destination: module("notes"),
            expires_in_secs: 120,
        };
        let _ = fixture.store.authorize_commit(&operation, &review).unwrap();
    }

    #[test]
    fn unconfirmed_metadata_is_validated_on_load_and_fails_closed() {
        let device = Uuid::new_v4();
        let action = Uuid::new_v4();
        let installation = Uuid::new_v4();
        let base = serde_json::json!({
            "version": 1,
            "device": device,
            "records": [{
                "phase": "unconfirmed",
                "action": action,
                "local_generation": 1,
                "metadata": {
                    "hub": { "machine": "studio", "installation": installation },
                    "destination": { "kind": "module", "id": "notes" },
                    "label": "Notes",
                    "created_at_ms": 1
                }
            }]
        });
        type Mutation = (&'static str, Box<dyn Fn(&mut serde_json::Value)>);
        let mutations: [Mutation; 3] = [
            (
                "hub",
                Box::new(|value| {
                    value["records"][0]["metadata"]["hub"]["machine"] = "local".into()
                }),
            ),
            (
                "destination",
                Box::new(|value| {
                    value["records"][0]["metadata"]["destination"]["id"] = "../bad".into()
                }),
            ),
            (
                "label",
                Box::new(|value| value["records"][0]["metadata"]["label"] = "bad\nlabel".into()),
            ),
        ];
        for (name, mutate) in mutations {
            let mut value = base.clone();
            mutate(&mut value);
            let bytes = serde_json::to_vec(&value).unwrap();
            let persistence = FakePersistence::default();
            persistence.0.borrow_mut().bytes = Some(bytes.clone());
            let result = ScopedApprovals::open_with(persistence.clone(), FakeVault::default());
            assert!(
                matches!(result, Err(ApprovalError::StorageCorrupt)),
                "corrupt unconfirmed {name} must fail closed"
            );
            assert_eq!(
                persistence.0.borrow().bytes.as_deref(),
                Some(bytes.as_slice())
            );
        }
    }

    #[test]
    fn duplicate_receipt_identity_is_rejected_on_load_and_shared_destinations_are_valid() {
        let device = Uuid::new_v4();
        let fixture_hub = HubIdentity {
            machine: "studio".into(),
            installation: Uuid::new_v4(),
        };
        let metadata = |label: &str| ApprovalMetadata {
            hub: fixture_hub.clone(),
            destination: module("notes"),
            label: label.into(),
            created_at_ms: 1,
        };
        let action_a = Uuid::new_v4();
        let action_b = Uuid::new_v4();
        let id_a = Uuid::new_v4();
        let id_b = Uuid::new_v4();
        let generation_a = Uuid::new_v4();
        let generation_b = Uuid::new_v4();
        let receipt_a = Receipt {
            installation: fixture_hub.installation,
            id: id_a,
            generation: generation_a,
            action: action_a,
        };
        let cases = [
            (
                "duplicate receipt id",
                Receipt {
                    installation: fixture_hub.installation,
                    id: id_a,
                    generation: generation_b,
                    action: action_b,
                },
            ),
            (
                "duplicate receipt generation",
                Receipt {
                    installation: fixture_hub.installation,
                    id: id_b,
                    generation: generation_a,
                    action: action_b,
                },
            ),
            (
                "duplicate receipt id and generation",
                Receipt {
                    installation: fixture_hub.installation,
                    id: id_a,
                    generation: generation_a,
                    action: action_b,
                },
            ),
        ];
        for (name, receipt_b) in cases {
            let data = StoreData {
                version: SCHEMA_VERSION,
                device,
                records: vec![
                    Record::Remembered {
                        action: action_a,
                        local_generation: 2,
                        metadata: metadata("A"),
                        receipt: receipt_a,
                    },
                    Record::Remembered {
                        action: action_b,
                        local_generation: 2,
                        metadata: metadata("B"),
                        receipt: receipt_b,
                    },
                ],
            };
            let bytes = serde_json::to_vec(&data).unwrap();
            let persistence = FakePersistence::default();
            persistence.0.borrow_mut().bytes = Some(bytes.clone());
            let result = ScopedApprovals::open_with(persistence.clone(), FakeVault::default());
            assert!(
                matches!(result, Err(ApprovalError::StorageCorrupt)),
                "{name} must fail closed"
            );
            assert_eq!(
                persistence.0.borrow().bytes.as_deref(),
                Some(bytes.as_slice())
            );
        }

        // Two legitimate approvals sharing hub/device/destination metadata but
        // with distinct receipt identities are not rejected.
        let mut fixture = Fixture::new();
        let shared_hub = hub();
        for label in ["One", "Two"] {
            let prepared = fixture
                .store
                .prepare(shared_hub.clone(), module("notes"), label.into())
                .unwrap();
            let operation = fixture.store.operation(prepared.action).unwrap();
            let review = VerifiedReview {
                review: Uuid::new_v4(),
                action: prepared.action,
                device: fixture.store.device(),
                machine: shared_hub.machine.clone(),
                destination: module("notes"),
                expires_in_secs: 120,
            };
            let _ = fixture.store.authorize_commit(&operation, &review).unwrap();
            fixture
                .store
                .confirm_receipt(&operation, receipt_for(&shared_hub, prepared.action))
                .unwrap();
        }
        fixture.reopen();
        assert_eq!(fixture.store.list().unwrap().len(), 2);
    }

    #[test]
    fn finalize_forget_redelete_failure_retains_pending_scope_and_retries() {
        let mut fixture = Fixture::new();
        let (action, _, receipt) = prepared_and_remembered(&mut fixture, "notes", "Notes");
        let before = fixture.store.describe(action).unwrap().unwrap();
        let ApprovalState::Remembered {
            metadata,
            purge_scope,
            ..
        } = before.state
        else {
            panic!("expected remembered");
        };
        let credential = fixture
            .store
            .authorize_renew(&fixture.store.operation(action).unwrap())
            .unwrap()
            .credential()
            .clone();
        let token = match fixture.store.begin_forget(action).unwrap() {
            ForgetBegin::PurgePending(token) => token,
            other => panic!("expected scoped forget pending, got {other:?}"),
        };
        // Simulate a reconstructed pending tombstone while the keychain entry
        // still exists, and a failing re-delete during finalization.
        fixture
            .vault
            .0
            .borrow_mut()
            .entries
            .insert(action, credential.clone());
        fixture.vault.0.borrow_mut().fail_delete = true;
        let completion = PurgeCompletion::fake_bridge(&token);
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Err(ApprovalError::CleanupPending)
        );
        assert!(fixture.vault.0.borrow().entries.contains_key(&action));
        match fixture.store.describe(action).unwrap().unwrap().state {
            ApprovalState::ForgetPending {
                metadata: pending_metadata,
                receipt: Some(pending_receipt),
                purge_scope: Some(pending_scope),
            } => {
                assert_eq!(pending_metadata, metadata);
                assert_eq!(pending_receipt, receipt);
                assert_eq!(pending_scope, purge_scope);
            }
            other => panic!("expected intact pending scope, got {other:?}"),
        }
        assert!(matches!(
            fixture.store.operation(action),
            Err(ApprovalError::Forgotten)
        ));
        fixture.vault.0.borrow_mut().fail_delete = false;
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Ok(ForgetOutcome::Forgotten)
        );
        assert!(!fixture.vault.0.borrow().entries.contains_key(&action));
        assert_eq!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgottenLocalOnly
        );
        fixture.reopen();
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Ok(ForgetOutcome::Forgotten)
        );
    }

    #[test]
    fn missing_or_malformed_keychain_entries_fail_commit_and_renew_closed() {
        let mut fixture = Fixture::new();
        let hub = hub();
        let prepared = fixture
            .store
            .prepare(hub.clone(), module("notes"), "Notes".into())
            .unwrap();
        let operation = fixture.store.operation(prepared.action).unwrap();
        let review = VerifiedReview {
            review: Uuid::new_v4(),
            action: prepared.action,
            device: fixture.store.device(),
            machine: hub.machine.clone(),
            destination: module("notes"),
            expires_in_secs: 120,
        };
        let credential = fixture
            .vault
            .0
            .borrow()
            .entries
            .get(&prepared.action)
            .cloned()
            .unwrap();
        let before_bytes = fixture.persistence.0.borrow().bytes.clone();
        fixture
            .vault
            .0
            .borrow_mut()
            .entries
            .remove(&prepared.action);
        assert_eq!(
            fixture
                .store
                .authorize_commit(&operation, &review)
                .map(|_| ()),
            Err(ApprovalError::VaultUnavailable)
        );
        assert!(matches!(
            fixture
                .store
                .describe(prepared.action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Unconfirmed(_)
        ));
        assert_eq!(fixture.persistence.0.borrow().bytes, before_bytes);
        fixture
            .vault
            .0
            .borrow_mut()
            .entries
            .insert(prepared.action, credential);
        fixture.vault.0.borrow_mut().fail_load_invalid = true;
        assert_eq!(
            fixture
                .store
                .authorize_commit(&operation, &review)
                .map(|_| ()),
            Err(ApprovalError::VaultUnavailable)
        );
        assert_eq!(fixture.persistence.0.borrow().bytes, before_bytes);
        fixture.vault.0.borrow_mut().fail_load_invalid = false;
        assert!(fixture.store.authorize_commit(&operation, &review).is_ok());

        let (remembered_action, remembered_op, _) =
            prepared_and_remembered(&mut fixture, "other", "Other");
        let remembered_credential = fixture
            .vault
            .0
            .borrow()
            .entries
            .get(&remembered_action)
            .cloned()
            .unwrap();
        let remembered_bytes = fixture.persistence.0.borrow().bytes.clone();
        fixture
            .vault
            .0
            .borrow_mut()
            .entries
            .remove(&remembered_action);
        assert_eq!(
            fixture.store.authorize_renew(&remembered_op).map(|_| ()),
            Err(ApprovalError::VaultUnavailable)
        );
        assert!(matches!(
            fixture
                .store
                .describe(remembered_action)
                .unwrap()
                .unwrap()
                .state,
            ApprovalState::Remembered { .. }
        ));
        assert_eq!(fixture.persistence.0.borrow().bytes, remembered_bytes);
        fixture
            .vault
            .0
            .borrow_mut()
            .entries
            .insert(remembered_action, remembered_credential);
        fixture.vault.0.borrow_mut().fail_load_invalid = true;
        assert_eq!(
            fixture.store.authorize_renew(&remembered_op).map(|_| ()),
            Err(ApprovalError::VaultUnavailable)
        );
        assert_eq!(fixture.persistence.0.borrow().bytes, remembered_bytes);
        fixture.vault.0.borrow_mut().fail_load_invalid = false;
        assert!(fixture.store.authorize_renew(&remembered_op).is_ok());
    }

    #[test]
    fn core_format_receipt_and_purge_scope_fixture_matches_hub_formats() {
        let installation = "12345678-0000-4000-8000-000000000001";
        let device = "12345678-0000-4000-8000-000000000002";
        let action = "12345678-0000-4000-8000-000000000003";
        let approval = "12345678-0000-4000-8000-000000000004";
        let generation = "12345678-0000-4000-8000-000000000005";
        let receipt_json = format!(
            r#"{{"installation":"{installation}","id":"{approval}","generation":"{generation}","action":"{action}"}}"#
        );
        let scope_json = format!(
            r#"{{"version":1,"installation":"{installation}","approval":"{approval}","generation":"{generation}","device":"{device}","destination":{{"kind":"module","id":"notes"}}}}"#
        );
        let receipt: Receipt = serde_json::from_str(&receipt_json).unwrap();
        let scope: PurgeScope = serde_json::from_str(&scope_json).unwrap();
        assert_eq!(
            serde_json::to_value(receipt).unwrap(),
            serde_json::from_str::<serde_json::Value>(&receipt_json).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&scope).unwrap(),
            serde_json::from_str::<serde_json::Value>(&scope_json).unwrap()
        );
        let metadata = ApprovalMetadata {
            hub: HubIdentity {
                machine: "studio".into(),
                installation: Uuid::parse_str(installation).unwrap(),
            },
            destination: module("notes"),
            label: "Notes".into(),
            created_at_ms: 1,
        };
        assert_eq!(
            purge_scope_for(Uuid::parse_str(device).unwrap(), &metadata, receipt).unwrap(),
            scope
        );
        validate_purge_scope(&scope).unwrap();

        let action_two = "12345678-0000-4000-8000-000000000006";
        let approval_two = "12345678-0000-4000-8000-000000000007";
        let generation_two = "12345678-0000-4000-8000-000000000008";
        let scope_two_json = format!(
            r#"{{"version":1,"installation":"{installation}","approval":"{approval_two}","generation":"{generation_two}","device":"{device}","destination":{{"kind":"module","id":"notes"}}}}"#
        );
        let fixture = serde_json::json!({
            "version": 1,
            "device": device,
            "records": [
                {
                    "phase": "remembered",
                    "action": action,
                    "local_generation": 2,
                    "metadata": {
                        "hub": { "machine": "studio", "installation": installation },
                        "destination": { "kind": "module", "id": "notes" },
                        "label": "Notes",
                        "created_at_ms": 1
                    },
                    "receipt": receipt
                },
                {
                    "phase": "forget_pending",
                    "action": action_two,
                    "local_generation": 2,
                    "metadata": {
                        "hub": { "machine": "studio", "installation": installation },
                        "destination": { "kind": "module", "id": "notes" },
                        "label": "Second",
                        "created_at_ms": 1
                    },
                    "receipt": {
                        "installation": installation,
                        "id": approval_two,
                        "generation": generation_two,
                        "action": action_two
                    },
                    "purge_scope": serde_json::from_str::<serde_json::Value>(&scope_two_json).unwrap()
                }
            ]
        });
        let persistence = FakePersistence::default();
        persistence.0.borrow_mut().bytes = Some(serde_json::to_vec(&fixture).unwrap());
        let store = ScopedApprovals::open_with(persistence, FakeVault::default()).unwrap();
        let summaries = store.list().unwrap();
        assert_eq!(summaries.len(), 2);
        assert!(matches!(
            summaries[0].state,
            ApprovalState::Remembered { receipt: current, .. } if current == receipt
        ));
        assert!(matches!(
            &summaries[1].state,
            ApprovalState::ForgetPending {
                receipt: Some(current),
                purge_scope: Some(current_scope),
                ..
            } if *current == Receipt {
                installation: Uuid::parse_str(installation).unwrap(),
                id: Uuid::parse_str(approval_two).unwrap(),
                generation: Uuid::parse_str(generation_two).unwrap(),
                action: Uuid::parse_str(action_two).unwrap(),
            } && *current_scope == serde_json::from_str::<PurgeScope>(&scope_two_json).unwrap()
        ));
    }

    #[test]
    fn file_persistence_corrupt_load_is_preserved() {
        let root = std::env::temp_dir().join(format!(
            "orqella-scoped-approvals-corrupt-test-{}",
            Uuid::new_v4().simple()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(FILE_NAME);
        let corrupt = b"{\"version\":1,\"device\":\"bad\"";
        std::fs::write(&path, corrupt).unwrap();
        let result =
            ScopedApprovals::open_with(FilePersistence::new(path.clone()), FakeVault::default());
        assert!(matches!(result, Err(ApprovalError::StorageCorrupt)));
        assert_eq!(std::fs::read(&path).unwrap(), corrupt);

        let oversized = vec![b' '; MAX_BYTES + 1];
        std::fs::write(&path, &oversized).unwrap();
        let result =
            ScopedApprovals::open_with(FilePersistence::new(path.clone()), FakeVault::default());
        assert!(matches!(result, Err(ApprovalError::StorageCorrupt)));
        assert_eq!(std::fs::read(&path).unwrap(), oversized);

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir_all(&path).unwrap();
        let result =
            ScopedApprovals::open_with(FilePersistence::new(path.clone()), FakeVault::default());
        assert!(matches!(result, Err(ApprovalError::StorageCorrupt)));
        assert!(path.is_dir());
        let _ = std::fs::remove_dir_all(&root);

        let root = std::env::temp_dir().join(format!(
            "orqella-scoped-approvals-lockpath-test-{}",
            Uuid::new_v4().simple()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(FILE_NAME);
        std::fs::create_dir_all(path.with_extension("lock")).unwrap();
        let result =
            ScopedApprovals::open_with(FilePersistence::new(path.clone()), FakeVault::default());
        assert!(matches!(result, Err(ApprovalError::StorageUnavailable)));
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn file_persistence_exclusive_lock_refuses_second_owner_and_preserves_newer_tombstone() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "orqella-scoped-approvals-lock-test-{}",
            Uuid::new_v4().simple()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(FILE_NAME);
        let vault = FakeVault::default();
        let mut owner =
            ScopedApprovals::open_with(FilePersistence::new(path.clone()), vault.clone()).unwrap();
        let hub = hub();
        let prepared = owner
            .prepare(hub.clone(), module("notes"), "Notes".into())
            .unwrap();
        let operation = owner.operation(prepared.action).unwrap();
        let review = VerifiedReview {
            review: Uuid::new_v4(),
            action: prepared.action,
            device: owner.device(),
            machine: hub.machine.clone(),
            destination: module("notes"),
            expires_in_secs: 120,
        };
        let _ = owner.authorize_commit(&operation, &review).unwrap();
        let receipt = receipt_for(&hub, prepared.action);
        owner.confirm_receipt(&operation, receipt).unwrap();
        let before = std::fs::read(&path).unwrap();
        let lock_path = path.with_extension("lock");
        assert_eq!(
            std::fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // A second owner using another handle in the same process refuses
        // before reading/writing and leaves the newer durable file untouched.
        let second =
            ScopedApprovals::open_with(FilePersistence::new(path.clone()), FakeVault::default());
        assert!(matches!(second, Err(ApprovalError::AlreadyOpen)));
        assert_eq!(std::fs::read(&path).unwrap(), before);

        // The first owner writes a newer tombstone while the second still
        // cannot open; dropping/reopening sees the tombstone, not stale memory.
        let token = match owner.begin_forget(prepared.action).unwrap() {
            ForgetBegin::PurgePending(token) => token,
            other => panic!("expected scoped forget pending, got {other:?}"),
        };
        assert_ne!(std::fs::read(&path).unwrap(), before);
        let still_locked =
            ScopedApprovals::open_with(FilePersistence::new(path.clone()), FakeVault::default());
        assert!(matches!(still_locked, Err(ApprovalError::AlreadyOpen)));
        drop(owner);

        let mut reopened =
            ScopedApprovals::open_with(FilePersistence::new(path.clone()), vault.clone()).unwrap();
        assert!(matches!(
            reopened.describe(prepared.action).unwrap().unwrap().state,
            ApprovalState::ForgetPending {
                receipt: Some(_),
                purge_scope: Some(_),
                ..
            }
        ));
        assert_eq!(
            reopened.authorize_renew(&operation).map(|_| ()),
            Err(ApprovalError::Forgotten)
        );
        let completion = PurgeCompletion::fake_bridge(&token);
        assert_eq!(
            reopened.finalize_forget(&token, &completion),
            Ok(ForgetOutcome::Forgotten)
        );
        drop(reopened);

        let after = ScopedApprovals::open_with(FilePersistence::new(path), vault).unwrap();
        assert_eq!(
            after.describe(prepared.action).unwrap().unwrap().state,
            ApprovalState::ForgottenLocalOnly
        );
        assert_eq!(after.list().unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn file_persistence_is_atomic_private_and_additive() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "orqella-scoped-approvals-test-{}",
            Uuid::new_v4().simple()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let profile = root.join("profile.json");
        std::fs::write(&profile, b"{\"preserved\":true}").unwrap();

        let persistence = FilePersistence::new(root.join(FILE_NAME));
        let vault = FakeVault::default();
        let mut store = ScopedApprovals::open_with(persistence, vault.clone()).unwrap();
        assert_eq!(
            std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let path = root.join(FILE_NAME);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(root.join("scoped-approvals-v1.lock"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let device = store.device();
        let prepared = store
            .prepare(hub(), module("notes"), "Notes".into())
            .unwrap();
        drop(store);

        let persistence = FilePersistence::new(path.clone());
        let reopened = ScopedApprovals::open_with(persistence, vault).unwrap();
        assert_eq!(reopened.device(), device);
        assert_eq!(reopened.list().unwrap().len(), 1);
        assert_eq!(reopened.list().unwrap()[0].action, prepared.action);
        assert_eq!(std::fs::read(&profile).unwrap(), b"{\"preserved\":true}");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("\"credential\""));
        let _: serde_json::Value = serde_json::from_str(&text).unwrap();
        let leftovers = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
            .count();
        assert_eq!(leftovers, 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn production_keyring_key_is_scoped_and_never_contains_a_credential() {
        let action = Uuid::new_v4();
        let key = keyring_credential_key(action);
        assert_eq!(key, format!("scoped-approval-v1-{action}"));
        assert!(key.len() < 80);
    }

    #[test]
    fn combined_forget_persists_revoke_intent_before_credential_and_waits_for_both_halves() {
        let mut fixture = Fixture::new();
        let (action, operation, receipt) = prepared_and_remembered(&mut fixture, "notes", "Notes");
        let secret = fixture
            .vault
            .0
            .borrow()
            .entries
            .get(&action)
            .unwrap()
            .expose()
            .to_owned();
        let progress = fixture.store.begin_combined_forget(action).unwrap();
        let token = match progress {
            ForgetProgress::Pending {
                token: Some(token),
                local_purge_complete,
                hub_revoke_complete,
            } => {
                assert!(!local_purge_complete);
                assert!(!hub_revoke_complete);
                token
            }
            other => panic!("expected pending combined Forgot, got {other:?}"),
        };
        assert_eq!(token.action(), action);
        assert_eq!(token.scope().approval, receipt.id);
        assert_eq!(token.scope().generation, receipt.generation);
        assert!(!fixture.vault.0.borrow().entries.contains_key(&action));
        let raw = String::from_utf8(fixture.persistence.0.borrow().bytes.clone().unwrap()).unwrap();
        assert!(!raw.contains(&secret));
        assert!(raw.contains("\"phase\":\"forget_pending_revoke\""));
        assert!(raw.contains(&receipt.id.to_string()));
        assert!(raw.contains("\"machine\":\"studio\""));
        assert!(raw.contains(&fixture.store.device().to_string()));
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPendingRevoke {
                local_purge_complete: false,
                hub_revoke_complete: false,
                ..
            }
        ));

        let completion = PurgeCompletion::fake_bridge(&token);
        // The old local-only finalizer cannot bypass the pending hub revoke and
        // a late commit receipt cannot resurrect the retired approval.
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Err(ApprovalError::Changed)
        );
        assert_eq!(
            fixture.store.confirm_receipt(&operation, receipt),
            Err(ApprovalError::Forgotten)
        );
        let wrong_receipt = Receipt {
            id: Uuid::new_v4(),
            ..receipt
        };
        assert_eq!(
            fixture.store.confirm_hub_revoke(action, wrong_receipt),
            Err(ApprovalError::Changed)
        );

        // Restart while only the durable intent exists (credential already gone).
        fixture.reopen();
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPendingRevoke {
                local_purge_complete: false,
                hub_revoke_complete: false,
                ..
            }
        ));
        let target = fixture.store.combined_forget_target(action).unwrap();
        assert_eq!(target.receipt, Some(receipt));
        assert_eq!(target.metadata.hub.machine, "studio");
        assert_eq!(target.metadata.hub.installation, receipt.installation);

        let progress = fixture
            .store
            .acknowledge_combined_purge(action, &token, &completion)
            .unwrap();
        assert!(matches!(
            progress,
            ForgetProgress::Pending {
                local_purge_complete: true,
                hub_revoke_complete: false,
                ..
            }
        ));
        assert_eq!(
            fixture.store.finalize_forget(&token, &completion),
            Err(ApprovalError::Changed)
        );
        fixture.reopen();
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPendingRevoke {
                local_purge_complete: true,
                hub_revoke_complete: false,
                ..
            }
        ));
        assert_eq!(
            fixture.store.confirm_hub_revoke(action, receipt),
            Ok(ForgetProgress::Forgotten)
        );
        assert_eq!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgottenRevoked
        );
        // Same-scope idempotent retry after restart does not misclassify old
        // local-only records or reopen authority.
        fixture.reopen();
        assert_eq!(
            fixture.store.begin_combined_forget(action),
            Ok(ForgetProgress::Forgotten)
        );
        assert_eq!(
            fixture
                .store
                .acknowledge_combined_purge(action, &token, &completion),
            Ok(ForgetProgress::Forgotten)
        );
        assert_eq!(
            fixture.store.confirm_hub_revoke(action, receipt),
            Ok(ForgetProgress::Forgotten)
        );
        assert_eq!(
            fixture.store.begin_forget(action),
            Err(ApprovalError::Forgotten)
        );
    }

    #[test]
    fn combined_forget_hub_first_then_local_purge_survives_restart() {
        let mut fixture = Fixture::new();
        let (action, _, receipt) = prepared_and_remembered(&mut fixture, "notes", "Notes");
        let token = match fixture.store.begin_combined_forget(action).unwrap() {
            ForgetProgress::Pending {
                token: Some(token), ..
            } => token,
            other => panic!("expected pending, got {other:?}"),
        };
        assert!(matches!(
            fixture.store.confirm_hub_revoke(action, receipt),
            Ok(ForgetProgress::Pending {
                local_purge_complete: false,
                hub_revoke_complete: true,
                ..
            })
        ));
        fixture.reopen();
        let completion = PurgeCompletion::fake_bridge(&token);
        assert_eq!(
            fixture
                .store
                .acknowledge_combined_purge(action, &token, &completion),
            Ok(ForgetProgress::Forgotten)
        );
        assert_eq!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgottenRevoked
        );
    }

    #[test]
    fn legacy_local_only_tombstones_remain_distinct_and_upgrade_conservatively() {
        let mut fixture = Fixture::new();
        let (old_pending, _, _) = prepared_and_remembered(&mut fixture, "old", "Old");
        let old_token = match fixture.store.begin_forget(old_pending).unwrap() {
            ForgetBegin::PurgePending(token) => token,
            other => panic!("expected legacy local pending, got {other:?}"),
        };
        let (old_final, _, _) = prepared_and_remembered(&mut fixture, "final", "Final");
        let old_final_token = match fixture.store.begin_forget(old_final).unwrap() {
            ForgetBegin::PurgePending(token) => token,
            other => panic!("expected legacy local pending, got {other:?}"),
        };
        assert_eq!(
            fixture.store.finalize_forget(
                &old_final_token,
                &PurgeCompletion::fake_bridge(&old_final_token)
            ),
            Ok(ForgetOutcome::Forgotten)
        );
        fixture.reopen();
        assert!(matches!(
            fixture.store.describe(old_pending).unwrap().unwrap().state,
            ApprovalState::ForgetPending {
                receipt: Some(_),
                purge_scope: Some(_),
                ..
            }
        ));
        assert_eq!(
            fixture.store.combined_forget_target(old_pending),
            Err(ApprovalError::Changed)
        );
        // Older local-only finalization is not silently treated as complete
        // combined Forget with proven hub revocation.
        assert_eq!(
            fixture.store.begin_combined_forget(old_final),
            Err(ApprovalError::ForgottenLocalOnly)
        );
        assert_eq!(
            fixture.store.describe(old_final).unwrap().unwrap().state,
            ApprovalState::ForgottenLocalOnly
        );
        // Explicit combined Forget upgrades the old pending tombstone with the
        // same local generation, but conservatively requires both halves anew.
        let upgraded = match fixture.store.begin_combined_forget(old_pending).unwrap() {
            ForgetProgress::Pending {
                token: Some(token),
                local_purge_complete,
                hub_revoke_complete,
            } => {
                assert!(!local_purge_complete);
                assert!(!hub_revoke_complete);
                assert_eq!(token, old_token);
                token
            }
            other => panic!("expected upgraded pending, got {other:?}"),
        };
        assert!(matches!(
            fixture.store.describe(old_pending).unwrap().unwrap().state,
            ApprovalState::ForgetPendingRevoke {
                local_purge_complete: false,
                hub_revoke_complete: false,
                ..
            }
        ));
        assert_eq!(
            fixture
                .store
                .finalize_forget(&upgraded, &PurgeCompletion::fake_bridge(&upgraded)),
            Err(ApprovalError::Changed)
        );
    }

    #[test]
    fn combined_forget_retains_pending_if_initial_credential_delete_and_final_cleanup_fail() {
        let mut fixture = Fixture::new();
        let (action, operation, receipt) = prepared_and_remembered(&mut fixture, "notes", "Notes");
        fixture.vault.0.borrow_mut().fail_delete = true;
        let token = match fixture.store.begin_combined_forget(action).unwrap() {
            ForgetProgress::Pending {
                token: Some(token), ..
            } => token,
            other => panic!("expected pending, got {other:?}"),
        };
        assert!(fixture.vault.0.borrow().entries.contains_key(&action));
        // Authority is gone despite the keychain cleanup failure.
        assert!(matches!(
            fixture.store.authorize_renew(&operation),
            Err(ApprovalError::Forgotten)
        ));
        let completion = PurgeCompletion::fake_bridge(&token);
        assert_eq!(
            fixture
                .store
                .acknowledge_combined_purge(action, &token, &completion)
                .unwrap(),
            ForgetProgress::Pending {
                token: Some(token.clone()),
                local_purge_complete: true,
                hub_revoke_complete: false
            }
        );
        assert_eq!(
            fixture.store.confirm_hub_revoke(action, receipt),
            Err(ApprovalError::CleanupPending)
        );
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPendingRevoke {
                local_purge_complete: true,
                hub_revoke_complete: true,
                ..
            }
        ));
        fixture.vault.0.borrow_mut().fail_delete = false;
        fixture.reopen();
        assert_eq!(
            fixture.store.begin_combined_forget(action),
            Ok(ForgetProgress::Forgotten)
        );
        assert!(!fixture.vault.0.borrow().entries.contains_key(&action));
        assert_eq!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgottenRevoked
        );
    }

    #[test]
    fn combined_forget_intent_save_commits_before_credential_delete() {
        let events = Rc::new(RefCell::new(Vec::<&'static str>::new()));

        #[derive(Clone)]
        struct OrderedPersistence {
            inner: FakePersistence,
            events: Rc<RefCell<Vec<&'static str>>>,
        }
        impl ApprovalPersistence for OrderedPersistence {
            fn load(&mut self) -> Result<Option<Vec<u8>>, PersistenceError> {
                self.inner.load()
            }
            fn save(&mut self, bytes: &[u8]) -> Result<(), PersistenceError> {
                self.events.borrow_mut().push("save");
                self.inner.save(bytes)
            }
        }

        #[derive(Clone)]
        struct OrderedVault {
            inner: FakeVault,
            events: Rc<RefCell<Vec<&'static str>>>,
        }
        impl CredentialVault for OrderedVault {
            fn store(
                &mut self,
                action: Uuid,
                credential: &SecretCredential,
            ) -> Result<(), VaultError> {
                self.inner.store(action, credential)
            }
            fn load(&mut self, action: Uuid) -> Result<Option<SecretCredential>, VaultError> {
                self.inner.load(action)
            }
            fn delete(&mut self, action: Uuid) -> Result<(), VaultError> {
                self.events.borrow_mut().push("delete");
                self.inner.delete(action)
            }
        }

        let persistence = OrderedPersistence {
            inner: FakePersistence::default(),
            events: events.clone(),
        };
        let vault = OrderedVault {
            inner: FakeVault::default(),
            events: events.clone(),
        };
        let mut store = ScopedApprovals::open_with(persistence, vault).unwrap();
        let hub = HubIdentity {
            machine: "studio".into(),
            installation: Uuid::new_v4(),
        };
        let prepared = store
            .prepare(hub.clone(), module("notes"), "Notes".into())
            .unwrap();
        let operation = store.operation(prepared.action).unwrap();
        let review = VerifiedReview {
            review: Uuid::new_v4(),
            action: prepared.action,
            device: store.device(),
            machine: hub.machine.clone(),
            destination: module("notes"),
            expires_in_secs: 120,
        };
        let _ = store.authorize_commit(&operation, &review).unwrap();
        store
            .confirm_receipt(&operation, receipt_for(&hub, prepared.action))
            .unwrap();
        events.borrow_mut().clear();
        assert!(matches!(
            store.begin_combined_forget(prepared.action),
            Ok(ForgetProgress::Pending { .. })
        ));
        assert_eq!(*events.borrow(), vec!["save", "delete"]);
    }

    #[test]
    fn commit_attempt_marker_survives_restart_and_receiptless_forget_requires_receipt_reconciliation()
     {
        fn attempted(fixture: &mut Fixture) -> (Uuid, Operation, Receipt) {
            let hub = hub();
            let prepared = fixture
                .store
                .prepare(hub.clone(), module("notes"), "Notes".into())
                .unwrap();
            let operation = fixture.store.operation(prepared.action).unwrap();
            let review = VerifiedReview {
                review: Uuid::new_v4(),
                action: prepared.action,
                device: fixture.store.device(),
                machine: hub.machine.clone(),
                destination: module("notes"),
                expires_in_secs: 120,
            };
            let _ = fixture.store.authorize_commit(&operation, &review).unwrap();
            let attempted = fixture
                .store
                .mark_commit_attempt(prepared.action, &operation)
                .unwrap();
            assert_ne!(attempted, operation);
            (
                prepared.action,
                attempted,
                receipt_for(&hub, prepared.action),
            )
        }

        // Receipt eventually discovered by exact-action reconciliation.
        let mut fixture = Fixture::new();
        let (action, _operation, receipt) = attempted(&mut fixture);
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::UnconfirmedCommitAttempted(_)
        ));
        fixture.reopen();
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::UnconfirmedCommitAttempted(_)
        ));
        let pending = fixture.store.begin_combined_forget(action).unwrap();
        assert!(matches!(
            pending,
            ForgetProgress::Pending {
                token: None,
                local_purge_complete: false,
                hub_revoke_complete: false
            }
        ));
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPendingCommit(_)
        ));
        assert!(fixture.store.retired.contains(&action));
        assert!(fixture.vault.0.borrow().entries.is_empty());
        // Old local-only finalizers cannot bypass receipt-less pending state.
        assert_eq!(
            fixture.store.begin_forget(action),
            Err(ApprovalError::Forgotten)
        );
        fixture.reopen();
        let adopted = fixture
            .store
            .adopt_combined_receipt(action, receipt)
            .unwrap();
        let token = match adopted {
            ForgetProgress::Pending {
                token: Some(token),
                local_purge_complete: false,
                hub_revoke_complete: false,
            } => token,
            other => panic!("expected adopted exact pending token, got {other:?}"),
        };
        assert_eq!(token.scope().approval, receipt.id);
        assert_eq!(token.scope().generation, receipt.generation);
        let completion = PurgeCompletion::fake_bridge(&token);
        fixture
            .store
            .acknowledge_combined_purge(action, &token, &completion)
            .unwrap();
        assert_eq!(
            fixture.store.confirm_hub_revoke(action, receipt),
            Ok(ForgetProgress::Forgotten)
        );
        assert_eq!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgottenRevoked
        );

        // A late post-network commit receipt can repair a receipt-less pending
        // Forget after restart and adopts the exact receipt/scope.
        let mut fixture = Fixture::new();
        let (action, operation, receipt) = attempted(&mut fixture);
        let pending = fixture.store.begin_combined_forget(action).unwrap();
        assert!(pending.local_authority_retired());
        assert!(pending.remote_status_unresolved());
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPendingCommit(_)
        ));
        fixture.reopen();
        let outcome = fixture
            .store
            .record_commit_receipt(action, &operation, receipt)
            .unwrap();
        assert!(matches!(outcome, CommitReceiptOutcome::ForgetPending(_)));
        assert!(matches!(
            fixture.store.describe(action).unwrap().unwrap().state,
            ApprovalState::ForgetPendingRevoke {
                local_purge_complete: false,
                hub_revoke_complete: false,
                receipt: r,
                ..
            } if r == receipt
        ));
    }
}
