//! Optional, explicitly paired native WebRTC access.
mod client;
mod discovery;
mod graphical;
mod hub;
mod invite;
mod mailbox;
mod rtc;
mod selection;
mod signal;
use crate::{
    config::Paths,
    pairing::{AccessLease, PairLease},
    util,
};
use anyhow::{Context, Result, bail, ensure};
use aws_lc_rs::signature::{self, KeyPair, PqdsaKeyPair};
pub use client::{
    choices, connect, import, link_tailnet, profiles, request, save_approval, verify_file,
};
pub(crate) use discovery::Listeners;
pub(crate) use graphical::{Pending, invitation, stage};
#[cfg(all(test, target_os = "linux"))]
pub(crate) use hub::authenticated_dispatch;
pub use hub::provision_mailbox;
pub(crate) use hub::{approve, binding, mailbox_keys, network, resume, save_network};
pub(crate) use hub::{set_discovery, set_relay};
pub use invite::Invitation;
pub use mailbox::{MailboxCheck, check_listeners, check_mailbox};
pub use rtc::PairRelay;
pub(crate) use selection::Challenge;
pub use selection::Choice;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::timeout;
use uuid::Uuid;

const SIG: usize = 3309;
tokio::task_local! {static AUTHENTICATED: Uuid;}

pub(crate) fn matches_route(lease: Option<&PairLease>) -> bool {
    let route = AUTHENTICATED.try_with(|id| *id).ok();
    route == lease.filter(|p| p.private_route).map(|p| p.id)
}

pub(crate) fn permits(access: Option<&AccessLease>) -> bool {
    match access {
        Some(AccessLease::Session { pair, .. }) => matches_route(pair.as_ref()),
        Some(AccessLease::Peer(p)) => matches_route(Some(p)),
        None => true,
    }
}

// A condition on an already authorized local app request, never a grant.
// Don't derive public identifiers from URLs containing credentials.
#[derive(Clone)]
pub(crate) struct AppTarget(pub String);

pub(crate) fn app_target(mount: &crate::config::ProxyConfig) -> Option<String> {
    let url = url::Url::parse(&mount.base_url).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let fields = (
        "orqella/private-app/1",
        &mount.id,
        mount.host.as_deref()?,
        &mount.base_url,
        mount.frame,
        mount.rewrite_origin,
        mount.websocket,
    );
    Some(fingerprint(&serde_json::to_vec(&fields).ok()?))
}

pub(crate) fn catalog_row(
    mut row: serde_json::Value,
    mount: &crate::config::ProxyConfig,
) -> serde_json::Value {
    if AUTHENTICATED.try_with(|_| ()).is_ok()
        && let Some(target) = app_target(mount)
    {
        row["private_target"] = target.into();
    }
    row
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn public(seed: [u8; 32]) -> Result<Vec<u8>> {
    Ok(
        PqdsaKeyPair::from_seed(&signature::ML_DSA_65_SIGNING, &seed)?
            .public_key()
            .as_ref()
            .to_vec(),
    )
}

struct Link {
    key: PqdsaKeyPair,
    remote: Vec<u8>,
    secret: [u8; 32],
}
impl Link {
    fn new(seed: [u8; 32], remote: Vec<u8>, secret: [u8; 32]) -> Result<Self> {
        ensure!(remote.len() == signature::ML_DSA_65_SIGNING.public_key_len());
        let key = PqdsaKeyPair::from_seed(&signature::ML_DSA_65_SIGNING, &seed)?;
        ensure!(key.public_key().as_ref() != remote);
        Ok(Self {
            key,
            remote,
            secret,
        })
    }
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>> {
        let mut sig = vec![0; SIG];
        ensure!(self.key.sign(msg, &mut sig)? == SIG);
        Ok(sig)
    }
    fn verify(&self, msg: &[u8], sig: &[u8]) -> Result<()> {
        signature::UnparsedPublicKey::new(&signature::ML_DSA_65, &self.remote).verify(msg, sig)?;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    key: String,
    expires: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    device: String,
    key: String,
    secret: [u8; 32],
    expires: u64,
    host: String,
    port: u16,
}

fn fingerprint(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn root(paths: &Paths) -> Result<PathBuf> {
    let dir = paths.data_dir.join("private-route");
    std::fs::create_dir_all(&dir)?;
    util::restrict_dir(&dir)?;
    Ok(dir)
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let mut data = Vec::new();
    util::open_read_no_follow(path)?
        .take(32769)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= 32768, "oversized private route file");
    serde_json::from_slice(&data).map_err(|_| anyhow::anyhow!("invalid private route file"))
}

fn private_credential(file: &Path) -> Result<String> {
    let input = util::open_read_no_follow(file)?;
    ensure!(input.metadata()?.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            input.metadata()?.permissions().mode() & 0o077 == 0,
            "protect the credential file"
        );
    }
    let mut value = String::new();
    input.take(66).read_to_string(&mut value)?;
    if value.ends_with('\n') {
        value.pop();
    }
    Ok(value)
}

fn create(path: &Path, value: &impl Serialize) -> Result<String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let data = serde_json::to_vec(value)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&data)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    util::sync_dir(parent)?;
    Ok(fingerprint(&data))
}

fn advance(path: &Path, seq: u64) -> Result<()> {
    let previous: u64 = read(path)?;
    ensure!(seq > previous, "stale negotiation");
    util::write_atomic(path, seq.to_string().as_bytes())?;
    util::sync_dir(path.parent().context("missing private directory")?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing::{PairingSource, PairingStore};
    #[tokio::test]
    async fn module_capabilities_stay_on_the_issuing_route() -> Result<()> {
        let home = tempfile::tempdir()?;
        let state =
            crate::state::AppState::new(Paths::from_root(home.path())?, Default::default()).await?;
        let source = PairingSource {
            machine_id: "fixture".into(),
            name: "Device".into(),
            kind: "desktop".into(),
            url: None,
            transport: "webrtc".into(),
        };
        state
            .pairing
            .register_bound(&source, "first", "", |_| Ok(()))?;
        let lease = state.pairing.private_lease("first").unwrap();
        let session = state.issue_session(Some(lease.clone()));
        let access = state.session_grant(&session);
        let (socket, media) = crate::pairing::REQUEST_ACCESS
            .scope(access, async {
                (state.ws_token("sample"), crate::media::issue("sample", 60))
            })
            .await;
        let allowed = || {
            let ws = state.socket_grant("sample", &socket).is_some();
            let media = crate::media::authorize(|id| state.access_generation(id), &media, "sample")
                .is_some();
            (ws, media)
        };
        assert_eq!(allowed(), (false, false));
        assert_eq!(
            AUTHENTICATED
                .scope(Uuid::new_v4(), async { allowed() })
                .await,
            (false, false)
        );
        assert_eq!(
            AUTHENTICATED.scope(lease.id, async { allowed() }).await,
            (true, true)
        );
        state
            .pairing
            .register_bound(&source, "second", "", |_| Ok(()))?;
        assert!(!lease.valid());
        assert_eq!(
            AUTHENTICATED.scope(lease.id, async { allowed() }).await,
            (false, false)
        );
        Ok(())
    }
    #[tokio::test]
    async fn native_proofs_are_route_bound_and_revocation_survives_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("paired-devices.json");
        let pairs = PairingStore::load(file.clone());
        let source = PairingSource {
            machine_id: "fixture".into(),
            name: "Device".into(),
            kind: "desktop".into(),
            url: None,
            transport: "webrtc".into(),
        };
        pairs.register_bound(&source, "fixture-token", "", |_| Ok(()))?;
        assert!(pairs.verify_peer_token("fixture-token").is_none());
        assert!(pairs.start_native("fixture-token").is_none());
        let lease = pairs.private_lease("fixture-token").unwrap();
        let code = pairs.native_for(lease.clone()).code;
        assert!(pairs.claim_native(&code).is_none());
        AUTHENTICATED
            .scope(Uuid::new_v4(), async {
                assert!(pairs.claim_native(&code).is_none());
                assert!(!matches_route(Some(&lease)));
            })
            .await;
        AUTHENTICATED
            .scope(lease.id, async {
                assert!(!matches_route(None));
                assert_eq!(pairs.claim_native(&code).unwrap().id, lease.id);
                assert!(pairs.claim_native(&code).is_none());
            })
            .await;
        let pending = pairs.native_for(lease.clone()).code;
        pairs.revoke("fixture")?;
        assert!(!lease.valid());
        AUTHENTICATED
            .scope(lease.id, async {
                assert!(pairs.claim_native(&pending).is_none());
            })
            .await;
        timeout(Duration::from_secs(1), lease.revoked()).await?;
        assert!(
            PairingStore::load(file)
                .private_lease("fixture-token")
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn high_water_mark_never_resets_on_missing_or_damaged_storage() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("seq");
        assert!(advance(&path, 1).is_err());
        create(&path, &0u64)?;
        advance(&path, 12)?;
        assert!(advance(&path, 12).is_err());
        assert!(advance(&path, 5).is_err());
        assert_eq!(read::<u64>(&path)?, 12);
        std::fs::write(&path, b"invalid")?;
        assert!(advance(&path, 13).is_err());
        Ok(())
    }

    #[test]
    fn profile_import_requires_matching_secret_seed_and_independent_fingerprint() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = Paths::from_root(dir.path())?;
        let path = dir.path().join("request");
        let digest = request(&paths, &path)?;
        assert!(verify_file(&path, "wrong").is_err());
        let req: Request = serde_json::from_value(verify_file(&path, &digest)?)?;
        let approval = Approval {
            device: fingerprint(&hex::decode(req.key)?),
            key: hex::encode(public([6; 32])?),
            secret: [7; 32],
            expires: now()? + 120,
            host: "hub.localhost".into(),
            port: 9477,
        };
        let response = dir.path().join("approval");
        let digest = create(&response, &approval)?;
        assert!(import(&paths, "../escape", &response, &digest).is_err());
        assert!(import(&paths, "hub", &response, "wrong").is_err());
        import(&paths, "hub", &response, &digest)?;
        assert!(import(&paths, "copy", &response, &digest).is_err());
        assert_eq!(profiles(&paths)?, ["hub"]);
        Ok(())
    }
}
