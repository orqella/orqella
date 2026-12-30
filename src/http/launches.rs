//! Translate a peer-relative launch into a hub-owned destination. Only the
//! authenticated peer API handles identity checks; no names or UI hints.
use super::rpc::RpcRequest;
use super::*;
use crate::config::PeerConfig;

pub(super) fn checked_path(path: Option<&str>) -> Result<String> {
    let clean = safe_app_path(path);
    if clean != path.unwrap_or_default() {
        bail!("invalid app path");
    }
    Ok(clean)
}

pub(super) fn route(state: &AppState, id: &str) -> Result<PeerConfig> {
    util::validate_module_id(id)?;
    let peer = state.resolve_peer(id).context("unknown launch target")?;
    let machine = peer.effective_machine_id();
    if machine == "local"
        || machine == state.config().machine_id
        || state
            .routes_for_machine(id)
            .iter()
            .any(|p| p.effective_machine_id() != machine)
    {
        bail!("ambiguous launch target");
    }
    Ok(peer)
}

async fn lookup(state: &AppState, peer: &PeerConfig, node: &str, cached: bool) -> Result<String> {
    util::validate_module_id(node)?;
    let lease = state.destination_lease(peer)?;
    let url = state.peer_url(peer).context("no launch route")?;
    let request = state.client.get(format!(
        "{}/api/v1/peer/launch-target/{node}{}",
        url.trim_end_matches('/'),
        if cached { "/cached" } else { "" }
    ));
    let mut response = peers::with_auth(request, peer)
        .timeout(Duration::from_secs(if node == "local" { 4 } else { 7 }))
        .send()
        .await?
        .error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > 1024 {
            bail!("invalid machine response");
        }
        bytes.extend_from_slice(&chunk);
    }
    let body: Value = serde_json::from_slice(&bytes)?;
    if lease.is_some_and(|lease| !lease.valid()) || !same_route(state, &peer.id, peer) {
        bail!("launch route changed");
    }
    let id = body["machine_id"].as_str().context("missing machine ID")?;
    util::validate_module_id(id)?;
    if id == "local" {
        bail!("relative machine ID");
    }
    Ok(id.to_owned())
}

pub(super) async fn verified_machine(state: &AppState, id: &str) -> Result<String> {
    let peer = route(state, id)?;
    let live = lookup(state, &peer, "local", false).await?;
    if live != peer.effective_machine_id() || !same_route(state, id, &peer) {
        bail!("launch target changed");
    }
    Ok(live)
}

pub(super) fn same_route(state: &AppState, id: &str, peer: &PeerConfig) -> bool {
    route(state, id).is_ok_and(|current| {
        current.effective_machine_id() == peer.effective_machine_id()
            && current.url == peer.url
            && current.transport == peer.transport
            && current.token == peer.token
            && current.tailnet_node_id == peer.tailnet_node_id
    })
}

// A remote query makes at most one further request, always to `local`.
pub(super) async fn identity(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let id = if node == "local" {
        state.config().machine_id.clone()
    } else if let Ok(id) = verified_machine(&state, &node).await {
        id
    } else {
        return StatusCode::CONFLICT.into_response();
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"machine_id": id})),
    )
        .into_response()
}

fn cached_route(state: &AppState, node: &str) -> Result<PeerConfig> {
    let peer = route(state, node)?;
    state
        .verified_interfaces(&peer)
        .context("unverified route")?;
    Ok(peer)
}

/// Only an unreachable destination permits a cached answer. An explicit
/// denial, changed identity or unsupported peer is not evidence of sleep.
pub(super) async fn wake_destination(state: &AppState, node: &str) -> Result<(PeerConfig, bool)> {
    let peer = cached_route(state, node)?;
    let online = match lookup(state, &peer, "local", false).await {
        Ok(id) if id == peer.effective_machine_id() => true,
        Err(error)
            if error
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_connect() || e.is_timeout()) =>
        {
            false
        }
        _ => bail!("cannot verify wake destination"),
    };
    if !same_route(state, node, &peer) || state.verified_interfaces(&peer).is_none() {
        bail!("wake route changed");
    }
    Ok((peer, online))
}

async fn sleeping_route(state: &AppState, node: &str) -> Result<PeerConfig> {
    let (peer, online) = wake_destination(state, node).await?;
    if online {
        bail!("not a verified sleeping machine");
    }
    Ok(peer)
}

pub(super) async fn verified_after_wake(state: &AppState, peer: &PeerConfig) -> bool {
    same_route(state, &peer.id, peer)
        && verified_machine(state, &peer.id)
            .await
            .is_ok_and(|id| id == peer.effective_machine_id())
}

/// The caller only learns a stable ID. Never export LAN addresses or the
/// route binding to the initiating dashboard or another machine.
pub(super) async fn cached_identity(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(peer) = sleeping_route(&state, &node).await else {
        return StatusCode::CONFLICT.into_response();
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"machine_id": peer.effective_machine_id()})),
    )
        .into_response()
}

async fn live_target(state: &AppState, owner: &PeerConfig, requested: &str) -> Result<String> {
    if requested == "local" {
        return Ok(owner.effective_machine_id().to_owned());
    }
    let id = lookup(state, owner, requested, false).await?;
    if id == state.config().machine_id {
        if state.resolve_peer(&id).is_some() {
            bail!("ambiguous hub identity");
        }
        return Ok("local".to_owned());
    }
    if verified_machine(state, &id).await? != id || !same_route(state, &owner.id, owner) {
        bail!("inconsistent launch target");
    }
    Ok(id)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ModuleTarget {
    Resolve { node: String },
    PrepareWake { node: String },
    Wake { node: String, expected: String },
}

/// Peer-relative navigation. Only `wake` has a side effect. Preparing and
/// starting it both require the same cached machine on two current routes.
/// A cached result is never a destination for an actual document.
pub(super) async fn module_target(
    State(state): State<Arc<AppState>>,
    Path(owner_id): Path<String>,
    Json(request): Json<ModuleTarget>,
) -> Response {
    let conflict = || {
        (
            StatusCode::CONFLICT,
            "Cannot verify the destination. Select the machine manually.",
        )
            .into_response()
    };
    let Ok(owner) = route(&state, &owner_id) else {
        return conflict();
    };
    if owner.effective_machine_id() != owner_id {
        return conflict();
    }
    let (node, expected) = match request {
        ModuleTarget::Resolve { node } => {
            return match live_target(&state, &owner, &node).await {
                Ok(id) => Json(json!({"node":id,"live":true})).into_response(),
                Err(_) => conflict(),
            };
        }
        ModuleTarget::PrepareWake { node } => (node, None),
        ModuleTarget::Wake { node, expected } => (node, Some(expected)),
    };
    let Ok(id) = lookup(&state, &owner, &node, true).await else {
        return conflict();
    };
    let Ok(peer) = sleeping_route(&state, &id).await else {
        return conflict();
    };
    if peer.effective_machine_id() != id
        || id == owner.effective_machine_id()
        || !same_route(&state, &owner.id, &owner)
    {
        return conflict();
    }
    let Some(expected) = expected else {
        return Json(json!({"node":id,"live":false})).into_response();
    };
    if expected != id {
        return conflict();
    }
    wake_route(state, peer).await
}

pub(super) struct Destination {
    requested: String,
    resolved: String,
}

impl Destination {
    pub(super) async fn for_rpc(
        state: &AppState,
        owner: &PeerConfig,
        body: &RpcRequest,
    ) -> Result<Option<Self>> {
        let params = match body.method.as_str() {
            "app.open" | "proxy.status" => &body.params,
            "hooks.run"
                if body.params["name"] == "conversation.open"
                    || (body.params["name"] == "agent.prompt"
                        && body.params["params"]["open"] == true) =>
            {
                &body.params["params"]
            }
            _ => return Ok(None),
        };
        if params.get("node").is_some_and(|node| !node.is_string()) {
            bail!("invalid launch target");
        }
        let requested = node_from_params(params);
        let resolved = live_target(state, owner, &requested).await?;
        Ok(Some(Self {
            requested,
            resolved,
        }))
    }

    fn app(&self, state: &AppState, app: &mut Value, mount: &str) -> Result<()> {
        if app["node"] != self.requested || app["mount"] != mount {
            bail!("mismatched app launch");
        }
        let url = app_url_for_node(state, mount, &self.resolved).context("missing app host")?;
        let base = url::Url::parse(&url)?;
        let template = checked_path(app.get("path_template").unwrap_or(&app["path"]).as_str())?;
        let key =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(url.trim_end_matches('/'));
        *app = json!({
            "node": self.resolved, "mount": mount, "remote": self.resolved != "local",
            "host": base.host_str(), "url": url, "title": app["title"].as_str().unwrap_or(mount),
            "path": template.replace("{server_key}", &key), "path_template": template,
            "handoff": checked_path(app["handoff"].as_str())?,
        });
        Ok(())
    }

    pub(super) fn project(
        &self,
        state: &AppState,
        body: &RpcRequest,
        result: &mut Value,
    ) -> Result<()> {
        let mount = body.params["mount"].as_str().unwrap_or_default();
        match body.method.as_str() {
            "app.open" => self.app(state, result, mount)?,
            "proxy.status" => {
                let url = app_url_for_node(state, mount, &self.resolved).unwrap_or_default();
                result["node"] = json!(self.resolved);
                result["remote"] = json!(self.resolved != "local");
                result["host"] = json!(
                    url::Url::parse(&url)
                        .ok()
                        .and_then(|u| u.host_str().map(String::from))
                );
                result["url"] = json!(url);
            }
            "hooks.run" => {
                if let Some(open) = result.get_mut("open") {
                    if let Some(app) = open.get_mut("app") {
                        let mount = app["mount"].as_str().context("missing mount")?.to_string();
                        self.app(state, app, &mount)?;
                    } else if open.get("module").is_some() {
                        if open["node"] != self.requested {
                            bail!("mismatched viewer target");
                        }
                        open["node"] = json!(self.resolved);
                    }
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}
