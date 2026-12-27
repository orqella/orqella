//! Full applications never receive a dashboard credential. A short-lived
//! launch code becomes a host-only cookie before the first upstream request.
use super::*;
use crate::pairing::PairLease;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

pub(super) mod home;
pub(crate) mod link;
pub(super) mod pages;

const COOKIE: &str = "orqella_app_access";
const CODE: &str = "__orqella_access";
const TTL: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Launch {
    host: String,
    mount: String,
    node: String,
    #[serde(default)]
    handoff: bool,
    #[cfg(feature = "private-route")]
    private_target: Option<String>,
}

#[derive(PartialEq, Eq)]
struct Target {
    host: String,
    mount: String,
    node: String,
    #[cfg(feature = "private-route")]
    checked: Option<peer_apps::Checked>,
}

struct Grant {
    target: Target,
    // A launch issued before a mount replacement cannot enroll that
    // replacement, even if the alias and machine are unchanged.
    binding: Option<String>,
    session: String,
    machine: String,
    destination: Option<PairLease>,
    handoff: Option<Handoff>,
    confirmed: bool,
}

// A browser load event can mean an error page. Only a request carrying
// this launch's new cookie can prove delivery. Retain no login URL.
struct Handoff {
    id: String,
    until: Instant,
    phase: Arc<Mutex<Phase>>,
}

enum Phase {
    Issued,
    Expected([u8; 32]),
    Loading,
    Delivered,
    Failed,
}

fn fingerprint(path: &str) -> [u8; 32] {
    Sha256::digest(path.as_bytes()).into()
}

pub(super) struct Delivery {
    phase: Arc<Mutex<Phase>>,
    url: url::Url,
}

impl Delivery {
    fn finish(&self, phase: Phase) {
        *self.phase.lock().expect("handoff phase") = phase;
    }

    pub(super) fn observe(self, mut response: Response) -> Response {
        let status = response.status();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            let next = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|path| self.url.join(path).ok())
                .filter(|url| {
                    url.origin() == self.url.origin()
                        && url.username().is_empty()
                        && url.password().is_none()
                });
            self.finish(next.map_or(Phase::Failed, |url| {
                Phase::Expected(fingerprint(
                    &url[url::Position::BeforePath..url::Position::AfterQuery],
                ))
            }));
            return response;
        }
        if !status.is_success() || matches!(status.as_u16(), 204..=206) {
            self.finish(Phase::Failed);
            return response;
        }
        // Require clean EOF, not just upstream headers. Do not let the
        // downstream transport finish on the last Content-Length byte
        // without polling the stream to completion.
        response.headers_mut().remove(header::CONTENT_LENGTH);
        response.map(|body| {
            let state = (body.into_data_stream(), self);
            Body::from_stream(stream::unfold(Some(state), |state| async move {
                let (mut body, delivery) = state?;
                match body.next().await {
                    Some(Ok(bytes)) => Some((Ok(bytes), Some((body, delivery)))),
                    Some(Err(error)) => {
                        delivery.finish(Phase::Failed);
                        Some((Err(error), None))
                    }
                    None => {
                        delivery.finish(Phase::Delivered);
                        None
                    }
                }
            }))
        })
    }
}

impl Grant {
    fn valid(&self, state: &AppState) -> bool {
        state.session_valid(&self.session) && self.destination.as_ref().is_none_or(PairLease::valid)
    }

    fn owner(&self, state: &AppState, target: &Target) -> Option<AccessLease> {
        if self.target != *target || !self.valid(state) {
            return None;
        }
        if target.node != "local"
            && state.resolve_peer(&target.node)?.effective_machine_id() != self.machine
        {
            return None;
        }
        let owner = state.session_grant(&self.session)?;
        #[cfg(feature = "private-route")]
        if !crate::private_route::permits(Some(&owner)) {
            return None;
        }
        Some(owner)
    }
}

#[derive(Default)]
pub(crate) struct Access {
    pub(crate) links: HashMap<String, link::Link>,
    devices: HashMap<String, link::DeviceProof>,
    pages: pages::Pages,
    codes: HashMap<String, (Instant, Grant)>,
    cookies: HashMap<String, Grant>,
    pub(crate) homes: HashMap<(String, String), home::Connection>,
}

fn random() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub(super) async fn issue(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(launch): Json<Launch>,
) -> Response {
    let Launch {
        host,
        mount,
        node,
        handoff,
        #[cfg(feature = "private-route")]
        private_target,
    } = launch;
    #[cfg(feature = "private-route")]
    let checked = if let Some(value) = private_target {
        let Some(AccessLease::Session {
            pair: Some(pair), ..
        }) = crate::pairing::current_access()
        else {
            return StatusCode::FORBIDDEN.into_response();
        };
        if !pair.private_route || !pair.valid() {
            return StatusCode::FORBIDDEN.into_response();
        }
        let Some(condition) = HeaderValue::from_str(&value)
            .ok()
            .and_then(|v| peer_apps::check(&state, &node, &mount, &v))
        else {
            return StatusCode::PRECONDITION_FAILED.into_response();
        };
        Some(condition)
    } else {
        None
    };
    let target = Target {
        host,
        mount,
        node,
        #[cfg(feature = "private-route")]
        checked,
    };
    let Some(session) =
        cookie_value(&headers, "orqella_session").filter(|s| state.session_valid(s))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(url) = app_url_for_node(&state, &target.mount, &target.node)
        .and_then(|url| url::Url::parse(&url).ok())
        .filter(|url| {
            url.host_str() == Some(&target.host)
                && url.path() == "/"
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (machine, destination) = if target.node == "local" {
        (state.config().machine_id.clone(), None)
    } else {
        let Some(peer) = state.resolve_peer(&target.node) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let Ok(lease) = state.destination_lease(&peer) else {
            return StatusCode::FORBIDDEN.into_response();
        };
        (peer.effective_machine_id().to_owned(), lease)
    };
    let binding = if target.node == "local" && link::available(&state) {
        state
            .config()
            .proxy(&target.mount)
            .map(|app| link::app_binding(&state, app))
    } else {
        None
    };
    let mut access = state.app_access.lock().expect("app grants");
    let now = Instant::now();
    access
        .codes
        .retain(|_, (until, grant)| *until > now && grant.valid(&state));
    access.cookies.retain(|_, grant| grant.valid(&state));
    if access.codes.len() >= 1024 || access.cookies.len() + access.codes.len() >= 16384 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let code = random();
    let receipt = handoff.then(random);
    access.codes.insert(
        code.clone(),
        (
            now + TTL,
            Grant {
                binding,
                session: session.to_owned(),
                target,
                machine,
                destination,
                confirmed: !handoff,
                handoff: receipt.as_ref().map(|id| Handoff {
                    id: id.clone(),
                    until: now + TTL,
                    phase: Arc::new(Mutex::new(Phase::Issued)),
                }),
            },
        ),
    );
    ([(header::CACHE_CONTROL, "no-store")], Json(json!({
        "code": code, "origin": url.origin().ascii_serialization(), "expires_in_secs": TTL.as_secs(),
        "handoff_id": receipt,
    }))).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Confirmation {
    handoff_id: String,
}

pub(super) async fn confirm(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<Confirmation>,
) -> Response {
    let Some(session) = cookie_value(&headers, "orqella_session") else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let mut access = state.app_access.lock().expect("app grants");
    let delivered = access
        .cookies
        .values_mut()
        .find(|grant| {
            grant
                .handoff
                .as_ref()
                .is_some_and(|h| h.id == input.handoff_id)
                && grant.session == session
                && grant.owner(&state, &grant.target).is_some()
        })
        .is_some_and(|grant| {
            let Some(h) = grant.handoff.take() else {
                return false;
            };
            grant.confirmed = h.until > Instant::now()
                && matches!(*h.phase.lock().expect("handoff phase"), Phase::Delivered);
            grant.confirmed
        });
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"delivered": delivered})),
    )
        .into_response()
}

fn redirect(location: &str) -> Response {
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, location),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
    )
        .into_response()
}

fn denied() -> Box<Response> {
    Box::new(
        (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            "Open this application again from an unlocked Orqella dashboard.",
        )
            .into_response(),
    )
}

pub(super) fn check(
    state: &AppState,
    request: &Request<Body>,
    mount: &str,
    node: Option<&str>,
) -> Result<(AccessLease, Option<Delivery>), Box<Response>> {
    let headers = request.headers();
    let target = Target {
        host: host_name(headers).ok_or_else(denied)?.to_ascii_lowercase(),
        mount: mount.to_owned(),
        node: node.unwrap_or("local").to_owned(),
        #[cfg(feature = "private-route")]
        checked: request.extensions().get::<peer_apps::Checked>().cloned(),
    };
    let prefix = match node {
        Some(id) => format!("/n/{id}/p/{mount}"),
        None => format!("/p/{mount}"),
    };
    let path = request
        .uri()
        .path()
        .strip_prefix(&prefix)
        .filter(|p| p.starts_with('/') && !p.starts_with("//") && !p.contains('\\'))
        .ok_or_else(denied)?;
    let query = request.uri().query().unwrap_or_default();
    let navigation = request.method() == Method::GET && !headers.contains_key(header::UPGRADE);
    let document = navigation
        && headers
            .get("sec-fetch-dest")
            .is_some_and(|v| v == "document");
    let mut access = state.app_access.lock().expect("app grants");
    let grant = cookie_value(headers, COOKIE).and_then(|token| access.cookies.get(token));
    let owner = grant.and_then(|grant| grant.owner(state, &target));
    if url::form_urlencoded::parse(query.as_bytes()).any(|(name, _)| name == CODE) {
        // The code must come first. Never decode/re-encode a signed app URL.
        let (first, rest) = query.split_once('&').unwrap_or((query, ""));
        let code = first.strip_prefix("__orqella_access=").ok_or_else(denied)?;
        if !navigation || url::form_urlencoded::parse(rest.as_bytes()).any(|(name, _)| name == CODE)
        {
            return Err(denied());
        }
        let clean = if rest.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{rest}")
        };
        // Confirm top-level cookie storage before returning to the bookmark.
        // A client blocking the cookie must not bounce between the two hosts.
        if code == "check" {
            if !document || owner.is_none() {
                return Err(denied());
            }
            return Err(Box::new(redirect(&clean)));
        }
        #[cfg(feature = "private-route")]
        access
            .codes
            .get(code)
            .and_then(|(_, grant)| grant.owner(state, &target))
            .ok_or_else(denied)?;
        let (until, grant) = access.codes.remove(code).ok_or_else(denied)?;
        let Some(parent) = grant.owner(state, &target) else {
            return Err(denied());
        };
        if until <= Instant::now() {
            return Err(denied());
        }
        if let Some(handoff) = &grant.handoff {
            *handoff.phase.lock().expect("handoff phase") = Phase::Expected(fingerprint(&clean));
        }
        let token = random();
        let binding = grant.binding.clone();
        access.cookies.insert(token.clone(), grant);
        let mut response = if document {
            let suffix = if rest.is_empty() {
                String::new()
            } else {
                format!("&{rest}")
            };
            redirect(&format!("{path}?{CODE}=check{suffix}"))
        } else {
            redirect(&clean)
        };
        if target.node == "local"
            && let Some(binding) = binding
            && let Some(config) = state.config().proxy(&target.mount)
            && link::app_binding(state, config) == binding
            && matches!(parent, AccessLease::Session { pair: None, .. })
        {
            link::advertise(state, headers, &mut response, &binding);
        }
        let policy = cookie_policy(headers);
        let cookie = format!("{COOKIE}={token}; Path=/; HttpOnly; {policy}");
        response
            .headers_mut()
            .insert(header::SET_COOKIE, cookie.parse().expect("app cookie"));
        if target.node == "local"
            && matches!(parent, AccessLease::Session { pair: None, .. })
            && request_is_https(headers)
            && headers.contains_key("tailscale-user-login")
            && home::route(state, &target.mount, &target.host).is_some()
        {
            response
                .headers_mut()
                .insert("x-orqella-home", HeaderValue::from_static("direct-v1"));
        }
        return Err(Box::new(response));
    }
    if let Some(owner) = owner {
        let delivery = grant.and_then(|g| g.handoff.as_ref()).and_then(|handoff| {
            if !navigation || handoff.until <= Instant::now() {
                return None;
            }
            let mut phase = handoff.phase.lock().expect("handoff phase");
            let Phase::Expected(expected) = *phase else {
                return None;
            };
            let route = if query.is_empty() {
                path.to_owned()
            } else {
                format!("{path}?{query}")
            };
            if fingerprint(&route) != expected {
                return None;
            }
            let scheme = if request_is_https(headers) {
                "https"
            } else {
                "http"
            };
            let host = headers.get(header::HOST)?.to_str().ok()?;
            let url = url::Url::parse(&format!("{scheme}://{host}{route}")).ok()?;
            *phase = Phase::Loading;
            Some(Delivery {
                phase: handoff.phase.clone(),
                url,
            })
        });
        return Ok((owner, delivery));
    }
    drop(access);
    // Never redirect a socket, embedded document, mutation, or subresource
    // into the privileged UI. A top-level redirect inherits the URL fragment.
    if document && state.config().server.dashboard {
        let destination = json!({"host": target.host, "mount": mount, "node": target.node,
            "path": path, "query": query});
        let encoded =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(destination.to_string());
        return Err(Box::new(redirect(&format!(
            "{}/__orqella/open-app?to={encoded}",
            state.config().origin()
        ))));
    }
    Err(denied())
}

/// A cross-site Desktop frame must store both the grant and the app login
/// under the same embedding site. Top-level and same-site views stay Lax.
pub(crate) fn cookie_policy(headers: &HeaderMap) -> &'static str {
    if headers
        .get("sec-fetch-site")
        .is_some_and(|v| v == "cross-site")
        && headers.get("sec-fetch-dest").is_some_and(|v| v == "iframe")
    {
        "SameSite=None; Secure; Partitioned"
    } else if request_is_https(headers) {
        "SameSite=Lax; Secure"
    } else {
        "SameSite=Lax"
    }
}

pub(super) async fn bookmark() -> Response {
    ([
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'"),
    ], Html(r#"<!doctype html><meta name="viewport" content="width=device-width">
        <title>Open application · Orqella</title><main><h1>Open application</h1>
        <p role="status">Checking dashboard access…</p><button hidden>Retry</button>
        </main><script type="module" src="/__orqella/open-app.js"></script>"#)).into_response()
}

pub(super) async fn script() -> Response {
    shell_control::js(include_str!("../assets/open-app.js"))
}
