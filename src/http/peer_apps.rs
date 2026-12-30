//! A private browser's app label covers both hops. A checked dial has its
//! own peer URL: an older peer cannot silently ignore a condition header.
use super::*;
use crate::config::{PeerConfig, PeerTransport};
use crate::private_route::{AppTarget, app_target};
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Lookup {
    node: String,
    mount: String,
    host: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Description {
    version: u8,
    machine: String,
    mount: String,
    target: String,
    websocket: bool,
}

fn digest(fields: impl Serialize) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(&fields).expect("app identity"),
    ))
}

fn pin(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Description {
    fn local(config: &Config, mount: &str) -> Option<Self> {
        let proxy = config.proxy(mount)?;
        Some(Self {
            version: 1,
            machine: config.machine_id.clone(),
            mount: mount.into(),
            target: app_target(proxy)?,
            websocket: proxy.websocket,
        })
    }
    fn pin(&self) -> String {
        digest(("orqella/peer-app/1", self))
    }
}

pub(super) async fn describe(
    State(state): State<Arc<AppState>>,
    Path(mount): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match Description::local(&state.config(), &mount) {
        Some(row) => ([(header::CACHE_CONTROL, "no-store")], Json(row)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

// Never select an alternate route or derive a public label from a secret.
fn route_pin(state: &AppState, peer: &PeerConfig, node: &str, mount: &str) -> Option<String> {
    let origin = peer.url.as_deref()?;
    let url = url::Url::parse(origin).ok()?;
    if url.scheme() != "https"
        || origin.trim_end_matches('/') != url.origin().ascii_serialization()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || node != peer.effective_machine_id()
        || node == "local"
        || (peer.transport != PeerTransport::Tailnet && peer.token.trim().is_empty())
        || !launches::same_route(state, node, peer)
    {
        return None;
    }
    let lease = state.destination_lease(peer).ok()?;
    Some(digest((
        "orqella/peer-route/1",
        node,
        mount,
        origin,
        peer.transport,
        &peer.tailnet_node_id,
        lease.map(|l| l.id),
    )))
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Checked {
    route: String,
    destination: String,
}

impl Checked {
    pub(super) fn prefix(
        &self,
        state: &AppState,
        peer: &PeerConfig,
        node: &str,
        mount: &str,
    ) -> Option<String> {
        (self.route == route_pin(state, peer, node, mount)?)
            .then(|| format!("checked/{}/p", self.destination))
    }
}

pub(crate) fn check(
    state: &AppState,
    node: &str,
    mount: &str,
    expected: &HeaderValue,
) -> Option<Checked> {
    let (route, destination) = expected.to_str().ok()?.split_once('.')?;
    if !pin(route)
        || !pin(destination)
        || route != route_pin(state, &launches::route(state, node).ok()?, node, mount)?
    {
        return None;
    }
    Some(Checked {
        route: route.into(),
        destination: destination.into(),
    })
}

pub(super) async fn resolve(
    State(state): State<Arc<AppState>>,
    Json(input): Json<Lookup>,
) -> Result<Response, StatusCode> {
    let Lookup { node, mount, host } = input;
    let caller = crate::pairing::current_access().ok_or(StatusCode::FORBIDDEN)?;
    if !matches!(&caller, AccessLease::Session { pair: Some(pair), .. } if pair.private_route)
        || !caller.valid()
        || !crate::private_route::permits(Some(&caller))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let denied = StatusCode::PRECONDITION_FAILED;
    if node == "local"
        || !valid_host_label(&mount)
        || !valid_host_label(&node)
        || app_url_for_node(&state, &mount, &node)
            .and_then(|url| url::Url::parse(&url).ok())
            .is_none_or(|url| url.host_str() != Some(&host))
    {
        return Err(denied);
    }
    let peer = launches::route(&state, &node).map_err(|_| denied)?;
    let route = route_pin(&state, &peer, &node, &mount).ok_or(denied)?;
    let lease = state.destination_lease(&peer).map_err(|_| denied)?;
    let url = peer.url.as_deref().ok_or(denied)?.trim_end_matches('/');
    // Only the peer's own credentials go on this bounded, read-only probe.
    let probe = async {
        let request = state
            .client
            .get(format!("{url}/api/v1/peer/app-target/{mount}"));
        let mut response = peers::with_auth(request, &peer)
            .timeout(Duration::from_secs(4))
            .send()
            .await
            .ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if data.len() + chunk.len() > 1024 {
                return None;
            }
            data.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Description>(&data).ok()
    };
    let row = tokio::select! {
        biased;
        _ = caller.clone().revoked() => return Err(StatusCode::FORBIDDEN),
        _ = access_revoked(lease.map(AccessLease::Peer)) => return Err(StatusCode::FORBIDDEN),
        row = probe => row.ok_or(denied)?,
    };
    if row.version != 1
        || row.machine != node
        || row.mount != mount
        || !pin(&row.target)
        || !caller.valid()
        || route_pin(&state, &peer, &node, &mount).as_ref() != Some(&route)
    {
        return Err(denied);
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "host":host, "id":mount, "node":node, "websocket":row.websocket,
            "private_target":format!("{route}.{}", row.pin())
        })),
    )
        .into_response())
}

pub(super) async fn root(
    State(state): State<Arc<AppState>>,
    Path((pin, mount)): Path<(String, String)>,
    request: Request<Body>,
) -> Response {
    forward(state, pin, mount, String::new(), request).await
}

pub(super) async fn path(
    State(state): State<Arc<AppState>>,
    Path((pin, mount, path)): Path<(String, String, String)>,
    request: Request<Body>,
) -> Response {
    forward(state, pin, mount, path, request).await
}

async fn forward(
    state: Arc<AppState>,
    expected: String,
    mount: String,
    rest: String,
    mut request: Request<Body>,
) -> Response {
    if !peer_authorized(&state, request.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Check and dial from the same immutable configuration snapshot.
    let config = state.config();
    let Some(row) = Description::local(&config, &mount).filter(|row| row.pin() == expected) else {
        return StatusCode::PRECONDITION_FAILED.into_response();
    };
    let proxy = config.proxy(&mount).expect("same mount snapshot").clone();
    request.headers_mut().remove("x-orqella-peer-token");
    if request
        .headers_mut()
        .remove("x-orqella-app-handoff")
        .is_some_and(|v| v == "1")
    {
        request.extensions_mut().insert(proxy::AppHandoff);
    }
    request.extensions_mut().insert(AppTarget(row.target));
    proxy::handle_config(state, proxy, rest, request).await
}
