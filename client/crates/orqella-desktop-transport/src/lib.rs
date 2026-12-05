//! Tailscale Direct transport helpers for the Orqella desktop client.
//!
//! Pairing, native unlock, and Tailscale status are the only remote transport
//! concerns left in the native client. The loopback gateway handles the
//! browser-facing side, so this crate stays a thin HTTP client for the hub's
//! pairing and tailnet APIs.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::time::Duration;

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
    fn debug_output_redacts_the_paired_token() {
        let hub = TailnetHub {
            machine_id: "hub-1".into(),
            name: "eoluDESK".into(),
            base_url: "https://eoludesk.tail2be64f.ts.net:9443".into(),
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
    async fn pairing_and_native_unlock_reject_incomplete_input() {
        assert!(
            pair_tailnet(
                "https://eoludesk.tail2be64f.ts.net:9443",
                "  ",
                "desktop-1",
                "Desktop"
            )
            .await
            .is_err()
        );
        assert!(
            pair_tailnet(
                "https://eoludesk.tail2be64f.ts.net:9443",
                "code",
                "",
                "Desktop"
            )
            .await
            .is_err()
        );
        assert!(
            pair_tailnet(
                "http://eoludesk.tail2be64f.ts.net:9443",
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
            base_url: "https://eoludesk.tail2be64f.ts.net:9443".into(),
            token: " ".into(),
            tailnet_node_id: "n123".into(),
        };
        assert!(native_unlock_code(&hub).await.is_err());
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
