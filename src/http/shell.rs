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

pub(super) async fn shell(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if !state.config().server.dashboard {
        return Json(json!({
            "name": "Orqella",
            "mode": "node-only",
            "code": "dashboard_disabled",
            "message": "Dashboard serving is disabled on this machine.",
            "api": "/api/v1/info",
        }))
        .into_response();
    }
    if browser_entry::prefer_local(&state, &headers, &uri) {
        return browser_entry::page();
    }
    let Ok(registry) = crate::shells::store::Registry::read(&state.paths) else {
        return shell_control::controller(true);
    };
    // A page shortcut must not silently fall through to another product
    // or a live development directory.
    if uri.query().is_some_and(|q| {
        url::form_urlencoded::parse(q.as_bytes())
            .any(|(key, _)| matches!(key.as_ref(), "focus" | "focusNode" | "focusHub"))
    }) {
        return shell_control::controller(false);
    }
    if let Some(index) = crate::shells::development_index(&state.paths, &state.config(), &registry)
    {
        if headers
            .get("x-orqella-shell-client")
            .is_some_and(|h| h == "connect-shared-origin")
        {
            return shell_control::controller(true);
        }
        return document(&state, &headers, index);
    }
    if !registry.revision.is_nil() || !registry.products.is_empty() {
        return shell_control::controller(false);
    }
    let Some(index) = crate::shells::embedded_index(&state.paths) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "shell missing").into_response();
    };
    document(&state, &headers, index)
}

pub(super) fn document(
    state: &AppState,
    headers: &HeaderMap,
    page: crate::shells::ShellPage,
) -> Response {
    let mut index = page.html;
    // Install the independent recovery shortcut before arbitrary shell code.
    let offset = if index
        .trim_start()
        .get(..9)
        .is_some_and(|s| s.eq_ignore_ascii_case("<!doctype"))
    {
        index.find('>').map_or(0, |i| i + 1)
    } else {
        0
    };
    // Restrict identifiers to registry hashes and SemVer. The descriptor
    // includes publisher-controlled display text: escape as an HTML attribute.
    if !page.installation.bytes().all(|b| b.is_ascii_alphanumeric())
        || !page
            .version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
    {
        return shell_control::controller(true);
    }
    let marker = match page.generation {
        Some(id) => format!(" data-generation='{id}'"),
        None if page.source == crate::shells::ShellSource::Directory => " data-development".into(),
        None => String::new(),
    };
    let serve = if serve_host(state, headers) {
        " data-serve"
    } else {
        ""
    };
    let descriptor = page
        .descriptor
        .to_string()
        .replace('&', "&amp;")
        .replace('\'', "&#39;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    index.insert_str(
        offset,
        &format!(r#"<script src='/__orqella/shortcut.js'{marker}{serve} data-installation='{}' data-version='{}' data-descriptor='{descriptor}'></script>"#, page.installation, page.version),
    );
    let mut response = Html(index).into_response();
    let shell_port = request_port(headers, state.config().server.port);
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

    #[tokio::test]
    async fn selected_theme_is_served_without_a_session() {
        let home = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths::from_root(home.path()).unwrap();
        let config = crate::config::Config {
            theme: "foundry".into(),
            ..Default::default()
        };
        let state = crate::state::AppState::new(paths, config).await.unwrap();
        let css = theme_css_for(&state, false);
        assert!(
            css.contains("Foundry"),
            "expected the selected theme, got {}",
            &css[..css.len().min(80)]
        );
    }
}

/// Exchange the URL fragment from `orqella open`. A plain document navigation
/// only delivers the static shell and never grants access.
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
    session_response(
        state.issue_session(None),
        &headers,
        json!({ "ok": true, "privileged": true }),
    )
}

pub(super) fn session_response(session: String, headers: &HeaderMap, body: Value) -> Response {
    let secure = request_is_https(headers);
    let cookie = format!(
        "orqella_session={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400{}",
        if secure { "; Secure" } else { "" }
    );
    let mut response = Json(body).into_response();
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
    // Serialize consumption and session issuance with Direct withdrawal.
    let _direct = if state.pairing.native_uses_tailnet(code) {
        Some(state.tailnet_lock.lock().await)
    } else {
        None
    };
    let Some(lease) = state.pairing.claim_native(code) else {
        return (
            StatusCode::UNAUTHORIZED,
            "native activation code is invalid or expired",
        )
            .into_response();
    };
    if !pairing::pairing_source_matches(&state, &headers, &lease).await {
        return (
            StatusCode::FORBIDDEN,
            "Could not verify the paired Tailscale device. Reconnect.",
        )
            .into_response();
    }
    // Desktop translates the daemon page's explicit confirmation into a
    // native exchange. Never convert a withdrawn pairing to browser access.
    if serve_host(&state, &headers) || headers.contains_key("x-orqella-reconnect") {
        state.refresh_shell_sessions();
        let challenge = headers
            .get("x-orqella-reconnect")
            .and_then(|v| v.to_str().ok());
        if !state.confirm_reconnect(
            cookie_value(&headers, "orqella_session"),
            challenge,
            Some(lease.id),
        ) {
            return reconnect_required();
        }
    }
    let machine_id = lease.machine_id.clone();
    state.audit("session.native_unlock", json!({ "machine_id": machine_id }));
    session_response(
        state.issue_session(Some(lease)),
        &headers,
        json!({ "ok": true, "machine_id": machine_id, "privileged": true }),
    )
}

fn serve_host(state: &AppState, headers: &HeaderMap) -> bool {
    host_name(headers).is_some_and(|host| !host.is_empty() && state.tailnet_host_allowed(host))
}

pub(super) fn reconnect_challenge(state: &AppState, headers: &HeaderMap) -> Option<uuid::Uuid> {
    let cookie = cookie_value(headers, "orqella_session")?;
    if !serve_host(state, headers) {
        return None;
    }
    state.reconnect_challenge(cookie)
}

fn reconnect_required() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "code": "reconnect_required",
            "error": "Close affected tabs, then reopen the dashboard and choose Reconnect.",
        })),
    )
        .into_response()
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
    serve_request(state, headers, ServeRequest::Login).await
}

enum ServeRequest {
    Login,
    #[cfg(feature = "private-route")]
    Binding(crate::private_route::Challenge),
}

#[cfg(feature = "private-route")]
pub(super) async fn private_binding(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(challenge): Json<crate::private_route::Challenge>,
) -> Response {
    if ["cookie", "x-orqella-reconnect", "x-orqella-local-entry"]
        .iter()
        .any(|h| headers.contains_key(*h))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    serve_request(state, headers, ServeRequest::Binding(challenge)).await
}

async fn serve_request(
    state: Arc<AppState>,
    headers: HeaderMap,
    purpose: ServeRequest,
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
    if !serve_host(&state, &headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "not_serve_host",
                "error": "this request did not come through the hub's tailnet Serve host",
                "hint": "run `orqella open` on this machine for local access",
            })),
        )
            .into_response();
    }
    let cookie = cookie_value(&headers, "orqella_session");
    let challenge = headers
        .get("x-orqella-reconnect")
        .and_then(|value| value.to_str().ok());
    let expected = reconnect_challenge(&state, &headers).map(|id| id.to_string());
    if challenge != expected.as_deref() {
        return reconnect_required();
    }
    let config = state.config();
    if !config.tailnet.enabled {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "tailnet_disabled",
                "error": "Direct over Tailscale is not enabled on this hub",
            })),
        )
            .into_response();
    }
    if !config.tailnet.browser_control {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "browser_control_disabled",
                "error": "Tailscale browser access is disabled on this hub",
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
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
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
        Err(_) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "code": "identity_unverified",
                    "error": "could not verify the tailnet identity",
                })),
            )
                .into_response();
        }
    };
    if identity.node_id.trim().is_empty() || !identity.machine_authorized {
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
    // Re-read policy after whois: Direct may have been disabled while it ran.
    if !serve_host(&state, &headers)
        || !crate::tailnet::browser_identity_allowed(&state.config().tailnet, &identity.login_name)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "code": "identity_not_allowed",
                "error": "this Tailscale user is not allowed to control this hub",
                "hint": "ask the hub owner to check [tailnet] browser_users",
            })),
        )
            .into_response();
    }
    // A route check uses the full current Serve policy and fresh whois
    // above, but must never allocate a dashboard session or consume one.
    match purpose {
        ServeRequest::Login => {}
        #[cfg(feature = "private-route")]
        ServeRequest::Binding(proof) => {
            return crate::private_route::binding(&state, &headers, &identity.login_name, &proof);
        }
    }
    state.refresh_shell_sessions();
    if !state.confirm_serve(cookie, challenge) {
        return reconnect_required();
    }
    if headers.contains_key("x-orqella-local-entry") {
        return browser_entry::issue(&state, &headers, &identity);
    }
    state.audit(
        "session.tailnet_unlock",
        json!({
            "login": identity.login_name,
            "node_id": identity.node_id,
            "source_ip": source_ip,
        }),
    );
    session_response(
        state.issue_serve_session(&identity.login_name),
        &headers,
        json!({
            "ok": true,
            "privileged": true,
            "login": identity.login_name,
            "display_name": identity.display_name,
            "node_id": identity.node_id,
            "source_ip": source_ip,
        }),
    )
}

// A comparison value only. Never accept it in place of a cookie, or expose
// the internal lease identifier used to bind other grants.
pub(super) fn session_revision(state: &AppState, lease: &AccessLease) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(
        Sha256::new()
            .chain_update(b"orqella.dashboard.session.v1\0")
            .chain_update(lease.id().as_bytes())
            .chain_update(state.config().machine_id.as_bytes())
            .finalize(),
    )
}

pub(super) async fn session_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let (auth, _, lease) = request_auth(&state, &headers);
    let authorized = auth == AuthLevel::Privileged;
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "authenticated": authorized,
            "privileged": authorized,
            "dashboard": state.config().server.dashboard,
            "session_revision": lease.as_ref().map(|lease| session_revision(&state, lease)),
            "tailnet": serve_host(&state, &headers),
            "reconnect_required": reconnect_challenge(&state, &headers).is_some(),
        })),
    )
        .into_response()
}

pub(super) async fn theme_css(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let private = api_auth_level(&state, &headers) == AuthLevel::Privileged;
    theme_response(&state, private)
}

fn theme_css_for(state: &AppState, private: bool) -> String {
    let mut css = theme::resolve(&state.paths.config_dir, &state.config().theme).css;
    // The user override is private to the authenticated shell. Sandboxed module
    // frames still receive the selected theme, but not the personal override.
    if private {
        let custom = state.paths.config_dir.join("theme.css");
        if let Ok(extra) = std::fs::read_to_string(custom) {
            css.push_str("\n/* user theme */\n");
            css.push_str(&extra);
        }
    }
    css
}

fn theme_response(state: &AppState, private: bool) -> Response {
    let css = theme_css_for(state, private);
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
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if uri
        .path()
        .as_bytes()
        .windows(3)
        .any(|part| part.eq_ignore_ascii_case(b"%2f"))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // Dedicated workers are ordinary assets. A persistent service worker
    // must not intercept later launches, including recovery or other shells.
    if headers.contains_key("service-worker")
        || headers
            .get("sec-fetch-dest")
            .is_some_and(|value| value == "serviceworker")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    // A broker may fetch on behalf of a module using its own privileged
    // transport. This URL must be public even when a session is present.
    if path == "themes/current.css" {
        return theme_response(&state, false);
    }
    let (bytes, cache) = if path.starts_with("_shell/") {
        let Some(bytes) = crate::shells::pinned_asset(&state.paths, &path) else {
            return (
                StatusCode::NOT_FOUND,
                [
                    (header::CACHE_CONTROL, "no-store"),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                "Dashboard snapshot unavailable. Reload the dashboard.",
            )
                .into_response();
        };
        (bytes, "private, max-age=31536000, immutable")
    } else {
        let Some(bytes) = crate::shells::read_asset(&state.paths, &state.config(), &path) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        (bytes.into(), "no-cache")
    };
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    // Only document() can deliver active dashboard markup. Enforce this
    // on the bytes themselves: a cached fetch can become a navigation, and
    // not every client sends Sec-Fetch-Dest. Preserve SVG image rendering
    // and let dedicated workers import other scripts from this origin.
    let kind = mime.as_ref();
    let (content_type, policy) = match kind {
        "application/javascript" | "text/javascript" => (
            kind,
            "default-src 'self'; script-src 'self'; connect-src 'self' ws: wss:; frame-ancestors 'none'",
        ),
        _ => {
            let markup = matches!(kind, "text/html" | "text/xml" | "application/xml")
                || (kind.ends_with("+xml") && kind != "image/svg+xml");
            (
                if markup {
                    "text/plain; charset=utf-8"
                } else {
                    kind
                },
                "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; frame-ancestors 'none'",
            )
        }
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::CACHE_CONTROL, cache),
            (header::VARY, "Origin"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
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

#[derive(Deserialize, Default)]
pub(super) struct BootstrapTarget {
    #[serde(default)]
    node: String,
    #[serde(default)]
    module: String,
}

pub(super) async fn module_bootstrap(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(target): Query<BootstrapTarget>,
) -> Response {
    let frame_sources = host_name(&headers)
        .and_then(|host| host.split('.').next())
        .and_then(|label| {
            if target.node.is_empty() {
                return state
                    .modules
                    .for_browser_origin_label(label)
                    .filter(|module| module.state.enabled && module.manifest.id == target.module)
                    .map(|module| module.manifest.ui.frame_sources());
            }
            state
                .peer_frames
                .read()
                .expect("peer frame policies")
                .get(label.get(..18)?)
                .filter(|p| p.node == target.node && p.module == target.module)
                .map(|p| p.sources.clone())
        })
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

pub(super) async fn health(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    // Public diagnostics describe only the copy shipped with this daemon.
    let shell = (api_auth_level(&state, &headers) == AuthLevel::Privileged)
        .then(|| crate::shells::resolve(&state.paths, &state.config()));
    ([(header::CACHE_CONTROL, "no-store")], Json(json!({
        "ok": true,
        "name": "Orqella",
        "version": env!("CARGO_PKG_VERSION"),
        "commit": option_env!("ORQELLA_BUILD_COMMIT").unwrap_or("unknown"),
        "uptime_secs": state.started.elapsed().as_secs(),
        "dashboard": state.config().server.dashboard,
        "api_version": crate::shells::API_VERSION,
        "focus_entry": 1,
        "shell_version": shell.as_ref().map_or(crate::shells::embedded_version(), |s| s.version.as_str()),
        "shell_source": shell.as_ref().map_or(crate::shells::ShellSource::Embedded, |s| s.source),
    })))
    .into_response()
}

pub(super) async fn info(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    // An older bridge would treat the virtual page host as a proxy mount.
    // This hint only negotiates UI support; it never authorizes a request.
    let mut platform = capabilities::platform();
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let supports = |token: &str| ua.split_ascii_whitespace().any(|part| part == token);
    if supports("OrqellaPageBridge/1") {
        let features = platform["features"].as_array_mut().expect("features");
        features.push(json!("modules.home"));
        if supports("OrqellaInstancesBridge/1") {
            features.push(json!("instances.home"));
        }
        if supports("OrqellaDashboardBridge/1") {
            features.push(json!("dashboards.home"));
        }
    }
    let config = state.config();
    let shell = crate::shells::resolve(&state.paths, &config);
    let mut summary = config.config_summary();
    let selected = theme::resolve(&state.paths.config_dir, &config.theme);
    summary["theme"] = json!(selected.id);
    if (!config.onboarding.completed || config.agent.command.is_empty())
        && let Some(presets) = summary["agent_presets"].as_array_mut()
    {
        crate::setup::resolve_agent_presets(presets);
    }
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
        "platform": platform,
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
            "shell.products",
            "shell.recovery",
            "dashboards.sync",
        ],
        "onboarding": { "completed": config.onboarding.completed },
        "agent_available": crate::setup::find_binary(&config.agent.command).is_some(),
        "themes": theme::catalog(&state.paths.config_dir),
        "theme_revision": config.theme_revision,
        "theme_stamp": selected.stamp(),
        "last_backup": crate::backup::last_creation(&state.paths, &config.machine_id),
        "theme_path": state.paths.config_dir.join("theme.css").display().to_string(),
        "config": summary,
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
