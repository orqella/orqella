use super::*;

fn local_status_value(state: &AppState) -> Value {
    let config = state.config();
    let shell = crate::shells::resolve(&state.paths, &config);
    json!({
        "active": shell.to_json(),
        "update": crate::shells::read_update_status(&state.paths),
        "config": {
            "auto_check": config.shell.auto_check,
            "auto_apply": config.shell.auto_apply,
            "repository": config.shell.repository,
            "public_key_configured": crate::shells::shell_key_configured(&config),
        },
    })
}

pub(super) async fn status(State(state): State<Arc<AppState>>) -> Response {
    Json(local_status_value(&state)).into_response()
}

pub(super) async fn check(State(state): State<Arc<AppState>>) -> Response {
    let _guard = state.shell_lock.lock().await;
    let config = state.config();
    match crate::shells::check_remote(&state.index_client, &config, &state.paths).await {
        Ok(update) => Json(json!({ "ok": true, "update": update })).into_response(),
        Err(error) => Json(json!({ "ok": false, "error": format!("{error:#}") })).into_response(),
    }
}

async fn apply_local(
    state: &AppState,
    config: &crate::config::Config,
) -> Result<crate::shells::ShellManifest> {
    crate::shells::apply_remote(&state.index_client, config, &state.paths).await
}

async fn apply_node_inner(state: &AppState, node: &str) -> Value {
    let config = state.config();
    if node == "local" {
        return match apply_local(state, &config).await {
            Ok(manifest) => json!({
                "node": "local",
                "ok": true,
                "action": "installed",
                "shell": manifest,
            }),
            Err(error) => {
                tracing::warn!(%error, "shell update failed on this machine");
                json!({
                    "node": "local",
                    "ok": false,
                    "action": "failed",
                    "error": format!("{error:#}"),
                })
            }
        };
    }
    let Some(peer) = state.resolve_peer(node) else {
        tracing::warn!(node, "shell update skipped: unknown machine");
        return json!({
            "node": node,
            "ok": false,
            "action": "failed",
            "error": format!("unknown machine: {node}"),
        });
    };
    fetch_peer_shell_apply(state, &peer).await
}

pub(super) async fn apply_all(State(state): State<Arc<AppState>>) -> Response {
    let _guard = state.shell_lock.lock().await;
    let local = apply_node_inner(&state, "local").await;
    let peers = state.machine_peers();
    let results = futures_util::future::join_all(
        peers
            .iter()
            .map(|peer| fetch_peer_shell_apply(&state, peer)),
    )
    .await;
    Json(json!({ "local": local, "peers": results })).into_response()
}

pub(super) async fn apply_node(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
) -> Response {
    let _guard = state.shell_lock.lock().await;
    Json(apply_node_inner(&state, &node).await).into_response()
}

pub(super) async fn peer_status(State(state): State<Arc<AppState>>) -> Response {
    let peers = state.machine_peers();
    let statuses = futures_util::future::join_all(
        peers
            .iter()
            .map(|peer| fetch_peer_shell_status(&state, peer)),
    )
    .await;
    Json(statuses).into_response()
}

pub(super) async fn peer_status_endpoint(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    Json(local_status_value(&state)).into_response()
}

pub(super) async fn peer_apply(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    let Ok(_guard) = state.shell_lock.try_lock() else {
        return (
            StatusCode::CONFLICT,
            "a shell update is already running on this machine",
        )
            .into_response();
    };
    let config = state.config();
    match apply_local(&state, &config).await {
        Ok(manifest) => Json(json!({ "ok": true, "shell": manifest })).into_response(),
        Err(error) => {
            tracing::warn!(%error, "remote-requested shell update failed on this machine");
            Json(json!({ "ok": false, "error": format!("{error:#}") })).into_response()
        }
    }
}

async fn fetch_peer_shell_status(state: &AppState, peer: &crate::config::PeerConfig) -> Value {
    let Some(url) = state.peer_url(peer) else {
        return json!({
            "id": peer.id,
            "name": peer.name,
            "ok": false,
            "error": "peer has no reachable URL",
        });
    };
    let target = format!("{}/api/v1/peer/shell/status", url.trim_end_matches('/'));
    match state
        .client
        .get(target)
        .header("X-Orqella-Peer-Token", &peer.token)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            let value = serde_json::from_str::<Value>(&body).unwrap_or_else(|_| {
                if status == StatusCode::NOT_FOUND {
                    json!({ "error": "peer is running an older Orqella build without shell bundle support" })
                } else {
                    json!({ "error": body })
                }
            });
            json!({ "id": peer.id, "name": peer.name, "ok": status.is_success(), "result": value })
        }
        Err(error) => {
            json!({ "id": peer.id, "name": peer.name, "ok": false, "error": error.to_string() })
        }
    }
}

async fn fetch_peer_shell_apply(state: &AppState, peer: &crate::config::PeerConfig) -> Value {
    let Some(url) = state.peer_url(peer) else {
        tracing::warn!(peer = %peer.name, "shell update skipped: peer has no reachable URL");
        return json!({
            "id": peer.id,
            "name": peer.name,
            "ok": false,
            "action": "failed",
            "error": "peer has no reachable URL",
        });
    };
    let target = format!("{}/api/v1/peer/shell/apply", url.trim_end_matches('/'));
    match state
        .client
        .post(target)
        .header("X-Orqella-Peer-Token", &peer.token)
        .header("Content-Type", "application/json")
        .body("{}")
        .timeout(std::time::Duration::from_secs(180))
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            let value = serde_json::from_str::<Value>(&body).unwrap_or_else(|_| {
                if status == StatusCode::NOT_FOUND {
                    json!({ "ok": false, "error": "peer is running an older Orqella build without shell bundle support" })
                } else {
                    json!({ "ok": false, "error": body })
                }
            });
            let ok =
                status.is_success() && value.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let error = value
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string);
            if !ok {
                tracing::warn!(
                    peer = %peer.name,
                    %status,
                    error = error.as_deref().unwrap_or("peer did not report an error"),
                    "shell update failed on a peer"
                );
            }
            json!({
                "id": peer.id,
                "name": peer.name,
                "ok": ok,
                "action": if ok { "installed" } else { "failed" },
                "error": error,
                "result": value,
            })
        }
        Err(error) => {
            tracing::warn!(peer = %peer.name, %error, "could not reach a peer for a shell update");
            json!({
                "id": peer.id,
                "name": peer.name,
                "ok": false,
                "action": "failed",
                "error": error.to_string(),
            })
        }
    }
}
