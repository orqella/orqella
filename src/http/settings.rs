use super::*;

#[derive(Deserialize)]
pub(super) struct AuditSetting {
    enabled: bool,
}

#[derive(Deserialize)]
pub(super) struct ThemeSetting {
    theme: String,
    theme_revision: Option<uuid::Uuid>,
}

#[derive(Deserialize)]
pub(super) struct ThemeAgentRequest {
    prompt: String,
    theme_revision: Option<uuid::Uuid>,
}

const THEME_CHANGED: &str = "The hub theme changed. Reload the picker and choose again.";

fn theme_revision_required() -> Response {
    (
        StatusCode::PRECONDITION_REQUIRED,
        Json(json!({"code": "review_required", "error": "Read the current theme before changing it."})),
    )
        .into_response()
}

fn select_theme(
    state: &AppState,
    theme: &str,
    expected: uuid::Uuid,
) -> anyhow::Result<Option<uuid::Uuid>> {
    let saved = state.update_config_if(
        |config| config.theme_revision == expected,
        |config| {
            config.theme = theme.to_owned();
            config.theme_revision = uuid::Uuid::new_v4();
        },
    )?;
    if saved.is_some() {
        state.audit("theme.set", json!({ "theme": theme }));
    }
    Ok(saved.map(|config| config.theme_revision))
}

pub(super) async fn complete_onboarding(State(state): State<Arc<AppState>>) -> Response {
    if let Err(error) = state.update_config(|config| {
        config.onboarding.completed = true;
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    state.audit("onboarding.complete", json!({}));
    Json(json!({ "ok": true })).into_response()
}

pub(super) async fn theme_status(State(state): State<Arc<AppState>>) -> Response {
    let config = state.config();
    let selected = theme::resolve(&state.paths.config_dir, &config.theme);
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "theme": selected.id,
            "theme_revision": config.theme_revision,
            "theme_stamp": selected.stamp(),
        })),
    )
        .into_response()
}

pub(super) async fn set_theme(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ThemeSetting>,
) -> Response {
    let Some(expected) = body.theme_revision else {
        return theme_revision_required();
    };
    let requested = body.theme.trim().to_string();
    let theme_id = if let Some(canonical) = theme::canonical(&requested) {
        canonical.to_string()
    } else if theme::custom_css(&state.paths.config_dir, &requested).is_some() {
        requested
    } else {
        return (StatusCode::BAD_REQUEST, "unknown theme").into_response();
    };
    match select_theme(&state, &theme_id, expected) {
        Ok(Some(revision)) => Json(
            json!({ "ok": true, "theme": theme_id, "theme_revision": revision,
                "theme_stamp": theme::resolve(&state.paths.config_dir, &theme_id).stamp() }),
        )
        .into_response(),
        Ok(None) => api_error(StatusCode::CONFLICT, "stale_revision", THEME_CHANGED),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the theme selection",
        )
            .into_response(),
    }
}

pub(super) async fn preview_theme(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let dir = &state.paths.config_dir;
    if !theme::catalog(dir).iter().any(|entry| entry.id == id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let preview = theme::resolve(dir, &id);
    if preview.id != id {
        return StatusCode::NOT_FOUND.into_response();
    }
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "id": id, "css": preview.css, "scheme": preview.scheme
        })),
    )
        .into_response()
}

// A distinct endpoint prevents an older daemon silently selecting a draft.
pub(super) async fn draft_theme(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ThemeAgentRequest>,
) -> Response {
    generate_theme(state, body, false)
}

pub(super) async fn start_theme_agent(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ThemeAgentRequest>,
) -> Response {
    generate_theme(state, body, true)
}

fn generate_theme(state: Arc<AppState>, body: ThemeAgentRequest, apply: bool) -> Response {
    let Some(revision) = body.theme_revision else {
        return theme_revision_required();
    };
    let prompt = body.prompt.trim().to_string();
    if prompt.is_empty() {
        return (StatusCode::BAD_REQUEST, "describe the theme you want").into_response();
    }
    if prompt.len() > 8_000 {
        return (StatusCode::BAD_REQUEST, "theme prompt is too long").into_response();
    }
    let config = state.config();
    if config.theme_revision != revision {
        return api_error(StatusCode::CONFLICT, "stale_revision", THEME_CHANGED);
    }
    let selected = theme::resolve(&state.paths.config_dir, &config.theme);
    let base_theme = selected.id;
    let fallback_name = theme::suggest_name(&prompt);
    let fallback_description = prompt.chars().take(200).collect::<String>();
    let theme_id = theme::new_custom_id(&fallback_name);
    let request = crate::agent::ThemeJobRequest {
        base_theme: base_theme.clone(),
        base_css: selected.css,
        base_scheme: selected.scheme,
        theme_id: theme_id.clone(),
        fallback_name: fallback_name.clone(),
        fallback_description,
        prompt: prompt.clone(),
    };
    let hub = Arc::clone(&state);
    match state.builder.start_theme(request, move |id| {
        use crate::agent::ThemeSelection;
        if !apply {
            return ThemeSelection::Saved;
        }
        match select_theme(&hub, id, revision) {
            Ok(Some(_)) => ThemeSelection::Applied,
            Ok(None) => ThemeSelection::Superseded,
            Err(error) => {
                tracing::warn!(%error, theme = id, "generated theme saved but not selected");
                ThemeSelection::SaveFailed
            }
        }
    }) {
        Ok(job) => {
            state.audit(
                "theme.agent",
                json!({ "job": job.id, "base": base_theme, "theme": theme_id.clone(), "apply": apply }),
            );
            Json(json!({
                "ok": true,
                "job": job,
                "theme_id": theme_id,
                "theme_name": fallback_name
            }))
            .into_response()
        }
        Err(error) => (StatusCode::BAD_REQUEST, format!("{error:#}")).into_response(),
    }
}

pub(super) async fn theme_agent_status(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match state.builder.get(&id) {
        Some(job) if job.kind == "theme" => Json(job).into_response(),
        _ => (StatusCode::NOT_FOUND, "theme job not found").into_response(),
    }
}

pub(super) async fn unchecked_agent() -> Response {
    (
        StatusCode::PRECONDITION_REQUIRED,
        "Refresh Build settings and use the checked agent settings endpoint.",
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AgentEdit {
    revision: String,
    changes: serde_json::Map<String, Value>,
}

const AGENT_CHANGED: &str = "Build settings changed. Refresh and review again.";
const REPLACE_CREDENTIALS: &str =
    "Replace or remove hidden arguments and environment values before switching agents.";

pub(super) async fn edit_agent(
    State(state): State<Arc<AppState>>,
    Json(edit): Json<AgentEdit>,
) -> Response {
    let current = state.config();
    if edit.revision != current.agent_revision() {
        return api_error(StatusCode::CONFLICT, "stale_revision", AGENT_CHANGED);
    }
    // Omitted fields, including individual viewer properties, are untouched.
    // Arrays and environment maps are replaced as units; {} clears the map.
    let mut merged = json!(current.agent.known_settings());
    for (key, value) in &edit.changes {
        if key == "viewer" {
            let Some(fields) = value.as_object() else {
                return (StatusCode::BAD_REQUEST, "expected viewer settings").into_response();
            };
            for (field, value) in fields {
                if merged["viewer"].get(field).is_none() {
                    return (StatusCode::BAD_REQUEST, "unknown viewer setting").into_response();
                }
                merged["viewer"][field] = value.clone();
            }
        } else if merged.get(key).is_some() {
            merged[key] = value.clone();
        } else {
            return (StatusCode::BAD_REQUEST, "unknown agent setting").into_response();
        }
    }
    let Ok(mut next) = serde_json::from_value::<AgentConfig>(merged) else {
        return (StatusCode::BAD_REQUEST, "invalid Build settings").into_response();
    };
    next.extra.clone_from(&current.agent.extra);
    next.viewer.extra.clone_from(&current.agent.viewer.extra);
    if next.timeout_secs > 86400 {
        return (
            StatusCode::BAD_REQUEST,
            "timeout must be 0 to 86400 seconds",
        )
            .into_response();
    }
    next.command = next.command.trim().to_string();
    let changed = next.command != current.agent.command
        || next.effective_preset() != current.agent.effective_preset();
    if changed
        && ((current.agent_has_protected_args() && !edit.changes.contains_key("args"))
            || (!current.agent.env.is_empty() && !edit.changes.contains_key("env")))
    {
        return (StatusCode::BAD_REQUEST, REPLACE_CREDENTIALS).into_response();
    }
    if !changed {
        // Never substitute by position in an edited argv: a moved token
        // might otherwise become a visible argument to an unrelated flag.
        if next.args == current.redacted_agent_args() {
            next.args.clone_from(&current.agent.args);
        }
        for (key, value) in &mut next.env {
            if value == "[redacted]"
                && let Some(saved) = current.agent.env.get(key)
            {
                value.clone_from(saved);
            }
        }
    }
    save_agent(&state, next, &edit.revision)
}

fn save_agent(state: &AppState, mut body: AgentConfig, revision: &str) -> Response {
    if body
        .args
        .iter()
        .chain(body.env.values())
        .any(|value| value.contains("[redacted]"))
    {
        return (StatusCode::BAD_REQUEST, "Replace or remove [redacted] values. Leave the entire argument list unchanged to preserve hidden arguments for the same program.").into_response();
    }
    let preset = body.effective_preset();
    if !matches!(
        preset.as_str(),
        "opencode" | "codex" | "claude" | "gemini" | "custom"
    ) {
        return (StatusCode::BAD_REQUEST, "unknown agent preset").into_response();
    }
    body.preset = preset.clone();
    body.command = body.command.trim().to_string();
    if body.command.is_empty() || body.command.contains('\0') {
        return (StatusCode::BAD_REQUEST, "agent command is required").into_response();
    }
    if body.args.len() > 64
        || body
            .args
            .iter()
            .any(|arg| arg.len() > 4096 || arg.contains('\0'))
    {
        return (StatusCode::BAD_REQUEST, "agent args are too large").into_response();
    }
    if body.env.len() > 64
        || body.env.iter().any(|(key, value)| {
            key.is_empty()
                || key.contains(['=', '\0'])
                || value.contains('\0')
                || value.len() > 8192
        })
    {
        return (StatusCode::BAD_REQUEST, "invalid agent environment").into_response();
    }
    body.viewer.kind = body.viewer.kind.trim().to_ascii_lowercase();
    body.viewer.module = body.viewer.module.trim().to_string();
    body.viewer.mount = body.viewer.mount.trim().to_string();
    body.viewer.path = body.viewer.path.trim().to_string();
    body.viewer.url = body.viewer.url.trim().to_string();
    body.viewer.title = body.viewer.title.trim().to_string();
    if !matches!(
        body.viewer.kind.as_str(),
        "" | "module" | "app" | "url" | "none"
    ) {
        return (StatusCode::BAD_REQUEST, "unknown conversation viewer kind").into_response();
    }
    if body.viewer.kind == "module" && body.viewer.module.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            "conversation viewer module is required",
        )
            .into_response();
    }
    if body.viewer.kind == "app" && body.viewer.mount.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            "conversation viewer mount is required",
        )
            .into_response();
    }
    if let Some(viewer) = body.resolved_viewer() {
        if viewer.kind == "url" && !valid_viewer_url(&viewer.url) {
            return (
                StatusCode::BAD_REQUEST,
                "Use an HTTP(S) viewer URL with a fixed host and no credentials.",
            )
                .into_response();
        }
        if viewer.kind == "module" && util::validate_module_id(&viewer.module).is_err() {
            return (StatusCode::BAD_REQUEST, "invalid viewer module ID").into_response();
        }
        if viewer.kind != "url" && launches::checked_path(Some(&viewer.path)).is_err() {
            return (StatusCode::BAD_REQUEST, "Use a root-relative viewer path.").into_response();
        }
    } else if body.viewer.kind == "url" {
        return (
            StatusCode::BAD_REQUEST,
            "conversation viewer URL is required",
        )
            .into_response();
    }

    let config = match state.update_config_if(
        |config| config.agent_revision() == revision,
        |config| {
            config.agent = body.clone();
        },
    ) {
        Ok(Some(saved)) => saved,
        Ok(None) => return api_error(StatusCode::CONFLICT, "stale_revision", AGENT_CHANGED),
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not save Build settings",
            )
                .into_response();
        }
    };
    state.audit(
        "agent.set",
        json!({ "preset": preset, "command": body.command }),
    );
    Json(json!({
        "ok": true,
        "agent": config.config_summary()["agent"],
        "agent_available": crate::setup::find_binary(&config.agent.command).is_some(),
    }))
    .into_response()
}

pub(super) async fn set_audit(
    State(state): State<Arc<AppState>>,
    Json(body): Json<AuditSetting>,
) -> Response {
    if let Err(error) = state.update_config(|config| {
        config.audit.enabled = body.enabled;
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    if body.enabled {
        state.audit("audit.enable", json!({}));
    }
    Json(json!({ "ok": true, "enabled": body.enabled })).into_response()
}
