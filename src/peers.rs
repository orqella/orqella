use crate::config::PeerConfig;
use anyhow::{Context, Result};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct PeerHealth {
    /// Route id; this is the key used in the runtime health map.
    pub id: String,
    pub machine_id: String,
    pub name: String,
    pub online: bool,
    pub latency_ms: u128,
    pub error: Option<String>,
    pub url: Option<String>,
    pub checked_at: String,
    pub transport: String,
    pub priority: u8,
}

/// One machine as presented to the shell. A machine may have several routes;
/// the view selects the best healthy one.
#[derive(Debug, Clone, Serialize)]
pub struct MachineView {
    pub id: String,
    pub name: String,
    pub online: bool,
    pub local: bool,
    pub transports: Vec<String>,
    pub active_transport: Option<String>,
    pub latency_ms: u128,
    pub error: Option<String>,
    pub checked_at: String,
}

/// Attach the pair token only when this route has one. Fleet routes leave the
/// header off and are authorized by the receiver's Tailscale Serve identity.
pub fn with_auth(request: reqwest::RequestBuilder, peer: &PeerConfig) -> reqwest::RequestBuilder {
    if peer.token.trim().is_empty() {
        request.header("X-Orqella", "1")
    } else {
        request.header("X-Orqella-Peer-Token", &peer.token)
    }
}

pub(crate) const DENIED: &str = "Access denied by the machine";
pub(crate) const PAUSED: &str =
    "Tailnet route paused. Enable Direct and verify the original device on Tailscale.";

pub async fn probe(
    client: &reqwest::Client,
    peer: &PeerConfig,
    resolved_url: Option<&str>,
) -> PeerHealth {
    let started = std::time::Instant::now();
    let Some(url) = resolved_url else {
        return PeerHealth {
            id: peer.id.clone(),
            machine_id: peer.effective_machine_id().to_string(),
            name: peer.name.clone(),
            online: false,
            latency_ms: 0,
            error: Some("peer has no reachable URL yet".into()),
            url: resolved_url.map(str::to_string),
            checked_at: crate::util::now_iso(),
            transport: peer.transport.as_str().to_string(),
            priority: peer.priority,
        };
    };
    let result = with_auth(
        client.get(format!("{}/api/v1/peer/ping", url.trim_end_matches('/'))),
        peer,
    )
    .timeout(std::time::Duration::from_secs(5))
    .send()
    .await;
    match result {
        Ok(response) => {
            let status = response.status();
            let online = status.is_success();
            PeerHealth {
                id: peer.id.clone(),
                machine_id: peer.effective_machine_id().to_string(),
                name: peer.name.clone(),
                online,
                latency_ms: started.elapsed().as_millis(),
                error: if online {
                    None
                } else if matches!(status.as_u16(), 401 | 403) {
                    Some(DENIED.into())
                } else {
                    Some(format!("HTTP {status}"))
                },
                url: resolved_url.map(str::to_string),
                checked_at: crate::util::now_iso(),
                transport: peer.transport.as_str().to_string(),
                priority: peer.priority,
            }
        }
        Err(_) => PeerHealth {
            id: peer.id.clone(),
            machine_id: peer.effective_machine_id().to_string(),
            name: peer.name.clone(),
            online: false,
            latency_ms: started.elapsed().as_millis(),
            error: Some("could not reach peer".into()),
            url: resolved_url.map(str::to_string),
            checked_at: crate::util::now_iso(),
            transport: peer.transport.as_str().to_string(),
            priority: peer.priority,
        },
    }
}

// Match the public client's JSON budget. Check actual bytes even for
// chunked replies, and never include a transport URL in a module error.
pub(crate) const JSON_LIMIT: usize = 8 * 1024 * 1024;

pub(crate) async fn read_reply(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > limit as u64) {
        anyhow::bail!("peer reply too large");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("incomplete peer reply"))?
    {
        if chunk.len() > limit - bytes.len() {
            anyhow::bail!("peer reply too large");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub async fn fetch_json(
    client: &reqwest::Client,
    peer: &PeerConfig,
    resolved_url: Option<&str>,
    path: &str,
) -> Result<serde_json::Value> {
    let url = resolved_url
        .context("peer has no reachable URL yet")?
        .trim_end_matches('/');
    let response = with_auth(client.get(format!("{url}{path}")), peer)
        .timeout(std::time::Duration::from_secs(4))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("could not reach peer"))?;
    let status = response.status();
    if !status.is_success() {
        anyhow::bail!("peer returned {status}");
    }
    let body = read_reply(response, JSON_LIMIT).await?;
    serde_json::from_slice(&body).map_err(|_| anyhow::anyhow!("peer returned invalid JSON"))
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn peer(id: &str) -> PeerConfig {
        PeerConfig {
            id: id.into(),
            machine_id: id.into(),
            name: format!("Peer {id}"),
            transport: crate::config::PeerTransport::Direct,
            url: None,
            token: "peer-secret".into(),
            priority: 100,
            tailnet_node_id: String::new(),
        }
    }

    async fn serve_once(status: &str, body: &str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let status = status.to_string();
        let body = body.to_string();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 4096];
            let _ = socket.read(&mut request).await;
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn probe_records_route_identity_and_transport() {
        let health = probe(&reqwest::Client::new(), &peer("link-abc"), None).await;
        assert_eq!(health.id, "link-abc");
        assert_eq!(health.machine_id, "link-abc");
        assert_eq!(health.transport, "direct");
        assert_eq!(health.priority, 100);
    }

    #[tokio::test]
    async fn probe_reports_a_missing_url_without_network_access() {
        let health = probe(&reqwest::Client::new(), &peer("offline"), None).await;
        assert!(!health.online);
        assert_eq!(
            health.error.as_deref(),
            Some("peer has no reachable URL yet")
        );
        assert_eq!(health.url, None);
        assert!(
            chrono::DateTime::parse_from_rfc3339(&health.checked_at).is_ok(),
            "{}",
            health.checked_at
        );
    }

    #[tokio::test]
    async fn probe_accepts_a_healthy_peer_and_sends_its_token() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let request = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0u8; 4096];
            let read = socket.read(&mut buffer).await.unwrap();
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}")
                .await
                .unwrap();
            request
        });
        let health = probe(
            &reqwest::Client::new(),
            &peer("online"),
            Some(&format!("http://{address}/")),
        )
        .await;
        assert!(health.online, "{health:?}");
        assert!(health.error.is_none());
        assert!(
            chrono::DateTime::parse_from_rfc3339(&health.checked_at).is_ok(),
            "{}",
            health.checked_at
        );
        assert_eq!(
            health.url.as_deref(),
            Some(format!("http://{address}/").as_str())
        );
        let request = request.await.unwrap();
        assert!(request.starts_with("GET /api/v1/peer/ping HTTP/1.1"));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("x-orqella-peer-token: peer-secret")
        );
    }

    #[tokio::test]
    async fn probe_reports_http_failures_without_panicking() {
        let url = serve_once("503 Service Unavailable", "nope").await;
        let health = probe(&reqwest::Client::new(), &peer("bad"), Some(&url)).await;
        assert!(!health.online);
        let error = health.error.unwrap_or_default();
        assert!(error.contains("503"), "{error}");
        assert!(!error.contains("nope"), "{error}");
        let url = serve_once("403 Forbidden", "peer-secret").await;
        let health = probe(&reqwest::Client::new(), &peer("bad"), Some(&url)).await;
        assert_eq!(health.error.as_deref(), Some(DENIED));
    }

    #[tokio::test]
    async fn fetch_json_round_trips_and_reports_bad_payloads() {
        let client = reqwest::Client::new();
        let good = serve_once("200 OK", r#"{"ok":true}"#).await;
        let value = fetch_json(&client, &peer("good"), Some(&good), "/api/v1/peer/info")
            .await
            .unwrap();
        assert_eq!(value["ok"], true);

        let bad_json = serve_once("200 OK", "not-json").await;
        let error = fetch_json(&client, &peer("bad"), Some(&bad_json), "/x")
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("invalid JSON"));

        let denied = serve_once("403 Forbidden", "private upstream detail").await;
        let error = fetch_json(&client, &peer("denied"), Some(&denied), "/x")
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("403"));
        assert!(!format!("{error:#}").contains("private"));

        let error = fetch_json(&client, &peer("none"), None, "/x")
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("no reachable URL"));
    }

    #[tokio::test]
    async fn peer_reply_budget_applies_without_a_content_length() {
        for (limit, accepted) in [(5, false), (6, true)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert!(socket.read(&mut [0; 1024]).await.unwrap() > 0);
                socket.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n3\r\ndef\r\n0\r\n\r\n").await.unwrap();
            });
            let response = reqwest::get(format!("http://{address}/private"))
                .await
                .unwrap();
            let reply = read_reply(response, limit).await;
            if accepted {
                assert_eq!(reply.unwrap(), b"abcdef");
            } else {
                assert_eq!(reply.unwrap_err().to_string(), "peer reply too large");
            }
        }
    }
}
