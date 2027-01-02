use super::rpc::{RpcRequest, module_rpc};
use super::*;
use futures_util::StreamExt;
use std::io::Read;

// A peer may have prepended its SDK to a fragment with no document head.
// Never splice another script into a literal "<head>" inside that SDK.
fn inject_before_scripts(html: &str, inject: &str) -> String {
    let prefix = html
        .split_once("<script")
        .map_or(html, |(prefix, _)| prefix);
    let insert = prefix
        .find("<head>")
        .map_or(0, |head| head + "<head>".len());
    format!("{}{inject}{}", &html[..insert], &html[insert..])
}

fn inject_hub_sdk(html: &str, sdk: &str) -> String {
    // The peer injected <base ...><script>SDK</script> together. Preserve
    // that order: an isolated bootstrap reads the base before the first
    // script, otherwise it will substitute the module root for ui/.
    let script = format!("<script>{sdk}</script>");
    if let Some(start) = html.find("<script") {
        if html[start..].starts_with(&script) {
            return html.to_owned();
        }
        if html[..start].contains("<base href=\"") {
            return format!("{}{script}{}", &html[..start], &html[start..]);
        }
    }
    inject_before_scripts(html, &script)
}

#[test]
fn remote_sdk_precedes_peer_script_even_on_headless_fragments() {
    let base = "<base href=\"/m/card/ui/\">";
    let peer = "<script>/* <head> */</script>";
    for page in ["<p>Card</p>", "<html><head></head></html>"] {
        let served = inject_before_scripts(page, &format!("{base}{peer}"));
        let proxied = inject_hub_sdk(&served, "hub()");
        assert!(proxied.contains(&format!("{base}<script>hub()</script>{peer}")));
        assert_eq!(inject_hub_sdk(&served, "/* <head> */"), served);
        assert_eq!(
            proxied
                .replace("<script>hub()</script>", "")
                .replace(base, "")
                .replace(peer, ""),
            page
        );
    }
}
const MAX_MODULE_ASSET_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const MACHINE_ID_HEADER: &str = "x-orqella-machine";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ModuleSurface {
    Page,
    Overview,
    Settings,
}

pub(super) async fn module_index(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    serve_module_file(state, id, String::new(), ModuleSurface::Page).await
}

pub(super) async fn module_overview(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    serve_module_file(state, id, String::new(), ModuleSurface::Overview).await
}

pub(super) async fn module_settings(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    serve_module_file(state, id, String::new(), ModuleSurface::Settings).await
}

pub(super) async fn module_asset(
    State(state): State<Arc<AppState>>,
    Path((id, path)): Path<(String, String)>,
) -> Response {
    serve_module_file(state, id, path, ModuleSurface::Page).await
}

/// Runtime module data belongs to the sidecar, never to the static asset
/// route. The first path segment `data` is reserved for daemon-preserved
/// module state and may contain credentials or large model files.
pub(super) fn module_asset_allowed(relative: &str) -> bool {
    if relative.contains('\\') {
        return false;
    }
    let first = relative.split('/').next().unwrap_or_default();
    if ["data", "backend", "tests", "scripts", ".github"]
        .iter()
        .any(|part| first.eq_ignore_ascii_case(part))
    {
        return false;
    }
    !relative.split('/').any(|part| {
        part.starts_with('.')
            || part.eq_ignore_ascii_case("sidecar.log")
            || part.eq_ignore_ascii_case("module.toml")
            || part.eq_ignore_ascii_case(crate::modules::signing::SIGNATURE_FILE)
    })
}

pub(super) async fn serve_module_file(
    state: Arc<AppState>,
    id: String,
    requested: String,
    surface: ModuleSurface,
) -> Response {
    let Some(module) = state.modules.get(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !module.state.enabled {
        return (StatusCode::FORBIDDEN, "module is disabled").into_response();
    }
    let relative = if requested.is_empty() {
        match surface {
            ModuleSurface::Overview => module.manifest.overview.clone(),
            ModuleSurface::Settings => module.manifest.settings.clone(),
            ModuleSurface::Page => module.manifest.entry.clone(),
        }
    } else {
        Some(requested)
    };
    let Some(relative) = relative else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !module_asset_allowed(&relative) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(path) = util::safe_join(&module.root, &relative) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(root) = module.root.canonicalize().ok() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(resolved_relative) = path.strip_prefix(&root) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let resolved_relative = resolved_relative.to_string_lossy().replace('\\', "/");
    if !module_asset_allowed(&resolved_relative) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let root = module.root.clone();
    let relative_for_open = resolved_relative.clone();
    let bytes = match tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        let mut file = util::open_read_beneath(&root, std::path::Path::new(&relative_for_open))?;
        let mut bytes = Vec::new();
        file.by_ref()
            .take(MAX_MODULE_ASSET_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_MODULE_ASSET_BYTES {
            anyhow::bail!("module asset is too large");
        }
        Ok(bytes)
    })
    .await
    {
        Ok(Ok(bytes)) => bytes,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    if mime.type_() == mime_guess::mime::TEXT && mime.subtype() == "html" {
        let html = String::from_utf8_lossy(&bytes);
        let sdk = include_str!("../assets/sdk.js");
        let parent = std::path::Path::new(&relative)
            .parent()
            .unwrap_or_else(|| std::path::Path::new(""))
            .to_string_lossy()
            .trim_matches('/')
            .to_string();
        let base = if parent.is_empty() {
            format!("/m/{id}/")
        } else {
            format!("/m/{id}/{parent}/")
        };
        let inject = format!("<base href=\"{base}\"><script>{sdk}</script>");
        let html = inject_before_scripts(&html, &inject);
        let frame_sources = module.manifest.ui.frame_sources();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_str(&format!(
                "sandbox allow-scripts allow-forms allow-popups; default-src 'self' data: blob:; script-src 'unsafe-inline' 'unsafe-eval' *; style-src 'unsafe-inline' *; img-src * data:; connect-src 'self' ws: wss:; frame-src 'self'{frame_sources}"
            ))
            .unwrap_or_else(|_| {
                HeaderValue::from_static(
                    "sandbox allow-scripts allow-forms allow-popups; default-src 'self' data: blob:; script-src 'unsafe-inline' 'unsafe-eval' *; style-src 'unsafe-inline' *; img-src * data:; connect-src 'self' ws: wss:; frame-src 'self'",
                )
            }),
        );
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        if let Ok(value) = HeaderValue::from_str(&module.manifest.ui.frame_origins.join(" ")) {
            headers.insert(
                header::HeaderName::from_static("x-orqella-frame-origins"),
                value,
            );
        }
        return (headers, html).into_response();
    }
    (
        [
            (header::CONTENT_TYPE, mime.as_ref()),
            (header::CACHE_CONTROL, "no-cache"),
            (
                header::CONTENT_SECURITY_POLICY,
                "sandbox; default-src 'none'",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ],
        bytes,
    )
        .into_response()
}

fn peer_origins(value: &Value) -> Vec<String> {
    let Some(list) = value.as_array() else {
        return vec![];
    };
    if list.len() > crate::modules::manifest::MAX_FRAME_ORIGINS {
        return vec![];
    }
    let Some(origins) = list
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
    else {
        return vec![];
    };
    crate::modules::manifest::validated_frame_origins(&origins).unwrap_or_default()
}

#[test]
fn peer_embed_policy_rejects_the_entire_invalid_declaration() {
    for invalid in [
        json!(null),
        json!("https://example.test"),
        json!(["https://valid.test", 3]),
        json!(["https://valid.test", "https://*.example.test"]),
        json!(["http://example.test"]),
        json!(["https://example.test/path"]),
        json!(["https://example.test", "https://example.test:443"]),
    ] {
        assert!(peer_origins(&invalid).is_empty());
    }
    assert_eq!(
        peer_origins(&json!(["https://PEER.test:443"])),
        ["https://peer.test"]
    );
    let untrusted = HeaderValue::from_static("frame-src *; sandbox allow-same-origin");
    let policy = module_csp_with_sandbox(Some(&untrusted), "");
    assert_eq!(
        policy,
        "sandbox allow-scripts allow-forms allow-popups; frame-src 'self'; "
    );
}

// An incomplete snapshot is not proof of removal. Validate the complete list
// before replacing the peer's frame policies or issuing any hub credentials.
fn peer_inventory(bytes: &[u8]) -> Option<Vec<Value>> {
    let mut modules: Vec<Value> = serde_json::from_slice(bytes).ok()?;
    let mut ids = std::collections::HashSet::new();
    for module in &mut modules {
        let id = module["id"].as_str()?;
        util::validate_module_id(id).ok()?;
        if !ids.insert(id.to_string())
            || !module["enabled"].is_boolean()
            || !module["name"].is_string()
            || module["version"].as_str()?.is_empty()
            || !module["config"].is_object()
            || !module["config_schema"]["fields"].is_array()
        {
            return None;
        }
        for key in ["permissions", "granted_permissions", "pending_permissions"] {
            if !module[key].as_array()?.iter().all(Value::is_string) {
                return None;
            }
        }
        for key in ["has_page", "has_overview", "has_settings"] {
            if module.get(key).is_some_and(|flag| !flag.is_boolean()) {
                return None;
            }
        }
        // Retain only the public ManifestSummary, ModuleView and inventory
        // fields. Protocol 1 peers may omit review and continuity metadata.
        module.as_object_mut()?.retain(|key, _| {
            matches!(
                key.as_str(),
                "id" | "name"
                    | "version"
                    | "api_version"
                    | "description"
                    | "icon"
                    | "node_scope"
                    | "instances"
                    | "surface"
                    | "has_page"
                    | "has_overview"
                    | "has_settings"
                    | "overview_default"
                    | "overview_width"
                    | "overview_height"
                    | "frame_origins"
                    | "page_default"
                    | "permissions"
                    | "dependencies"
                    | "backend"
                    | "backend_supported"
                    | "backend_platform"
                    | "backend_platforms"
                    | "backend_sandbox"
                    | "backend_network"
                    | "backend_command"
                    | "backend_read_paths"
                    | "mcp"
                    | "git_signer"
                    | "instance_signer"
                    | "enabled"
                    | "granted_permissions"
                    | "pending_permissions"
                    | "grant_ids"
                    | "instance_id"
                    | "resume_id"
                    | "recovery_id"
                    | "permission_revision"
                    | "permission_changes"
                    | "config_schema"
                    | "config_revision"
                    | "config_changes"
                    | "config"
                    | "source"
                    | "installed_at"
                    | "backend_sandbox_effective"
                    | "git"
                    | "access_revision"
                    | "sidecar"
            )
        });
    }
    Some(modules)
}

#[test]
fn legacy_inventory_omits_unverified_fields_and_rejects_partial_snapshots() {
    let old = json!({"id":"sample","version":"1.0","name":"Example","enabled":true,
        "permissions":[],"granted_permissions":[],"pending_permissions":[],
        "config":{},"config_schema":{"fields":[]},"surface":"future",
        "remote_node":"wrong","ws_token":"private","agent_lineage":"private",
        "browser_origin_id":"wrong","unexpected":"future"});
    let parse = |rows: Value| peer_inventory(&serde_json::to_vec(&rows).unwrap());
    let entries = parse(json!([old])).unwrap();
    assert_eq!(entries[0]["surface"], "future");
    for key in [
        "remote_node",
        "ws_token",
        "agent_lineage",
        "browser_origin_id",
        "unexpected",
        "instance_id",
        "permission_revision",
        "resume_id",
    ] {
        assert!(entries[0].get(key).is_none(), "{key}");
    }
    assert!(parse(json!([old, old])).is_none());
    assert!(parse(json!([old, null])).is_none());
    for (key, bad) in [
        ("enabled", json!("false")),
        ("id", json!("..")),
        ("config", Value::Null),
        ("permissions", json!([{}])),
    ] {
        let mut other = old.clone();
        other["id"] = json!("other");
        other[key] = bad;
        assert!(parse(json!([old, other])).is_none(), "{key}");
    }
}

fn project_peer_inventory(state: &AppState, node: &str, modules: &mut [Value]) {
    let mut policies = Vec::new();
    for module in modules {
        let id = module["id"].as_str().expect("validated peer module id");
        let scope = format!("{node}:{id}");
        let origins = if module["enabled"] == true {
            peer_origins(&module["frame_origins"])
        } else {
            vec![]
        };
        let sources = origins.join(" ");
        // A peer cannot choose another machine's storage or CSP label. Bind
        // the policy to the release so a stale view cannot gain new providers.
        let label = crate::modules::store::browser_origin_id(&format!(
            "peer\0{node}\0{id}\0{}\0{sources}",
            module["version"]
        ));
        if !sources.is_empty() {
            policies.push((
                label.clone(),
                crate::state::PeerFramePolicy {
                    node: node.to_owned(),
                    module: id.to_owned(),
                    sources: format!(" {sources}"),
                },
            ));
        }
        module["browser_origin_id"] = json!(label);
        module["frame_origins"] = json!(origins);
        let backend = module["grant_ids"]["backend"]
            .as_str()
            .and_then(|s| s.parse().ok());
        module["ws_token"] = json!(state.ws_token_for(&scope, backend));
        module["remote_node"] = json!(node);
    }
    let mut cache = state.peer_frames.write().expect("peer frame policies");
    cache.retain(|_, entry| entry.node != node);
    let available = 4096usize.saturating_sub(cache.len());
    cache.extend(policies.into_iter().take(available));
}

#[derive(Deserialize)]
pub(super) struct AccessQuery {
    pub(super) after: uuid::Uuid,
    pub(super) expected_machine: Option<String>,
}

#[derive(Default, Deserialize)]
pub(super) struct InventoryQuery {
    pub(super) expected_machine: Option<String>,
}

// A bookmark supplies an expectation, never authority. Resolve through the
// authenticated live route; cached names and health cannot satisfy it.
pub(super) async fn check_destination(
    state: &AppState,
    node: &str,
    expected: Option<&str>,
) -> Result<(), Box<Response>> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let invalid = || Box::new(unverified_destination());
    if expected == "local" || util::validate_module_id(expected).is_err() {
        return Err(invalid());
    }
    if node == "local" {
        return (state.config().machine_id == expected)
            .then_some(())
            .ok_or_else(invalid);
    }
    if !state
        .resolve_peer(node)
        .is_some_and(|peer| peer.effective_machine_id() == expected)
    {
        return Err(invalid());
    }
    match launches::verified_machine(state, node).await {
        Ok(machine) if machine == expected => Ok(()),
        _ => Err(invalid()),
    }
}

pub(super) fn matches_inventory_machine(
    response: &reqwest::Response,
    expected: Option<&str>,
) -> bool {
    expected.is_none_or(|expected| {
        response
            .headers()
            .get(MACHINE_ID_HEADER)
            .and_then(|value| value.to_str().ok())
            == Some(expected)
    })
}

pub(super) fn unverified_destination() -> Response {
    api_error(
        StatusCode::CONFLICT,
        "destination_unverified",
        "Cannot verify the bookmarked computer. Check its identity and connection.",
    )
}

fn revision_response(revision: uuid::Uuid) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "revision": revision })),
    )
        .into_response()
}

async fn local_access(state: &AppState, query: AccessQuery) -> Response {
    let mut revision = state.modules.watch_access();
    if *revision.borrow() == query.after {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), revision.changed()).await;
    }
    revision_response(*revision.borrow())
}

pub(super) async fn peer_access(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<AccessQuery>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    let machine = state.config().machine_id.clone();
    (
        [(MACHINE_ID_HEADER, machine)],
        local_access(&state, query).await,
    )
        .into_response()
}

pub(super) async fn node_access(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
    Query(query): Query<AccessQuery>,
) -> Response {
    if node == "local" {
        if let Err(response) =
            check_destination(&state, &node, query.expected_machine.as_deref()).await
        {
            return *response;
        }
        return local_access(&state, query).await;
    }
    let Some(peer) = state.resolve_peer(&node) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Err(response) = check_destination(&state, &node, query.expected_machine.as_deref()).await
    {
        return *response;
    }
    let Some(url) = state.peer_url(&peer) else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let request = state.client.get(format!(
        "{}/api/v1/peer/module-access?after={}",
        url.trim_end_matches('/'),
        query.after
    ));
    let Ok(mut response) = peers::with_auth(request, &peer)
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
    else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    if response.status() != StatusCode::OK {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    if !matches_inventory_machine(&response, query.expected_machine.as_deref()) {
        return unverified_destination();
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= 256 => bytes.extend_from_slice(&chunk),
            Ok(None) => break,
            _ => return StatusCode::BAD_GATEWAY.into_response(),
        }
    }
    #[derive(Deserialize)]
    struct Revision {
        revision: uuid::Uuid,
    }
    if query.expected_machine.is_some() && !launches::same_route(&state, &node, &peer) {
        return target_unauthorized();
    }
    match serde_json::from_slice::<Revision>(&bytes) {
        Ok(value) => revision_response(value.revision),
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}

pub(super) async fn node_modules(
    State(state): State<Arc<AppState>>,
    Path(node): Path<String>,
    Query(query): Query<InventoryQuery>,
) -> Response {
    if node == "local" {
        if let Err(response) =
            check_destination(&state, &node, query.expected_machine.as_deref()).await
        {
            return *response;
        }
        return modules::list_modules(State(state)).await;
    }
    let peer = match peer_by_id(&state, &node) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    if let Err(response) = check_destination(&state, &node, query.expected_machine.as_deref()).await
    {
        return *response;
    }
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let Ok(lease) = state.destination_lease(&peer) else {
        return target_unauthorized();
    };
    let request = state
        .client
        .get(format!("{}/api/v1/peer/modules", url.trim_end_matches('/')));
    let response = match peers::with_auth(request, &peer)
        .timeout(Duration::from_secs(4))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return target_error(error),
    };
    match response.status() {
        StatusCode::OK => {}
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return target_unauthorized(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => {
            return api_error(
                StatusCode::BAD_GATEWAY,
                "unsupported",
                "this machine is running an older Orqella build; update it to enable remote modules",
            );
        }
        _ => {
            return api_error(
                StatusCode::BAD_GATEWAY,
                "target_failure",
                "Could not load peer modules.",
            );
        }
    }
    if !matches_inventory_machine(&response, query.expected_machine.as_deref()) {
        return unverified_destination();
    }
    let Some(mut modules) = peers::read_reply(response, peers::JSON_LIMIT)
        .await
        .ok()
        .and_then(|bytes| peer_inventory(&bytes))
    else {
        return invalid_target_response();
    };
    if lease.is_some_and(|lease| !lease.valid()) || !launches::same_route(&state, &node, &peer) {
        return target_unauthorized();
    }
    project_peer_inventory(&state, &node, &mut modules);
    Json(modules).into_response()
}

pub(super) async fn node_module_rpc(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
    Json(body): Json<RpcRequest>,
) -> Response {
    if util::validate_module_id(&id).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid module id").into_response();
    }
    if node == "local" {
        return module_rpc(State(state), Path(id), Json(body)).await;
    }
    let peer = match peer_by_id(&state, &node) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    // Old peers ignore new request fields. Never let one answer a job
    // lookup without checking its installation owner, even after downgrade.
    let lookup = body.method == "agent.status"
        || (body.method == "hooks.run"
            && body.params["name"] == "conversation.open"
            && body.params["params"].get("job").is_some());
    let target = format!(
        "{}/api/v1/peer/modules/{id}/rpc{}",
        url.trim_end_matches('/'),
        if lookup { "/owned-job" } else { "" }
    );
    let Ok(destination) = launches::Destination::for_rpc(&state, &peer, &body).await else {
        return (
            StatusCode::CONFLICT,
            "Cannot verify the destination machine.",
        )
            .into_response();
    };
    let response = peers::with_auth(state.client.post(target), &peer)
        .json(&body)
        .timeout(std::time::Duration::from_secs(180))
        .send()
        .await;
    match response {
        Ok(response) => {
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED {
                return target_unauthorized();
            }
            if lookup
                && matches!(
                    status,
                    StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
                )
            {
                return (StatusCode::CONFLICT, Json(json!({"ok": false, "code": "unsupported", "error":
                    "Check the module installation and update Orqella on this machine to look up agent jobs."}))).into_response();
            }
            if !status.is_success() && !status.is_client_error() {
                return api_error(
                    StatusCode::BAD_GATEWAY,
                    "target_failure",
                    "Remote module unavailable.",
                );
            }
            let header_code = response.headers().get("x-orqella-error").cloned();
            let Ok(bytes) = peers::read_reply(response, peers::JSON_LIMIT).await else {
                return invalid_target_response();
            };
            let mut value: Value = match serde_json::from_slice(&bytes) {
                Ok(Value::Object(map))
                    if map.get("ok") == Some(&Value::Bool(false))
                        && map.get("error").is_some_and(Value::is_string) =>
                {
                    Value::Object(map)
                }
                Ok(Value::Object(map))
                    if status.is_success()
                        && map.get("ok") == Some(&Value::Bool(true))
                        && map.contains_key("result") =>
                {
                    Value::Object(map)
                }
                _ if !status.is_success() => {
                    json!({"ok": false, "error": "Remote module unavailable."})
                }
                _ => return invalid_target_response(),
            };
            let ok = value.get("ok").and_then(Value::as_bool) == Some(true);
            // Only the hub can report a session or transport failure. Keep
            // legacy HTTP-200 denials, but project only RPC-domain codes.
            if !ok {
                let mut failure = json!({"ok":false, "error":value["error"]});
                if let Some(code) = header_code
                    .as_ref()
                    .and_then(|v| v.to_str().ok())
                    .or_else(|| value["code"].as_str())
                    .filter(|code| {
                        matches!(
                            *code,
                            "module_changed"
                                | "grant_required"
                                | "access_revoked"
                                | "invalid_request"
                                | "unsupported"
                        )
                    })
                {
                    failure["code"] = json!(code);
                }
                return (status, Json(failure)).into_response();
            }
            value
                .as_object_mut()
                .unwrap()
                .retain(|key, _| matches!(key.as_str(), "ok" | "result"));
            if let Some(destination) = destination
                && (!value["result"].is_object()
                    || destination
                        .project(&state, &body, &mut value["result"])
                        .is_err())
            {
                if body.method != "hooks.run" || !value["result"].is_object() {
                    return (StatusCode::BAD_GATEWAY, "Invalid app destination.").into_response();
                }
                // A job may already exist. Preserve its ID and report the
                // failed navigation separately so clients don't resubmit.
                value["result"].as_object_mut().unwrap().remove("open");
                value["result"]["open_error"] = json!("Invalid viewer destination.");
            }
            match body.method.as_str() {
                "download.prepare" => {
                    if let Some(result) = value.get_mut("result").and_then(Value::as_object_mut) {
                        let url = result
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        if let Some(rest) = url.strip_prefix("/api/v1/downloads/") {
                            result.insert(
                                "url".into(),
                                json!(format!("/api/v1/nodes/{node}/downloads/{rest}")),
                            );
                        }
                    }
                }
                "media.capability" => {
                    if let Some(result) = value.get_mut("result").and_then(Value::as_object_mut) {
                        let prefix = result
                            .get("prefix")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let local = format!("/m/{id}/media/");
                        let Some(token) = prefix
                            .strip_prefix(&local)
                            .and_then(|rest| rest.strip_suffix('/'))
                            .filter(|s| {
                                !matches!(*s, "" | "." | "..")
                                    && s.len() <= 2048
                                    && s.bytes()
                                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                            })
                        else {
                            return (StatusCode::BAD_GATEWAY, "invalid peer media prefix")
                                .into_response();
                        };
                        let ttl = result
                            .get("expires_in")
                            .and_then(Value::as_u64)
                            .unwrap_or(1800)
                            .min(21600);
                        let grant = crate::media::issue_for(&format!("{node}:{id}"), ttl, token);
                        result.insert(
                            "prefix".into(),
                            json!(format!("/n/{node}/m/{id}/media/{grant}/")),
                        );
                    }
                }
                _ => {}
            }
            (status, Json(value)).into_response()
        }
        Err(error) => target_error(error),
    }
}

pub(super) async fn peer_modules(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    modules::module_inventory(state, modules::InventoryAudience::Peer).await
}

pub(super) async fn peer_module_rpc(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<RpcRequest>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    state.audit(
        "peer.module.rpc",
        json!({ "module": id, "method": body.method }),
    );
    module_rpc(State(state), Path(id), Json(body)).await
}

pub(super) async fn peer_module_page(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    serve_module_file(state, id, String::new(), ModuleSurface::Page).await
}

pub(super) async fn peer_module_overview(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    serve_module_file(state, id, String::new(), ModuleSurface::Overview).await
}

pub(super) async fn peer_module_settings(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    serve_module_file(state, id, String::new(), ModuleSurface::Settings).await
}

pub(super) async fn peer_module_asset(
    State(state): State<Arc<AppState>>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    serve_module_file(state, id, path, ModuleSurface::Page).await
}

pub(super) async fn remote_module_index(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    remote_module_file(state, node, id, ModuleSurface::Page, None).await
}

pub(super) async fn remote_module_overview(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    remote_module_file(state, node, id, ModuleSurface::Overview, None).await
}

pub(super) async fn remote_module_settings(
    State(state): State<Arc<AppState>>,
    Path((node, id)): Path<(String, String)>,
) -> Response {
    remote_module_file(state, node, id, ModuleSurface::Settings, None).await
}

pub(super) async fn remote_module_asset(
    State(state): State<Arc<AppState>>,
    Path((node, id, path)): Path<(String, String, String)>,
) -> Response {
    remote_module_file(state, node, id, ModuleSurface::Page, Some(path)).await
}

fn module_csp_with_sandbox(peer: Option<&HeaderValue>, sources: &str) -> HeaderValue {
    const DEFAULT: &str = "default-src 'self' data: blob:; script-src 'unsafe-inline' 'unsafe-eval' *; style-src 'unsafe-inline' *; img-src * data:; connect-src 'self' ws: wss:; frame-src 'self'";
    let peer = peer
        .and_then(|value| value.to_str().ok())
        .unwrap_or(DEFAULT);
    let directives = peer
        .split(';')
        .map(str::trim)
        .filter(|directive| {
            !directive.is_empty()
                && !directive.to_ascii_lowercase().starts_with("sandbox")
                && !directive.to_ascii_lowercase().starts_with("frame-src")
                && !directive
                    .to_ascii_lowercase()
                    .starts_with("frame-ancestors")
        })
        .collect::<Vec<_>>();
    // Module documents can be nested inside another sandboxed module surface
    // (for example the VM Lab VNC console). That parent has an opaque origin,
    // so `frame-ancestors 'self'` would block the nested document. The shell
    // still owns top-level framing; module scripts remain sandboxed and cannot
    // read the parent origin.
    let policy = format!(
        "sandbox allow-scripts allow-forms allow-popups; frame-src 'self'{sources}; {}",
        directives.join("; ")
    );
    HeaderValue::from_str(&policy).unwrap_or_else(|_| {
        HeaderValue::from_static("sandbox allow-scripts allow-forms allow-popups; frame-src 'self'")
    })
}

pub(super) async fn remote_module_file(
    state: Arc<AppState>,
    node: String,
    id: String,
    surface: ModuleSurface,
    asset: Option<String>,
) -> Response {
    if util::validate_module_id(&id).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid module id").into_response();
    }
    let peer = match peer_by_id(&state, &node) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let target = if let Some(path) = asset {
        let Some(path) = proxy::safe_rest(&path) else {
            return (StatusCode::BAD_REQUEST, "invalid module asset path").into_response();
        };
        format!(
            "{}/api/v1/peer/modules/{}/asset/{}",
            url.trim_end_matches('/'),
            id,
            path
        )
    } else {
        let suffix = match surface {
            ModuleSurface::Page => "",
            ModuleSurface::Overview => "/overview",
            ModuleSurface::Settings => "/settings",
        };
        format!(
            "{}/api/v1/peer/modules/{}{}",
            url.trim_end_matches('/'),
            id,
            suffix
        )
    };
    let response = peers::with_auth(state.client.get(target), &peer)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(_) => {
            return (StatusCode::BAD_GATEWAY, "remote module request failed").into_response();
        }
    };
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let content_security_policy = response
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .cloned();
    let content_type_options = response
        .headers()
        .get(header::X_CONTENT_TYPE_OPTIONS)
        .cloned();
    let sources = state
        .peer_frames
        .read()
        .expect("peer frame policies")
        .values()
        .find(|p| p.node == node && p.module == id)
        .map(|p| p.sources.clone())
        .unwrap_or_default();
    // Peers add a base and their SDK after checking the file size.
    let limit = MAX_MODULE_ASSET_BYTES as usize
        + if content_type.starts_with("text/html") {
            256 * 1024
        } else {
            0
        };
    let bytes = match peers::read_reply(response, limit).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (StatusCode::BAD_GATEWAY, "remote module response failed").into_response();
        }
    };
    let bytes = if content_type.starts_with("text/html") {
        let html = String::from_utf8_lossy(&bytes);
        let peer_base = format!("href=\"/m/{id}/");
        let local_base = format!("href=\"/n/{node}/m/{id}/");
        let html = html.replace(&peer_base, &local_base);
        // Use this daemon's SDK for remote pages too. Besides keeping the
        // frame nonce contract consistent across a rolling upgrade, it avoids
        // trusting a peer's older (or modified) SDK for the local frame.
        inject_hub_sdk(&html, include_str!("../assets/sdk.js")).into_bytes()
    } else {
        bytes
    };
    let mut headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(&content_type) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    let cache = if content_type.starts_with("text/html") {
        "no-store"
    } else {
        "no-cache"
    };
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        module_csp_with_sandbox(content_security_policy.as_ref(), &sources),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        content_type_options.unwrap_or_else(|| HeaderValue::from_static("nosniff")),
    );
    if !sources.is_empty()
        && let Ok(value) = HeaderValue::from_str(sources.trim())
    {
        headers.insert(
            header::HeaderName::from_static("x-orqella-frame-origins"),
            value,
        );
    }
    (
        StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
        headers,
        bytes,
    )
        .into_response()
}

pub(super) fn ws_query(uri: &Uri) -> String {
    let query = uri
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|part| {
            !url::form_urlencoded::parse(part.as_bytes()).any(|(key, _)| key == "__orqella_ws")
        })
        .collect::<Vec<_>>()
        .join("&");
    if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    }
}

pub(super) fn ws_token(uri: &Uri) -> Option<String> {
    url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .find(|(key, _)| key == "__orqella_ws")
        .map(|(_, value)| value.into_owned())
}

fn socket_grant(
    state: &AppState,
    scope: &str,
    uri: &Uri,
) -> Option<(Option<crate::pairing::AccessLease>, Option<uuid::Uuid>)> {
    state.socket_grant(scope, &ws_token(uri)?)
}

async fn sidecar_upgrade(
    ws: (WebSocketUpgrade, HeaderMap),
    state: Arc<AppState>,
    id: String,
    path: String,
    uri: Uri,
    grant: Option<AccessLease>,
    lease: ModuleLease,
) -> Response {
    let query = ws_query(&uri);
    let Ok((port, token)) = state.sidecars.websocket_target(&id) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let target = format!(
        "ws://127.0.0.1:{port}/ws/{}{query}",
        path.trim_start_matches('/')
    );
    let (Ok(mut request), Ok(token)) = (
        target.as_str().into_client_request(),
        HeaderValue::from_str(&token),
    ) else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    request
        .headers_mut()
        .insert("X-Orqella-Module-Token", token);
    websocket_upgrade(ws, request, None, grant, None, Some(lease)).await
}

pub(super) async fn module_ws(
    State(state): State<Arc<AppState>>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(module) = state.modules.get(&id) else {
        return (StatusCode::NOT_FOUND, "module not found").into_response();
    };
    if !module.state.enabled || !module.grants("backend") || !state.sidecars.is_running(&id) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "module backend is not running or is not permitted",
        )
            .into_response();
    }
    let Some((grant, backend)) = socket_grant(&state, &id, &uri) else {
        return (StatusCode::FORBIDDEN, "invalid module WebSocket token").into_response();
    };
    let Ok(lease) = module.lease(&["backend"]) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if backend != module.grant_id("backend") {
        return StatusCode::FORBIDDEN.into_response();
    }
    sidecar_upgrade((ws, headers), state, id, path, uri, grant, lease).await
}

/// Same-origin streaming proxy for a module's own sidecar. Authorized by the
/// short-lived capability minted by `media.capability`; the daemon injects the
/// sidecar token server-side, so the page never sees it. Forwards Range/status
/// and streams the body, which lets `<video>` (and native iOS HLS) play straight
/// from the sidecar through the daemon.
pub(super) async fn module_media(
    State(state): State<Arc<AppState>>,
    Path((id, token, path)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    serve_module_media(&state, &id, &token, &path, &uri, &headers).await
}

pub(super) async fn peer_module_media(
    State(state): State<Arc<AppState>>,
    Path((id, token, path)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    serve_module_media(&state, &id, &token, &path, &uri, &headers).await
}

pub(super) async fn remote_module_media(
    State(state): State<Arc<AppState>>,
    Path((node, id, token, path)): Path<(String, String, String, String)>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if util::validate_module_id(&id).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid module id").into_response();
    }
    if node == "local" {
        return serve_module_media(&state, &id, &token, &path, &uri, &headers).await;
    }
    let Some((owner, token)) = crate::media::authorize(
        |id| state.access_generation(id),
        &token,
        &format!("{node}:{id}"),
    ) else {
        return (StatusCode::FORBIDDEN, "invalid or expired media capability").into_response();
    };
    let peer = match peer_by_id(&state, &node) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let Some(peer_url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let Ok(destination) = state.destination_lease(&peer) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(rest) = proxy::safe_rest(&path) else {
        return (StatusCode::BAD_REQUEST, "invalid media path").into_response();
    };
    let encoded = rest
        .split('/')
        .map(crate::util::percent_encode)
        .collect::<Vec<_>>()
        .join("/");
    let query = uri
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let target = format!(
        "{}/api/v1/peer/modules/{id}/media/{token}/{encoded}{query}",
        peer_url.trim_end_matches('/')
    );
    let mut request = state
        .client
        .get(target)
        .header("X-Orqella-Peer-Token", &peer.token);
    for name in [header::RANGE, header::IF_RANGE] {
        if let Some(value) = headers.get(&name) {
            request = request.header(name, value);
        }
    }
    let upstream = match request.send().await {
        Ok(response) => response,
        Err(_) => {
            return (StatusCode::BAD_GATEWAY, "could not reach the media machine").into_response();
        }
    };
    let status = upstream.status();
    if !status.is_success() {
        return (status, "media unavailable or expired").into_response();
    }
    let response = super::downloads::transfer_headers(status, upstream.headers());
    let stream = upstream
        .bytes_stream()
        .map(|result| result.map_err(std::io::Error::other));
    let response = response
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| {
            (StatusCode::BAD_GATEWAY, "could not build media response").into_response()
        });
    guard_stream(
        guard_stream(response, owner),
        destination.map(crate::pairing::AccessLease::Peer),
    )
}

async fn serve_module_media(
    state: &Arc<AppState>,
    id: &str,
    token: &str,
    path: &str,
    uri: &Uri,
    headers: &HeaderMap,
) -> Response {
    if util::validate_module_id(id).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid module id").into_response();
    }
    let Some(module) = state.modules.get(id) else {
        return (StatusCode::NOT_FOUND, "module not found").into_response();
    };
    if !module.state.enabled {
        return (StatusCode::SERVICE_UNAVAILABLE, "module is disabled").into_response();
    }
    if !module.grants("backend") || !state.sidecars.is_running(id) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "module backend is not running or is not permitted",
        )
            .into_response();
    }
    let (Some(scope), Ok(lease)) = (module.media_scope(), module.lease(&["backend"])) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some((owner, _)) = crate::media::authorize(|id| state.access_generation(id), token, &scope)
    else {
        return (StatusCode::FORBIDDEN, "invalid or expired media capability").into_response();
    };
    let Some(rest) = crate::proxy::safe_rest(path) else {
        return (StatusCode::BAD_REQUEST, "invalid media path").into_response();
    };
    if rest.is_empty() {
        return (StatusCode::NOT_FOUND, "media path is empty").into_response();
    }
    let query = uri
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let target = format!("/{rest}{query}");
    guard_stream(
        module_response(
            lease,
            super::downloads::stream_sidecar_path(state, id, &target, headers),
        )
        .await,
        owner,
    )
}

pub(super) async fn remote_module_ws(
    State(state): State<Arc<AppState>>,
    Path((node, id, path)): Path<(String, String, String)>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    ws: WebSocketUpgrade,
) -> Response {
    if util::validate_module_id(&id).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid module id").into_response();
    }
    let Some(path) = proxy::safe_rest(&path) else {
        return (StatusCode::BAD_REQUEST, "invalid module websocket path").into_response();
    };
    let peer = match peer_by_id(&state, &node) {
        Ok(peer) => peer,
        Err(error) => return (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    };
    let Some(peer_url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "peer has no reachable URL").into_response();
    };
    let Some((grant, backend)) = socket_grant(&state, &format!("{node}:{id}"), &uri) else {
        return (
            StatusCode::FORBIDDEN,
            "invalid remote module WebSocket token",
        )
            .into_response();
    };
    let query = ws_query(&uri);
    let ws_base = peer_url
        .replacen("http://", "ws://", 1)
        .replacen("https://", "wss://", 1);
    let target = format!(
        "{}/api/v1/peer/modules/{}/ws/{}{query}",
        ws_base.trim_end_matches('/'),
        id,
        path.trim_start_matches('/')
    );
    let token = peer.token.clone();
    let Ok(destination) = state.destination_lease(&peer) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Ok(mut request) = target.as_str().into_client_request() else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    if !token.is_empty() {
        let Ok(value) = HeaderValue::from_str(&token) else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        request.headers_mut().insert("X-Orqella-Peer-Token", value);
    } else {
        request
            .headers_mut()
            .insert("X-Orqella", HeaderValue::from_static("1"));
    }
    // A token minted while the backend was unavailable must not start
    // working when a grant appears. Older peers ignore this precondition.
    request.headers_mut().insert(
        "X-Orqella-Backend-Grant",
        HeaderValue::from_str(&backend.unwrap_or_default().to_string()).expect("UUID header"),
    );
    websocket_upgrade(
        (ws, headers),
        request,
        state.peer_ws_connector(),
        grant,
        destination,
        None,
    )
    .await
}

pub(super) async fn peer_module_ws(
    State(state): State<Arc<AppState>>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    ws: WebSocketUpgrade,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    let Some(module) = state.modules.get(&id) else {
        return (StatusCode::NOT_FOUND, "module not found").into_response();
    };
    if !module.state.enabled || !module.grants("backend") || !state.sidecars.is_running(&id) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "module backend is not running or is not permitted",
        )
            .into_response();
    }
    let Ok(lease) = module.lease(&["backend"]) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if let Some(expected) = headers.get("x-orqella-backend-grant")
        && expected.to_str().ok().and_then(|s| s.parse().ok()) != module.grant_id("backend")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    sidecar_upgrade((ws, headers), state, id, path, uri, None, lease).await
}
