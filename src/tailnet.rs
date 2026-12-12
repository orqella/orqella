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
    /// user owner. The owner is allowed to control the hub without being
    /// listed in `browser_users`.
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
                    manager.refresh_and_ensure_serve(&state).await;
                }
            });
            *manager.task.lock().expect("tailnet task lock") = Some(task);
        }
        manager
    }

    pub fn status(&self) -> TailnetStatus {
        self.status.read().expect("tailnet status lock").clone()
    }

    /// Keep the `fleet` marker on tailnet peers in sync with an out-of-band
    /// discovery refresh.
    pub fn set_fleet_status(&self, fleet: &[crate::fleet::FleetPeer]) {
        let mut status = self.status.write().expect("tailnet status lock");
        mark_fleet_peers(&mut status, fleet);
    }

    pub async fn refresh(&self, state: &AppState) {
        if !state.config().tailnet.enabled {
            return;
        }
        let previous = self.status.read().expect("tailnet status lock").clone();
        let mut status = match detect_status(&self.config).await {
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
        if status.error.is_some() && self.config.enabled {
            preserve_transient_endpoints(&mut status, &previous);
        }
        status.enabled = self.config.enabled;
        status.machine_id = state.config().machine_id.clone();
        status.serve_port = self.config.serve_port;
        if status.serve_url.is_empty() && !status.dns_name.is_empty() {
            status.serve_url = format_serve_url(&status.dns_name, self.config.serve_port);
        }
        mark_paired_peers(&mut status, &state.config().peers);
        let updates = route_updates(&state.config().peers, &status);
        if !updates.is_empty()
            && let Err(error) = state.update_config(|config| {
                for update in &updates {
                    if let Some(peer) = config
                        .peers
                        .iter_mut()
                        .find(|peer| peer.id == update.peer_id)
                    {
                        peer.url = Some(update.url.clone());
                        if !update.node_id.is_empty() {
                            peer.tailnet_node_id = update.node_id.clone();
                        }
                    }
                }
            })
        {
            tracing::warn!(%error, "could not persist refreshed Tailscale route URLs");
        }
        if status.running {
            let fleet = crate::fleet::discover(state, &status).await;
            mark_fleet_peers(&mut status, &fleet);
            state.set_fleet_peers(fleet);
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
    pub async fn refresh_and_ensure_serve(&self, state: &AppState) {
        self.refresh(state).await;
        if !self.config.auto_serve {
            return;
        }
        let status = self.status();
        if status.running
            && !status.serve_configured
            && let Err(error) = self.enable_serve(state).await
        {
            tracing::warn!(%error, "could not configure Tailscale Serve; will retry");
            self.set_error(error.to_string());
        }
    }

    pub async fn enable_serve(&self, state: &AppState) -> Result<()> {
        let port = self.config.serve_port;
        if port == 0 || port == 443 {
            bail!("choose a dedicated Tailscale Serve port other than 443");
        }
        let daemon_port = state.config().server.port;
        let output = run_tailscale(&["serve", "status", "--json"]).await?;
        serde_json::from_str::<Value>(&output).context("Tailscale Serve status was not JSON")?;
        if serve_port_configured(&output, port) && !serve_port_owned_by(&output, port, daemon_port)
        {
            bail!(
                "Tailscale Serve port {port} is already used by another service; choose a different serve_port"
            );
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
        let port = self.config.serve_port;
        if port == 0 || port == 443 {
            bail!("refusing to remove a Serve entry on the shared HTTPS port");
        }
        let daemon_port = state.config().server.port;
        let output = match run_tailscale(&["serve", "status", "--json"]).await {
            Ok(output) => output,
            Err(error) if is_missing_binary(&error) => return Ok(()),
            Err(error) => return Err(error),
        };
        serde_json::from_str::<Value>(&output).context("Tailscale Serve status was not JSON")?;
        if !serve_port_configured(&output, port) {
            return Ok(());
        }
        if !serve_port_owned_by(&output, port, daemon_port) {
            tracing::warn!(port, "leaving another app's Tailscale Serve entry in place");
            return Ok(());
        }
        run_tailscale(&["serve", "--yes", &format!("--https={port}"), "off"]).await?;
        self.refresh(state).await;
        Ok(())
    }

    fn set_error(&self, message: String) {
        let mut status = self.status.write().expect("tailnet status lock");
        status.error = Some(message);
    }
}

pub async fn detect_status(config: &TailnetConfig) -> Result<TailnetStatus> {
    let output = run_tailscale(&["status", "--json"]).await?;
    let value: Value = serde_json::from_str(&output).context("Tailscale status was not JSON")?;
    let mut status = parse_status(&value, config);
    status.serve_configured = match run_tailscale(&["serve", "status", "--json"]).await {
        Ok(output) => serve_port_configured(&output, config.serve_port),
        Err(_) => false,
    };
    Ok(status)
}

/// Whether a verified tailnet identity may open a privileged browser session.
///
/// The hub owner is always allowed when `browser_control` is on. Other
/// tailnet users must be named in `browser_users`; an empty list on a shared
/// tailnet must not grant every member. Display names are never
/// authorization identities.
pub fn browser_identity_allowed(config: &TailnetConfig, login: &str, owner_login: &str) -> bool {
    if !config.browser_control || login.trim().is_empty() {
        return false;
    }
    let login = login.trim();
    let owner_login = owner_login.trim();
    if !owner_login.is_empty() && login.eq_ignore_ascii_case(owner_login) {
        return true;
    }
    config.browser_users.iter().any(|allowed| {
        let allowed = allowed.trim();
        !allowed.is_empty() && allowed.eq_ignore_ascii_case(login)
    })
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

fn serve_port_configured(output: &str, port: u16) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(output) else {
        return false;
    };
    let port = port.to_string();
    ["TCP", "Web"].iter().any(|section| {
        value
            .get(*section)
            .and_then(Value::as_object)
            .is_some_and(|entries| {
                entries.keys().any(|key| {
                    key == &port || key.rsplit_once(':').is_some_and(|(_, tail)| tail == port)
                })
            })
    })
}

fn serve_port_owned_by(output: &str, port: u16, daemon_port: u16) -> bool {
    if !serve_port_configured(output, port) {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(output) else {
        return false;
    };
    let Some(web) = value.get("Web").and_then(Value::as_object) else {
        return false;
    };
    let port = port.to_string();
    web.iter().any(|(key, entry)| {
        let matches_port =
            key == &port || key.rsplit_once(':').is_some_and(|(_, tail)| tail == port);
        matches_port && json_contains_string(entry, &format!("127.0.0.1:{daemon_port}"))
    })
}

fn json_contains_string(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(text) => text.contains(needle),
        Value::Array(values) => values
            .iter()
            .any(|value| json_contains_string(value, needle)),
        Value::Object(values) => values
            .values()
            .any(|value| json_contains_string(value, needle)),
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RouteUpdate {
    peer_id: String,
    url: String,
    node_id: String,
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
        let node = status
            .peers
            .iter()
            .find(|node| !peer.tailnet_node_id.is_empty() && node.node_id == peer.tailnet_node_id)
            .or_else(|| {
                status.peers.iter().find(|node| {
                    node.dns_name.eq_ignore_ascii_case(&host)
                        || node.hostname.eq_ignore_ascii_case(&host)
                })
            });
        let Some(node) = node else {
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
        let node_id = if peer.tailnet_node_id.is_empty() {
            node.node_id.clone()
        } else {
            peer.tailnet_node_id.clone()
        };
        if updated_url != url || node_id != peer.tailnet_node_id {
            updates.push(RouteUpdate {
                peer_id: peer.id.clone(),
                url: updated_url,
                node_id,
            });
        }
    }
    updates
}

fn mark_paired_peers(status: &mut TailnetStatus, peers: &[PeerConfig]) {
    for node in &mut status.peers {
        node.paired = peers.iter().any(|peer| {
            !peer.tailnet_node_id.is_empty() && peer.tailnet_node_id == node.node_id
                || peer.url.as_deref().is_some_and(|url| {
                    url::Url::parse(url)
                        .ok()
                        .and_then(|url| url.host_str().map(str::to_string))
                        .is_some_and(|host| {
                            host.eq_ignore_ascii_case(&node.dns_name)
                                || host.eq_ignore_ascii_case(&node.hostname)
                        })
                })
        });
    }
}

fn mark_fleet_peers(status: &mut TailnetStatus, fleet: &[crate::fleet::FleetPeer]) {
    let nodes = fleet
        .iter()
        .map(|peer| peer.node_id.as_str())
        .collect::<std::collections::HashSet<_>>();
    for node in &mut status.peers {
        node.fleet = nodes.contains(node.node_id.as_str());
    }
}

fn preserve_transient_endpoints(status: &mut TailnetStatus, previous: &TailnetStatus) {
    status.dns_name = previous.dns_name.clone();
    status.serve_url = previous.serve_url.clone();
    status.serve_configured = previous.serve_configured;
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
        assert!(status.serve_configured);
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
    fn detects_the_orqella_serve_port_without_touching_other_entries() {
        assert!(serve_port_configured(
            r#"{"TCP":{"9443":{"HTTPS":true}}}"#,
            9443
        ));
        assert!(serve_port_configured(
            r#"{"Web":{"desk.tailnet-name.ts.net:9443":{"Handlers":{}}}}"#,
            9443
        ));
        assert!(!serve_port_configured(
            r#"{"TCP":{"443":{"HTTPS":true}}}"#,
            9443
        ));
        assert!(!serve_port_configured("{}", 9443));
        assert!(!serve_port_configured("not json", 9443));
    }

    #[test]
    fn detects_another_app_on_the_orqella_serve_port() {
        let ours = r#"{"TCP":{"9443":{"HTTPS":true}},"Web":{"desk.tailnet-name.ts.net:9443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:9477"}}}}}"#;
        assert!(serve_port_owned_by(ours, 9443, 9477));
        let other = r#"{"TCP":{"9443":{"HTTPS":true}},"Web":{"desk.tailnet-name.ts.net:9443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8080"}}}}}"#;
        assert!(!serve_port_owned_by(other, 9443, 9477));
        let cross_port = r#"{"Web":{"host:9443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8080"}}},"host:8443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:9477"}}}}}"#;
        assert!(!serve_port_owned_by(cross_port, 9443, 9477));
        assert!(!serve_port_owned_by("{}", 9443, 9477));
    }

    #[test]
    fn refreshes_dns_names_by_node_id_and_preserves_the_port() {
        let peers = vec![route(
            "pair-machine-serv",
            "https://old-name.tailnet-name.ts.net:9443",
            "n456",
        )];
        let status = TailnetStatus {
            peers: vec![TailnetPeer {
                node_id: "n456".into(),
                hostname: "eoluSERV".into(),
                dns_name: "server.tailnet-name.ts.net".into(),
                online: true,
                os: "linux".into(),
                tags: Vec::new(),
                paired: false,
                fleet: false,
            }],
            ..TailnetStatus::default()
        };
        let updates = route_updates(&peers, &status);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].url, "https://server.tailnet-name.ts.net:9443");
        assert_eq!(updates[0].node_id, "n456");

        let current = vec![route(
            "pair-machine-serv",
            "https://server.tailnet-name.ts.net:9443",
            "n456",
        )];
        assert!(route_updates(&current, &status).is_empty());
    }

    #[test]
    fn discovers_the_node_id_from_a_matching_dns_name() {
        let peers = vec![route(
            "pair-machine-serv",
            "https://server.tailnet-name.ts.net:9443",
            "",
        )];
        let status = TailnetStatus {
            peers: vec![TailnetPeer {
                node_id: "n456".into(),
                hostname: "eoluSERV".into(),
                dns_name: "server.tailnet-name.ts.net".into(),
                online: true,
                os: "linux".into(),
                tags: Vec::new(),
                paired: false,
                fleet: false,
            }],
            ..TailnetStatus::default()
        };
        let updates = route_updates(&peers, &status);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].node_id, "n456");
        assert_eq!(updates[0].url, "https://server.tailnet-name.ts.net:9443");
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
                    paired: false,
                    fleet: false,
                },
            ],
            ..TailnetStatus::default()
        };
        mark_fleet_peers(
            &mut status,
            &[crate::fleet::FleetPeer {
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
    fn browser_control_allows_the_owner_and_honors_the_allowlist() {
        let mut config = config();
        config.browser_control = false;
        assert!(!browser_identity_allowed(
            &config,
            "owner@example.com",
            "owner@example.com"
        ));
        config.browser_control = true;

        // The hub owner does not need to list their own login.
        assert!(browser_identity_allowed(
            &config,
            "OWNER@example.com",
            "owner@example.com"
        ));
        assert!(browser_identity_allowed(
            &config,
            "owner@example.com",
            "owner@example.com"
        ));
        assert!(!browser_identity_allowed(
            &config,
            "other@example.com",
            "owner@example.com"
        ));
        assert!(!browser_identity_allowed(&config, "", "owner@example.com"));

        // Tagged hubs have no owner; only the explicit allowlist applies.
        config.browser_users = vec!["user@example.com".into()];
        assert!(browser_identity_allowed(&config, "USER@example.com", ""));
        assert!(!browser_identity_allowed(&config, "other@example.com", ""));
        config.browser_users = vec!["Browser User".into()];
        assert!(!browser_identity_allowed(&config, "other@example.com", ""));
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
