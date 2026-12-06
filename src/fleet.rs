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
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::RwLock;
use std::time::{Duration, Instant};

const IDENTITY_TTL: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_CONCURRENCY: usize = 8;

/// One Orqella hub discovered on the tailnet.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FleetPeer {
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
            .get("x-forwarded-for")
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
        let identity = crate::tailnet::whois(&request.source_ip)
            .await
            .map_err(|_| FleetAuthError::IdentityUnverified)?;
        self.remember(&request.source_ip, &identity);
        validate_identity(&request, &identity)?;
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
    if !identity.machine_authorized {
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
    /// The remote is reachable but did not authorize the request. That means
    /// Tailscale ACLs, a disabled fleet, or a non-Orqella service; omit it.
    Denied,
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
    let info = response
        .json::<PeerInfo>()
        .await
        .map_err(|error| ProbeError::Other(format!("invalid peer identity: {error}")))?;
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
        node_id: peer.node_id.clone(),
        machine_id,
        name: if info.name.trim().is_empty() {
            peer.hostname.clone()
        } else {
            info.name.trim().to_string()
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

/// Refresh the fleet cache. Only online peers are probed; a peer blocked by
/// Tailscale ACLs is dropped. A previously discovered machine that is merely
/// offline stays visible as offline until it disappears from the tailnet.
pub async fn discover(state: &AppState, status: &TailnetStatus) -> Vec<FleetPeer> {
    let config = state.config();
    if !config.tailnet.enabled || !config.tailnet.fleet {
        return Vec::new();
    }
    let previous = state.fleet_peers();
    let previous_by_node = previous
        .into_iter()
        .map(|peer| (peer.node_id.clone(), peer))
        .collect::<HashMap<_, _>>();
    let client = state.client.clone();
    let port = config.tailnet.serve_port;
    let peers = status.peers.clone();
    let results = stream::iter(peers.into_iter().map(|peer| {
        let previous = previous_by_node.get(&peer.node_id).cloned();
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
                Ok(fleet) => Some(fleet),
                Err(ProbeError::Denied) => None,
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
    results.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id().cmp(right.id()))
    });
    results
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
        let request = ServeRequest::from_headers(&headers("a@example.com", "1.2.3.4, 100.64.0.2"))
            .expect("request");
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
