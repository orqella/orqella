//! Local denial evidence, independent of the portable pairing file. Only
//! fingerprints belong here: a new invitation for the same device is valid.
use super::{PairingData, hash_token};
use crate::util::{open_read_no_follow, sync_dir, write_atomic};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

const FILE: &str = "pairing-revocations.json";

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct History {
    pub blocked: BTreeSet<String>,
    // Written BEFORE the replacement. A failed route publication rolls the
    // pairing file back; in that case the old credential must remain usable.
    pub replacing: Option<String>,
    // Config is published separately. Resolve this marker against the
    // destination secret before another rotation or a restore replaces it.
    rotating: Option<String>,
}

fn read<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e.into()),
        Ok(meta) if meta.is_file() => Ok(serde_json::from_reader(open_read_no_follow(path)?)?),
        Ok(_) => bail!("not a regular pairing file"),
    }
}

impl History {
    pub fn load(path: &Path, current: &PairingData) -> Result<Self> {
        let mut history: Self = read(&path.with_file_name(FILE))?;
        if history
            .blocked
            .iter()
            .chain(&history.replacing)
            .chain(&history.rotating)
            .any(|hash| !valid_hash(hash))
        {
            bail!("invalid pairing revocation history");
        }
        if let Some(old) = history.replacing.take()
            && !current.devices.iter().any(|d| d.token_hash == old)
        {
            history.blocked.insert(old);
        }
        // Also covers older installations and a failure to write just the
        // history file. Never replace the last evidence of a revocation.
        for device in &current.devices {
            if device.revoked_at.is_some() {
                history.blocked.insert(device.token_hash.clone());
            }
        }
        Ok(history)
    }

    fn resolve_rotation(&mut self, current: Option<&str>) {
        if let Some(old) = self.rotating.take()
            && !current.is_some_and(|secret| hash_token(secret) == old)
        {
            self.blocked.insert(old);
        }
    }

    pub fn stage_rotation(&mut self, current: &str) {
        self.resolve_rotation(Some(current));
        self.rotating = (!current.is_empty()).then(|| hash_token(current));
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_atomic(&path.with_file_name(FILE), &serde_json::to_vec(self)?)?;
        sync_dir(path.parent().context("missing pairing directory")?)
    }
}

impl PairingData {
    pub(super) fn read(path: &Path) -> Result<Self> {
        let data: Self = read(path)?;
        data.validate()?;
        Ok(data)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let mut machines = BTreeSet::new();
        let mut credentials = BTreeSet::new();
        for device in &self.devices {
            if device.machine_id.trim().is_empty()
                || !machines.insert(&device.machine_id)
                || !credentials.insert(&device.token_hash)
                || !valid_hash(&device.token_hash)
                || device
                    .token
                    .as_ref()
                    .is_some_and(|token| hash_token(token) != device.token_hash)
            {
                bail!("inconsistent paired credential");
            }
        }
        Ok(())
    }

    // Pre-binding Tailnet credentials cannot prove who received the token.
    // A node ID in config (or a matching DNS name) is not pairing evidence.
    pub(super) fn retire_unbound(&mut self, history: &mut History) -> usize {
        let mut retired = 0;
        for device in &mut self.devices {
            if device.revoked_at.is_none()
                && device.transport == "tailnet"
                && device.tailnet_node_id.trim().is_empty()
            {
                history.blocked.insert(device.token_hash.clone());
                device.block();
                device.pending = None;
                retired += 1;
            }
        }
        retired
    }

    pub(super) fn block(&mut self, history: &History) -> usize {
        let mut count = 0;
        for device in &mut self.devices {
            if device.revoked_at.is_none() && history.blocked.contains(&device.token_hash) {
                device.block();
                count += 1;
            }
        }
        count
    }
}

pub(crate) fn backup_snapshot(path: &Path, config: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    let mut data = match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => PairingData::default(),
        Err(e) => return Err(e.into()),
        Ok(meta) if meta.is_file() => {
            use std::io::Read;
            open_read_no_follow(path)?.read_to_end(&mut bytes)?;
            serde_json::from_slice(&bytes)?
        }
        Ok(_) => bail!("not a regular pairing file"),
    };
    data.validate()?;
    let history = History::load(path, &data)?;
    // Capture the exact bytes checked, including the second copy of hub
    // credentials in config. A safety backup may contain a damaged config.
    let stale_route = std::str::from_utf8(config)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(text).ok())
        .and_then(|value| {
            value
                .get("peers")?
                .as_array()
                .map(|routes| routes.iter().any(|route| history.blocked_route(route)))
        })
        .unwrap_or(false);
    if stale_route || data.block(&history) != 0 {
        bail!("Finish revoking paired devices before creating a backup.");
    }
    Ok((!bytes.is_empty()).then_some(bytes))
}

impl History {
    fn blocked_route(&self, route: &toml::Value) -> bool {
        route
            .get("token")
            .and_then(toml::Value::as_str)
            .is_some_and(|token| self.blocked.contains(&hash_token(token)))
    }
}

#[derive(Default)]
pub(crate) struct RestoreChanges {
    pub blocked_pairings: usize,
    pub protected_secret: bool,
    pub removed_routes: bool,
}

/// Resolve any interrupted replacement against the *destination*, before
/// swapping files. Neither the archive nor a rollback can weaken local policy.
pub(crate) fn reconcile_restore(
    path: &Path,
    staged: &Path,
    config: &mut toml::Value,
    destination: Option<&toml::Value>,
) -> Result<RestoreChanges> {
    let current = destination
        .and_then(|cfg| cfg.get("peer_token")?.as_str())
        .filter(|secret| !secret.trim().is_empty());
    let mut local = PairingData::read(path)?;
    let mut history = History::load(path, &local)?;
    local.retire_unbound(&mut history);
    history.resolve_rotation(current);
    if !history.blocked.is_empty() || path.with_file_name(FILE).try_exists()? {
        history.save(path)?;
    }
    let mut incoming = PairingData::read(staged)?;
    // Only use incoming fingerprints to filter this archive. Never let an
    // untrusted restore write new denials into the destination's history.
    let retired = incoming.retire_unbound(&mut history);
    let mut changes = RestoreChanges {
        blocked_pairings: retired + incoming.block(&history),
        ..Default::default()
    };
    if changes.blocked_pairings > 0 {
        write_atomic(staged, &serde_json::to_vec_pretty(&incoming)?)?;
    }
    if config
        .get("peer_token")
        .and_then(toml::Value::as_str)
        .is_some_and(|secret| history.blocked.contains(&hash_token(secret)))
    {
        let replacement = current
            .filter(|secret| !history.blocked.contains(&hash_token(secret)))
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        config["peer_token"] = toml::Value::String(replacement);
        changes.protected_secret = true;
    }
    if let Some(routes) = config.get_mut("peers").and_then(toml::Value::as_array_mut) {
        let before = routes.len();
        routes.retain(|route| !history.blocked_route(route));
        changes.removed_routes = routes.len() != before;
    }
    Ok(changes)
}
