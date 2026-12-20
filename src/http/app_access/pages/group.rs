//! One icon, one immutable group identity. Membership is reviewed separately;
//! an older Mobile receipt cannot renew against an edited group.
use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(test, target_os = "linux"))]
mod tests;

#[derive(Serialize, Deserialize, Clone)]
struct Record {
    id: String,
    principal: [u8; 32],
    machine: String,
    module: String,
    revision: String,
    members: BTreeMap<String, String>,
    names: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct RequestBody {
    machine: String,
    module: String,
    action: String,
    group: Option<String>,
    revision: Option<String>,
    members: Option<BTreeMap<String, String>>,
}

pub(super) struct Group {
    record: Record,
    retired: AtomicBool,
    views: Mutex<HashMap<String, View>>,
}

struct View {
    parent: uuid::Uuid,
    page: Page,
}

fn key(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn load(state: &AppState) -> Result<BTreeMap<String, Record>> {
    match std::fs::read(state.paths.data_dir.join("instance-groups.json")) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.into()),
    }
}

fn save(state: &AppState, records: &BTreeMap<String, Record>, id: &str) -> Result<()> {
    util::write_atomic(
        &state.paths.data_dir.join("instance-groups.json"),
        &serde_json::to_vec(records)?,
    )?;
    let mut access = state.app_access.lock().expect("app grants");
    access.pages.groups.retain(|weak| {
        let Some(group) = weak.upgrade() else {
            return false;
        };
        if group.record.id != id {
            return true;
        }
        group.retired.store(true, Ordering::Release);
        for view in group
            .views
            .lock()
            .expect("group views")
            .drain()
            .map(|(_, v)| v)
        {
            view.page._live.send_replace(());
        }
        false
    });
    let access = &mut *access;
    access.links.retain(|_, link| {
        !access
            .pages
            .live
            .get(link.grant())
            .is_some_and(|p| matches!(&p.scope, Scope::Group(g) if g.record.id == id))
    });
    Ok(())
}

pub(in crate::http) async fn issue(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RequestBody>,
) -> Response {
    let owner = match parent(&state, &headers, &req.machine) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    let Some(principal) = state.session_principal(owner.id()) else {
        return *denied();
    };
    if util::validate_module_id(&req.module).is_err() || req.group.as_ref().is_some_and(|g| !key(g))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let candidates = if matches!(req.action.as_str(), "review" | "save") {
        instances::directory(&state, &req.module, None, true).await
    } else {
        Vec::new()
    };
    let _lock = state.dashboards_lock.lock().await;
    if !owner.valid() || state.config().machine_id != req.machine {
        return *denied();
    }
    let Ok(mut records) = load(&state) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let owned =
        |r: &Record| r.principal == principal && r.machine == req.machine && r.module == req.module;
    let existing = records
        .get(req.group.as_deref().unwrap_or_default())
        .filter(|r| owned(r));
    if req.action == "review" {
        let groups = records
            .values()
            .filter(|r| owned(r))
            .map(|r| {
                json!({"id":r.id,"machine":r.machine,"module":r.module,
                "revision":r.revision,"members":r.members,"names":r.names})
            })
            .collect::<Vec<_>>();
        return ([(header::CACHE_CONTROL,"no-store")],Json(json!({"members":candidates.iter().map(instances::Member::review).collect::<Vec<_>>(),"groups":groups}))).into_response();
    }
    if req.group.is_some() != existing.is_some()
        || existing.map(|r| &r.revision) != req.revision.as_ref()
    {
        return StatusCode::CONFLICT.into_response();
    }
    let record = match req.action.as_str() {
        "restore" if existing.is_some() => existing.cloned().unwrap(),
        "delete" if existing.is_some() => {
            let id = existing.unwrap().id.clone();
            records.remove(&id);
            if save(&state, &records, &id).is_err() {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            state.audit("instances.delete", json!({"module":req.module,"group":id}));
            return Json(json!({"ok":true})).into_response();
        }
        "save" => {
            let Some(members) = req.members.filter(|set| !set.is_empty() && set.len() <= 17) else {
                return *denied();
            };
            if existing.is_none() && records.len() >= 128 {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
            let mut names = BTreeMap::new();
            for (node, receipt) in &members {
                if let Some(m) = candidates
                    .iter()
                    .find(|m| m.node == *node && m.receipt == *receipt)
                {
                    names.insert(node.clone(), m.name.clone());
                } else if let Some(old) = existing
                    && old.members.get(node) == Some(receipt)
                {
                    // An offline reviewed member may be retained, never added.
                    names.insert(node.clone(), old.names[node].clone());
                } else {
                    return StatusCode::CONFLICT.into_response();
                }
            }
            let record = Record {
                id: req.group.unwrap_or_else(random),
                principal,
                machine: req.machine,
                module: req.module,
                revision: random(),
                members,
                names,
            };
            records.insert(record.id.clone(), record.clone());
            if save(&state, &records, &record.id).is_err() {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            state.audit("instances.review", json!({"module":record.module,"group":record.id,"nodes":record.members.keys().collect::<Vec<_>>()}));
            record
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let binding = fingerprint(
        &json!([
            "module-group-v1",
            principal,
            record.machine,
            record.module,
            record.id
        ])
        .to_string(),
    );
    let host = format!("{}.pages.orqella.invalid", hex::encode(&binding[..24]));
    let response = json!({"title":record.module,"group":record.id,"revision":record.revision,"members":record.members});
    let page = Page {
        launch: Launch {
            machine: record.machine.clone(),
            module: record.module.clone(),
            node: String::new(),
        },
        host,
        owner,
        peer: None,
        destination: None,
        instance: record.revision.clone(),
        binding: Some(hex::encode(binding)),
        _live: tokio::sync::watch::channel(()).0,
        scope: Scope::Group(Arc::new(Group {
            record,
            retired: AtomicBool::new(false),
            views: Mutex::default(),
        })),
    };
    offer(&state, page, response)
}

impl Group {
    pub(super) fn mount(&self) -> String {
        let r = &self.record;
        format!("instances:{}:{}:{}", r.module, r.id, r.revision)
    }

    pub(super) fn active(&self) -> bool {
        !self.retired.load(Ordering::Acquire)
    }

    pub(super) fn resource_root(&self, path: &str) -> Option<String> {
        self.views.lock().ok()?.values().find_map(|v| {
            let root = v.page.root();
            path.starts_with(&root).then_some(root)
        })
    }

    fn selected(&self, token: &str, owner: &AccessLease) -> Option<Page> {
        let views = self.views.lock().ok()?;
        let view = views.get(token)?;
        (self.active() && view.parent == owner.id() && view.page.owner.valid())
            .then(|| view.page.clone())
    }

    // The outer session revision authenticates the trusted host. RPC, media,
    // sockets and watch requests then run under this window's child lease.
    pub(super) fn route(&self, request: &mut Request<Body>, owner: &AccessLease) -> Option<Page> {
        let path = request.uri().path();
        if !["/m/", "/n/", "/api/v1/nodes/", "/api/v1/modules/"]
            .iter()
            .any(|p| path.starts_with(p))
        {
            return None;
        }
        let token = request.headers().get("x-orqella-view")?.to_str().ok()?;
        self.selected(token, owner)
    }

    fn activate(
        &self,
        state: &AppState,
        owner: &AccessLease,
        target: instances::Member,
        previous: Option<&str>,
    ) -> Response {
        let mut views = self.views.lock().expect("group views");
        views.retain(|_, v| v.page.owner.valid());
        if !self.active() || !owner.valid() {
            return *denied();
        }
        if let Some(token) = previous
            && views.get(token).is_none_or(|v| v.parent != owner.id())
        {
            return *denied();
        }
        if views.len() >= 64 && previous.is_none() {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        let (live, watch) = tokio::sync::watch::channel(());
        let mut child = owner.clone();
        let AccessLease::Session { id, card, .. } = &mut child else {
            return *denied();
        };
        *id = uuid::Uuid::new_v4();
        *card = Some(watch);
        let page = Page {
            scope: Scope::View {
                grants: target.entry["grant_ids"].clone(),
            },
            launch: Launch {
                machine: self.record.machine.clone(),
                module: self.record.module.clone(),
                node: target.node.clone(),
            },
            host: String::new(),
            owner: child,
            peer: target.peer,
            destination: None,
            instance: target.entry["instance_id"].as_str().unwrap().into(),
            binding: None,
            _live: live,
        };
        if !page.current(state) {
            return *denied();
        }
        if let Some(token) = previous
            && let Some(old) = views.remove(token)
        {
            old.page._live.send_replace(());
        }
        let token = random();
        views.insert(
            token.clone(),
            View {
                parent: owner.id(),
                page,
            },
        );
        Json(json!({"view":token,"node":target.node,"name":target.name})).into_response()
    }

    pub(super) async fn dispatch(
        &self,
        state: &Arc<AppState>,
        owner: &AccessLease,
        request: Request<Body>,
    ) -> Response {
        let path = request.uri().path().to_string();
        let r = &self.record;
        if request.method() == Method::GET {
            return match path.as_str() {
                "/api/v1/info" => {
                    let theme = theme::resolve(&state.paths.config_dir, &state.config().theme);
                    Json(json!({"api":{"current":crate::shells::API_VERSION},"sdk_protocol":crate::shells::SDK_PROTOCOL,
                        "broker_protocol":crate::shells::BROKER_PROTOCOL,"platform":capabilities::platform(),
                        "group":{"id":r.id,"module":r.module},"theme":{"id":theme.id,"color_scheme":theme.scheme,"stamp":theme.stamp()}})).into_response()
                }
                "/api/v1/nodes" => {
                    let mut nodes = vec![
                        json!({"id":"local","name":r.names.get("local").map(String::as_str).unwrap_or("Hub"),"online":true,"local":true}),
                    ];
                    for n in state
                        .machine_views()
                        .into_iter()
                        .filter(|m| m.id != "local" && r.members.contains_key(&m.id))
                    {
                        nodes.push(json!({"id":n.id,"name":n.name,"online":n.online,"access_denied":n.error.as_deref()==Some(peers::DENIED)}));
                    }
                    Json(nodes).into_response()
                }
                "/api/v1/home-instances" => {
                    let members =
                        instances::directory(state, &r.module, Some(&r.members), true).await;
                    let rows = r
                        .names
                        .iter()
                        .map(|(node, name)| {
                            members
                                .iter()
                                .find(|m| &m.node == node)
                                .map(instances::Member::review)
                                .unwrap_or_else(
                                    || json!({"node":node,"name":name,"state":"unavailable"}),
                                )
                        })
                        .collect::<Vec<_>>();
                    Json(json!({"members":rows})).into_response()
                }
                _ => script(&path),
            };
        }
        let token = request
            .headers()
            .get("x-orqella-view")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if request.method() == Method::DELETE && path == "/api/v1/home-instances" {
            let Some(token) = token else { return *denied() };
            let mut views = self.views.lock().expect("group views");
            if views.get(&token).is_some_and(|v| v.parent == owner.id())
                && let Some(view) = views.remove(&token)
            {
                view.page._live.send_replace(());
            }
            return StatusCode::NO_CONTENT.into_response();
        }
        if request.method() != Method::POST {
            return *denied();
        }
        let Ok(body) = axum::body::to_bytes(request.into_body(), 65536).await else {
            return *denied();
        };
        match path.as_str() {
            "/api/v1/home-instances" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Selection {
                    node: String,
                    revision: String,
                }
                let Ok(s) = serde_json::from_slice::<Selection>(&body) else {
                    return *denied();
                };
                let Some(receipt) = r.members.get(&s.node) else {
                    return *denied();
                };
                let Some(m) = instances::member(state, &r.module, &s.node)
                    .await
                    .filter(|m| &m.receipt == receipt && m.revision == s.revision)
                else {
                    return StatusCode::CONFLICT.into_response();
                };
                self.activate(state, owner, m, token.as_deref())
            }
            "/api/v1/instances" => {
                let Some(page) = token.and_then(|t| self.selected(&t, owner)) else {
                    return *denied();
                };
                let Ok(req) = serde_json::from_slice::<instances::RequestBody>(&body) else {
                    return *denied();
                };
                if !page.current(state)
                    || req.node != page.launch.node
                    || req.module != r.module
                    || req.instance != page.instance
                    || !matches!(&page.scope, Scope::View { grants } if req.grants == *grants)
                {
                    return *denied();
                }
                tokio::select! {
                    biased;
                    _=page.owner.revoked()=>*denied(),
                    response=instances::run(state,req,Some(&r.members),Some(&r.names))=>response,
                }
            }
            _ => *denied(),
        }
    }
}
