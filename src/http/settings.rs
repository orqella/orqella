use super::*;

#[derive(Deserialize)]
pub(super) struct AuditSetting {
    enabled: bool,
}

#[derive(Deserialize)]
pub(super) struct ThemeSetting {
    theme: String,
}

#[derive(Deserialize)]
pub(super) struct ThemeAgentRequest {
    prompt: String,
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

pub(super) async fn set_theme(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ThemeSetting>,
) -> Response {
    let requested = body.theme.trim().to_string();
    let theme_id = if let Some(canonical) = theme::canonical(&requested) {
        canonical.to_string()
    } else if theme::custom_css(&state.paths.config_dir, &requested).is_some() {
        requested
    } else {
        return (StatusCode::BAD_REQUEST, "unknown theme").into_response();
    };
    if let Err(error) = state.update_config(|config| {
        config.theme = theme_id.clone();
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    state.audit("theme.set", json!({ "theme": theme_id }));
    Json(json!({ "ok": true, "theme": theme_id })).into_response()
}

pub(super) async fn start_theme_agent(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ThemeAgentRequest>,
) -> Response {
    let prompt = body.prompt.trim().to_string();
    if prompt.is_empty() {
        return (StatusCode::BAD_REQUEST, "describe the theme you want").into_response();
    }
    if prompt.len() > 8_000 {
        return (StatusCode::BAD_REQUEST, "theme prompt is too long").into_response();
    }
    let config = state.config();
    let base_theme = config.theme.clone();
    let base_css = theme::custom_css(&state.paths.config_dir, &base_theme)
        .or_else(|| {
            let selected = theme::normalize(&base_theme);
            let path = theme::asset_path(selected);
            crate::shells::read_asset(&state.paths, &config, &path)
                .or_else(|| crate::shells::read_asset(&state.paths, &config, "theme.css"))
                .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
        })
        .unwrap_or_default();
    if base_css.is_empty() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "base theme is missing").into_response();
    }
    let fallback_name = theme::suggest_name(&prompt);
    let fallback_description = prompt.chars().take(200).collect::<String>();
    let theme_id = theme::new_custom_id(&fallback_name);
    let request = crate::agent::ThemeJobRequest {
        base_theme: base_theme.clone(),
        base_css,
        base_scheme: theme::selected_color_scheme(&state.paths.config_dir, &base_theme),
        theme_id: theme_id.clone(),
        fallback_name: fallback_name.clone(),
        fallback_description,
        prompt: prompt.clone(),
    };
    match state.builder.clone().start_theme(request) {
        Ok(job) => {
            state.audit(
                "theme.agent",
                json!({ "job": job.id, "base": base_theme, "theme": theme_id.clone(), "prompt": prompt }),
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

pub(super) async fn set_agent(
    State(state): State<Arc<AppState>>,
    Json(mut body): Json<AgentConfig>,
) -> Response {
    let preset = body.effective_preset();
    if !matches!(
        preset.as_str(),
        "opencode" | "codex" | "claude" | "gemini" | "custom"
    ) {
        return (StatusCode::BAD_REQUEST, "unknown agent preset").into_response();
    }
    body.preset = preset.clone();
    body.command = body.command.trim().to_string();
    if body.command.is_empty() {
        return (StatusCode::BAD_REQUEST, "agent command is required").into_response();
    }
    if body.args.len() > 64 || body.args.iter().any(|arg| arg.len() > 4096) {
        return (StatusCode::BAD_REQUEST, "agent args are too large").into_response();
    }
    if body.env.len() > 64
        || body
            .env
            .iter()
            .any(|(key, value)| key.is_empty() || key.contains('=') || value.len() > 8192)
    {
        return (StatusCode::BAD_REQUEST, "invalid agent environment").into_response();
    }
    // The API returns literal environment values as `[redacted]`. Preserve the
    // existing value when the settings form saves that unchanged marker.
    let previous_env = state.config().agent.env.clone();
    for (key, value) in &mut body.env {
        if value == "[redacted]"
            && let Some(previous) = previous_env.get(key)
        {
            *value = previous.clone();
        }
    }
    if body.timeout_secs > 86_400 {
        body.timeout_secs = 86_400;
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
    if body.viewer.kind == "url"
        && !(body.viewer.url.starts_with("http://") || body.viewer.url.starts_with("https://"))
    {
        return (
            StatusCode::BAD_REQUEST,
            "conversation viewer URL must start with http:// or https://",
        )
            .into_response();
    }

    if let Err(error) = state.update_config(|config| {
        config.agent = body.clone();
    }) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
    }
    state.builder.set_agent(body.clone());
    state.audit(
        "agent.set",
        json!({ "preset": preset, "command": body.command }),
    );
    let config = state.config();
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
