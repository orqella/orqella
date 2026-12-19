//! Tailscale Direct transport detection and lifecycle.
//!
//! The daemon stays loopback-only. Tailscale Serve publishes it on the user's
//! tailnet; this module only detects state, manages Orqella's Serve entry, and
//! publishes the active tailnet host to the HTTP allow-list.

use crate::config::{PeerConfig, PeerTransport, TailnetConfig};
use crate::state::AppState;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;
use tokio::process::Command;
use tokio::task::JoinHandle;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(6);
const REFRESH_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize)]
pub struct TailnetPeer {
    pub node_id: String,
    pub hostname: String,
    pub dns_name: String,
    pub online: bool,
    /// Reported WireGuard session, independent of the HTTPS key exchange.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hybrid_handshake: Option<bool>,
    pub os: String,
    pub tags: Vec<String>,
    /// Whether this peer has an Orqella pairing route on this machine.
    pub paired: bool,
    /// Whether this peer answered as an Orqella hub in fleet discovery.
    pub fleet: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TailnetIdentity {
    pub node_id: String,
    pub dns_name: String,
    pub hostname: String,
    pub user_id: String,
    pub login_name: String,
    pub display_name: String,
    pub addresses: Vec<String>,
    pub tags: Vec<String>,
    pub machine_authorized: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TailnetStatus {
    pub enabled: bool,
    pub installed: bool,
    pub running: bool,
    pub version: String,
    pub machine_id: String,
    pub tailnet: String,
    pub node_id: String,
    /// Tailscale login that owns this hub. Empty for tagged nodes without a
    /// user owner. Informational; browser authorization uses the Serve login.
    pub login_name: String,
    pub display_name: String,
    pub hostname: String,
    pub dns_name: String,
    pub ips: Vec<String>,
    pub magic_dns: bool,
    pub https_enabled: bool,
    pub serve_configured: bool,
    pub serve_url: String,
    pub serve_port: u16,
    pub peers: Vec<TailnetPeer>,
    pub error: Option<String>,
}

/// A lightweight Tailscale installation check that does not need an Orqella
/// daemon and never changes Serve configuration.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TailscaleProbe {
    pub installed: bool,
    pub running: bool,
    pub version: String,
    pub login_name: String,
    pub tailnet: String,
    pub dns_name: String,
    pub https_enabled: bool,
    pub error: Option<String>,
}

pub struct TailnetManager {
    config: TailnetConfig,
    status: RwLock<TailnetStatus>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for TailnetManager {
    fn drop(&mut self) {
        if let Some(task) = self.task.lock().expect("tailnet task lock").take() {
            task.abort();
        }
    }
}

impl TailnetManager {
    #[cfg(test)]
    pub(crate) fn fixture(config: TailnetConfig, inventory: Value) -> Arc<Self> {
        Arc::new(Self {
            status: RwLock::new(parse_status(&inventory, &config)),
            config,
            task: Mutex::new(None),
        })
    }

    pub async fn start(state: Arc<AppState>) -> Arc<Self> {
        let config = state.config().tailnet.clone();
        let manager = Arc::new(Self {
            config: config.clone(),
            status: RwLock::new(TailnetStatus {
                enabled: config.enabled,
                serve_port: config.serve_port,
                ..TailnetStatus::default()
            }),
            task: Mutex::new(None),
        });
        if config.enabled {
            manager.refresh_and_ensure_serve(&state).await;
            let weak_state: Weak<AppState> = Arc::downgrade(&state);
            let weak_manager: Weak<TailnetManager> = Arc::downgrade(&manager);
            let task = tokio::spawn(async move {
                loop {
                    tokio::time::sleep(REFRESH_INTERVAL).await;
                    let (Some(state), Some(manager)) =
                        (weak_state.upgrade(), weak_manager.upgrade())
                    else {
                        break;
                    };
                    manager.refresh_if_active(&state).await;
                }
            });
            *manager.task.lock().expect("tailnet task lock") = Some(task);
        }
        manager
    }

    pub fn status(&self) -> TailnetStatus {
        self.status.read().expect("tailnet status lock").clone()
    }

    pub(crate) fn verifies(&self, id: &str, url: &str) -> bool {
        let status = self.status.read().expect("tailnet status lock");
        status
            .node_for_url(url)
            .is_some_and(|node| node.node_id == id)
    }

    pub async fn refresh_if_active(&self, state: &AppState) {
        // A queued retry must not recreate the route after Disable or replacement.
        let _guard = state.tailnet_lock.lock().await;
        if state
            .tailnet
            .read()
            .expect("tailnet lock")
            .as_deref()
            .is_some_and(|active| std::ptr::eq(active, self))
        {
            self.refresh_and_ensure_serve(state).await;
        }
    }

    // An explicit status read must notice a changed route immediately, without
    // triggering automatic setup, writing peer routes, or probing the fleet.
    pub(crate) async fn inspect(&self, state: &AppState) -> TailnetStatus {
        let mut status = match detect_status(&self.config, state.config().server.port).await {
            Ok(status) => status,
            Err(error) => {
                let mut status = TailnetStatus {
                    enabled: self.config.enabled,
                    installed: !is_missing_binary(&error),
                    serve_port: self.config.serve_port,
                    ..TailnetStatus::default()
                };
                status.error = Some(tailnet_error_message(&error));
                status
            }
        };
        if status.error.is_some() && status.dns_name.is_empty() && self.config.enabled {
            preserve_transient_endpoints(&mut status, &self.status());
        }
        status.enabled = self.config.enabled;
        status.machine_id = state.config().machine_id.clone();
        status.serve_port = self.config.serve_port;
        if status.serve_url.is_empty() && !status.dns_name.is_empty() {
            status.serve_url = format_serve_url(&status.dns_name, self.config.serve_port);
        }
        mark_paired_peers(&mut status, &state.config().peers);
        if self.config.fleet {
            mark_fleet_peers(&mut status, &state.fleet_peers());
        }
        // Withdraw stale addresses before any further I/O (including discovery).
        *self.status.write().expect("tailnet status lock") = status.clone();
        state.withdraw_invalid_routes();
        state.withdraw_native_sessions(&status);
        status
    }

    pub(crate) async fn refresh(&self, state: &AppState) {
        if !state.config().tailnet.enabled {
            return;
        }
        let mut status = self.inspect(state).await;
        let config = state.config();
        let updates = route_updates(&config.peers, &status);
        if !updates.is_empty()
            && let Err(error) = state.update_config_if(
                |current| std::ptr::eq(current, config.as_ref()),
                |config| {
                    for update in updates {
                        if let Some(peer) = config
                            .peers
                            .iter_mut()
                            .find(|peer| peer.id == update.peer_id)
                        {
                            peer.url = Some(update.url);
                        }
                    }
                },
            )
        {
            tracing::warn!(%error, "could not persist refreshed Tailscale route URLs");
        }
        if status.running && config.tailnet.fleet {
            let mut before = state.fleet_peers();
            let fleet = crate::fleet::discover(state, &status).await;
            let _guard = state.pairing_lock.lock().expect("pairing operation");
            // An explicit pairing during the scan wins over the stale scan.
            if state.fleet_peers() == before
                && let Err(error) = crate::fleet::publish(state, fleet.clone())
            {
                tracing::warn!(%error, "fleet identity check failed");
                state
                    .fleet_verified
                    .store(false, std::sync::atomic::Ordering::Release);
                for old in &mut before {
                    old.changed |= fleet.iter().any(|p| p.changed && p.id() == old.id());
                }
                state.set_fleet_peers(before.into_iter().map(crate::fleet::pause).collect());
                status.error =
                    Some("Cannot verify local fleet bindings. Check fleet-bindings.json.".into());
            }
            mark_fleet_peers(&mut status, &state.fleet_peers());
            state.withdraw_native_sessions(&status);
            state.withdraw_invalid_routes();
        }
        *self.status.write().expect("tailnet status lock") = status.clone();
        state.set_tailnet_endpoints(
            (!status.dns_name.is_empty()).then_some(status.dns_name.as_str()),
            (!status.serve_url.is_empty()).then_some(status.serve_url.as_str()),
        );
    }

    /// Refresh status and retry the owned Serve entry when Tailscale was not
    /// ready at startup. Without this, a failed startup setup leaves the hub
    /// unreachable until the daemon restarts.
    async fn refresh_and_ensure_serve(&self, state: &AppState) {
        self.refresh(state).await;
        if !self.config.auto_serve {
            return;
        }
        let status = self.status();
        if status.running
            && status.error.is_none()
            && !status.serve_configured
            && let Err(error) = self.enable_serve(state).await
        {
            tracing::warn!(%error, "could not configure Tailscale Serve; will retry");
            self.set_error(error.to_string());
        }
    }

    async fn enable_serve(&self, state: &AppState) -> Result<()> {
        let port = self.config.serve_port;
        if port == 0 || port == 443 {
            bail!("choose a dedicated Tailscale Serve port other than 443");
        }
        let daemon_port = state.config().server.port;
        if check_serve(&self.status().dns_name, port, daemon_port).await? {
            self.refresh(state).await;
            return Ok(());
        }
        run_tailscale(&[
            "serve",
            "--bg",
            "--yes",
            &format!("--https={port}"),
            &format!("http://127.0.0.1:{daemon_port}"),
        ])
        .await?;
        self.refresh(state).await;
        Ok(())
    }

    pub async fn disable_serve(&self, state: &AppState) -> Result<()> {
        if !self.config.auto_serve {
            return Ok(());
        }
        let port = self.config.serve_port;
        if port == 0 || port == 443 {
            bail!("refusing to remove a Serve entry on the shared HTTPS port");
        }
        let daemon_port = state.config().server.port;
        let dns = probe().await.dns_name;
        let output = match run_tailscale(&["serve", "status", "--json"]).await {
            Ok(output) => output,
            Err(error) if is_missing_binary(&error) => return Ok(()),
            Err(error) => return Err(error),
        };
        if serve_route(&output, &dns, port, daemon_port)? != ServeRoute::Dedicated {
            return Ok(());
        }
        run_tailscale(&["serve", "--yes", &format!("--https={port}"), "off"]).await?;
        let output = run_tailscale(&["serve", "status", "--json"]).await?;
        if serve_route(&output, &dns, port, daemon_port)? != ServeRoute::Free {
            bail!("could not confirm removal of the Tailscale Serve route on port {port}");
        }
        Ok(())
    }

    fn set_error(&self, message: String) {
        let mut status = self.status.write().expect("tailnet status lock");
        status.error = Some(message);
    }
}

async fn detect_status(config: &TailnetConfig, daemon_port: u16) -> Result<TailnetStatus> {
    let output = run_tailscale(&["status", "--json"]).await?;
    let value: Value = serde_json::from_str(&output).context("Tailscale status was not JSON")?;
    let mut status = parse_status(&value, config);
    match check_serve(&status.dns_name, config.serve_port, daemon_port).await {
        Ok(configured) => status.serve_configured = configured,
        Err(error) => status.error = Some(error.to_string()),
    }
    Ok(status)
}

/// Whether a verified tailnet identity may open a privileged browser session.
///
/// Serve ACLs are the default. A nonempty allowlist restricts all verified
/// logins, including the hub owner. Display names are never identities.
pub fn browser_identity_allowed(config: &TailnetConfig, login: &str) -> bool {
    if !config.enabled || !config.browser_control || login.trim().is_empty() {
        return false;
    }
    let login = login.trim();
    config.browser_users.is_empty()
        || config
            .browser_users
            .iter()
            .any(|allowed| allowed.trim().eq_ignore_ascii_case(login))
}

/// Resolve a tailnet IP to its Tailscale node and user identity.
pub async fn whois(ip: &str) -> Result<TailnetIdentity> {
    let ip = ip.trim();
    if ip.is_empty() {
        bail!("an IP address is required");
    }
    let output = run_tailscale(&["whois", "--json", ip]).await?;
    let value: Value = serde_json::from_str(&output).context("Tailscale whois was not JSON")?;
    Ok(parse_whois(&value))
}

fn whois_scalar(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_string)
        .or_else(|| value.as_i64().map(|number| number.to_string()))
        .or_else(|| value.as_u64().map(|number| number.to_string()))
}

fn parse_whois(value: &Value) -> TailnetIdentity {
    let node = value.get("Node").cloned().unwrap_or(Value::Null);
    let profile = value.get("UserProfile").cloned().unwrap_or(Value::Null);
    let strings = |key: &str| {
        node.get(key)
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    TailnetIdentity {
        node_id: node
            .get("StableID")
            .and_then(whois_scalar)
            .or_else(|| node.get("ID").and_then(whois_scalar))
            .unwrap_or_default(),
        dns_name: node
            .get("Name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_string(),
        hostname: node
            .get("Hostinfo")
            .and_then(|hostinfo| hostinfo.get("Hostname"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        user_id: profile.get("ID").and_then(whois_scalar).unwrap_or_default(),
        login_name: profile
            .get("LoginName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        display_name: profile
            .get("DisplayName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        addresses: strings("Addresses"),
        tags: strings("Tags"),
        // Tailscale omits MachineAuthorized for ordinary authorized devices;
        // Headscale includes it and can report false for a pending node. A
        // node that whois can resolve is already in the netmap, so absence
        // means authorized.
        machine_authorized: node
            .get("MachineAuthorized")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ServeRoute {
    Free,
    Dedicated,
    Conflict,
}

pub(crate) async fn check_serve(dns: &str, port: u16, daemon_port: u16) -> Result<bool> {
    if dns.is_empty() {
        bail!("Tailscale has not reported this hub's DNS name");
    }
    let output = run_tailscale(&["serve", "status", "--json"]).await?;
    match serve_route(&output, dns, port, daemon_port)? {
        ServeRoute::Free => Ok(false),
        ServeRoute::Dedicated => Ok(true),
        ServeRoute::Conflict => bail!(
            "Tailscale Serve port {port} is shared or points elsewhere; choose a dedicated serve_port"
        ),
    }
}

// `serve ... off` acts on the entire port. Only the single HTTPS root proxy
// created by Orqella is eligible; even another path on that port is a conflict.
fn serve_route(output: &str, dns: &str, port: u16, daemon_port: u16) -> Result<ServeRoute> {
    let value: Value =
        serde_json::from_str(output).context("Tailscale Serve status was not JSON")?;
    if value.is_null() {
        return Ok(ServeRoute::Free);
    }
    let port = port.to_string();
    let matches = |key: &str| key.rsplit(':').next() == Some(port.as_str());
    let occupied = |config: &Value| -> Result<bool> {
        let config = config
            .as_object()
            .context("invalid Tailscale Serve status")?;
        let mut found = false;
        for section in ["TCP", "Web", "AllowFunnel"] {
            if let Some(entries) = config.get(section) {
                found |= entries
                    .as_object()
                    .context("invalid Tailscale Serve map")?
                    .keys()
                    .any(|key| matches(key));
            }
        }
        Ok(found)
    };
    if let Some(foreground) = value.get("Foreground") {
        for config in foreground
            .as_object()
            .context("invalid foreground Serve status")?
            .values()
        {
            if occupied(config)? {
                return Ok(ServeRoute::Conflict);
            }
        }
    }
    if !occupied(&value)? {
        return Ok(ServeRoute::Free);
    }
    let mut web = value["Web"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| matches(key));
    let Some((host, entry)) = web.next() else {
        return Ok(ServeRoute::Conflict);
    };
    let target = format!("http://127.0.0.1:{daemon_port}");
    let proxy = entry["Handlers"]["/"]["Proxy"].as_str().unwrap_or_default();
    let dedicated = !dns.is_empty()
        && web.next().is_none()
        && host.eq_ignore_ascii_case(&format!("{dns}:{port}"))
        && value["TCP"][&port] == serde_json::json!({"HTTPS":true})
        && !value["AllowFunnel"]
            .as_object()
            .is_some_and(|entries| entries.keys().any(|key| matches(key)))
        && proxy.strip_suffix('/').unwrap_or(proxy) == target
        && *entry == serde_json::json!({"Handlers":{"/":{"Proxy":proxy}}});
    Ok(if dedicated {
        ServeRoute::Dedicated
    } else {
        ServeRoute::Conflict
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RouteUpdate {
    peer_id: String,
    url: String,
}

impl TailnetStatus {
    // A display name (or a DNS name recycled by another device) is not an
    // identity. Both sides of the node-to-address mapping must be unique.
    pub(crate) fn verified_node(&self, id: &str) -> Option<&TailnetPeer> {
        if !self.running || id.trim().is_empty() || id == self.node_id {
            return None;
        }
        let mut matches = self.peers.iter().filter(|node| node.node_id == id);
        let node = matches.next()?;
        let dns = &node.dns_name;
        if matches.next().is_some()
            || dns.is_empty()
            || !dns
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            || self.dns_name.eq_ignore_ascii_case(dns)
            || self
                .peers
                .iter()
                .any(|other| other.node_id != id && other.dns_name.eq_ignore_ascii_case(dns))
        {
            return None;
        }
        Some(node)
    }

    pub(crate) fn node_for_url(&self, url: &str) -> Option<&TailnetPeer> {
        let url = url::Url::parse(url).ok()?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let host = url.host_str()?.trim_end_matches('.');
        let node = self
            .peers
            .iter()
            .find(|node| node.dns_name.eq_ignore_ascii_case(host))?;
        self.verified_node(&node.node_id)
    }
}

/// Update paired tailnet routes after a status refresh. The node id is the
/// stable key; a changed MagicDNS name is the reason to rewrite the URL.
fn route_updates(peers: &[PeerConfig], status: &TailnetStatus) -> Vec<RouteUpdate> {
    let mut updates = Vec::new();
    for peer in peers {
        if peer.transport != PeerTransport::Tailnet {
            continue;
        }
        let Some(url) = peer.url.as_deref() else {
            continue;
        };
        let Some(host) = url::Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
        else {
            continue;
        };
        let Some(node) = status.verified_node(&peer.tailnet_node_id) else {
            continue;
        };
        let mut updated_url = url.to_string();
        if !node.dns_name.is_empty()
            && !node.dns_name.eq_ignore_ascii_case(&host)
            && let Ok(mut parsed) = url::Url::parse(url)
            && parsed.set_host(Some(&node.dns_name)).is_ok()
        {
            updated_url = parsed.to_string().trim_end_matches('/').to_string();
        }
        if updated_url != url {
            updates.push(RouteUpdate {
                peer_id: peer.id.clone(),
                url: updated_url,
            });
        }
    }
    updates
}

fn mark_paired_peers(status: &mut TailnetStatus, peers: &[PeerConfig]) {
    for node in &mut status.peers {
        node.paired = peers.iter().any(|peer| {
            peer.transport == PeerTransport::Tailnet
                && !peer.tailnet_node_id.is_empty()
                && peer.tailnet_node_id == node.node_id
        });
    }
}

fn mark_fleet_peers(status: &mut TailnetStatus, fleet: &[crate::fleet::FleetPeer]) {
    let nodes = fleet
        .iter()
        .filter(|peer| !peer.reserved)
        .map(|peer| peer.node_id.as_str())
        .collect::<std::collections::HashSet<_>>();
    for node in &mut status.peers {
        node.fleet = nodes.contains(node.node_id.as_str());
    }
}

fn preserve_transient_endpoints(status: &mut TailnetStatus, previous: &TailnetStatus) {
    status.dns_name = previous.dns_name.clone();
    status.serve_url = previous.serve_url.clone();
}

fn parse_status(value: &Value, config: &TailnetConfig) -> TailnetStatus {
    let self_node = value.get("Self").cloned().unwrap_or(Value::Null);
    let version = value
        .get("Version")
        .and_then(Value::as_str)
        .or_else(|| value.get("ClientVersion").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let dns_name = self_node
        .get("DNSName")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_string();
    let hostname = self_node
        .get("HostName")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let node_id = self_node
        .get("ID")
        .and_then(whois_scalar)
        .unwrap_or_default();
    let ips = self_node
        .get("TailscaleIPs")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let magic_dns = value
        .get("CurrentTailnet")
        .and_then(|tailnet| tailnet.get("MagicDNSEnabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let https_enabled = value
        .get("CertDomains")
        .and_then(Value::as_array)
        .is_some_and(|domains| !domains.is_empty());
    let tailnet = value
        .get("CurrentTailnet")
        .and_then(|value| value.get("Name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    // `Self.UserID` indexes the top-level `User` map. Some Tailscale versions
    // also expose `Self.LoginName`; accept that as a fallback for Headscale
    // and older clients.
    let owner_profile = self_node
        .get("UserID")
        .and_then(whois_scalar)
        .and_then(|user_id| {
            value
                .get("User")
                .and_then(Value::as_object)
                .and_then(|users| users.get(&user_id))
        });
    let login_name = owner_profile
        .and_then(|profile| profile.get("LoginName"))
        .and_then(Value::as_str)
        .or_else(|| self_node.get("LoginName").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let display_name = owner_profile
        .and_then(|profile| profile.get("DisplayName"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let peers = value
        .get("Peer")
        .and_then(Value::as_object)
        .map(|peers| {
            peers
                .values()
                .map(|peer| TailnetPeer {
                    node_id: peer.get("ID").and_then(whois_scalar).unwrap_or_default(),
                    hostname: peer
                        .get("HostName")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    dns_name: peer
                        .get("DNSName")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim_end_matches('.')
                        .to_string(),
                    online: peer.get("Online").and_then(Value::as_bool).unwrap_or(false),
                    hybrid_handshake: match peer["Protocol"].as_str() {
                        Some("wg-v1-ts-pqh-v1") => Some(true),
                        Some("wg-v1") => Some(false),
                        _ => None,
                    },
                    os: peer
                        .get("OS")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    tags: peer
                        .get("Tags")
                        .and_then(Value::as_array)
                        .map(|tags| {
                            tags.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    paired: false,
                    fleet: false,
                })
                .collect()
        })
        .unwrap_or_default();
    let running = value
        .get("BackendState")
        .and_then(Value::as_str)
        .is_some_and(|state| state == "Running");
    TailnetStatus {
        enabled: config.enabled,
        installed: true,
        running,
        version,
        machine_id: String::new(),
        tailnet,
        node_id,
        login_name,
        display_name,
        hostname,
        dns_name: dns_name.clone(),
        ips,
        magic_dns,
        https_enabled,
        serve_configured: false,
        serve_url: if dns_name.is_empty() {
            String::new()
        } else {
            format_serve_url(&dns_name, config.serve_port)
        },
        serve_port: config.serve_port,
        peers,
        error: None,
    }
}

fn format_serve_url(dns_name: &str, port: u16) -> String {
    if port == 443 {
        format!("https://{dns_name}")
    } else {
        format!("https://{dns_name}:{port}")
    }
}

fn is_missing_binary(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    })
}

fn tailnet_error_message(error: &anyhow::Error) -> String {
    if is_missing_binary(error) {
        "Tailscale is not installed. Install it, sign in, then enable Direct.".into()
    } else {
        format!("{error:#}")
    }
}

fn tailscale_binary() -> String {
    std::env::var("ORQELLA_TAILSCALE_BIN").unwrap_or_else(|_| "tailscale".into())
}

async fn run_tailscale(args: &[&str]) -> Result<String> {
    run_tailscale_command(&tailscale_binary(), args).await
}

async fn run_tailscale_command(binary: &str, args: &[&str]) -> Result<String> {
    let mut command = Command::new(binary);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // The macOS Tailscale.app binary falls back to launching its GUI and
    // prints a human-readable error instead of CLI output when TERM is
    // unset (for example under a LaunchAgent). A terminal type keeps it in
    // CLI mode; Linux ignores this.
    if std::env::var_os("TERM").is_none() {
        command.env("TERM", "xterm");
    }
    let output = tokio::time::timeout(COMMAND_TIMEOUT, command.output())
        .await
        .context("Tailscale command timed out")??;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        bail!(
            "tailscale {} failed: {}{}",
            args.join(" "),
            stderr.trim(),
            if stderr.trim().is_empty() {
                stdout.trim().to_string()
            } else {
                String::new()
            }
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Check whether Tailscale is installed, running, and signed in. This only
/// runs `tailscale status --json`; it does not need an Orqella daemon.
pub async fn probe() -> TailscaleProbe {
    probe_binary(&tailscale_binary()).await
}

async fn probe_binary(binary: &str) -> TailscaleProbe {
    let output = match run_tailscale_command(binary, &["status", "--json"]).await {
        Ok(output) => output,
        Err(error) if is_missing_binary(&error) => {
            return TailscaleProbe {
                error: Some("Tailscale is not installed".into()),
                ..TailscaleProbe::default()
            };
        }
        Err(error) => {
            return TailscaleProbe {
                installed: true,
                error: Some(tailnet_error_message(&error)),
                ..TailscaleProbe::default()
            };
        }
    };
    let value: Value = match serde_json::from_str(&output) {
        Ok(value) => value,
        Err(error) => {
            return TailscaleProbe {
                installed: true,
                error: Some(format!("Tailscale returned invalid status: {error}")),
                ..TailscaleProbe::default()
            };
        }
    };
    let status = parse_status(&value, &TailnetConfig::default());
    TailscaleProbe {
        installed: true,
        running: status.running,
        version: status.version,
        login_name: status.login_name,
        tailnet: status.tailnet,
        dns_name: status.dns_name,
        https_enabled: status.https_enabled,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> TailnetConfig {
        TailnetConfig {
            enabled: true,
            serve_port: 9443,
            auto_serve: true,
            browser_control: true,
            browser_users: Vec::new(),
            home_apps: Vec::new(),
            fleet: true,
        }
    }

    fn route(id: &str, url: &str, node_id: &str) -> PeerConfig {
        PeerConfig {
            id: id.into(),
            machine_id: "machine-serv".into(),
            name: "eoluSERV".into(),
            transport: PeerTransport::Tailnet,
            url: Some(url.into()),
            token: "paired".into(),
            priority: 10,
            tailnet_node_id: node_id.into(),
        }
    }

    #[test]
    fn parses_self_peers_and_https_state() {
        let value = json!({
            "Version": "1.104.2",
            "BackendState": "Running",
            "CurrentTailnet": {"Name": "tailnet-name.ts.net", "MagicDNSEnabled": true},
            "Self": {
                "ID": "n123",
                "UserID": 7,
                "HostName": "eoluDESK",
                "DNSName": "desk.tailnet-name.ts.net.",
                "TailscaleIPs": ["100.80.80.91"]
            },
            "User": {
                "7": {
                    "ID": 7,
                    "LoginName": "owner@example.com",
                    "DisplayName": "Hub Owner"
                }
            },
            "CertDomains": ["desk.tailnet-name.ts.net"],
            "Peer": {
                "key": {
                    "ID": "n456",
                    "HostName": "eoluSERV",
                    "DNSName": "server.tailnet-name.ts.net.",
                    "Online": true,
                    "OS": "linux",
                    "Tags": ["tag:hub"]
                }
            }
        });
        let status = parse_status(&value, &config());
        assert!(status.running);
        assert!(status.magic_dns);
        assert!(status.https_enabled);
        assert_eq!(status.version, "1.104.2");
        assert_eq!(status.login_name, "owner@example.com");
        assert_eq!(status.display_name, "Hub Owner");
        assert_eq!(status.dns_name, "desk.tailnet-name.ts.net");
        assert_eq!(status.serve_url, "https://desk.tailnet-name.ts.net:9443");
        assert_eq!(status.peers.len(), 1);
        assert_eq!(status.peers[0].dns_name, "server.tailnet-name.ts.net");
        assert!(status.peers[0].online);
        assert!(!status.peers[0].paired);
        assert_eq!(status.peers[0].hybrid_handshake, None);
        let mut value = value;
        for (protocol, expected) in [
            ("wg-v1", Some(false)),
            ("wg-v1-ts-pqh-v1", Some(true)),
            ("unknown", None),
        ] {
            value["Peer"]["key"]["Protocol"] = json!(protocol);
            assert_eq!(
                parse_status(&value, &config()).peers[0].hybrid_handshake,
                expected
            );
        }
    }

    #[test]
    fn parses_numeric_status_node_ids() {
        let value = json!({
            "BackendState": "Running",
            "Self": {"ID": 7, "DNSName": "hub.tailnet-name.ts.net.", "TailscaleIPs": ["100.64.0.1"]},
            "Peer": {"peer-8": {"ID": 8, "HostName": "peer", "DNSName": "peer.tailnet-name.ts.net.", "Online": true}}
        });
        let status = parse_status(&value, &config());
        assert_eq!(status.node_id, "7");
        assert_eq!(status.peers[0].node_id, "8");
    }

    #[test]
    fn transient_status_errors_preserve_serve_endpoints() {
        let previous = TailnetStatus {
            dns_name: "hub.tailnet-name.ts.net".into(),
            serve_url: "https://hub.tailnet-name.ts.net:9443".into(),
            serve_configured: true,
            ..TailnetStatus::default()
        };
        let mut status = TailnetStatus {
            error: Some("tailscale status timed out".into()),
            ..TailnetStatus::default()
        };
        preserve_transient_endpoints(&mut status, &previous);
        assert_eq!(status.dns_name, previous.dns_name);
        assert_eq!(status.serve_url, previous.serve_url);
        assert!(!status.serve_configured);
    }

    #[test]
    fn formats_default_https_port_without_a_port_suffix() {
        assert_eq!(
            format_serve_url("hub.tailnet-name.ts.net", 9443),
            "https://hub.tailnet-name.ts.net:9443"
        );
        assert_eq!(
            format_serve_url("hub.tailnet-name.ts.net", 443),
            "https://hub.tailnet-name.ts.net"
        );
    }

    #[test]
    fn stopped_tailnet_is_not_running() {
        let value = json!({
            "BackendState": "Stopped",
            "Self": {"ID": "n123", "DNSName": "", "TailscaleIPs": []}
        });
        let status = parse_status(&value, &config());
        assert!(!status.running);
        assert!(status.serve_url.is_empty());
    }

    #[test]
    fn distinguishes_empty_serve_state_from_unreadable_or_occupied_ports() {
        let route = |output| serve_route(output, "desk.example", 9443, 9477);
        for empty in ["null", "{}", r#"{"TCP":{"443":{"HTTPS":true}}}"#] {
            assert_eq!(route(empty).unwrap(), ServeRoute::Free);
        }
        for invalid in ["not json", "[]", r#"{"Web":[]}"#, r#"{"TCP":false}"#] {
            assert!(route(invalid).is_err());
        }
        for used in [
            r#"{"TCP":{"9443":{"HTTPS":true}}}"#,
            r#"{"Web":{"desk.example:9443":{"Handlers":{}}}}"#,
            r#"{"Foreground":{"session":{"TCP":{"9443":{"HTTPS":true}}}}}"#,
        ] {
            assert_eq!(route(used).unwrap(), ServeRoute::Conflict);
        }
    }

    #[test]
    fn serve_requires_an_exclusive_https_root_proxy_to_this_daemon() {
        let route = |v: &Value| serve_route(&v.to_string(), "desk.example", 9443, 9477).unwrap();
        let ours = json!({
            "TCP":{"9443":{"HTTPS":true}, "443":{"HTTPS":true}},
            "Web":{
                "desk.example:9443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:9477"}}},
                "desk.example:443":{"Handlers":{"/":{"Text":"other"}}}
            }
        });
        assert_eq!(route(&ours), ServeRoute::Dedicated);
        let mut slash = ours.clone();
        slash["Web"]["desk.example:9443"]["Handlers"]["/"]["Proxy"] =
            json!("http://127.0.0.1:9477/");
        assert_eq!(route(&slash), ServeRoute::Dedicated);
        for replacement in [
            json!({"Proxy":"http://127.0.0.1:94770"}),
            json!({"Proxy":"http://127.0.0.1:9477/app"}),
            json!({"Text":"http://127.0.0.1:9477"}),
            json!({"Proxy":"http://127.0.0.1:9477","Path":"/tmp"}),
        ] {
            let mut other = ours.clone();
            other["Web"]["desk.example:9443"]["Handlers"]["/"] = replacement;
            assert_eq!(route(&other), ServeRoute::Conflict);
        }
        for (key, value) in [
            ("TCP", json!({"9443":{"HTTP":true}})),
            (
                "Web",
                json!({"other.example:9443":ours["Web"]["desk.example:9443"]}),
            ),
            ("AllowFunnel", json!({"desk.example:9443":true})),
        ] {
            let mut other = ours.clone();
            other[key] = value;
            assert_eq!(route(&other), ServeRoute::Conflict);
        }
        let mut shared = ours.clone();
        shared["Web"]["other.example:9443"] = json!({"Handlers":{}});
        assert_eq!(route(&shared), ServeRoute::Conflict);
        let mut shared = ours;
        shared["Web"]["desk.example:9443"]["Handlers"]["/docs"] = json!({"Text":"docs"});
        assert_eq!(route(&shared), ServeRoute::Conflict);
    }

    #[test]
    fn refreshes_dns_names_by_node_id_and_preserves_the_port() {
        let peers = vec![route(
            "pair-machine-serv",
            "https://old-name.tailnet-name.ts.net:9443",
            "n456",
        )];
        let status = TailnetStatus {
            running: true,
            peers: vec![TailnetPeer {
                node_id: "n456".into(),
                hostname: "eoluSERV".into(),
                dns_name: "server.tailnet-name.ts.net".into(),
                online: true,
                os: "linux".into(),
                tags: Vec::new(),
                hybrid_handshake: None,
                paired: false,
                fleet: false,
            }],
            ..TailnetStatus::default()
        };
        let updates = route_updates(&peers, &status);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].url, "https://server.tailnet-name.ts.net:9443");

        let current = vec![route(
            "pair-machine-serv",
            "https://server.tailnet-name.ts.net:9443",
            "n456",
        )];
        assert!(route_updates(&current, &status).is_empty());
    }

    #[test]
    fn unbound_and_reassigned_routes_never_follow_a_matching_name() {
        let peers = vec![route(
            "pair-machine-serv",
            "https://server.tailnet-name.ts.net:9443",
            "",
        )];
        let mut status = TailnetStatus {
            running: true,
            peers: vec![TailnetPeer {
                node_id: "n456".into(),
                hostname: "eoluSERV".into(),
                dns_name: "server.tailnet-name.ts.net".into(),
                online: true,
                os: "linux".into(),
                tags: Vec::new(),
                hybrid_handshake: None,
                paired: false,
                fleet: false,
            }],
            ..TailnetStatus::default()
        };
        assert!(route_updates(&peers, &status).is_empty());
        let old = route("pair-machine-serv", "https://eoluSERV:9443", "gone");
        assert!(route_updates(std::slice::from_ref(&old), &status).is_empty());
        mark_paired_peers(&mut status, &[old, peers[0].clone()]);
        assert!(!status.peers[0].paired);
        let url = peers[0].url.as_deref().unwrap();
        assert_eq!(status.node_for_url(url).unwrap().node_id, "n456");
        status.peers.push(status.peers[0].clone());
        assert!(status.node_for_url(url).is_none());
        status.peers[1].node_id = "another".into();
        assert!(status.node_for_url(url).is_none());
    }

    #[test]
    fn marks_only_paired_tailnet_peers() {
        let mut status = TailnetStatus {
            peers: vec![
                TailnetPeer {
                    node_id: "n456".into(),
                    hostname: "eoluSERV".into(),
                    dns_name: "server.tailnet-name.ts.net".into(),
                    online: true,
                    os: "linux".into(),
                    tags: Vec::new(),
                    hybrid_handshake: None,
                    paired: false,
                    fleet: false,
                },
                TailnetPeer {
                    node_id: "n789".into(),
                    hostname: "other".into(),
                    dns_name: "other.tailnet-name.ts.net".into(),
                    online: true,
                    os: "linux".into(),
                    tags: Vec::new(),
                    hybrid_handshake: None,
                    paired: false,
                    fleet: false,
                },
            ],
            ..TailnetStatus::default()
        };
        mark_paired_peers(
            &mut status,
            &[route(
                "pair-machine-serv",
                "https://server.tailnet-name.ts.net:9443",
                "n456",
            )],
        );
        assert!(status.peers[0].paired);
        assert!(!status.peers[1].paired);
    }

    #[test]
    fn marks_discovered_fleet_peers() {
        let mut status = TailnetStatus {
            peers: vec![
                TailnetPeer {
                    node_id: "n456".into(),
                    hostname: "eoluSERV".into(),
                    dns_name: "server.tailnet-name.ts.net".into(),
                    online: true,
                    os: "linux".into(),
                    tags: Vec::new(),
                    hybrid_handshake: None,
                    paired: false,
                    fleet: false,
                },
                TailnetPeer {
                    node_id: "n789".into(),
                    hostname: "other".into(),
                    dns_name: "other.tailnet-name.ts.net".into(),
                    online: true,
                    os: "linux".into(),
                    tags: Vec::new(),
                    hybrid_handshake: None,
                    paired: false,
                    fleet: false,
                },
            ],
            ..TailnetStatus::default()
        };
        mark_fleet_peers(
            &mut status,
            &[crate::fleet::FleetPeer {
                reserved: false,
                changed: false,
                node_id: "n456".into(),
                machine_id: "machine-serv".into(),
                name: "eoluSERV".into(),
                dns_name: "server.tailnet-name.ts.net".into(),
                url: "https://server.tailnet-name.ts.net:9443".into(),
                online: true,
                version: "0.13.0".into(),
                latency_ms: 2,
                checked_at: "2026-12-06T00:00:00Z".into(),
                error: None,
            }],
        );
        assert!(status.peers[0].fleet);
        assert!(!status.peers[1].fleet);
    }

    #[test]
    fn missing_tailscale_binary_is_reported_as_not_installed() {
        let error = anyhow::Error::from(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "tailscale missing",
        ));
        assert!(is_missing_binary(&error));
        assert!(tailnet_error_message(&error).contains("not installed"));
    }

    #[test]
    fn browser_control_defaults_to_acl_and_honors_the_allowlist() {
        let mut config = config();
        assert!(browser_identity_allowed(&config, "other@example.com"));
        assert!(!browser_identity_allowed(&config, " "));
        config.browser_users = vec!["user@example.com".into()];
        assert!(browser_identity_allowed(&config, "USER@example.com"));
        assert!(!browser_identity_allowed(&config, "owner@example.com"));
        config.browser_control = false;
        assert!(!browser_identity_allowed(&config, "user@example.com"));
        config.browser_control = true;
        config.browser_users = vec!["Browser User".into()];
        assert!(!browser_identity_allowed(&config, "other@example.com"));
        config.enabled = false;
        config.browser_users.clear();
        assert!(!browser_identity_allowed(&config, "user@example.com"));
    }

    #[test]
    fn parses_real_headscale_browser_whois_fixture() {
        let value: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/headscale-browser-whois.json"
        ))
        .expect("fixture JSON");
        let identity = parse_whois(&value);
        assert_eq!(identity.node_id, "17");
        assert_eq!(identity.hostname, "orqella-gateway-rhxvhe");
        assert_eq!(identity.dns_name, "orqella-gateway-rhxvhe.example.com");
        assert_eq!(identity.login_name, "test");
        assert_eq!(identity.display_name, "test");
        assert_eq!(identity.user_id, "1");
        assert_eq!(
            identity.addresses,
            vec!["100.64.0.18/32", "fd7a:115c:a1e0::12/128"]
        );
        assert!(identity.machine_authorized);
    }

    #[test]
    fn parses_numeric_whois_node_id() {
        let value = json!({
            "Node": {
                "ID": 42,
                "Name": "browser.example.ts.net.",
                "Hostinfo": {"Hostname": "browser"},
                "Addresses": ["100.64.0.9/32"],
                "MachineAuthorized": true
            },
            "UserProfile": {"ID": 7, "LoginName": "user@example.com"}
        });
        let identity = parse_whois(&value);
        assert_eq!(identity.node_id, "42");
        assert_eq!(identity.user_id, "7");
    }

    #[test]
    fn parses_tailscale_whois_identity() {
        let value = json!({
            "Node": {
                "StableID": "nBFieCNxq211CNTRL",
                "Name": "desk.tailnet-name.ts.net.",
                "Hostinfo": {"Hostname": "eoluDESK"},
                "Addresses": ["100.80.80.91/32"],
                "Tags": ["tag:orqella"]
            },
            "UserProfile": {
                "ID": 2018412012356127_i64,
                "LoginName": "gsoneill1003@gmail.com",
                "DisplayName": "Griffin O'Neill"
            }
        });
        let identity = parse_whois(&value);
        assert_eq!(identity.node_id, "nBFieCNxq211CNTRL");
        assert_eq!(identity.dns_name, "desk.tailnet-name.ts.net");
        assert_eq!(identity.hostname, "eoluDESK");
        assert_eq!(identity.login_name, "gsoneill1003@gmail.com");
        assert_eq!(identity.display_name, "Griffin O'Neill");
        assert_eq!(identity.addresses, vec!["100.80.80.91/32"]);
        assert_eq!(identity.tags, vec!["tag:orqella"]);
        assert!(identity.machine_authorized);
    }

    #[test]
    fn explicit_unauthorized_whois_is_rejected() {
        let value = json!({
            "Node": {
                "StableID": "nPending",
                "Name": "pending.example.ts.net.",
                "MachineAuthorized": false
            },
            "UserProfile": {"ID": 7, "LoginName": "user@example.com"}
        });
        assert!(!parse_whois(&value).machine_authorized);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_reports_a_connected_tailscale_node() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("tailscale");
        std::fs::write(
            &binary,
            r#"#!/bin/sh
cat <<'JSON'
{"BackendState":"Running","Version":"1.80.0","Self":{"DNSName":"hub.tailnet-name.ts.net.","HostName":"hub","ID":"n1","UserID":1},"User":{"1":{"LoginName":"user@example.com","DisplayName":"User"}},"CurrentTailnet":{"Name":"tailnet-name.ts.net","MagicDNSEnabled":true},"CertDomains":["hub.tailnet-name.ts.net"]}
JSON
"#,
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

        let probe = probe_binary(binary.to_str().unwrap()).await;
        assert!(probe.installed);
        assert!(probe.running);
        assert_eq!(probe.version, "1.80.0");
        assert_eq!(probe.login_name, "user@example.com");
        assert_eq!(probe.tailnet, "tailnet-name.ts.net");
        assert_eq!(probe.dns_name, "hub.tailnet-name.ts.net");
        assert!(probe.https_enabled);
        assert!(probe.error.is_none());
    }

    #[tokio::test]
    async fn probe_marks_a_missing_binary_as_not_installed() {
        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("missing-tailscale");
        let probe = probe_binary(binary.to_str().unwrap()).await;
        assert!(!probe.installed);
        assert!(!probe.running);
        assert!(probe.error.unwrap_or_default().contains("not installed"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_keeps_installed_when_the_service_is_not_connected() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("tailscale");
        std::fs::write(
            &binary,
            "#!/bin/sh\necho 'failed to connect to local tailscaled' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

        let probe = probe_binary(binary.to_str().unwrap()).await;
        assert!(probe.installed);
        assert!(!probe.running);
        assert!(
            probe
                .error
                .unwrap_or_default()
                .contains("failed to connect")
        );
    }
}
