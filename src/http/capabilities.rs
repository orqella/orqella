//! Transport support only. Never forward peer configuration, credentials,
//! module data, selection or arbitrary fields from another daemon.
use super::*;
use crate::shells;

pub(super) const APP_SOCKET: &str = "apps.ws.accepted";

#[derive(Serialize, Deserialize)]
struct Support {
    api: String,
    sdk: u32,
    broker: u32,
    dashboard_document: u32,
    features: Vec<String>,
}

fn local() -> Support {
    Support {
        api: shells::API_VERSION.into(),
        sdk: shells::SDK_PROTOCOL,
        broker: shells::BROKER_PROTOCOL,
        dashboard_document: shells::DASHBOARD_DOCUMENT_VERSION,
        features: [
            #[cfg(feature = "private-route")]
            "private.enrollment",
            #[cfg(feature = "private-route")]
            "private.turn.tcp",
            #[cfg(feature = "private-route")]
            "private.discovery.https",
            #[cfg(feature = "private-route")]
            "private.relay.pair",
            #[cfg(all(feature = "private-route", target_os = "linux"))]
            "private.invitation",
            "modules.surfaces",
            "modules.lifecycle",
            "modules.lifecycle.release-review",
            "modules.index.sources",
            "modules.rpc",
            "modules.permissions",
            "modules.permissions.reviewed",
            "modules.permissions.live",
            "modules.permissions.watch",
            "modules.surfaces.resume",
            "modules.instances",
            "modules.agent.owned-jobs",
            "modules.config.checked",
            "modules.downloads",
            "modules.ws",
            "modules.launch-target",
            "modules.launch-target.cached",
            APP_SOCKET,
            "fs.dirs",
            "build.jobs",
            "build.workshop",
            "dashboards.sync",
            "dashboards.sync.checked",
            "dashboards.sync.fleet",
            "dashboards.copy.review",
            "shell.status",
            "updates.reviewed",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
    }
}

pub(super) fn platform() -> Value {
    json!({
        "bundle_schema": shells::BUNDLE_SCHEMA, "adapter": 1,
        "profiles": ["core", "modules", "overview", "settings", "apps", "remote",
            "workspace", "build", "administration", "fleet", "connect-shared-origin"],
        "local": local(),
        "features": ["targets.capabilities", "targets.wake.verified", "shell.products", "shell.recovery", "shell.document", "apps.access", "apps.handoff", "modules.navigation.checked", "modules.instances",
            "shell.focus", "modules.page-continuity", "shell.product-updates", "updates.reviewed", "config.agent.checked", "config.theme.checked", "pairing.disconnect", "dashboards.layouts", "dashboards.initial-layouts",
            "dashboards.sync.checked", "dashboards.sync.retry", "dashboards.sync.fleet", "dashboards.copy.review", "dashboards.recents", "ecosystem.pins", "config.theme.preview"],
    })
}

pub(super) async fn peer(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(local())).into_response()
}

async fn remote(
    state: &AppState,
    peer: &crate::config::PeerConfig,
) -> Result<Support, (StatusCode, &'static str)> {
    // Discovery must not wake a sleeping machine, start a job or perform
    // a trial write. An older daemon's missing discovery endpoint tells us
    // nothing about the other operations it might implement.
    let offline = (StatusCode::BAD_GATEWAY, "target_unavailable");
    let invalid = (StatusCode::BAD_GATEWAY, "invalid_target_response");
    let lease = state.destination_lease(peer).map_err(|_| offline)?;
    let url = state.peer_url(peer).ok_or(offline)?;
    let request = state.client.get(format!(
        "{}/api/v1/peer/capabilities",
        url.trim_end_matches('/')
    ));
    let mut response = peers::with_auth(request, peer)
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                (StatusCode::BAD_GATEWAY, "target_timeout")
            } else {
                offline
            }
        })?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => {
            return Err((StatusCode::OK, "unknown"));
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            return Err((StatusCode::FORBIDDEN, "target_unauthorized"));
        }
        _ => return Err(offline),
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| offline)? {
        if bytes.len() + chunk.len() > 16384 {
            return Err(invalid);
        }
        bytes.extend_from_slice(&chunk);
    }
    let mut support: Support = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
    if lease.is_some_and(|lease| !lease.valid()) || !launches::same_route(state, &peer.id, peer) {
        return Err(offline);
    }
    if support.api.len() > 24
        || support.api.split('.').count() != 2
        || !support
            .api
            .split('.')
            .all(|s| s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u32>().is_ok())
    {
        return Err(invalid);
    }
    let known = local().features;
    // Feature names alone cannot authorize a 1.x request on another major.
    if !support.api.starts_with("1.") {
        support.features.clear();
    }
    support.features.retain(|feature| known.contains(feature));
    support.features.sort();
    support.features.dedup();
    Ok(support)
}

pub(super) async fn supports(
    state: &AppState,
    peer: &crate::config::PeerConfig,
    feature: &str,
) -> Result<bool> {
    match remote(state, peer).await {
        Ok(support) => Ok(support.features.iter().any(|f| f == feature)),
        Err((StatusCode::OK, _)) => Ok(false),
        Err((_, reason)) => bail!("{reason}"),
    }
}

pub(super) async fn target(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
) -> Response {
    let result = if node == "local" {
        Ok(local())
    } else if let Some(peer) = state.resolve_peer(&node).filter(|peer| peer.id == node) {
        remote(&state, &peer).await
    } else {
        Err((StatusCode::NOT_FOUND, "unknown_target"))
    };
    let (status, body) = match result {
        Ok(support) => (
            StatusCode::OK,
            json!({"node": node, "state": "known", "support": support}),
        ),
        Err((StatusCode::OK, _)) => (
            StatusCode::OK,
            json!({"node": node, "state": "unknown", "support": null}),
        ),
        Err((status, code)) => (status, json!({"node": node, "code": code, "error": code})),
    };
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}
