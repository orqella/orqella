//! Native page origins are routing keys, never dial targets. Keep their
//! grants out of the proxy grant tables and away from dashboard handlers.
use super::*;

#[derive(Default)]
pub(super) struct Pages {
    codes: HashMap<String, (Instant, Arc<Page>)>,
    pub(super) live: HashMap<String, Arc<Page>>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct Launch {
    node: String,
    module: String,
    machine: String,
}

#[derive(Clone)]
pub(super) struct Page {
    launch: Launch,
    host: String,
    owner: AccessLease,
    peer: Option<crate::config::PeerConfig>,
    destination: Option<PairLease>,
    instance: String,
    binding: Option<String>,
    // Keep the page's socket generation alive only while its grant exists.
    _live: tokio::sync::watch::Sender<()>,
}

// Internal extension set only after the service route, identity and browser
// session have been checked. Never derive this from an HTTP request header.
#[derive(Clone)]
pub(in crate::http) struct Direct(pub(super) Arc<Page>, pub(super) bool);

impl Page {
    pub(super) fn same_instance(&self, other: &Self) -> bool {
        self.host == other.host && self.instance == other.instance
    }

    pub(super) fn link_target(&self, state: &AppState) -> Option<(String, String, AccessLease)> {
        if !self.current(state) || !matches!(self.owner, AccessLease::Session { pair: None, .. }) {
            return None;
        }
        let module = &self.launch.module;
        let root = if self.peer.is_some() {
            format!("/n/{}/m/{module}/", self.launch.node)
        } else {
            format!("/m/{module}/")
        };
        Some((root, self.binding.clone()?, self.owner.clone()))
    }
    pub(super) fn independent(&self, state: &AppState, module: &str) -> Option<AccessLease> {
        (self.peer.is_none()
            && self.launch.module == module
            && self.current(state)
            && matches!(self.owner, AccessLease::Session { pair: None, .. }))
        .then(|| self.owner.clone())
    }

    pub(super) fn with_owner(&self, owner: AccessLease) -> Arc<Page> {
        Arc::new(Self {
            owner,
            ..self.clone()
        })
    }

    fn current(&self, state: &AppState) -> bool {
        let config = state.config();
        config.server.dashboard
            && config.machine_id == self.launch.machine
            && self.owner.valid()
            && self.destination.as_ref().is_none_or(PairLease::valid)
            && match &self.peer {
                Some(peer) => launches::same_route(state, &self.launch.node, peer),
                None => state.modules.get(&self.launch.module).is_some_and(|m| {
                    m.state.enabled
                        && m.manifest.entry.is_some()
                        && m.grant_id("")
                            .is_some_and(|id| id.to_string() == self.instance)
                }),
            }
    }
}

async fn selected(state: Arc<AppState>, launch: &Launch) -> Option<Value> {
    let response = module_pages::node_modules(State(state), Path(launch.node.clone())).await;
    if response.status() != StatusCode::OK {
        return None;
    }
    let data = axum::body::to_bytes(response.into_body(), peers::JSON_LIMIT)
        .await
        .ok()?;
    let entries: Vec<Value> = serde_json::from_slice(&data).ok()?;
    let mut matches = entries.into_iter().filter(|m| m["id"] == launch.module);
    let entry = matches.next()?;
    (matches.next().is_none()
        && entry["enabled"] == true
        && entry["has_page"] == true
        && entry["access_revision"].is_string()
        && entry["instance_id"].is_string())
    .then_some(entry)
}

// Only discovered fleet routes authenticate independently of a pair
// token. A direct peer may also report a digest; that is not sufficient.
fn fleet_continuity(peer: &crate::config::PeerConfig, entry: &Value) -> Option<String> {
    if peer.transport != crate::config::PeerTransport::Tailnet
        || !peer.token.is_empty()
        || peer.tailnet_node_id.is_empty()
    {
        return None;
    }
    let id = entry["resume_id"].as_str()?;
    (id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("{}\0{id}", peer.tailnet_node_id))
}

pub(in crate::http) async fn issue(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(launch): Json<Launch>,
) -> Response {
    let Some(mut owner) =
        cookie_value(&headers, "orqella_session").and_then(|s| state.session_grant(s))
    else {
        return *denied();
    };
    if !state.config().server.dashboard
        || state.config().machine_id != launch.machine
        || !headers
            .get("x-orqella-session-revision")
            .is_some_and(|v| v == shell::session_revision(&state, &owner).as_str())
        || util::validate_module_id(&launch.module).is_err()
        || util::validate_module_id(&launch.node).is_err()
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (peer, destination) = if launch.node == "local" {
        (None, None)
    } else {
        let Some(peer) = state.resolve_peer(&launch.node) else {
            return target_unauthorized();
        };
        let Ok(lease) = state.destination_lease(&peer) else {
            return target_unauthorized();
        };
        if launches::verified_machine(&state, &launch.node)
            .await
            .is_err()
            || !launches::same_route(&state, &launch.node, &peer)
        {
            return target_unauthorized();
        }
        (Some(peer), lease)
    };
    let Some(entry) = selected(state.clone(), &launch).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let destination_id = peer
        .as_ref()
        .map_or(launch.machine.as_str(), |p| p.effective_machine_id());
    let digest = fingerprint(&format!(
        "{}\0{}\0{}\0{}",
        launch.machine, launch.node, destination_id, launch.module
    ));
    let host = format!("{}.pages.orqella.invalid", hex::encode(&digest[..24]));
    // Instance IDs are live grants, not stable across a daemon restart.
    // Only link a verified fleet peer that supplies a continuity digest.
    let continuity = if !link::available(&state) {
        None
    } else if let Some(peer) = &peer {
        fleet_continuity(peer, &entry)
    } else {
        let module = state.modules.get(&launch.module);
        let machine = launch.machine.clone();
        tokio::task::spawn_blocking(move || module?.resume_id(&machine))
            .await
            .ok()
            .flatten()
    };
    // Reuse parent expiry, revocation and pairing checks, never its socket
    // or media identity. The independent browser gets a third generation.
    let AccessLease::Session { id, home, .. } = &mut owner else {
        return *denied();
    };
    *id = uuid::Uuid::new_v4();
    let (live, watch) = tokio::sync::watch::channel(());
    *home = Some(watch);
    let page = Arc::new(Page {
        _live: live,
        launch,
        host: host.clone(),
        owner,
        peer,
        destination,
        instance: entry["instance_id"].as_str().unwrap_or_default().to_owned(),
        binding: continuity.map(|value| hex::encode(fingerprint(&format!("{host}\0{value}")))),
    });
    if !page.current(&state) {
        return *denied();
    }
    let mut access = state.app_access.lock().expect("app grants");
    let pages = &mut access.pages;
    let now = Instant::now();
    pages
        .codes
        .retain(|_, (expiry, p)| *expiry > now && p.owner.valid());
    pages.live.retain(|_, p| p.current(&state));
    if pages.codes.len() >= 256 || pages.codes.len() + pages.live.len() >= 4096 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let code = random();
    pages.codes.insert(code.clone(), (now + TTL, page));
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"origin":format!("http://{host}"),
        "code":code,"title":entry["name"]})),
    )
        .into_response()
}

fn resolve(state: &AppState, request: &Request<Body>) -> Option<(Arc<Page>, bool)> {
    let headers = request.headers();
    let host = headers.get("x-orqella-page-host")?.to_str().ok()?;
    let mut access = state.app_access.lock().expect("app grants");
    let pages = &mut access.pages;
    let query = request.uri().query().unwrap_or_default();
    if request.uri().path() == "/" && !query.is_empty() {
        let code = query.strip_prefix("__orqella_access=")?;
        let (until, page) = pages.codes.remove(code)?;
        return (until > Instant::now()
            && host == page.host
            && request.method() == Method::GET
            && !headers.contains_key(header::UPGRADE))
        .then_some((page, true));
    }
    let page = pages.live.get(cookie_value(headers, COOKIE)?)?;
    (host == page.host).then(|| (page.clone(), false))
}

pub(in crate::http) async fn serve(
    state: Arc<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if let Some(Direct(page, anonymous)) = request.extensions().get::<Direct>().cloned() {
        if !page.current(&state) {
            return *denied();
        }
        let result = authorized(&state, &page, request, next).await;
        if anonymous
            && result
                .headers()
                .get(header::CONTENT_TYPE)
                .is_some_and(|v| v.as_bytes().starts_with(b"text/html"))
        {
            return *denied();
        }
        return result;
    }
    let Some((page, redeem)) = resolve(&state, &request) else {
        return *denied();
    };
    if let AccessLease::Session {
        pair: Some(pair), ..
    } = &page.owner
        && !pairing::native_source_matches(&state, request.headers(), pair, false).await
    {
        return *denied();
    }
    if !page.current(&state) {
        return *denied();
    }
    if redeem {
        let token = random();
        let mut res = redirect("/");
        if let Some((_, binding, _)) = page.link_target(&state) {
            link::advertise(&state, request.headers(), &mut res, &binding);
        }
        let independent = request_is_https(request.headers())
            && request.headers().contains_key("tailscale-user-login")
            && page.independent(&state, &page.launch.module).is_some()
            && home::page_route(&state, &page.launch.module).is_some();
        state
            .app_access
            .lock()
            .expect("app grants")
            .pages
            .live
            .insert(token.clone(), page);
        if independent {
            res.headers_mut()
                .insert("x-orqella-home", HeaderValue::from_static("direct-v1"));
        }
        res.headers_mut().insert(
            header::SET_COOKIE,
            format!("{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict")
                .parse()
                .expect("page cookie"),
        );
        return res;
    }
    if request.uri().path() == "/__orqella_home/manage" {
        return home::manage_page(state, &page.launch.module, request).await;
    }
    authorized(&state, &page, request, next).await
}

async fn authorized(
    state: &Arc<AppState>,
    page: &Page,
    request: Request<Body>,
    next: Next,
) -> Response {
    let owner = page.owner.clone();
    let work = crate::pairing::REQUEST_ACCESS.scope(
        Some(owner.clone()),
        crate::state::AUDIT_INITIATOR.scope(
            Some("Home Screen module"),
            dispatch(state, page, request, next),
        ),
    );
    let mut result = tokio::select! {
        biased;
        _ = owner.clone().revoked() => return *denied(),
        response = work => response,
    };
    result.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    result.headers_mut().remove(header::SET_COOKIE);
    guard_stream(result, Some(owner))
}

async fn dispatch(
    state: &Arc<AppState>,
    page: &Page,
    request: Request<Body>,
    next: Next,
) -> Response {
    let Launch { node, module, .. } = &page.launch;
    let root = format!("/api/v1/nodes/{node}");
    let prefix = if node == "local" {
        format!("/m/{module}/")
    } else {
        format!("/n/{node}/m/{module}/")
    };
    let path = request.uri().path();
    let headers = request.headers();
    if headers.contains_key("service-worker")
        || headers
            .get("sec-fetch-dest")
            .is_some_and(|v| v == "serviceworker")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let revision = shell::session_revision(state, &page.owner);
    if path.starts_with("/api/")
        && (!headers
            .get("x-orqella-session-revision")
            .is_some_and(|v| v == revision.as_str())
            || !headers.get("x-orqella").is_some_and(|h| h == "1"))
    {
        return *denied();
    }
    if request.method() == Method::POST && path == format!("{root}/modules/{module}/rpc") {
        // Require the checked SDK generation, even for callers that bypass
        // the document broker. The RPC handler still verifies every grant.
        let Ok(body) = axum::body::to_bytes(request.into_body(), MAX_REQUEST_BYTES).await else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Ok(body) = serde_json::from_slice::<rpc::RpcRequest>(&body) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if !body.for_page(&page.instance) {
            return StatusCode::FORBIDDEN.into_response();
        }
        // A direct peer can be replaced at the same address. Check after
        // reading the body, before sending even a single mutation.
        if (page.peer.is_some() && launches::verified_machine(state, node).await.is_err())
            || !page.current(state)
        {
            return *denied();
        }
        return module_pages::node_module_rpc(
            State(state.clone()),
            Path((node.clone(), module.clone())),
            Json(body),
        )
        .await;
    }
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(rest) = path.strip_prefix(&prefix) {
        if matches!(rest, "overview" | "settings") {
            return StatusCode::FORBIDDEN.into_response();
        }
        // A peer may have been replaced or reinstalled without a local
        // route edit. Never start a document or stream against the old grant.
        if page.peer.is_some()
            && (module_document_path(path) || rest.starts_with("ws/") || rest.starts_with("media/"))
            && (launches::verified_machine(state, node).await.is_err()
                || !selected(state.clone(), &page.launch)
                    .await
                    .is_some_and(|m| m["instance_id"] == page.instance)
                || !page.current(state))
        {
            return *denied();
        }
    }
    if path.starts_with(&prefix)
        || matches!(path, "/assets/module.css" | "/assets/theme.css")
        || path == format!("{root}/module-access")
        || path == format!("{root}/capabilities")
    {
        // No dashboard credentials or private theme overrides on this route.
        let mut request = request;
        for key in [
            "cookie",
            "x-orqella-admin-token",
            "x-orqella-bootstrap",
            "x-orqella-page-host",
        ] {
            request.headers_mut().remove(key);
        }
        return next.run(request).await;
    }
    // The recording broker rechecks the current permission before use.
    // Do not expose the dashboard's full module detail or signature report.
    if node == "local" && path == format!("/api/v1/modules/{module}") {
        let Some(m) = state.modules.get(module) else {
            return *denied();
        };
        if !m.state.enabled
            || m.grant_id("")
                .is_none_or(|id| id.to_string() != page.instance)
        {
            return *denied();
        }
        return Json(json!({
            "manifest": m.manifest.summary(), "enabled": true,
            "instance_id": page.instance, "grant_ids": m.grant_ids(),
            "granted_permissions": m.state.granted_permissions,
        }))
        .into_response();
    }
    if path == format!("{root}/modules") {
        if page.peer.is_some() && launches::verified_machine(state, node).await.is_err() {
            return *denied();
        }
        return match selected(state.clone(), &page.launch).await {
            Some(entry) if entry["instance_id"] == page.instance && page.current(state) => {
                Json(json!([entry])).into_response()
            }
            _ => *denied(),
        };
    }
    match path {
        "/" => document(),
        "/__orqella/session" => {
            Json(json!({"privileged":true,"dashboard":true,"session_revision":revision}))
                .into_response()
        }
        "/api/v1/info" => {
            let theme = theme::resolve(&state.paths.config_dir, &state.config().theme);
            Json(json!({"api":{"current":crate::shells::API_VERSION},"sdk_protocol":crate::shells::SDK_PROTOCOL,
                "broker_protocol":crate::shells::BROKER_PROTOCOL,"platform":capabilities::platform(),
                "page":{"module":module,"node":node},"theme":{"id":theme.id,"color_scheme":theme.scheme,"stamp":theme.stamp()}})).into_response()
        }
        "/api/v1/nodes" => {
            let mut nodes =
                vec![json!({"id":"local","name":local_name(),"online":true,"local":true})];
            if let Some(remote) = state.machine_views().into_iter().find(|n| n.id == *node) {
                nodes.push(json!({"id":node,"name":remote.name,"online":remote.online,
                    "access_denied":remote.error.as_deref()==Some(peers::DENIED)}));
            }
            Json(nodes).into_response()
        }
        _ => script(path),
    }
}

fn document() -> Response {
    ([(header::CONTENT_SECURITY_POLICY,"default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; frame-src 'self'; img-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"),
      (header::REFERRER_POLICY,"no-referrer"),(header::X_CONTENT_TYPE_OPTIONS,"nosniff")],
      Html(include_str!("../../../web-client/home-page.html"))).into_response()
}

fn script(path: &str) -> Response {
    let js = match path {
        "/page.js" => include_str!("../../../web-client/home-page.js"),
        "/kit.js" => include_str!("../../../shell-kit/kit.js"),
        "/surfaces.js" => include_str!("../../../shell-kit/surfaces.js"),
        "/origins.js" => include_str!("../../../shell-kit/origins.js"),
        "/broker.js" => include_str!("../../../shell-kit/broker.js"),
        "/recording.js" => include_str!("../../../shell-kit/recording.js"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    (
        [
            (header::CONTENT_TYPE, "text/javascript"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        js,
    )
        .into_response()
}

#[cfg(test)]
#[tokio::test]
async fn fleet_link_tracks_verified_node_and_live_instance() {
    use crate::fleet::FleetPeer;
    use crate::tailnet::TailnetManager;

    let root = tempfile::tempdir().unwrap();
    let mut config = Config {
        machine_id: "studio".into(),
        ..Default::default()
    };
    config.tailnet.enabled = true;
    config.tailnet.fleet = true;
    let state = AppState::new(Paths::from_root(root.path()).unwrap(), config)
        .await
        .unwrap();
    *state.tailnet.write().unwrap() = Some(TailnetManager::fixture(
        state.config().tailnet.clone(),
        json!({"BackendState":"Running",
            "Peer":{"peer":{"ID":"original","DNSName":"peer.example.ts.net.","Online":true}}}),
    ));
    let mut fleet = FleetPeer {
        reserved: false,
        changed: false,
        node_id: "original".into(),
        machine_id: "remote".into(),
        name: "Peer".into(),
        dns_name: "peer.example.ts.net".into(),
        url: "https://peer.example.ts.net:9443".into(),
        online: true,
        version: String::new(),
        latency_ms: 1,
        checked_at: String::new(),
        error: None,
    };
    state.set_fleet_peers(vec![fleet.clone()]);
    let peer = state.resolve_peer("remote").unwrap();
    let entry = json!({"resume_id": "a".repeat(64)});
    let continuity = fleet_continuity(&peer, &entry).unwrap();
    assert!(fleet_continuity(&peer, &json!({})).is_none());
    let mut changed = peer.clone();
    changed.tailnet_node_id = "replacement".into();
    assert_ne!(fleet_continuity(&changed, &entry).unwrap(), continuity);
    changed.token = "paired".into();
    assert!(fleet_continuity(&changed, &entry).is_none());
    let page = Page {
        launch: Launch {
            machine: "studio".into(),
            node: "remote".into(),
            module: "custom.probe".into(),
        },
        host: "test.pages.orqella.invalid".into(),
        owner: state.session_grant(&state.issue_session(None)).unwrap(),
        peer: Some(peer),
        destination: None,
        instance: random(),
        binding: Some(hex::encode(fingerprint(&continuity))),
        _live: tokio::sync::watch::channel(()).0,
    };
    assert_eq!(
        page.link_target(&state).unwrap().0,
        "/n/remote/m/custom.probe/"
    );
    let mut restarted = page.clone();
    restarted.instance = random();
    assert!(!page.same_instance(&restarted));
    fleet.changed = true;
    state.set_fleet_peers(vec![fleet]);
    assert!(page.link_target(&state).is_none());
}
