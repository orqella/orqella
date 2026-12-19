//! Tailscale Direct transport helpers for the Orqella desktop client.
//!
//! Pairing, native unlock, and Tailscale status are the only remote transport
//! concerns left in the native client. The loopback gateway handles the
//! browser-facing side, so this crate stays a thin HTTP client for the hub's
//! pairing and tailnet APIs.

use anyhow::{Context, Result, bail};
use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// A hub reached over the user's Tailscale tailnet.
#[derive(Clone, Serialize, Deserialize)]
pub struct TailnetHub {
    pub machine_id: String,
    pub name: String,
    /// `https://<name>.<tailnet>.ts.net:9443`
    pub base_url: String,
    /// Paired device token. Store in the OS keychain where available.
    pub token: String,
    pub tailnet_node_id: String,
}

impl std::fmt::Debug for TailnetHub {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TailnetHub")
            .field("machine_id", &self.machine_id)
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("token", &"[redacted]")
            .field("tailnet_node_id", &self.tailnet_node_id)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TailnetPeerView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hybrid_handshake: Option<bool>,
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub dns_name: String,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub paired: bool,
    #[serde(default)]
    pub fleet: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TailnetStatus {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub login_name: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub tailnet: String,
    #[serde(default)]
    pub dns_name: String,
    #[serde(default)]
    pub serve_url: String,
    #[serde(default)]
    pub serve_port: u16,
    #[serde(default)]
    pub peers: Vec<TailnetPeerView>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeCode {
    pub code: String,
    #[serde(default)]
    pub expires_in_secs: u64,
}

/// One peer in the local system Tailscale netmap.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemTailnetPeer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hybrid_handshake: Option<bool>,
    pub node_id: String,
    pub hostname: String,
    pub dns_name: String,
    pub online: bool,
}

/// Local system Tailscale state used to find Orqella hubs.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemTailnetStatus {
    pub installed: bool,
    pub running: bool,
    pub needs_login: bool,
    pub backend_state: String,
    pub login_name: String,
    pub tailnet: String,
    pub dns_name: String,
    pub auth_url: Option<String>,
    pub peers: Vec<SystemTailnetPeer>,
    pub error: Option<String>,
}

/// A hub that answered the Orqella health check on the tailnet.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveredHub {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hybrid_handshake: Option<bool>,
    pub node_id: String,
    pub name: String,
    pub url: String,
}

const TAILSCALE_PROBE_TIMEOUT: Duration = Duration::from_secs(6);
const HUB_HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
const HUB_HEALTH_CONCURRENCY: usize = 6;

/// Default Tailscale Serve port published by an Orqella hub.
pub const DEFAULT_SERVE_PORT: u16 = 9443;

#[derive(Debug, Default, Deserialize)]
struct TailscaleStatusJson {
    #[serde(rename = "BackendState", default)]
    backend_state: String,
    #[serde(rename = "AuthURL", default)]
    auth_url: String,
    #[serde(rename = "CurrentTailnet", default)]
    current_tailnet: Option<TailscaleNetJson>,
    #[serde(rename = "MagicDNSSuffix", default)]
    magic_dns_suffix: String,
    #[serde(rename = "Self", default)]
    self_node: Option<TailscaleNodeJson>,
    #[serde(rename = "User", default)]
    users: BTreeMap<String, TailscaleUserJson>,
    #[serde(rename = "Peer", default)]
    peers: BTreeMap<String, TailscaleNodeJson>,
}

#[derive(Debug, Default, Deserialize)]
struct TailscaleNetJson {
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "MagicDNSSuffix", default)]
    magic_dns_suffix: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct TailscaleNodeJson {
    #[serde(rename = "Protocol")]
    protocol: Option<String>,
    #[serde(rename = "ID", default)]
    node_id: String,
    #[serde(rename = "HostName", default)]
    hostname: String,
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "Online", default)]
    online: bool,
    #[serde(rename = "UserID", default)]
    user_id: u64,
}

#[derive(Debug, Default, Deserialize)]
struct TailscaleUserJson {
    #[serde(rename = "LoginName", default)]
    login_name: String,
}

enum TailscaleRunError {
    NotFound,
    Timeout,
    Failed(String),
}

impl TailscaleRunError {
    fn message(&self) -> String {
        match self {
            Self::NotFound => "Tailscale is not installed".into(),
            Self::Timeout => "Tailscale status timed out".into(),
            Self::Failed(message) => message.clone(),
        }
    }
}

fn parse_system_tailnet_status(raw: &str) -> Result<SystemTailnetStatus> {
    let value: TailscaleStatusJson =
        serde_json::from_str(raw).context("Tailscale status was not JSON")?;
    let self_node = value.self_node.unwrap_or_default();
    let login_name = value
        .users
        .get(&self_node.user_id.to_string())
        .map(|user| user.login_name.trim().to_string())
        .unwrap_or_default();
    let (mut tailnet, magic_dns_suffix) = value
        .current_tailnet
        .map(|net| {
            (
                net.name.trim().to_string(),
                net.magic_dns_suffix.trim().to_string(),
            )
        })
        .unwrap_or_default();
    if tailnet.is_empty() {
        tailnet = if magic_dns_suffix.is_empty() {
            value.magic_dns_suffix.trim().to_string()
        } else {
            magic_dns_suffix
        };
    }
    let mut peers = value
        .peers
        .into_values()
        .map(|peer| SystemTailnetPeer {
            hybrid_handshake: match peer.protocol.as_deref() {
                Some("wg-v1-ts-pqh-v1") => Some(true),
                Some("wg-v1") => Some(false),
                _ => None,
            },
            node_id: peer.node_id,
            hostname: peer.hostname.trim().to_string(),
            dns_name: peer.dns_name.trim().trim_end_matches('.').to_string(),
            online: peer.online,
        })
        .collect::<Vec<_>>();
    peers.sort_by(|left, right| left.dns_name.cmp(&right.dns_name));
    let backend_state = value.backend_state.trim().to_string();
    let needs_login = matches!(backend_state.as_str(), "NeedsLogin" | "NeedsMachineAuth");
    let auth_url = Some(value.auth_url.trim().to_string()).filter(|url| !url.is_empty());
    Ok(SystemTailnetStatus {
        installed: true,
        running: backend_state == "Running",
        needs_login,
        backend_state,
        login_name,
        tailnet,
        dns_name: self_node.dns_name.trim().trim_end_matches('.').to_string(),
        auth_url,
        peers,
        error: None,
    })
}

fn tailscale_binaries() -> Vec<PathBuf> {
    if let Some(binary) = std::env::var_os("ORQELLA_TAILSCALE_BIN") {
        return vec![PathBuf::from(binary)];
    }
    let mut binaries = vec![PathBuf::from("tailscale")];
    #[cfg(target_os = "macos")]
    {
        binaries.push(PathBuf::from(
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        ));
    }
    #[cfg(target_os = "windows")]
    {
        for key in ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"] {
            if let Some(directory) = std::env::var_os(key) {
                binaries.push(
                    PathBuf::from(directory)
                        .join("Tailscale")
                        .join("tailscale.exe"),
                );
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        binaries.push(PathBuf::from("/usr/bin/tailscale"));
        binaries.push(PathBuf::from("/usr/sbin/tailscale"));
        binaries.push(PathBuf::from("/usr/local/bin/tailscale"));
    }
    binaries
}

async fn run_tailscale_command(
    binary: &Path,
    args: &[&str],
) -> std::result::Result<String, TailscaleRunError> {
    let mut command = Command::new(binary);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // The macOS Tailscale.app binary falls back to launching its GUI and
    // prints a human-readable error instead of CLI output when TERM is unset.
    if std::env::var_os("TERM").is_none() {
        command.env("TERM", "xterm");
    }
    let output = match tokio::time::timeout(TAILSCALE_PROBE_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(TailscaleRunError::NotFound);
        }
        Ok(Err(error)) => return Err(TailscaleRunError::Failed(error.to_string())),
        Err(_) => return Err(TailscaleRunError::Timeout),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if stderr.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            stderr.trim().to_string()
        };
        return Err(TailscaleRunError::Failed(format!(
            "tailscale {} failed: {detail}",
            args.join(" ")
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Read the local system Tailscale state without an Orqella daemon.
///
/// This runs `tailscale status --json` and never reads node keys, auth keys,
/// or credentials from the output.
pub async fn probe_system_tailnet() -> SystemTailnetStatus {
    let binaries = tailscale_binaries();
    for binary in binaries {
        match run_tailscale_command(&binary, &["status", "--json"]).await {
            Ok(output) => {
                return match parse_system_tailnet_status(&output) {
                    Ok(status) => status,
                    Err(error) => SystemTailnetStatus {
                        installed: true,
                        error: Some(format!("Tailscale returned invalid status: {error}")),
                        ..SystemTailnetStatus::default()
                    },
                };
            }
            Err(TailscaleRunError::NotFound) => continue,
            Err(error) => {
                return SystemTailnetStatus {
                    installed: true,
                    error: Some(error.message()),
                    ..SystemTailnetStatus::default()
                };
            }
        }
    }
    SystemTailnetStatus {
        error: Some("Tailscale is not installed".into()),
        ..SystemTailnetStatus::default()
    }
}

/// A missing or offline duplicate still makes the netmap ambiguous.
fn unique_peer(peers: &[SystemTailnetPeer], peer: &SystemTailnetPeer) -> bool {
    let dns = peer.dns_name.trim_end_matches('.');
    peer.online
        && !peer.node_id.trim().is_empty()
        && !dns.is_empty()
        && dns
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        && peers.iter().all(|other| {
            std::ptr::eq(other, peer)
                || (peer.node_id != other.node_id
                    && !dns.eq_ignore_ascii_case(other.dns_name.trim_end_matches('.')))
        })
}

/// Only a new, explicit pairing may look up a node by address. A saved
/// connection follows its original ID, preserving the selected Serve port.
pub fn verified_hub(
    peers: &[SystemTailnetPeer],
    base: &str,
    pinned: Option<&str>,
) -> Result<DiscoveredHub> {
    let mut url = url::Url::parse(&hub_base_url(base)?)?;
    if url.scheme() != "https" {
        bail!("Tailscale hubs must use an HTTPS Serve URL");
    }
    let host = url
        .host_str()
        .context("missing hub host")?
        .trim_end_matches('.');
    let peer = peers
        .iter()
        .find(|peer| match pinned {
            Some(id) => peer.node_id == id,
            None => peer
                .dns_name
                .trim_end_matches('.')
                .eq_ignore_ascii_case(host),
        })
        .filter(|peer| unique_peer(peers, peer))
        .context(
            "Connection paused. Verify the original device is online in Tailscale, then reconnect.",
        )?;
    let dns = peer.dns_name.trim_end_matches('.');
    url.set_host(Some(dns))?;
    if !url.host_str().is_some_and(|h| h.eq_ignore_ascii_case(dns)) {
        bail!("Invalid Tailscale address");
    }
    Ok(DiscoveredHub {
        hybrid_handshake: peer.hybrid_handshake,
        node_id: peer.node_id.clone(),
        name: if peer.hostname.trim().is_empty() {
            dns.split('.').next().unwrap_or(dns).to_string()
        } else {
            peer.hostname.trim().to_string()
        },
        url: url.origin().ascii_serialization(),
    })
}

/// A health reply is not identity evidence. Filter before sending any probes.
pub fn hub_candidates(peers: &[SystemTailnetPeer], port: u16) -> Vec<DiscoveredHub> {
    peers
        .iter()
        .filter(|peer| peer.online)
        .filter_map(|peer| {
            let base = tailnet_url(&peer.dns_name, port).ok()?;
            verified_hub(peers, &base, Some(&peer.node_id)).ok()
        })
        .collect()
}

async fn hub_answers_health(client: &reqwest::Client, url: &str) -> bool {
    let response = match client.get(format!("{url}/healthz")).send().await {
        Ok(response) => response,
        Err(_) => return false,
    };
    if !response.status().is_success() {
        return false;
    }
    match response.text().await {
        Ok(body) => {
            body.contains(r#""ok":true"#)
                || body.contains(r#""ok": true"#)
                || body.contains(r#""name":"Orqella""#)
                || body.contains(r#""name": "Orqella""#)
        }
        Err(_) => false,
    }
}

/// Probe every candidate hub and return the ones that answer the Orqella
/// health check, sorted by display name.
pub async fn probe_hub_candidates(peers: &[SystemTailnetPeer], port: u16) -> Vec<DiscoveredHub> {
    let candidates = hub_candidates(peers, port);
    if candidates.is_empty() {
        return Vec::new();
    }
    let client = match reqwest::Client::builder()
        .timeout(HUB_HEALTH_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
    {
        Ok(client) => client,
        Err(_) => return Vec::new(),
    };
    let mut hubs = stream::iter(candidates)
        .map(|hub| {
            let client = client.clone();
            async move {
                if hub_answers_health(&client, &hub.url).await {
                    Some(hub)
                } else {
                    None
                }
            }
        })
        .buffer_unordered(HUB_HEALTH_CONCURRENCY)
        .filter_map(|hub| async move { hub })
        .collect::<Vec<_>>()
        .await;
    hubs.sort_by(|left, right| left.name.cmp(&right.name));
    hubs
}

/// Read the system Tailscale state and find Orqella hubs on the tailnet.
pub async fn discover_tailnet_hubs() -> (SystemTailnetStatus, Vec<DiscoveredHub>) {
    let status = probe_system_tailnet().await;
    let hubs = if status.running {
        probe_hub_candidates(&status.peers, DEFAULT_SERVE_PORT).await
    } else {
        Vec::new()
    };
    (status, hubs)
}

/// Derive the tailnet Serve URL a paired hub advertises.
pub fn tailnet_url(dns_name: &str, serve_port: u16) -> Result<String> {
    let host = dns_name.trim().trim_end_matches('.');
    if host.is_empty() {
        bail!("the hub has no Tailscale DNS name");
    }
    Ok(format!("https://{host}:{serve_port}"))
}

/// Normalize and validate a hub URL. Tokens only travel over TLS, except for
/// loopback URLs used by local tests and the local daemon.
pub fn hub_base_url(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    let parsed = url::Url::parse(url).context("invalid hub URL")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("the hub URL must use http or https");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("the hub URL must not contain credentials");
    }
    if parsed.path() != "/" || parsed.query().is_some() || parsed.fragment().is_some() {
        bail!("use the hub origin without a path, query or fragment");
    }
    let host = parsed.host_str().context("the hub URL has no host")?;
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if parsed.scheme() == "http" && !loopback {
        bail!("paired devices require HTTPS outside loopback");
    }
    Ok(url.to_string())
}

/// Pairing codes, bootstrap headers and sessions belong to the selected hub.
fn hub_client(base: &str) -> Result<reqwest::Client> {
    let mut client = reqwest::Client::builder();
    if base.starts_with("http://") {
        client = client.tls_certs_only([]);
    }
    Ok(client
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?)
}

/// Pair this desktop with a hub over the tailnet. The hub records this device
/// as a desktop peer; the returned token is only used for native unlock.
pub async fn pair_tailnet(
    base_url: &str,
    code: &str,
    machine_id: &str,
    name: &str,
) -> Result<TailnetHub> {
    let base = hub_base_url(base_url)?;
    let code = code.trim();
    if code.is_empty() {
        bail!("a pairing code is required");
    }
    if machine_id.trim().is_empty() || name.trim().is_empty() {
        bail!("a machine id and name are required");
    }
    let response = hub_client(&base)?
        .post(format!("{base}/api/v1/pairing/claim"))
        .header("X-Orqella", "1")
        .json(&serde_json::json!({
            "code": code,
            "source": {
                "machine_id": machine_id,
                "name": name,
                "kind": "desktop",
                "transport": "tailnet"
            }
        }))
        .send()
        .await
        .with_context(|| format!("claim pairing code at {base}"))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!("hub rejected pairing ({status}): {}", body.trim());
    }
    #[derive(Deserialize)]
    struct Claim {
        target: Target,
        token: String,
    }
    #[derive(Deserialize)]
    struct Target {
        machine_id: String,
        name: String,
        #[serde(default)]
        tailnet_node_id: String,
    }
    let claim: Claim = serde_json::from_str(&body).context("invalid pairing response")?;
    Ok(TailnetHub {
        machine_id: claim.target.machine_id,
        name: claim.target.name,
        base_url: base,
        token: claim.token,
        tailnet_node_id: claim.target.tailnet_node_id,
    })
}

/// The hub no longer accepts this pairing. A paused Direct route instead
/// returns a conflict and may be retried after node verification.
#[derive(Debug)]
pub struct PairingRejected;

impl std::fmt::Display for PairingRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The hub no longer accepts this pairing. Pair this machine again.")
    }
}

impl std::error::Error for PairingRejected {}

/// Mint a one-time native unlock code. The token never enters the WebView.
pub async fn native_unlock_code(hub: &TailnetHub) -> Result<NativeCode> {
    let base = hub_base_url(&hub.base_url)?;
    if hub.token.trim().is_empty() {
        bail!("this hub has no paired device token");
    }
    let response = hub_client(&base)?
        .post(format!("{base}/api/v1/pairing/native/start"))
        .header("X-Orqella", "1")
        .bearer_auth(hub.token.trim())
        .json(&serde_json::json!({}))
        .send()
        .await
        .with_context(|| format!("request a native unlock code from {base}"))?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(PairingRejected.into());
    }
    if !status.is_success() {
        bail!("hub rejected the paired token ({status})");
    }
    let body = response.text().await?;
    serde_json::from_str(&body).context("invalid native unlock response")
}

/// Read the hub's Tailscale status. A session cookie is required because the
/// daemon endpoint is session-authenticated.
pub async fn tailnet_status(base_url: &str, session_cookie: Option<&str>) -> Result<TailnetStatus> {
    let base = hub_base_url(base_url)?;
    let mut request = hub_client(&base)?.get(format!("{base}/api/v1/tailnet"));
    if let Some(cookie) = session_cookie.filter(|value| !value.trim().is_empty()) {
        request = request.header(reqwest::header::COOKIE, cookie);
    }
    let response = request
        .send()
        .await
        .with_context(|| format!("read Tailscale status from {base}"))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "hub returned {status} for Tailscale status: {}",
            body.trim()
        );
    }
    serde_json::from_str(&body).context("invalid Tailscale status response")
}

/// Read the Tailscale status from the local Orqella daemon with this user's
/// bootstrap token. A successful response also proves the daemon belongs to
/// the current user instead of another account on the same machine.
pub async fn local_tailnet_status(base_url: &str, bootstrap_token: &str) -> Result<TailnetStatus> {
    let base = hub_base_url(base_url)?;
    let token = bootstrap_token.trim();
    if token.is_empty() {
        bail!("a local bootstrap token is required");
    }
    let response = hub_client(&base)?
        .get(format!("{base}/api/v1/tailnet"))
        .header("x-orqella-bootstrap", token)
        .send()
        .await
        .with_context(|| format!("read local Tailscale status from {base}"))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "local daemon returned {status} for Tailscale status: {}",
            body.trim()
        );
    }
    serde_json::from_str(&body).context("invalid local Tailscale status response")
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    #[test]
    fn debug_output_redacts_the_paired_token() {
        let hub = TailnetHub {
            machine_id: "hub-1".into(),
            name: "eoluDESK".into(),
            base_url: "https://desk.tailnet-name.ts.net:9443".into(),
            token: "pair-token".into(),
            tailnet_node_id: "n123".into(),
        };
        let debug = format!("{hub:?}");
        assert!(debug.contains("[redacted]"));
        assert!(debug.contains("eoluDESK"));
        assert!(!debug.contains("pair-token"));
    }

    #[test]
    fn tailnet_urls_require_a_host_and_https_outside_loopback() {
        assert_eq!(
            tailnet_url("desk.tailnet-name.ts.net.", 9443).unwrap(),
            "https://desk.tailnet-name.ts.net:9443"
        );
        assert!(tailnet_url("  ", 9443).is_err());
        assert!(hub_base_url("https://desk.tailnet-name.ts.net:9443/").is_ok());
        assert!(hub_base_url("http://127.0.0.1:9477").is_ok());
        assert!(hub_base_url("http://desk.tailnet-name.ts.net:9443").is_err());
        assert!(hub_base_url("https://user:pass@desk.tailnet-name.ts.net").is_err());
        assert!(hub_base_url("https://desk.tailnet-name.ts.net/path").is_err());
        assert!(hub_base_url("https://desk.tailnet-name.ts.net/?query").is_err());
        assert!(hub_base_url("https://desk.tailnet-name.ts.net/#fragment").is_err());
    }

    #[tokio::test]
    async fn pairing_and_native_unlock_reject_incomplete_input() {
        assert!(
            pair_tailnet(
                "https://desk.tailnet-name.ts.net:9443",
                "  ",
                "desktop-1",
                "Desktop"
            )
            .await
            .is_err()
        );
        assert!(
            pair_tailnet(
                "https://desk.tailnet-name.ts.net:9443",
                "code",
                "",
                "Desktop"
            )
            .await
            .is_err()
        );
        assert!(
            pair_tailnet(
                "http://desk.tailnet-name.ts.net:9443",
                "code",
                "desktop-1",
                "D"
            )
            .await
            .is_err()
        );
        let hub = TailnetHub {
            machine_id: "hub-1".into(),
            name: "eoluDESK".into(),
            base_url: "https://desk.tailnet-name.ts.net:9443".into(),
            token: " ".into(),
            tailnet_node_id: "n123".into(),
        };
        assert!(native_unlock_code(&hub).await.is_err());
    }

    #[tokio::test]
    async fn only_rejected_pairings_end_retries_and_response_bodies_stay_private() {
        use axum::{Router, http::StatusCode, routing::post};
        for status in [StatusCode::UNAUTHORIZED, StatusCode::CONFLICT] {
            let app = Router::new().route(
                "/api/v1/pairing/native/start",
                post(move || async move { (status, "private fixture response") }),
            );
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let hub = TailnetHub {
                base_url: format!("http://{}", listener.local_addr().unwrap()),
                token: "private fixture token".into(),
                name: "Desk".into(),
                machine_id: "desk".into(),
                tailnet_node_id: "original".into(),
            };
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let error = native_unlock_code(&hub).await.unwrap_err();
            assert_eq!(
                error.is::<PairingRejected>(),
                status == StatusCode::UNAUTHORIZED
            );
            assert!(!format!("{error:#}").contains("private fixture"));
            task.abort();
        }
    }

    #[tokio::test]
    async fn pairs_and_mints_a_native_code_over_http() {
        use axum::extract::State;
        use axum::http::HeaderMap;
        use axum::routing::{get, post};
        use axum::{Json, Router};
        use serde_json::{Value, json};
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Seen {
            claim: Arc<Mutex<Option<Value>>>,
            bearer: Arc<Mutex<Option<String>>>,
            cookie: Arc<Mutex<Option<String>>>,
        }

        async fn claim(State(seen): State<Seen>, Json(body): Json<Value>) -> Json<Value> {
            *seen.claim.lock().unwrap() = Some(body);
            Json(json!({
                "target": {
                    "machine_id": "hub-1",
                    "name": "eoluDESK",
                    "transport": "tailnet",
                    "tailnet_node_id": "n123",
                    "serve_url": "https://desk.tailnet-name.ts.net:9443"
                },
                "token": "pair-token"
            }))
        }
        async fn native(State(seen): State<Seen>, headers: HeaderMap) -> Json<Value> {
            *seen.bearer.lock().unwrap() = headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            Json(json!({"code": "native-code", "expires_in_secs": 60}))
        }
        async fn status(State(seen): State<Seen>, headers: HeaderMap) -> Json<Value> {
            *seen.cookie.lock().unwrap() = headers
                .get("cookie")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            Json(json!({
                "enabled": true,
                "installed": true,
                "running": true,
                "tailnet": "tailnet-name.ts.net",
                "dns_name": "desk.tailnet-name.ts.net",
                "serve_url": "https://desk.tailnet-name.ts.net:9443",
                "serve_port": 9443,
                "peers": []
            }))
        }

        let seen = Seen::default();
        let app = Router::new()
            .route("/api/v1/pairing/claim", post(claim))
            .route("/api/v1/pairing/native/start", post(native))
            .route("/api/v1/tailnet", get(status))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let base = format!("http://{address}");
        let hub = pair_tailnet(&base, "pair-code", "desktop-1", "Desktop")
            .await
            .unwrap();
        assert_eq!(hub.machine_id, "hub-1");
        assert_eq!(hub.tailnet_node_id, "n123");
        let claim = seen.claim.lock().unwrap().clone().unwrap();
        assert_eq!(claim["code"], "pair-code");
        assert_eq!(claim["source"]["kind"], "desktop");
        assert_eq!(claim["source"]["machine_id"], "desktop-1");

        let native = native_unlock_code(&hub).await.unwrap();
        assert_eq!(native.code, "native-code");
        assert_eq!(native.expires_in_secs, 60);
        assert_eq!(
            seen.bearer.lock().unwrap().as_deref(),
            Some("Bearer pair-token")
        );

        let status = tailnet_status(&base, Some("orqella_session=abc"))
            .await
            .unwrap();
        assert!(status.running);
        assert_eq!(status.serve_port, 9443);
        assert_eq!(
            seen.cookie.lock().unwrap().as_deref(),
            Some("orqella_session=abc")
        );

        task.abort();
    }

    fn system_status_fixture() -> serde_json::Value {
        serde_json::json!({
            "Version": "1.104.2",
            "BackendState": "Running",
            "AuthURL": "",
            "CurrentTailnet": {
                "Name": "tailnet-name.ts.net",
                "MagicDNSSuffix": "tailnet-name.ts.net",
                "MagicDNSEnabled": true
            },
            "Self": {
                "ID": "n123",
                "UserID": 7,
                "HostName": "eoluDESK",
                "DNSName": "desk.tailnet-name.ts.net."
            },
            "User": {
                "7": {
                    "ID": 7,
                    "LoginName": "owner@example.com"
                }
            },
            "Peer": {
                "nodekey:one": {
                    "ID": "server-id",
                    "HostName": "eoluSERV",
                    "DNSName": "server.tailnet-name.ts.net.",
                    "Online": true
                },
                "nodekey:two": {
                    "ID": "laptop-id",
                    "HostName": "eoluMSI",
                    "DNSName": "laptop.tailnet-name.ts.net.",
                    "Online": false
                }
            }
        })
    }

    #[test]
    fn parses_system_tailscale_status_and_online_peers() {
        let mut fixture = system_status_fixture();
        fixture["Peer"]["nodekey:one"]["Protocol"] = "wg-v1-ts-pqh-v1".into();
        let raw = serde_json::to_string(&fixture).unwrap();
        let status = parse_system_tailnet_status(&raw).unwrap();
        assert!(status.installed);
        assert!(status.running);
        assert!(!status.needs_login);
        assert_eq!(status.login_name, "owner@example.com");
        assert_eq!(status.tailnet, "tailnet-name.ts.net");
        assert_eq!(status.dns_name, "desk.tailnet-name.ts.net");
        assert_eq!(status.peers.len(), 2);
        let candidates = hub_candidates(&status.peers, 9443);
        assert_eq!(
            candidates,
            vec![DiscoveredHub {
                hybrid_handshake: Some(true),
                node_id: "server-id".into(),
                name: "eoluSERV".into(),
                url: "https://server.tailnet-name.ts.net:9443".into(),
            }]
        );
    }

    #[test]
    fn parses_a_pending_tailscale_login_url() {
        let mut value = system_status_fixture();
        value["BackendState"] = serde_json::json!("NeedsLogin");
        value["AuthURL"] = serde_json::json!("https://login.tailscale.com/a/abc");
        let raw = serde_json::to_string(&value).unwrap();
        let status = parse_system_tailnet_status(&raw).unwrap();
        assert!(status.installed);
        assert!(!status.running);
        assert!(status.needs_login);
        assert_eq!(
            status.auth_url.as_deref(),
            Some("https://login.tailscale.com/a/abc")
        );
    }

    #[test]
    fn saved_hub_follows_only_the_original_node_and_keeps_its_port() {
        let old = "https://server.tailnet-name.ts.net:8443";
        let mut peers = parse_system_tailnet_status(&system_status_fixture().to_string())
            .unwrap()
            .peers;
        let pinned = verified_hub(&peers, old, None).unwrap().node_id;
        assert_eq!(pinned, "server-id");
        assert!(verified_hub(&peers, old, Some("")).is_err());
        peers[1].node_id = "replacement".into();
        assert!(verified_hub(&peers, old, Some(&pinned)).is_err());
        peers[0].node_id = pinned.clone();
        peers[0].online = true;
        assert_eq!(
            verified_hub(&peers, old, Some(&pinned)).unwrap().url,
            "https://laptop.tailnet-name.ts.net:8443"
        );
        peers[1].node_id = pinned.clone();
        peers[1].online = false;
        assert!(verified_hub(&peers, old, Some(&pinned)).is_err());
    }

    #[test]
    fn candidate_hubs_skip_offline_and_duplicate_peers() {
        let peers = vec![
            SystemTailnetPeer {
                hybrid_handshake: None,
                node_id: "a".into(),
                hostname: "a".into(),
                dns_name: "a.tail.ts.net.".into(),
                online: true,
            },
            SystemTailnetPeer {
                hybrid_handshake: None,
                node_id: "a-copy".into(),
                hostname: "a-copy".into(),
                dns_name: "a.tail.ts.net.".into(),
                online: true,
            },
            SystemTailnetPeer {
                hybrid_handshake: None,
                node_id: "b".into(),
                hostname: "b".into(),
                dns_name: "b.tail.ts.net.".into(),
                online: false,
            },
            SystemTailnetPeer {
                hybrid_handshake: None,
                node_id: "c".into(),
                hostname: "".into(),
                dns_name: "c.tail.ts.net.".into(),
                online: true,
            },
        ];
        let candidates = hub_candidates(&peers, 9443);
        assert_eq!(
            candidates,
            vec![DiscoveredHub {
                hybrid_handshake: None,
                node_id: "c".into(),
                name: "c".into(),
                url: "https://c.tail.ts.net:9443".into(),
            },]
        );
    }

    #[tokio::test]
    async fn health_probe_requires_an_orqella_response() {
        use axum::Router;
        use axum::routing::get;

        async fn orqella() -> &'static str {
            r#"{"commit":"abc","dashboard":true,"name":"Orqella","ok":true,"version":"0.15.0"}"#
        }
        async fn other() -> &'static str {
            r#"{"name":"not-orqella"}"#
        }

        async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            (format!("http://{address}"), task)
        }

        let (good, good_task) = serve(Router::new().route("/healthz", get(orqella))).await;
        let (bad, bad_task) = serve(Router::new().route("/healthz", get(other))).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert!(hub_answers_health(&client, &good).await);
        assert!(!hub_answers_health(&client, &bad).await);
        good_task.abort();
        bad_task.abort();
    }

    #[tokio::test]
    async fn reads_local_daemon_tailnet_status_with_the_bootstrap_token() {
        use axum::extract::State;
        use axum::http::HeaderMap;
        use axum::routing::get;
        use axum::{Json, Router};
        use serde_json::json;
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Seen(Arc<Mutex<Option<String>>>);

        async fn status(State(seen): State<Seen>, headers: HeaderMap) -> Json<serde_json::Value> {
            *seen.0.lock().unwrap() = headers
                .get("x-orqella-bootstrap")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            Json(json!({
                "enabled": true,
                "installed": true,
                "running": true,
                "login_name": "owner@example.com",
                "tailnet": "tailnet-name.ts.net",
                "dns_name": "desk.tailnet-name.ts.net",
                "serve_url": "https://desk.tailnet-name.ts.net:9443",
                "serve_port": 9443,
                "peers": [{
                    "hostname": "eoluSERV",
                    "dns_name": "server.tailnet-name.ts.net",
                    "online": true,
                    "fleet": true
                }]
            }))
        }

        let seen = Seen::default();
        let app = Router::new()
            .route("/api/v1/tailnet", get(status))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let status = local_tailnet_status(&format!("http://{address}"), "bootstrap-token")
            .await
            .unwrap();
        assert!(status.running);
        assert_eq!(status.login_name, "owner@example.com");
        assert_eq!(status.peers.len(), 1);
        assert!(status.peers[0].fleet);
        assert_eq!(seen.0.lock().unwrap().as_deref(), Some("bootstrap-token"));
        assert!(
            local_tailnet_status(&format!("http://{address}"), " ")
                .await
                .is_err()
        );
        task.abort();
    }

    #[tokio::test]
    #[ignore = "requires a running system Tailscale and an Orqella hub on the tailnet"]
    async fn discovers_hubs_on_the_live_tailnet() {
        let (status, hubs) = discover_tailnet_hubs().await;
        eprintln!("status: {status:?}");
        eprintln!("hubs: {hubs:?}");
        assert!(status.installed, "Tailscale is not installed");
        assert!(
            status.running,
            "Tailscale is not running: {:?}",
            status.error
        );
        assert!(!hubs.is_empty(), "no Orqella hubs found on the tailnet");
    }
}
