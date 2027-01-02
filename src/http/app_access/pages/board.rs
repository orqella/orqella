//! A saved dashboard is a ceiling on a set of page grants, never an
//! authenticated shell. Only the native shell may issue or restore one.
use super::*;
use dashboards::{SharedDashboard, home_snapshot};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};

pub(in crate::http::app_access) mod remembered;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct RequestBody {
    machine: String,
    dashboard: String,
    approved: Option<Vec<String>>,
    #[serde(default)]
    review: bool,
}

pub(super) struct Board {
    id: String,
    epoch: uuid::Uuid,
    deleted: AtomicBool,
    pub(super) cards: BTreeMap<String, Page>,
    pub(super) icon: Option<String>,
    limited: bool,
}

// Called under dashboards_lock after a successful atomic write, including
// sync and deletion. A later re-add cannot revive a retired stream or RPC.
pub(in crate::http) fn changed(state: &AppState, dashboards: &[SharedDashboard]) {
    let mut access = state.app_access.lock().expect("app grants");
    access.pages.boards.retain(|weak| {
        let Some(board) = weak.upgrade() else {
            return false;
        };
        let current = dashboards.iter().find(|d| d.id == board.id);
        for (key, card) in &board.cards {
            if let Scope::Card { default, .. } = card.scope
                && !current.is_some_and(|d| d.shows(key, default))
            {
                card._live.send_replace(());
            }
        }
        if current.is_none() {
            board.deleted.store(true, Ordering::Release);
        }
        current.is_some()
    });
}

pub(super) async fn source(
    state: &Arc<AppState>,
    node: &str,
) -> Option<(Option<crate::config::PeerConfig>, Vec<Value>)> {
    let peer = if node == "local" {
        None
    } else {
        let peer = state.resolve_peer(node)?;
        if !peer.token.is_empty() || peer.transport != crate::config::PeerTransport::Tailnet {
            return None;
        }
        if launches::verified_machine(state, node).await.ok()? != node {
            return None;
        }
        Some(peer)
    };
    let entries = inventory(state.clone(), node, None).await?;
    if peer
        .as_ref()
        .is_some_and(|p| !launches::same_route(state, node, p))
    {
        return None;
    }
    Some((peer, entries))
}

// A partial or legacy peer listing must never understate the permissions
// shown at review time. The live generation is checked again on dispatch.
pub(super) fn checked_permissions(entry: &Value) -> Option<BTreeSet<&str>> {
    let grants = entry["grant_ids"].as_object()?;
    let permissions = entry["granted_permissions"]
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<BTreeSet<_>>>()?;
    if permissions.len() != grants.len() {
        return None;
    }
    for id in ["instance_id", "access_revision"]
        .map(|key| &entry[key])
        .into_iter()
        .chain(permissions.iter().map(|name| &entry["grant_ids"][*name]))
    {
        uuid::Uuid::parse_str(id.as_str()?).ok()?;
    }
    Some(permissions)
}

pub(in crate::http) async fn issue(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<RequestBody>,
) -> Response {
    let RequestBody {
        machine,
        dashboard,
        approved,
        review: preview,
    } = body;
    let owner = match parent(&state, &headers, &machine) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    if preview == approved.is_some()
        || approved.as_ref().is_some_and(|ids| {
            ids.is_empty()
                || ids.len() > 64
                || ids
                    .iter()
                    .any(|id| id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some((definition, epoch, _)) = ({
        let _lock = state.dashboards_lock.lock().await;
        home_snapshot(&state, &dashboard, approved.is_none())
    }) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    // Bare IDs and auto-visible cards belong to this hub. Never fan out
    // implicit defaults to every machine on the tailnet.
    let mut nodes = BTreeSet::from(["local".to_owned()]);
    for (key, shown) in &definition.visible {
        if *shown
            && let Some((node, _)) = key.split_once(':')
            && util::validate_module_id(node).is_ok()
        {
            nodes.insert(node.to_owned());
        }
    }
    if nodes.len() > 17 {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let sources =
        futures_util::future::join_all(nodes.iter().map(|node| source(&state, node))).await;
    let mut cards = BTreeMap::new();
    let mut identities = Vec::new();
    let mut review = Vec::new();
    let mut limited = false;
    for (node, source) in nodes.into_iter().zip(sources) {
        let Some((peer, entries)) = source else {
            limited = true;
            continue;
        };
        for entry in entries {
            let Some(module) = entry["id"].as_str() else {
                continue;
            };
            let key = if node == "local" {
                module.to_owned()
            } else {
                format!("{node}:{module}")
            };
            let default = node == "local" && entry["overview_default"] != false;
            if !definition.shows(&key, default)
                || entry["enabled"] != true
                || entry["has_overview"] != true
                || util::validate_module_id(module).is_err()
            {
                continue;
            }
            let continuity = if let Some(peer) = &peer {
                fleet_continuity(peer, &entry)
            } else {
                let m = state.modules.get(module);
                let machine = machine.clone();
                tokio::task::spawn_blocking(move || m?.resume_id(&machine))
                    .await
                    .ok()
                    .flatten()
            };
            let (Some(continuity), Some(instance), Some(permissions)) = (
                continuity,
                entry["instance_id"].as_str(),
                checked_permissions(&entry),
            ) else {
                limited = true;
                continue;
            };
            // Native storage holds these digests, not credentials. Rebuild
            // from live inventory on restore and intersect, never union.
            let identity = hex::encode(fingerprint(
                &json!([epoch, key, continuity, permissions]).to_string(),
            ));
            if approved
                .as_ref()
                .is_some_and(|ids| !ids.contains(&identity))
            {
                limited = true;
                continue;
            }
            if cards.len() == 64 {
                return StatusCode::PAYLOAD_TOO_LARGE.into_response();
            }
            identities.push(identity);
            review.push(json!({"key":key, "name":entry["name"], "permissions":permissions}));
            let (live, watch) = tokio::sync::watch::channel(());
            let mut lease = owner.clone();
            let AccessLease::Session { card, .. } = &mut lease else {
                return *denied();
            };
            *card = Some(watch);
            cards.insert(
                key,
                Page {
                    scope: Scope::Card {
                        grants: entry["grant_ids"].clone(),
                        default,
                    },
                    launch: Launch {
                        machine: machine.clone(),
                        node: node.clone(),
                        module: module.to_owned(),
                    },
                    host: String::new(),
                    owner: lease,
                    peer: peer.clone(),
                    destination: None,
                    instance: instance.to_owned(),
                    binding: None,
                    _live: live,
                },
            );
        }
    }
    if cards.is_empty() {
        return (StatusCode::CONFLICT, "No approved cards available").into_response();
    }
    let _lock = state.dashboards_lock.lock().await;
    let Some((current, generation, _)) = home_snapshot(&state, &dashboard, false) else {
        return *denied();
    };
    if epoch != generation
        || definition.visible != current.visible
        || definition.automatic_cards() != current.automatic_cards()
        || cards.values().any(|p| !p.current(&state))
    {
        return StatusCode::CONFLICT.into_response();
    }
    let mut approved = approved.unwrap_or(identities);
    approved.sort_unstable();
    let binding =
        fingerprint(&json!(["dashboard-v1", machine, dashboard, epoch, approved]).to_string());
    let host = format!("{}.pages.orqella.invalid", hex::encode(&binding[..24]));
    limited |= current
        .visible
        .iter()
        .any(|(key, shown)| *shown && !cards.contains_key(key));
    let response =
        json!({"title":current.name,"approved":approved,"cards":review,"limited":limited});
    // Review may take longer than the one-use login lifetime. Do not hold
    // an outstanding code or start the timer until the person continues.
    if preview {
        return ([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response();
    }
    let instance = hex::encode(fingerprint(
        &json!(
            cards
                .iter()
                .map(|(key, p)| {
                    let Scope::Card { grants, .. } = &p.scope else {
                        unreachable!()
                    };
                    (key, &p.instance, grants)
                })
                .collect::<Vec<_>>()
        )
        .to_string(),
    ));
    let board = Board {
        id: dashboard,
        epoch,
        deleted: AtomicBool::new(false),
        cards,
        icon: current.home_icon().map(str::to_owned),
        limited,
    };
    let page = Page {
        scope: Scope::Board(Arc::new(board)),
        launch: Launch {
            machine,
            node: String::new(),
            module: String::new(),
        },
        host,
        owner,
        peer: None,
        destination: None,
        instance,
        binding: Some(hex::encode(binding)),
        _live: tokio::sync::watch::channel(()).0,
    };
    offer(&state, page, response)
}

impl Board {
    pub(super) fn active(&self) -> bool {
        !self.deleted.load(Ordering::Acquire)
    }

    // Only exact card endpoints can enter the existing module dispatcher.
    // The caller supplies the native or signed browser generation.
    pub(super) fn route(&self, state: &AppState, path: &str, owner: &AccessLease) -> Option<Page> {
        let mut selected = self
            .cards
            .values()
            .find(|p| {
                let Launch { node, module, .. } = &p.launch;
                let root = format!("/api/v1/nodes/{node}");
                p.owner.valid()
                    && (path.starts_with(&p.root())
                        || path == format!("{root}/modules/{module}/rpc")
                        || node == "local" && path == format!("/api/v1/modules/{module}")
                        // A node watch is shared. A disabled first card must
                        // not block permission updates for its siblings.
                        || (path == format!("{root}/module-access") || path == format!("{root}/capabilities"))
                            && p.current(state))
            })?
            .clone();
        let mut lease = owner.clone();
        let card = match &mut lease {
            AccessLease::Session { card, .. } | AccessLease::Scoped { card, .. } => card,
            _ => return None,
        };
        let watch = match selected.owner {
            AccessLease::Session { card, .. } | AccessLease::Scoped { card, .. } => card,
            _ => return None,
        };
        *card = watch;
        selected.owner = lease;
        Some(selected)
    }

    pub(super) async fn read(&self, state: &Arc<AppState>, path: &str) -> Response {
        if let Some(node) = path
            .strip_prefix("/api/v1/nodes/")
            .and_then(|s| s.strip_suffix("/modules"))
        {
            let allowed = |p: &Page| p.launch.node == node && p.current(state);
            if !self.cards.values().any(allowed) {
                return *denied();
            }
            let Some((_, mut entries)) = source(state, node).await else {
                return *denied();
            };
            entries.retain(|m| {
                self.cards
                    .values()
                    .any(|p| p.launch.module == m["id"] && allowed(p) && p.matches_entry(m))
            });
            return Json(entries).into_response();
        }
        match path {
            "/api/v1/info" => {
                let theme = theme::resolve(&state.paths.config_dir, &state.config().theme);
                Json(json!({"api":{"current":crate::shells::API_VERSION},"sdk_protocol":crate::shells::SDK_PROTOCOL,
                    "broker_protocol":crate::shells::BROKER_PROTOCOL,"platform":capabilities::platform(),
                    "config":{"machine_id":state.config().machine_id},
                    "board":true,"theme":{"id":theme.id,"color_scheme":theme.scheme,"stamp":theme.stamp()}})).into_response()
            }
            "/api/v1/nodes" => {
                let mut nodes =
                    vec![json!({"id":"local","name":local_name(),"online":true,"local":true})];
                for n in state.machine_views() {
                    if n.id != "local"
                        && self
                            .cards
                            .values()
                            .any(|p| p.launch.node == n.id && p.current(state))
                    {
                        nodes.push(json!({"id":n.id,"name":n.name,"online":n.online,"access_denied":n.error.as_deref()==Some(peers::DENIED)}));
                    }
                }
                Json(nodes).into_response()
            }
            "/api/v1/home-dashboard" => {
                let _lock = state.dashboards_lock.lock().await;
                let Some((d, epoch, layout)) = home_snapshot(state, &self.id, false) else {
                    return *denied();
                };
                if epoch != self.epoch || !self.active() {
                    return *denied();
                }
                let order = layout["order"].as_array();
                let mut cards = Vec::new();
                for (key, p) in &self.cards {
                    if !p.current(state) {
                        continue;
                    }
                    let rank = order
                        .and_then(|v| v.iter().position(|k| k == key))
                        .unwrap_or(usize::MAX);
                    let height = layout["sizes"][key]["height"]
                        .as_u64()
                        .filter(|h| (1..=24).contains(h));
                    cards.push((rank, json!({"key":key,"module":p.launch.module,"node":p.launch.node,"height":height})));
                }
                cards.sort_by_key(|c| c.0);
                let limited = self.limited
                    || cards.len() != self.cards.len()
                    || d.visible
                        .iter()
                        .any(|(key, shown)| *shown && !self.cards.contains_key(key));
                Json(json!({"name":d.name,"limited":limited,"cards":cards.into_iter().map(|c| c.1).collect::<Vec<_>>()})).into_response()
            }
            _ => script(path),
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn review_limits_restore_and_visibility_revokes_only_its_card() {
    async fn value(response: Response) -> Value {
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
    let root = tempfile::tempdir().unwrap();
    let config = Config {
        machine_id: "studio".into(),
        ..Default::default()
    };
    let state = AppState::new(Paths::from_root(root.path()).unwrap(), config)
        .await
        .unwrap();
    for id in ["weather", "lights", "private"] {
        let fixture = root.path().join(id);
        std::fs::create_dir_all(&fixture).unwrap();
        std::fs::write(fixture.join("card.html"), "card").unwrap();
        let manifest = format!(
            "schema = 1\nid = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\noverview = \"card.html\"\npermissions = [\"storage\"]\n"
        );
        std::fs::write(fixture.join("module.toml"), manifest).unwrap();
        state.modules.install_from_path(&fixture).unwrap();
    }
    let save = |revision, visible| {
        let update = json!({"revision":revision, "dashboards":[
            {"id":"home","name":"Home","visible":visible,"homeIcon":"1000001","secret":"private"}
        ]});
        dashboards::save_dashboards(
            State(state.clone()),
            Json(serde_json::from_value(update).unwrap()),
        )
    };
    value(save(0, json!({"weather":true,"lights":true})).await).await;
    let token = state.issue_session(None);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        format!("orqella_session={token}").parse().unwrap(),
    );
    let request = |headers, approved: Option<Vec<String>>| {
        issue(
            State(state.clone()),
            headers,
            Json(RequestBody {
                machine: "studio".into(),
                dashboard: "home".into(),
                review: approved.is_none(),
                approved,
            }),
        )
    };
    assert!(!request(headers.clone(), None).await.status().is_success());
    headers.insert(
        "x-orqella-session-revision",
        shell::session_revision(&state, &state.session_grant(&token).unwrap())
            .parse()
            .unwrap(),
    );
    let review = value(request(headers.clone(), None).await).await;
    assert!(review.get("code").is_none());
    let approved = serde_json::from_value::<Vec<String>>(review["approved"].clone()).unwrap();
    assert_eq!(approved.len(), 2);
    value(save(1, json!({"weather":true,"lights":true,"private":true})).await).await;
    let grant = value(request(headers.clone(), Some(approved.clone())).await).await;
    let page = state.app_access.lock().unwrap().pages.codes[grant["code"].as_str().unwrap()]
        .1
        .clone();
    let Scope::Board(board) = &page.scope else {
        panic!("expected dashboard")
    };
    assert_eq!(board.icon.as_deref(), Some("1000001"));
    assert!(
        board
            .route(&state, "/m/private/overview", &page.owner)
            .is_none()
    );
    assert!(
        board
            .route(
                &state,
                "/api/v1/nodes/local/modules/private/rpc",
                &page.owner
            )
            .is_none()
    );
    let layout = value(board.read(&state, "/api/v1/home-dashboard").await).await;
    assert!(!layout.to_string().contains("private"));
    assert_eq!(layout["limited"], true);
    let weather = board
        .route(&state, "/m/weather/overview", &page.owner)
        .unwrap();
    let lights = board
        .route(&state, "/m/lights/overview", &page.owner)
        .unwrap();
    value(save(2, json!({"weather":false,"lights":true})).await).await;
    value(save(3, json!({"weather":true,"lights":true})).await).await;
    assert!(!weather.current(&state));
    assert!(lights.current(&state));
    assert!(
        board
            .route(&state, "/m/weather/overview", &page.owner)
            .is_none()
    );
    // A change to a granted permission retires the live card. Restore
    // cannot bring it back or pick up the newly added private card.
    state.modules.set_permissions("lights", vec![]).unwrap();
    assert!(!lights.current(&state));
    let restored = value(request(headers.clone(), Some(approved.clone())).await).await;
    assert_eq!(restored["origin"], grant["origin"]);
    assert_eq!(restored["cards"].as_array().unwrap().len(), 1);
    assert_eq!(restored["cards"][0]["key"], "weather");
    state.modules.set_enabled("weather", false).unwrap();
    state.modules.set_enabled("weather", true).unwrap();
    assert_eq!(
        request(headers, Some(approved)).await.status(),
        StatusCode::CONFLICT
    );
}
