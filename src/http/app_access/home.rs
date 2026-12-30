//! Optional system-Tailscale Home Screen apps. Dedicated service hosts
//! terminate here before the dashboard router. No privileged browser login.
use super::*;
use crate::config::HomeApp;
use crate::tailnet::TailnetIdentity;
use proxy::HOME_COOKIE;

#[cfg(test)]
mod tests;

const ROOT: &str = "/__orqella_home/";
// Serve selects the backend by TLS SNI but preserves the client's HTTP Host.
// The service backend must prepend this path, even for an unexpected Host.
const INGRESS: &str = "/__orqella_home_service/";

pub(crate) struct Connection {
    generation: uuid::Uuid,
    route: HomeApp,
    login: String,
    grant: String,
    pin: String,
    attempts: u8,
    until: Instant,
    token: Option<String>,
    live: tokio::sync::watch::Sender<()>,
}

pub(in crate::http) fn reserved(state: &AppState, request: &Request<Body>) -> bool {
    request.uri().path().starts_with(INGRESS)
        || host_name(request.headers()).is_some_and(|host| {
            state
                .config()
                .tailnet
                .home_apps
                .iter()
                .any(|app| app.host.eq_ignore_ascii_case(host))
        })
}

// The operator must provision HTTPS for a *different hostname*, never
// just a second port on the hub (cookies ignore port numbers).
pub(super) fn route(state: &AppState, mount: &str, app_host: &str) -> Option<HomeApp> {
    let config = state.config();
    let routes = &config.tailnet.home_apps;
    let app = routes.iter().find(|r| r.mount == mount)?;
    if let Some(module) = &app.module {
        if util::validate_module_id(module).is_err()
            || !app_host.is_empty()
            || !app.app_host.is_empty()
            || !app.upstream.is_empty()
            || config.proxy(mount).is_some()
            || routes
                .iter()
                .filter(|r| r.module.as_ref() == Some(module))
                .count()
                != 1
        {
            return None;
        }
    } else {
        let proxy = config.proxy(mount)?;
        let upstream = url::Url::parse(&app.upstream).ok()?;
        if !matches!(upstream.scheme(), "http" | "https")
            || !upstream.username().is_empty()
            || upstream.password().is_some()
            || upstream.query().is_some()
            || upstream.fragment().is_some()
            || proxy.host.as_deref() != Some(app_host)
            || app.app_host != app_host
            || proxy.base_url != app.upstream
        {
            return None;
        }
    }
    let (label, suffix) = app.host.split_once('.')?;
    let hosts = state.tailnet_hosts.read().expect("tailnet hosts");
    if !config.tailnet.enabled
        || !config.tailnet.browser_control
        || config.server.allow_remote
        || !config.server.dashboard
        || !valid_host_label(mount)
        || !valid_host_label(label)
        || label.len() > 63
        || label.contains('_')
        || label.starts_with('-')
        || label.ends_with('-')
        || !suffix.ends_with(".ts.net")
        || app.host != app.host.to_ascii_lowercase()
        || !hosts
            .iter()
            .any(|hub| hub.split_once('.').is_some_and(|(_, s)| s == suffix))
        || hosts.contains(&app.host)
        || app.host == config.canonical_host()
        || config.proxy.iter().any(|p| {
            p.host
                .as_ref()
                .is_some_and(|h| h.eq_ignore_ascii_case(&app.host))
        })
        || routes
            .iter()
            .filter(|r| r.mount == mount || r.host.eq_ignore_ascii_case(&app.host))
            .count()
            != 1
        || config.machine_id.is_empty()
        || app.machine_id != config.machine_id
    {
        return None;
    }
    Some(app.clone())
}

pub(super) fn page_route(state: &AppState, module: &str) -> Option<HomeApp> {
    let config = state.config();
    let binding = config
        .tailnet
        .home_apps
        .iter()
        .find(|a| a.module.as_deref() == Some(module))?;
    route(state, &binding.mount, "")
}

pub(super) async fn source(state: &AppState, headers: &HeaderMap) -> Option<TailnetIdentity> {
    // Each fresh verification runs whois. Bound the number of processes
    // even when an app fans out many requests over a single HTTP/2 session.
    static CHECKS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
    if !request_is_https(headers)
        || headers.contains_key("tailscale-funnel-request")
        || !headers.contains_key("tailscale-user-login")
        || !state.config().tailnet.enabled
    {
        return None;
    }
    let _permit = tokio::time::timeout(Duration::from_secs(5), CHECKS.acquire())
        .await
        .ok()?
        .ok()?;
    let identity = state.fleet_auth.verify_fresh(headers).await.ok()?;
    crate::tailnet::browser_identity_allowed(&state.config().tailnet, &identity.login_name)
        .then_some(identity)
}

fn owner(state: &AppState, access: &Access, route: &HomeApp, key: &str) -> Option<AccessLease> {
    if let Some(module) = &route.module {
        return access.pages.live.get(key)?.independent(state, module);
    }
    let grant = access.cookies.get(key)?;
    // A handoff must have been consumed by the dashboard confirmation.
    if !grant.confirmed || grant.machine != route.machine_id {
        return None;
    }
    let lease = grant.owner(
        state,
        &Target {
            #[cfg(feature = "private-route")]
            checked: None,
            host: route.app_host.clone(),
            mount: route.mount.clone(),
            node: "local".into(),
        },
    )?;
    // Native pairing leases carry additional device and destination checks;
    // do not exchange those for a different kind of identity.
    matches!(lease, AccessLease::Session { pair: None, .. }).then_some(lease)
}

#[derive(Clone)]
struct HomeDenied;

fn unavailable() -> Response {
    (
        StatusCode::FORBIDDEN,
        axum::Extension(HomeDenied),
        [(header::CACHE_CONTROL, "no-store")],
        "Open this app in Orqella using system Tailscale and pair it again.",
    )
        .into_response()
}

pub(in crate::http) async fn manage(
    state: Arc<AppState>,
    mount: &str,
    request: Request<Body>,
) -> Response {
    let headers = request.headers();
    let Some(host) = host_name(headers) else {
        return unavailable();
    };
    let Some(app) = route(&state, mount, host) else {
        return unavailable();
    };
    manage_route(&state, app, request).await
}

pub(super) async fn manage_page(
    state: Arc<AppState>,
    module: &str,
    request: Request<Body>,
) -> Response {
    let Some(app) = page_route(&state, module) else {
        return unavailable();
    };
    manage_route(&state, app, request).await
}

async fn manage_route(state: &AppState, app: HomeApp, request: Request<Body>) -> Response {
    let headers = request.headers();
    if request.method() != Method::POST
        || request.uri().query().is_some()
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key("sec-fetch-site")
        || headers.contains_key(header::UPGRADE)
    {
        return unavailable();
    }
    let Some(identity) = source(state, headers).await else {
        return unavailable();
    };
    let Some(key) = cookie_value(headers, COOKIE) else {
        return unavailable();
    };
    let action = headers
        .get("x-orqella-home")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    manage_verified(state, app, &identity, key, action)
}

fn manage_verified(
    state: &AppState,
    app: HomeApp,
    identity: &TailnetIdentity,
    key: &str,
    action: &str,
) -> Response {
    state.refresh_shell_sessions();
    let mut access = state.app_access.lock().expect("app grants");
    if route(state, &app.mount, &app.app_host).as_ref() != Some(&app)
        || !crate::tailnet::browser_identity_allowed(&state.config().tailnet, &identity.login_name)
        || owner(state, &access, &app, key).is_none()
    {
        return unavailable();
    }
    let slot = (app.host.clone(), identity.node_id.clone());
    let no_store = [(header::CACHE_CONTROL, "no-store")];
    if action == "stop" {
        access.homes.remove(&slot);
        return (no_store, Json(json!({"stopped":true}))).into_response();
    }
    let now = Instant::now();
    let Access {
        homes,
        cookies,
        pages,
        ..
    } = &mut *access;
    homes.retain(|_, h| {
        (h.token.is_some() || h.until > now)
            && match &h.route.module {
                Some(id) => pages
                    .live
                    .get(&h.grant)
                    .is_some_and(|p| p.independent(state, id).is_some()),
                None => cookies.get(&h.grant).is_some_and(|g| g.valid(state)),
            }
    });
    if action != "pair" || (homes.len() >= 1024 && !homes.contains_key(&slot)) {
        return unavailable();
    }
    let pin = format!("{:08}", rand::random::<u64>() % 100_000_000);
    let link = format!("https://{}{ROOT}", app.host);
    homes.insert(
        slot,
        Connection {
            generation: uuid::Uuid::new_v4(),
            route: app,
            login: identity.login_name.clone(),
            grant: key.to_owned(),
            pin: pin.clone(),
            attempts: 0,
            until: now + Duration::from_secs(300),
            token: None,
            live: tokio::sync::watch::channel(()).0,
        },
    );
    (no_store, Json(json!({"url":link, "code":pin}))).into_response()
}

pub(in crate::http) async fn serve(state: Arc<AppState>, request: Request<Body>) -> Response {
    // Stale app documents can still submit after revocation. Preserve the
    // upstream's own errors and never redirect a submission to the installer.
    let json = [header::CONTENT_TYPE, header::ACCEPT].iter().any(|key| {
        request.headers().get_all(key).iter().any(|v| {
            v.to_str().is_ok_and(|list| {
                list.split(',').any(|item| {
                    let mime = item.split(';').next().unwrap_or_default().trim();
                    mime.eq_ignore_ascii_case("application/json")
                        || mime.to_ascii_lowercase().ends_with("+json")
                })
            })
        })
    });
    let response = ingress(state, request).await;
    if json && response.extensions().get::<HomeDenied>().is_some() {
        return (
            StatusCode::FORBIDDEN,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"message": "Web app disconnected. Check system Tailscale and pair the independent app again in Orqella. Check the app before resending."})),
        )
            .into_response();
    }
    response
}

async fn ingress(state: Arc<AppState>, mut request: Request<Body>) -> Response {
    let headers = request.headers();
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return unavailable();
    };
    let host = host.strip_suffix(":443").unwrap_or(host);
    let Some(app) = state
        .config()
        .tailnet
        .home_apps
        .iter()
        .find(|a| a.host == host)
        .cloned()
    else {
        return unavailable();
    };
    if request.uri().authority().is_some()
        || route(&state, &app.mount, &app.app_host).as_ref() != Some(&app)
    {
        return unavailable();
    }
    let Some(uri) = request
        .uri()
        .path_and_query()
        .and_then(|p| p.as_str().strip_prefix(INGRESS))
        .and_then(|rest| rest.strip_prefix(&app.mount))
        .filter(|rest| rest.starts_with('/') && !rest.starts_with("//"))
        .and_then(|rest| rest.parse::<Uri>().ok())
    else {
        return unavailable();
    };
    let Some(identity) = source(&state, headers).await else {
        return unavailable();
    };
    *request.uri_mut() = uri;
    serve_verified(state, app, identity, request).await
}

async fn serve_verified(
    state: Arc<AppState>,
    app: HomeApp,
    identity: TailnetIdentity,
    mut request: Request<Body>,
) -> Response {
    let headers = request.headers();
    let Ok(path) = percent_encoding::percent_decode_str(request.uri().path()).decode_utf8() else {
        return unavailable();
    };
    let path = path.into_owned();
    let origin = format!("https://{}", app.host);
    let same = headers
        .get(header::ORIGIN)
        .is_some_and(|v| v == origin.as_str());
    let read = matches!(*request.method(), Method::GET | Method::HEAD)
        && !headers.contains_key(header::UPGRADE);
    let install = read && path == ROOT;
    // Opaque frames omit SameSite cookies. Match the daemon's public static
    // asset contract, but only behind this device's live pairing and whois.
    // HTML still needs the browser cookie; media and sockets require their
    // own capabilities and are scoped again by the page dispatcher.
    let asset = app.module.as_ref().is_some_and(|id| {
        let raw = request.uri().path();
        (read || (request.method() == Method::GET && module_websocket_path(raw)))
            && (raw.starts_with(&format!("/m/{id}/")) || raw.starts_with("/assets/"))
            && !module_document_path(raw)
            && headers.get(header::ORIGIN).is_none_or(|v| v == "null")
    });
    if route(&state, &app.mount, &app.app_host).as_ref() != Some(&app)
        || !crate::tailnet::browser_identity_allowed(&state.config().tailnet, &identity.login_name)
        || headers.contains_key("service-worker")
        || headers
            .get("sec-fetch-dest")
            .is_some_and(|v| v == "serviceworker")
        || (!install
            && !asset
            && ((!same && (!read || headers.contains_key(header::ORIGIN)))
                || headers
                    .get("sec-fetch-site")
                    .is_some_and(|v| v != "none" && v != "same-origin")))
        || !path.starts_with('/')
        || path.starts_with("//")
        || proxy::safe_rest(&path).is_none()
        || (path.starts_with(ROOT) && request.uri().path() != path)
        || request.uri().authority().is_some()
        || url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
            .any(|(k, _)| k == CODE)
    {
        return unavailable();
    }
    let pin = if path == format!("{ROOT}pair") {
        if request.method() != Method::POST
            || !headers
                .get(header::CONTENT_TYPE)
                .is_some_and(|v| v == "application/x-www-form-urlencoded")
        {
            return unavailable();
        }
        let Ok(data) = axum::body::to_bytes(std::mem::take(request.body_mut()), 128).await else {
            return unavailable();
        };
        Some(data)
    } else {
        None
    };
    state.refresh_shell_sessions();
    let slot = (app.host.clone(), identity.node_id);
    let (lease, page_grant) = {
        let mut access = state.app_access.lock().expect("app grants");
        let Some(home) = access.homes.get(&slot) else {
            return unavailable();
        };
        if home.route != app || !home.login.eq_ignore_ascii_case(&identity.login_name) {
            return unavailable();
        }
        let Some(mut lease) = owner(&state, &access, &app, &home.grant) else {
            return unavailable();
        };
        let page_grant = access.pages.live.get(&home.grant).cloned();
        let home = access.homes.get_mut(&slot).expect("slot held");
        if let Some(data) = pin {
            if home.attempts >= 5 || home.token.is_some() || home.until <= Instant::now() {
                return unavailable();
            }
            home.attempts += 1;
            if !constant_time_eq(
                data.strip_prefix(b"code=").unwrap_or_default(),
                home.pin.as_bytes(),
            ) {
                return unavailable();
            }
            home.pin.clear();
            let token = random();
            let AccessLease::Session { expires, .. } = &lease else {
                return unavailable();
            };
            let ttl = expires.saturating_duration_since(Instant::now()).as_secs();
            let cookie = format!(
                "{HOME_COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={ttl}"
            );
            home.token = Some(token);
            let mut response = redirect("/");
            response
                .headers_mut()
                .insert(header::SET_COOKIE, cookie.parse().expect("cookie"));
            return response;
        }
        let paired = home
            .token
            .as_ref()
            .zip(cookie_value(request.headers(), HOME_COOKIE))
            .is_some_and(|(expected, actual)| {
                constant_time_eq(expected.as_bytes(), actual.as_bytes())
            });
        if let Some(suffix) = path.strip_prefix(ROOT) {
            return if read {
                page(suffix, &app.mount, paired && !install)
            } else {
                unavailable()
            };
        }
        if !paired && !(asset && home.token.is_some()) {
            return unavailable();
        }
        if let AccessLease::Session {
            id, home: watch, ..
        } = &mut lease
        {
            *id = home.generation;
            *watch = Some(home.live.subscribe());
        }
        (lease, page_grant.map(|p| (p, !paired)))
    };
    if app.module.is_some() {
        let Some((page, anonymous)) = page_grant else {
            return unavailable();
        };
        let Some(router) = request.extensions_mut().remove::<Router>() else {
            return unavailable();
        };
        request
            .extensions_mut()
            .insert(pages::Direct(page.with_owner(lease.clone()), anonymous));
        return tokio::select! {
            biased;
            _ = lease.revoked() => unavailable(),
            response = router.oneshot(request) => response.unwrap_or_else(|_|unavailable()),
        };
    }
    // Bypass the dashboard router entirely, including for /api, /m, etc.
    // Freeze the reviewed mount so a concurrent reconfigure cannot retarget it.
    let Some(config) = state
        .config()
        .proxy(&app.mount)
        .cloned()
        .filter(|p| p.base_url == app.upstream && p.host.as_deref() == Some(&app.app_host))
    else {
        return unavailable();
    };
    let Ok(host) = app.app_host.parse() else {
        return unavailable();
    };
    request.headers_mut().insert(header::HOST, host);
    let Ok(uri) = format!("/p/{}{}", app.mount, request.uri()).parse::<Uri>() else {
        return unavailable();
    };
    *request.uri_mut() = uri;
    let mut response = tokio::select! {
        biased;
        _ = lease.clone().revoked() => return unavailable(),
        result = crate::pairing::REQUEST_ACCESS.scope(
            Some(lease.clone()), proxy::handle_config(state, config, path, request)
        ) => result,
    };
    let h = response.headers_mut();
    h.remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
    h.remove("x-orqella-home");
    // The app gets a dedicated host, never a parent-domain login cookie.
    let cookies: Vec<_> = h
        .get_all(header::SET_COOKIE)
        .iter()
        .filter(|v| {
            v.to_str().is_ok_and(|s| {
                !s.split(';').skip(1).any(|attr| {
                    attr.split_once('=')
                        .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("domain"))
                })
            })
        })
        .cloned()
        .collect();
    h.remove(header::SET_COOKIE);
    for cookie in cookies {
        h.append(header::SET_COOKIE, cookie);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    h.append(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'self'"),
    );
    guard_stream(response, Some(lease))
}

fn page(path: &str, mount: &str, paired: bool) -> Response {
    let mut res = match path {
        "" | "launch" => {
            let body = if path.is_empty() {
                r#"<p>Choose Add to Home Screen from your browser menu or Share sheet. Open the icon, then enter the code from Orqella.</p>
                <button id="add" hidden>Add to Home Screen</button>
                <a href="launch">Continue in browser</a><script src="install.js"></script>"#
            } else if paired {
                r#"<a href="/" id="open">Open app</a><script src="launch.js"></script>"#
            } else {
                r#"<form method="post" action="pair" autocomplete="off">
                <label>Pairing code from Orqella <input name="code" required inputmode="numeric" pattern="[0-9]{8}" maxlength="8"></label>
                <button>Connect</button></form><p>Codes expire after five minutes or five attempts. To get a new code, choose Home Screen → Pair independent app in Orqella.</p>
                <p>Keep system Tailscale connected. Sign in to the app in this browser if prompted.</p>"#
            };
            Html(format!(r#"<!doctype html><html lang="en"><meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <title>{mount}</title><link rel="manifest" href="manifest.webmanifest">
                <link rel="apple-touch-icon" href="icon.png">
                <style>
                  :root{{color-scheme:light dark}}
                  body{{font:18px/1.5 system-ui;margin:8vh auto;max-width:24rem;padding:1rem;overflow-wrap:anywhere}}
                  button,input{{font:inherit;padding:.7rem;margin:1rem 0;max-width:90%;border-radius:.6rem}}
                  input,button:not([hidden]){{display:block}} input{{letter-spacing:.2em}}
                  button{{border:none;background:#126451;color:white;cursor:pointer}}
                </style><main><img width="56" height="56" src="icon.png" alt="Orqella"><h1>{mount}</h1>{body}</main></html>"#)).into_response()
        }
        "install.js" => ([(header::CONTENT_TYPE,"text/javascript")],r#"
            if (navigator.standalone || matchMedia("(display-mode: standalone)").matches) {
              location.replace("launch");
            } else {
              addEventListener("beforeinstallprompt", event => {
                event.preventDefault();
                const button = document.getElementById("add");
                button.hidden = false;
                button.onclick = () => { button.hidden = true; event.prompt(); };
              });
            }"#).into_response(),
        "launch.js" => ([(header::CONTENT_TYPE,"text/javascript")],"location.replace('/')").into_response(),
        "manifest.webmanifest" => ([(header::CONTENT_TYPE,"application/manifest+json")],json!({
            "id":ROOT,"name":mount,"short_name":mount,"display":"standalone","scope":"/","start_url":format!("{ROOT}launch"),
            "icons":[{"src":"icon.png","sizes":"256x256","type":"image/png"},{"src":"large.png","sizes":"1024x1024","type":"image/png"}]
        }).to_string()).into_response(),
        "icon.png" => ([(header::CONTENT_TYPE,"image/png")], &include_bytes!("../../assets/platform/logo.png")[..]).into_response(),
        "large.png" => ([(header::CONTENT_TYPE,"image/png")], &include_bytes!("../../../logo.png")[..]).into_response(),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; script-src 'self'; img-src 'self'; manifest-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    res
}
