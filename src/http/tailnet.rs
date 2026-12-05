use super::*;

pub(super) async fn tailnet_status(State(state): State<Arc<AppState>>) -> Response {
    Json(state.tailnet_status()).into_response()
}

pub(super) async fn tailnet_peers(State(state): State<Arc<AppState>>) -> Response {
    Json(state.tailnet_status().peers).into_response()
}

#[derive(Deserialize)]
pub(super) struct IdentityQuery {
    #[serde(default)]
    ip: Option<String>,
}

/// Resolve the browser/node identity behind a request. This is informational:
/// authorization still comes from Tailscale ACLs and the local session model.
/// Serve supplies `Tailscale-User-*` headers and `X-Forwarded-For`; the query
/// parameter is useful for the browser spike, which already knows its own
/// tailnet address from the netmap.
pub(super) async fn tailnet_identity(
    headers: HeaderMap,
    Query(query): Query<IdentityQuery>,
) -> Response {
    let forwarded = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let requested_ip = query
        .ip
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let (Some(requested), Some(forwarded)) = (requested_ip, forwarded)
        && requested != forwarded
    {
        return (
            StatusCode::BAD_REQUEST,
            "ip must match the request's forwarded tailnet address",
        )
            .into_response();
    }
    let source_ip = forwarded.or(requested_ip);
    let serve_login = headers
        .get("tailscale-user-login")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let serve_name = headers
        .get("tailscale-user-name")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let Some(source_ip) = source_ip else {
        return (
            StatusCode::BAD_REQUEST,
            "an ip query parameter or X-Forwarded-For header is required",
        )
            .into_response();
    };
    if source_ip.parse::<std::net::IpAddr>().is_err() {
        return (StatusCode::BAD_REQUEST, "invalid IP address").into_response();
    }
    let identity = match crate::tailnet::whois(source_ip).await {
        Ok(identity) => identity,
        Err(error) => {
            return Json(json!({
                "source_ip": source_ip,
                "serve_login": serve_login,
                "serve_name": serve_name,
                "identity": null,
                "error": format!("{error:#}"),
            }))
            .into_response();
        }
    };
    Json(json!({
        "source_ip": source_ip,
        "serve_login": serve_login,
        "serve_name": serve_name,
        "identity": identity,
    }))
    .into_response()
}

pub(super) async fn tailnet_enable(State(state): State<Arc<AppState>>) -> Response {
    if let Err(error) = state.update_config(|config| {
        config.tailnet.enabled = true;
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    state.start_tailnet().await;
    Json(state.tailnet_status()).into_response()
}

pub(super) async fn tailnet_disable(State(state): State<Arc<AppState>>) -> Response {
    let link = state.link.read().expect("link lock").clone();
    if let Some(link) = link {
        match tokio::time::timeout(std::time::Duration::from_secs(3), link.clear_hub_origin()).await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, "could not clear the Link hub origin before disabling Direct")
            }
            Err(_) => {
                tracing::warn!("timed out clearing the Link hub origin before disabling Direct")
            }
        }
    }
    let manager = state.tailnet.read().expect("tailnet lock").clone();
    if let Some(manager) = manager
        && let Err(error) = manager.disable_serve(&state).await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not remove Orqella's Tailscale Serve entry: {error:#}"),
        )
            .into_response();
    }
    if let Err(error) = state.update_config(|config| {
        config.tailnet.enabled = false;
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    state.stop_tailnet();
    if let Some(link) = state.link.read().expect("link lock").clone() {
        link.set_hub_origin("", false);
    }
    Json(state.tailnet_status()).into_response()
}
