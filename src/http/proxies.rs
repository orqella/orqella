use super::*;

pub(super) async fn proxy_status(
    State(state): State<Arc<AppState>>,
    Path(mount): Path<String>,
) -> Response {
    proxy::status(State(state), Path(mount)).await
}

pub(super) async fn proxy_redirect(
    State(state): State<Arc<AppState>>,
    Path(mount): Path<String>,
) -> Response {
    if state.config().proxy(&mount).is_none() {
        return (StatusCode::NOT_FOUND, "unknown proxy mount").into_response();
    }
    axum::response::Redirect::permanent(&format!("/p/{mount}/")).into_response()
}

pub(super) async fn proxy_root(
    State(state): State<Arc<AppState>>,
    Path(mount): Path<String>,
    request: Request<Body>,
) -> Response {
    proxy::handle(State(state), Path((mount, String::new())), request).await
}

pub(super) async fn peer_proxy_root(
    State(state): State<Arc<AppState>>,
    Path(mount): Path<String>,
    headers: HeaderMap,
    request: Request<Body>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    let mut request = request;
    request.headers_mut().remove("x-orqella-peer-token");
    proxy::handle(State(state), Path((mount, String::new())), request).await
}

pub(super) async fn peer_proxy_path(
    State(state): State<Arc<AppState>>,
    Path((mount, path)): Path<(String, String)>,
    headers: HeaderMap,
    request: Request<Body>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    let mut request = request;
    request.headers_mut().remove("x-orqella-peer-token");
    if request
        .headers_mut()
        .remove("x-orqella-app-handoff")
        .is_some_and(|v| v == "1")
    {
        request.extensions_mut().insert(proxy::AppHandoff);
    }
    proxy::handle(State(state), Path((mount, path)), request).await
}

pub(super) async fn remote_proxy_root(
    State(state): State<Arc<AppState>>,
    Path((node, mount)): Path<(String, String)>,
    request: Request<Body>,
) -> Response {
    remote_proxy(state, node, mount, String::new(), request).await
}

pub(super) async fn remote_proxy_path(
    State(state): State<Arc<AppState>>,
    Path((node, mount, path)): Path<(String, String, String)>,
    request: Request<Body>,
) -> Response {
    remote_proxy(state, node, mount, path, request).await
}

pub(super) async fn remote_proxy(
    state: Arc<AppState>,
    node: String,
    mount: String,
    rest: String,
    request: Request<Body>,
) -> Response {
    if util::validate_module_id(&mount).is_err() {
        return (StatusCode::BAD_REQUEST, "invalid proxy mount").into_response();
    }
    let Some(rest) = proxy::safe_rest(&rest) else {
        return (StatusCode::BAD_REQUEST, "invalid proxy path").into_response();
    };
    let raw_rest =
        proxy::raw_proxy_rest(request.uri().path(), &mount).unwrap_or_else(|| rest.clone());
    let canonical = state.config().canonical_host().to_string();
    let expected_host = format!("{mount}.{node}.{canonical}");
    let host_mode = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(':').next())
        .map(|host| host.trim_end_matches('.'))
        .is_some_and(|host| host.eq_ignore_ascii_case(&expected_host));
    let app_mode = request
        .headers()
        .get("x-orqella-app-mode")
        .and_then(|value| value.to_str().ok())
        == Some("1");
    if !host_mode && !app_mode {
        return (
            StatusCode::NOT_FOUND,
            "full apps require a configured proxy host",
        )
            .into_response();
    }
    if node == "local" {
        return proxy::handle(State(state), Path((mount, rest)), request).await;
    }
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
    let prefix = "proxy".to_string();
    #[cfg(feature = "private-route")]
    let prefix = match request.extensions().get::<peer_apps::Checked>() {
        Some(condition) => match condition.prefix(&state, &peer, &node, &mount) {
            Some(value) if host_mode => value,
            _ => return StatusCode::PRECONDITION_FAILED.into_response(),
        },
        None => prefix,
    };
    if request.headers().contains_key(header::UPGRADE) {
        let (mut parts, _body) = request.into_parts();
        let ws: WebSocketUpgrade =
            match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
                Ok(ws) => ws,
                Err(_) => {
                    return (StatusCode::BAD_REQUEST, "invalid websocket upgrade").into_response();
                }
            };
        // Older peers acknowledge the upgrade before the application can
        // refuse it. Probe this exact route afresh without any app headers.
        let supported = tokio::select! {
            biased;
            _ = access_revoked(crate::pairing::current_access()) => return StatusCode::FORBIDDEN.into_response(),
            _ = access_revoked(destination.clone().map(AccessLease::Peer)) => return StatusCode::FORBIDDEN.into_response(),
            result = capabilities::supports(&state, &peer, capabilities::APP_SOCKET) => result,
        };
        match supported {
            Ok(true) => {}
            Ok(false) => {
                return (
                    StatusCode::NOT_IMPLEMENTED,
                    "update the peer to use app WebSockets",
                )
                    .into_response();
            }
            Err(_) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    "cannot verify peer app WebSocket support",
                )
                    .into_response();
            }
        }
        let query = parts
            .uri
            .query()
            .map(|q| format!("?{q}"))
            .unwrap_or_default();
        let ws_base = peer_url
            .replacen("http://", "ws://", 1)
            .replacen("https://", "wss://", 1);
        let target = format!(
            "{}/api/v1/peer/{prefix}/{}/{}{}",
            ws_base.trim_end_matches('/'),
            mount,
            raw_rest.trim_start_matches('/'),
            query
        );
        let (Ok(mut upstream), Ok(token)) = (
            target.into_client_request(),
            HeaderValue::from_str(&peer.token),
        ) else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        let headers = upstream.headers_mut();
        headers.insert("X-Orqella-Peer-Token", token);
        headers.insert("X-Orqella-App-Mode", HeaderValue::from_static("1"));
        if let Some(origin) = parts.headers.get(header::ORIGIN) {
            headers.insert(header::ORIGIN, origin.clone());
        }
        // A privileged path-mode request is not an app cookie jar. Only the
        // dedicated host has passed the exact machine/mount app-access check.
        if host_mode {
            proxy::app_socket_headers(&parts.headers, headers);
        }
        let connector = state.peer_ws_connector();
        #[cfg(feature = "private-route")]
        let connector = if prefix != "proxy" {
            if !launches::same_route(&state, &node, &peer) {
                return StatusCode::PRECONDITION_FAILED.into_response();
            }
            match connector {
                Some(connector) => Some(connector),
                None => match crate::update::hub_tls() {
                    Ok(tls) => Some(tokio_tungstenite::Connector::Rustls(Arc::new(tls))),
                    Err(_) => return StatusCode::BAD_GATEWAY.into_response(),
                },
            }
        } else {
            connector
        };
        return websocket_upgrade(
            (ws, parts.headers),
            upstream,
            connector,
            None,
            destination,
            None,
        )
        .await;
    }
    let query = request
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let target = format!(
        "{}/api/v1/peer/{prefix}/{}/{}{}",
        peer_url.trim_end_matches('/'),
        mount,
        raw_rest.trim_start_matches('/'),
        query
    );
    let (mut parts, body) = request.into_parts();
    crate::proxy::strip_session_cookie(&mut parts.headers);
    if parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > 64 * 1024 * 1024)
    {
        return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response();
    }
    let mut builder = state.client.request(parts.method, target);
    for (name, value) in parts.headers.iter() {
        if matches!(
            name.as_str().to_ascii_lowercase().as_str(),
            "host"
                | "connection"
                | "content-length"
                | "upgrade"
                | "transfer-encoding"
                | "x-orqella-admin-token"
                | "x-orqella-bootstrap"
                | "x-orqella-bridge-token"
                | "x-orqella-peer-token"
                | "x-orqella-private-target"
                | "x-orqella-fleet-node"
                | "x-orqella-fleet-login"
                | "x-orqella-app-mode"
                | "x-orqella-app-handoff"
        ) {
            continue;
        }
        builder = builder.header(name, value);
    }
    builder = builder
        .header("X-Orqella-Peer-Token", &peer.token)
        .header("X-Orqella-App-Mode", "1");
    if parts.extensions.get::<proxy::AppHandoff>().is_some() {
        builder = builder.header("X-Orqella-App-Handoff", "1");
    }
    let send = builder
        .body(reqwest::Body::wrap_stream(proxy::limited_body(body)))
        .send();
    let upstream = match tokio::select! {
        biased;
        _ = access_revoked(crate::pairing::current_access()) => return StatusCode::FORBIDDEN.into_response(),
        _ = access_revoked(destination.clone().map(AccessLease::Peer)) => return StatusCode::FORBIDDEN.into_response(),
        result = send => result,
    } {
        Ok(response) => response,
        Err(_) => return (StatusCode::BAD_GATEWAY, "remote proxy failed").into_response(),
    };
    let status = upstream.status();
    let headers = upstream.headers().clone();
    let stream = upstream
        .bytes_stream()
        .map(|result| result.map_err(std::io::Error::other));
    let mut response = Response::builder().status(status.as_u16());
    for (name, value) in headers.iter() {
        if matches!(
            name.as_str().to_ascii_lowercase().as_str(),
            "connection" | "transfer-encoding" | "upgrade"
        ) {
            continue;
        }
        if name == header::SET_COOKIE && !crate::proxy::set_cookie_allowed(value) {
            continue;
        }
        response = response.header(name, value);
    }
    guard_stream(
        response
            .body(Body::from_stream(stream))
            .unwrap_or_else(|_| {
                (StatusCode::BAD_GATEWAY, "could not build response").into_response()
            }),
        destination.map(AccessLease::Peer),
    )
}
