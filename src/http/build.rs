use super::*;

#[derive(Deserialize, Serialize, Default)]
pub(super) struct BuildRequest {
    prompt: String,
    #[serde(default)]
    module_id: Option<String>,
}

// A separate route is intentional. Older machines ignore unknown JSON fields
// on /build, which would silently turn a review request into an auto-install.
#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum WorkshopRequest {
    Start {
        prompt: String,
        module_id: Option<String>,
        from_job: Option<String>,
        review: bool,
    },
    Apply {
        id: String,
        digest: String,
    },
    Validate {
        id: String,
    },
    ClearFinished {
        ids: Vec<String>,
    },
}

fn workshop_info(state: &AppState) -> Response {
    let agent = state.config().agent.clone();
    Json(json!({
        "protocol": 1,
        "clear_finished": true,
        "agent": agent.effective_preset(),
        "configured": !agent.command.trim().is_empty(),
        "available": crate::setup::find_binary(&agent.command).is_some(),
        "viewer": build_viewer(state).is_ok(),
    }))
    .into_response()
}

async fn workshop(state: Arc<AppState>, body: WorkshopRequest, remote: bool) -> Response {
    match body {
        WorkshopRequest::ClearFinished { ids } => match state.builder.clear_builds(Some(&ids)) {
            Ok(removed) => {
                state.audit("build.clear", json!({"removed":removed,"remote":remote}));
                Json(json!({"ok":true,"removed":removed})).into_response()
            }
            Err(error) => (StatusCode::CONFLICT, error.to_string()).into_response(),
        },
        WorkshopRequest::Start {
            prompt,
            module_id,
            review,
            from_job,
        } => {
            match state.builder.start_module(
                state.modules.clone(),
                module_id,
                prompt,
                review,
                from_job.as_deref(),
            ) {
                Ok(job) => {
                    let action = if job.kind == "edit" {
                        "build.edit"
                    } else {
                        "build.start"
                    };
                    state.audit(action, json!({"job":job.id,"module":job.module_id,"review":review,"remote":remote}));
                    Json(json!({"ok":true,"job":job})).into_response()
                }
                Err(e) => (StatusCode::BAD_REQUEST, format!("{e:#}")).into_response(),
            }
        }
        WorkshopRequest::Validate { id } => {
            // Keep review-only recovery on the capability-gated route, even
            // if the peer is replaced between listing the job and resuming it.
            if !state.builder.get(&id).is_some_and(|j| j.progress.review) {
                return (StatusCode::CONFLICT, "this build does not require review")
                    .into_response();
            }
            recover_build(State(state), Path(id)).await
        }
        WorkshopRequest::Apply { id, digest } => {
            if util::validate_module_id(&id).is_err()
                || digest.len() != 64
                || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return (StatusCode::BAD_REQUEST, "invalid job or review digest").into_response();
            }
            match state
                .builder
                .resume_build(&id, state.modules.clone(), Some(digest))
                .await
            {
                Ok(job) => {
                    state.audit(
                        "build.apply",
                        json!({"job":id,"module":job.module_id,"remote":remote,"status":job.status,"installed":job.installed}),
                    );
                    Json(json!({"ok":true,"job":job})).into_response()
                }
                Err(e) => (StatusCode::CONFLICT, format!("{e:#}")).into_response(),
            }
        }
    }
}

async fn changes(state: Arc<AppState>, id: String) -> Response {
    match tokio::task::spawn_blocking(move || state.builder.changes(&id, &state.modules)).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(e)) => (StatusCode::CONFLICT, format!("{e:#}")).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub(super) async fn node_workshop_info(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
) -> Response {
    if node == "local" {
        return workshop_info(&state);
    }
    forward_peer_build_request(&state, &node, Method::GET, "/workshop", None).await
}

pub(super) async fn node_workshop(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
    Json(body): Json<WorkshopRequest>,
) -> Response {
    if node == "local" {
        return workshop(state, body, false).await;
    }
    forward_peer_build_request(&state, &node, Method::POST, "/workshop", Some(body)).await
}

pub(super) async fn node_changes(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    if util::validate_module_id(&id).is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if node == "local" {
        return changes(state, id).await;
    }
    forward_peer_build_request(&state, &node, Method::GET, &format!("/{id}/changes"), None).await
}

pub(super) async fn peer_workshop_info(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    workshop_info(&state)
}

pub(super) async fn peer_workshop(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<WorkshopRequest>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    workshop(state, body, true).await
}

pub(super) async fn peer_changes(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if util::validate_module_id(&id).is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    changes(state, id).await
}

fn build_viewer(state: &AppState) -> Result<AgentViewerConfig> {
    let viewer = state
        .config()
        .agent
        .resolved_viewer()
        .context("no conversation viewer is configured")?;
    if viewer.kind == "module"
        && !state
            .modules
            .get(&viewer.module)
            .is_some_and(|m| m.state.enabled && m.manifest.entry.is_some())
    {
        bail!(
            "Install or enable {} to open conversations, or change the viewer in Settings → Agents.",
            viewer.module
        );
    }
    Ok(viewer)
}

pub(super) async fn start_build(
    State(state): State<Arc<AppState>>,
    Json(body): Json<BuildRequest>,
) -> Response {
    let result = match body
        .module_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(module_id) => state.builder.clone().start_edit(
            Arc::clone(&state.modules),
            module_id.to_string(),
            body.prompt,
        ),
        None => state
            .builder
            .clone()
            .start(Arc::clone(&state.modules), body.prompt),
    };
    match result {
        Ok(job) => {
            let action = if job.kind == "edit" {
                "build.edit"
            } else {
                "build.start"
            };
            // Without a viewer (e.g. a new hub without Agent Harness) there
            // is nothing to open. Return the job immediately for tracking.
            let viewer = build_viewer(&state).ok();
            let job = if viewer.is_some()
                && job.session_id.is_none()
                && matches!(job.status.as_str(), "queued" | "running")
            {
                state
                    .builder
                    .wait_for_session(&job.id, std::time::Duration::from_secs(6))
                    .await
                    .unwrap_or(job)
            } else {
                job
            };
            state.audit(
                action,
                json!({
                    "job": job.id,
                    "module": job.module_id,
                    "session": job.session_id,
                }),
            );
            let session = job.session_id.clone();
            let mut response = json!({ "ok": true, "job": job });
            if let Some(viewer) = viewer {
                if let Ok(value) = serde_json::to_value(&viewer) {
                    response["viewer"] = value;
                }
                if let Some(session) = session.as_deref() {
                    match conversation_open_payload(
                        &state,
                        &viewer,
                        session,
                        "local",
                        Some(job.workspace.as_str()),
                    ) {
                        Ok(open) => response["open"] = open,
                        Err(error) => response["open_error"] = json!(format!("{error:#}")),
                    }
                }
            }
            Json(response).into_response()
        }
        Err(error) => (StatusCode::BAD_REQUEST, format!("{error:#}")).into_response(),
    }
}

pub(super) async fn list_builds(State(state): State<Arc<AppState>>) -> Response {
    Json(
        state
            .builder
            .list()
            .into_iter()
            .filter(|job| job.kind == "module" || job.kind == "edit")
            .map(|job| {
                let mut item = json!(job);
                if !job.installed
                    && matches!(job.status.as_str(), "failed" | "interrupted" | "review")
                {
                    // Resolve on the owning machine, not the viewing hub. The
                    // target may have been removed since the job finished.
                    item["installed_path"] = json!(
                        job.module_id
                            .as_deref()
                            .and_then(|id| state.modules.get(id))
                            .map(|module| module.root)
                    );
                    item["can_recover"] = json!(
                        job.status != "review"
                            && (job.kind == "module" || job.base_digest.is_some())
                    );
                }
                item
            })
            .collect::<Vec<_>>(),
    )
    .into_response()
}

pub(super) async fn remove_build(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    if util::validate_module_id(&id).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid build job id").into_response();
    }
    match state.builder.remove_build(&id) {
        Ok(job) => {
            state.audit(
                "build.remove",
                json!({ "job": job.id, "kind": job.kind, "module": job.module_id }),
            );
            Json(json!({ "ok": true, "removed": job.id })).into_response()
        }
        Err(crate::agent::RemoveBuildError::NotFound) => {
            (StatusCode::NOT_FOUND, "build job not found").into_response()
        }
        Err(crate::agent::RemoveBuildError::Active) => (
            StatusCode::CONFLICT,
            "finish or stop the agent before removing this build session",
        )
            .into_response(),
    }
}

pub(super) async fn clear_builds(State(state): State<Arc<AppState>>) -> Response {
    let removed = state.builder.clear_finished_builds();
    if removed > 0 {
        state.audit("build.clear", json!({ "removed": removed }));
    }
    Json(json!({ "ok": true, "removed": removed })).into_response()
}

pub(super) async fn recover_build(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    if util::validate_module_id(&id).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid build job id").into_response();
    }
    let Some(job) = state.builder.get(&id) else {
        return (StatusCode::NOT_FOUND, "build job not found").into_response();
    };
    if !matches!(job.kind.as_str(), "module" | "edit") {
        return (StatusCode::NOT_FOUND, "build job not found").into_response();
    }
    match state
        .builder
        .clone()
        .recover_build(&id, Arc::clone(&state.modules))
        .await
    {
        Ok(job) => {
            state.audit(
                "build.recover",
                json!({ "job": job.id, "module": job.module_id, "status": job.status }),
            );
            Json(json!({ "ok": true, "job": job })).into_response()
        }
        Err(error) => (StatusCode::CONFLICT, format!("{error:#}")).into_response(),
    }
}

pub(super) async fn get_build(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.builder.get(&id) {
        Some(job) => Json(job).into_response(),
        None => (StatusCode::NOT_FOUND, "build job not found").into_response(),
    }
}

pub(super) async fn open_build_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let Some(job) = state.builder.get(&id) else {
        return (StatusCode::NOT_FOUND, "build job not found").into_response();
    };
    let Some(session) = job.session_id.clone() else {
        return (
            StatusCode::CONFLICT,
            "this agent job has not exposed a conversation id yet",
        )
            .into_response();
    };
    let viewer = match build_viewer(&state) {
        Ok(viewer) => viewer,
        Err(error) => return (StatusCode::CONFLICT, error.to_string()).into_response(),
    };
    match conversation_open_payload(
        &state,
        &viewer,
        &session,
        "local",
        Some(job.workspace.as_str()),
    ) {
        Ok(open) => Json(json!({
            "ok": true,
            "job": job.id,
            "session_id": session,
            "viewer": viewer,
            "open": open,
        }))
        .into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, format!("{error:#}")).into_response(),
    }
}

pub(super) fn build_peer(
    state: &AppState,
    node: &str,
) -> Result<crate::config::PeerConfig, (StatusCode, String)> {
    let peer =
        peer_by_id(state, node).map_err(|error| (StatusCode::NOT_FOUND, error.to_string()))?;
    if state.peer_url(&peer).is_none() {
        return Err((
            StatusCode::BAD_GATEWAY,
            format!("{} is offline or has no reachable URL", peer.name),
        ));
    }
    Ok(peer)
}

/// Forward a build-history request to the peer that owns the job.
async fn forward_peer_build_request(
    state: &Arc<AppState>,
    node: &str,
    method: Method,
    suffix: &str,
    body: Option<WorkshopRequest>,
) -> Response {
    let peer = match build_peer(state, node) {
        Ok(peer) => peer,
        Err((status, message)) => return (status, message).into_response(),
    };
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let mut request = state
        .client
        .request(
            method,
            format!("{}/api/v1/peer/build{}", url.trim_end_matches('/'), suffix),
        )
        .header("X-Orqella-Peer-Token", &peer.token)
        .timeout(std::time::Duration::from_secs(30));
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("could not reach {}: {error}", peer.name),
            )
                .into_response();
        }
    };
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if status == StatusCode::NOT_FOUND && text.trim().is_empty() {
        return (
            StatusCode::BAD_GATEWAY,
            format!(
                "{} does not support remote build changes yet; update Orqella on that machine",
                peer.name
            ),
        )
            .into_response();
    }
    if !status.is_success() {
        let code = if status.is_client_error() && status != StatusCode::UNAUTHORIZED {
            status
        } else {
            StatusCode::BAD_GATEWAY
        };
        return (code, format!("{}: {text}", peer.name)).into_response();
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => Json(value).into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            format!("{} returned an invalid build response: {error}", peer.name),
        )
            .into_response(),
    }
}

pub(super) fn rewrite_open_node(value: &mut Value, node: &str) {
    let Some(open) = value.get_mut("open").and_then(Value::as_object_mut) else {
        return;
    };
    if open.contains_key("module") {
        open.insert("node".into(), json!(node));
    } else if let Some(app) = open.get_mut("app").and_then(Value::as_object_mut) {
        app.insert("node".into(), json!(node));
    }
}

pub(super) async fn node_list_builds(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
) -> Response {
    if node == "local" {
        return list_builds(State(state)).await;
    }
    let peer = match build_peer(&state, &node) {
        Ok(peer) => peer,
        Err((status, message)) => return (status, message).into_response(),
    };
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    match peers::fetch_json(&state.client, &peer, Some(&url), "/api/v1/peer/build").await {
        Ok(value) => Json(value).into_response(),
        Err(error) if error.to_string().contains("404") => (
            StatusCode::BAD_GATEWAY,
            format!(
                "{} does not support remote builds yet; update Orqella on that machine",
                peer.name
            ),
        )
            .into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            format!("could not list builds on {}: {error}", peer.name),
        )
            .into_response(),
    }
}

pub(super) async fn node_clear_builds(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
) -> Response {
    if node == "local" {
        return clear_builds(State(state)).await;
    }
    forward_peer_build_request(&state, &node, Method::DELETE, "", None).await
}

pub(super) async fn node_remove_build(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    if util::validate_module_id(&id).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid build job id").into_response();
    }
    if node == "local" {
        return remove_build(State(state), Path(id)).await;
    }
    forward_peer_build_request(&state, &node, Method::DELETE, &format!("/{id}"), None).await
}

pub(super) async fn node_recover_build(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    if util::validate_module_id(&id).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid build job id").into_response();
    }
    if node == "local" {
        return recover_build(State(state), Path(id)).await;
    }
    forward_peer_build_request(&state, &node, Method::POST, &format!("/{id}/recover"), None).await
}

pub(super) async fn node_start_build(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
    Json(body): Json<BuildRequest>,
) -> Response {
    if node == "local" {
        return start_build(State(state), Json(body)).await;
    }
    let peer = match build_peer(&state, &node) {
        Ok(peer) => peer,
        Err((status, message)) => return (status, message).into_response(),
    };
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let response = state
        .client
        .post(format!("{}/api/v1/peer/build", url.trim_end_matches('/')))
        .header("X-Orqella-Peer-Token", &peer.token)
        .json(&body)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("could not reach {}: {error}", peer.name),
            )
                .into_response();
        }
    };
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if status == StatusCode::NOT_FOUND {
        return (
            StatusCode::BAD_GATEWAY,
            format!(
                "{} does not support remote builds yet; update Orqella on that machine",
                peer.name
            ),
        )
            .into_response();
    }
    if !status.is_success() {
        let code = if status.is_client_error() {
            status
        } else {
            StatusCode::BAD_GATEWAY
        };
        return (code, format!("{}: {text}", peer.name)).into_response();
    }
    let mut value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("{} returned an invalid build response: {error}", peer.name),
            )
                .into_response();
        }
    };
    rewrite_open_node(&mut value, &node);
    Json(value).into_response()
}

pub(super) async fn node_open_build(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    if util::validate_module_id(&id).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid build job id").into_response();
    }
    if node == "local" {
        return open_build_session(State(state), Path(id)).await;
    }
    let peer = match build_peer(&state, &node) {
        Ok(peer) => peer,
        Err((status, message)) => return (status, message).into_response(),
    };
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let response = state
        .client
        .get(format!(
            "{}/api/v1/peer/build/{}/open",
            url.trim_end_matches('/'),
            id
        ))
        .header("X-Orqella-Peer-Token", &peer.token)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("could not reach {}: {error}", peer.name),
            )
                .into_response();
        }
    };
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if status == StatusCode::NOT_FOUND {
        return (
            StatusCode::BAD_GATEWAY,
            format!(
                "{} does not support remote builds yet; update Orqella on that machine",
                peer.name
            ),
        )
            .into_response();
    }
    if !status.is_success() {
        let code = if status.is_client_error() {
            status
        } else {
            StatusCode::BAD_GATEWAY
        };
        return (code, format!("{}: {text}", peer.name)).into_response();
    }
    let mut value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("{} returned an invalid build response: {error}", peer.name),
            )
                .into_response();
        }
    };
    rewrite_open_node(&mut value, &node);
    Json(value).into_response()
}

pub(super) async fn peer_list_builds(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    list_builds(State(state)).await
}

pub(super) async fn peer_clear_builds(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    state.audit("peer.build.clear", json!({ "remote": true }));
    clear_builds(State(state)).await
}

pub(super) async fn peer_remove_build(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    state.audit(
        "peer.build.remove",
        json!({ "job": id.clone(), "remote": true }),
    );
    remove_build(State(state), Path(id)).await
}

pub(super) async fn peer_recover_build(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    state.audit(
        "peer.build.recover",
        json!({ "job": id.clone(), "remote": true }),
    );
    recover_build(State(state), Path(id)).await
}

pub(super) async fn peer_start_build(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<BuildRequest>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    state.audit("peer.build", json!({ "remote": true }));
    start_build(State(state), Json(body)).await
}

pub(super) async fn peer_open_build(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    open_build_session(State(state), Path(id)).await
}
