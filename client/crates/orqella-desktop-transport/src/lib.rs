//! Native Link transport for the Orqella desktop client.
//!
//! This crate deliberately delegates account, ticket, SSH, and direct-path
//! policy to the core-owned implementation. The desktop client adds profile
//! and UI concerns; it must not grow a second copy of Link.

use anyhow::{Context, Result, bail};
use orqella_link_core::iroh::SecretKey;
use orqella_link_core::{AccountClient, Device, LinkNode, LoginOutcome, RegisterDevice};
use orqella_tunnel_core::{
    MobileLinkTunnel, MobileLinkTunnelConfig, generate_ssh_key, link_generate_secret, start_link,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// A device-code login challenge suitable for the local onboarding UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginChallenge {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// A completed Link login.
#[derive(Clone, Serialize, Deserialize)]
pub struct LoginSession {
    pub token: String,
    pub user_id: String,
    pub email: String,
    pub entitled: bool,
}

impl std::fmt::Debug for LoginSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LoginSession")
            .field("token", &"[redacted]")
            .field("user_id", &self.user_id)
            .field("email", &self.email)
            .field("entitled", &self.entitled)
            .finish()
    }
}

/// The identity material generated for this desktop installation.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ClientIdentity {
    /// OpenSSH private key bytes. Store in the platform keychain.
    pub ssh_private_key: Vec<u8>,
    /// One-line public key, safe to display.
    pub ssh_public_key: String,
    /// 32-byte iroh identity secret. Store in the platform keychain.
    pub iroh_secret: Vec<u8>,
}

impl std::fmt::Debug for ClientIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientIdentity")
            .field("ssh_public_key", &self.ssh_public_key)
            .field("iroh_secret", &"<redacted>")
            .finish()
    }
}

impl ClientIdentity {
    pub fn generate() -> Result<Self> {
        let key =
            generate_ssh_key("orqella-desktop".into()).map_err(|error| anyhow::anyhow!(error))?;
        Ok(Self {
            ssh_private_key: key.private_key,
            ssh_public_key: key.public_key,
            iroh_secret: link_generate_secret(),
        })
    }
}

/// A registered desktop client device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisteredClient {
    pub device_id: String,
    pub endpoint_id: String,
    pub name: String,
}

/// A connected remote tunnel.
pub struct RemoteTunnel {
    /// Loopback URL that serves the hub dashboard.
    pub local_url: String,
    inner: Option<MobileLinkTunnel>,
}

impl RemoteTunnel {
    pub fn local_addr(&self) -> Result<std::net::SocketAddr> {
        let url = url::Url::parse(&self.local_url)?;
        let host = url.host_str().context("tunnel URL has no host")?;
        let port = url.port().context("tunnel URL has no port")?;
        format!("{host}:{port}")
            .parse()
            .context("invalid tunnel address")
    }

    pub async fn stop(mut self) {
        if let Some(inner) = self.inner.take() {
            inner.stop().await;
        }
    }
}

impl Drop for RemoteTunnel {
    fn drop(&mut self) {
        // The owned MobileLinkTunnel has its own drop/stop behavior. Avoid
        // doing async work here; callers should call stop for a clean teardown.
    }
}

/// Password login for automated development and smoke tests. The desktop UI
/// should use the browser device-code flow instead.
pub async fn login_password(email: &str, password: &str) -> Result<LoginSession> {
    let account = AccountClient::production().context("create Link account client")?;
    let result = account
        .login(email, password)
        .await
        .context("Link password login")?;
    let LoginOutcome::Session(result) = result else {
        bail!("this Link account requires a second factor; use the browser device-code flow");
    };
    Ok(LoginSession {
        token: result.token,
        user_id: result.user.id,
        email: result.user.email,
        entitled: result.entitlement.is_some_and(|value| value.link_entitled),
    })
}

/// Begin browser approval for this desktop installation.
pub async fn begin_login() -> Result<LoginChallenge> {
    let account = AccountClient::production().context("create Link account client")?;
    let start = account
        .device_start()
        .await
        .context("start Link device-code login")?;
    Ok(LoginChallenge {
        device_code: start.device_code,
        user_code: start.user_code,
        verification_uri: start.verification_uri,
        expires_in: start.expires_in,
        interval: start.interval,
    })
}

/// Poll a device-code challenge and return both the provider status and an
/// approved session, if any. This lets the UI stop polling on `expired` or
/// `denied` instead of treating every non-approved state as pending.
pub async fn poll_login_status(
    challenge: &LoginChallenge,
) -> Result<(String, Option<LoginSession>)> {
    let account = AccountClient::production().context("create Link account client")?;
    let result = account
        .device_poll(&challenge.device_code)
        .await
        .context("poll Link device-code login")?;
    if result.status != "approved" {
        return Ok((result.status, None));
    }
    let token = result
        .token
        .context("Link approval did not return a token")?;
    let user = result.user.context("Link approval did not return a user")?;
    Ok((
        result.status,
        Some(LoginSession {
            token,
            user_id: user.id,
            email: user.email,
            entitled: result.entitlement.is_some_and(|value| value.link_entitled),
        }),
    ))
}

/// Poll a device-code challenge until approval, expiry, or the supplied
/// deadline. Returns `Ok(None)` while the challenge is still pending.
pub async fn poll_login(challenge: &LoginChallenge) -> Result<Option<LoginSession>> {
    Ok(poll_login_status(challenge).await?.1)
}

/// Register this desktop installation as a Link device. Existing devices with
/// the same iroh endpoint are upserted by the Link API.
pub async fn register_client(
    token: &str,
    name: impl Into<String>,
    machine_id: &str,
    identity: &ClientIdentity,
) -> Result<RegisteredClient> {
    let account = AccountClient::production().context("create Link account client")?;
    let secret: [u8; 32] = identity
        .iroh_secret
        .as_slice()
        .try_into()
        .context("iroh identity must be 32 bytes")?;
    let endpoint = LinkNode::bind(SecretKey::from_bytes(&secret))
        .await
        .context("bind Link client endpoint")?;
    let endpoint_id = endpoint.id().to_string();
    let addresses = endpoint
        .addr()
        .ip_addrs()
        .map(|addr| addr.to_string())
        .collect::<Vec<_>>();
    let relay_urls = endpoint
        .addr()
        .relay_urls()
        .map(|url| url.to_string())
        .collect::<Vec<_>>();
    let relay_url = relay_urls.first().cloned().unwrap_or_default();
    let name = name.into();
    let device = account
        .add_device(
            token,
            &RegisterDevice {
                name: name.clone(),
                kind: "desktop-client".into(),
                iroh_endpoint_id: endpoint_id.clone(),
                web_endpoint_id: String::new(),
                machine_id: machine_id.to_string(),
                hub_origin: String::new(),
                ssh_user: String::new(),
                ssh_port: 22,
                ssh_public_key: identity.ssh_public_key.clone(),
                ssh_host_key_fingerprint: String::new(),
                direct_addresses: addresses,
                relay_url,
                relay_urls,
                peer_port: 9477,
            },
        )
        .await
        .context("register Link desktop device")?;
    endpoint.close().await;
    Ok(RegisteredClient {
        device_id: device.id,
        endpoint_id,
        name,
    })
}

/// List devices on the account, including hubs that expose an SSH bridge.
pub async fn list_devices(token: &str) -> Result<Vec<Device>> {
    let account = AccountClient::production().context("create Link account client")?;
    account
        .list_devices(token)
        .await
        .context("list Link devices")
}

/// Start a direct-only SSH forward to a hub. The core tunnel rejects a
/// relay-only path before opening SSH.
#[allow(clippy::too_many_arguments)]
pub async fn connect_remote(
    token: &str,
    source_device_id: &str,
    target_device_id: &str,
    target_port: u16,
    identity: &ClientIdentity,
    local_port: u16,
) -> Result<RemoteTunnel> {
    let tunnel = start_link(MobileLinkTunnelConfig {
        token: token.to_string(),
        source_device_id: source_device_id.to_string(),
        target_device_id: target_device_id.to_string(),
        private_key: identity.ssh_private_key.clone(),
        key_passphrase: None,
        iroh_secret: identity.iroh_secret.clone(),
        remote_port: target_port,
        local_port,
        using_device_token: false,
    })
    .await
    .map_err(|error| anyhow::anyhow!(error))
    .context("start direct-only Link tunnel")?;
    let local_url = format!("http://{}/", tunnel.ssh.local_addr);
    Ok(RemoteTunnel {
        local_url,
        inner: Some(tunnel),
    })
}

/// Optional helper for integration tests: wait until a hub is reachable.
pub async fn wait_for_http(url: &str) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .build()?;
    for _ in 0..40 {
        if client.get(url).send().await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    anyhow::bail!("timed out waiting for {url}")
}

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
fn hub_base_url(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    let parsed = url::Url::parse(url).context("invalid hub URL")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("the hub URL must use http or https");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("the hub URL must not contain credentials");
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
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .no_proxy()
        .build()?;
    let response = client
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

/// Mint a one-time native unlock code. The token never enters the WebView.
pub async fn native_unlock_code(hub: &TailnetHub) -> Result<NativeCode> {
    let base = hub_base_url(&hub.base_url)?;
    if hub.token.trim().is_empty() {
        bail!("this hub has no paired device token");
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .no_proxy()
        .build()?;
    let response = client
        .post(format!("{base}/api/v1/pairing/native/start"))
        .header("X-Orqella", "1")
        .bearer_auth(hub.token.trim())
        .json(&serde_json::json!({}))
        .send()
        .await
        .with_context(|| format!("request a native unlock code from {base}"))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!("hub rejected the paired token ({status}): {}", body.trim());
    }
    serde_json::from_str(&body).context("invalid native unlock response")
}

/// Read the hub's Tailscale status. A session cookie is required because the
/// daemon endpoint is session-authenticated.
pub async fn tailnet_status(base_url: &str, session_cookie: Option<&str>) -> Result<TailnetStatus> {
    let base = hub_base_url(base_url)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .no_proxy()
        .build()?;
    let mut request = client.get(format!("{base}/api/v1/tailnet"));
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

#[cfg(test)]
mod coverage_tests {
    use super::*;

    #[test]
    fn generated_identity_has_usable_ssh_and_iroh_material() {
        let identity = ClientIdentity::generate().unwrap();
        assert!(
            identity
                .ssh_private_key
                .starts_with(b"-----BEGIN OPENSSH PRIVATE KEY-----")
        );
        assert!(identity.ssh_public_key.starts_with("ssh-ed25519 "));
        assert_eq!(identity.iroh_secret.len(), 32);
        let encoded = serde_json::to_value(&identity).unwrap();
        assert!(encoded["ssh_private_key"].is_array());
        let decoded: ClientIdentity = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.ssh_public_key, identity.ssh_public_key);
        assert_eq!(decoded.iroh_secret, identity.iroh_secret);
    }

    #[test]
    fn debug_output_redacts_the_iroh_secret_and_private_key() {
        let identity = ClientIdentity::generate().unwrap();
        let debug = format!("{identity:?}");
        assert!(debug.contains("<redacted>"));
        assert!(debug.contains(&identity.ssh_public_key));
        assert!(!debug.contains(&format!("{:?}", identity.iroh_secret)));
        assert!(!debug.contains("OPENSSH PRIVATE KEY"));
        assert!(!debug.contains("ssh_private_key"));
    }

    #[test]
    fn login_payloads_round_trip() {
        let challenge = LoginChallenge {
            device_code: "device".into(),
            user_code: "user".into(),
            verification_uri: "https://example.com/device".into(),
            expires_in: 300,
            interval: 5,
        };
        let value = serde_json::to_value(&challenge).unwrap();
        let decoded: LoginChallenge = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.device_code, "device");
        assert_eq!(decoded.interval, 5);

        let session = LoginSession {
            token: "token".into(),
            user_id: "user".into(),
            email: "user@example.com".into(),
            entitled: true,
        };
        let value = serde_json::to_value(&session).unwrap();
        let decoded: LoginSession = serde_json::from_value(value).unwrap();
        assert!(decoded.entitled);
        assert_eq!(decoded.email, "user@example.com");
    }

    #[test]
    fn remote_tunnel_local_addr_requires_a_complete_url() {
        let tunnel = |url: &str| RemoteTunnel {
            local_url: url.into(),
            inner: None,
        };
        assert_eq!(
            tunnel("http://127.0.0.1:49152/").local_addr().unwrap(),
            "127.0.0.1:49152".parse().unwrap()
        );
        assert!(tunnel("not-a-url").local_addr().is_err());
        assert!(tunnel("http://127.0.0.1/").local_addr().is_err());
    }

    #[test]
    fn tailnet_urls_require_a_host_and_https_outside_loopback() {
        assert_eq!(
            tailnet_url("eoludesk.tail2be64f.ts.net.", 9443).unwrap(),
            "https://eoludesk.tail2be64f.ts.net:9443"
        );
        assert!(tailnet_url("  ", 9443).is_err());
        assert!(hub_base_url("https://eoludesk.tail2be64f.ts.net:9443/").is_ok());
        assert!(hub_base_url("http://127.0.0.1:9477").is_ok());
        assert!(hub_base_url("http://eoludesk.tail2be64f.ts.net:9443").is_err());
        assert!(hub_base_url("https://user:pass@eoludesk.tail2be64f.ts.net").is_err());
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
                    "serve_url": "https://eoludesk.tail2be64f.ts.net:9443"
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
                "tailnet": "tail2be64f.ts.net",
                "dns_name": "eoludesk.tail2be64f.ts.net",
                "serve_url": "https://eoludesk.tail2be64f.ts.net:9443",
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
}
