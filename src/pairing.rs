//! Transport-neutral machine pairing and native-client authorization.
//!
//! Pairing creates a shared per-pair token. The target stores a hash for
//! incoming peer requests and, for hub pairs, the token itself so it can call
//! back. The source stores the token in its route config. Desktop pairs get a
//! one-way token used only for the native privileged-session exchange.

use anyhow::Result;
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
    machine_id: String,
    name: String,
    kind: String,
    transport: String,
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

#[derive(Debug, Clone, Serialize)]
pub struct PairedDeviceView {
    pub machine_id: String,
    pub name: String,
    pub kind: String,
    pub transport: String,
    pub source_url: Option<String>,
    pub created_at: String,
    pub last_seen_at: Option<String>,
    pub revoked: bool,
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
    target_machine_id: String,
    target_name: String,
    expires: Instant,
}

#[derive(Debug, Clone)]
struct PendingNative {
    machine_id: String,
    expires: Instant,
}

pub struct PairingStore {
    path: PathBuf,
    data: RwLock<PairingData>,
    pending: RwLock<HashMap<String, PendingPair>>,
    native: RwLock<HashMap<String, PendingNative>>,
    claim_attempts: RwLock<VecDeque<Instant>>,
}

impl PairingStore {
    pub fn load(path: PathBuf) -> Self {
        let data = if path.is_file() {
            let _ = crate::util::restrict_file(&path);
            match std::fs::read_to_string(&path)
                .ok()
                .and_then(|raw| serde_json::from_str::<PairingData>(&raw).ok())
            {
                Some(data) => data,
                None => {
                    tracing::warn!(path = %path.display(), "could not read paired devices; starting empty");
                    PairingData::default()
                }
            }
        } else {
            PairingData::default()
        };
        Self {
            path,
            data: RwLock::new(data),
            pending: RwLock::new(HashMap::new()),
            native: RwLock::new(HashMap::new()),
            claim_attempts: RwLock::new(VecDeque::new()),
        }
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
        let Some(pending) = self
            .pending
            .write()
            .expect("pairing pending lock")
            .remove(code.trim())
        else {
            return Ok(None);
        };
        if pending.expires <= Instant::now() {
            return Ok(None);
        }
        let token = random_token();
        let token_hash = hash_token(&token);
        let now = crate::util::now_iso();
        let mut data = self.data.write().expect("pairing data lock");
        if let Some(existing) = data
            .devices
            .iter_mut()
            .find(|device| device.machine_id == source.machine_id)
        {
            existing.name = source.name.clone();
            existing.kind = source.kind.clone();
            existing.transport = source.transport.clone();
            existing.token_hash = token_hash.clone();
            existing.token = Some(token.clone());
            existing.source_url = source.url.clone();
            existing.last_seen_at = Some(now.clone());
            existing.revoked_at = None;
        } else {
            if data.devices.len() >= MAX_PAIRED_DEVICES {
                return Ok(None);
            }
            data.devices.push(PairedDevice {
                machine_id: source.machine_id.clone(),
                name: source.name.clone(),
                kind: source.kind.clone(),
                transport: source.transport.clone(),
                token_hash,
                token: Some(token.clone()),
                source_url: source.url.clone(),
                created_at: now.clone(),
                last_seen_at: Some(now),
                revoked_at: None,
            });
        }
        self.save(&data)?;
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
        let machine_id = machine_id.trim();
        let token = token.trim();
        if machine_id.is_empty() || token.is_empty() {
            anyhow::bail!("a machine id and pair token are required");
        }
        let token_hash = hash_token(token);
        let now = crate::util::now_iso();
        let mut data = self.data.write().expect("pairing data lock");
        if let Some(existing) = data
            .devices
            .iter_mut()
            .find(|device| device.machine_id == machine_id)
        {
            existing.name = name.to_string();
            existing.kind = kind.to_string();
            existing.transport = transport.to_string();
            existing.token_hash = token_hash;
            existing.token = Some(token.to_string());
            existing.source_url = source_url.map(str::to_string);
            existing.last_seen_at = Some(now);
            existing.revoked_at = None;
        } else {
            if data.devices.len() >= MAX_PAIRED_DEVICES {
                anyhow::bail!("too many paired devices");
            }
            data.devices.push(PairedDevice {
                machine_id: machine_id.to_string(),
                name: name.to_string(),
                kind: kind.to_string(),
                transport: transport.to_string(),
                token_hash,
                token: Some(token.to_string()),
                source_url: source_url.map(str::to_string),
                created_at: now.clone(),
                last_seen_at: Some(now),
                revoked_at: None,
            });
        }
        self.save(&data)
    }

    /// Revoke every paired device token. Used when the local peer secret is
    /// rotated.
    pub fn revoke_all(&self) -> Result<usize> {
        let mut data = self.data.write().expect("pairing data lock");
        let now = crate::util::now_iso();
        let mut revoked = 0;
        for device in &mut data.devices {
            if device.revoked_at.is_none() {
                device.revoked_at = Some(now.clone());
                device.token = None;
                revoked += 1;
            }
        }
        if revoked > 0 {
            self.save(&data)?;
        }
        Ok(revoked)
    }

    /// Verify a per-pair token used by a peer API request.
    pub fn verify_peer_token(&self, token: &str) -> Option<String> {
        let hash = hash_token(token);
        let data = self.data.read().expect("pairing data lock");
        data.devices
            .iter()
            .find(|device| {
                device.revoked_at.is_none()
                    && constant_time_eq(device.token_hash.as_bytes(), hash.as_bytes())
            })
            .map(|device| device.machine_id.clone())
    }

    /// List paired devices without token material.
    pub fn list(&self) -> Vec<PairedDeviceView> {
        self.data
            .read()
            .expect("pairing data lock")
            .devices
            .iter()
            .map(|device| PairedDeviceView {
                machine_id: device.machine_id.clone(),
                name: device.name.clone(),
                kind: device.kind.clone(),
                transport: device.transport.clone(),
                source_url: device.source_url.clone(),
                created_at: device.created_at.clone(),
                last_seen_at: device.last_seen_at.clone(),
                revoked: device.revoked_at.is_some(),
            })
            .collect()
    }

    /// Revoke a paired device and its token.
    pub fn revoke(&self, machine_id: &str) -> bool {
        let mut data = self.data.write().expect("pairing data lock");
        let Some(device) = data
            .devices
            .iter_mut()
            .find(|device| device.machine_id == machine_id)
        else {
            return false;
        };
        device.revoked_at = Some(crate::util::now_iso());
        device.token = None;
        !self.save(&data).is_err()
    }

    /// Mint a one-time native-session code for a paired desktop token.
    pub fn start_native(&self, token: &str) -> Option<PairingCode> {
        let machine_id = self.verify_peer_token(token)?;
        let code = random_code();
        self.native.write().expect("native pending lock").insert(
            code.clone(),
            PendingNative {
                machine_id,
                expires: Instant::now() + NATIVE_CODE_TTL,
            },
        );
        Some(PairingCode {
            code,
            expires_in_secs: NATIVE_CODE_TTL.as_secs(),
        })
    }

    /// Consume a native-session code. Returns the paired machine id.
    pub fn claim_native(&self, code: &str) -> Option<String> {
        let pending = self
            .native
            .write()
            .expect("native pending lock")
            .remove(code.trim())?;
        (pending.expires > Instant::now()).then_some(pending.machine_id)
    }

    fn save(&self, data: &PairingData) -> Result<()> {
        let raw = serde_json::to_vec_pretty(data)?;
        crate::util::write_atomic(&self.path, &raw)?;
        crate::util::restrict_file(&self.path)?;
        Ok(())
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

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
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
            store.claim_native(&native.code).as_deref(),
            Some("desktop-1")
        );
        assert!(store.claim_native(&native.code).is_none());
        assert!(store.start_native("wrong-token").is_none());
    }

    #[test]
    fn revoke_removes_token_access_and_persists() {
        let (_root, store) = store();
        let code = store.start_pairing("target-1", "Target");
        let claim = store
            .claim(&code.code, &source("source-1", "hub"))
            .expect("claim result")
            .expect("claim");
        assert!(store.revoke("source-1"));
        assert!(store.verify_peer_token(&claim.token).is_none());
        let reloaded = PairingStore::load(store.path.clone());
        assert!(reloaded.verify_peer_token(&claim.token).is_none());
        assert!(reloaded.list()[0].revoked);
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
