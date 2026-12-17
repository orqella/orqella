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

// Bind a Tailnet route during the explicit exchange, never later from a
// hostname found in a saved config. No Serve changes or fleet scans here.
async fn pairing_node(state: &AppState, transport: &str, url: &str) -> Option<String> {
    if transport != "tailnet" {
        return Some(String::new());
    }
    let _guard = state.tailnet_lock.lock().await;
    let manager = state.tailnet.read().expect("tailnet lock").clone()?;
    let status = manager.inspect(state).await;
    let node = status.node_for_url(url)?;
    node.online.then(|| node.node_id.clone())
}

async fn claim_node(state: &AppState, headers: &HeaderMap, route: Option<&str>) -> Option<String> {
    if !state.tailnet_host_allowed(host_name(headers)?) {
        return None;
    }
    let _guard = state.tailnet_lock.lock().await;
    let manager = state.tailnet.read().expect("tailnet lock").clone()?;
    let status = manager.inspect(state).await;
    let source = state.fleet_auth.verify_fresh(headers).await.ok()?;
    let peer = status.verified_node(&source.node_id)?;
    if status.node_id.trim().is_empty()
        || !peer.online
        || route.is_some_and(|url| {
            status
                .node_for_url(url)
                .is_none_or(|node| node.node_id != source.node_id)
        })
    {
        return None;
    }
    Some(source.node_id)
}

pub(super) async fn token_allowed(state: &AppState, headers: &HeaderMap, token: &str) -> bool {
    let Some(lease) = state.pairing.peer_lease(token) else {
        // Unknown tokens are rejected by the route's normal authorization.
        return true;
    };
    pairing_source_matches(state, headers, &lease).await
}

// The credential outlives an IP assignment. Never let a cached whois for
// the previous occupant authorize the next one, even under the same login.
pub(super) async fn pairing_source_matches(
    state: &AppState,
    headers: &HeaderMap,
    lease: &crate::pairing::PairLease,
) -> bool {
    native_source_matches(state, headers, lease, false).await
}

pub(super) async fn native_source_matches(
    state: &AppState,
    headers: &HeaderMap,
    lease: &crate::pairing::PairLease,
    app: bool,
) -> bool {
    let Some(id) = lease.tailnet_node_id.as_deref() else {
        return lease.valid();
    };
    let host = host_name(headers).unwrap_or("");
    // A scoped app grant uses its own canonical Host via the native gateway.
    let valid_host = || {
        state.tailnet_host_allowed(host) || (app && app_route_for_state(state, headers).is_some())
    };
    if id.trim().is_empty() || !valid_host() {
        return false;
    }
    state
        .fleet_auth
        .verify_fresh(headers)
        .await
        .is_ok_and(|source| source.node_id == id)
        && state.config().tailnet.enabled
        && valid_host()
        && state.tailnet_status().verified_node(id).is_some()
        && state.binding_allows(&lease.machine_id, id)
        && lease.valid()
}

const UNVERIFIED: (StatusCode, &str) = (
    StatusCode::CONFLICT,
    "Enable Direct on both hubs and use the original device's full Tailscale HTTPS address.",
);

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
    if let Err(error) = state.pairing.available() {
        return (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response();
    }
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
    headers: HeaderMap,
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
    if crate::util::validate_module_id(&source.machine_id).is_err()
        || source.machine_id == "local"
        || source.machine_id == state.config().machine_id
        || source.name.is_empty()
        || !matches!(source.transport.as_str(), "direct" | "tailnet")
        || source
            .url
            .as_deref()
            .is_some_and(|url| !valid_transport_url(url, &source.transport))
    {
        return (StatusCode::BAD_REQUEST, "invalid pairing source").into_response();
    }
    let route = source.url.as_deref().filter(|_| source.kind == "hub");
    let node_id = if source.transport == "tailnet" {
        let Some(id) = claim_node(&state, &headers, route).await else {
            return UNVERIFIED.into_response();
        };
        id
    } else if host_name(&headers).is_some_and(|host| state.tailnet_host_allowed(host)) {
        // A Serve caller cannot opt out of the binding by labeling a
        // Tailnet pairing as a direct LAN pairing.
        return UNVERIFIED.into_response();
    } else {
        String::new()
    };
    let _direct = if source.transport == "tailnet" {
        let lock = state.tailnet_lock.lock().await;
        if !state.config().tailnet.enabled
            || state.tailnet_status().verified_node(&node_id).is_none()
        {
            return UNVERIFIED.into_response();
        }
        Some(lock)
    } else {
        None
    };
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    if route.is_some()
        && source.transport == "tailnet"
        && let Err(error) = crate::fleet::check_pairing(&state)
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    let claim = match state
        .pairing
        .claim_bound(body.code.trim(), &source, &node_id, |token| {
            upsert_pair_route(&state, &source, token, &node_id)
        }) {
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
    if let Err(error) = state.pairing.available() {
        return (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response();
    }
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
    let Some(node_id) = pairing_node(&state, &transport, target_url).await else {
        return UNVERIFIED.into_response();
    };
    if transport == "tailnet" {
        let _guard = state.pairing_lock.lock().expect("pairing operation");
        if let Err(error) = crate::fleet::check_pairing(&state) {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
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
    if crate::util::validate_module_id(machine_id).is_err()
        || machine_id == "local"
        || machine_id == config.machine_id
    {
        return (
            StatusCode::BAD_GATEWAY,
            "target returned an invalid machine id",
        )
            .into_response();
    }
    let Some(name) = target.get("name").and_then(Value::as_str) else {
        return (StatusCode::BAD_GATEWAY, "target returned no machine name").into_response();
    };
    let Some(token) = value.get("token").and_then(Value::as_str) else {
        return (StatusCode::BAD_GATEWAY, "target returned no pair token").into_response();
    };
    if source.transport == "tailnet"
        && (target["tailnet_node_id"].as_str() != Some(node_id.as_str())
            || pairing_node(&state, &source.transport, target_url)
                .await
                .as_ref()
                != Some(&node_id))
    {
        return UNVERIFIED.into_response();
    }
    let _direct = if source.transport == "tailnet" {
        let lock = state.tailnet_lock.lock().await;
        if !state.config().tailnet.enabled
            || !state
                .tailnet_status()
                .node_for_url(target_url)
                .is_some_and(|node| node.node_id == node_id && node.online)
        {
            return UNVERIFIED.into_response();
        }
        Some(lock)
    } else {
        None
    };
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    if crate::pairing::current_access().is_some_and(|lease| !lease.valid()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let destination = PairingSource {
        machine_id: machine_id.to_string(),
        name: name.to_string(),
        kind: "hub".into(),
        transport: source.transport.clone(),
        url: Some(target_url.to_string()),
    };
    if let Err(error) = state
        .pairing
        .register_bound(&destination, token, &node_id, |token| {
            upsert_pair_route(&state, &destination, token, &node_id)
        })
    {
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
    let result = if query.rotate {
        state
            .pairing
            .revoke_all_for_rotation(state.config().peer_token())
    } else {
        state.pairing.revoke_all()
    };
    match result {
        Ok(revoked) => {
            if let Err(error) = state.update_config(|config| {
                config.peers.retain(|peer| !peer.is_pair_route());
                if query.rotate {
                    config.peer_token = Some(uuid::Uuid::new_v4().simple().to_string());
                }
            }) {
                tracing::warn!(%error, "could not save configuration after revoking all devices");
                for peer in state.config().peers.iter().filter(|p| p.is_pair_route()) {
                    state.pairing.route_cleanup_failed(&peer.machine_id);
                }
                let message = if query.rotate {
                    "Paired access blocked. The shared secret was not rotated. Fix storage and retry rotate-peer."
                } else {
                    "Paired access blocked. Fix storage and retry removing saved routes."
                };
                return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response();
            }
            state.audit("pairing.revoke_all", json!({ "revoked": revoked }));
            Json(json!({ "ok": true, "revoked": revoked })).into_response()
        }
        Err(error) if query.rotate => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Shared secret not rotated. {error}"),
        )
            .into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

pub(super) async fn pairing_list(State(state): State<Arc<AppState>>) -> Response {
    if let Err(error) = state.pairing.available() {
        return (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response();
    }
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
    if !state.pairing.can_revoke(machine_id, revision) {
        return (
            StatusCode::CONFLICT,
            "Pairing changed. Refresh and review the device again.",
        )
            .into_response();
    }
    if let Err(error) = state.pairing.revoke(machine_id) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    if let Err(error) = state.update_config_if(
        |config| {
            config
                .peers
                .iter()
                .any(|peer| peer.machine_id == machine_id && peer.is_pair_route())
        },
        |config| {
            config
                .peers
                .retain(|peer| !(peer.machine_id == machine_id && peer.is_pair_route()));
        },
    ) {
        tracing::warn!(%error, "could not remove revoked pairing route");
        state.pairing.route_cleanup_failed(machine_id);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Access blocked. Fix storage and retry revocation to remove the saved route.",
        )
            .into_response();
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
    let _direct = if state
        .pairing
        .peer_lease(token)
        .is_some_and(|lease| lease.tailnet_node_id.is_some())
    {
        Some(state.tailnet_lock.lock().await)
    } else {
        None
    };
    if !token_allowed(&state, &headers, token).await {
        return UNVERIFIED.into_response();
    }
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
    source: &PairingSource,
    token: &str,
    tailnet_node_id: &str,
) -> anyhow::Result<()> {
    let machine_id = source.machine_id.as_str();
    let name = source.name.as_str();
    let url = source.url.as_deref().filter(|_| source.kind == "hub");
    let transport = match source.transport.as_str() {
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
    let previous = if transport == PeerTransport::Tailnet && url.is_some() {
        let previous = state.fleet_peers();
        crate::fleet::rebind(state, machine_id, tailnet_node_id, name)?;
        Some(previous)
    } else {
        None
    };
    let result = state.update_config(|config| {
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
            tailnet_node_id: tailnet_node_id.to_string(),
        });
    });
    if let Some(previous) = previous {
        if let Err(error) = &result
            && let Err(rollback) = crate::fleet::publish(state, previous)
        {
            state
                .fleet_verified
                .store(false, std::sync::atomic::Ordering::Release);
            state.withdraw_native_sessions(&state.tailnet_status());
            anyhow::bail!("{error}; restoring Tailnet bindings failed: {rollback}");
        }
        state.withdraw_native_sessions(&state.tailnet_status());
    }
    result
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
