use super::*;
use std::time::Duration;
mod catalog;

/// Remote module index reads may need to download the peer's index.
const PEER_MODULE_INDEX_TIMEOUT_SECS: u64 = 30;
/// Remote installs may clone or download a module archive.
const PEER_MODULE_INSTALL_TIMEOUT_SECS: u64 = 600;
/// Remote module management may restart sidecars or update a checkout.
const PEER_MODULE_MANAGE_TIMEOUT_SECS: u64 = 300;
/// Remote exports stream a signed module package.
const PEER_MODULE_EXPORT_TIMEOUT_SECS: u64 = 120;

pub(super) fn lifecycle_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/modules/lifecycle", post(local_lifecycle))
        .route(
            "/api/v1/nodes/{node}/modules/lifecycle",
            post(node_lifecycle),
        )
        .route("/api/v1/peer/modules/lifecycle", post(peer_lifecycle))
}

#[cfg(test)]
#[tokio::test]
async fn lifecycle_requires_privilege_and_confirms_the_exact_staged_tree() {
    use axum::body::to_bytes;
    let home = tempfile::tempdir().unwrap();
    let paths = Paths::from_root(home.path()).unwrap();
    let state = AppState::new(paths, Config::default()).await.unwrap();
    let app = super::router(Arc::clone(&state));
    let call = |path: &'static str, authorized: bool, body: Value| {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::HOST, "127.0.0.1:9477")
            .header(header::CONTENT_TYPE, "application/json")
            .header("X-Orqella", "1");
        if authorized {
            request = request.header("X-Orqella-Admin-Token", &state.admin_token);
        }
        app.clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
    };
    let local = "/api/v1/modules/lifecycle";
    let selected = "/api/v1/nodes/local/modules/lifecycle";
    for path in [local, selected, "/api/v1/peer/modules/lifecycle"] {
        let response = call(path, false, json!({"action":"history"}))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let source = home.path().join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("module.toml"),
        "schema=1\nid='demo'\nname='Demo'\nversion='1.0.0'\napi_version='1'\nentry='page.html'\n",
    )
    .unwrap();
    let page = source.join("page.html");
    std::fs::write(&page, "first").unwrap();
    let request = json!({"action":"install", "path": source, "preview": true});
    let response = call(selected, true, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(state.modules.get("demo").is_none());
    let preview: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    let request =
        json!({"action":"install", "path": source, "confirmation":preview["plan"]["confirmation"]});
    std::fs::write(&page, "unreviewed").unwrap();
    assert_eq!(
        call(local, true, request.clone()).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert!(state.modules.get("demo").is_none());
    std::fs::write(&page, "first").unwrap();
    assert_eq!(
        call(local, true, request).await.unwrap().status(),
        StatusCode::OK
    );
    assert!(state.modules.get("demo").is_some());
}

#[cfg(test)]
#[tokio::test]
async fn git_review_is_bound_to_the_verified_release_and_destination() {
    use crate::modules::{git, signing};
    use axum::body::to_bytes;
    let home = tempfile::tempdir().unwrap();
    let state = AppState::new(Paths::from_root(home.path()).unwrap(), Config::default())
        .await
        .unwrap();
    let other = tempfile::tempdir().unwrap();
    let second = AppState::new(Paths::from_root(other.path()).unwrap(), Config::default())
        .await
        .unwrap();
    let source = home.path().join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("module.toml"),
        "schema=1\nid='review'\nname='Review'\nversion='1.0.0'\napi_version='1'\nentry='page.html'\npermissions=['app.open','storage']\n[[config.fields]]\nkey='label'\ntype='text'\nlabel='Label'\ndefault='old'\n").unwrap();
    std::fs::write(source.join("page.html"), "first").unwrap();
    git::init_checkout(&source, "initial").unwrap();
    let url = format!("file://{}", source.display());
    let key = signing::SigningKey::generate(&aws_lc_rs::signature::ML_DSA_65_SIGNING).unwrap();
    let replacement =
        signing::SigningKey::generate(&aws_lc_rs::signature::ML_DSA_65_SIGNING).unwrap();
    let trusted = state.config().trusted_module_keys.len();
    let prepare = |action: &str| Lifecycle {
        action: action.into(),
        url: url.clone(),
        id: "review".into(),
        review_git: true,
        preview: true,
        ..Default::default()
    };
    async fn preview(state: &Arc<AppState>, request: Lifecycle) -> Value {
        let res = run_lifecycle(state, request, false).await.unwrap();
        let data: Value =
            serde_json::from_slice(&to_bytes(res.into_body(), 65536).await.unwrap()).unwrap();
        data["plan"].clone()
    }
    let apply = |action: &str, plan: &Value, decision: &str| Lifecycle {
        confirmation: plan["confirmation"].as_str().unwrap().to_owned(),
        approve_once: decision.to_owned(),
        preview: false,
        ..prepare(action)
    };
    let unsigned = preview(&state, prepare("install")).await;
    assert_eq!(unsigned["publisher"]["signed"], false);
    assert!(
        run_lifecycle(&state, apply("install", &unsigned, ""), false)
            .await
            .is_err()
    );
    let signature = signing::sign_tree(&source, &key).unwrap();
    git::commit_all(&source, "sign").unwrap();
    let plan = preview(&state, prepare("install")).await;
    assert_eq!(plan["publisher"]["public_key"], signature.public_key);
    assert_eq!(plan["publisher"]["trusted"], false);
    assert_eq!(plan["digest"], unsigned["digest"]);
    assert_ne!(plan["confirmation"], unsigned["confirmation"]);
    let approve = || apply("install", &plan, &signature.fingerprint);
    assert!(run_lifecycle(&second, approve(), false).await.is_err());
    assert!(
        run_lifecycle(&state, apply("install", &plan, "unsigned"), false)
            .await
            .is_err()
    );
    assert!(
        state
            .modules
            .install_from_source_with_options(&url, None, true)
            .is_err()
    );
    signing::sign_tree(&source, &replacement).unwrap();
    git::commit_all(&source, "different signer, identical files").unwrap();
    assert!(run_lifecycle(&state, approve(), false).await.is_err());
    assert!(state.modules.get("review").is_none());
    let latest = preview(&state, prepare("install")).await;
    let one = || {
        apply(
            "install",
            &latest,
            latest["publisher"]["fingerprint"].as_str().unwrap(),
        )
    };
    assert_eq!(
        run_lifecycle(&state, one(), false).await.unwrap().status(),
        StatusCode::OK
    );
    assert!(!state.modules.get("review").unwrap().grants("app.open"));
    assert_eq!(state.config().trusted_module_keys.len(), trusted);
    let grant = || {
        state
            .modules
            .set_permissions("review", vec!["app.open".into(), "storage".into()])
            .unwrap()
    };
    grant();
    state
        .modules
        .set_config("review", [("label".to_owned(), json!("keep"))].into())
        .unwrap();
    let data = state.paths.module_dir("review").join("data");
    let owner = || state.modules.get("review").unwrap().state.agent_lineage;
    let mut previous_owner = owner();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("file"), "runtime").unwrap();
    let host_data = state.paths.data_dir.join("module-data");
    std::fs::create_dir_all(&host_data).unwrap();
    std::fs::write(host_data.join("review.json"), "{}").unwrap();
    std::fs::write(source.join("page.html"), "new release").unwrap();
    git::commit_all(&source, "invalid signature").unwrap();
    assert!(
        run_lifecycle(&state, prepare("update"), false)
            .await
            .is_err()
    );
    signing::sign_tree(&source, &replacement).unwrap();
    git::commit_all(&source, "signed new release").unwrap();
    let update = preview(&state, prepare("update")).await;
    assert_eq!(update["signer_changed"], false);
    assert_eq!(update["publisher"]["trusted"], false);
    assert!(
        run_lifecycle(&state, apply("update", &update, ""), false)
            .await
            .is_err()
    );
    let approved = apply(
        "update",
        &update,
        update["publisher"]["fingerprint"].as_str().unwrap(),
    );
    assert_eq!(
        run_lifecycle(&state, approved, false)
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(state.modules.get("review").unwrap().grants("app.open"));
    assert_eq!(owner(), previous_owner);
    for signer in [Some(&key), None, None, Some(&replacement)] {
        if let Some(signer) = signer {
            signing::sign_tree(&source, signer).unwrap();
        } else {
            let _ = std::fs::remove_file(source.join(signing::SIGNATURE_FILE));
        }
        git::commit_all(&source, "review identity").unwrap();
        let next = preview(&state, prepare("update")).await;
        let changed = next["previous_signer"] != next["git_signer"];
        assert_eq!(next["signer_changed"], changed);
        assert_eq!(next["source_changed"], false);
        let decision = next["git_signer"].as_str().unwrap();
        let approved = apply("update", &next, decision);
        assert_eq!(
            run_lifecycle(&state, approved, false)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let module = state.modules.get("review").unwrap();
        assert_eq!(owner() != previous_owner, changed);
        previous_owner = owner();
        assert_eq!(module.state.granted_permissions.is_empty(), changed);
        assert_eq!(module.state.config["label"], "keep");
        assert_eq!(
            std::fs::read_to_string(data.join("file")).unwrap(),
            "runtime"
        );
        assert!(host_data.join("review.json").exists());
        grant();
    }
    let history = state.modules.history().unwrap();
    let point = history
        .code
        .iter()
        .find(|s| s.git_signer.as_deref() == Some("unsigned"))
        .unwrap();
    let restore = state
        .modules
        .prepare_restore("review", &point.snapshot)
        .unwrap();
    let rollback = state.modules.preview(&restore).unwrap();
    assert!(rollback.signer_changed && !rollback.source_changed);
    let restored = state
        .modules
        .apply(restore, Some(&rollback.confirmation))
        .unwrap();
    assert!(restored.granted_permissions.is_empty());
    let restarted = crate::modules::ModuleStore::load(state.paths.clone())
        .await
        .unwrap();
    let after = restarted.get("review").unwrap();
    assert_ne!(after.state.agent_lineage, previous_owner);
    assert_eq!(after.state.agent_lineage, owner());
    assert!(after.state.granted_permissions.is_empty());
    assert_eq!(after.state.config["label"], "keep");
    git::run(
        &source,
        &["reset", "--hard", latest["git_revision"].as_str().unwrap()],
    )
    .unwrap();
    state.modules.remove("review").unwrap();
    assert!(run_lifecycle(&state, one(), false).await.is_err());
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Lifecycle {
    #[serde(skip_serializing_if = "Option::is_none")]
    config_revision: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    review_git: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    approve_once: String,
    action: String,
    id: String,
    snapshot: String,
    source: String,
    target_source: String,
    preview: bool,
    confirmation: String,
    path: String,
    url: String,
    branch: String,
    allow_unsigned: bool,
    index_id: String,
    index_version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    index_source: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    index_digest: String,
}

async fn local_lifecycle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Lifecycle>,
) -> Response {
    node_lifecycle(State(state), Path("local".to_owned()), headers, Json(body)).await
}

async fn node_lifecycle(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Lifecycle>,
) -> Response {
    if api_auth_level(&state, &headers) != AuthLevel::Privileged {
        return (StatusCode::FORBIDDEN, "privileged session required").into_response();
    }
    if node != "local" {
        return forward_peer_module(
            &state,
            &node,
            "lifecycle",
            Method::POST,
            "",
            Some(json!(body)),
        )
        .await;
    }
    lifecycle(&state, body).await
}

async fn peer_lifecycle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Lifecycle>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    lifecycle(&state, body).await
}

async fn lifecycle(state: &Arc<AppState>, body: Lifecycle) -> Response {
    match run_lifecycle(state, body, false).await {
        Ok(response) => response,
        Err(error) if error.is::<crate::modules::store::StalePlan>() => {
            api_error(StatusCode::BAD_REQUEST, "stale_digest", error.to_string())
        }
        Err(error) => (StatusCode::BAD_REQUEST, format!("{error:#}")).into_response(),
    }
}

async fn run_lifecycle(
    state: &Arc<AppState>,
    body: Lifecycle,
    legacy_update: bool,
) -> Result<Response> {
    use crate::modules::store::GitPolicy;
    use crate::modules::{index, manifest::host_platform};
    let policy = if body.review_git {
        if legacy_update
            || body.allow_unsigned
            || !matches!(body.action.as_str(), "install" | "update")
        {
            bail!("invalid Git review request");
        }
        GitPolicy::ReviewRelease
    } else {
        GitPolicy::traditional(body.allow_unsigned)
    };
    if !body.approve_once.is_empty() && (!body.review_git || body.preview) {
        bail!("release approval requires a reviewed Git change");
    }
    let store = Arc::clone(&state.modules);
    store.attach_sidecars(&state.sidecars);
    let id = body.id.clone();
    let event = format!("module.{}", body.action);
    let change = match body.action.as_str() {
        "index_sources" | "index_add" | "index_remove" | "index_catalog" | "index_local" => {
            return catalog::manage(state, &body).await;
        }
        "history" => {
            let history = tokio::task::spawn_blocking(move || store.history()).await??;
            return Ok(Json(history).into_response());
        }
        "delete_data" | "restore_data" if body.preview => {
            bail!("data operations require an explicit request")
        }
        "delete_data" => {
            tokio::task::spawn_blocking(move || {
                store.delete_data(&body.id, &body.snapshot, &body.source)
            })
            .await??;
            state.audit(&event, json!({ "module": id }));
            return Ok(Json(json!({"ok":true})).into_response());
        }
        "restore_data" => {
            let result = tokio::task::spawn_blocking(move || {
                store.restore_data_checked(
                    &id,
                    &body.snapshot,
                    &body.source,
                    &body.target_source,
                    body.config_revision,
                )
            })
            .await?;
            return Ok(finish_install(state, result, &event, None).await);
        }
        "remove" if !body.preview => {
            return Ok(remove_checked(state, id, body.config_revision).await);
        }
        "restore" => {
            let modules = Arc::clone(&store);
            tokio::task::spawn_blocking(move || modules.prepare_restore(&id, &body.snapshot))
                .await??
        }
        "install" | "update" => {
            let mut index_id = body.index_id.trim().to_owned();
            let mut source = body.index_source.clone();
            let mut index_base = None;
            if body.action == "update" {
                if !source.is_empty() {
                    bail!("updates use the installed module's index");
                }
                let current = store.get(&id).context("module not installed")?;
                if current.state.source.starts_with("index:") {
                    source = catalog::update_source(&state.config(), &id, &current.state.source)?;
                    index_id = id.clone();
                    index_base = Some(current.state.installed_at);
                } else {
                    index_id.clear();
                }
            }
            if !index_id.is_empty() {
                let pin = body.index_version.trim();
                let candidate = if source.starts_with("machine:") {
                    if body.action == "install" && (pin.is_empty() || body.index_digest.is_empty())
                    {
                        bail!("refresh the machine index before installing");
                    }
                    if legacy_update {
                        bail!("review shared code in Settings before updating");
                    }
                    catalog::prepare_shared(state, &source, &index_id, pin, &body.index_digest)
                        .await?
                } else {
                    let url = catalog::index_url(&state.config(), &source)?;
                    let index = index::fetch(&state.index_client, &url).await?;
                    let target = index.resolve(
                        &index_id,
                        (!pin.is_empty()).then_some(pin),
                        &host_platform(),
                        index::MODULE_API_VERSION,
                    )?;
                    if !body.index_digest.is_empty()
                        && !target
                            .distribution
                            .tree_sha256
                            .eq_ignore_ascii_case(&body.index_digest)
                    {
                        bail!("module index changed; refresh before installing");
                    }
                    index::prepare(&state.index_client, Arc::clone(&store), target).await?
                };
                match index_base {
                    Some(base) => candidate.for_index_update(base),
                    None => candidate,
                }
            } else {
                let modules = Arc::clone(&store);
                tokio::task::spawn_blocking(move || {
                    if body.action == "update" {
                        modules.prepare_git(&id, policy)
                    } else if !body.url.trim().is_empty() {
                        let branch = body.branch.trim();
                        modules.prepare_remote(
                            body.url.trim(),
                            (!branch.is_empty()).then_some(branch),
                            policy,
                        )
                    } else if !body.path.trim().is_empty() {
                        modules.prepare_local(std::path::Path::new(body.path.trim()))
                    } else {
                        bail!("a module path, URL or index ID is required")
                    }
                })
                .await??
            }
        }
        _ => bail!("unknown module lifecycle action"),
    };
    if body.preview {
        let plan = tokio::task::spawn_blocking(move || store.preview(&change)).await??;
        return Ok(Json(json!({"plan": plan})).into_response());
    }
    if !legacy_update && body.confirmation.is_empty() {
        bail!("preview the change and confirm the plan first");
    }
    let (result, audit) = tokio::task::spawn_blocking(move || -> Result<_> {
        let audit = if !legacy_update {
            let plan = store.preview(&change)?;
            if plan.confirmation != body.confirmation {
                bail!(crate::modules::store::StalePlan("change plan expired; compare the current versions again"));
            }
            if body.review_git {
                let required = plan.publisher.as_ref().filter(|p| !p.trusted)
                    .map(|p| p.fingerprint.as_deref().unwrap_or("unsigned")).unwrap_or_default();
                if required != body.approve_once {
                    bail!("approve this exact release after reviewing its publisher and changes");
                }
            }
            Some(json!({"digest":plan.digest, "git_revision":plan.git_revision, "publisher":plan.publisher,
                "approved_once": !body.approve_once.is_empty(), "source_changed":plan.source_changed,
                "signer_changed": plan.signer_changed, "previous_signer":plan.previous_signer, "git_signer": plan.git_signer,
                "customized":plan.customized, "rollback":plan.rollback}))
        } else { None };
        let result = store.apply(
            change,
            (!legacy_update).then_some(body.confirmation.as_str()),
        )?;
        Ok((result, audit))
    })
    .await??;
    Ok(finish_install(state, Ok(result), &event, audit).await)
}

pub(super) async fn sync_module(
    State(state): State<Arc<AppState>>,
    Path((peer_id, module_id)): Path<(String, String)>,
) -> Response {
    let Some(module) = state.modules.get(&module_id) else {
        return (StatusCode::NOT_FOUND, "module not found").into_response();
    };
    let peer = match peer_by_id(&state, &peer_id) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let peer_url = match state.peer_url(&peer) {
        Some(url) => url,
        None => return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response(),
    };
    let key = match crate::modules::signing::load_or_create_key(&state.paths) {
        Ok(key) => key,
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
        }
    };
    let temporary = match tempfile::Builder::new()
        .prefix("orqella-module-sync-")
        .tempfile_in(&state.paths.runtime_dir)
    {
        Ok(file) => file.into_temp_path(),
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not create sync archive: {error}"),
            )
                .into_response();
        }
    };
    let export_path = temporary.to_path_buf();
    let result = tokio::task::spawn_blocking(move || {
        crate::modules::package::export_signed_to(&module, &key, &export_path)
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
        }
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("module sync export worker failed: {error}"),
            )
                .into_response();
        }
    }
    let file = match tokio::fs::File::open(temporary.to_path_buf()).await {
        Ok(file) => file,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not open sync archive: {error}"),
            )
                .into_response();
        }
    };
    let target = format!(
        "{}/api/v1/peer/modules/import",
        peer_url.trim_end_matches('/')
    );
    let response = state
        .client
        .post(target)
        .header("X-Orqella", "1")
        .header("X-Orqella-Peer-Token", &peer.token)
        .header("Content-Type", "application/zip")
        .body(reqwest::Body::from(file))
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await;
    match response {
        Ok(response) if response.status().is_success() => {
            state.audit(
                "module.sync",
                json!({ "module": module_id, "peer": peer_id }),
            );
            Json(json!({ "ok": true, "peer": peer_id, "module": module_id })).into_response()
        }
        Ok(response) => module_failure(response, &peer.name).await,
        Err(error) => target_error(error),
    }
}

pub(super) async fn list_modules(State(state): State<Arc<AppState>>) -> Response {
    module_inventory(state, InventoryAudience::Local).await
}

pub(super) enum InventoryAudience {
    Local,
    Peer,
}

#[derive(Serialize)]
struct InventoryEntry {
    access_revision: uuid::Uuid,
    #[serde(flatten)]
    module: crate::modules::store::ModuleView,
    sidecar: crate::modules::sidecar::SidecarStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    ws_token: Option<String>,
}

pub(super) async fn module_inventory(
    state: Arc<AppState>,
    audience: InventoryAudience,
) -> Response {
    // A cold list can wait on Git for every checkout. Keep that work off
    // the executor threads handling other API, asset and WebSocket traffic.
    let store = Arc::clone(&state.modules);
    // Read before taking the snapshot: a concurrent commit can cause one
    // redundant refresh, but never a missed change during the Git probes.
    let access_revision = *store.watch_access().borrow();
    let machine = state.config().machine_id.clone();
    let peer_machine = matches!(audience, InventoryAudience::Peer).then(|| machine.clone());
    let Ok(views) =
        tokio::task::spawn_blocking(move || store.inventory(peer_machine.as_deref())).await
    else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "module inventory unavailable",
        )
            .into_response();
    };
    let modules = views
        .into_iter()
        .map(|module| InventoryEntry {
            access_revision,
            sidecar: state.sidecars.status(&module.manifest.id),
            ws_token: matches!(audience, InventoryAudience::Local).then(|| {
                state.ws_token_for(
                    &module.manifest.id,
                    module.grant_ids.get("backend").copied(),
                )
            }),
            module,
        })
        .collect::<Vec<_>>();
    ([(module_pages::MACHINE_ID_HEADER, machine)], Json(modules)).into_response()
}

pub(super) async fn module_detail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.modules.get(&id) {
        Some(module) => {
            // Derive the local startup comparison from the same installation
            // snapshot as the live instance. Never hash a whole inventory on boot.
            let machine = state.config().machine_id.clone();
            let snapshot = module.clone();
            let store = Arc::clone(&state.modules);
            let (continuity, approval) = tokio::task::spawn_blocking(move || {
                (
                    snapshot.resume_id(&machine),
                    store.approval_id(&snapshot, &machine),
                )
            })
            .await
            .unwrap_or_default();
            Json(json!({
                "manifest": module.manifest.summary(),
                "page_continuity": continuity,
                "approval_continuity": approval,
                "enabled": module.state.enabled,
                "granted_permissions": module.state.granted_permissions,
                "grant_ids": module.grant_ids(),
                "instance_id": module.grant_id(""),
                "pending_permissions": module.state.pending_permissions,
                "config_schema": module.manifest.config,
                "config_revision": module.state.config_revision,
                "config_changes": module.state.config_changes,
                "config": module.state.config,
                "sidecar_running": state.sidecars.is_running(&id),
                "sidecar": state.sidecars.status(&id),
                "signature": signature_report(&state, &module),
                "ws_token": state.ws_token_for(&id, module.grant_id("backend")),
            }))
            .into_response()
        }
        None => (StatusCode::NOT_FOUND, "module not found").into_response(),
    }
}

fn signature_report(state: &AppState, module: &crate::modules::store::InstalledModule) -> Value {
    if !module
        .root
        .join(crate::modules::signing::SIGNATURE_FILE)
        .exists()
    {
        return json!({ "signed": false, "trusted": false, "fingerprint": null });
    }
    let verified = crate::modules::signing::verify_tree(
        &module.root,
        &state.config().trusted_module_keys,
        false,
        true,
    )
    .ok();
    json!({
        "signed": true,
        "signature_valid": verified.is_some(),
        "trusted": verified.as_ref().is_some_and(|report| report.trusted),
        "fingerprint": verified.as_ref().and_then(|report| report.fingerprint.as_ref()),
        "public_key": verified.as_ref().and_then(|report| report.public_key.as_ref()),
    })
}

pub(super) async fn remove_module(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    remove_checked(&state, id, None).await
}

async fn remove_checked(
    state: &Arc<AppState>,
    id: String,
    expected: Option<uuid::Uuid>,
) -> Response {
    state.modules.attach_sidecars(&state.sidecars);
    let modules = Arc::clone(&state.modules);
    let remove_id = id.clone();
    let result =
        tokio::task::spawn_blocking(move || modules.remove_checked(&remove_id, expected)).await;
    match result {
        Ok(Ok(())) => {
            state.invalidate_ws_token(&id);
            state.audit("module.remove", json!({ "module": id }));
            Json(json!({ "ok": true, "kept_data": true })).into_response()
        }
        Ok(Err(error)) => (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("module remove worker failed: {error}"),
        )
            .into_response(),
    }
}

pub(super) async fn restart_sidecar(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let Some(module) = state.modules.get(&id) else {
        return (StatusCode::NOT_FOUND, "module not found").into_response();
    };
    if module.manifest.backend.kind != BackendKind::Sidecar {
        return (StatusCode::BAD_REQUEST, "module has no sidecar").into_response();
    }
    if !module.manifest.backend.supported_here() {
        return api_error(
            StatusCode::CONFLICT,
            "unsupported",
            "sidecar is not supported on this platform",
        );
    }
    if !module.grants("backend") {
        return api_error(
            StatusCode::FORBIDDEN,
            "grant_required",
            "module has not been granted the backend permission",
        );
    }
    if !module.state.enabled {
        return (StatusCode::CONFLICT, "module is disabled").into_response();
    }
    state.sidecars.stop(&id);
    match state.sidecars.start(&module).await {
        Ok(()) => {
            state.audit("module.sidecar.restart", json!({ "module": id }));
            Json(json!({
                "ok": true,
                "sidecar": state.sidecars.status(&id),
            }))
            .into_response()
        }
        Err(error) => {
            let sidecar = state.sidecars.record_failure(&id, error.to_string());
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "ok": false,
                    "error": error.to_string(),
                    "sidecar": sidecar,
                })),
            )
                .into_response()
        }
    }
}

pub(super) async fn module_log(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let Some(_module) = state.modules.get(&id) else {
        return (StatusCode::NOT_FOUND, "module not found").into_response();
    };
    let path = state.sidecars.log_path(&id);
    let text = tokio::task::spawn_blocking(move || read_log_tail(&path))
        .await
        .unwrap_or_default();
    Json(json!({ "module": id, "text": text })).into_response()
}

fn read_log_tail(path: &std::path::Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL_BYTES: u64 = 64 * 1024;
    const TAIL_CHARS: usize = 30_000;
    let Ok(mut file) = crate::util::open_read_no_follow(path) else {
        return String::new();
    };
    let Ok(len) = file.metadata().map(|metadata| metadata.len()) else {
        return String::new();
    };
    if len > TAIL_BYTES && file.seek(SeekFrom::End(-(TAIL_BYTES as i64))).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let skip = text.chars().count().saturating_sub(TAIL_CHARS);
    text.chars().skip(skip).collect()
}

pub(super) async fn list_trusted_keys(State(state): State<Arc<AppState>>) -> Response {
    Json(state.config().trusted_module_keys.clone()).into_response()
}

#[derive(Deserialize)]
pub(super) struct TrustedKeyInput {
    public_key: String,
    #[serde(default)]
    label: String,
}

pub(super) async fn add_trusted_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<TrustedKeyInput>,
) -> Response {
    let supplied = headers
        .get("x-orqella-admin-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if !constant_time_eq(supplied.as_bytes(), state.admin_token.as_bytes()) {
        return (StatusCode::UNAUTHORIZED, "invalid admin token").into_response();
    }
    let public_key = body.public_key.trim();
    if !crate::modules::signing::valid_public_key(public_key) {
        return (
            StatusCode::BAD_REQUEST,
            "expected an ML-DSA-65 hex public key",
        )
            .into_response();
    }
    let already_trusted = state
        .config()
        .trusted_module_keys
        .iter()
        .any(|key| key.public_key.eq_ignore_ascii_case(public_key));
    if !already_trusted {
        let trusted = crate::config::TrustedKey {
            public_key: public_key.to_string(),
            label: body.label,
        };
        if let Err(error) = state.update_config(|config| {
            config.trusted_module_keys.push(trusted);
        }) {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
        state
            .modules
            .set_trusted_keys(state.config().trusted_module_keys.clone());
    }
    state.audit("trusted_key.add", json!({ "public_key": public_key }));
    Json(json!({ "ok": true })).into_response()
}

pub(super) async fn export_module(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let Some(module) = state.modules.get(&id) else {
        return (StatusCode::NOT_FOUND, "module not found").into_response();
    };
    let key = match crate::modules::signing::load_or_create_key(&state.paths) {
        Ok(key) => key,
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
        }
    };
    let temporary = match tempfile::Builder::new()
        .prefix("orqella-module-export-")
        .tempfile_in(&state.paths.runtime_dir)
    {
        Ok(file) => file,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not create export file: {error}"),
            )
                .into_response();
        }
    };
    let export_path = temporary.path().to_path_buf();
    let result = tokio::task::spawn_blocking(move || {
        crate::modules::package::export_signed_to(&module, &key, &export_path)
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
        }
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("module export worker failed: {error}"),
            )
                .into_response();
        }
    }
    let temp_path = temporary.into_temp_path();
    let file = match tokio::fs::File::open(temp_path.to_path_buf()).await {
        Ok(file) => file,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not open module export: {error}"),
            )
                .into_response();
        }
    };
    let body = stream::unfold(
        (file, temp_path, vec![0_u8; 64 * 1024]),
        |(mut file, temp_path, mut buffer)| async move {
            match file.read(&mut buffer).await {
                Ok(0) => None,
                Ok(read) => Some((
                    Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&buffer[..read])),
                    (file, temp_path, buffer),
                )),
                Err(error) => Some((
                    Err::<Bytes, std::io::Error>(error),
                    (file, temp_path, buffer),
                )),
            }
        },
    );
    (
        [
            (header::CONTENT_TYPE, "application/zip".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{id}.orqella-module.zip\""),
            ),
        ],
        Body::from_stream(body),
    )
        .into_response()
}

pub(super) async fn peer_import_module(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    import_module(State(state), body).await
}

pub(super) async fn import_module(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    state.modules.attach_sidecars(&state.sidecars);
    let modules = Arc::clone(&state.modules);
    let trusted = state.config().trusted_module_keys.clone();
    let result = tokio::task::spawn_blocking(move || {
        let temp = crate::modules::package::import(&body)?;
        crate::modules::signing::verify_tree(temp.path(), &trusted, false, false)?;
        modules.install_from_path_restricted(temp.path())
    })
    .await;
    let installed = match result {
        Ok(result) => result,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("module import worker failed: {error}"),
            )
                .into_response();
        }
    };
    finish_install(&state, installed, "module.import", None).await
}

#[derive(Deserialize, Serialize)]
pub(super) struct InstallModule {
    #[serde(default)]
    path: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    branch: String,
    #[serde(default)]
    allow_unsigned: bool,
    /// Install by module ID from the configured module index.
    #[serde(default)]
    index_id: String,
    /// Optional version pin for an index install.
    #[serde(default)]
    index_version: String,
}

pub(super) async fn get_module_index(State(state): State<Arc<AppState>>) -> Response {
    let config = state.config();
    match crate::modules::index::fetch(&state.index_client, &config.modules.index_url).await {
        Ok(index) => {
            // Customization checks hash the installed trees and run Git.
            match tokio::task::spawn_blocking(move || {
                index.catalog(
                    &state.modules,
                    &crate::modules::manifest::host_platform(),
                    crate::modules::index::MODULE_API_VERSION,
                    &config.modules.index_url,
                )
            })
            .await
            {
                Ok(catalog) => Json(catalog).into_response(),
                Err(error) => {
                    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
                }
            }
        }
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            format!("module index unavailable: {error:#}"),
        )
            .into_response(),
    }
}

// A peer cannot expire the hub session or trigger client transport retries.
// Accept only module-domain codes, never arbitrary upstream headers.
async fn module_failure(response: reqwest::Response, name: &str) -> Response {
    let status = response.status();
    if status == StatusCode::UNAUTHORIZED {
        return target_unauthorized();
    }
    let header_code = response.headers().get("x-orqella-error").cloned();
    let Ok(bytes) = peers::read_reply(response, 64 * 1024).await else {
        return invalid_target_response();
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return invalid_target_response();
    };
    if status == StatusCode::METHOD_NOT_ALLOWED
        || (status == StatusCode::NOT_FOUND && text.trim().is_empty())
    {
        return api_error(
            StatusCode::BAD_GATEWAY,
            "unsupported",
            format!("{name} does not support this operation; update Orqella on that machine"),
        );
    }
    let value = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
    let code = header_code
        .as_ref()
        .and_then(|v| v.to_str().ok())
        .or_else(|| value["code"].as_str());
    let message = value["error"]
        .as_str()
        .or_else(|| value.as_str())
        .unwrap_or(text);
    let message = format!("{name}: {message}");
    if !status.is_client_error() {
        return api_error(StatusCode::BAD_GATEWAY, "target_failure", message);
    }
    match code {
        Some("stale_revision") => api_error(status, "stale_revision", message),
        Some("stale_digest") => api_error(status, "stale_digest", message),
        Some("review_required") => api_error(status, "review_required", message),
        Some("grant_required") => api_error(status, "grant_required", message),
        Some("unsupported") => api_error(status, "unsupported", message),
        _ => (status, message).into_response(),
    }
}

async fn module_reply(result: reqwest::Result<reqwest::Response>, name: &str) -> Response {
    let response = match result {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => return module_failure(response, name).await,
        Err(error) => return target_error(error),
    };
    let Ok(bytes) = peers::read_reply(response, peers::JSON_LIMIT).await else {
        return invalid_target_response();
    };
    let Ok(Value::Object(mut value)) = serde_json::from_slice(&bytes) else {
        return invalid_target_response();
    };
    value.remove("ws_token");
    if let Some(module) = value.get_mut("module").and_then(Value::as_object_mut) {
        // Peer-origin socket credentials must never be reused by the hub.
        module.remove("ws_token");
    }
    Json(value).into_response()
}

pub(super) async fn node_module_index(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
) -> Response {
    if node == "local" {
        return get_module_index(State(state)).await;
    }
    let peer = match peer_by_id(&state, &node) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let response = state
        .client
        .get(format!(
            "{}/api/v1/peer/module-index",
            url.trim_end_matches('/')
        ))
        .header("X-Orqella-Peer-Token", &peer.token)
        .timeout(Duration::from_secs(PEER_MODULE_INDEX_TIMEOUT_SECS))
        .send()
        .await;
    module_reply(response, &peer.name).await
}

pub(super) async fn peer_module_index(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    get_module_index(State(state)).await
}

pub(super) async fn node_install_module(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
    Json(body): Json<InstallModule>,
) -> Response {
    if node == "local" {
        return install_module(State(state), Json(body)).await;
    }
    let peer = match peer_by_id(&state, &node) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let response = state
        .client
        .post(format!(
            "{}/api/v1/peer/modules/install",
            url.trim_end_matches('/')
        ))
        .header("X-Orqella-Peer-Token", &peer.token)
        .json(&body)
        .timeout(Duration::from_secs(PEER_MODULE_INSTALL_TIMEOUT_SECS))
        .send()
        .await;
    module_reply(response, &peer.name).await
}

pub(super) async fn peer_install_module(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<InstallModule>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    state.audit("peer.module.install", json!({ "remote": true }));
    install_module(State(state), Json(body)).await
}

async fn forward_peer_module(
    state: &Arc<AppState>,
    node: &str,
    id: &str,
    method: Method,
    suffix: &str,
    body: Option<Value>,
) -> Response {
    if let Err(error) = util::validate_module_id(id) {
        return (StatusCode::BAD_REQUEST, error.to_string()).into_response();
    }
    let peer = match peer_by_id(state, node) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let target = format!(
        "{}/api/v1/peer/modules/{}{}",
        url.trim_end_matches('/'),
        id,
        suffix
    );
    let mut request = peers::with_auth(state.client.request(method, target), &peer)
        .timeout(Duration::from_secs(PEER_MODULE_MANAGE_TIMEOUT_SECS));
    if let Some(body) = body {
        request = request.json(&body);
    }
    module_reply(request.send().await, &peer.name).await
}

async fn forward_peer_module_export(state: &Arc<AppState>, node: &str, id: &str) -> Response {
    if let Err(error) = util::validate_module_id(id) {
        return (StatusCode::BAD_REQUEST, error.to_string()).into_response();
    }
    let peer = match peer_by_id(state, node) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let response = state
        .client
        .get(format!(
            "{}/api/v1/peer/modules/{}/export",
            url.trim_end_matches('/'),
            id
        ))
        .header("X-Orqella-Peer-Token", &peer.token)
        .timeout(Duration::from_secs(PEER_MODULE_EXPORT_TIMEOUT_SECS))
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => return target_error(error),
    };
    let status = response.status();
    if !status.is_success() {
        return module_failure(response, &peer.name).await;
    }
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/zip")
        .to_string();
    let disposition = response
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| format!("attachment; filename=\"{id}.orqella-module.zip\""));
    let body = Body::from_stream(response.bytes_stream());
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        body,
    )
        .into_response()
}

pub(super) async fn node_module_enable(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    if node == "local" {
        return enable_module(State(state), Path(id)).await;
    }
    forward_peer_module(&state, &node, &id, Method::POST, "/enable", Some(json!({}))).await
}

pub(super) async fn node_module_disable(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    if node == "local" {
        return disable_module(State(state), Path(id)).await;
    }
    forward_peer_module(
        &state,
        &node,
        &id,
        Method::POST,
        "/disable",
        Some(json!({})),
    )
    .await
}

pub(super) async fn unchecked_edit() -> Response {
    (
        StatusCode::PRECONDITION_REQUIRED,
        Json(json!({
            "code":"review_required",
            "error":"Refresh the module and use reviewed permissions or checked settings."
        })),
    )
        .into_response()
}

// Distinct routes prevent an older hub or peer from silently ignoring a
// revision field it does not understand on the original API 1.1 endpoint.
#[derive(Deserialize, Serialize)]
pub(super) struct ReviewedPermissions {
    permission_revision: String,
    permissions: Vec<String>,
    #[serde(default)]
    sandbox_acknowledged: bool,
}

pub(super) async fn node_reviewed_permissions(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
    Json(body): Json<ReviewedPermissions>,
) -> Response {
    if node == "local" {
        return apply_permissions(state, id, body).await;
    }
    forward_peer_module(
        &state,
        &node,
        &id,
        Method::POST,
        "/permissions/reviewed",
        Some(json!(body)),
    )
    .await
}

pub(super) async fn peer_reviewed_permissions(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<ReviewedPermissions>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    apply_permissions(state, id, body).await
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckedConfig {
    config_revision: uuid::Uuid,
    changes: std::collections::BTreeMap<String, Value>,
}

pub(super) async fn node_checked_config(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
    Json(body): Json<CheckedConfig>,
) -> Response {
    if node == "local" {
        return apply_config(state, id, body).await;
    }
    forward_peer_module(
        &state,
        &node,
        &id,
        Method::POST,
        "/config/checked",
        Some(json!(body)),
    )
    .await
}

pub(super) async fn peer_checked_config(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CheckedConfig>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    apply_config(state, id, body).await
}

pub(super) async fn node_module_log(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    if node == "local" {
        return module_log(State(state), Path(id)).await;
    }
    forward_peer_module(&state, &node, &id, Method::GET, "/log", None).await
}

pub(super) async fn node_module_restart_sidecar(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    if node == "local" {
        return restart_sidecar(State(state), Path(id)).await;
    }
    forward_peer_module(
        &state,
        &node,
        &id,
        Method::POST,
        "/sidecar/restart",
        Some(json!({})),
    )
    .await
}

pub(super) async fn node_module_update(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
    body: Option<Json<UpdateModuleGit>>,
) -> Response {
    if node == "local" {
        return update_module_git(State(state), Path(id), body).await;
    }
    let payload = body
        .map(|Json(body)| json!(body))
        .unwrap_or_else(|| json!({}));
    forward_peer_module(&state, &node, &id, Method::POST, "/update", Some(payload)).await
}

pub(super) async fn node_module_checkpoint(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
    Json(body): Json<CheckpointModule>,
) -> Response {
    if node == "local" {
        return checkpoint_module(State(state), Path(id), Json(body)).await;
    }
    forward_peer_module(
        &state,
        &node,
        &id,
        Method::POST,
        "/checkpoint",
        Some(json!(body)),
    )
    .await
}

pub(super) async fn node_module_remove(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    if node == "local" {
        return remove_module(State(state), Path(id)).await;
    }
    forward_peer_module(&state, &node, &id, Method::DELETE, "", None).await
}

pub(super) async fn node_module_export(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    if node == "local" {
        return export_module(State(state), Path(id)).await;
    }
    forward_peer_module_export(&state, &node, &id).await
}

pub(super) async fn peer_module_enable(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    enable_module(State(state), Path(id)).await
}

pub(super) async fn peer_module_disable(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    disable_module(State(state), Path(id)).await
}

pub(super) async fn peer_unchecked_edit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    unchecked_edit().await
}

pub(super) async fn peer_module_log(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    module_log(State(state), Path(id)).await
}

pub(super) async fn peer_module_restart_sidecar(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    restart_sidecar(State(state), Path(id)).await
}

pub(super) async fn peer_module_update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Option<Json<UpdateModuleGit>>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    update_module_git(State(state), Path(id), body).await
}

pub(super) async fn peer_module_checkpoint(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CheckpointModule>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    checkpoint_module(State(state), Path(id), Json(body)).await
}

pub(super) async fn peer_module_remove(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    remove_module(State(state), Path(id)).await
}

pub(super) async fn peer_module_export(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    export_module(State(state), Path(id)).await
}

pub(super) async fn install_module(
    State(state): State<Arc<AppState>>,
    Json(body): Json<InstallModule>,
) -> Response {
    state.modules.attach_sidecars(&state.sidecars);
    let url = body.url.trim().to_string();
    let branch = body.branch.trim().to_string();
    let path = body.path.trim().to_string();
    let allow_unsigned = body.allow_unsigned;
    let index_id = body.index_id.trim().to_string();
    let index_version = body.index_version.trim().to_string();

    if !index_id.is_empty() {
        let config = state.config();
        let index = match crate::modules::index::fetch(
            &state.index_client,
            &config.modules.index_url,
        )
        .await
        {
            Ok(index) => index,
            Err(error) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    format!("module index unavailable: {error:#}"),
                )
                    .into_response();
            }
        };
        let target = match index.resolve(
            &index_id,
            (!index_version.is_empty()).then_some(index_version.as_str()),
            &crate::modules::manifest::host_platform(),
            crate::modules::index::MODULE_API_VERSION,
        ) {
            Ok(target) => target,
            Err(error) => return (StatusCode::BAD_REQUEST, format!("{error:#}")).into_response(),
        };
        let installed_version = target.version.clone();
        let installed =
            crate::modules::index::install(&state.index_client, Arc::clone(&state.modules), target)
                .await;
        return finish_install(
            &state,
            installed,
            "module.index_install",
            Some(json!({ "index": index_id, "version": installed_version })),
        )
        .await;
    }

    if url.is_empty() && path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            "module path, repository URL, or index ID is required",
        )
            .into_response();
    }
    let modules = Arc::clone(&state.modules);
    let result = tokio::task::spawn_blocking(move || {
        if !url.is_empty() {
            modules.install_from_source_with_options(
                &url,
                if branch.is_empty() {
                    None
                } else {
                    Some(branch.as_str())
                },
                allow_unsigned,
            )
        } else {
            modules.install_from_path(std::path::Path::new(&path))
        }
    })
    .await;
    let installed = match result {
        Ok(result) => result,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("module install worker failed: {error}"),
            )
                .into_response();
        }
    };
    finish_install(&state, installed, "module.install", None).await
}

async fn finish_install(
    state: &Arc<AppState>,
    installed: Result<crate::modules::store::ModuleView>,
    event: &str,
    extra: Option<serde_json::Value>,
) -> Response {
    match installed {
        Ok(module) => {
            state.invalidate_ws_token(&module.manifest.id);
            let mut sidecar_error = None;
            if module.manifest.backend == BackendKind::Sidecar
                && let Some(installed) = state.modules.get(&module.manifest.id)
                && installed.state.enabled
                && installed.grants("backend")
                && let Err(error) = state.sidecars.start(&installed).await
            {
                state
                    .sidecars
                    .record_failure(&module.manifest.id, error.to_string());
                sidecar_error = Some(format!("{error:#}"));
            }
            let mut payload = json!({
                "module": module.manifest.id,
                "version": module.manifest.version,
                "source": module.source,
                "sidecar_error": sidecar_error,
            });
            if let (Some(serde_json::Value::Object(extra)), Some(payload)) =
                (extra, payload.as_object_mut())
            {
                payload.extend(extra);
            }
            state.audit(event, payload);
            Json(json!({
                "ok": true,
                "module": module,
                "sidecar_error": sidecar_error
            }))
            .into_response()
        }
        Err(error) => (StatusCode::BAD_REQUEST, format!("{error:#}")).into_response(),
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct CheckpointModule {
    #[serde(default)]
    message: String,
}

pub(super) async fn checkpoint_module(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<CheckpointModule>,
) -> Response {
    let message = body.message.trim();
    let message = if message.is_empty() {
        "Checkpoint from Orqella"
    } else {
        message
    }
    .to_string();
    let modules = Arc::clone(&state.modules);
    let checkpoint_id = id.clone();
    let result =
        tokio::task::spawn_blocking(move || modules.checkpoint(&checkpoint_id, &message)).await;
    let checkpoint = match result {
        Ok(result) => result,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("module checkpoint worker failed: {error}"),
            )
                .into_response();
        }
    };
    match checkpoint {
        Ok(module) => {
            state.audit("module.checkpoint", json!({ "module": id }));
            Json(json!({ "ok": true, "module": module })).into_response()
        }
        Err(error) => (StatusCode::BAD_REQUEST, format!("{error:#}")).into_response(),
    }
}

#[derive(Deserialize, Serialize, Default)]
pub(super) struct UpdateModuleGit {
    #[serde(default)]
    allow_unsigned: bool,
}

pub(super) async fn update_module_git(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<UpdateModuleGit>>,
) -> Response {
    let request = Lifecycle {
        action: "update".into(),
        id,
        allow_unsigned: body.is_some_and(|Json(body)| body.allow_unsigned),
        ..Lifecycle::default()
    };
    // Old clients can still fast-forward clean, same-source installations.
    // The store refuses any change that needs an explicit review.
    match run_lifecycle(&state, request, true).await {
        Ok(response) => response,
        Err(error) => (StatusCode::BAD_REQUEST, format!("{error:#}")).into_response(),
    }
}

pub(super) async fn enable_module(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.modules.set_enabled(&id, true) {
        Ok(()) => {
            let mut sidecar_error = None;
            if let Some(module) = state.modules.get(&id)
                && module.manifest.backend.kind == BackendKind::Sidecar
                && module.grants("backend")
                && let Err(error) = state.sidecars.start(&module).await
            {
                state.sidecars.record_failure(&id, error.to_string());
                sidecar_error = Some(error.to_string());
            }
            state.audit(
                "module.enable",
                json!({ "module": id, "sidecar_error": sidecar_error }),
            );
            Json(json!({ "ok": true, "sidecar_error": sidecar_error })).into_response()
        }
        Err(error) => (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    }
}

pub(super) async fn disable_module(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.modules.set_enabled(&id, false) {
        Ok(()) => {
            state.audit("module.disable", json!({ "module": id }));
            Json(json!({ "ok": true })).into_response()
        }
        Err(error) => (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    }
}

async fn apply_permissions(
    state: Arc<AppState>,
    id: String,
    body: ReviewedPermissions,
) -> Response {
    if state.modules.get(&id).is_none() {
        return (StatusCode::NOT_FOUND, "module not found").into_response();
    }
    match state.modules.set_permissions_checked(
        &id,
        body.permissions,
        Some(&body.permission_revision),
        body.sandbox_acknowledged,
    ) {
        Ok(module) => {
            state.audit(
                "module.permissions",
                json!({ "module": id, "granted": module.granted_permissions, "reviewed": true }),
            );
            if module.manifest.backend == BackendKind::Sidecar {
                let backend_granted = module
                    .granted_permissions
                    .iter()
                    .any(|permission| permission == "backend");
                if backend_granted
                    && module.enabled
                    && let Some(installed) = state.modules.get(&id)
                    && installed.grant_id("backend") == module.grant_ids.get("backend").copied()
                    && let Err(error) = state.sidecars.start(&installed).await
                {
                    state.sidecars.record_failure(&id, error.to_string());
                    return Json(json!({
                        "ok": true, "module": module,
                        "sidecar_error": "Permissions saved, but the sidecar did not start. Check its log."
                    })).into_response();
                }
            }
            Json(json!({ "ok": true, "module": module })).into_response()
        }
        Err(error) if error.is::<crate::modules::store::StalePermissionReview>() => {
            api_error(StatusCode::CONFLICT, "stale_revision", error.to_string())
        }
        Err(error) => (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    }
}

async fn apply_config(state: Arc<AppState>, id: String, body: CheckedConfig) -> Response {
    match state
        .modules
        .set_config_checked(&id, body.changes, Some(body.config_revision))
    {
        Ok(module) => {
            state.audit("module.config", json!({ "module": id, "checked": true }));
            if module.manifest.backend == BackendKind::Sidecar {
                let backend_granted = module
                    .granted_permissions
                    .iter()
                    .any(|permission| permission == "backend");
                state.sidecars.stop(&id);
                if backend_granted
                    && module.enabled
                    && let Some(installed) = state.modules.get(&id)
                    && installed.grant_id("backend") == module.grant_ids.get("backend").copied()
                    && let Err(error) = state.sidecars.start(&installed).await
                {
                    state.sidecars.record_failure(&id, error.to_string());
                    return Json(json!({
                        "ok": true, "module": module,
                        "sidecar_error": "Settings saved, but the sidecar did not restart. Check its log."
                    })).into_response();
                }
            }
            Json(json!({ "ok": true, "module": module })).into_response()
        }
        Err(error) if error.is::<crate::modules::store::StaleConfig>() => {
            api_error(StatusCode::CONFLICT, "stale_revision", error.to_string())
        }
        Err(error) => (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    }
}
