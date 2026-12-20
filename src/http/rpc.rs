use super::*;
use crate::config::{Config, ProxyConfig};

#[derive(Deserialize, Serialize)]
pub(super) struct RpcRequest {
    pub(super) method: String,
    #[serde(default)]
    pub(super) params: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grant_ids: Option<std::collections::BTreeMap<String, uuid::Uuid>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instance_id: Option<uuid::Uuid>,
}

impl RpcRequest {
    pub(super) fn within(&self, approved: &Value) -> bool {
        self.grant_ids.as_ref().is_some_and(|ids| {
            ids.iter().all(|(name, id)| {
                approved
                    .get(name)
                    .is_some_and(|value| value == &id.to_string())
            })
        })
    }

    pub(super) fn for_page(&self, instance: &str) -> bool {
        self.instance_id
            .is_some_and(|id| id.to_string() == instance)
            && self.grant_ids.is_some()
            && !matches!(
                self.method.as_str(),
                "app.open" | "download.prepare" | "instances.export"
            )
    }
}

pub(super) async fn module_rpc(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<RpcRequest>,
) -> Response {
    let Some(module) = state.modules.get(&id) else {
        return (StatusCode::NOT_FOUND, "module not found").into_response();
    };
    if !module.state.enabled {
        return (StatusCode::FORBIDDEN, "module is disabled").into_response();
    }
    let lease = match rpc_lease(&module, &body) {
        Ok(lease) => lease,
        Err((code, error)) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "ok": false, "code": code, "error": error
                })),
            )
                .into_response();
        }
    };
    module_response(lease.clone(), async move {
        match rpc(state, module, body.method, body.params, lease).await {
            Ok(value) => Json(json!({ "ok": true, "result": value })).into_response(),
            Err(error) => (
                StatusCode::FORBIDDEN,
                json!({ "ok": false, "error": format!("{error:#}") }).to_string(),
            )
                .into_response(),
        }
    })
    .await
}

fn rpc_lease(
    module: &crate::modules::store::InstalledModule,
    request: &RpcRequest,
) -> Result<ModuleLease, (&'static str, String)> {
    if request.instance_id.is_some() && request.instance_id != module.grant_id("") {
        return Err((
            "module_changed",
            "Module instance changed. Reopen the module.".into(),
        ));
    }
    let method = request.method.as_str();
    let checked = |names: &[&str]| {
        let lease = module
            .lease(names)
            .map_err(|error| ("grant_required", error.to_string()))?;
        if let Some(expected) = &request.grant_ids
            && names
                .iter()
                .any(|name| module.grant_id(name) != expected.get(*name).copied())
        {
            return Err((
                "access_revoked",
                "Module access changed. Check permissions before retrying.".into(),
            ));
        }
        Ok(lease)
    };
    let permissions: &[&str] = match method {
        "module.info" | "hooks.list" => &[],
        "system.info" => &["node.info"],
        "system.metrics" => &["node.metrics"],
        "services.list" | "proxy.list" => &["node.services"],
        "nodes.list" => &["nodes.read"],
        "modules.list" => &["modules.read"],
        "instances.export" => {
            let op = module
                .manifest
                .instances
                .as_ref()
                .and_then(|i| {
                    i.exports.iter().find(|op| {
                        request.params["name"] == op.name && request.params["kind"] == op.kind
                    })
                })
                .ok_or(("unsupported", "Unknown instance export".into()))?;
            if request.instance_id.is_none() || request.grant_ids.is_none() {
                return Err((
                    "grant_required",
                    "Instance export requires checked grants".into(),
                ));
            }
            return checked(&["backend", &format!("instances.export:{}", op.name)]);
        }
        "storage.get" | "storage.set" => &["storage"],
        "backend.request" | "media.capability" => &["backend"],
        "download.prepare" => &["downloads", "backend"],
        "proxy.status" | "proxy.configure" => {
            let mount = request.params["mount"]
                .as_str()
                .ok_or_else(|| ("invalid_request", format!("{method} requires mount")))?;
            let read = format!("node.proxy:{mount}");
            return if method == "proxy.configure" {
                checked(&[&read, &format!("node.proxy.manage:{mount}")])
            } else {
                checked(&[&read])
            };
        }
        "hooks.run" => match request.params["name"]
            .as_str()
            .ok_or_else(|| ("invalid_request", "hooks.run requires name".into()))?
        {
            crate::hooks::AGENT_PROMPT | crate::hooks::CONVERSATION_OPEN => &["agent"],
            other => return Err(("unsupported", format!("unknown hook `{other}`"))),
        },
        "agent.start" | "agent.status" => &["agent"],
        "app.open" => &["app.open"],
        other => {
            return Err((
                "unsupported",
                format!("unknown module API method `{other}`"),
            ));
        }
    };
    checked(permissions)
}

async fn rpc(
    state: Arc<AppState>,
    module: crate::modules::store::InstalledModule,
    method: String,
    params: Value,
    lease: ModuleLease,
) -> Result<Value> {
    match method.as_str() {
        "module.info" => Ok(json!({
            "id": module.manifest.id,
            "name": module.manifest.name,
            "version": module.manifest.version,
            "node_scope": module.manifest.node_scope,
        })),
        "system.info" => Ok(json!({
            "hostname": local_name(),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "local": true,
        })),
        "system.metrics" => {
            let node = node_from_params(&params);
            if node == "local" {
                let snapshot = metrics::snapshot_async()
                    .await
                    .map_err(|error| anyhow::anyhow!("metrics unavailable: {error}"))?;
                Ok(serde_json::to_value(snapshot)?)
            } else {
                let peer = peer_by_id(&state, &node)?;
                let url = state.peer_url(&peer);
                Ok(
                    peers::fetch_json(&state.client, &peer, url.as_deref(), "/api/v1/peer/system")
                        .await?,
                )
            }
        }
        "services.list" | "proxy.list" => {
            let config = state.config();
            Ok(json!(
                config
                    .proxy
                    .iter()
                    .map(|mount| json!({
                        "id": mount.id,
                        "title": if mount.title.is_empty() { &mount.id } else { &mount.title },
                        "base_url": crate::config::redact_url_userinfo(&mount.base_url),
                        "websocket": mount.websocket,
                    }))
                    .collect::<Vec<_>>()
            ))
        }
        "nodes.list" => {
            let mut values = vec![json!({
                "id": "local",
                "name": local_name(),
                "online": true,
                "local": true,
                "latency_ms": 0,
            })];
            for machine in state.machine_views() {
                values.push(json!({
                    "id": machine.id,
                    "name": machine.name,
                    "online": machine.online,
                    "local": false,
                    "latency_ms": machine.latency_ms,
                    "error": machine.error,
                    "checked_at": machine.checked_at,
                    "transports": machine.transports,
                    "active_transport": machine.active_transport,
                }));
            }
            Ok(json!(values))
        }
        "modules.list" => module_inventory(&state).await,
        "storage.get" | "storage.set" => {
            let write = method == "storage.set";
            tokio::task::spawn_blocking(move || {
                let id = &module.manifest.id;
                let key = params
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                // Share the lifecycle lock for the entire read/modify/write.
                let _guard = state.modules.storage_guard(&module)?;
                let mut storage = read_module_storage(&state.paths, id)?;
                if !write {
                    return Ok(storage.remove(key).unwrap_or(Value::Null));
                }
                let value = params.get("value").cloned().unwrap_or(Value::Null);
                storage.insert(key.to_string(), value.clone());
                write_module_storage(&state.paths, id, &storage)?;
                Ok(value)
            })
            .await?
        }
        "instances.export" => {
            use crate::modules::manifest::InstanceExport;
            let op = module
                .manifest
                .instances
                .as_ref()
                .and_then(|i| {
                    i.exports
                        .iter()
                        .find(|op| params["name"] == op.name && params["kind"] == op.kind)
                })
                .context("unknown instance export")?;
            if !InstanceExport::accepts(&op.input, &params["input"]) {
                bail!("invalid instance input");
            }
            state.audit(
                "instances.export",
                json!({"module":module.manifest.id, "operation":op.name,"kind":op.kind}),
            );
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                state.sidecars.request(
                    &module.manifest.id,
                    "POST",
                    &format!("/api/instances/{}", op.name),
                    Some(params["input"].clone()),
                ),
            )
            .await??;
            if !InstanceExport::accepts(&op.output, &result) {
                bail!("invalid instance output");
            }
            Ok(result)
        }
        "backend.request" => {
            let method = params
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("GET");
            let path = params
                .get("path")
                .and_then(Value::as_str)
                .context("backend.request requires path")?;
            let body = params.get("body").cloned();
            state
                .sidecars
                .request(&module.manifest.id, method, path, body)
                .await
        }
        "media.capability" => {
            // A same-origin, expiring capability to stream this module's own
            // sidecar through the daemon (Range, HLS playlists/segments, …).
            // It carries no sidecar token and grants no authority beyond what
            // `backend.request` already gives this module.
            let ttl_secs: u64 = params
                .get("ttl_secs")
                .and_then(Value::as_u64)
                .unwrap_or(1800)
                .clamp(60, 6 * 60 * 60);
            let scope = module.media_scope().context("backend access revoked")?;
            let token = crate::media::issue(&scope, ttl_secs);
            state.audit(
                "module.media.capability",
                json!({ "module": module.manifest.id, "ttl_secs": ttl_secs }),
            );
            Ok(json!({
                "prefix": format!("/m/{}/media/{}/", module.manifest.id, token),
                "expires_in": ttl_secs,
            }))
        }
        "download.prepare" => {
            let path = params
                .get("path")
                .and_then(Value::as_str)
                .context("download.prepare requires path")?;
            let path = validate_download_path(path)?;
            let (size, content_type) = match state
                .sidecars
                .download_probe(&module.manifest.id, &path)
                .await
            {
                Ok(response) if response.status().is_success() => {
                    let size = response
                        .headers()
                        .get(header::CONTENT_LENGTH)
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<u64>().ok());
                    let content_type = response
                        .headers()
                        .get(header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_string);
                    (size, content_type)
                }
                Ok(response)
                    if matches!(
                        response.status(),
                        StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED
                    ) =>
                {
                    (None, None)
                }
                Ok(response) => {
                    let status = response.status();
                    let header_error = response
                        .headers()
                        .get("x-orqella-error")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_string);
                    let text = response.text().await.unwrap_or_default();
                    let detail = header_error.unwrap_or_else(|| text.trim().to_string());
                    bail!(
                        "sidecar did not prepare the download ({status}){}",
                        if detail.is_empty() {
                            String::new()
                        } else {
                            format!(": {detail}")
                        }
                    );
                }
                Err(error) => bail!("{error:#}"),
            };
            let filename = params
                .get("filename")
                .and_then(Value::as_str)
                .and_then(sanitize_download_filename)
                .unwrap_or_else(|| fallback_download_filename(&path));
            let id = state
                .downloads
                .issue(crate::downloads::DownloadTicket::new(
                    lease,
                    module.manifest.id.clone(),
                    path.clone(),
                    filename.clone(),
                    content_type.clone(),
                    size,
                ))?;
            let encoded = crate::util::percent_encode(&filename);
            state.audit(
                "module.download.prepare",
                json!({ "module": module.manifest.id, "size": size }),
            );
            Ok(json!({
                "id": id,
                "filename": filename,
                "size": size,
                "content_type": content_type,
                "url": format!("/api/v1/downloads/{id}/{encoded}"),
            }))
        }
        "proxy.status" => {
            let mount = params
                .get("mount")
                .and_then(Value::as_str)
                .context("proxy.status requires mount")?;
            let config = state
                .config()
                .proxy(mount)
                .cloned()
                .context("proxy mount not found")?;
            let node = node_from_params(&params);
            let (ok, url) = if node == "local" {
                let ok = state
                    .client
                    .get(&config.base_url)
                    .timeout(std::time::Duration::from_millis(1200))
                    .send()
                    .await
                    .map(|response| response.status().is_success())
                    .unwrap_or(false);
                (
                    ok,
                    app_url_for_node(&state, mount, "local").unwrap_or_default(),
                )
            } else {
                let peer = peer_by_id(&state, &node)?;
                let peer_url = state.peer_url(&peer).context("peer has no reachable URL")?;
                let target = format!(
                    "{}/api/v1/peer/proxy/{}/",
                    peer_url.trim_end_matches('/'),
                    config.id
                );
                let ok = state
                    .client
                    .get(target)
                    .header("X-Orqella-Peer-Token", &peer.token)
                    .timeout(std::time::Duration::from_millis(1600))
                    .send()
                    .await
                    .map(|r| r.status().is_success())
                    .unwrap_or(false);
                (
                    ok,
                    app_url_for_node(&state, mount, &node).unwrap_or_default(),
                )
            };
            let host = url
                .strip_prefix("http://")
                .and_then(|rest| rest.split(':').next())
                .map(str::to_string);
            Ok(json!({
                "ok": ok,
                "id": config.id,
                "base_url": crate::config::redact_url_userinfo(&config.base_url),
                "host": host,
                "url": url,
            }))
        }
        "proxy.configure" => {
            let mount = params
                .get("mount")
                .and_then(Value::as_str)
                .context("proxy.configure requires mount")?;
            let base_url = params
                .get("base_url")
                .and_then(Value::as_str)
                .context("proxy.configure requires base_url")?;
            let mut next = (*state.config()).clone();
            let updated = configure_proxy_mount(
                &mut next,
                mount,
                base_url,
                params.get("host").and_then(Value::as_str),
                params.get("websocket").and_then(Value::as_bool),
                params.get("frame").and_then(Value::as_bool),
                params.get("rewrite_origin").and_then(Value::as_bool),
                params.get("title").and_then(Value::as_str),
            )?;
            state.update_config(|config| config.proxy = next.proxy)?;
            state.audit(
                "proxy.configure",
                json!({
                    "mount": updated.id,
                    "base_url": crate::config::redact_url_userinfo(&updated.base_url),
                    "host": updated.host,
                    "websocket": updated.websocket,
                    "frame": updated.frame,
                    "rewrite_origin": updated.rewrite_origin,
                }),
            );
            let url = app_url_for_node(&state, mount, "local").unwrap_or_default();
            Ok(json!({
                "ok": true,
                "mount": {
                    "id": updated.id,
                    "title": updated.title,
                    "base_url": crate::config::redact_url_userinfo(&updated.base_url),
                    "host": updated.host,
                    "websocket": updated.websocket,
                    "frame": updated.frame,
                    "rewrite_origin": updated.rewrite_origin,
                },
                "url": url,
            }))
        }
        "hooks.list" => Ok(crate::hooks::list()),
        "hooks.run" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .context("hooks.run requires name")?;
            let hook_params = params.get("params").cloned().unwrap_or_else(|| json!({}));
            match name {
                crate::hooks::AGENT_PROMPT => {
                    let prompt = hook_params
                        .get("prompt")
                        .and_then(Value::as_str)
                        .context("agent.prompt requires a prompt")?;
                    let root = hook_params
                        .get("root")
                        .and_then(Value::as_str)
                        .context("agent.prompt requires a root")?;
                    let wait_ms = hook_params
                        .get("wait_ms")
                        .and_then(Value::as_u64)
                        .unwrap_or(6000)
                        .min(15_000);
                    let open = hook_params
                        .get("open")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let node = node_from_params(&hook_params);
                    let job = state.builder.start_agent(
                        prompt.to_string(),
                        root.to_string(),
                        module.state.agent_lineage,
                    )?;
                    // The builder owns the accepted job. Revoking the
                    // caller cancels only its wait and access to the result.
                    state.audit(
                        "hooks.run",
                        json!({
                            "hook": crate::hooks::AGENT_PROMPT,
                            "module": module.manifest.id, "job": job.id,
                        }),
                    );
                    let job = if wait_ms > 0 {
                        state
                            .builder
                            .wait_for_session(&job.id, std::time::Duration::from_millis(wait_ms))
                            .await
                            .unwrap_or(job)
                    } else {
                        job
                    };
                    let viewer = state.config().agent.resolved_viewer();
                    let session = job.session_id.clone();
                    let mut result = serde_json::to_value(&job)?;
                    result["hook"] = json!(crate::hooks::AGENT_PROMPT);
                    if let Some(viewer) = viewer.as_ref() {
                        result["viewer"] = serde_json::to_value(viewer)?;
                    }
                    if open {
                        if let (Some(viewer), Some(session)) = (viewer.as_ref(), session.as_ref()) {
                            match conversation_open_payload(
                                &state,
                                viewer,
                                session,
                                &node,
                                Some(root),
                            ) {
                                Ok(payload) => result["open"] = payload,
                                Err(error) => {
                                    result["open_error"] = json!(format!("{error:#}"));
                                }
                            }
                        } else if viewer.is_none() {
                            result["open_error"] = json!("no conversation viewer is configured");
                        } else {
                            result["open_error"] =
                                json!("the agent did not expose a conversation id");
                        }
                    }
                    Ok(result)
                }
                crate::hooks::CONVERSATION_OPEN => {
                    let requested_job = hook_params
                        .get("job")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let requested_session = hook_params
                        .get("session")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let (job_id, session, job_root) = if let Some(job_id) = requested_job {
                        let job = state
                            .builder
                            .module_agent_job(&job_id, module.state.agent_lineage)?;
                        let session = job
                            .session_id
                            .context("agent job has no conversation id yet")?;
                        if requested_session.is_some_and(|value| value != session) {
                            bail!("conversation does not match the agent job");
                        }
                        (Some(job_id), session, Some(job.workspace))
                    } else {
                        (
                            None,
                            requested_session
                                .context("conversation.open requires a job or session")?,
                            None,
                        )
                    };
                    let viewer = state
                        .config()
                        .agent
                        .resolved_viewer()
                        .context("no conversation viewer is configured")?;
                    let node = node_from_params(&hook_params);
                    let open = conversation_open_payload(
                        &state,
                        &viewer,
                        &session,
                        &node,
                        job_root.as_deref(),
                    )?;
                    state.audit(
                        "hooks.run",
                        json!({
                            "hook": crate::hooks::CONVERSATION_OPEN,
                            "module": module.manifest.id,
                            "job": job_id,
                        }),
                    );
                    Ok(json!({
                        "hook": crate::hooks::CONVERSATION_OPEN,
                        "job": job_id,
                        "session_id": session,
                        "viewer": viewer,
                        "open": open,
                    }))
                }
                other => bail!("unknown hook `{other}`"),
            }
        }
        "agent.start" => {
            let prompt = params
                .get("prompt")
                .and_then(Value::as_str)
                .context("agent.start requires a prompt")?;
            let root = params
                .get("root")
                .and_then(Value::as_str)
                .context("agent.start requires a root")?;
            let job = state.builder.start_agent(
                prompt.to_string(),
                root.to_string(),
                module.state.agent_lineage,
            )?;
            state.audit(
                "agent.start",
                json!({ "job": job.id, "module": module.manifest.id }),
            );
            Ok(serde_json::to_value(job)?)
        }
        "agent.status" => {
            let id = params
                .get("id")
                .and_then(Value::as_str)
                .context("agent.status requires an id")?;
            let job = state
                .builder
                .module_agent_job(id, module.state.agent_lineage)?;
            Ok(serde_json::to_value(job)?)
        }
        "app.open" => {
            let mount = params
                .get("mount")
                .and_then(Value::as_str)
                .context("app.open requires mount")?;
            let node = node_from_params(&params);
            app_open_payload(
                &state,
                mount,
                &node,
                params.get("path").and_then(Value::as_str),
                params.get("handoff").and_then(Value::as_str),
                None,
            )
        }
        other => bail!("unknown module API method `{other}`"),
    }
}

/// A deliberately small module summary for the ecosystem inventory. This is
/// not `ModuleView`: config, permissions, git state, sidecar logs, and
/// WebSocket tokens must never cross the host-API boundary.
#[derive(Debug, Clone, Serialize)]
struct ModuleInventoryEntry {
    node: String,
    node_name: String,
    local: bool,
    id: String,
    name: String,
    version: String,
    api_version: String,
    description: String,
    icon: Option<String>,
    has_page: bool,
    has_overview: bool,
    has_settings: bool,
    overview_width: u16,
    overview_height: u16,
    frame_origins: Vec<String>,
    enabled: bool,
}

impl ModuleInventoryEntry {
    fn from_summary(
        summary: &crate::modules::manifest::ManifestSummary,
        node: &str,
        node_name: &str,
        local: bool,
        enabled: bool,
    ) -> Self {
        Self {
            node: node.to_string(),
            node_name: node_name.to_string(),
            local,
            id: summary.id.clone(),
            name: summary.name.clone(),
            version: summary.version.clone(),
            api_version: summary.api_version.clone(),
            description: summary.description.clone(),
            icon: summary.icon.clone(),
            has_page: summary.has_page,
            has_overview: summary.has_overview,
            has_settings: summary.has_settings,
            overview_width: summary.overview_width,
            overview_height: summary.overview_height,
            frame_origins: summary.frame_origins.clone(),
            enabled,
        }
    }

    fn from_peer(value: &Value, node: &str, node_name: &str) -> Option<Self> {
        let id = value.get("id").and_then(Value::as_str)?.trim();
        if id.is_empty() {
            return None;
        }
        Some(Self {
            node: node.to_string(),
            node_name: node_name.to_string(),
            local: false,
            id: id.to_string(),
            name: value
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_string(),
            version: value
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            api_version: value
                .get("api_version")
                .and_then(Value::as_str)
                .unwrap_or("1")
                .to_string(),
            description: value
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            icon: value
                .get("icon")
                .and_then(Value::as_str)
                .map(str::to_string),
            has_page: value
                .get("has_page")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            has_overview: value
                .get("has_overview")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            has_settings: value
                .get("has_settings")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            overview_width: value
                .get("overview_width")
                .and_then(Value::as_u64)
                .unwrap_or(2)
                .clamp(1, 12) as u16,
            overview_height: value
                .get("overview_height")
                .and_then(Value::as_u64)
                .unwrap_or(3)
                .clamp(1, 24) as u16,
            frame_origins: value
                .get("frame_origins")
                .and_then(Value::as_array)
                .map(|origins| {
                    origins
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            enabled: value
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        })
    }
}

/// Return the installed modules on this machine and every online peer.
///
/// Peer inventory is fetched in parallel and each peer has its own timeout.
/// Offline peers are omitted; callers already get machine health from
/// `nodes.list` and can show a cached snapshot. A peer inventory failure is
/// reported per node rather than failing the whole call.
async fn module_inventory(state: &Arc<AppState>) -> Result<Value> {
    let local_name = local_name();
    let mut entries = Vec::new();
    for module in state.modules.installed() {
        let summary = module.manifest.summary();
        entries.push(ModuleInventoryEntry::from_summary(
            &summary,
            "local",
            &local_name,
            true,
            module.state.enabled,
        ));
    }

    let peers = state
        .machine_views()
        .into_iter()
        .filter(|machine| machine.online)
        .filter_map(|machine| state.resolve_peer(&machine.id))
        .collect::<Vec<_>>();
    let results = stream::iter(peers.into_iter().map(|peer| {
        let client = state.client.clone();
        let url = state.peer_url(&peer);
        async move {
            let result =
                peers::fetch_json(&client, &peer, url.as_deref(), "/api/v1/peer/modules").await;
            (peer, result)
        }
    }))
    .buffer_unordered(8)
    .collect::<Vec<_>>()
    .await;

    let mut errors = Vec::new();
    for (peer, result) in results {
        match result {
            Ok(value) => {
                let Some(modules) = value.as_array() else {
                    errors.push(json!({
                        "node": peer.id,
                        "name": peer.name,
                        "error": "peer returned an invalid module list",
                    }));
                    continue;
                };
                for module in modules {
                    if let Some(entry) =
                        ModuleInventoryEntry::from_peer(module, &peer.id, &peer.name)
                    {
                        entries.push(entry);
                    }
                }
            }
            Err(error) => errors.push(json!({
                "node": peer.id,
                "name": peer.name,
                "error": format!("{error:#}"),
            })),
        }
    }

    entries.sort_by(|a, b| {
        b.local
            .cmp(&a.local)
            .then_with(|| a.node_name.to_lowercase().cmp(&b.node_name.to_lowercase()))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    errors.sort_by_key(|value| {
        value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_lowercase()
    });

    Ok(json!({
        "modules": entries,
        "errors": errors,
        "fetched_at": crate::util::now_iso(),
    }))
}

/// Upsert a proxy mount for a module that has both the use and manage grants.
///
/// The mount id and host are not freely chosen: the host must be
/// `<mount>.<canonical-host>` so the app keeps its isolated origin. The
/// upstream must be a plain HTTP(S) URL without embedded credentials, a query,
/// or a fragment.
#[allow(clippy::too_many_arguments)]
fn configure_proxy_mount(
    config: &mut Config,
    mount: &str,
    base_url: &str,
    host: Option<&str>,
    websocket: Option<bool>,
    frame: Option<bool>,
    rewrite_origin: Option<bool>,
    title: Option<&str>,
) -> Result<ProxyConfig> {
    if !valid_host_label(mount) {
        bail!("proxy mount id must contain only letters, digits, '-' or '_'");
    }
    if mount != mount.to_ascii_lowercase() {
        bail!("proxy mount id must be lowercase");
    }
    let expected_host = format!("{mount}.{}", config.canonical_host());
    let host = host
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_else(|| expected_host.clone());
    if host != expected_host {
        bail!("proxy host must be {expected_host}");
    }

    let parsed = url::Url::parse(base_url.trim()).context("proxy base_url must be a valid URL")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("proxy base_url must use http or https");
    }
    if parsed.host_str().is_none() {
        bail!("proxy base_url must include a host");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("proxy base_url may not embed credentials");
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        bail!("proxy base_url may not include a query or fragment");
    }
    let normalized = parsed.as_str().trim_end_matches('/').to_string();

    let title = title.unwrap_or("").trim();
    if title.chars().any(char::is_control) || title.len() > 96 {
        bail!("proxy title must be at most 96 printable characters");
    }

    let existing = config.proxy.iter().find(|entry| entry.id == mount).cloned();
    let default_websocket = existing
        .as_ref()
        .map(|entry| entry.websocket)
        .unwrap_or(true);
    let default_frame = existing.as_ref().map(|entry| entry.frame).unwrap_or(false);
    let default_rewrite_origin = existing
        .as_ref()
        .map(|entry| entry.rewrite_origin)
        .unwrap_or(false);
    let default_title = existing
        .as_ref()
        .map(|entry| entry.title.clone())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| mount.to_string());
    let updated = ProxyConfig {
        id: mount.to_string(),
        title: if title.is_empty() {
            default_title
        } else {
            title.to_string()
        },
        base_url: normalized,
        host: Some(host),
        websocket: websocket.unwrap_or(default_websocket),
        frame: frame.unwrap_or(default_frame),
        rewrite_origin: rewrite_origin.unwrap_or(default_rewrite_origin),
    };
    if let Some(entry) = config.proxy.iter_mut().find(|entry| entry.id == mount) {
        *entry = updated.clone();
    } else {
        config.proxy.push(updated.clone());
    }
    Ok(updated)
}

fn validate_download_path(path: &str) -> Result<String> {
    let path = path.trim();
    if path.is_empty() {
        bail!("download.prepare requires a path");
    }
    if !path.starts_with('/') || path.starts_with("//") {
        bail!("download path must be a sidecar-relative URL path");
    }
    if path.len() > 8192 {
        bail!("download path is too long");
    }
    if path.chars().any(char::is_control) {
        bail!("download path contains control characters");
    }
    let path_only = path.split('?').next().unwrap_or(path);
    if path_only.split('/').any(|part| part == "..") {
        bail!("download path may not contain '..'");
    }
    Ok(path.to_string())
}

fn sanitize_download_filename(value: &str) -> Option<String> {
    let base = value.rsplit(['/', '\\']).next().unwrap_or(value);
    let mut cleaned = String::new();
    for character in base.chars() {
        if character.is_control() {
            continue;
        }
        if matches!(character, '"' | '\\' | '/') {
            cleaned.push('_');
        } else {
            cleaned.push(character);
        }
    }
    let cleaned = cleaned.trim_end_matches(['.', ' ']).trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return None;
    }
    let capped = cleaned.chars().take(180).collect::<String>();
    if capped.trim().is_empty() {
        None
    } else {
        Some(capped)
    }
}

fn fallback_download_filename(path: &str) -> String {
    let parsed = url::Url::parse(&format!("http://sidecar{path}")).ok();
    let mut candidate = None;
    if let Some(url) = parsed.as_ref() {
        for (key, value) in url.query_pairs() {
            if matches!(key.as_ref(), "path" | "filename" | "name") {
                candidate = Some(value.into_owned());
            }
        }
        if candidate.is_none() {
            candidate = url
                .path_segments()
                .and_then(|mut segments| segments.next_back())
                .map(str::to_string);
        }
    }
    candidate
        .as_deref()
        .and_then(sanitize_download_filename)
        .unwrap_or_else(|| "download".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rpc_admission_rechecks_every_required_grant_and_never_revives_a_retired_lease() {
        use crate::config::Paths;
        use crate::modules::store::ModuleStore;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(home.path()).unwrap();
        paths.ensure().unwrap();
        let store = ModuleStore::load(paths).await.unwrap();
        let cases: &[(&str, &str, &[&str])] = &[
            ("system.info", "", &["node.info"]),
            ("system.metrics", "", &["node.metrics"]),
            ("services.list", "", &["node.services"]),
            ("proxy.list", "", &["node.services"]),
            ("nodes.list", "", &["nodes.read"]),
            ("modules.list", "", &["modules.read"]),
            ("storage.get", "", &["storage"]),
            ("storage.set", "", &["storage"]),
            ("backend.request", "", &["backend"]),
            ("media.capability", "", &["backend"]),
            ("download.prepare", "", &["backend", "downloads"]),
            ("proxy.status", "", &["node.proxy:demo"]),
            (
                "proxy.configure",
                "",
                &["node.proxy:demo", "node.proxy.manage:demo"],
            ),
            ("agent.start", "", &["agent"]),
            ("agent.status", "", &["agent"]),
            ("hooks.run", "conversation.open", &["agent"]),
            ("hooks.run", "agent.prompt", &["agent"]),
            ("app.open", "", &["app.open"]),
        ];
        let all: Vec<String> = cases
            .iter()
            .flat_map(|(_, _, required)| required.iter().copied())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(str::to_owned)
            .collect();
        // Every manifest permission needs a tested enforcement path. The
        // picker and recorder are checked by the public host dispatch suite;
        // MCP has its own admission tests in http::mcp.
        let exercised = all
            .iter()
            .map(String::as_str)
            .filter(|name| !name.contains(':'))
            .chain([
                "fs.pick",
                "media.record",
                "mcp",
                "instances.read",
                "instances.query",
                "instances.act",
            ])
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            exercised,
            crate::modules::manifest::IMPLEMENTED_PERMISSIONS
                .iter()
                .copied()
                .collect()
        );
        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("index.html"), "<p>Fixture</p>").unwrap();
        std::fs::write(
            src.path().join("module.toml"),
            format!(
                r#"schema = 1
id = "demo"
name = "Demo"
entry = "index.html"
version = "1.0.0"
permissions = {}
[backend]
kind = "sidecar"
command = ["fixture"]
"#,
                serde_json::to_string(&all).unwrap()
            ),
        )
        .unwrap();
        store.install_from_path(src.path()).unwrap();
        let current = || store.get("demo").unwrap();
        let save = |permissions| {
            store
                .set_permissions_checked("demo", permissions, None, true)
                .unwrap()
        };
        save(all.clone());
        for &(method, hook, required) in cases {
            for &name in required {
                let module = current();
                let request = RpcRequest {
                    method: method.into(),
                    params: json!({"name": hook, "mount": "demo"}),
                    grant_ids: Some(module.grant_ids()),
                    instance_id: module.grant_id(""),
                };
                let lease = rpc_lease(&module, &request).unwrap();
                let mut undeclared = module.clone();
                undeclared.manifest.permissions.retain(|p| p != name);
                assert!(rpc_lease(&undeclared, &request).is_err(), "{method} {name}");
                save(all.iter().filter(|p| *p != name).cloned().collect());
                assert!(!lease.valid(), "{method} {name}");
                assert!(rpc_lease(&current(), &request).is_err(), "{method} {name}");
                save(all.clone());
                assert!(!lease.valid());
                assert!(
                    rpc_lease(&current(), &request).is_err(),
                    "{method} stale {name}"
                );
                let fresh = RpcRequest {
                    grant_ids: Some(current().grant_ids()),
                    ..request
                };
                assert!(
                    rpc_lease(&current(), &fresh).is_ok(),
                    "{method} fresh {name}"
                );
            }
        }
        for method in ["module.info", "hooks.list"] {
            let request = RpcRequest {
                method: method.into(),
                params: json!({}),
                grant_ids: Some(current().grant_ids()),
                instance_id: current().grant_id(""),
            };
            let lease = rpc_lease(&current(), &request).unwrap();
            store.set_enabled("demo", false).unwrap();
            store.set_enabled("demo", true).unwrap();
            assert!(!lease.valid());
            assert!(rpc_lease(&current(), &request).is_err(), "{method}");
        }
    }

    #[test]
    fn download_paths_must_stay_on_the_sidecar() {
        assert!(validate_download_path("/download?root=%2Ftmp&path=a.txt").is_ok());
        for path in [
            "",
            "download",
            "//example.com/file",
            "https://example.com/file",
            "/download/../secret",
            "/download?path=a\u{0}b",
        ] {
            assert!(validate_download_path(path).is_err(), "{path:?}");
        }
    }

    #[test]
    fn download_filenames_are_sanitized() {
        assert_eq!(
            sanitize_download_filename("photo.jpg").as_deref(),
            Some("photo.jpg")
        );
        assert_eq!(
            sanitize_download_filename("../../etc/passwd").as_deref(),
            Some("passwd")
        );
        assert_eq!(
            sanitize_download_filename("a\"b\\c.txt").as_deref(),
            Some("c.txt")
        );
        assert!(sanitize_download_filename("..").is_none());
        assert_eq!(
            fallback_download_filename(
                "/download?root=%2Fhome%2Feolu&path=%2FDownloads%2Fphoto.jpg"
            ),
            "photo.jpg"
        );
    }

    #[test]
    fn configure_proxy_mount_upserts_and_preserves_origin() {
        let mut config = Config::default();
        let updated = configure_proxy_mount(
            &mut config,
            "homeassistant",
            "http://127.0.0.1:8123/",
            None,
            Some(true),
            Some(true),
            Some(true),
            Some("Home Assistant"),
        )
        .expect("configure");
        assert_eq!(updated.id, "homeassistant");
        assert_eq!(updated.base_url, "http://127.0.0.1:8123");
        assert_eq!(
            updated.host.as_deref(),
            Some("homeassistant.orqella.localhost")
        );
        assert!(updated.websocket);
        assert!(updated.frame);
        assert!(updated.rewrite_origin);
        assert_eq!(
            config
                .proxy
                .iter()
                .filter(|entry| entry.id == "homeassistant")
                .count(),
            1
        );

        let updated = configure_proxy_mount(
            &mut config,
            "homeassistant",
            "https://ha.example.com/subpath",
            None,
            None,
            None,
            None,
            None,
        )
        .expect("update");
        assert_eq!(updated.base_url, "https://ha.example.com/subpath");
        assert!(updated.websocket);
        assert!(updated.frame);
        assert!(updated.rewrite_origin);
        assert_eq!(updated.title, "Home Assistant");
        assert_eq!(
            config
                .proxy
                .iter()
                .filter(|entry| entry.id == "homeassistant")
                .count(),
            1
        );
    }

    #[test]
    fn configure_proxy_mount_rejects_unsafe_values() {
        let mut config = Config::default();
        for (base_url, host) in [
            ("ftp://127.0.0.1:8123", None),
            ("http://user:pass@127.0.0.1:8123", None),
            ("http://127.0.0.1:8123/?query=1", None),
            ("http://127.0.0.1:8123/#fragment", None),
            ("http://127.0.0.1:8123", Some("evil.example.com")),
        ] {
            assert!(
                configure_proxy_mount(
                    &mut config,
                    "homeassistant",
                    base_url,
                    host,
                    None,
                    None,
                    None,
                    None
                )
                .is_err(),
                "{base_url}"
            );
        }
    }

    #[test]
    fn module_inventory_peer_entries_keep_only_safe_fields() {
        let value = json!({
            "id": "system",
            "name": "System",
            "version": "0.3.6",
            "api_version": "1",
            "description": "Live host metrics.",
            "icon": "ui/icon.svg",
            "has_page": true,
            "has_overview": true,
            "has_settings": false,
            "overview_width": 2,
            "overview_height": 3,
            "enabled": true,
            "config": { "token": "secret" },
            "source": "/home/me/private",
            "git": { "repository": "git@example.com:private/repo" },
            "ws_token": "secret",
            "granted_permissions": ["agent"]
        });
        let entry = ModuleInventoryEntry::from_peer(&value, "peer-a", "Studio").unwrap();
        assert_eq!(entry.id, "system");
        assert_eq!(entry.node, "peer-a");
        assert!(!entry.local);
        let serialized = serde_json::to_string(&entry).unwrap();
        for secret in [
            "secret",
            "config",
            "source",
            "repository",
            "ws_token",
            "granted_permissions",
            "/home/me/private",
        ] {
            assert!(
                !serialized.contains(secret),
                "inventory leaked {secret}: {serialized}"
            );
        }
    }

    #[test]
    fn module_inventory_peer_entries_tolerate_missing_fields() {
        let entry =
            ModuleInventoryEntry::from_peer(&json!({ "id": "files" }), "peer", "Peer").unwrap();
        assert_eq!(entry.name, "files");
        assert_eq!(entry.overview_width, 2);
        assert_eq!(entry.overview_height, 3);
        assert!(entry.enabled);
        assert!(!entry.has_page);
        assert!(ModuleInventoryEntry::from_peer(&json!({}), "peer", "Peer").is_none());
    }
}
