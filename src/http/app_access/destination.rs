//! Independent app destinations and single-use, session-owned launch envelopes.
use super::*;

pub(crate) const MACHINE: &str = "x-orqella-app-machine";
pub(crate) const BINDING: &str = "x-orqella-app-binding";

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct BoundApp {
    pub machine: String,
    pub binding: String,
}

impl BoundApp {
    pub(crate) fn matches(&self, state: &AppState, config: &crate::config::ProxyConfig) -> bool {
        self.machine == state.config().machine_id
            && self.binding == link::app_binding(state, config)
    }

    pub(crate) fn headers(&self, headers: &mut HeaderMap) {
        headers.insert(MACHINE, self.machine.parse().expect("validated machine"));
        headers.insert(BINDING, self.binding.parse().expect("hex binding"));
    }

    pub(crate) fn take(headers: &mut HeaderMap) -> Option<Self> {
        let machine = headers.remove(MACHINE)?.to_str().ok()?.to_owned();
        let binding = headers.remove(BINDING)?.to_str().ok()?.to_owned();
        Some(Self { machine, binding })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct QueryDestination {
    pub node: String,
    pub mount: String,
    pub machine: String,
}

#[derive(Deserialize, Serialize)]
struct PeerDestination {
    machine: String,
    binding: String,
    title: String,
}

pub(in crate::http) fn unverified() -> Response {
    api_error(
        StatusCode::CONFLICT,
        "destination_unverified",
        "Cannot verify the bookmarked app. Check its computer, mount and connection.",
    )
}

pub(super) async fn resolve(state: &AppState, query: &QueryDestination) -> Result<Value> {
    util::validate_module_id(&query.machine)?;
    util::validate_module_id(&query.mount)?;
    if query.machine == "local" {
        bail!("relative identity");
    }
    let resolved = if query.node == "local" {
        let config = state.config();
        if config.machine_id != query.machine {
            bail!("different machine");
        }
        let app = config.proxy(&query.mount).context("unknown app")?;
        if app.host.is_none() {
            bail!("no dedicated host");
        }
        PeerDestination {
            machine: config.machine_id.clone(),
            binding: link::app_binding(state, app),
            title: app.title.clone(),
        }
    } else {
        if launches::verified_machine(state, &query.node).await? != query.machine {
            bail!("different machine");
        }
        let peer = state.resolve_peer(&query.node).context("unknown machine")?;
        if peer.effective_machine_id() != query.machine {
            bail!("different route");
        }
        let lease = state.destination_lease(&peer)?;
        let url = state.peer_url(&peer).context("unreachable machine")?;
        let response = peers::with_auth(
            state.client.get(format!(
                "{}/api/v1/peer/apps/{}/destination",
                url.trim_end_matches('/'),
                query.mount
            )),
            &peer,
        )
        .timeout(Duration::from_secs(4))
        .send()
        .await?
        .error_for_status()?;
        let value: PeerDestination =
            serde_json::from_slice(&peers::read_reply(response, 4096).await?)?;
        if value.machine != query.machine
            || value.binding.len() != 64
            || !value.binding.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !launches::same_route(state, &query.node, &peer)
            || lease.is_some_and(|lease| !lease.valid())
        {
            bail!("app identity changed");
        }
        value
    };
    let url = app_url_for_node(state, &query.mount, &query.node).context("missing app host")?;
    let host = url::Url::parse(&url)?
        .host_str()
        .context("missing host")?
        .to_owned();
    Ok(json!({
        "node": query.node, "mount": query.mount, "host": host, "url": url,
        "title": if resolved.title.is_empty() { &query.mount } else { &resolved.title },
        "expected": { "machine": resolved.machine, "binding": resolved.binding }
    }))
}

pub(in crate::http) async fn get(
    State(state): State<Arc<AppState>>,
    Query(query): Query<QueryDestination>,
) -> Response {
    match resolve(&state, &query).await {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Err(_) => unverified(),
    }
}

pub(in crate::http) async fn peer(
    State(state): State<Arc<AppState>>,
    Path(mount): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let config = state.config();
    let Some(app) = config.proxy(&mount).filter(|app| app.host.is_some()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(PeerDestination {
            machine: config.machine_id.clone(),
            binding: link::app_binding(&state, app),
            title: app.title.clone(),
        }),
    )
        .into_response()
}

pub(super) struct Entry {
    until: Instant,
    session: String,
    payload: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct EntryRequest {
    node: String,
    mount: String,
    machine: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    handoff: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct ConsumeRequest {
    code: String,
    node: String,
    mount: String,
    machine: String,
}

pub(in crate::http) async fn prepare(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<EntryRequest>,
) -> Response {
    let Some(session) =
        cookie_value(&headers, "orqella_session").filter(|s| state.session_valid(s))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if input.path.len() > 8192
        || input.handoff.len() > 8192
        || launches::checked_path(Some(&input.path)).is_err()
        || launches::checked_path(Some(&input.handoff)).is_err()
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(mut payload) = resolve(
        &state,
        &QueryDestination {
            node: input.node,
            mount: input.mount,
            machine: input.machine,
        },
    )
    .await
    else {
        return unverified();
    };
    payload["path"] = json!(input.path);
    payload["handoff"] = json!(input.handoff);
    let mut access = state.app_access.lock().expect("app grants");
    access
        .entries
        .retain(|_, entry| entry.until > Instant::now() && state.session_valid(&entry.session));
    if !state.session_valid(session) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if access.entries.len() >= 1024 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let code = random();
    access.entries.insert(
        code.clone(),
        Entry {
            until: Instant::now() + TTL,
            session: session.into(),
            payload,
        },
    );
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"code": code, "expires_in_secs": TTL.as_secs()})),
    )
        .into_response()
}

pub(in crate::http) async fn consume(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(query): Json<ConsumeRequest>,
) -> Response {
    let Some(session) =
        cookie_value(&headers, "orqella_session").filter(|s| state.session_valid(s))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let mut access = state.app_access.lock().expect("app grants");
    let Some(entry) = access.entries.get(&query.code) else {
        return unverified();
    };
    if entry.session != session {
        return StatusCode::FORBIDDEN.into_response();
    }
    let entry = access.entries.remove(&query.code).expect("entry");
    if entry.until <= Instant::now()
        || entry.payload["node"] != query.node
        || entry.payload["mount"] != query.mount
        || entry.payload["expected"]["machine"] != query.machine
    {
        return unverified();
    }
    // The launch grant separately revalidates this exact binding before use.
    ([(header::CACHE_CONTROL, "no-store")], Json(entry.payload)).into_response()
}
