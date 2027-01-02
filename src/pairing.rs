//! Transport-neutral machine pairing and native-client authorization.
//!
//! Pairing creates a shared per-pair token. The target stores a hash for
//! incoming peer requests and, for hub pairs, the token itself so it can call
//! back. The source stores the token in its route config. Desktop pairs get a
//! one-way token used only for the native privileged-session exchange.

pub(crate) mod history;
use history::History;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::RwLock;
use std::time::{Duration, Instant};

const PAIR_CODE_TTL: Duration = Duration::from_secs(300);
const NATIVE_CODE_TTL: Duration = Duration::from_secs(60);
const MAX_PAIRED_DEVICES: usize = 256;
const CLAIM_ATTEMPT_WINDOW: Duration = Duration::from_secs(60);
const MAX_CLAIM_ATTEMPTS: usize = 30;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct PairingData {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    devices: Vec<PairedDevice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairedDevice {
    #[serde(skip)]
    generation: Generation,
    #[serde(skip)]
    pending: Option<RevocationPending>,
    machine_id: String,
    name: String,
    kind: String,
    transport: String,
    #[serde(default)]
    tailnet_node_id: String,
    /// SHA-256 hex of the shared pair token.
    token_hash: String,
    /// Present only for hub pairs; needed for outbound calls to the source.
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    source_url: Option<String>,
    created_at: String,
    #[serde(default)]
    last_seen_at: Option<String>,
    #[serde(default)]
    revoked_at: Option<String>,
}

// Only this record owns the sender. Replacing or revoking a pairing drops it,
// waking all existing streams, even if the same machine pairs again immediately.
#[derive(Debug, Clone)]
struct Generation {
    id: uuid::Uuid,
    live: tokio::sync::watch::Sender<()>,
}

impl Default for Generation {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            live: tokio::sync::watch::channel(()).0,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PairLease {
    pub machine_id: String,
    pub principal: [u8; 32],
    pub tailnet_node_id: Option<String>,
    pub id: uuid::Uuid,
    live: tokio::sync::watch::Receiver<()>,
}

impl PairLease {
    pub fn valid(&self) -> bool {
        self.live.has_changed().is_ok()
    }

    pub async fn revoked(mut self) {
        let _ = self.live.changed().await;
    }
}

impl PairedDevice {
    fn block(&mut self) {
        self.generation = Generation::default();
        self.revoked_at = Some(crate::util::now_iso());
        self.token = None;
        self.pending = Some(RevocationPending::Cleanup);
    }

    fn lease(&self) -> PairLease {
        PairLease {
            machine_id: self.machine_id.clone(),
            principal: Sha256::digest(format!("pair-owner-v1\0{}", self.token_hash)).into(),
            tailnet_node_id: (self.transport == "tailnet").then(|| self.tailnet_node_id.clone()),
            id: self.generation.id,
            live: self.generation.live.subscribe(),
        }
    }
}

/// A dashboard cookie has its own lifetime even when minted by a pairing.
/// Never expose the cookie itself in a capability or a detached task.
#[derive(Debug, Clone)]
pub(crate) enum AccessLease {
    Peer(PairLease),
    Scoped {
        id: uuid::Uuid,
        approval: crate::approvals::ApprovalLease,
        home: Option<tokio::sync::watch::Receiver<()>>,
        card: Option<tokio::sync::watch::Receiver<()>>,
    },
    Session {
        id: uuid::Uuid,
        expires: Instant,
        live: tokio::sync::watch::Receiver<()>,
        home: Option<tokio::sync::watch::Receiver<()>>,
        card: Option<tokio::sync::watch::Receiver<()>>,
        pair: Option<PairLease>,
    },
}

impl AccessLease {
    pub fn id(&self) -> uuid::Uuid {
        match self {
            Self::Peer(pair) => pair.id,
            Self::Session { id, .. } | Self::Scoped { id, .. } => *id,
        }
    }

    fn pairing(&self) -> Option<&PairLease> {
        match self {
            Self::Peer(pair) => Some(pair),
            Self::Session { pair, .. } => pair.as_ref(),
            Self::Scoped { .. } => None,
        }
    }

    pub fn valid(&self) -> bool {
        if let Self::Scoped {
            approval,
            home,
            card,
            ..
        } = self
        {
            return approval.valid()
                && home.as_ref().is_none_or(|h| h.has_changed().is_ok())
                && card
                    .as_ref()
                    .is_none_or(|c| !c.has_changed().unwrap_or(true));
        }
        if let Self::Session {
            expires,
            live,
            home,
            card,
            ..
        } = self
            && (*expires <= Instant::now()
                || live.has_changed().is_err()
                || home.as_ref().is_some_and(|h| h.has_changed().is_err())
                || card
                    .as_ref()
                    .is_some_and(|c| c.has_changed().unwrap_or(true)))
        {
            return false;
        }
        self.pairing().is_none_or(PairLease::valid)
    }

    pub async fn revoked(self) {
        match self {
            Self::Peer(pair) => pair.revoked().await,
            Self::Scoped {
                approval,
                home,
                card,
                ..
            } => {
                tokio::select! {
                    _ = approval.revoked() => {},
                    _ = async { if let Some(mut home) = home { let _ = home.changed().await; } }, if home.is_some() => {},
                    _ = async { if let Some(mut card) = card { let _ = card.changed().await; } }, if card.is_some() => {},
                }
            }
            Self::Session {
                expires,
                mut live,
                home,
                card,
                pair,
                ..
            } => {
                tokio::select! {
                    _ = live.changed() => {},
                    _ = async { if let Some(mut card) = card { let _ = card.changed().await; } }, if card.is_some() => {},
                    _ = async { if let Some(mut home) = home { let _ = home.changed().await; } }, if home.is_some() => {},
                    _ = tokio::time::sleep(expires.saturating_duration_since(Instant::now())) => {},
                    _ = async { if let Some(pair) = pair { pair.revoked().await } }, if pair.is_some() => {},
                }
            }
        }
    }
}

tokio::task_local! {
    pub(crate) static REQUEST_ACCESS: Option<AccessLease>;
}

pub(crate) fn current_access() -> Option<AccessLease> {
    REQUEST_ACCESS.try_with(Clone::clone).ok().flatten()
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RevocationPending {
    Cleanup,
    Unsaved,
}

#[derive(Debug, Clone, Serialize)]
pub struct PairedDeviceView {
    pub revision: uuid::Uuid,
    pub current: bool,
    pub machine_id: String,
    pub name: String,
    pub kind: String,
    pub transport: String,
    pub source_url: Option<String>,
    pub created_at: String,
    pub last_seen_at: Option<String>,
    pub revoked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revocation_pending: Option<RevocationPending>,
}

#[derive(Debug, Clone)]
pub struct PairingSource {
    pub machine_id: String,
    pub name: String,
    pub kind: String,
    pub url: Option<String>,
    pub transport: String,
}

#[derive(Debug, Clone)]
pub struct PairingClaim {
    pub target_machine_id: String,
    pub target_name: String,
    pub token: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PairingCode {
    pub code: String,
    pub expires_in_secs: u64,
}

#[derive(Debug, Clone)]
struct PendingPair {
    issuer: Option<AccessLease>,
    target_machine_id: String,
    target_name: String,
    expires: Instant,
}

#[derive(Debug, Clone)]
struct PendingNative {
    lease: PairLease,
    expires: Instant,
}

pub struct PairingStore {
    path: PathBuf,
    unavailable: bool,
    mutation: std::sync::Mutex<()>,
    data: RwLock<PairingData>,
    pending: RwLock<HashMap<String, PendingPair>>,
    native: RwLock<HashMap<String, PendingNative>>,
    claim_attempts: RwLock<VecDeque<Instant>>,
}

impl PairingStore {
    pub fn load(path: PathBuf) -> Self {
        let load = || -> Result<PairingData> {
            let mut data = PairingData::read(&path)?;
            if path.try_exists()? {
                crate::util::restrict_file(&path)?;
            }
            let mut history = History::load(&path, &data)?;
            let retired = data.retire_unbound(&mut history);
            if retired != 0 {
                // Persist denial before removing credentials. AppState prunes
                // their routes before the first discovery pass, even on retry.
                history.save(&path)?;
                data.save(&path)?;
                tracing::info!(retired, "retired unbound Tailnet pairings");
            }
            data.block(&history);
            Ok(data)
        };
        let (data, unavailable) = match load() {
            Ok(data) => (data, false),
            Err(error) => {
                tracing::warn!(%error, "cannot verify pairing history; paired access paused");
                (PairingData::default(), true)
            }
        };
        Self {
            path,
            unavailable,
            mutation: std::sync::Mutex::new(()),
            data: RwLock::new(data),
            pending: RwLock::new(HashMap::new()),
            native: RwLock::new(HashMap::new()),
            claim_attempts: RwLock::new(VecDeque::new()),
        }
    }

    pub(crate) fn available(&self) -> Result<()> {
        if self.unavailable {
            bail!(
                "Paired access is paused. Repair paired devices and revocation history, then restart the hub."
            );
        }
        Ok(())
    }

    /// Bound public claim attempts per process. Pair codes are 80-bit random,
    /// so this is defense in depth rather than the primary authorization.
    pub fn allow_claim_attempt(&self) -> bool {
        let now = Instant::now();
        let mut attempts = self.claim_attempts.write().expect("claim attempts lock");
        while attempts
            .front()
            .is_some_and(|attempt| now.duration_since(*attempt) >= CLAIM_ATTEMPT_WINDOW)
        {
            attempts.pop_front();
        }
        if attempts.len() >= MAX_CLAIM_ATTEMPTS {
            return false;
        }
        attempts.push_back(now);
        true
    }

    /// Start a target-side pairing code.
    pub fn start_pairing(&self, machine_id: &str, name: &str) -> PairingCode {
        let code = random_code();
        let pending = PendingPair {
            issuer: current_access(),
            target_machine_id: machine_id.to_string(),
            target_name: name.to_string(),
            expires: Instant::now() + PAIR_CODE_TTL,
        };
        self.pending
            .write()
            .expect("pairing pending lock")
            .insert(code.clone(), pending);
        PairingCode {
            code,
            expires_in_secs: PAIR_CODE_TTL.as_secs(),
        }
    }

    /// Claim a target-side pairing code. Returns the target identity and the
    /// shared token the source must store.
    pub fn claim(&self, code: &str, source: &PairingSource) -> Result<Option<PairingClaim>> {
        self.claim_bound(code, source, "", |_| Ok(()))
    }

    pub(crate) fn claim_bound(
        &self,
        code: &str,
        source: &PairingSource,
        node_id: &str,
        publish: impl FnOnce(&str) -> Result<()>,
    ) -> Result<Option<PairingClaim>> {
        let Some(pending) = self
            .pending
            .write()
            .expect("pairing pending lock")
            .remove(code.trim())
        else {
            return Ok(None);
        };
        if pending.expires <= Instant::now() || pending.issuer.is_some_and(|lease| !lease.valid()) {
            return Ok(None);
        }
        let token = random_token();
        self.register_bound(source, &token, node_id, publish)?;
        Ok(Some(PairingClaim {
            target_machine_id: pending.target_machine_id,
            target_name: pending.target_name,
            token,
        }))
    }

    /// Record a token learned from a pairing target. The token is stored as a
    /// hash for incoming peer requests and retained for outbound calls.
    pub fn register_peer(
        &self,
        machine_id: &str,
        name: &str,
        kind: &str,
        transport: &str,
        token: &str,
        source_url: Option<&str>,
    ) -> Result<()> {
        self.register_bound(
            &PairingSource {
                machine_id: machine_id.to_string(),
                name: name.to_string(),
                kind: kind.to_string(),
                transport: transport.to_string(),
                url: source_url.map(str::to_string),
            },
            token,
            "",
            |_| Ok(()),
        )
    }

    pub(crate) fn register_bound(
        &self,
        source: &PairingSource,
        token: &str,
        node_id: &str,
        publish: impl FnOnce(&str) -> Result<()>,
    ) -> Result<()> {
        let machine_id = source.machine_id.trim();
        let name = &source.name;
        let kind = source.kind.as_str();
        let transport = &source.transport;
        let source_url = source.url.as_deref();
        if transport == "tailnet" && node_id.trim().is_empty() {
            anyhow::bail!("a verified Tailnet node is required");
        }
        let token = token.trim();
        if machine_id.is_empty() || token.is_empty() {
            anyhow::bail!("a machine id and pair token are required");
        }
        let token_hash = hash_token(token);
        let now = crate::util::now_iso();
        // Readers keep the old generation until all local writes succeed.
        // Do not hold the data lock across route publication: a health probe
        // may already own the route lock while checking a pairing lease.
        let _mutation = self.mutation.lock().expect("pairing mutation");
        self.available()?;
        let mut data = self.data.read().expect("pairing data lock").clone();
        let mut history = History::load(&self.path, &data)?;
        if history.blocked.contains(&token_hash)
            || data
                .devices
                .iter()
                .any(|device| device.token_hash == token_hash)
        {
            anyhow::bail!("pairing requires a fresh token");
        }
        let saved_token = (kind == "hub").then(|| token.to_string());
        if let Some(existing) = data
            .devices
            .iter_mut()
            .find(|device| device.machine_id == machine_id)
        {
            history.replacing = Some(existing.token_hash.clone());
            existing.generation = Generation::default();
            existing.pending = None;
            existing.name = name.to_string();
            existing.kind = kind.to_string();
            existing.transport = transport.to_string();
            existing.tailnet_node_id = node_id.to_string();
            existing.token_hash = token_hash;
            existing.token = saved_token;
            existing.source_url = source_url.map(str::to_string);
            existing.last_seen_at = Some(now);
            existing.revoked_at = None;
        } else {
            if data.devices.len() >= MAX_PAIRED_DEVICES {
                anyhow::bail!("too many paired devices");
            }
            data.devices.push(PairedDevice {
                generation: Generation::default(),
                pending: None,
                machine_id: machine_id.to_string(),
                name: name.to_string(),
                kind: kind.to_string(),
                transport: transport.to_string(),
                tailnet_node_id: node_id.to_string(),
                token_hash,
                token: saved_token,
                source_url: source_url.map(str::to_string),
                created_at: now.clone(),
                last_seen_at: Some(now),
                revoked_at: None,
            });
        }
        if history.replacing.is_some() || !history.blocked.is_empty() {
            history.save(&self.path)?;
        }
        data.save(&self.path)?;
        if let Err(error) = publish(token) {
            self.data
                .read()
                .expect("pairing data lock")
                .save(&self.path)
                .map_err(|rollback| {
                    anyhow::anyhow!("{error}; restoring paired devices failed: {rollback}")
                })?;
            return Err(error);
        }
        *self.data.write().expect("pairing data lock") = data;
        Ok(())
    }

    /// Revoke every paired device token. Used when the local peer secret is
    /// rotated.
    pub fn revoke_all(&self) -> Result<usize> {
        self.pending.write().expect("pairing pending lock").clear();
        self.revoke_matching(None, None)
    }

    pub fn revoke_all_for_rotation(&self, current_secret: &str) -> Result<usize> {
        self.pending.write().expect("pairing pending lock").clear();
        self.revoke_matching(None, Some(current_secret))
    }

    pub fn revoke(&self, machine_id: &str) -> Result<usize> {
        self.revoke_matching(Some(machine_id), None)
    }

    fn revoke_matching(&self, machine_id: Option<&str>, rotate: Option<&str>) -> Result<usize> {
        let _mutation = self.mutation.lock().expect("pairing mutation");
        self.available()?;
        let mut data = self.data.write().expect("pairing data lock");
        let mut revoked = 0;
        for device in &mut data.devices {
            if (device.revoked_at.is_none() || device.pending.is_some())
                && machine_id.is_none_or(|id| device.machine_id == id)
            {
                device.block();
                revoked += 1;
            }
        }
        // Attempt both writes even if the first fails. Neither failure can
        // restore a live generation. A retry requires a fresh review.
        let history = History::load(&self.path, &data).and_then(|mut h| {
            if let Some(current) = rotate {
                h.stage_rotation(current);
            }
            h.save(&self.path)
        });
        let devices = data.save(&self.path);
        if history.is_err() || devices.is_err() {
            let unsaved = history.is_err() && devices.is_err();
            tracing::warn!(?history, ?devices, "pairing revocation incomplete");
            if unsaved {
                for device in &mut data.devices {
                    if device.pending.is_some()
                        && machine_id.is_none_or(|id| device.machine_id == id)
                    {
                        device.pending = Some(RevocationPending::Unsaved);
                    }
                }
                bail!(
                    "Access blocked in memory only. Restarting may restore access. Fix storage and retry revocation before restarting."
                );
            }
            bail!("Access blocked. Fix storage and retry revocation to finish cleanup.");
        }
        for device in &mut data.devices {
            if machine_id.is_none_or(|id| device.machine_id == id) {
                device.pending = None;
            }
        }
        Ok(revoked)
    }

    // A pending cleanup can be retried but must never mint a lease.
    pub(crate) fn can_revoke(&self, machine_id: &str, revision: uuid::Uuid) -> bool {
        self.data
            .read()
            .expect("pairing data lock")
            .devices
            .iter()
            .any(|d| {
                d.machine_id == machine_id
                    && d.generation.id == revision
                    && (d.revoked_at.is_none() || d.pending.is_some())
            })
    }

    pub(crate) fn route_cleanup_failed(&self, machine_id: &str) {
        for device in &mut self.data.write().expect("pairing data lock").devices {
            if device.revoked_at.is_some() && device.machine_id == machine_id {
                device.pending = Some(RevocationPending::Cleanup);
            }
        }
    }

    /// Verify a per-pair token used by a peer API request.
    pub fn verify_peer_token(&self, token: &str) -> Option<String> {
        self.peer_lease(token).map(|lease| lease.machine_id)
    }

    pub(crate) fn peer_lease(&self, token: &str) -> Option<PairLease> {
        let hash = hash_token(token);
        let data = self.data.read().expect("pairing data lock");
        data.devices
            .iter()
            .find(|device| {
                device.revoked_at.is_none()
                    && constant_time_eq(device.token_hash.as_bytes(), hash.as_bytes())
            })
            .map(PairedDevice::lease)
    }

    pub(crate) fn generation(&self, id: uuid::Uuid) -> Option<PairLease> {
        self.data
            .read()
            .expect("pairing data lock")
            .devices
            .iter()
            .find(|device| device.revoked_at.is_none() && device.generation.id == id)
            .map(PairedDevice::lease)
    }

    pub(crate) fn route_lease(
        &self,
        peer: &crate::config::PeerConfig,
    ) -> Result<Option<PairLease>> {
        if !peer.is_pair_route() {
            return Ok(None);
        }
        let lease = self
            .peer_lease(&peer.token)
            .filter(|lease| lease.machine_id == peer.machine_id)
            .ok_or_else(|| anyhow::anyhow!("pairing is no longer active"))?;
        Ok(Some(lease))
    }

    /// List paired devices without token material.
    pub fn list(&self) -> Vec<PairedDeviceView> {
        let current = current_access().and_then(|lease| lease.pairing().map(|pair| pair.id));
        self.data
            .read()
            .expect("pairing data lock")
            .devices
            .iter()
            .map(|device| PairedDeviceView {
                revision: device.generation.id,
                current: current == Some(device.generation.id),
                machine_id: device.machine_id.clone(),
                name: device.name.clone(),
                kind: device.kind.clone(),
                transport: device.transport.clone(),
                source_url: device.source_url.clone(),
                created_at: device.created_at.clone(),
                last_seen_at: device.last_seen_at.clone(),
                revoked: device.revoked_at.is_some() && device.pending.is_none(),
                revocation_pending: device.pending,
            })
            .collect()
    }

    /// Mint a one-time native-session code for a paired desktop token.
    pub fn start_native(&self, token: &str) -> Option<PairingCode> {
        let lease = self.peer_lease(token)?;
        let code = random_code();
        let mut native = self.native.write().expect("native pending lock");
        native.retain(|_, entry| entry.expires > Instant::now() && entry.lease.valid());
        native.insert(
            code.clone(),
            PendingNative {
                lease,
                expires: Instant::now() + NATIVE_CODE_TTL,
            },
        );
        Some(PairingCode {
            code,
            expires_in_secs: NATIVE_CODE_TTL.as_secs(),
        })
    }

    pub(crate) fn native_uses_tailnet(&self, code: &str) -> bool {
        self.native
            .read()
            .expect("native pending lock")
            .get(code.trim())
            .is_some_and(|pending| pending.lease.tailnet_node_id.is_some())
    }

    pub(crate) fn claim_native(&self, code: &str) -> Option<PairLease> {
        let pending = self
            .native
            .write()
            .expect("native pending lock")
            .remove(code.trim())?;
        (pending.expires > Instant::now() && pending.lease.valid()).then_some(pending.lease)
    }

    pub(crate) fn retain_native_codes(&self, verified: impl Fn(&PairLease) -> bool) {
        self.native
            .write()
            .expect("native pending lock")
            .retain(|_, pending| verified(&pending.lease));
    }
}

impl PairingData {
    fn save(&self, path: &std::path::Path) -> Result<()> {
        let raw = serde_json::to_vec_pretty(self)?;
        crate::util::write_atomic(path, &raw)?;
        crate::util::sync_dir(path.parent().context("missing pairing directory")?)
    }
}

fn random_code() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 10]>())
}

fn random_token() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in left.iter().zip(right) {
        difference |= left ^ right;
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(id: &str, kind: &str) -> PairingSource {
        PairingSource {
            machine_id: id.into(),
            name: format!("Source {id}"),
            kind: kind.into(),
            url: Some("http://127.0.0.1:9477".into()),
            transport: "direct".into(),
        }
    }

    fn store() -> (tempfile::TempDir, PairingStore) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("paired-devices.json");
        (root, PairingStore::load(path))
    }

    #[test]
    fn registered_peer_tokens_verify_and_revoke_together() {
        let (_root, store) = store();
        store
            .register_peer(
                "target-1",
                "Target",
                "hub",
                "direct",
                "pair-token",
                Some("http://127.0.0.1:9478"),
            )
            .expect("register peer");
        assert_eq!(
            store.verify_peer_token("pair-token").as_deref(),
            Some("target-1")
        );
        assert_eq!(store.revoke_all().expect("revoke all"), 1);
        assert!(store.verify_peer_token("pair-token").is_none());
        assert!(store.revoke_all().expect("second revoke").eq(&0));
    }

    #[test]
    fn pairing_code_is_one_time_and_tokens_verify() {
        let (_root, store) = store();
        let code = store.start_pairing("target-1", "Target");
        let claim = store
            .claim(&code.code, &source("source-1", "hub"))
            .expect("claim result")
            .expect("claim");
        assert_eq!(claim.target_machine_id, "target-1");
        assert_eq!(claim.target_name, "Target");
        assert!(store.verify_peer_token(&claim.token).as_deref() == Some("source-1"));
        assert!(
            store
                .claim(&code.code, &source("source-2", "hub"))
                .expect("claim result")
                .is_none()
        );
        assert_eq!(store.list().len(), 1);
    }

    #[test]
    fn expired_codes_are_rejected() {
        let (_root, store) = store();
        let code = store.start_pairing("target-1", "Target");
        store
            .pending
            .write()
            .expect("pending")
            .get_mut(&code.code)
            .expect("code")
            .expires = Instant::now() - Duration::from_secs(1);
        assert!(
            store
                .claim(&code.code, &source("source-1", "hub"))
                .expect("claim result")
                .is_none()
        );
    }

    #[test]
    fn claim_attempts_are_rate_limited_per_process() {
        let (_root, store) = store();
        for _ in 0..MAX_CLAIM_ATTEMPTS {
            assert!(store.allow_claim_attempt());
        }
        assert!(!store.allow_claim_attempt());
        if let Some(attempt) = store
            .claim_attempts
            .write()
            .expect("claim attempts")
            .front_mut()
        {
            *attempt = Instant::now() - CLAIM_ATTEMPT_WINDOW;
        }
        assert!(store.allow_claim_attempt());
    }

    #[test]
    fn native_codes_bind_to_the_token_and_are_one_time() {
        let (_root, store) = store();
        let code = store.start_pairing("target-1", "Target");
        let claim = store
            .claim(&code.code, &source("desktop-1", "desktop"))
            .expect("claim result")
            .expect("claim");
        let native = store.start_native(&claim.token).expect("native code");
        assert_eq!(
            store
                .claim_native(&native.code)
                .map(|lease| lease.machine_id)
                .as_deref(),
            Some("desktop-1")
        );
        assert!(store.claim_native(&native.code).is_none());
        assert!(store.start_native("wrong-token").is_none());
    }

    #[test]
    fn failed_writes_stop_existing_access_and_need_a_new_review() {
        let (root, store) = store();
        let peer = source("desk", "desktop");
        store
            .register_bound(&peer, "first", "", |_| Ok(()))
            .unwrap();
        let lease = store.peer_lease("first").unwrap();
        let native = store.start_native("first").unwrap();
        let history = root.path().join("pairing-revocations.json");
        let held = root.path().join("held");
        std::fs::rename(&store.path, &held).unwrap();
        std::fs::create_dir(&store.path).unwrap();
        std::fs::create_dir(&history).unwrap();
        let err = store.revoke("desk").unwrap_err();
        assert!(err.to_string().contains("Restarting may restore access"));
        assert!(!lease.valid());
        assert!(store.claim_native(&native.code).is_none());
        assert!(store.start_native("first").is_none());
        let view = &store.list()[0];
        assert!(matches!(
            view.revocation_pending,
            Some(RevocationPending::Unsaved)
        ));
        assert!(!view.revoked);
        assert!(!store.can_revoke("desk", lease.id));
        assert!(store.can_revoke("desk", view.revision));
        assert!(store.generation(view.revision).is_none());
        std::fs::remove_dir(&store.path).unwrap();
        std::fs::rename(held, &store.path).unwrap();
        // The primary file succeeds even if writing the history still fails.
        assert!(store.revoke_all().is_err());
        assert!(matches!(
            store.list()[0].revocation_pending,
            Some(RevocationPending::Cleanup)
        ));
        std::fs::remove_dir(history).unwrap();
        let restarted = PairingStore::load(store.path.clone());
        assert!(restarted.start_native("first").is_none());
        restarted
            .register_bound(&peer, "second", "", |_| Ok(()))
            .unwrap();
        assert!(!restarted.can_revoke("desk", view.revision));
        assert!(restarted.start_native("second").is_some());
        assert!(
            restarted
                .register_bound(&peer, "first", "", |_| Ok(()))
                .is_err()
        );
    }

    #[test]
    fn failed_route_publication_does_not_retire_the_working_pair_on_restart() {
        let (_root, store) = store();
        let peer = source("desk", "hub");
        store
            .register_bound(&peer, "first", "", |_| Ok(()))
            .unwrap();
        assert!(
            store
                .register_bound(&peer, "second", "", |_| bail!("no route"))
                .is_err()
        );
        let restarted = PairingStore::load(store.path.clone());
        assert!(restarted.start_native("first").is_some());
        assert!(restarted.start_native("second").is_none());
        restarted
            .register_bound(&peer, "third", "", |_| Ok(()))
            .unwrap();
        let final_store = PairingStore::load(store.path.clone());
        assert!(final_store.start_native("third").is_some());
        assert!(
            final_store
                .register_bound(&peer, "first", "", |_| Ok(()))
                .is_err()
        );
    }

    #[test]
    fn revoke_removes_token_access_and_persists() {
        let (_root, store) = store();
        let code = store.start_pairing("target-1", "Target");
        let claim = store
            .claim(&code.code, &source("source-1", "hub"))
            .expect("claim result")
            .expect("claim");
        assert_eq!(store.revoke("source-1").unwrap(), 1);
        assert!(store.verify_peer_token(&claim.token).is_none());
        let reloaded = PairingStore::load(store.path.clone());
        assert!(reloaded.verify_peer_token(&claim.token).is_none());
        assert!(reloaded.list()[0].revoked);
    }

    #[tokio::test]
    async fn replacing_a_pair_invalidates_its_pending_proofs_and_media() {
        let (_root, store) = store();
        let pair = || {
            store
                .claim(
                    &store.start_pairing("target", "Target").code,
                    &source("desk", "desktop"),
                )
                .unwrap()
                .unwrap()
        };
        let first = pair();
        let native = store.start_native(&first.token).unwrap();
        let (invite, local, remote) = REQUEST_ACCESS
            .scope(
                store.peer_lease(&first.token).map(AccessLease::Peer),
                async {
                    (
                        store.start_pairing("target", "Target"),
                        crate::media::issue("video", 60),
                        crate::media::issue_for("node:video", 60, "opaque"),
                    )
                },
            )
            .await;
        let resolve = |id| store.generation(id).map(AccessLease::Peer);
        assert!(crate::media::authorize(resolve, &local, "video").is_some());
        assert!(crate::media::authorize(resolve, &remote, "node:video").is_some());
        let second = pair();
        assert!(store.start_native(&second.token).is_some());
        assert!(store.claim_native(&native.code).is_none());
        assert!(
            store
                .claim(&invite.code, &source("other", "hub"))
                .unwrap()
                .is_none()
        );
        assert!(crate::media::authorize(resolve, &local, "video").is_none());
        assert!(crate::media::authorize(resolve, &remote, "node:video").is_none());
    }

    #[test]
    fn token_hashes_never_appear_in_the_view() {
        let (_root, store) = store();
        let code = store.start_pairing("target-1", "Target");
        let claim = store
            .claim(&code.code, &source("source-1", "hub"))
            .expect("claim result")
            .expect("claim");
        let json = serde_json::to_string(&store.list()).unwrap();
        assert!(!json.contains(&claim.token));
        assert!(!json.contains("token_hash"));
    }
}
