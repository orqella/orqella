use super::*;

pub(super) async fn peer_ping(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    Json(json!({ "ok": true })).into_response()
}

pub(super) async fn peer_info(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    Json(json!({
        "id": "local",
        "machine_id": state.config().machine_id,
        "name": local_name(),
        "version": env!("CARGO_PKG_VERSION"),
        "dashboard": state.config().server.dashboard,
        "modules": state.modules.summaries(),
    }))
    .into_response()
}

pub(super) async fn peer_system(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    let _ = state;
    match metrics::snapshot_async().await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("metrics unavailable: {error}"),
        )
            .into_response(),
    }
}

pub(super) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in left.iter().zip(right) {
        difference |= left ^ right;
    }
    difference == 0
}

fn peer_identity(token: &str, source: &str, expected: &str) -> Option<String> {
    if expected.is_empty() || !constant_time_eq(token.as_bytes(), expected.as_bytes()) {
        return None;
    }
    Some(source.to_string())
}

/// Verify a Direct-pair token. The token itself identifies the paired machine,
/// so a token-only `/peer/ping` request works.
pub(super) fn peer_source_machine(state: &AppState, headers: &HeaderMap) -> Option<String> {
    if let Some(node_id) = headers
        .get("x-orqella-fleet-node")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        // Set only by the fleet middleware after Serve identity verification.
        return Some(node_id.to_string());
    }
    let token = headers
        .get("x-orqella-peer-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if token.is_empty() {
        return None;
    }
    if let Some(machine_id) = state.pairing.verify_peer_token(token) {
        return Some(machine_id);
    }
    let source = headers
        .get("x-orqella-source-machine")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    peer_identity(token, source, state.config().peer_token())
}

pub(super) fn peer_authorized(state: &AppState, headers: &HeaderMap) -> bool {
    peer_source_machine(state, headers).is_some()
}

pub(super) async fn audit(State(state): State<Arc<AppState>>) -> Response {
    if !state.config().audit.enabled {
        return Json(json!({ "enabled": false, "events": [] })).into_response();
    }
    let path = state.paths.data_dir.join("audit.jsonl");
    let mut events: Vec<Value> = std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    events.reverse();
    events.truncate(200);
    Json(json!({ "enabled": true, "events": events })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_identity_requires_the_local_secret() {
        assert_eq!(
            peer_identity("target-secret", "source-device", "target-secret"),
            Some("source-device".to_string())
        );
        assert_eq!(
            peer_identity("wrong", "source-device", "target-secret"),
            None
        );
        assert_eq!(
            peer_identity("target-secret", "", "target-secret"),
            Some(String::new())
        );
        assert_eq!(peer_identity("target-secret", "source", ""), None);
    }
}
