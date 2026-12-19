//! Tailnet-wide fleet discovery and Serve-identity authorization.
//!
//! Tailscale is the trust boundary for the fleet. Every online tailnet peer is
//! probed on Orqella's Serve port; peers that answer `/api/v1/peer/info` are
//! shown as machines even when they have no Orqella pairing. Peer API requests
//! that do not carry a pair token are authorized by verifying that they arrived
//! through this hub's Serve host and that `tailscale whois` resolves the
//! forwarded source address to an authorized tailnet node.

use crate::state::AppState;
use crate::tailnet::{TailnetIdentity, TailnetPeer, TailnetStatus};
use axum::http::{HeaderMap, StatusCode};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::RwLock;
use std::time::{Duration, Instant};

const IDENTITY_TTL: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_CONCURRENCY: usize = 8;

/// One Orqella hub discovered on the tailnet.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetPeer {
    /// The node was explicitly paired as another installation. Only a new
    /// pairing of this machine ID may reactivate its saved links.
    #[serde(default)]
    pub reserved: bool,
    /// A positive ID mismatch survives inconclusive probes. Only a matching
    /// /peer/info or explicit pairing can clear it.
    #[serde(skip)]
    pub changed: bool,
    /// Tailscale node id. Stable for the life of the device registration.
    pub node_id: String,
    /// Orqella machine id reported by the remote daemon.
    pub machine_id: String,
    pub name: String,
    pub dns_name: String,
    pub url: String,
    pub online: bool,
    pub version: String,
    pub latency_ms: u64,
    pub checked_at: String,
    #[serde(default)]
    pub error: Option<String>,
}

impl FleetPeer {
    /// The id used by the shell and peer routes. Prefer Orqella's stable
    /// machine id, then the Tailscale node id as a fallback for older daemons.
    pub fn id(&self) -> &str {
        if self.machine_id.trim().is_empty() {
            &self.node_id
        } else {
            &self.machine_id
        }
    }
}

// This file is destination-local. A restored dashboard may refer to a machine
// ID, but neither a backup nor Sync can vouch for its Tailscale registration.
pub(crate) const BINDINGS: &str = "fleet-bindings.json";
pub(crate) const CHANGED: &str =
    "Tailnet route paused. The machine ID changed. Pair the new installation separately.";

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Binding {
    machine_id: String,
    node_id: String,
    name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reserved: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    changed: bool,
}

impl Binding {
    fn paused(self) -> FleetPeer {
        FleetPeer {
            reserved: self.reserved,
            changed: self.changed,
            node_id: self.node_id,
            machine_id: self.machine_id,
            name: self.name,
            dns_name: String::new(),
            url: String::new(),
            online: false,
            version: String::new(),
            latency_ms: 0,
            checked_at: String::new(),
            error: Some(crate::peers::PAUSED.into()),
        }
    }
}

fn read_bindings(paths: &crate::config::Paths) -> anyhow::Result<Vec<Binding>> {
    let bytes = match std::fs::read(paths.data_dir.join(BINDINGS)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let bindings: Vec<Binding> = serde_json::from_slice(&bytes)?;
    let mut nodes = HashSet::new();
    let mut machines = HashSet::new();
    for binding in &bindings {
        crate::util::validate_module_id(&binding.machine_id)?;
        anyhow::ensure!(
            binding.machine_id != "local"
                && !binding.node_id.trim().is_empty()
                && machines.insert(&binding.machine_id)
                && (binding.reserved || nodes.insert(&binding.node_id)),
            "invalid or ambiguous fleet binding"
        );
    }
    Ok(bindings)
}

pub(crate) fn remembered(paths: &crate::config::Paths) -> anyhow::Result<Vec<FleetPeer>> {
    Ok(read_bindings(paths)?
        .into_iter()
        .map(Binding::paused)
        .collect())
}

fn checked_bindings(state: &AppState) -> anyhow::Result<Vec<Binding>> {
    let previous = read_bindings(&state.paths)?;
    let cached = state.fleet_peers();
    anyhow::ensure!(
        previous.len() == cached.len()
            && previous
                .iter()
                .all(|binding| cached.iter().any(|p| p.id() == binding.machine_id
                    && p.node_id == binding.node_id
                    && p.reserved == binding.reserved)),
        "local fleet bindings changed; restart to verify them"
    );
    Ok(previous)
}

/// Reject an unreadable history before spending a one-time pairing code.
pub(crate) fn check_pairing(state: &AppState) -> anyhow::Result<()> {
    checked_bindings(state).map(|_| ())
}

/// Called with pairing_lock held. Never publish a first sighting without
/// saving its binding, or overwrite a damaged file as though it were empty.
pub(crate) fn publish(state: &AppState, peers: Vec<FleetPeer>) -> anyhow::Result<()> {
    let previous = checked_bindings(state)?;
    let mut bindings: Vec<_> = peers
        .iter()
        .map(|peer| Binding {
            reserved: peer.reserved,
            changed: peer.changed,
            machine_id: peer.id().to_string(),
            node_id: peer.node_id.clone(),
            name: peer.name.clone(),
        })
        .collect();
    bindings.sort_by(|a, b| a.machine_id.cmp(&b.machine_id));
    if previous != bindings {
        crate::util::write_atomic(
            &state.paths.data_dir.join(BINDINGS),
            &serde_json::to_vec(&bindings)?,
        )?;
    }
    state.set_fleet_peers(peers);
    state
        .fleet_verified
        .store(true, std::sync::atomic::Ordering::Release);
    Ok(())
}

/// Only an explicit verified hub pairing can replace an existing binding.
pub(crate) fn rebind(
    state: &AppState,
    machine: &str,
    node: &str,
    name: &str,
) -> anyhow::Result<()> {
    let mut peers = state.fleet_peers();
    peers.retain(|p| p.id() != machine);
    // A reinstall is a new destination, not a rename of the old machine.
    // Preserve every displaced ID even if multiple reinstalls share a node.
    for peer in peers.iter_mut().filter(|p| p.node_id == node) {
        peer.reserved = true;
        peer.changed = false;
        peer.online = false;
        peer.url.clear();
        peer.error = Some(crate::peers::PAUSED.into());
    }
    peers.push(
        Binding {
            reserved: false,
            changed: false,
            machine_id: machine.to_string(),
            node_id: node.to_string(),
            name: name.to_string(),
        }
        .paused(),
    );
    publish(state, peers)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FleetAuthError {
    MissingSource,
    InvalidSource,
    IdentityUnverified,
    DeviceUnauthorized,
    IdentityMismatch,
}

impl FleetAuthError {
    pub fn status(self) -> StatusCode {
        match self {
            Self::InvalidSource => StatusCode::BAD_REQUEST,
            Self::MissingSource
            | Self::IdentityUnverified
            | Self::DeviceUnauthorized
            | Self::IdentityMismatch => StatusCode::FORBIDDEN,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::MissingSource => "missing_source_address",
            Self::InvalidSource => "invalid_source_address",
            Self::IdentityUnverified => "identity_unverified",
            Self::DeviceUnauthorized => "device_unauthorized",
            Self::IdentityMismatch => "identity_mismatch",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::MissingSource => "Tailscale did not forward a source address",
            Self::InvalidSource => "invalid forwarded source address",
            Self::IdentityUnverified => "could not verify the tailnet identity",
            Self::DeviceUnauthorized => "this tailnet device is not authorized",
            Self::IdentityMismatch => "the forwarded identity did not match the tailnet node",
        }
    }
}

/// The identity-bearing parts of a request that reached Orqella through Serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeRequest {
    pub login: String,
    pub source_ip: String,
}

impl ServeRequest {
    pub fn from_headers(headers: &HeaderMap) -> Result<Self, FleetAuthError> {
        // Tailscale Serve appends the immediate peer to X-Forwarded-For. Use
        // the last entry so a client-supplied value cannot choose the address
        // that `tailscale whois` checks.
        let source_ip = headers
            .get_all("x-forwarded-for")
            .iter()
            .next_back()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next_back())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or(FleetAuthError::MissingSource)?;
        if source_ip.parse::<IpAddr>().is_err() {
            return Err(FleetAuthError::InvalidSource);
        }
        let login = headers
            .get("tailscale-user-login")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_string();
        Ok(Self {
            login,
            source_ip: source_ip.to_string(),
        })
    }
}

#[derive(Clone)]
struct CachedIdentity {
    identity: TailnetIdentity,
    at: Instant,
}

/// Short-lived cache for `tailscale whois` results. Peer asset and module
/// requests fan out, so resolving the same tailnet address for every request
/// would be wasteful.
#[derive(Default)]
pub struct FleetAuth {
    cache: RwLock<HashMap<String, CachedIdentity>>,
}

impl FleetAuth {
    pub fn new() -> Self {
        Self::default()
    }

    /// Verify a request that reached the daemon through Tailscale Serve.
    pub async fn verify(&self, headers: &HeaderMap) -> Result<TailnetIdentity, FleetAuthError> {
        let request = ServeRequest::from_headers(headers)?;
        if let Some(identity) = self.cached(&request.source_ip) {
            validate_identity(&request, &identity)?;
            return Ok(identity);
        }
        self.verify_fresh(headers).await
    }

    pub(crate) async fn verify_fresh(
        &self,
        headers: &HeaderMap,
    ) -> Result<TailnetIdentity, FleetAuthError> {
        let request = ServeRequest::from_headers(headers)?;
        let identity = crate::tailnet::whois(&request.source_ip)
            .await
            .map_err(|_| FleetAuthError::IdentityUnverified)?;
        validate_identity(&request, &identity)?;
        self.remember(&request.source_ip, &identity);
        Ok(identity)
    }

    fn cached(&self, source_ip: &str) -> Option<TailnetIdentity> {
        let cache = self.cache.read().expect("fleet auth cache lock");
        let entry = cache.get(source_ip)?;
        (entry.at.elapsed() < IDENTITY_TTL).then(|| entry.identity.clone())
    }

    fn remember(&self, source_ip: &str, identity: &TailnetIdentity) {
        let mut cache = self.cache.write().expect("fleet auth cache lock");
        if cache.len() >= 128 {
            let ttl = IDENTITY_TTL;
            cache.retain(|_, entry| entry.at.elapsed() < ttl);
        }
        cache.insert(
            source_ip.to_string(),
            CachedIdentity {
                identity: identity.clone(),
                at: Instant::now(),
            },
        );
    }
}

fn validate_identity(
    request: &ServeRequest,
    identity: &TailnetIdentity,
) -> Result<(), FleetAuthError> {
    if identity.node_id.trim().is_empty() || !identity.machine_authorized {
        return Err(FleetAuthError::DeviceUnauthorized);
    }
    let login = identity.login_name.trim();
    if login.is_empty() {
        // Tagged nodes do not have a user login. They are authorized by their
        // tailnet tags and the ACLs that let them reach this Serve port.
        if identity.tags.is_empty() || !request.login.is_empty() {
            return Err(FleetAuthError::IdentityMismatch);
        }
    } else if !login.eq_ignore_ascii_case(request.login.trim()) {
        return Err(FleetAuthError::IdentityMismatch);
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct PeerInfo {
    #[serde(default)]
    machine_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
}

enum ProbeError {
    /// A denial is distinct from a temporary outage for a known machine.
    Denied,
    Unverified,
    Other(String),
}

async fn probe_peer(
    client: &reqwest::Client,
    peer: &TailnetPeer,
    port: u16,
) -> Result<FleetPeer, ProbeError> {
    let dns_name = peer.dns_name.trim_end_matches('.').trim();
    if dns_name.is_empty() {
        return Err(ProbeError::Denied);
    }
    let url = format!("https://{dns_name}:{port}");
    let started = Instant::now();
    let response = client
        .get(format!("{url}/api/v1/peer/info"))
        .header("X-Orqella", "1")
        .header(
            "User-Agent",
            format!("orqella/{}", env!("CARGO_PKG_VERSION")),
        )
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
        .map_err(|error| ProbeError::Other(error.to_string()))?;
    let status = response.status();
    if matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ) {
        return Err(ProbeError::Denied);
    }
    if !status.is_success() {
        return Err(ProbeError::Other(format!("HTTP {status}")));
    }
    let info = crate::peers::read_reply(response, crate::peers::JSON_LIMIT)
        .await
        .and_then(|bytes| Ok(serde_json::from_slice::<PeerInfo>(&bytes)?))
        .map_err(|_| ProbeError::Unverified)?;
    Ok(fleet_peer_from_info(
        peer,
        info,
        url,
        started.elapsed().as_millis() as u64,
    ))
}

fn fleet_peer_from_info(
    peer: &TailnetPeer,
    info: PeerInfo,
    url: String,
    latency_ms: u64,
) -> FleetPeer {
    // Older daemons did not report `machine_id`; use the Tailscale node id so
    // every discovered hub still gets a unique shell id.
    let machine_id = if info.machine_id.trim().is_empty() {
        peer.node_id.clone()
    } else {
        info.machine_id.trim().to_string()
    };
    FleetPeer {
        reserved: false,
        changed: false,
        node_id: peer.node_id.clone(),
        machine_id,
        name: if info.name.trim().is_empty() {
            peer.hostname.clone()
        } else {
            info.name.trim().chars().take(256).collect()
        },
        dns_name: peer.dns_name.trim_end_matches('.').trim().to_string(),
        url,
        online: true,
        version: info.version.trim().to_string(),
        latency_ms,
        checked_at: crate::util::now_iso(),
        error: None,
    }
}

/// Refresh the fleet cache. Only online peers are probed; an unknown service
/// declining access is omitted. A previously discovered machine that is merely
/// offline stays visible. A missing or conflicting identity stays paused;
/// a different node cannot take over a saved machine by reusing its name.
pub async fn discover(state: &AppState, status: &TailnetStatus) -> Vec<FleetPeer> {
    let config = state.config();
    if !config.tailnet.enabled || !config.tailnet.fleet {
        return Vec::new();
    }
    let (mut paused, previous): (Vec<_>, Vec<_>) =
        state.fleet_peers().into_iter().partition(|p| p.reserved);
    let reserved: HashSet<_> = paused.iter().map(|p| p.id().to_string()).collect();
    let previous_by_node = previous
        .into_iter()
        .map(|peer| (peer.node_id.clone(), peer))
        .collect::<HashMap<_, _>>();
    let client = state.client.clone();
    let port = config.tailnet.serve_port;
    let peers: Vec<_> = status
        .peers
        .iter()
        .filter(|peer| status.verified_node(&peer.node_id).is_some())
        .cloned()
        .collect();
    for previous in previous_by_node.values() {
        if status.verified_node(&previous.node_id).is_none() {
            paused.push(pause(previous.clone()));
        }
    }
    let results = stream::iter(peers.into_iter().map(|peer| {
        let previous = previous_by_node
            .get(&peer.node_id)
            .cloned()
            .map(|previous| {
                if peer.dns_name.eq_ignore_ascii_case(&previous.dns_name) {
                    previous
                } else {
                    // Don't contact the old URL or adopt a new one before /info.
                    pause(previous)
                }
            });
        let client = client.clone();
        async move {
            if !peer.online {
                return previous.map(|mut fleet| {
                    fleet.online = false;
                    fleet.error = Some("offline".into());
                    fleet.checked_at = crate::util::now_iso();
                    fleet
                });
            }
            match probe_peer(&client, &peer, port).await {
                Ok(fleet) => match previous {
                    Some(old) if old.id() != fleet.id() => {
                        let mut old = pause(old);
                        old.changed = true;
                        old.error = Some(CHANGED.into());
                        Some(old)
                    }
                    _ => Some(fleet),
                },
                Err(ProbeError::Unverified) => previous.map(pause),
                Err(ProbeError::Denied) => previous.map(|old| {
                    let mut fleet = pause(old);
                    fleet.error = Some(crate::peers::DENIED.into());
                    fleet
                }),
                Err(ProbeError::Other(error)) => previous.map(|mut fleet| {
                    fleet.online = false;
                    fleet.error = Some(error);
                    fleet.checked_at = crate::util::now_iso();
                    fleet
                }),
            }
        }
    }))
    .buffer_unordered(PROBE_CONCURRENCY)
    .filter_map(|peer| async move { peer })
    .collect::<Vec<_>>()
    .await;
    let mut results = results;
    results.append(&mut paused);
    // Prefer an established node binding, never order of network completion.
    let mut counts = HashMap::new();
    for peer in &results {
        *counts.entry(peer.id().to_owned()).or_insert(0usize) += 1;
    }
    results.retain(|peer| {
        if reserved.contains(peer.id()) {
            return peer.reserved;
        }
        if let Some(bound) = previous_by_node.values().find(|old| old.id() == peer.id()) {
            return bound.node_id == peer.node_id;
        }
        counts[peer.id()] == 1
            && peer.id() != "local"
            && peer.id() != config.machine_id
            // An existing configuration predates the discovery file on
            // upgrade or restore. A new sighting cannot supersede it.
            && !config.peers.iter().any(|route| {
                (route.id == peer.id() && route.effective_machine_id() != peer.id())
                    || (route.transport == crate::config::PeerTransport::Tailnet
                        && (route.effective_machine_id() == peer.id()) != (route.tailnet_node_id == peer.node_id))
            })
            && crate::util::validate_module_id(peer.id()).is_ok()
    });
    results.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id().cmp(right.id()))
    });
    results
}

pub(crate) fn pause(mut peer: FleetPeer) -> FleetPeer {
    peer.online = false;
    peer.url.clear();
    peer.error = Some(crate::peers::PAUSED.into());
    peer.checked_at = crate::util::now_iso();
    peer
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(login: &str, forwarded: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            "tailscale-user-login",
            HeaderValue::from_str(login).unwrap(),
        );
        headers.insert("x-forwarded-for", HeaderValue::from_str(forwarded).unwrap());
        headers
    }

    fn identity(login: &str) -> TailnetIdentity {
        TailnetIdentity {
            node_id: "n123".into(),
            login_name: login.into(),
            machine_authorized: true,
            tags: Vec::new(),
            ..Default::default()
        }
    }

    #[test]
    fn parses_the_last_forwarded_address() {
        let mut chain = headers("a@example.com", "100.64.0.3");
        chain.append(
            "x-forwarded-for",
            HeaderValue::from_static("1.2.3.4, 100.64.0.2"),
        );
        let request = ServeRequest::from_headers(&chain).expect("request");
        assert_eq!(request.login, "a@example.com");
        assert_eq!(request.source_ip, "100.64.0.2");
    }

    #[test]
    fn rejects_missing_or_invalid_source_addresses() {
        assert_eq!(
            ServeRequest::from_headers(&headers("a@example.com", "")),
            Err(FleetAuthError::MissingSource)
        );
        assert_eq!(
            ServeRequest::from_headers(&headers("a@example.com", "not-an-ip")),
            Err(FleetAuthError::InvalidSource)
        );
    }

    #[test]
    fn validates_matching_user_identity() {
        let request = ServeRequest::from_headers(&headers("a@example.com", "100.64.0.2")).unwrap();
        assert!(validate_identity(&request, &identity("a@example.com")).is_ok());
    }

    #[test]
    fn rejects_a_different_or_unauthorized_identity() {
        let request = ServeRequest::from_headers(&headers("a@example.com", "100.64.0.2")).unwrap();
        assert_eq!(
            validate_identity(&request, &identity("b@example.com")),
            Err(FleetAuthError::IdentityMismatch)
        );
        let mut unauthorized = identity("a@example.com");
        unauthorized.machine_authorized = false;
        assert_eq!(
            validate_identity(&request, &unauthorized),
            Err(FleetAuthError::DeviceUnauthorized)
        );
    }

    #[test]
    fn allows_tagged_nodes_without_a_user_login() {
        let request = ServeRequest::from_headers(&headers("", "100.64.0.2")).unwrap();
        let tagged = TailnetIdentity {
            node_id: "n123".into(),
            tags: vec!["tag:orqella".into()],
            machine_authorized: true,
            ..Default::default()
        };
        assert!(validate_identity(&request, &tagged).is_ok());
    }

    #[test]
    fn rejects_a_user_node_without_a_login() {
        let request = ServeRequest::from_headers(&headers("", "100.64.0.2")).unwrap();
        assert_eq!(
            validate_identity(&request, &identity("a@example.com")),
            Err(FleetAuthError::IdentityMismatch)
        );
    }

    #[test]
    fn peer_info_falls_back_to_the_tailnet_node_id() {
        let peer = TailnetPeer {
            node_id: "n123".into(),
            hostname: "studio".into(),
            dns_name: "studio.tail.ts.net.".into(),
            online: true,
            os: "linux".into(),
            tags: Vec::new(),
            hybrid_handshake: None,
            paired: false,
            fleet: false,
        };
        let info = PeerInfo {
            machine_id: String::new(),
            name: String::new(),
            version: "0.13.0".into(),
        };
        let fleet = fleet_peer_from_info(&peer, info, "https://studio.tail.ts.net:9443".into(), 3);
        assert_eq!(fleet.id(), "n123");
        assert_eq!(fleet.name, "studio");
        assert_eq!(fleet.dns_name, "studio.tail.ts.net");
    }

    #[test]
    fn fleet_peer_uses_machine_id_then_node_id() {
        let mut peer = FleetPeer {
            reserved: false,
            changed: false,
            node_id: "n123".into(),
            machine_id: "machine-1".into(),
            name: "Studio".into(),
            dns_name: "studio.tail.ts.net".into(),
            url: "https://studio.tail.ts.net:9443".into(),
            online: true,
            version: "0.13.0".into(),
            latency_ms: 4,
            checked_at: "2026-12-06T00:00:00Z".into(),
            error: None,
        };
        assert_eq!(peer.id(), "machine-1");
        peer.machine_id.clear();
        assert_eq!(peer.id(), "n123");
    }
}
