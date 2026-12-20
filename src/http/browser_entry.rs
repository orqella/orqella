//! A Serve bookmark on the hub itself is an entry point, not a second
//! dashboard. Only the daemon handles the transition, before loading a
//! product, module or app. Never redirect an in-flight application request.
use super::*;
use crate::{fleet::ServeRequest, tailnet::TailnetIdentity};
use std::{collections::HashMap, time::Instant};

pub(crate) type Entries = HashMap<String, Entry>;

pub(crate) struct Entry {
    until: Instant,
    login: String,
    node: String,
    serve: String,
    probe: Option<String>,
    answer: String,
    source: Option<AccessLease>,
}

fn available(state: &AppState) -> bool {
    let config = state.config();
    config.server.dashboard
        && !config.server.allow_remote
        && config.canonical_host() == "orqella.localhost"
        && config.tailnet.enabled
        && config.tailnet.browser_control
}

// This is only a routing hint. The subsequent marked POST must pass the
// existing Serve policy, reconnect checks and a fresh whois for Self.
fn local_source(state: &AppState, headers: &HeaderMap) -> Option<String> {
    if !request_is_https(headers)
        || headers.contains_key("tailscale-funnel-request")
        || headers.contains_key("x-orqella-shell-client")
        || !available(state)
    {
        return None;
    }
    let serve = format!("https://{}", headers.get(header::HOST)?.to_str().ok()?);
    if !state.tailnet_origin_allowed(&serve) {
        return None;
    }
    let request = ServeRequest::from_headers(headers).ok()?;
    let status = state.tailnet_status();
    (status.running
        && !status.node_id.is_empty()
        && status.ips.contains(&request.source_ip)
        && !request.login.is_empty())
    .then_some(serve)
}

fn local_query(query: &str) -> bool {
    if let Some(id) = query.strip_prefix("module=") {
        return util::validate_module_id(id).is_ok();
    }
    let mut fields = std::collections::HashSet::new();
    query.split('&').all(|pair| {
        pair.split_once('=').is_some_and(|(key, id)| {
            matches!(key, "focus" | "focusNode" | "focusHub")
                && fields.insert(key)
                && util::validate_module_id(id).is_ok()
        })
    }) && fields.contains("focus")
        && (!fields.contains("focusNode") || fields.contains("focusHub"))
}

pub(super) fn prefer_local(state: &AppState, headers: &HeaderMap, uri: &Uri) -> bool {
    headers
        .get("sec-fetch-dest")
        .is_some_and(|v| v == "document")
        && uri.query().is_none_or(local_query)
        && local_source(state, headers).is_some()
}

#[test]
fn local_entry_only_for_unambiguous_page_targets() {
    assert!(local_query("module=files"));
    assert!(local_query("focus=terminal&focusNode=peer&focusHub=desk"));
    for query in [
        "focus=files&focus=terminal",
        "focus=files&focusNode=peer",
        "focus=files&path=folder",
        "focus=files&module=terminal",
        "focus=files%2fadmin",
        "focus=files&direct=1",
        "focusHub=desk",
    ] {
        assert!(!local_query(query));
    }
}

pub(super) fn issue(state: &AppState, headers: &HeaderMap, identity: &TailnetIdentity) -> Response {
    let Some(serve) = local_source(state, headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if headers
        .get(header::ORIGIN)
        .is_none_or(|origin| origin != serve.as_str())
        || identity.node_id != state.tailnet_status().node_id
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let source = cookie_value(headers, "orqella_session").and_then(|s| state.session_grant(s));
    let mut entries = state.browser_entries.lock().expect("browser entries");
    let now = Instant::now();
    entries.retain(|_, entry| entry.until > now);
    if entries.len() >= 128 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let random = || uuid::Uuid::new_v4().simple().to_string();
    let (code, probe, answer) = (random(), random(), random());
    entries.insert(
        code.clone(),
        Entry {
            until: now + Duration::from_secs(15),
            login: identity.login_name.clone(),
            node: identity.node_id.clone(),
            serve,
            probe: Some(probe.clone()),
            answer: answer.clone(),
            source,
        },
    );
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "origin": state.config().origin(), "code": code, "probe": probe, "answer": answer
        })),
    )
        .into_response()
}

// Only the public challenge crosses to loopback before the browser has
// verified the listener. Neither the challenge nor its answer can sign in.
pub(super) async fn probe(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(id) = local_post(&state, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let mut entries = state.browser_entries.lock().expect("browser entries");
    let Some(entry) = entries
        .values_mut()
        .find(|e| e.probe.as_deref() == Some(id) && e.until > Instant::now())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    entry.probe = None;
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"origin": entry.serve, "answer": std::mem::take(&mut entry.answer)})),
    )
        .into_response()
}

fn canonical(state: &AppState, headers: &HeaderMap) -> bool {
    available(state)
        && headers.get(header::HOST).and_then(|v| v.to_str().ok())
            == state.config().origin().strip_prefix("http://")
        && ![
            "forwarded",
            "x-forwarded-for",
            "x-forwarded-proto",
            "tailscale-user-login",
        ]
        .iter()
        .any(|name| headers.contains_key(*name))
}

fn local_post<'a>(state: &AppState, headers: &'a HeaderMap) -> Option<&'a str> {
    if !canonical(state, headers)
        || headers
            .get(header::ORIGIN)
            .is_none_or(|v| v != state.config().origin().as_str())
        || headers.get("x-orqella").is_none_or(|v| v != "1")
    {
        return None;
    }
    headers.get("x-orqella-local-entry")?.to_str().ok()
}

pub(super) async fn redeem(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(code) = local_post(&state, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let _direct = state.tailnet_lock.lock().await;
    state.refresh_shell_sessions();
    let entry = state
        .browser_entries
        .lock()
        .expect("browser entries")
        .remove(code);
    let Some(entry) = entry.filter(|e| {
        e.until > Instant::now()
            && e.probe.is_none()
            && e.source.as_ref().is_none_or(AccessLease::valid)
            && state.tailnet_origin_allowed(&e.serve)
            && state.tailnet_status().node_id == e.node
            && crate::tailnet::browser_identity_allowed(&state.config().tailnet, &e.login)
    }) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    // Never replace a live local session (including its shell approvals),
    // or silently unlock a browser signed out by approval withdrawal.
    let cookie = cookie_value(&headers, "orqella_session");
    if cookie.is_some_and(|s| state.session_valid(s)) {
        return StatusCode::NO_CONTENT.into_response();
    }
    if !state.confirm_serve(cookie, None) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    state.audit("session.local_serve_unlock", json!({"node_id": entry.node}));
    shell::session_response(
        state.issue_serve_session(&entry.login),
        &headers,
        json!({"ok": true}),
    )
}

pub(super) async fn landing(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !canonical(&state, &headers) && local_source(&state, &headers).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    page()
}

pub(super) fn page() -> Response {
    ([
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"),
    ], Html(r#"<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1">
        <title>Opening Orqella</title><style>:root{color-scheme:light dark;font:100%/1.5 system-ui}main{max-width:32rem;margin:12vh auto;padding:1rem}</style>
        <main><p role="status">Opening your local dashboard…</p><a hidden>Continue over Tailscale</a></main>
        <script src="/__orqella/local.js"></script>"#)).into_response()
}

pub(super) async fn script() -> Response {
    shell_control::js(include_str!("../assets/local.js"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn entry_requires_self_and_is_single_use_on_the_exact_local_origin() {
        let root = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.tailnet.enabled = true;
        config.server.port = 19477;
        let manager = crate::tailnet::TailnetManager::fixture(
            config.tailnet.clone(),
            json!({
                "BackendState":"Running", "Self":{"ID":"desk", "DNSName":"desk.example.ts.net.",
                "TailscaleIPs":["100.64.0.9"]}
            }),
        );
        let state = AppState::new(Paths::from_root(root.path()).unwrap(), config)
            .await
            .unwrap();
        *state.tailnet.write().unwrap() = Some(manager);
        state.set_tailnet_endpoints(
            Some("desk.example.ts.net"),
            Some("https://desk.example.ts.net:9443"),
        );
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "desk.example.ts.net:9443".parse().unwrap());
        headers.insert(
            header::ORIGIN,
            "https://desk.example.ts.net:9443".parse().unwrap(),
        );
        headers.insert("sec-fetch-dest", "document".parse().unwrap());
        headers.insert("x-forwarded-proto", "https".parse().unwrap());
        headers.insert(
            "tailscale-user-login",
            "owner@example.test".parse().unwrap(),
        );
        headers.insert(
            "x-forwarded-for",
            "100.64.0.9, 100.64.0.10".parse().unwrap(),
        );
        let root = Uri::from_static("/");
        assert!(!prefer_local(&state, &headers, &root));
        headers.insert("x-forwarded-for", "100.64.0.9".parse().unwrap());
        assert!(prefer_local(&state, &headers, &root));
        assert!(!prefer_local(
            &state,
            &headers,
            &Uri::from_static("/?direct=1")
        ));
        headers.insert(
            "x-orqella-shell-client",
            "connect-shared-origin".parse().unwrap(),
        );
        assert!(!prefer_local(&state, &headers, &root));
        headers.remove("x-orqella-shell-client");
        let mut identity = TailnetIdentity {
            node_id: "another".into(),
            login_name: "owner@example.test".into(),
            ..Default::default()
        };
        assert_eq!(
            issue(&state, &headers, &identity).status(),
            StatusCode::FORBIDDEN
        );
        identity.node_id = "desk".into();
        let source = state.issue_session(None);
        headers.insert(
            header::COOKIE,
            format!("orqella_session={source}").parse().unwrap(),
        );
        let mint = || async {
            let response = issue(&state, &headers, &identity);
            assert!(!response.headers().contains_key(header::SET_COOKIE));
            let body = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["origin"], "http://orqella.localhost:19477");
            value
        };
        let mut local = HeaderMap::new();
        local.insert(header::HOST, "orqella.localhost:19477".parse().unwrap());
        local.insert(
            header::ORIGIN,
            "http://orqella.localhost:19477".parse().unwrap(),
        );
        local.insert("x-orqella", "1".parse().unwrap());
        let claim = |h| redeem(State(state.clone()), h);
        let key = |v: &Value| HeaderValue::from_str(v["code"].as_str().unwrap()).unwrap();
        local.insert("x-orqella-local-entry", key(&mint().await));
        assert_eq!(
            claim(local.clone()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let base = local.clone();
        let verified = || async {
            let entry = mint().await;
            let mut h = base.clone();
            h.insert(
                "x-orqella-local-entry",
                entry["probe"].as_str().unwrap().parse().unwrap(),
            );
            let check = |h| probe(State(state.clone()), h);
            assert_eq!(check(headers.clone()).await.status(), StatusCode::FORBIDDEN);
            let res = check(h.clone()).await;
            let body = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
            let reply: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(reply["answer"], entry["answer"]);
            assert_eq!(reply["origin"], "https://desk.example.ts.net:9443");
            assert_eq!(check(h).await.status(), StatusCode::NOT_FOUND);
            key(&entry)
        };
        local.insert("x-orqella-local-entry", verified().await);
        for (key, value) in [
            ("host", "127.0.0.1:19477"),
            ("origin", "http://demo.orqella.localhost:19477"),
            ("x-forwarded-for", "100.64.0.9"),
            ("x-orqella", "0"),
        ] {
            let mut invalid = local.clone();
            invalid.insert(key, value.parse().unwrap());
            assert_eq!(claim(invalid).await.status(), StatusCode::FORBIDDEN);
        }
        let success = claim(local.clone()).await;
        assert_eq!(success.status(), StatusCode::OK);
        assert_eq!(
            claim(local.clone()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let cookie = success.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        local.insert(header::COOKIE, cookie.parse().unwrap());
        local.insert("x-orqella-local-entry", verified().await);
        assert_eq!(claim(local.clone()).await.status(), StatusCode::NO_CONTENT);
        local.insert("x-orqella-local-entry", verified().await);
        state.end_session(state.session_grant(&source).unwrap().id());
        assert_eq!(
            claim(local.clone()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        local.insert("x-orqella-local-entry", verified().await);
        state.set_tailnet_endpoints(None, None);
        state.set_tailnet_endpoints(
            Some("desk.example.ts.net"),
            Some("https://desk.example.ts.net:9443"),
        );
        assert_eq!(claim(local).await.status(), StatusCode::UNAUTHORIZED);
    }
}
