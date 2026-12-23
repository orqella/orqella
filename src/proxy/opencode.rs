//! Adapt OpenCode's JSON pairing response to the existing isolated app
//! cookie and Home Screen login contract. No daemon-wide login or retry.
use super::*;
use base64::Engine;

const PREFIX: &str = "opencode_session_";
const FORMAT: &str = "oq2.";

fn port(config: &ProxyConfig) -> Option<u16> {
    if !crate::setup::is_opencode_surface(config) {
        return None;
    }
    config
        .base_url
        .strip_prefix("http://127.0.0.1:")?
        .parse()
        .ok()
}

pub(super) fn handoff(
    parts: &axum::http::request::Parts,
    config: &ProxyConfig,
    rest: &str,
) -> Option<u16> {
    parts.extensions.get::<AppHandoff>()?;
    let code = rest.strip_prefix("auth/connect/")?;
    if parts.method != axum::http::Method::GET
        || parts.uri.query().is_some()
        || code.is_empty()
        || !code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    port(config)
}

pub(super) fn json_session(status: StatusCode, headers: &HeaderMap) -> bool {
    status == StatusCode::OK
        && headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
}

fn valid(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 3072
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(super) fn pairing_cookie(port: u16, body: &[u8], headers: &HeaderMap) -> Option<HeaderValue> {
    #[derive(serde::Deserialize)]
    struct PairingSession {
        token: String,
    }
    let PairingSession { token } = serde_json::from_slice(body).ok()?;
    if !valid(&token) {
        return None;
    }
    let policy = crate::http::app_access::cookie_policy(headers);
    let mut cookie = HeaderValue::from_str(&format!(
        "{PREFIX}{port}={FORMAT}{token}; Path=/; HttpOnly; {policy}"
    ))
    .ok()?;
    cookie.set_sensitive(true);
    Some(cookie)
}

// Strip the envelope even on assets, sockets, or a reconfigured destination.
// A login must be unambiguous, for this exact service, and cannot replace
// an explicit Authorization header supplied by the app.
pub(super) fn prepare(config: &ProxyConfig, rest: &str, headers: &mut HeaderMap) {
    if !headers
        .get_all(header::COOKIE)
        .iter()
        .any(|h| h.to_str().is_ok_and(|s| s.contains(PREFIX)))
    {
        return;
    }
    let values = headers
        .get_all(header::COOKIE)
        .iter()
        .cloned()
        .collect::<Vec<_>>();
    headers.remove(header::COOKIE);
    let mut logins = Vec::new();
    for value in &values {
        let Ok(text) = value.to_str() else { continue };
        let mut keep = Vec::new();
        for pair in text.split(';').map(str::trim) {
            if let Some((number, token)) = pair.strip_prefix(PREFIX).and_then(|s| s.split_once('='))
            {
                logins.push((number, token));
                if token.starts_with(FORMAT) {
                    continue;
                }
            }
            keep.push(pair);
        }
        if !keep.is_empty()
            && let Ok(cookie) = HeaderValue::from_str(&keep.join("; "))
        {
            headers.append(header::COOKIE, cookie);
        }
    }
    let [(number, value)] = logins.as_slice() else {
        return;
    };
    let Some(token) = value.strip_prefix(FORMAT) else {
        return;
    };
    if !rest.starts_with("api/")
        || headers.contains_key(header::UPGRADE)
        || headers.contains_key(header::AUTHORIZATION)
        || headers
            .get("sec-fetch-site")
            .is_some_and(|site| site != "same-origin")
        || !valid(token)
        || !port(config).is_some_and(|p| p.to_string() == *number)
    {
        return;
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("opencode:{token}"));
    if let Ok(mut auth) = HeaderValue::from_str(&format!("Basic {encoded}")) {
        auth.set_sensitive(true);
        headers.insert(header::AUTHORIZATION, auth);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> ProxyConfig {
        ProxyConfig {
            id: "opencode".into(),
            title: "OpenCode".into(),
            base_url: "http://127.0.0.1:49374".into(),
            host: Some("opencode.orqella.localhost".into()),
            websocket: true,
            frame: false,
            rewrite_origin: false,
        }
    }

    #[test]
    fn only_expected_pairing_navigation_negotiates_json() {
        let path = "auth/connect/test-code";
        let (mut parts, _) = Request::get("/").body(()).unwrap().into_parts();
        let mut app = editor();
        assert_eq!(handoff(&parts, &app, path), None);
        parts.extensions.insert(AppHandoff);
        assert_eq!(handoff(&parts, &app, path), Some(49374));
        for other in [
            "auth/connect/",
            "auth/connect/a/b",
            "auth/connect/a%2Fb",
            "api/pair",
        ] {
            assert_eq!(handoff(&parts, &app, other), None);
        }
        parts.uri = "/?extra".parse().unwrap();
        assert_eq!(handoff(&parts, &app, path), None);
        parts.uri = "/".parse().unwrap();
        app.host = Some("different.orqella.localhost".into());
        assert_eq!(handoff(&parts, &app, path), None);
        for body in [
            r#"{"token":"bad; Path=/"}"#,
            r#"{"token":""}"#,
            r#"{"token":"a","token":"b"}"#,
        ] {
            assert!(pairing_cookie(49374, body.as_bytes(), &parts.headers).is_none());
        }
    }

    #[test]
    fn session_matches_the_grants_storage_partition() {
        let cookie = |headers: &HeaderMap| {
            pairing_cookie(49374, br#"{"token":"fixture"}"#, headers).unwrap()
        };
        let mut headers = HeaderMap::new();
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert_eq!(
            cookie(&headers),
            "opencode_session_49374=oq2.fixture; Path=/; HttpOnly; SameSite=Lax"
        );
        headers.insert("sec-fetch-dest", HeaderValue::from_static("iframe"));
        assert_eq!(
            cookie(&headers),
            "opencode_session_49374=oq2.fixture; Path=/; HttpOnly; SameSite=None; Secure; Partitioned"
        );
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-site"));
        assert_eq!(
            cookie(&headers),
            "opencode_session_49374=oq2.fixture; Path=/; HttpOnly; SameSite=Lax"
        );
    }

    #[test]
    fn app_session_is_private_to_the_matching_loopback_api() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            "theme=keep; opencode_session_49374=oq2.fixture"
                .parse()
                .unwrap(),
        );
        let app = editor();
        let mut other = app.clone();
        other.base_url = "http://127.0.0.1:49375".into();
        let mut custom = app.clone();
        custom.frame = true;
        for (config, path, name, value) in [
            (&app, "boot.js", "accept", "*/*"),
            (&other, "api/info", "accept", "*/*"),
            (&custom, "api/info", "accept", "*/*"),
            (&app, "api/info", "sec-fetch-site", "same-site"),
            (&app, "api/info", "upgrade", "websocket"),
            (
                &app,
                "api/info",
                "cookie",
                "opencode_session_49374=oq2.other",
            ),
            (&app, "api/info", "authorization", "Bearer explicit"),
        ] {
            let mut request = headers.clone();
            request.append(name, value.parse().unwrap());
            prepare(config, path, &mut request);
            assert_eq!(
                request
                    .get(header::AUTHORIZATION)
                    .map(|v| v.to_str().unwrap()),
                (name == "authorization").then_some(value)
            );
            assert_eq!(request.get_all(header::COOKIE).iter().count(), 1);
            assert_eq!(request[header::COOKIE], "theme=keep");
        }
        prepare(&app, "api/session", &mut headers);
        assert!(headers[header::AUTHORIZATION].is_sensitive());
        assert_eq!(headers[header::COOKIE], "theme=keep");
    }
}
