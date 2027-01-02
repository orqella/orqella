//! Device-local remembered authority, separate from short-lived view sessions.
//! Callers supply freshly verified identities and resource bindings, never
//! deserialize an HTTP body directly into an authorization decision.
use crate::pairing::constant_time_eq;
use crate::util;
use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use uuid::Uuid;

const FILE: &str = "scoped-approvals-v1.json";
const MAX_ACTIVE: usize = 256;
const MAX_RECORDS: usize = 4096;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const LEASE_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Transport {
    Local,
    Tailnet {
        node: String,
    },
    Pair {
        credential: String,
        node: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Owner {
    pub principal: [u8; 32],
    pub device: Uuid,
    pub transport: Transport,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub machine: String,
    pub transport: Transport,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Card {
    pub target: Target,
    pub module: String,
    pub approval: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Resource {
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
        cards: Vec<Card>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub owner: Owner,
    pub target: Target,
    pub resource: Resource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub installation: Uuid,
    pub id: Uuid,
    pub generation: Uuid,
    pub action: Uuid,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub receipt: Receipt,
    pub scope: Scope,
    pub label: String,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

// Never include credential fingerprints in a diagnostic view or Debug output.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    approval: Approval,
    credential_hash: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    version: u32,
    installation: Uuid,
    machine: String,
    records: Vec<Record>,
}

struct State {
    data: Data,
    live: HashMap<Uuid, watch::Sender<()>>,
    paused: bool,
}

/// One daemon owns this local store. It is deliberately outside backup/Sync
/// targets: restoring content cannot restore an old approval or its credential.
pub struct ApprovalStore {
    path: PathBuf,
    _lock: std::fs::File,
    state: Mutex<State>,
}

/// A renewed approval is not a full-dashboard session. Routing must still
/// verify the current resource and transport and impose this lease's lifetime.
#[derive(Clone, Debug)]
pub struct ApprovalLease {
    pub receipt: Receipt,
    scope: Scope,
    expires: Instant,
    live: watch::Receiver<()>,
}

impl ApprovalLease {
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    pub fn valid(&self) -> bool {
        Instant::now() < self.expires && self.live.has_changed().is_ok()
    }

    pub async fn revoked(mut self) {
        tokio::select! {
            _ = self.live.changed() => {},
            _ = tokio::time::sleep(self.expires.saturating_duration_since(Instant::now())) => {},
        }
    }
}

fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn identity(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        bail!("invalid approval identity");
    }
    Ok(())
}

impl Transport {
    fn validate(&self) -> Result<()> {
        match self {
            Self::Local => {}
            Self::Tailnet { node } => identity(node)?,
            Self::Pair { credential, node } => {
                if !valid_hash(credential) {
                    bail!("invalid pairing fingerprint");
                }
                if let Some(node) = node {
                    identity(node)?;
                }
            }
        }
        Ok(())
    }
}

impl Target {
    fn validate(&self) -> Result<()> {
        util::validate_module_id(&self.machine)?;
        if self.machine == "local" {
            bail!("approval needs an absolute machine identity");
        }
        self.transport.validate()
    }
}

impl Scope {
    fn normalize(&mut self) {
        if let Resource::Board { cards, .. } = &mut self.resource {
            cards.sort_by(|a, b| {
                (&a.target.machine, &a.module).cmp(&(&b.target.machine, &b.module))
            });
        }
    }

    fn validate(&self) -> Result<()> {
        if self.owner.device.is_nil() || self.owner.principal == [0; 32] {
            bail!("approval needs an enrolled device and principal");
        }
        self.owner.transport.validate()?;
        self.target.validate()?;
        match &self.resource {
            Resource::Module {
                id,
                approval: binding,
            }
            | Resource::App { mount: id, binding } => {
                util::validate_module_id(id)?;
                if !valid_hash(binding) {
                    bail!("invalid resource approval binding");
                }
            }
            Resource::Board { id, epoch, cards } => {
                util::validate_module_id(id)?;
                if epoch.is_nil() || cards.len() > 128 {
                    bail!("invalid board approval");
                }
                let mut seen = HashSet::new();
                for card in cards {
                    card.target.validate()?;
                    util::validate_module_id(&card.module)?;
                    if !valid_hash(&card.approval)
                        || !seen.insert((&card.target.machine, &card.module))
                    {
                        bail!("invalid or duplicate board card approval");
                    }
                }
            }
        }
        Ok(())
    }
}

impl Data {
    fn validate(&self, machine: &str) -> Result<()> {
        if self.version != 1 || self.installation.is_nil() || self.machine != machine {
            bail!("unsupported approval store or different hub installation");
        }
        if self.records.len() > MAX_RECORDS
            || self
                .records
                .iter()
                .filter(|r| r.approval.revoked_at.is_none())
                .count()
                > MAX_ACTIVE
        {
            bail!("approval store capacity exceeded");
        }
        let mut ids = HashSet::new();
        let mut generations = HashSet::new();
        let mut actions = HashSet::new();
        let mut credentials = HashSet::new();
        for record in &self.records {
            let approval = &record.approval;
            let receipt = approval.receipt;
            if receipt.installation != self.installation
                || receipt.id.is_nil()
                || receipt.generation.is_nil()
                || receipt.action.is_nil()
                || !ids.insert(receipt.id)
                || !generations.insert(receipt.generation)
                || !actions.insert(receipt.action)
                || !valid_hash(&record.credential_hash)
                || !credentials.insert(&record.credential_hash)
                || approval.label.len() > 200
                || approval.label.chars().any(char::is_control)
                || chrono::DateTime::parse_from_rfc3339(&approval.created_at).is_err()
                || approval
                    .revoked_at
                    .as_ref()
                    .is_some_and(|v| chrono::DateTime::parse_from_rfc3339(v).is_err())
            {
                bail!("invalid approval record");
            }
            approval.scope.validate()?;
            let local_target = |target: &Target| {
                !matches!(target.transport, Transport::Local) || target.machine == self.machine
            };
            if !local_target(&approval.scope.target)
                || matches!(&approval.scope.resource, Resource::Board { cards, .. }
                    if cards.iter().any(|card| !local_target(&card.target)))
            {
                bail!("local approval target does not match this hub");
            }
        }
        Ok(())
    }

    fn save(&self, path: &Path) -> Result<()> {
        self.validate(&self.machine)?;
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > MAX_BYTES {
            bail!("approval store capacity exceeded");
        }
        util::write_atomic(path, &bytes)?;
        util::sync_dir(path.parent().context("missing approval directory")?)
    }
}

impl State {
    fn available(&self) -> Result<()> {
        if self.paused {
            bail!("remembered access is paused after an incomplete storage operation");
        }
        Ok(())
    }

    fn pause(&mut self) {
        self.paused = true;
        self.live.clear();
    }

    fn activate(&mut self) {
        self.live = self
            .data
            .records
            .iter()
            .filter(|r| r.approval.revoked_at.is_none())
            .map(|r| (r.approval.receipt.id, watch::channel(()).0))
            .collect();
        self.paused = false;
    }
}

impl ApprovalStore {
    pub fn open(directory: &Path, machine: &str) -> Result<Self> {
        util::validate_module_id(machine)?;
        if machine == "local" {
            bail!("approval needs an absolute hub identity");
        }
        std::fs::create_dir_all(directory)?;
        let lock = util::open_append_no_follow(&directory.join("scoped-approvals.lock"))?;
        lock.try_lock()
            .context("approval store is already in use")?;
        let path = directory.join(FILE);
        let data = match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let data = Data {
                    version: 1,
                    installation: Uuid::new_v4(),
                    machine: machine.into(),
                    records: vec![],
                };
                data.save(&path)?;
                data
            }
            Err(e) => return Err(e.into()),
            Ok(meta) => {
                if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
                    bail!("invalid approval store file");
                }
                let mut bytes = Vec::new();
                util::open_read_no_follow(&path)?
                    .take(MAX_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.len() > MAX_BYTES {
                    bail!("approval store capacity exceeded");
                }
                let data: Data =
                    serde_json::from_slice(&bytes).context("invalid approval store")?;
                data.validate(machine)?;
                util::restrict_file(&path)?;
                data
            }
        };
        let mut state = State {
            data,
            live: HashMap::new(),
            paused: false,
        };
        state.activate();
        Ok(Self {
            path,
            _lock: lock,
            state: Mutex::new(state),
        })
    }

    /// For the trusted connection owner only. Persist it there before approval;
    /// neither this store nor an enrollment response saves the plaintext.
    pub fn new_credential() -> String {
        URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
    }

    pub fn installation(&self) -> Result<Uuid> {
        let state = self.state.lock().expect("approval store");
        state.available()?;
        Ok(state.data.installation)
    }

    pub fn list(&self) -> Result<Vec<Approval>> {
        let state = self.state.lock().expect("approval store");
        state.available()?;
        Ok(state
            .data
            .records
            .iter()
            .map(|r| r.approval.clone())
            .collect())
    }

    pub fn get(&self, receipt: Receipt) -> Result<Option<Approval>> {
        let state = self.state.lock().expect("approval store");
        // Read-only identity metadata remains available for authorizing an
        // explicit retry of a failed revocation. This never creates a lease.
        Ok(state
            .data
            .records
            .iter()
            .find(|record| record.approval.receipt == receipt)
            .map(|record| record.approval.clone()))
    }

    /// Commit one explicit, freshly reviewed action. Reconciliation with the
    /// same action and credential returns its original result, never new access.
    pub fn remember(
        &self,
        action: Uuid,
        mut scope: Scope,
        label: String,
        credential: &str,
    ) -> Result<Receipt> {
        scope.validate()?;
        scope.normalize();
        if action.is_nil()
            || credential.len() != 43
            || URL_SAFE_NO_PAD
                .decode(credential)
                .ok()
                .is_none_or(|bytes| bytes.len() != 32)
        {
            bail!("invalid approval action or credential");
        }
        let mut state = self.state.lock().expect("approval store");
        state.available()?;
        let credential_hash = hash(credential);
        if let Some(record) = state
            .data
            .records
            .iter()
            .find(|r| r.approval.receipt.action == action)
        {
            if record.approval.revoked_at.is_some()
                || record.approval.scope != scope
                || !constant_time_eq(
                    record.credential_hash.as_bytes(),
                    credential_hash.as_bytes(),
                )
            {
                bail!("approval action changed or was revoked");
            }
            return Ok(record.approval.receipt);
        }
        let receipt = Receipt {
            installation: state.data.installation,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            action,
        };
        let mut next = state.data.clone();
        next.records.push(Record {
            approval: Approval {
                receipt,
                scope,
                label,
                created_at: util::now_iso(),
                revoked_at: None,
            },
            credential_hash,
        });
        // Validation/quota refusal cannot pause or replace existing approvals.
        next.validate(&next.machine)?;
        if serde_json::to_vec(&next)?.len() > MAX_BYTES {
            bail!("approval store capacity exceeded");
        }
        if let Err(error) = next.save(&self.path) {
            state.pause();
            return Err(error);
        }
        state.data = next;
        state.live.insert(receipt.id, watch::channel(()).0);
        Ok(receipt)
    }

    /// `current` must come from fresh server-side transport and resource
    /// verification. Possession of a renewal credential alone grants nothing.
    pub fn renew(
        &self,
        receipt: Receipt,
        credential: &str,
        current: &Scope,
    ) -> Result<Option<ApprovalLease>> {
        let mut state = self.state.lock().expect("approval store");
        state.available()?;
        if credential.len() != 43 {
            return Ok(None);
        }
        let mut current = current.clone();
        if current.validate().is_err() {
            return Ok(None);
        }
        current.normalize();
        let credential_hash = hash(credential);
        let found = state.data.records.iter().any(|record| {
            record.approval.receipt == receipt
                && record.approval.revoked_at.is_none()
                && record.approval.scope == current
                && constant_time_eq(
                    record.credential_hash.as_bytes(),
                    credential_hash.as_bytes(),
                )
        });
        Ok(found.then(|| ApprovalLease {
            receipt,
            scope: current,
            expires: Instant::now() + LEASE_TTL,
            live: state
                .live
                .entry(receipt.id)
                .or_insert_with(|| watch::channel(()).0)
                .subscribe(),
        }))
    }

    /// Retire live transport/resource generations without deleting remembered
    /// consent. Only a fresh verified renewal can construct another lease.
    pub fn retire_live(&self, affected: impl Fn(&Scope) -> bool) {
        let mut state = self.state.lock().expect("approval store");
        let ids: Vec<_> = state
            .data
            .records
            .iter()
            .filter(|r| affected(&r.approval.scope))
            .map(|r| r.approval.receipt.id)
            .collect();
        for id in ids {
            state.live.remove(&id);
        }
    }

    /// End live leases before attempting the durable write. A failed write is
    /// reported as incomplete and pauses renewal until explicit retry/restart.
    pub fn revoke(&self, receipt: Receipt) -> Result<bool> {
        let mut state = self.state.lock().expect("approval store");
        let Some(record) = state
            .data
            .records
            .iter_mut()
            .find(|r| r.approval.receipt == receipt)
        else {
            state.available()?;
            return Ok(false);
        };
        if record.approval.revoked_at.is_none() {
            record.approval.revoked_at = Some(util::now_iso());
        }
        state.live.remove(&receipt.id);
        if let Err(error) = state.data.save(&self.path) {
            state.pause();
            return Err(error);
        }
        // A successful retry may restore unrelated approvals, never old leases.
        if state.paused {
            state.activate();
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
