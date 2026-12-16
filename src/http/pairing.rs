use super::*;
use crate::config::{PeerConfig, PeerTransport};
use crate::pairing::PairingSource;

#[derive(Deserialize)]
pub(super) struct PairingSourceBody {
    machine_id: String,
    name: String,
    #[serde(default = "default_source_kind")]
    kind: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default = "default_transport")]
    transport: String,
}

fn default_source_kind() -> String {
    "hub".into()
}

fn default_transport() -> String {
    "direct".into()
}

#[derive(Deserialize)]
pub(super) struct PairingClaimRequest {
    code: String,
    source: PairingSourceBody,
}

#[derive(Deserialize)]
pub(super) struct PairingConnectRequest {
    code: String,
    target_url: String,
    #[serde(default)]
    source_url: Option<String>,
    #[serde(default = "default_transport")]
    transport: String,
}

#[derive(Deserialize)]
pub(super) struct PairingRevokeRequest {
    machine_id: String,
    revision: Option<uuid::Uuid>,
}

#[derive(Deserialize)]
pub(super) struct NativeStartRequest {
    #[serde(default)]
    token: Option<String>,
}

pub(super) async fn pairing_start(State(state): State<Arc<AppState>>) -> Response {
    let config = state.config();
    let code = state
        .pairing
        .start_pairing(&config.machine_id, &local_name());
    state.audit("pairing.start", json!({ "machine_id": config.machine_id }));
    Json(json!({
        "code": code.code,
        "expires_in_secs": code.expires_in_secs,
        "machine_id": config.machine_id,
        "name": local_name(),
    }))
    .into_response()
}

/// Target side of pairing. This is intentionally available without a local
/// session: the one-time code is the authorization, and a hub pair only adds a
/// peer route after the target verifies that code.
pub(super) async fn pairing_claim(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PairingClaimRequest>,
) -> Response {
    if !state.pairing.allow_claim_attempt() {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            "too many pairing attempts; wait a minute and try again",
        )
            .into_response();
    }
    let source = PairingSource {
        machine_id: body.source.machine_id.trim().to_string(),
        name: body.source.name.trim().to_string(),
        kind: body.source.kind.trim().to_string(),
        url: body
            .source
            .url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string),
        transport: body.source.transport.trim().to_ascii_lowercase(),
    };
    if source.machine_id.is_empty()
        || source.name.is_empty()
        || !matches!(source.transport.as_str(), "direct" | "tailnet")
        || source
            .url
            .as_deref()
            .is_some_and(|url| !valid_transport_url(url, &source.transport))
    {
        return (StatusCode::BAD_REQUEST, "invalid pairing source").into_response();
    }
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    let claim = match state.pairing.claim(body.code.trim(), &source) {
        Ok(Some(claim)) => claim,
        Ok(None) => {
            return (
                StatusCode::GONE,
                "pairing code is invalid, expired, or already used",
            )
                .into_response();
        }
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
    };
    let route = source.url.as_deref().filter(|_| source.kind == "hub");
    if let Err(error) = upsert_pair_route(
        &state,
        &source.machine_id,
        &source.name,
        route,
        &claim.token,
        &source.transport,
    ) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    state.audit(
        "pairing.claim",
        json!({ "source_machine_id": source.machine_id, "kind": source.kind }),
    );
    let tailnet = state.tailnet_status();
    Json(json!({
        "target": {
            "machine_id": claim.target_machine_id,
            "name": claim.target_name,
            "transport": source.transport,
            "tailnet_node_id": tailnet.node_id,
            "serve_url": tailnet.serve_url,
        },
        "token": claim.token,
    }))
    .into_response()
}

/// Source side of pairing: ask the target to claim the code, then persist the
/// returned route locally.
pub(super) async fn pairing_connect(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PairingConnectRequest>,
) -> Response {
    let code = body.code.trim();
    let target_url = body.target_url.trim().trim_end_matches('/');
    let transport = body.transport.trim().to_ascii_lowercase();
    if !matches!(transport.as_str(), "direct" | "tailnet") {
        return (StatusCode::BAD_REQUEST, "invalid transport").into_response();
    }
    if code.is_empty() || !valid_transport_url(target_url, &transport) {
        return (
            StatusCode::BAD_REQUEST,
            "a code and target URL are required",
        )
            .into_response();
    }
    let config = state.config();
    let source_url = body
        .source_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string);
    if source_url
        .as_deref()
        .is_some_and(|url| !valid_transport_url(url, &transport))
    {
        return (StatusCode::BAD_REQUEST, "invalid source URL").into_response();
    }
    let source = PairingSource {
        machine_id: config.machine_id.clone(),
        name: local_name(),
        kind: "hub".into(),
        url: source_url,
        transport,
    };
    let response = state
        .client
        .post(format!("{target_url}/api/v1/pairing/claim"))
        .header("X-Orqella", "1")
        .json(&json!({
            "code": code,
            "source": {
                "machine_id": source.machine_id,
                "name": source.name,
                "kind": source.kind,
                "url": source.url,
                "transport": source.transport,
            }
        }))
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("could not reach target: {error}"),
            )
                .into_response();
        }
    };
    let status = response.status();
    let body_text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return (
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            body_text,
        )
            .into_response();
    }
    let value: Value = match serde_json::from_str(&body_text) {
        Ok(value) => value,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("target returned invalid pairing response: {error}"),
            )
                .into_response();
        }
    };
    let Some(target) = value.get("target") else {
        return (StatusCode::BAD_GATEWAY, "target returned no machine").into_response();
    };
    let Some(machine_id) = target.get("machine_id").and_then(Value::as_str) else {
        return (StatusCode::BAD_GATEWAY, "target returned no machine id").into_response();
    };
    let Some(name) = target.get("name").and_then(Value::as_str) else {
        return (StatusCode::BAD_GATEWAY, "target returned no machine name").into_response();
    };
    let Some(token) = value.get("token").and_then(Value::as_str) else {
        return (StatusCode::BAD_GATEWAY, "target returned no pair token").into_response();
    };
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    if crate::pairing::current_access().is_some_and(|lease| !lease.valid()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Err(error) = state.pairing.register_peer(
        machine_id,
        name,
        "hub",
        &source.transport,
        token,
        Some(target_url),
    ) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    if let Err(error) = upsert_pair_route(
        &state,
        machine_id,
        name,
        Some(target_url),
        token,
        &source.transport,
    ) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    state.audit(
        "pairing.connect",
        json!({ "target_machine_id": machine_id, "transport": source.transport }),
    );
    Json(json!({
        "target": {
            "machine_id": machine_id,
            "name": name,
            "url": target_url,
            "transport": source.transport,
        }
    }))
    .into_response()
}

#[derive(Deserialize)]
pub(super) struct RevokeAllQuery {
    #[serde(default)]
    rotate: bool,
}

pub(super) async fn pairing_revoke_all(
    State(state): State<Arc<AppState>>,
    Query(query): Query<RevokeAllQuery>,
) -> Response {
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    match state.pairing.revoke_all() {
        Ok(revoked) => {
            if let Err(error) = state.update_config(|config| {
                config.peers.retain(|peer| !peer.is_pair_route());
                if query.rotate {
                    config.peer_token = Some(uuid::Uuid::new_v4().simple().to_string());
                }
            }) {
                return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
            }
            state.audit("pairing.revoke_all", json!({ "revoked": revoked }));
            Json(json!({ "ok": true, "revoked": revoked })).into_response()
        }
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

pub(super) async fn pairing_list(State(state): State<Arc<AppState>>) -> Response {
    Json(json!({ "devices": state.pairing.list() })).into_response()
}

pub(super) async fn pairing_revoke(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PairingRevokeRequest>,
) -> Response {
    let machine_id = body.machine_id.trim();
    if machine_id.is_empty() {
        return (StatusCode::BAD_REQUEST, "machine_id is required").into_response();
    }
    let Some(revision) = body.revision else {
        return (
            StatusCode::PRECONDITION_REQUIRED,
            "Refresh paired devices and supply the pairing revision.",
        )
            .into_response();
    };
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    if !state
        .pairing
        .generation(revision)
        .is_some_and(|lease| lease.machine_id == machine_id)
    {
        return (
            StatusCode::CONFLICT,
            "Pairing changed. Refresh and review the device again.",
        )
            .into_response();
    }
    if let Err(error) = state.pairing.revoke(machine_id) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    if let Err(error) = state.update_config(|config| {
        config
            .peers
            .retain(|peer| !(peer.machine_id == machine_id && peer.is_pair_route()));
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    state.audit("pairing.revoke", json!({ "machine_id": machine_id }));
    Json(json!({ "ok": true, "machine_id": machine_id, "revision": body.revision })).into_response()
}

/// Mint a one-time native-session code. The caller proves possession of the
/// paired token; the code is then exchanged by the desktop WebView.
pub(super) async fn pairing_native_start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<NativeStartRequest>,
) -> Response {
    let token = body
        .token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .or_else(|| {
            headers
                .get("x-orqella-peer-token")
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|token| !token.is_empty())
        })
        .or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .map(str::trim)
                .filter(|token| !token.is_empty())
        });
    let Some(token) = token else {
        return (
            StatusCode::UNAUTHORIZED,
            "a paired device token is required",
        )
            .into_response();
    };
    let Some(code) = state.pairing.start_native(token) else {
        return (StatusCode::UNAUTHORIZED, "paired device token is invalid").into_response();
    };
    Json(json!({
        "code": code.code,
        "expires_in_secs": code.expires_in_secs,
    }))
    .into_response()
}

fn upsert_pair_route(
    state: &AppState,
    machine_id: &str,
    name: &str,
    url: Option<&str>,
    token: &str,
    transport: &str,
) -> anyhow::Result<()> {
    let transport = match transport {
        "tailnet" => PeerTransport::Tailnet,
        _ => PeerTransport::Direct,
    };
    if url.is_none()
        && !state
            .config()
            .peers
            .iter()
            .any(|p| p.machine_id == machine_id && p.is_pair_route())
    {
        return Ok(());
    }
    state.update_config(|config| {
        config
            .peers
            .retain(|peer| !(peer.machine_id == machine_id && peer.is_pair_route()));
        let Some(url) = url else {
            return;
        };
        config.peers.push(PeerConfig {
            id: format!("pair-{machine_id}"),
            machine_id: machine_id.to_string(),
            name: name.to_string(),
            transport,
            url: Some(url.trim_end_matches('/').to_string()),
            token: token.to_string(),
            priority: transport.default_priority(),
            tailnet_node_id: String::new(),
        });
    })
}

fn valid_transport_url(value: &str, transport: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    if transport == "tailnet" {
        url.scheme() == "https"
    } else {
        matches!(url.scheme(), "http" | "https")
    }
}

#[cfg(test)]
mod tests {
    use super::valid_transport_url;

    #[test]
    fn tailnet_pairing_requires_https() {
        assert!(valid_transport_url(
            "https://hub.tailnet-name.ts.net:9443",
            "tailnet"
        ));
        assert!(!valid_transport_url(
            "http://hub.tailnet-name.ts.net:9443",
            "tailnet"
        ));
        assert!(valid_transport_url("http://192.168.1.5:9477", "direct"));
    }
}
