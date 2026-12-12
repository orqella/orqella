use super::*;

const SHELL_CSP_FALLBACK: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self' ws: wss:; frame-src 'self' http://*.orqella.localhost:* http://127.0.0.1:* http://localhost:*; base-uri 'none'; form-action 'self'; frame-ancestors 'self'";

/// The shell may be reached through the desktop gateway or a mobile tunnel on
/// a different loopback port. Its app iframes use isolated 127.0.0.x origins
/// on that same port, or a unique `localhost` port on iOS, so the CSP has to
/// allow both forms.
fn shell_csp(port: u16) -> String {
    let mut frame_src = String::from(
        "'self' http://*.orqella.localhost:* http://*.modules.orqella.localhost:* \
         http://127.0.0.1:* http://localhost:*",
    );
    for last in 2..=127u8 {
        frame_src.push_str(&format!(" http://127.0.0.{last}:{port}"));
    }
    format!(
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self' ws: wss:; frame-src {frame_src}; base-uri 'none'; form-action 'self'; frame-ancestors 'self'"
    )
}

fn request_port(headers: &HeaderMap, fallback: u16) -> u16 {
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|host| {
            let host = host.trim();
            if let Some(rest) = host.strip_prefix('[') {
                rest.split_once("]:")
                    .and_then(|(_, port)| port.parse().ok())
            } else {
                host.rsplit_once(':')
                    .and_then(|(_, port)| port.parse().ok())
            }
        })
        .unwrap_or(fallback)
}

pub(super) async fn shell(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !state.config().server.dashboard {
        return Json(json!({
            "name": "Orqella",
            "mode": "node-only",
            "message": "Dashboard serving is disabled on this machine.",
            "api": "/api/v1/info",
        }))
        .into_response();
    }
    let Some(index) = crate::shells::read_index(&state.paths, &state.config()) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "shell missing").into_response();
    };
    let mut response = Html(index).into_response();
    // A direct browser visit must remain usable without a local CLI. Mint a
    // read-only session on document navigation; privileged actions still
    // require the bootstrap capability or the Tailscale Serve exchange.
    if super::api_auth_level(&state, &headers) == super::AuthLevel::None {
        let session = state.issue_session(false);
        let secure = request_is_https(&headers);
        let cookie = format!(
            "orqella_session={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400{}",
            if secure { "; Secure" } else { "" }
        );
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().insert(header::SET_COOKIE, value);
        }
    }
    let shell_port = request_port(&headers, state.config().server.port);
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&shell_csp(shell_port))
            .unwrap_or_else(|_| HeaderValue::from_static(SHELL_CSP_FALLBACK)),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

/// Exchange the local bootstrap capability for a privileged browser session.
/// The capability is delivered in the URL fragment by `orqella open` and is
/// never accepted from a plain document navigation.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_csp_allows_mobile_app_origins_on_the_tunnel_port() {
        let csp = shell_csp(19477);
        assert!(csp.contains("http://127.0.0.2:19477"));
        assert!(csp.contains("http://127.0.0.127:19477"));
        assert!(!csp.contains("http://127.0.0.128:19477"));
        assert!(csp.contains("http://127.0.0.1:*"));
        assert!(csp.contains("http://localhost:*"));
        assert!(csp.contains("http://*.modules.orqella.localhost:*"));
        assert!(csp.len() < 8 * 1024, "CSP is too large: {}", csp.len());
    }

    #[test]
    fn module_origin_csp_adds_declared_frame_origins() {
        let csp = module_origin_csp(" https://www.youtube-nocookie.com https://player.twitch.tv");
        assert!(csp.contains(
            "frame-src 'self' https://www.youtube-nocookie.com https://player.twitch.tv;"
        ));
        assert_eq!(module_origin_csp(""), MODULE_ORIGIN_CSP);
    }

    #[test]
    fn request_port_handles_ipv4_and_ipv6_hosts() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:19477"));
        assert_eq!(request_port(&headers, 9477), 19477);
        headers.insert(header::HOST, HeaderValue::from_static("[::1]:19478"));
        assert_eq!(request_port(&headers, 9477), 19478);
        headers.insert(header::HOST, HeaderValue::from_static("orqella.localhost"));
        assert_eq!(request_port(&headers, 9477), 9477);
    }
}

pub(super) async fn bootstrap(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let supplied = headers
        .get("x-orqella-bootstrap")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if supplied.is_empty()
        || !constant_time_eq(supplied.as_bytes(), state.bootstrap_token.as_bytes())
    {
        return (
            StatusCode::UNAUTHORIZED,
            "invalid local bootstrap capability",
        )
            .into_response();
    }
    let session = state.issue_session(true);
    let secure = request_is_https(&headers);
    let cookie = format!(
        "orqella_session={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400{}",
        if secure { "; Secure" } else { "" }
    );
    let mut response = Json(json!({ "ok": true, "privileged": true })).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[derive(Deserialize)]
pub(super) struct NativeSessionRequest {
    code: String,
}

/// Exchange a one-time native-client code for a privileged local shell
/// session. The code is minted by `/api/v1/pairing/native/start`, which
/// requires a paired desktop token; browsers never have that token.
pub(super) async fn native_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<NativeSessionRequest>,
) -> Response {
    if headers
        .get("x-orqella")
        .and_then(|value| value.to_str().ok())
        != Some("1")
    {
        return (StatusCode::FORBIDDEN, "missing X-Orqella header").into_response();
    }
    let code = body.code.trim();
    if code.is_empty() {
        return (StatusCode::BAD_REQUEST, "an activation code is required").into_response();
    }
    let Some(machine_id) = state.pairing.claim_native(code) else {
        return (
            StatusCode::UNAUTHORIZED,
            "native activation code is invalid or expired",
        )
            .into_response();
    };
    let session = state.issue_session(true);
    let secure = request_is_https(&headers);
    let cookie = format!(
        "orqella_session={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400{}",
        if secure { "; Secure" } else { "" }
    );
    let mut response = Json(json!({ "ok": true, "machine_id": machine_id })).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    state.audit("session.native_unlock", json!({ "machine_id": machine_id }));
    response
}

/// Exchange a Tailscale Serve identity for a privileged Orqella session.
///
/// This is deliberately stricter than reading the Serve identity headers
/// directly: the forwarded source address must resolve through `tailscale
/// whois` to the same login, the node must be authorized, and the local
/// `[tailnet] browser_control` policy must allow that identity.
pub(super) async fn tailnet_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if headers
        .get("x-orqella")
        .and_then(|value| value.to_str().ok())
        != Some("1")
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "missing_csrf_header",
                "error": "missing X-Orqella header",
            })),
        )
            .into_response();
    }
    if super::api_auth_level(&state, &headers) == super::AuthLevel::None {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "code": "no_session",
                "error": "a local Orqella session is required",
            })),
        )
            .into_response();
    }
    let config = state.config();
    if !config.tailnet.enabled {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "tailnet_disabled",
                "error": "Direct over Tailscale is not enabled on this hub",
                "hint": "enable Direct over Tailscale in Settings → General, then reload",
            })),
        )
            .into_response();
    }
    let host = host_name(&headers).unwrap_or("");
    if host.is_empty() || !state.tailnet_host_allowed(host) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "not_serve_host",
                "error": "this request did not come through the hub's tailnet Serve host",
                "hint": "open the hub through its Tailscale Serve URL",
            })),
        )
            .into_response();
    }
    if !config.tailnet.browser_control {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "browser_control_disabled",
                "error": "privileged Tailscale browser sessions are disabled",
                "hint": "set [tailnet] browser_control = true on the hub and restart Orqella; the hub owner's Tailscale login is allowed automatically",
            })),
        )
            .into_response();
    }
    let login = headers
        .get("tailscale-user-login")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    if login.is_empty() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "missing_serve_identity",
                "error": "this request did not come through Tailscale Serve",
                "hint": "open the hub through its Tailscale Serve URL",
            })),
        )
            .into_response();
    }
    // Tailscale Serve appends the immediate peer to X-Forwarded-For. Use the
    // last entry so a client-supplied value earlier in the chain cannot choose
    // which address is checked by `tailscale whois`.
    let Some(source_ip) = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next_back())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "missing_source_address",
                "error": "Tailscale did not forward a source address",
                "hint": "open the hub through Tailscale Serve, not a loopback alias",
            })),
        )
            .into_response();
    };
    if source_ip.parse::<std::net::IpAddr>().is_err() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "code": "invalid_source_address",
                "error": "invalid forwarded address",
            })),
        )
            .into_response();
    }
    let identity = match crate::tailnet::whois(source_ip).await {
        Ok(identity) => identity,
        Err(error) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "code": "identity_unverified",
                    "error": "could not verify the tailnet identity",
                    "detail": format!("{error:#}"),
                })),
            )
                .into_response();
        }
    };
    if !identity.machine_authorized {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "device_unauthorized",
                "error": "this tailnet device is not authorized",
            })),
        )
            .into_response();
    }
    if identity.login_name.trim().is_empty()
        || !identity.login_name.eq_ignore_ascii_case(login.trim())
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "identity_mismatch",
                "error": "the forwarded identity did not match the tailnet node",
            })),
        )
            .into_response();
    }
    let owner_login = state.tailnet_status().login_name;
    if !crate::tailnet::browser_identity_allowed(
        &config.tailnet,
        &identity.login_name,
        &owner_login,
    ) {
        let hint = if owner_login.is_empty() {
            "add this Tailscale login to [tailnet] browser_users on the hub"
        } else {
            "ask the hub owner to add this Tailscale login to [tailnet] browser_users"
        };
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "identity_not_allowed",
                "error": "this Tailscale user is not allowed to control this hub",
                "login": identity.login_name,
                "owner_login": owner_login,
                "hint": hint,
            })),
        )
            .into_response();
    }
    let session = state.issue_session(true);
    let secure = request_is_https(&headers);
    let cookie = format!(
        "orqella_session={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400{}",
        if secure { "; Secure" } else { "" }
    );
    state.audit(
        "session.tailnet_unlock",
        json!({
            "login": identity.login_name,
            "node_id": identity.node_id,
            "source_ip": source_ip,
        }),
    );
    let mut response = Json(json!({
        "ok": true,
        "privileged": true,
        "login": identity.login_name,
        "display_name": identity.display_name,
        "node_id": identity.node_id,
        "source_ip": source_ip,
    }))
    .into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

pub(super) async fn session_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let level = super::api_auth_level(&state, &headers);
    Json(json!({
        "authenticated": level != super::AuthLevel::None,
        "privileged": level == super::AuthLevel::Privileged,
    }))
    .into_response()
}

pub(super) async fn theme_css(State(state): State<Arc<AppState>>) -> Response {
    let config = state.config();
    let mut css = theme::custom_css(&state.paths.config_dir, &config.theme)
        .or_else(|| {
            let selected = theme::normalize(&config.theme);
            let path = theme::asset_path(selected);
            crate::shells::read_asset(&state.paths, &config, &path)
                .or_else(|| crate::shells::read_asset(&state.paths, &config, "theme.css"))
                .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
        })
        .unwrap_or_default();
    let custom = state.paths.config_dir.join("theme.css");
    if let Ok(extra) = std::fs::read_to_string(custom) {
        css.push_str("\n/* user theme */\n");
        css.push_str(&extra);
    }
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        css,
    )
        .into_response()
}

pub(super) async fn asset(
    State(state): State<Arc<AppState>>,
    Path(path): Path<String>,
) -> Response {
    let Some(bytes) = crate::shells::read_asset(&state.paths, &state.config(), &path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    (
        [
            (header::CONTENT_TYPE, mime.as_ref()),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        bytes,
    )
        .into_response()
}

pub(super) async fn favicon() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

pub(super) async fn sdk() -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/javascript"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        include_str!("../assets/sdk.js"),
    )
        .into_response()
}

/// The module bootstrap is served on every per-module origin. It is deliberately
/// generic and carries no module content or credentials, but its CSP can carry
/// the module's declared embed origins so the document it installs may frame
/// allowed providers.
const MODULE_ORIGIN_CSP: &str = "default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self' blob: data:; connect-src 'self'; worker-src 'self' blob:; frame-src 'self'; base-uri 'self'; form-action 'self'; frame-ancestors 'self' http://orqella.localhost:* http://*.orqella.localhost:* http://127.0.0.1:* http://localhost:*";

fn module_origin_csp(frame_sources: &str) -> String {
    MODULE_ORIGIN_CSP.replacen(
        "frame-src 'self'",
        &format!("frame-src 'self'{frame_sources}"),
        1,
    )
}

fn module_origin_asset(
    body: &'static str,
    content_type: &'static str,
    frame_sources: &str,
) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&module_origin_csp(frame_sources))
            .unwrap_or_else(|_| HeaderValue::from_static(MODULE_ORIGIN_CSP)),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    (headers, body).into_response()
}

pub(super) async fn module_bootstrap(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let frame_sources = host_name(&headers)
        .and_then(|host| host.split('.').next())
        .and_then(|label| state.modules.for_browser_origin_label(label))
        .map(|module| module.manifest.ui.frame_sources())
        .unwrap_or_default();
    module_origin_asset(
        include_str!("../../web-client/module-bootstrap.html"),
        "text/html; charset=utf-8",
        &frame_sources,
    )
}

pub(super) async fn module_bootstrap_js() -> Response {
    module_origin_asset(
        include_str!("../../web-client/module-bootstrap.js"),
        "application/javascript; charset=utf-8",
        "",
    )
}

pub(super) async fn module_sw() -> Response {
    module_origin_asset(
        include_str!("../../web-client/module-sw.js"),
        "application/javascript; charset=utf-8",
        "",
    )
}

pub(super) async fn module_bridge() -> Response {
    module_origin_asset(
        include_str!("../../web-client/module-bridge.js"),
        "application/javascript; charset=utf-8",
        "",
    )
}

pub(super) async fn health(State(state): State<Arc<AppState>>) -> Response {
    let shell = crate::shells::resolve(&state.paths, &state.config());
    Json(json!({
        "ok": true,
        "name": "Orqella",
        "version": env!("CARGO_PKG_VERSION"),
        "commit": option_env!("ORQELLA_BUILD_COMMIT").unwrap_or("unknown"),
        "uptime_secs": state.started.elapsed().as_secs(),
        "dashboard": state.config().server.dashboard,
        "api_version": crate::shells::API_VERSION,
        "shell_version": shell.version,
        "shell_source": shell.source,
    }))
    .into_response()
}

pub(super) async fn info(State(state): State<Arc<AppState>>) -> Response {
    let config = state.config();
    let shell = crate::shells::resolve(&state.paths, &config);
    Json(json!({
        "name": "Orqella",
        "version": env!("CARGO_PKG_VERSION"),
        "commit": option_env!("ORQELLA_BUILD_COMMIT").unwrap_or("unknown"),
        "api_version": crate::shells::API_VERSION,
        "api": {
            "current": crate::shells::API_VERSION,
            "min": crate::shells::API_FLOOR,
        },
        "shell": shell.to_json(),
        "sdk_protocol": crate::shells::SDK_PROTOCOL,
        "broker_protocol": crate::shells::BROKER_PROTOCOL,
        "dashboard_document": {
            "current": crate::shells::DASHBOARD_DOCUMENT_VERSION,
            "min": crate::shells::DASHBOARD_DOCUMENT_VERSION,
        },
        "config_version": config.config_version,
        "node": {
            "id": "local",
            "name": local_name(),
            "dashboard": config.server.dashboard,
            "origin": config.origin(),
        },
        "capabilities": [
            "system",
            "modules",
            "proxy",
            "peers",
            "agent",
            "hooks",
            "shell.bundles",
            "shell.remote",
        ],
        "onboarding": config.onboarding,
        "themes": theme::catalog(&state.paths.config_dir),
        "theme_path": state.paths.config_dir.join("theme.css").display().to_string(),
        "config": config.config_summary(),
    }))
    .into_response()
}

pub(super) async fn system(State(state): State<Arc<AppState>>) -> Response {
    let _ = state;
    match metrics::snapshot_async().await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("metrics unavailable: {error}"),
        )
            .into_response(),
    }
}

pub(super) async fn config_view(State(state): State<Arc<AppState>>) -> Response {
    Json(state.config().config_summary()).into_response()
}
