use crate::config::{ProxyConfig, redact_url_userinfo};
use crate::state::AppState;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Path, State};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as UpstreamMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

mod opencode;

pub async fn status(State(state): State<Arc<AppState>>, Path(mount): Path<String>) -> Response {
    let Some(config) = state
        .config
        .read()
        .expect("config lock")
        .proxy(&mount)
        .cloned()
    else {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({ "ok": false, "error": "proxy mount not found" })),
        )
            .into_response();
    };
    let started = std::time::Instant::now();
    let result = state
        .client
        .get(&config.base_url)
        .timeout(std::time::Duration::from_millis(1500))
        .send()
        .await;
    let (ok, detail) = match result {
        Ok(response) => (
            response.status().is_success(),
            format!("HTTP {}", response.status()),
        ),
        Err(error) => (
            false,
            error
                .to_string()
                .replace(&config.base_url, &redact_url_userinfo(&config.base_url)),
        ),
    };
    let url = config
        .host
        .as_ref()
        .map(|host| {
            format!(
                "http://{host}:{}/",
                state.config.read().expect("config lock").server.port
            )
        })
        .unwrap_or_default();
    axum::Json(serde_json::json!({
        "ok": ok,
        "id": config.id,
        "title": if config.title.is_empty() { &config.id } else { &config.title },
        "base_url": redact_url_userinfo(&config.base_url),
        "url": url,
        "latency_ms": started.elapsed().as_millis(),
        "detail": detail,
    }))
    .into_response()
}

pub fn safe_rest(rest: &str) -> Option<String> {
    let mut clean = Vec::new();
    for segment in rest.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." || segment.contains('\\') || segment.contains('\0') {
            return None;
        }
        clean.push(segment);
    }
    Some(clean.join("/"))
}

/// The raw, still-percent-encoded remainder after `/p/<mount>` (or
/// `/n/<node>/p/<mount>`). Axum's `Path` extractor decodes `%2F` to `/`, which
/// changes the upstream path for APIs that encode a file path in one segment.
pub(crate) fn raw_proxy_rest(path: &str, mount: &str) -> Option<String> {
    let markers = [format!("/p/{mount}"), format!("/api/v1/peer/proxy/{mount}")];
    let (index, len) = markers
        .iter()
        .filter_map(|marker| path.find(marker).map(|index| (index, marker.len())))
        .min_by_key(|(index, _)| *index)?;
    let rest = &path[index + len..];
    Some(rest.strip_prefix('/').unwrap_or(rest).to_string())
}

const SESSION_COOKIE: &str = "orqella_session";
const APP_COOKIE: &str = "orqella_app_access";
pub(crate) const HOME_COOKIE: &str = "__Host-orqella_home";

/// Remove the dashboard session cookie from an upstream request while leaving
/// application cookies intact. The shell cookie is authority over the local
/// daemon and must never reach a proxied app or a peer machine.
pub(crate) fn strip_session_cookie(headers: &mut HeaderMap) {
    let values = headers
        .get_all(header::COOKIE)
        .iter()
        .cloned()
        .collect::<Vec<_>>();
    if values.is_empty() {
        return;
    }
    headers.remove(header::COOKIE);
    for value in values {
        let Ok(text) = value.to_str() else {
            continue;
        };
        let kept = text
            .split(';')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .filter(|part| {
                let name = part.split('=').next().unwrap_or_default().trim();
                !name.eq_ignore_ascii_case(SESSION_COOKIE)
                    && !name.eq_ignore_ascii_case(APP_COOKIE)
                    && !name.eq_ignore_ascii_case(HOME_COOKIE)
            })
            .collect::<Vec<_>>();
        if !kept.is_empty()
            && let Ok(value) = HeaderValue::from_str(&kept.join("; "))
        {
            headers.append(header::COOKIE, value);
        }
    }
}

/// A proxied upstream must not be able to set or clear the dashboard session
/// cookie on the shell origin (path-mode apps share that origin).
pub(crate) fn set_cookie_allowed(value: &HeaderValue) -> bool {
    value.to_str().ok().is_none_or(|text| {
        let name = text.split('=').next().unwrap_or_default().trim();
        !name.eq_ignore_ascii_case(SESSION_COOKIE)
            && !name.eq_ignore_ascii_case(APP_COOKIE)
            && !name.eq_ignore_ascii_case(HOME_COOKIE)
    })
}

pub fn limited_body(
    body: Body,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send + 'static {
    const MAX: usize = 64 * 1024 * 1024;
    body.into_data_stream()
        .map(|result| result.map_err(std::io::Error::other))
        .scan(0usize, |total, result| {
            let result = result.and_then(|chunk| {
                *total += chunk.len();
                if *total > MAX {
                    Err(std::io::Error::other("request body too large"))
                } else {
                    Ok(chunk)
                }
            });
            futures_util::future::ready(Some(result))
        })
}

pub async fn handle(
    State(state): State<Arc<AppState>>,
    Path((mount, rest)): Path<(String, String)>,
    request: Request<Body>,
) -> Response {
    let Some(config) = state
        .config
        .read()
        .expect("config lock")
        .proxy(&mount)
        .cloned()
    else {
        return (StatusCode::NOT_FOUND, "unknown proxy mount").into_response();
    };
    handle_config(state, config, rest, request).await
}

pub(crate) async fn handle_config(
    state: Arc<AppState>,
    mut config: ProxyConfig,
    rest: String,
    request: Request<Body>,
) -> Response {
    // Compare against the exact snapshot used to dial. Configuration can
    // change between private dispatch, cookie authorization and this point.
    #[cfg(feature = "private-route")]
    if let Some(expected) = request
        .extensions()
        .get::<crate::private_route::AppTarget>()
        && crate::private_route::app_target(&config).as_deref() != Some(expected.0.as_str())
    {
        return StatusCode::PRECONDITION_FAILED.into_response();
    }
    let request_host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .trim()
                .trim_end_matches('.')
                .split(':')
                .next()
                .unwrap_or(value)
                .trim_end_matches('.')
                .to_ascii_lowercase()
        });
    let configured_host = config
        .host
        .as_deref()
        .map(|value| value.trim_end_matches('.').to_ascii_lowercase());
    let app_mode = request
        .headers()
        .get("x-orqella-app-mode")
        .and_then(|value| value.to_str().ok())
        == Some("1");
    let host_mode = configured_host
        .as_deref()
        .is_some_and(|configured| request_host.as_deref() == Some(configured));
    if !host_mode && !(app_mode && configured_host.is_some()) {
        return (
            StatusCode::NOT_FOUND,
            "full apps require a configured proxy host; add host = \"<name>.orqella.localhost\"",
        )
            .into_response();
    }
    let Some(rest) = safe_rest(&rest) else {
        return (StatusCode::BAD_REQUEST, "invalid proxy path").into_response();
    };
    // The wildcard capture percent-decodes its value, which turns an encoded
    // slash (`%2F`) into a real path separator. ComfyUI's userdata API uses
    // `workflows%2F<file>`, so forward the raw path instead and keep the
    // decoded value only for validation.
    let raw_rest = raw_proxy_rest(request.uri().path(), &config.id).unwrap_or_else(|| rest.clone());
    let (mut parts, body) = request.into_parts();
    // Only the destination proxy interprets reviewed application cookies.
    // Check the original configuration before applying the icon's origin policy.
    opencode::prepare(&config, &raw_rest, &mut parts.headers);
    if parts.extensions.get::<HomeEditor>().is_some() {
        config.rewrite_origin = true;
    }
    if parts.headers.contains_key(header::UPGRADE) {
        if !config.websocket {
            return (
                StatusCode::FORBIDDEN,
                "websocket proxying is disabled for this mount",
            )
                .into_response();
        }
        // Privileged path-mode requests do not own an app cookie jar.
        // Authenticated peer routes carry their hub's filtered app cookies.
        if !host_mode
            && !parts.uri.path().starts_with("/api/v1/peer/proxy/")
            && !parts.uri.path().starts_with("/api/v1/peer/checked/")
        {
            parts.headers.remove(header::COOKIE);
        }
        return match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
            Ok(ws) => proxy_websocket(ws, config, raw_rest, parts.headers, parts.uri).await,
            Err(_) => (StatusCode::BAD_REQUEST, "invalid websocket upgrade").into_response(),
        };
    }
    proxy_http(
        state,
        config,
        raw_rest,
        true,
        Request::from_parts(parts, body),
    )
    .await
}

/// Only the grant's expected navigation or its authenticated peer relay.
#[derive(Clone)]
pub(crate) struct AppHandoff;

/// Signed icon dispatch only. Never inferred from a client-supplied header.
#[derive(Clone)]
pub(crate) struct HomeEditor;

async fn proxy_http(
    state: Arc<AppState>,
    config: ProxyConfig,
    rest: String,
    host_mode: bool,
    request: Request<Body>,
) -> Response {
    let (mut parts, body) = request.into_parts();
    strip_session_cookie(&mut parts.headers);
    let rest = upstream_rest(&rest, parts.uri.path());
    let pairing = opencode::handoff(&parts, &config, &rest);
    if pairing.is_some() {
        // The web client now redeems a fragment asynchronously, after the
        // handoff document has loaded. Negotiate the single-use exchange
        // on this very request instead. No second fetch or code replay.
        parts
            .headers
            .insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        parts.headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
    }
    let referer = parts
        .headers
        .get(header::REFERER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    if parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > 64 * 1024 * 1024)
    {
        return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response();
    }
    let url = upstream_url(&config, &rest, parts.uri.query());
    let mut builder = state.client.request(parts.method.clone(), &url);
    for (name, value) in parts.headers.iter() {
        if name == header::ORIGIN
            || (config.rewrite_origin && name.as_str() == "sec-fetch-site")
            || skip_request_header(name.as_str())
        {
            continue;
        }
        builder = builder.header(name, value);
    }
    // Preserve a browser-supplied Origin so the upstream app can enforce its
    // own CSRF/CSWSH policy. Only synthesize one for non-browser clients,
    // except on mounts that opt into presenting the upstream's own origin.
    let browser_origin = parts
        .headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    if let Some(origin) = forwarded_origin(&config, browser_origin) {
        builder = builder.header(header::ORIGIN, origin);
    }
    // Apps that check `Sec-Fetch-Site` (ComfyUI rejects `cross-site`) must see
    // the same trusted-proxy request a same-origin client would send. The
    // desktop client serves each app on its own loopback IP, which browsers
    // classify as a different site even though the proxy is the real boundary.
    if config.rewrite_origin {
        builder = builder.header("sec-fetch-site", "same-origin");
    }
    let upstream = match builder
        .body(reqwest::Body::wrap_stream(limited_body(body)))
        // Long-lived app streams still need a bound. This is deliberately
        // generous; a dead upstream must not pin a request forever.
        .timeout(Duration::from_secs(300))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(error = %error.without_url(), "proxy upstream request failed");
            return (
                StatusCode::BAD_GATEWAY,
                axum::Json(serde_json::json!({ "error": "upstream application is unavailable" })),
            )
                .into_response();
        }
    };
    let status = upstream.status();
    let headers = upstream.headers().clone();
    let stream = upstream
        .bytes_stream()
        .map(|result| result.map_err(std::io::Error::other));
    let (shell_origin, loopback_origin) = {
        let config = state.config();
        (
            format!("http://{}:{}", config.canonical_host(), config.server.port),
            config.loopback_origin(),
        )
    };
    let frame_ancestors = frame_ancestor_sources(
        referer.as_deref(),
        &shell_origin,
        loopback_origin.trim_end_matches('/'),
    );
    let mut response = Response::builder().status(status.as_u16());
    let mut out_headers = HeaderMap::new();
    for (name, value) in headers.iter() {
        if skip_response_header(name.as_str()) {
            continue;
        }
        if name == header::SET_COOKIE && !set_cookie_allowed(value) {
            continue;
        }
        if config.frame && name == "x-frame-options" {
            continue;
        }
        let value = if name == header::LOCATION {
            rewrite_location(value, &config, &rest, host_mode)
        } else if config.frame
            && matches!(
                name.as_str(),
                "content-security-policy" | "content-security-policy-report-only"
            )
        {
            strip_frame_ancestors(value, &frame_ancestors)
        } else {
            value.clone()
        };
        out_headers.append(name.clone(), value);
    }
    // Preserve the legacy cookie handshake too. Never follow a pairing
    // redirect into the cached workspace or render the JSON as a document.
    let legacy = status == StatusCode::FOUND
        && headers.get(header::LOCATION).is_some_and(|v| v == "/")
        && out_headers.contains_key(header::SET_COOKIE);
    if let Some(port) = pairing {
        if !legacy && !opencode::json_session(status, &headers) {
            return StatusCode::BAD_GATEWAY.into_response();
        }
        let body = axum::body::to_bytes(Body::from_stream(stream), 16384);
        let Ok(Ok(body)) = tokio::time::timeout(Duration::from_secs(15), body).await else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        let mut receipt =
            axum::response::Html("<!doctype html><title>Signed in</title>").into_response();
        if legacy {
            for value in out_headers.get_all(header::SET_COOKIE) {
                receipt
                    .headers_mut()
                    .append(header::SET_COOKIE, value.clone());
            }
        } else {
            let Some(cookie) = opencode::pairing_cookie(port, &body, &parts.headers) else {
                return StatusCode::BAD_GATEWAY.into_response();
            };
            receipt.headers_mut().insert(header::SET_COOKIE, cookie);
        }
        receipt
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        receipt.headers_mut().insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
        // A synthesized receipt is still a response from this mount.
        // The private client checks it before accepting the sign-in cookie.
        mark_app_response(receipt.headers_mut(), &config);
        return receipt;
    }
    if config.frame
        && !out_headers.contains_key(header::CONTENT_SECURITY_POLICY)
        && let Ok(policy) = HeaderValue::from_str(&format!("frame-ancestors {frame_ancestors}"))
    {
        out_headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    mark_app_response(&mut out_headers, &config);
    *response.headers_mut().expect("response builder") = out_headers;
    response
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| {
            (StatusCode::BAD_GATEWAY, "could not build proxy response").into_response()
        })
}

fn mark_app_response(headers: &mut HeaderMap, config: &ProxyConfig) {
    headers.insert(
        "x-orqella-proxy",
        HeaderValue::from_str(&config.id).unwrap_or_else(|_| HeaderValue::from_static("proxy")),
    );
    // Keep each app origin origin-keyed. App hosts are subdomains of the shell
    // host in the browser path, and macOS app hosts share `orqella.local`.
    headers.insert("origin-agent-cluster", HeaderValue::from_static("?1"));
}

async fn proxy_websocket(
    ws: WebSocketUpgrade,
    config: ProxyConfig,
    rest: String,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let url = upstream_url(&config, &rest, uri.query());
    let ws_url = if let Some(rest) = url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        return (StatusCode::BAD_GATEWAY, "unsupported upstream scheme").into_response();
    };
    let browser_origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let origin = forwarded_origin(&config, browser_origin.as_deref());
    let Ok(mut request) = ws_url.into_client_request() else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    if let Some(origin) = origin
        && let Ok(value) = HeaderValue::from_str(&origin)
    {
        request.headers_mut().insert(header::ORIGIN, value);
    }
    app_socket_headers(&headers, request.headers_mut());
    crate::http::websocket_upgrade((ws, headers), request, None, None, None, None).await
}

/// Copy only application headers and strip the hub's private cookies.
/// Origin is handled separately: only the destination mount can rewrite it.
pub(crate) fn app_socket_headers(headers: &HeaderMap, upstream: &mut HeaderMap) {
    for value in headers.get_all(header::COOKIE) {
        upstream.append(header::COOKIE, value.clone());
    }
    strip_session_cookie(upstream);
    if let Some(value) = headers.get(header::USER_AGENT) {
        upstream.insert(header::USER_AGENT, value.clone());
    }
}

pub(crate) async fn bridge(
    mut client: WebSocket,
    mut upstream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) {
    loop {
        tokio::select! {
            client_message = client.next() => {
                let Some(Ok(message)) = client_message else { break; };
                let outbound = match message {
                    Message::Text(text) => UpstreamMessage::Text(text.to_string().into()),
                    Message::Binary(data) => UpstreamMessage::Binary(data),
                    Message::Ping(data) => UpstreamMessage::Ping(data),
                    Message::Pong(data) => UpstreamMessage::Pong(data),
                    Message::Close(frame) => UpstreamMessage::Close(frame.map(|frame| tokio_tungstenite::tungstenite::protocol::CloseFrame {
                        code: frame.code.into(),
                        reason: frame.reason.to_string().into(),
                    })),
                };
                if outbound.is_close() {
                    finish_close(client.flush(), upstream, outbound, UpstreamMessage::is_close).await;
                    break;
                }
                if upstream.send(outbound).await.is_err() { break; }
            }
            upstream_message = upstream.next() => {
                let Some(Ok(message)) = upstream_message else { break; };
                let outbound = match message {
                    UpstreamMessage::Text(text) => Message::Text(text.to_string().into()),
                    UpstreamMessage::Binary(data) => Message::Binary(data),
                    UpstreamMessage::Ping(data) => Message::Ping(data),
                    UpstreamMessage::Pong(data) => Message::Pong(data),
                    UpstreamMessage::Close(frame) => Message::Close(frame.map(|frame| axum::extract::ws::CloseFrame {
                        code: frame.code.into(),
                        reason: frame.reason.to_string().into(),
                    })),
                    UpstreamMessage::Frame(_) => continue,
                };
                if matches!(outbound, Message::Close(_)) {
                    finish_close(upstream.flush(), client, outbound, |m| matches!(m, Message::Close(_))).await;
                    break;
                }
                if client.send(outbound).await.is_err() { break; }
            }
        }
    }
}

// Reading Close queued the initiator's reply. Flush it independently of
// the other hop and let that peer acknowledge before dropping TCP. Never
// forward late data. The enclosing lease checks still cancel both operations.
async fn finish_close<M, E>(
    acknowledge: impl Future,
    mut peer: impl futures_util::Sink<M> + futures_util::Stream<Item = Result<M, E>> + Unpin,
    close: M,
    is_close: impl Fn(&M) -> bool,
) {
    let handshake = async {
        if peer.send(close).await.is_ok() {
            while let Some(Ok(message)) = peer.next().await {
                if is_close(&message) {
                    break;
                }
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(acknowledge, handshake)
    })
    .await;
}

/// Axum's wildcard capture drops a trailing slash. Put it back so upstreams
/// that route `/dir` and `/dir/` differently (ComfyUI serves CueForge at
/// `/mobile/`) do not redirect into a loop through the proxy.
fn upstream_rest(rest: &str, request_path: &str) -> String {
    if !rest.is_empty() && request_path.ends_with('/') && !rest.ends_with('/') {
        format!("{rest}/")
    } else {
        rest.to_string()
    }
}

fn upstream_url(config: &ProxyConfig, rest: &str, query: Option<&str>) -> String {
    let base = config.base_url.trim_end_matches('/');
    let rest = rest.trim_start_matches('/');
    let mut url = if rest.is_empty() {
        format!("{base}/")
    } else {
        format!("{base}/{rest}")
    };
    if let Some(query) = query {
        url.push('?');
        url.push_str(query);
    }
    url
}

fn origin_of(url: &str) -> Result<String, url::ParseError> {
    let parsed = url::Url::parse(url)?;
    Ok(format!("{}://{}", parsed.scheme(), parsed.authority()))
}

/// The Origin header to present to the upstream.
///
/// By default the browser's Origin is forwarded so the app can enforce its own
/// CSRF/CSWSH policy, and non-browser clients get the upstream origin. Mounts
/// with `rewrite_origin` always present the upstream's own origin so loopback
/// apps that compare Host and Origin (ComfyUI) accept proxied requests.
fn forwarded_origin(config: &ProxyConfig, browser_origin: Option<&str>) -> Option<String> {
    if config.rewrite_origin {
        return origin_of(&config.base_url).ok();
    }
    browser_origin
        .map(str::to_string)
        .or_else(|| origin_of(&config.base_url).ok())
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

#[allow(dead_code)]
fn is_app_host(host: &str, canonical: &str) -> bool {
    let host = host.trim().trim_end_matches('.');
    let hostname = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        host.split(':').next().unwrap_or(host)
    };
    !is_loopback_host(hostname) && !hostname.eq_ignore_ascii_case(canonical)
}

fn rewrite_location(
    value: &HeaderValue,
    config: &ProxyConfig,
    _rest: &str,
    host_mode: bool,
) -> HeaderValue {
    let Ok(location) = value.to_str() else {
        return value.clone();
    };
    let base = config.base_url.trim_end_matches('/');
    let rewritten = if let Some(path) = location.strip_prefix(base)
        && (path.is_empty() || path.starts_with(['/', '?', '#']))
    {
        if host_mode {
            if path.is_empty() || !path.starts_with('/') {
                format!("/{path}")
            } else {
                path.to_string()
            }
        } else if path.is_empty() {
            format!("/p/{}/", config.id)
        } else if path.starts_with('/') {
            format!("/p/{}{}", config.id, path)
        } else {
            format!("/p/{}/{path}", config.id)
        }
    } else if location.starts_with('/') && !host_mode {
        format!("/p/{}{}", config.id, location)
    } else {
        location.to_string()
    };
    HeaderValue::from_str(&rewritten).unwrap_or_else(|_| value.clone())
}

fn skip_request_header(name: &str) -> bool {
    if name.to_ascii_lowercase().starts_with("tailscale-") {
        return true;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "x-orqella-admin-token"
            | "x-orqella-bootstrap"
            | "x-orqella-bridge-token"
            | "x-orqella-peer-token"
            | "x-orqella-fleet-node"
            | "x-orqella-fleet-login"
            | "x-orqella-private-target"
            | "x-orqella-app-mode"
            | "x-orqella-app-handoff"
            | "x-orqella-home"
            | "forwarded"
            | "x-forwarded-for"
            | "x-forwarded-host"
            | "x-forwarded-proto"
            | "x-forwarded-port"
            | "x-real-ip"
    )
}

fn frame_ancestor_sources(
    referer: Option<&str>,
    canonical_origin: &str,
    loopback_origin: &str,
) -> String {
    let mut sources = vec![
        "'self'".to_string(),
        canonical_origin.to_string(),
        loopback_origin.to_string(),
    ];
    for loopback in ["http://127.0.0.1:*", "http://localhost:*"] {
        if !sources.iter().any(|source| source == loopback) {
            sources.push(loopback.to_string());
        }
    }
    if let Some(referer) = referer
        && let Ok(parsed) = url::Url::parse(referer)
        && matches!(parsed.scheme(), "http" | "https")
        && let Some(host) = parsed.host_str()
        && is_shell_host(host, canonical_origin)
    {
        let origin = parsed.origin().ascii_serialization();
        if !origin.is_empty() && !sources.contains(&origin) {
            sources.push(origin);
        }
    }
    sources.join(" ")
}

fn is_shell_host(host: &str, canonical_origin: &str) -> bool {
    if is_loopback_host(host) {
        return true;
    }
    url::Url::parse(canonical_origin)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .is_some_and(|canonical| host.eq_ignore_ascii_case(&canonical))
}

fn strip_frame_ancestors(value: &HeaderValue, frame_sources: &str) -> HeaderValue {
    let Ok(text) = value.to_str() else {
        return value.clone();
    };
    let mut directives = text
        .split(';')
        .filter(|directive| {
            !directive
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("frame-ancestors")
        })
        .map(str::trim)
        .filter(|directive| !directive.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    directives.push(format!("frame-ancestors {frame_sources}"));
    HeaderValue::from_str(&directives.join("; ")).unwrap_or_else(|_| value.clone())
}

fn skip_response_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_peer_tokens_before_forwarding() {
        assert!(skip_request_header("x-orqella-peer-token"));
        assert!(skip_request_header("X-Orqella-Peer-Token"));
        assert!(skip_request_header("x-orqella-admin-token"));
        assert!(skip_request_header("X-Orqella-Admin-Token"));
        assert!(skip_request_header("x-orqella-bootstrap"));
        assert!(skip_request_header("X-Orqella-Bootstrap"));
    }

    #[test]
    fn strips_proxy_and_tailscale_identity_headers_before_apps() {
        for name in [
            "forwarded",
            "x-forwarded-for",
            "X-Forwarded-For",
            "x-forwarded-host",
            "x-forwarded-proto",
            "x-real-ip",
            "tailscale-user-login",
            "Tailscale-User-Login",
            "tailscale-user-name",
            "tailscale-user-profile-pic",
        ] {
            assert!(skip_request_header(name), "{name} should not reach an app");
        }
    }

    #[test]
    fn strips_only_the_dashboard_session_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("orqella_session=secret; app=keep; theme=dark"),
        );
        strip_session_cookie(&mut headers);
        assert_eq!(headers.get(header::COOKIE).unwrap(), "app=keep; theme=dark");

        let mut only_session = HeaderMap::new();
        only_session.insert(
            header::COOKIE,
            HeaderValue::from_static("orqella_session=secret"),
        );
        strip_session_cookie(&mut only_session);
        assert!(!only_session.contains_key(header::COOKIE));

        let mut multiple = HeaderMap::new();
        multiple.append(
            header::COOKIE,
            HeaderValue::from_static("orqella_session=secret; app=one"),
        );
        multiple.append(
            header::COOKIE,
            HeaderValue::from_static("Orqella_Session=secret2; app=two"),
        );
        strip_session_cookie(&mut multiple);
        let values = multiple
            .get_all(header::COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(values, vec!["app=one", "app=two"]);
    }

    #[test]
    fn upstream_cannot_set_the_dashboard_session_cookie() {
        assert!(!set_cookie_allowed(&HeaderValue::from_static(
            "orqella_session=attacker; Path=/; HttpOnly"
        )));
        assert!(!set_cookie_allowed(&HeaderValue::from_static(
            "Orqella_Session=attacker; Path=/"
        )));
        assert!(set_cookie_allowed(&HeaderValue::from_static(
            "app_session=ok; Path=/"
        )));
    }

    #[test]
    fn canonical_and_loopback_hosts_are_path_mode() {
        let canonical = "orqella.localhost";
        assert!(!is_app_host("orqella.localhost:9477", canonical));
        assert!(!is_app_host("localhost:9477", canonical));
        assert!(!is_app_host("127.0.0.1:9477", canonical));
        assert!(!is_app_host("127.0.0.5:9477", canonical));
        assert!(!is_app_host("[::1]:9477", canonical));
        assert!(is_app_host("demo.orqella.localhost:9477", canonical));
        assert!(is_app_host("demo.laptop.orqella.localhost:9477", canonical));
    }

    #[test]
    fn keeps_browser_origin_by_default() {
        let config = proxy_config(false);
        assert_eq!(
            forwarded_origin(&config, Some("http://comfyui.orqella.localhost")),
            Some("http://comfyui.orqella.localhost".to_string())
        );
        assert_eq!(
            forwarded_origin(&config, None),
            Some("http://127.0.0.1:8188".to_string())
        );
    }

    #[test]
    fn rewrite_origin_presents_the_upstream_origin() {
        let config = proxy_config(true);
        assert_eq!(
            forwarded_origin(&config, Some("http://comfyui.orqella.localhost")),
            Some("http://127.0.0.1:8188".to_string())
        );
        assert_eq!(
            forwarded_origin(&config, None),
            Some("http://127.0.0.1:8188".to_string())
        );
    }

    #[test]
    fn raw_proxy_rest_preserves_encoded_slashes() {
        assert_eq!(
            raw_proxy_rest("/p/comfyui/api/userdata/workflows%2Ffile.json", "comfyui").as_deref(),
            Some("api/userdata/workflows%2Ffile.json")
        );
        assert_eq!(
            raw_proxy_rest("/n/laptop/p/comfyui/mobile/", "comfyui").as_deref(),
            Some("mobile/")
        );
        assert_eq!(
            raw_proxy_rest("/p/comfyui/", "comfyui").as_deref(),
            Some("")
        );
        assert_eq!(
            raw_proxy_rest("/api/v1/peer/proxy/comfyui/raw/a%2Fb", "comfyui").as_deref(),
            Some("raw/a%2Fb")
        );
    }

    #[test]
    fn keeps_trailing_slashes_through_the_wildcard_capture() {
        assert_eq!(upstream_rest("mobile", "/mobile/"), "mobile/");
        assert_eq!(upstream_rest("mobile", "/mobile"), "mobile");
        assert_eq!(upstream_rest("a/b", "/a/b/"), "a/b/");
        assert_eq!(upstream_rest("a/b/", "/a/b/"), "a/b/");
        assert_eq!(upstream_rest("", "/"), "");
    }

    fn proxy_config(rewrite_origin: bool) -> ProxyConfig {
        ProxyConfig {
            id: "comfyui".into(),
            title: "ComfyUI".into(),
            base_url: "http://127.0.0.1:8188".into(),
            host: Some("comfyui.orqella.localhost".into()),
            websocket: true,
            frame: false,
            rewrite_origin,
        }
    }

    #[cfg(feature = "private-route")]
    #[tokio::test]
    async fn stale_browser_post_stops_before_dialing_a_replacement() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let state = AppState::new(
            crate::config::Paths::from_root(home.path())?,
            Default::default(),
        )
        .await?;
        let original = proxy_config(false);
        let expected = crate::private_route::app_target(&original).unwrap();
        let mut changed = original;
        changed.base_url = "http://127.0.0.1:0".into();
        let request = Request::post("/p/comfyui/save")
            .header("host", "comfyui.orqella.localhost")
            .extension(crate::private_route::AppTarget(expected))
            .body(Body::from("once"))?;
        let response = handle_config(state, changed, "save".into(), request).await;
        assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
        Ok(())
    }

    #[cfg(feature = "private-route")]
    #[test]
    fn private_app_target_survives_rename_but_rejects_replacement() {
        use crate::private_route::app_target;
        let mut config = proxy_config(false);
        let target = app_target(&config).unwrap();
        config.title = "Renamed".into();
        assert_eq!(app_target(&config).unwrap(), target);
        config.base_url = "http://127.0.0.1:8189".into();
        assert_ne!(app_target(&config).unwrap(), target);
        config.base_url = "http://user:secret@127.0.0.1:8188".into();
        assert!(app_target(&config).is_none());
        config.base_url = "http://127.0.0.1:8188/?secret".into();
        assert!(app_target(&config).is_none());
    }

    #[test]
    fn path_mode_rewrites_upstream_redirects() {
        let config = ProxyConfig {
            id: "demo".into(),
            title: "Demo".into(),
            base_url: "http://127.0.0.1:9999".into(),
            host: None,
            websocket: true,
            frame: false,
            rewrite_origin: false,
        };
        let value = HeaderValue::from_static("/login");
        assert_eq!(
            rewrite_location(&value, &config, "", false),
            HeaderValue::from_static("/p/demo/login")
        );
        assert_eq!(
            rewrite_location(&value, &config, "", true),
            HeaderValue::from_static("/login")
        );
        let absolute = HeaderValue::from_static("http://127.0.0.1:9999/login");
        assert_eq!(
            rewrite_location(&absolute, &config, "", false),
            HeaderValue::from_static("/p/demo/login")
        );
        assert_eq!(
            rewrite_location(&absolute, &config, "", true),
            HeaderValue::from_static("/login")
        );
        let lookalike = HeaderValue::from_static("http://127.0.0.1:99990/evil");
        assert_eq!(rewrite_location(&lookalike, &config, "", true), lookalike);
    }

    #[test]
    fn frame_ancestors_include_loopback_and_actual_shell() {
        let sources = frame_ancestor_sources(
            Some("http://127.0.0.1:50123/"),
            "http://orqella.localhost:9477",
            "http://127.0.0.1:9477",
        );
        assert!(sources.contains("http://orqella.localhost:9477"));
        assert!(sources.contains("http://127.0.0.1:9477"));
        assert!(sources.contains("http://127.0.0.1:*"));
        assert!(sources.contains("http://127.0.0.1:50123"));
    }

    #[test]
    fn frame_ancestors_include_a_custom_loopback_shell() {
        let sources = frame_ancestor_sources(
            None,
            "http://orqella.localhost:9477",
            "http://127.0.0.5:9477",
        );
        assert!(sources.contains("http://127.0.0.5:9477"));
    }

    #[test]
    fn frame_ancestors_ignore_external_referers() {
        let sources = frame_ancestor_sources(
            Some("https://evil.example/attack"),
            "http://orqella.localhost:9477",
            "http://127.0.0.1:9477",
        );
        assert!(!sources.contains("evil.example"));
        assert!(sources.contains("http://orqella.localhost:9477"));
    }

    #[test]
    fn frame_opt_in_strips_only_frame_ancestors() {
        let original = HeaderValue::from_static(
            "default-src 'self'; frame-ancestors 'self' https://example.com; script-src 'self'",
        );
        let sources = frame_ancestor_sources(
            None,
            "http://orqella.localhost:9477",
            "http://127.0.0.1:9477",
        );
        let rewritten = strip_frame_ancestors(&original, &sources);
        let value = rewritten.to_str().unwrap();
        assert!(!value.contains("https://example.com"));
        assert!(value.contains("frame-ancestors 'self' http://orqella.localhost:9477"));
        assert!(value.contains("default-src 'self'"));
        assert!(value.contains("script-src 'self'"));
    }
}
