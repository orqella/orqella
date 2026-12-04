use super::*;

pub(super) async fn tailnet_status(State(state): State<Arc<AppState>>) -> Response {
    Json(state.tailnet_status()).into_response()
}

pub(super) async fn tailnet_peers(State(state): State<Arc<AppState>>) -> Response {
    Json(state.tailnet_status().peers).into_response()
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
        tracing::warn!(%error, "could not remove Orqella Tailscale Serve entry");
    }
    state.stop_tailnet();
    if let Err(error) = state.update_config(|config| {
        config.tailnet.enabled = false;
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    Json(state.tailnet_status()).into_response()
}
