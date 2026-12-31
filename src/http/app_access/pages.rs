//! Native page origins are routing keys, never dial targets. Keep their
//! grants out of the proxy grant tables and away from dashboard handlers.
use super::*;
pub(in crate::http) mod board;
pub(in crate::http) mod group;
pub(in crate::http) mod instances;

#[derive(Clone)]
enum Scope {
    Module,
    Board(Arc<board::Board>),
    Group(Arc<group::Group>),
    View { grants: Value },
    Card { grants: Value, default: bool },
}

#[derive(Default)]
pub(super) struct Pages {
    boards: Vec<std::sync::Weak<board::Board>>,
    groups: Vec<std::sync::Weak<group::Group>>,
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
    scope: Scope,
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
    fn root(&self) -> String {
        if self.peer.is_some() {
            format!("/n/{}/m/{}/", self.launch.node, self.launch.module)
        } else {
            format!("/m/{}/", self.launch.module)
        }
    }

    pub(super) fn resource_root(&self, path: &str) -> Option<(String, bool)> {
        if let Scope::Group(group) = &self.scope {
            return group.resource_root(path).map(|root| (root, false));
        }
        if let Scope::Board(board) = &self.scope {
            return board.cards.values().find_map(|card| {
                let root = card.root();
                path.starts_with(&root).then_some((root, true))
            });
        }
        let root = self.root();
        path.starts_with(&root).then_some((root, false))
    }
    pub(super) fn same_instance(&self, other: &Self) -> bool {
        self.host == other.host
            && self.instance == other.instance
            && match &self.scope {
                Scope::Board(board) => board.cards.values().all(|card| card.owner.valid()),
                Scope::Group(group) => group.active(),
                _ => true,
            }
    }

    pub(super) fn link_target(&self, state: &AppState) -> Option<(String, AccessLease)> {
        if !self.current(state) || !matches!(self.owner, AccessLease::Session { pair: None, .. }) {
            return None;
        }
        Some((self.binding.clone()?, self.owner.clone()))
    }
    pub(super) fn independent(&self, state: &AppState, module: &str) -> Option<AccessLease> {
        (matches!(self.scope, Scope::Module)
            && self.peer.is_none()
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

    fn matches_entry(&self, m: &Value) -> bool {
        m["instance_id"] == self.instance
            && m["enabled"] == true
            && match &self.scope {
                Scope::Card { grants, .. } => {
                    m["has_overview"] == true && m["grant_ids"] == *grants
                }
                Scope::View { grants } => m["has_page"] == true && m["grant_ids"] == *grants,
                _ => true,
            }
    }

    fn current(&self, state: &AppState) -> bool {
        let config = state.config();
        config.server.dashboard
            && config.machine_id == self.launch.machine
            && self.owner.valid()
            && self.destination.as_ref().is_none_or(PairLease::valid)
            && match (&self.scope, &self.peer) {
                (Scope::Board(board), _) => board.active(),
                (Scope::Group(group), _) => group.active(),
                (_, Some(peer)) => launches::same_route(state, &self.launch.node, peer),
                (_, None) => state.modules.get(&self.launch.module).is_some_and(|m| {
                    m.state.enabled
                        && match &self.scope {
                            Scope::Card { grants, .. } => {
                                m.manifest.overview.is_some() && json!(m.grant_ids()) == *grants
                            }
                            Scope::View { grants } => {
                                m.manifest.entry.is_some() && json!(m.grant_ids()) == *grants
                            }
                            _ => m.manifest.entry.is_some(),
                        }
                        && m.grant_id("")
                            .is_some_and(|id| id.to_string() == self.instance)
                }),
            }
    }
}

async fn inventory(state: Arc<AppState>, node: &str, expected: Option<&str>) -> Option<Vec<Value>> {
    let response = module_pages::node_modules(
        State(state),
        Path(node.to_owned()),
        Query(module_pages::InventoryQuery {
            expected_machine: expected.map(str::to_owned),
        }),
    )
    .await;
    if response.status() != StatusCode::OK {
        return None;
    }
    let data = axum::body::to_bytes(response.into_body(), peers::JSON_LIMIT)
        .await
        .ok()?;
    serde_json::from_slice(&data).ok()
}

async fn selected(state: Arc<AppState>, launch: &Launch, card: bool) -> Option<Value> {
    let entries = inventory(state, &launch.node, None).await?;
    let mut matches = entries.into_iter().filter(|m| m["id"] == launch.module);
    let entry = matches.next()?;
    (matches.next().is_none()
        && entry["enabled"] == true
        && entry[if card { "has_overview" } else { "has_page" }] == true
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

pub(super) fn parent(
    state: &AppState,
    headers: &HeaderMap,
    machine: &str,
) -> std::result::Result<AccessLease, StatusCode> {
    let owner = cookie_value(headers, "orqella_session")
        .and_then(|token| state.session_grant(token))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !state.config().server.dashboard
        || state.config().machine_id != machine
        || !headers
            .get("x-orqella-session-revision")
            .is_some_and(|v| v == shell::session_revision(state, &owner).as_str())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(owner)
}

pub(in crate::http) async fn issue(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(launch): Json<Launch>,
) -> Response {
    let owner = match parent(&state, &headers, &launch.machine) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    if util::validate_module_id(&launch.module).is_err()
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
    let Some(entry) = selected(state.clone(), &launch, false).await else {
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
    let page = Page {
        scope: Scope::Module,
        _live: tokio::sync::watch::channel(()).0,
        launch,
        owner,
        peer,
        destination,
        instance: entry["instance_id"].as_str().unwrap_or_default().to_owned(),
        binding: continuity.map(|value| hex::encode(fingerprint(&format!("{host}\0{value}")))),
        host,
    };
    offer(&state, page, json!({"title":entry["name"]}))
}

fn offer(state: &AppState, mut page: Page, mut response: Value) -> Response {
    // Reuse parent expiry, revocation and pairing checks, never its socket
    // or media identity. The independent browser gets a third generation.
    let (id, home) = match &mut page.owner {
        AccessLease::Session { id, home, .. } | AccessLease::Scoped { id, home, .. } => (id, home),
        AccessLease::Peer(_) => return *denied(),
    };
    *id = uuid::Uuid::new_v4();
    *home = Some(page._live.subscribe());
    if !page.current(state) {
        return *denied();
    }
    let mut access = state.app_access.lock().expect("app grants");
    let pages = &mut access.pages;
    let now = Instant::now();
    pages
        .codes
        .retain(|_, (expiry, p)| *expiry > now && p.owner.valid());
    pages.live.retain(|_, p| p.current(state));
    if pages.codes.len() >= 256 || pages.codes.len() + pages.live.len() >= 4096 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let code = random();
    if let Scope::Board(board) = &page.scope {
        pages.boards.retain(|b| b.strong_count() > 0);
        pages.boards.push(Arc::downgrade(board));
    }
    if let Scope::Group(group) = &page.scope {
        pages.groups.retain(|g| g.strong_count() > 0);
        pages.groups.push(Arc::downgrade(group));
    }
    response["origin"] = json!(format!("http://{}", page.host));
    response["code"] = json!(code);
    pages.codes.insert(code, (now + TTL, Arc::new(page)));
    ([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response()
}

pub(super) fn renewed_local(
    state: &AppState,
    approval: crate::approvals::ApprovalLease,
    module: &crate::modules::store::InstalledModule,
) -> Response {
    let scope = approval.scope();
    let crate::approvals::Resource::Module { id, .. } = &scope.resource else {
        return *denied();
    };
    if id != &module.manifest.id
        || !matches!(scope.target.transport, crate::approvals::Transport::Local)
    {
        return *denied();
    }
    let digest = fingerprint(&format!(
        "{}\0local\0{}\0{}",
        scope.target.machine, scope.target.machine, id
    ));
    let page = Page {
        scope: Scope::View {
            grants: json!(module.grant_ids()),
        },
        launch: Launch {
            node: "local".into(),
            module: id.clone(),
            machine: scope.target.machine.clone(),
        },
        host: format!("{}.pages.orqella.invalid", hex::encode(&digest[..24])),
        owner: AccessLease::Scoped {
            id: uuid::Uuid::new_v4(),
            approval,
            home: None,
            card: None,
        },
        peer: None,
        destination: None,
        instance: module
            .grant_id("")
            .map(|id| id.to_string())
            .unwrap_or_default(),
        binding: None,
        _live: tokio::sync::watch::channel(()).0,
    };
    offer(
        state,
        page,
        json!({ "title": module.manifest.name, "expires_in_secs": TTL.as_secs(), "lease_expires_in_secs": 300 }),
    )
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
    if let AccessLease::Scoped { approval, .. } = &page.owner
        && !remembered::source_matches(&state, request.headers(), &approval.scope().owner, false)
            .await
    {
        return *denied();
    }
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
        if let Some((binding, _)) = page.link_target(&state) {
            link::advertise(&state, request.headers(), &mut res, &binding);
        }
        if let Scope::Group(group) = &page.scope {
            res.headers_mut().insert(
                "x-orqella-instance-group",
                group.mount().parse().expect("validated scope"),
            );
        }
        if let Scope::Board(board) = &page.scope
            && let Some(icon) = &board.icon
        {
            res.headers_mut()
                .insert("x-orqella-dashboard-icon", icon.parse().expect("hex icon"));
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
        if !matches!(page.scope, Scope::Module) {
            return *denied();
        }
        return home::manage_page(state, &page.launch.module, request).await;
    }
    authorized(&state, &page, request, next).await
}

async fn authorized(
    state: &Arc<AppState>,
    page: &Page,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let scoped;
    let page = if let Scope::Group(group) = &page.scope
        && let Some(view) = group.route(&mut request, &page.owner)
    {
        if request.uri().path().starts_with("/api/") {
            let revision = shell::session_revision(state, &page.owner);
            if !request
                .headers()
                .get("x-orqella-session-revision")
                .is_some_and(|v| v == revision.as_str())
            {
                return *denied();
            }
            request.headers_mut().insert(
                "x-orqella-session-revision",
                shell::session_revision(state, &view.owner)
                    .parse()
                    .expect("revision"),
            );
        }
        scoped = view;
        // A local grant change is definitive. Let this view's watcher read
        // the new cursor and an empty inventory, so it retires the document
        // instead of treating a conflict as a transient network error.
        let local_watch = scoped.peer.is_none()
            && request.method() == Method::GET
            && matches!(
                request.uri().path(),
                "/api/v1/nodes/local/module-access" | "/api/v1/nodes/local/modules"
            );
        if !scoped.current(state) && !local_watch {
            return StatusCode::CONFLICT.into_response();
        }
        &scoped
    } else if let Scope::Board(board) = &page.scope
        && let Some(card) = board.route(state, request.uri().path(), &page.owner)
    {
        scoped = card;
        if !scoped.current(state) {
            return *denied();
        }
        &scoped
    } else {
        page
    };
    let owner = page.owner.clone();
    let work = crate::pairing::REQUEST_ACCESS.scope(
        Some(owner.clone()),
        crate::state::AUDIT_INITIATOR.scope(
            Some(match page.scope {
                Scope::Module => "Home Screen module",
                Scope::View { .. } | Scope::Group(_) => "Home Screen module group",
                _ => "Home Screen dashboard",
            }),
            dispatch(state, page, request, next),
        ),
    );
    let mut result = tokio::select! {
        biased;
        _ = owner.clone().revoked() => {
            if matches!(page.scope, Scope::View { .. }) {
                return StatusCode::CONFLICT.into_response();
            }
            return *denied();
        },
        response = work => response,
    };
    // A retired view or lost member is not loss of the icon's session.
    // In particular, don't sign out a sibling window or the recovery picker.
    if matches!(page.scope, Scope::View { .. } | Scope::Group(_))
        && result.status() == StatusCode::UNAUTHORIZED
    {
        return StatusCode::CONFLICT.into_response();
    }
    result.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    result.headers_mut().remove(header::SET_COOKIE);
    guard_stream(result, Some(owner))
}

fn valid_board_destination(id: &str) -> bool {
    // Mirrors the authoritative dashboard ID rules and recovery-store board
    // identifier: leading punctuation is allowed, but "." and ".." are not.
    !id.is_empty()
        && id != "."
        && id != ".."
        && id.chars().count() <= 80
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

fn purge_scope_descriptor(
    receipt: crate::approvals::Receipt,
    device: uuid::Uuid,
    kind: &str,
    id: &str,
) -> Option<Value> {
    if receipt.installation.is_nil()
        || receipt.id.is_nil()
        || receipt.generation.is_nil()
        || device.is_nil()
    {
        return None;
    }
    let valid = match kind {
        "board" => valid_board_destination(id),
        "module" | "app" => util::validate_module_id(id).is_ok(),
        _ => false,
    };
    if !valid {
        return None;
    }
    Some(json!({
        "version": 1,
        "installation": receipt.installation.to_string(),
        "approval": receipt.id.to_string(),
        "generation": receipt.generation.to_string(),
        "device": device.to_string(),
        "destination": { "kind": kind, "id": id },
    }))
}

// Derived only from the live verified approval lease and its checked resource.
// Never accepts a request-supplied scope or exposes approval credentials.
fn purge_scope(approval: &crate::approvals::ApprovalLease) -> Option<Value> {
    let receipt = approval.receipt;
    let scope = approval.scope();
    let (kind, id) = match &scope.resource {
        crate::approvals::Resource::Module { id, .. } => ("module", id),
        crate::approvals::Resource::App { mount, .. } => ("app", mount),
        crate::approvals::Resource::Board { id, .. } => ("board", id),
    };
    purge_scope_descriptor(receipt, scope.owner.device, kind, id)
}

async fn with_purge_scope(response: Response, purge_scope: Value) -> Response {
    if response.status() != StatusCode::OK {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_REQUEST_BYTES).await else {
        return *denied();
    };
    let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) else {
        return *denied();
    };
    value["purgeScope"] = purge_scope;
    let Ok(bytes) = serde_json::to_vec(&value) else {
        return *denied();
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(bytes))
}

fn shared_asset(path: &str) -> bool {
    matches!(
        path,
        "/assets/theme.css"
            | "/assets/module.css"
            | "/assets/themes/current.css"
            | "/assets/logo.png"
    )
}

async fn dispatch(
    state: &Arc<AppState>,
    page: &Page,
    request: Request<Body>,
    next: Next,
) -> Response {
    let Launch { node, module, .. } = &page.launch;
    let root = format!("/api/v1/nodes/{node}");
    let prefix = page.root();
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
    if path == "/api/v1/views/recovery" && request.method() == Method::GET {
        let Some(owner) = surface_host::recovery_identity(state, &page.owner) else {
            return *denied();
        };
        let mut response = json!({ "owner": owner });
        if let AccessLease::Scoped { approval, .. } = &page.owner {
            let Some(purge_scope) = purge_scope(approval) else {
                return *denied();
            };
            response["purgeScope"] = purge_scope;
        }
        return Json(response).into_response();
    }
    if path == "/api/v1/views/module/recovery" && request.method() == Method::POST {
        let Ok(body) = axum::body::to_bytes(request.into_body(), MAX_REQUEST_BYTES).await else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Ok(input) = serde_json::from_slice::<surface_host::entries::Recovery>(&body) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Some(module) = input.local_module(&state.config().machine_id) else {
            return *denied();
        };
        let selected = if let Scope::Board(board) = &page.scope {
            board.route(
                state,
                &format!("/api/v1/nodes/local/modules/{module}/rpc"),
                &page.owner,
            )
        } else if page.peer.is_none()
            && page.launch.module == module
            && matches!(
                page.scope,
                Scope::Module | Scope::View { .. } | Scope::Card { .. }
            )
        {
            Some(page.clone())
        } else {
            None
        };
        let Some(selected) = selected.filter(|p| p.peer.is_none() && p.current(state)) else {
            return *denied();
        };
        let response =
            surface_host::entries::recovery_for(state.clone(), selected.owner.clone(), input).await;
        let AccessLease::Scoped { approval, .. } = &selected.owner else {
            return response;
        };
        let Some(purge_scope) = purge_scope(approval) else {
            return *denied();
        };
        return with_purge_scope(response, purge_scope).await;
    }
    if let Scope::Group(group) = &page.scope
        && !matches!(path, "/" | "/__orqella/session")
        && !shared_asset(path)
    {
        return group.dispatch(state, &page.owner, request).await;
    }
    if let Scope::Board(board) = &page.scope {
        if !matches!(*request.method(), Method::GET | Method::HEAD) {
            return *denied();
        }
        if !matches!(path, "/" | "/__orqella/session") && !shared_asset(path) {
            return board.read(state, path).await;
        }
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
        if !body.for_page(&page.instance)
            || matches!(&page.scope, Scope::Card { grants, .. } | Scope::View { grants } if !body.within(grants))
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        // A direct peer can be replaced at the same address. Check after
        // reading the body, before sending even a single mutation.
        if (page.peer.is_some()
            && (launches::verified_machine(state, node).await.is_err()
                || matches!(page.scope, Scope::Card { .. } | Scope::View { .. })
                    && !selected(
                        state.clone(),
                        &page.launch,
                        matches!(page.scope, Scope::Card { .. }),
                    )
                    .await
                    .is_some_and(|m| page.matches_entry(&m))))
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
        let card = matches!(page.scope, Scope::Card { .. });
        if rest == "settings" || (!card && rest == "overview") {
            return StatusCode::FORBIDDEN.into_response();
        }
        // A peer may have been replaced or reinstalled without a local
        // route edit. Never start a document or stream against the old grant.
        if page.peer.is_some()
            && (module_document_path(path) || rest.starts_with("ws/") || rest.starts_with("media/"))
            && (launches::verified_machine(state, node).await.is_err()
                || !selected(state.clone(), &page.launch, card)
                    .await
                    .is_some_and(|m| page.matches_entry(&m))
                || !page.current(state))
        {
            return *denied();
        }
    }
    if path.starts_with(&prefix)
        || shared_asset(path)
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
        return match selected(state.clone(), &page.launch, false).await {
            Some(entry) if page.matches_entry(&entry) && page.current(state) => {
                Json(json!([entry])).into_response()
            }
            _ if page.peer.is_none() && matches!(page.scope, Scope::View { .. }) => {
                Json(json!([])).into_response()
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
                "config":{"machine_id":state.config().machine_id},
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
        "/board.js" => include_str!("../../../web-client/home-board.js"),
        "/group.js" => include_str!("../../../web-client/home-group.js"),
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
        scope: Scope::Module,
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
    assert_eq!(page.root(), "/n/remote/m/custom.probe/");
    let mut restarted = page.clone();
    restarted.instance = random();
    assert!(!page.same_instance(&restarted));
    fleet.changed = true;
    state.set_fleet_peers(vec![fleet]);
    assert!(page.link_target(&state).is_none());
}

#[cfg(test)]
#[test]
fn shared_scoped_asset_allowlist_is_exact() {
    for path in [
        "/assets/theme.css",
        "/assets/module.css",
        "/assets/themes/current.css",
        "/assets/logo.png",
    ] {
        assert!(shared_asset(path), "{path}");
    }
    for path in [
        "/assets/themes/daybreak.css",
        "/assets/themes/",
        "/assets/themes/current.css/extra",
        "/assets/logo.png/extra",
        "/assets/theme.css/extra",
        "/assets/module.css/extra",
        "/assets/other.png",
        "/assets/_shell/id/theme.css",
        "/n/remote/m/sample/assets/theme.css",
        "/m/sample/assets/theme.css",
    ] {
        assert!(!shared_asset(path), "{path}");
    }
}

#[cfg(test)]
#[test]
fn purge_scope_accepts_board_ids_outside_module_identifier_rules() {
    let receipt = crate::approvals::Receipt {
        installation: uuid::Uuid::new_v4(),
        id: uuid::Uuid::new_v4(),
        generation: uuid::Uuid::new_v4(),
        action: uuid::Uuid::new_v4(),
    };
    let device = uuid::Uuid::new_v4();
    for board_id in ["-board.v1", "_work", ".hidden"] {
        let descriptor = purge_scope_descriptor(receipt, device, "board", board_id).unwrap();
        assert_eq!(
            descriptor,
            json!({
                "version": 1,
                "installation": receipt.installation.to_string(),
                "approval": receipt.id.to_string(),
                "generation": receipt.generation.to_string(),
                "device": device.to_string(),
                "destination": { "kind": "board", "id": board_id },
            })
        );
        assert!(purge_scope_descriptor(receipt, device, "module", board_id).is_none());
        assert!(purge_scope_descriptor(receipt, device, "app", board_id).is_none());
    }
    assert!(purge_scope_descriptor(receipt, device, "module", "work-1").is_some());
    let max_board = format!("_{}", "a".repeat(79));
    assert_eq!(max_board.len(), 80);
    assert!(purge_scope_descriptor(receipt, device, "board", &max_board).is_some());
    for bad in ["", ".", "..", "bad id", &"a".repeat(81)] {
        assert!(
            purge_scope_descriptor(receipt, device, "board", bad).is_none(),
            "board id {bad:?} must be rejected"
        );
    }
    let mut nil_receipt = receipt;
    nil_receipt.installation = uuid::Uuid::nil();
    assert!(purge_scope_descriptor(nil_receipt, device, "module", "probe").is_none());
    nil_receipt = receipt;
    nil_receipt.id = uuid::Uuid::nil();
    assert!(purge_scope_descriptor(nil_receipt, device, "module", "probe").is_none());
    nil_receipt = receipt;
    nil_receipt.generation = uuid::Uuid::nil();
    assert!(purge_scope_descriptor(nil_receipt, device, "module", "probe").is_none());
    assert!(purge_scope_descriptor(receipt, uuid::Uuid::nil(), "module", "probe").is_none());
}
