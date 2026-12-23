use super::*;

// Never pass the transport's headers (including Serve or ambient browser
// cookies) to the application router. A WebSocket needs its original upgrade.
fn clear(req: &mut Request<Body>, socket: bool) {
    let old = std::mem::take(req.headers_mut());
    if socket {
        for name in [
            header::CONNECTION,
            header::UPGRADE,
            header::SEC_WEBSOCKET_KEY,
            header::SEC_WEBSOCKET_VERSION,
        ] {
            if let Some(value) = old.get(&name) {
                req.headers_mut().insert(name, value.clone());
            }
        }
    }
}

fn clean(uri: &Uri) -> Option<String> {
    let path = percent_encoding::percent_decode_str(uri.path())
        .decode_utf8()
        .ok()?;
    if uri.authority().is_some()
        || uri.scheme().is_some()
        || !path.starts_with('/')
        || path.starts_with("//")
        || (path.starts_with("/__orqella") && path != "/__orqella/session")
        || proxy::safe_rest(&path).is_none()
        || url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
            .any(|(k, _)| k == CODE)
    {
        return None;
    }
    Some(path.into_owned())
}

async fn page(
    router: Router,
    mut req: Request<Body>,
    page: &pages::Page,
    lease: AccessLease,
) -> Option<Response> {
    req.extensions_mut()
        .insert(pages::Direct(page.with_owner(lease.clone()), false));
    tokio::select! {
        biased;
        _ = lease.revoked()=>None,
        r=router.oneshot(req)=>r.ok(),
    }
}

pub(super) async fn send(
    state: Arc<AppState>,
    router: Router,
    mut req: Request<Body>,
    route: Route,
    op: Operation,
) -> Option<Response> {
    let socket = op.method == "WS";
    let uri = op.path.parse::<Uri>().ok()?;
    let path = clean(&uri)?;
    let method = if socket {
        Method::GET
    } else {
        op.method.parse().ok()?
    };
    if !matches!(
        method,
        Method::GET
            | Method::HEAD
            | Method::POST
            | Method::PUT
            | Method::DELETE
            | Method::PATCH
            | Method::OPTIONS
    ) {
        return None;
    }
    *req.method_mut() = method;
    *req.uri_mut() = uri;
    // The outer Origin has already been matched against the signed icon.
    let origin = req.headers().get(header::ORIGIN)?.clone();
    clear(&mut req, socket);
    for (name, value) in op.headers {
        // These are credentials supplied by the app inside the signed
        // request, never the transport's own Authorization or Cookie header.
        let app_header = matches!(route.target, TargetKind::App(..))
            && !socket
            && (name == "comfy-user" || (name == "authorization" && value.starts_with("Bearer ")));
        let view = name == "x-orqella-view"
            && matches!(route.target, TargetKind::Module(..))
            && is_hex(&value, 32);
        if !app_header
            && !view
            && !matches!(
                name.as_str(),
                "accept"
                    | "content-type"
                    | "range"
                    | "last-event-id"
                    | "if-match"
                    | "if-none-match"
                    | "if-modified-since"
                    | "x-orqella"
                    | "x-orqella-session-revision"
                    | "x-requested-with"
                    | "x-csrf-token"
                    | "x-xsrf-token"
            )
        {
            return None;
        }
        req.headers_mut().insert(
            header::HeaderName::from_bytes(name.as_bytes()).ok()?,
            value.parse().ok()?,
        );
    }
    let mut resp = match route.target {
        TargetKind::Module(p) => {
            if socket || path.starts_with("/m/") || path.starts_with("/n/") {
                return None;
            }
            page(router, req, &p, route.lease).await?
        }
        TargetKind::App(config, jar) => {
            let lease = route.lease;
            // The setup-provisioned OpenCode server rejects session cookies
            // from an icon Origin. Match the native app proxy only after
            // admission. Never mutate the stored mount or its icon binding.
            let editor = crate::setup::is_opencode_surface(&config);
            if editor {
                req.extensions_mut().insert(proxy::HomeEditor);
            }
            req.headers_mut().insert(header::ORIGIN, origin.clone());
            req.headers_mut()
                .insert(header::HOST, config.host.as_ref()?.parse().ok()?);
            if socket && !op.protocols.is_empty() {
                req.headers_mut().insert(
                    header::SEC_WEBSOCKET_PROTOCOL,
                    op.protocols.join(", ").parse().ok()?,
                );
            }
            let cookie_path = req.uri().path().to_owned();
            jar.apply(&cookie_path, req.headers_mut());
            *req.uri_mut() = format!("/p/{}{}", config.id, req.uri()).parse().ok()?;
            let mut res = tokio::select! {
                biased;
                _=lease.clone().revoked()=>return None,
                res=crate::pairing::REQUEST_ACCESS.scope(Some(lease.clone()),proxy::handle_config(state.clone(),config,path.clone(),req))=>res
            };
            if editor {
                login::observe(&state, origin.to_str().ok()?, &lease, &res)?;
            }
            if socket {
                if res.status() != StatusCode::SWITCHING_PROTOCOLS {
                    return None;
                }
                if op.protocols.is_empty() {
                    res.headers_mut().insert(
                        header::SEC_WEBSOCKET_PROTOCOL,
                        HeaderValue::from_static("oq-link"),
                    );
                }
                return Some(res);
            }
            if !lease.valid() {
                return None;
            }
            jar.update(&cookie_path, res.headers());
            guard_stream(res, Some(lease))
        }
    };
    let mut headers = Vec::new();
    for (name, v) in resp.headers() {
        if matches!(
            name.as_str(),
            "content-type"
                | "content-range"
                | "content-disposition"
                | "accept-ranges"
                | "location"
                | "etag"
                | "last-modified"
                | "content-security-policy"
                | "content-security-policy-report-only"
                | "permissions-policy"
                | "x-frame-options"
                | "x-content-type-options"
                | "cross-origin-opener-policy"
                | "cross-origin-embedder-policy"
                | "cross-origin-resource-policy"
                | "referrer-policy"
                | "retry-after"
        ) {
            headers.push((name.as_str(), v.to_str().ok()?));
        }
    }
    let meta = B64.encode(
        serde_json::to_vec(
            &json!({"status":resp.status().as_u16(),"headers":headers,"assets":route.assets}),
        )
        .ok()?,
    );
    if meta.len() > 32768 {
        return None;
    }
    resp.headers_mut().clear();
    let h = resp.headers_mut();
    h.insert(META, meta.parse().ok()?);
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'; frame-ancestors 'none'"),
    );
    *resp.status_mut() = StatusCode::OK;
    Some(resp)
}

// The Kit and SDK require /m/<id>/ to remain the leading path. Only
// read-only module resources can use this capability, never app or RPC data.
pub(super) fn resource(path: &str) -> Option<(&str, String)> {
    let (prefix, rest) = path.split_once("/~oq-link-")?;
    if prefix != "/assets" && !prefix.starts_with("/m/") && !prefix.starts_with("/n/") {
        return None;
    }
    let (key, suffix) = rest.split_once('/')?;
    is_hex(key, 32).then(|| (key, format!("{prefix}/{suffix}")))
}

pub(super) async fn resource_response(
    mut req: Request<Body>,
    router: Router,
    route: Route,
    inner: String,
) -> Option<Response> {
    let TargetKind::Module(p) = route.target else {
        return None;
    };
    let (root, card) = if matches!(inner.as_str(), "/assets/module.css" | "/assets/theme.css") {
        ("/assets/".to_owned(), false)
    } else {
        p.resource_root(&inner)?
    };
    let mut inner = inner;
    let mut view = None;
    if let Some(rest) = inner
        .strip_prefix(&root)
        .and_then(|p| p.strip_prefix("~oq-view-"))
    {
        let (token, suffix) = rest.split_once('/')?;
        if !is_hex(token, 32) {
            return None;
        }
        view = Some(token.to_string());
        inner = format!("{root}{suffix}");
    }
    let socket = req.headers().contains_key(header::UPGRADE);
    if !matches!(*req.method(), Method::GET | Method::HEAD)
        || socket != module_websocket_path(&inner)
        || req
            .headers()
            .get("sec-fetch-dest")
            .is_some_and(|v| v == "serviceworker" || v == "worker" || v == "sharedworker")
    {
        return None;
    }
    let query = req.uri().query().map_or(String::new(), |q| format!("?{q}"));
    let uri = format!("{inner}{query}").parse().ok()?;
    let decoded = clean(&uri)?;
    if decoded.strip_prefix(&root).is_some_and(|s| {
        s == "settings" || (!card && s == "overview") || s.starts_with("~oq-link-")
    }) {
        return None;
    }
    let range = req.headers().get(header::RANGE).cloned();
    let protocols = req.headers().get(header::SEC_WEBSOCKET_PROTOCOL).cloned();
    clear(&mut req, socket);
    if let Some(token) = &view {
        req.headers_mut()
            .insert("x-orqella-view", token.parse().ok()?);
    }
    if let Some(range) = range {
        req.headers_mut().insert(header::RANGE, range);
    }
    if socket && let Some(protocols) = protocols {
        req.headers_mut()
            .insert(header::SEC_WEBSOCKET_PROTOCOL, protocols);
    }
    *req.uri_mut() = uri;
    let mut r = page(router, req, &p, route.lease).await?;
    if socket {
        return Some(r);
    }
    r.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if r.headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"text/html"))
    {
        let policy = r
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)?
            .to_str()
            .ok()?;
        if !policy.starts_with("sandbox ")
            || policy.to_ascii_lowercase().contains("allow-same-origin")
        {
            return None;
        }
        let data = axum::body::to_bytes(std::mem::take(r.body_mut()), 17 << 20)
            .await
            .ok()?;
        let mut html = String::from_utf8(data.to_vec()).ok()?;
        for attr in ["href", "src", "poster"] {
            for q in ["\"", "'"] {
                for prefix in [root.as_str(), "/assets/"] {
                    let search = format!("{attr}={q}{prefix}");
                    let suffix = view
                        .as_ref()
                        .filter(|_| prefix == root)
                        .map(|token| format!("~oq-view-{token}/"))
                        .unwrap_or_default();
                    html = html.replace(
                        &search,
                        &format!("{search}~oq-link-{}/{suffix}", route.assets),
                    );
                }
            }
        }
        r.headers_mut().remove(header::CONTENT_LENGTH);
        *r.body_mut() = Body::from(html);
    } else {
        r.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox; default-src 'none'"),
        );
    }
    Some(r)
}
