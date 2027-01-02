//! A document stream owns pending launches; accepted windows belong to the
//! native gateway session and survive launcher loss or replacement.
//! The private listener never returns launch URLs, codes or app cookies.
use super::*;
use std::sync::Mutex;
use tokio::sync::mpsc;
use url::Url;

pub type AppViewOpener =
    Arc<dyn Fn(&str, Url, bool, NotificationSender) -> Result<AppView> + Send + Sync>;

pub struct AppView {
    pub loaded: oneshot::Receiver<()>,
    pub closed: oneshot::Receiver<()>,
    pub focus: mpsc::Sender<()>,
    pub navigate: Box<dyn FnOnce(Url) -> Result<()> + Send>,
    pub destroy: Box<dyn FnOnce() + Send>,
}

#[derive(Default)]
pub(super) struct Views {
    opener: RwLock<Option<AppViewOpener>>,
    current: Mutex<HashMap<Uuid, Active>>,
    // Same-app windows share one website-data context. Its newest access
    // cookie must remain recognized when the window that redeemed it closes.
    profile_cookie: Mutex<HashMap<String, ProfileCookie>>,
    documents: Mutex<HashMap<Uuid, mpsc::Sender<String>>>,
}

struct ProfileCookie {
    profile: Uuid,
    cookie: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ViewRequest {
    id: Uuid,
    redeem: bool,
    origin: String,
    profile: Uuid,
}

struct Active {
    origin: String,
    profile: Uuid,
    target: Url,
    accepted: bool,
    destination: Option<String>,
    events: mpsc::Sender<String>,
    code: String,
    cookie: Option<String>,
    // Dropping the sender cancels even a launch still waiting for WebKit.
    _cancel: oneshot::Sender<()>,
    focus: Option<mpsc::Sender<()>>,
    confirm: Option<oneshot::Sender<oneshot::Sender<bool>>>,
    accept: Option<oneshot::Sender<oneshot::Sender<bool>>>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Command {
    Watch {
        document: Uuid,
    },
    Open {
        document: Uuid,
        id: Uuid,
        url: Url,
        handoff: Option<Url>,
        destination: Option<String>,
    },
    Confirm {
        id: Uuid,
    },
    Accept {
        id: Uuid,
    },
    Close {
        id: Uuid,
    },
    Focus {
        id: Uuid,
    },
    Focusdestination {
        destination: String,
    },
    Reuse {
        document: Uuid,
        url: Url,
    },
}

// Comparisons supplied by the trusted adapter after fresh session, machine and
// Kit destination checks. These fields are never grants or private app paths.
fn destination_owner(key: &str) -> Option<String> {
    if key.len() > 1024 {
        return None;
    }
    let [version, hub, node, mount, machine, binding, host, session]: [String; 8] =
        serde_json::from_str(key).ok()?;
    let identifier = |value: &str| {
        !value.is_empty()
            && value.len() <= 96
            && value.as_bytes()[0].is_ascii_alphanumeric()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    };
    let digest = |value: &str| {
        value.len() == 64
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let label = |value: &str| {
        !value.is_empty()
            && value.len() <= 63
            && value.as_bytes()[0] != b'-'
            && value.as_bytes()[value.len() - 1] != b'-'
            && value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if version != "app-v1"
        || ![&hub, &node, &machine].into_iter().all(|v| identifier(v))
        || hub == "local"
        || machine == "local"
        || (if node == "local" {
            machine != hub
        } else {
            machine != node
        })
        || mount.is_empty()
        || mount.len() > 96
        || !mount
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        || !digest(&binding)
        || !digest(&session)
        || host.len() > 253
        || !host.contains('.')
        || !host.split('.').all(label)
    {
        return None;
    }
    let canonical = serde_json::to_string(&[
        &version, &hub, &node, &mount, &machine, &binding, &host, &session,
    ])
    .ok()?;
    (canonical == key).then(|| origin_owner(&node, &mount, &host))
}

fn checked_launch(url: &Url, handoff: Option<&Url>) -> Option<String> {
    let first = handoff.unwrap_or(url);
    for target in [first, url] {
        if target.scheme() != "http"
            || target.origin() != url.origin()
            || !target.username().is_empty()
            || target.password().is_some()
            || target.path().starts_with("//")
        {
            return None;
        }
    }
    let code = first
        .query()?
        .split('&')
        .next()?
        .strip_prefix("__orqella_access=")?;
    let count = |u: &Url| {
        u.query_pairs()
            .filter(|(k, _)| k == "__orqella_access")
            .count()
    };
    (code.len() == 32
        && code.bytes().all(|b| b.is_ascii_hexdigit())
        && count(first) == 1
        && (handoff.is_none() || count(url) == 0))
        .then(|| code.to_owned())
}

impl Views {
    pub(super) fn install(&self, opener: AppViewOpener) {
        *self.opener.write().expect("app opener") = Some(opener);
    }

    pub(super) fn enabled(&self) -> bool {
        self.opener.read().expect("app opener").is_some()
    }

    fn close(&self, id: Uuid) {
        if let Some(active) = self.remove(id) {
            let _ = active.events.try_send(format!("{id}\n"));
        }
    }

    fn remove(&self, id: Uuid) -> Option<Active> {
        let mut current = self.current.lock().expect("app view");
        let active = current.remove(&id)?;
        if !current.values().any(|view| view.origin == active.origin) {
            self.profile_cookie
                .lock()
                .expect("app profile cookie")
                .remove(&active.origin);
        }
        Some(active)
    }

    // Only the document redeeming this specific launch can establish which
    // app-access cookie identifies the isolated first-party WebView.
    pub(super) fn request(
        &self,
        origin: &str,
        uri: &axum::http::Uri,
        headers: &HeaderMap,
    ) -> Option<ViewRequest> {
        let current = self.current.lock().expect("app view");
        if headers
            .get("sec-fetch-dest")
            .is_some_and(|v| v == "document")
            && let Some(code) = uri
                .query()
                .and_then(|query| query.split('&').next())
                .and_then(|query| query.strip_prefix("__orqella_access="))
            && let Some((&id, active)) = current.iter().find(|(_, active)| {
                active.origin == origin && !active.code.is_empty() && active.code == code
            })
        {
            return Some(ViewRequest {
                id,
                redeem: true,
                origin: active.origin.clone(),
                profile: active.profile,
            });
        }
        let cookies = headers.get(COOKIE)?.to_str().ok()?;
        let has = |cookie: &str| cookies.split(';').any(|c| c.trim() == cookie);
        if let Some((&id, active)) = current.iter().find(|(_, active)| {
            active.origin == origin && active.cookie.as_deref().is_some_and(has)
        }) {
            return Some(ViewRequest {
                id,
                redeem: false,
                origin: active.origin.clone(),
                profile: active.profile,
            });
        }
        let (&id, active) = current.iter().find(|(_, active)| active.origin == origin)?;
        let profile_cookie = self.profile_cookie.lock().expect("app profile cookie");
        profile_cookie
            .get(origin)
            .filter(|cookie| cookie.profile == active.profile && has(&cookie.cookie))
            .map(|_| ViewRequest {
                id,
                redeem: false,
                origin: active.origin.clone(),
                profile: active.profile,
            })
    }

    pub(super) fn rewrite(&self, view: &ViewRequest, headers: &mut HeaderMap) {
        let mut current = self.current.lock().expect("app view");
        if !current
            .values()
            .any(|active| active.origin == view.origin && active.profile == view.profile)
        {
            return;
        }
        // The response belongs to the captured profile even if its original
        // window closed while a sibling's shared-cookie request was in flight.
        if view.redeem {
            if let Some(cookie) = headers
                .get_all(SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok()?.split(';').next())
                .find(|s| s.starts_with("orqella_app_access="))
            {
                if let Some(active) = current.get_mut(&view.id)
                    && active.origin == view.origin
                    && active.profile == view.profile
                {
                    active.cookie = Some(cookie.to_owned());
                    active.code.clear();
                }
                self.profile_cookie
                    .lock()
                    .expect("app profile cookie")
                    .insert(
                        view.origin.clone(),
                        ProfileCookie {
                            profile: view.profile,
                            cookie: cookie.to_owned(),
                        },
                    );
            }
            return;
        }
        for (name, value) in headers.iter_mut() {
            if name != SET_COOKIE {
                continue;
            }
            let Ok(text) = value.to_str() else { continue };
            let mut parts = text.split(';');
            let Some(pair) = parts.next() else { continue };
            let has = |name: &str| parts.clone().any(|p| p.trim().eq_ignore_ascii_case(name));
            if !(has("secure") && has("partitioned") && has("samesite=none")) {
                continue;
            }
            let mut cookie = pair.to_owned();
            for part in parts {
                let key = part
                    .split('=')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                if !matches!(
                    key.as_str(),
                    "domain" | "secure" | "partitioned" | "samesite"
                ) {
                    cookie.push(';');
                    cookie.push_str(part);
                }
            }
            cookie.push_str("; SameSite=Lax");
            if let Ok(new) = HeaderValue::from_str(&cookie) {
                *value = new;
            }
        }
    }
}

pub(super) async fn native_app_view(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    axum::Json(command): axum::Json<Command>,
) -> Response {
    if !request_host_allowed(&state, &headers) || !native_token_ok(&state, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let views = &state.manager.views;
    let Some(open) = views.opener.read().expect("app opener").clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (document, id, url, handoff, destination) = match command {
        Command::Watch { document } => {
            let (tx, rx) = mpsc::channel(32);
            tx.try_send("ready\n".to_owned()).expect("new stream");
            let mut documents = views.documents.lock().expect("app documents");
            documents.retain(|_, tx| !tx.is_closed());
            if documents.contains_key(&document) {
                return StatusCode::CONFLICT.into_response();
            }
            if documents.len() >= 128 {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
            documents.insert(document, tx);
            let mut live = state.manager.live.clone();
            let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                rx.recv()
                    .await
                    .map(|part| (Ok::<_, std::io::Error>(part), rx))
            })
            .take_until(async move {
                let _ = live.changed().await;
            });
            return (
                [
                    (CACHE_CONTROL, "no-store"),
                    (CONTENT_TYPE, "application/octet-stream"),
                ],
                Body::from_stream(stream),
            )
                .into_response();
        }
        Command::Focus { id } => {
            let current = views.current.lock().expect("app view");
            if current
                .get(&id)
                .filter(|v| v.accepted)
                .and_then(|v| v.focus.as_ref())
                .is_some_and(|tx| tx.try_send(()).is_ok())
            {
                return StatusCode::NO_CONTENT.into_response();
            }
            return StatusCode::CONFLICT.into_response();
        }
        Command::Focusdestination { destination } => {
            let Some(owner) = destination_owner(&destination) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let origins = state.app_origins.read().expect("app origin map");
            let Some(origin) = origins.get(&owner) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let current = views.current.lock().expect("app view");
            let Some(active) = current.values().find(|view| {
                view.accepted
                    && view.origin == origin.trim_end_matches('/')
                    && view.destination.as_deref() == Some(destination.as_str())
            }) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            return if active
                .focus
                .as_ref()
                .is_some_and(|tx| tx.try_send(()).is_ok())
            {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::CONFLICT
            }
            .into_response();
        }
        Command::Reuse { document, url } => {
            let documents = views.documents.lock().expect("app documents");
            let Some(events) = documents.get(&document).filter(|tx| !tx.is_closed()) else {
                return StatusCode::GONE.into_response();
            };
            let mut current = views.current.lock().expect("app view");
            let Some((id, active)) = current
                .iter_mut()
                .find(|(_, a)| a.accepted && a.target == url)
            else {
                return StatusCode::NOT_FOUND.into_response();
            };
            if !active
                .focus
                .as_ref()
                .is_some_and(|tx| tx.try_send(()).is_ok())
            {
                return StatusCode::CONFLICT.into_response();
            }
            active.events = events.clone();
            return axum::Json(serde_json::json!({ "id": id })).into_response();
        }
        Command::Close { id } => {
            views.close(id);
            return StatusCode::NO_CONTENT.into_response();
        }
        Command::Confirm { id } => {
            let next = views
                .current
                .lock()
                .expect("app view")
                .get_mut(&id)
                .and_then(|w| w.confirm.take());
            let (tx, rx) = oneshot::channel();
            if next.is_some_and(|ack| ack.send(tx).is_ok()) && rx.await == Ok(true) {
                return StatusCode::NO_CONTENT.into_response();
            }
            return StatusCode::CONFLICT.into_response();
        }
        Command::Accept { id } => {
            let next = views
                .current
                .lock()
                .expect("app view")
                .get_mut(&id)
                .and_then(|w| w.accept.take());
            let (tx, rx) = oneshot::channel();
            if next.is_some_and(|ack| ack.send(tx).is_ok()) && rx.await == Ok(true) {
                return StatusCode::NO_CONTENT.into_response();
            }
            return StatusCode::CONFLICT.into_response();
        }
        Command::Open {
            document,
            id,
            url,
            handoff,
            destination,
        } => (document, id, url, handoff, destination),
    };
    let origin = url.origin().ascii_serialization();
    let owner = state
        .app_origins
        .read()
        .expect("app origin map")
        .iter()
        .find(|(_, leased)| leased.trim_end_matches('/') == origin)
        .map(|(owner, _)| owner.clone());
    let (Some(owner), Some(code)) = (owner, checked_launch(&url, handoff.as_ref())) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if destination
        .as_ref()
        .is_some_and(|key| destination_owner(key).as_ref() != Some(&owner))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut live = state.manager.live.clone();
    if live.has_changed().is_err() {
        return StatusCode::GONE.into_response();
    }
    let (cancel, mut cancelled) = oneshot::channel();
    let (confirm, confirmed) = oneshot::channel();
    let (accept, accepted) = oneshot::channel();
    let mut target = url.clone();
    let query: Vec<_> = target
        .query_pairs()
        .filter(|(key, _)| key != "__orqella_access")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    target.set_query(None);
    if !query.is_empty() {
        target.query_pairs_mut().extend_pairs(query);
    }
    let events = {
        let documents = views.documents.lock().expect("app documents");
        let Some(events) = documents.get(&document).filter(|tx| !tx.is_closed()) else {
            return StatusCode::GONE.into_response();
        };
        let mut current = views.current.lock().expect("app view");
        if current.contains_key(&id) {
            return StatusCode::CONFLICT.into_response();
        }
        if current.len() >= 128 {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        let mut same_origin = current.values().filter(|view| view.origin == origin);
        if let Some(first) = same_origin.next() {
            let incoming = destination.as_deref();
            if first.destination.as_deref() != incoming
                || same_origin.any(|view| view.destination.as_deref() != incoming)
            {
                return StatusCode::CONFLICT.into_response();
            }
        }
        let profile = current
            .values()
            .find(|view| view.origin == origin)
            .map(|view| view.profile)
            .unwrap_or_else(Uuid::new_v4);
        current.insert(
            id,
            Active {
                origin,
                profile,
                target,
                accepted: false,
                destination,
                events: events.clone(),
                code,
                cookie: None,
                _cancel: cancel,
                focus: None,
                confirm: None,
                accept: None,
            },
        );
        events.clone()
    };
    let manager = Arc::downgrade(&state.manager);
    let notify = Arc::new(move |title: String, body: String| {
        let Some(manager) = manager.upgrade() else {
            return;
        };
        if manager.live.has_changed().is_ok()
            && manager
                .views
                .current
                .lock()
                .expect("app view")
                .get(&id)
                .is_some_and(|view| view.cookie.is_some())
        {
            let _ = send_notification(&manager.notification_sender, &title, &body);
        }
    });
    let Ok(mut view) = open(
        &owner,
        handoff.clone().unwrap_or_else(|| url.clone()),
        handoff.is_some(),
        notify,
    ) else {
        views.close(id);
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let (tx, rx) = oneshot::channel();
    // Until acceptance the originating reader owns the launch. Afterwards,
    // only explicit close or native disconnect retires it.
    tokio::spawn(async move {
        let views = &state.manager.views;
        let prepare = async {
            if view.loaded.await.is_err() {
                return false;
            }
            {
                let mut current = views.current.lock().expect("app view");
                let Some(active) = current.get_mut(&id).filter(|w| w.cookie.is_some()) else {
                    return false;
                };
                if handoff.is_some() {
                    active.confirm = Some(confirm);
                }
                active.focus = Some(view.focus);
                active.accept = Some(accept);
            }
            if tx.send(()).is_err() {
                return false;
            }
            if handoff.is_some() {
                let Ok(reply) = confirmed.await else {
                    return false;
                };
                let ok = (view.navigate)(url).is_ok();
                if reply.send(ok).is_err() || !ok {
                    return false;
                }
            }
            let Ok(reply) = accepted.await else {
                return false;
            };
            let mut current = views.current.lock().expect("app view");
            let Some(active) = current.get_mut(&id) else {
                return false;
            };
            active.accepted = true;
            reply.send(true).is_ok()
        };
        let run = async {
            tokio::select! {
                biased;
                ok = prepare => { if !ok { return; } },
                _ = events.closed() => return,
            }
            std::future::pending::<()>().await;
        };
        tokio::select! {
            biased;
            _ = live.changed() => {},
            _ = &mut cancelled => {},
            _ = &mut view.closed => {},
            _ = run => {},
        }
        let last = views.remove(id);
        (view.destroy)();
        if let Some(active) = last {
            let _ = active.events.try_send(format!("{id}\n"));
        }
    });
    if rx.await.is_ok() {
        StatusCode::NO_CONTENT.into_response()
    } else {
        StatusCode::CONFLICT.into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BINDING_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const SESSION_HEX: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    fn hex64(byte: char) -> String {
        byte.to_string().repeat(64)
    }

    fn destination_key(
        hub: &str,
        node: &str,
        mount: &str,
        machine: &str,
        binding: &str,
        host: &str,
        session: &str,
    ) -> String {
        serde_json::to_string(&["app-v1", hub, node, mount, machine, binding, host, session])
            .unwrap()
    }

    fn local_destination(mount: &str, session: &str) -> String {
        destination_key(
            "home",
            "local",
            mount,
            "home",
            BINDING_HEX,
            &format!("{mount}.orqella.localhost"),
            session,
        )
    }

    fn peer_destination(node: &str, mount: &str, session: &str) -> String {
        destination_key(
            "home",
            node,
            mount,
            node,
            BINDING_HEX,
            &format!("{mount}.{node}.orqella.localhost"),
            session,
        )
    }

    struct OpenedView {
        ready: oneshot::Sender<()>,
        stopped: oneshot::Receiver<()>,
        raised: mpsc::Receiver<()>,
    }

    fn recording_opener(events: mpsc::UnboundedSender<OpenedView>) -> AppViewOpener {
        Arc::new(move |_owner, _first, handoff, _notify| {
            assert!(!handoff, "plain test launch must not be a handoff");
            let (ready, loaded) = oneshot::channel();
            let (keep, closed) = oneshot::channel();
            let (stop, stopped) = oneshot::channel();
            let (focus, raised) = mpsc::channel(1);
            let _ = events.send(OpenedView {
                ready,
                stopped,
                raised,
            });
            Ok(AppView {
                loaded,
                closed,
                focus,
                navigate: Box::new(|_| panic!("plain test launch must not navigate")),
                destroy: Box::new(move || {
                    drop(keep);
                    let _ = stop.send(());
                }),
            })
        })
    }

    fn native_request(
        client: &reqwest::Client,
        gateway: &Gateway,
        body: serde_json::Value,
    ) -> reqwest::RequestBuilder {
        client
            .post(format!("{}__orqella/native/app-view", gateway.base_url))
            .header("X-Orqella-Native", gateway.manager.native_token.as_str())
            .json(&body)
    }

    async fn watch_document(
        client: &reqwest::Client,
        gateway: &Gateway,
        document: Uuid,
    ) -> reqwest::Response {
        let mut response = native_request(
            client,
            gateway,
            json!({"action": "watch", "document": document}),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.chunk().await.unwrap().unwrap(), "ready\n");
        response
    }

    async fn focus_destination(
        client: &reqwest::Client,
        gateway: &Gateway,
        destination: &str,
    ) -> reqwest::StatusCode {
        native_request(
            client,
            gateway,
            json!({"action": "focusdestination", "destination": destination}),
        )
        .send()
        .await
        .unwrap()
        .status()
    }

    async fn open_pending(
        client: &reqwest::Client,
        gateway: &Gateway,
        received: &mut mpsc::UnboundedReceiver<OpenedView>,
        document: Uuid,
        id: Uuid,
        origin: &str,
        destination: Option<String>,
    ) -> (
        tokio::task::JoinHandle<reqwest::Result<reqwest::Response>>,
        OpenedView,
        String,
    ) {
        let code = Uuid::new_v4().simple().to_string();
        let mut body = json!({
            "action": "open",
            "document": document,
            "id": id,
            "url": format!("{origin}?__orqella_access={code}"),
        });
        if let Some(destination) = destination {
            body["destination"] = json!(destination);
        }
        let opening = tokio::spawn(native_request(client, gateway, body).send());
        let opened = received.recv().await.unwrap();
        (opening, opened, code)
    }

    fn document_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("sec-fetch-dest", HeaderValue::from_static("document"));
        headers
    }

    fn request_key(request: Option<ViewRequest>) -> Option<(Uuid, bool, String)> {
        request.map(|view| (view.id, view.redeem, view.origin))
    }

    fn request_fields(request: &ViewRequest) -> (Uuid, bool, String) {
        (request.id, request.redeem, request.origin.clone())
    }

    struct OpenSpec<'a> {
        document: Uuid,
        id: Uuid,
        origin: &'a str,
        destination: Option<String>,
        cookie: &'a str,
    }

    async fn open_accepted(
        client: &reqwest::Client,
        gateway: &Gateway,
        received: &mut mpsc::UnboundedReceiver<OpenedView>,
        spec: OpenSpec<'_>,
    ) -> (oneshot::Receiver<()>, mpsc::Receiver<()>) {
        let OpenSpec {
            document,
            id,
            origin,
            destination,
            cookie,
        } = spec;
        let (opening, opened, code) =
            open_pending(client, gateway, received, document, id, origin, destination).await;
        let host = origin.trim_end_matches('/');
        let uri: axum::http::Uri = format!("/?__orqella_access={code}").parse().unwrap();
        let mut headers = document_headers();
        let grant = gateway
            .manager
            .views
            .request(host, &uri, &headers)
            .expect("pending grant");
        assert_eq!(request_fields(&grant), (id, true, host.to_owned()));
        headers.insert(SET_COOKIE, HeaderValue::from_str(cookie).unwrap());
        gateway.manager.views.rewrite(&grant, &mut headers);
        opened.ready.send(()).unwrap();
        assert_eq!(opening.await.unwrap().unwrap().status(), 204);
        assert_eq!(
            native_request(client, gateway, json!({"action": "accept", "id": id}),)
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        (opened.stopped, opened.raised)
    }

    #[test]
    fn destination_owner_accepts_only_checked_canonical_keys() {
        let binding = BINDING_HEX;
        let session = SESSION_HEX;
        let local_host = "demo.orqella.localhost";
        let local = destination_key(
            "home", "local", "demo", "home", binding, local_host, session,
        );
        assert_eq!(
            destination_owner(&local),
            Some("local|demo|demo.orqella.localhost".into())
        );
        let remote = destination_key(
            "home",
            "node-1",
            "data-app",
            "node-1",
            binding,
            "data-app.node-1.orqella.localhost",
            session,
        );
        assert_eq!(
            destination_owner(&remote),
            Some("node-1|data-app|data-app.node-1.orqella.localhost".into())
        );

        let long_host = format!(
            "{}.{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(63),
            "e".repeat(63),
        );
        let short_binding = "a".repeat(63);
        let short_session = "b".repeat(63);
        let invalid = vec![
            (
                "wrong version",
                serde_json::to_string(&[
                    "app-v2", "home", "local", "demo", "home", binding, local_host, session,
                ])
                .unwrap(),
            ),
            (
                "extra element",
                serde_json::to_string(&[
                    "app-v1", "home", "local", "demo", "home", binding, local_host, session,
                    "extra",
                ])
                .unwrap(),
            ),
            (
                "missing element",
                serde_json::to_string(&[
                    "app-v1", "home", "local", "demo", "home", binding, local_host,
                ])
                .unwrap(),
            ),
            (
                "numeric field",
                json!([
                    "app-v1", "home", "local", "demo", "home", binding, local_host, 1
                ])
                .to_string(),
            ),
            ("not an array", json!({"version": "app-v1"}).to_string()),
            ("not json", "not-json".into()),
            ("too long", "x".repeat(1025)),
            ("leading space", format!(" {local}")),
            ("non-canonical spacing", local.replacen(",", ", ", 1)),
            ("non-canonical newline", local.replacen(",", ",\n", 1)),
            ("canonical pretty", {
                serde_json::to_string_pretty(&[
                    "app-v1", "home", "local", "demo", "home", binding, local_host, session,
                ])
                .unwrap()
            }),
            (
                "local hub",
                destination_key(
                    "local", "local", "demo", "local", binding, local_host, session,
                ),
            ),
            (
                "local machine",
                destination_key(
                    "home",
                    "peer",
                    "demo",
                    "local",
                    binding,
                    "demo.peer.orqella.localhost",
                    session,
                ),
            ),
            (
                "local node requires hub machine",
                destination_key(
                    "home", "local", "demo", "peer", binding, local_host, session,
                ),
            ),
            (
                "remote node requires same machine",
                destination_key(
                    "home",
                    "peer",
                    "demo",
                    "other",
                    binding,
                    "demo.peer.orqella.localhost",
                    session,
                ),
            ),
            (
                "empty hub",
                destination_key("", "local", "demo", "home", binding, local_host, session),
            ),
            (
                "hub leading punctuation",
                destination_key(
                    "-home", "local", "demo", "home", binding, local_host, session,
                ),
            ),
            (
                "hub invalid character",
                destination_key(
                    "ho me", "local", "demo", "home", binding, local_host, session,
                ),
            ),
            (
                "hub too long",
                destination_key(
                    &"h".repeat(97),
                    "local",
                    "demo",
                    "home",
                    binding,
                    local_host,
                    session,
                ),
            ),
            (
                "empty mount",
                destination_key("home", "local", "", "home", binding, local_host, session),
            ),
            (
                "mount invalid character",
                destination_key(
                    "home", "local", "de/mo", "home", binding, local_host, session,
                ),
            ),
            (
                "mount too long",
                destination_key(
                    "home",
                    "local",
                    &"m".repeat(97),
                    "home",
                    binding,
                    local_host,
                    session,
                ),
            ),
            (
                "binding short",
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    &short_binding,
                    local_host,
                    session,
                ),
            ),
            (
                "binding uppercase",
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    &"A".repeat(64),
                    local_host,
                    session,
                ),
            ),
            (
                "binding nonhex",
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    &"g".repeat(64),
                    local_host,
                    session,
                ),
            ),
            (
                "session short",
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    binding,
                    local_host,
                    &short_session,
                ),
            ),
            (
                "session uppercase",
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    binding,
                    local_host,
                    &"B".repeat(64),
                ),
            ),
            (
                "session nonhex",
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    binding,
                    local_host,
                    &"z".repeat(64),
                ),
            ),
            (
                "host missing dot",
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    binding,
                    "localhost",
                    session,
                ),
            ),
            (
                "host empty label",
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    binding,
                    "demo..orqella.localhost",
                    session,
                ),
            ),
            (
                "host leading hyphen",
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    binding,
                    "-demo.orqella.localhost",
                    session,
                ),
            ),
            (
                "host trailing hyphen",
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    binding,
                    "demo-.orqella.localhost",
                    session,
                ),
            ),
            (
                "host uppercase",
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    binding,
                    "Demo.orqella.localhost",
                    session,
                ),
            ),
            (
                "host too long",
                destination_key(
                    "home", "local", "demo", "home", binding, &long_host, session,
                ),
            ),
        ];
        for (case, key) in invalid {
            assert_eq!(destination_owner(&key), None, "case: {case}");
        }
    }

    #[tokio::test]
    async fn accepted_window_survives_launcher_loss_but_pending_launch_does_not() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let endpoint = format!("{}__orqella/native/app-view", gateway.base_url);
        let request = |body| {
            client
                .post(&endpoint)
                .header("X-Orqella-Native", gateway.manager.native_token.as_str())
                .json(&body)
        };
        let (events, mut received) = mpsc::unbounded_channel();
        gateway.set_app_view_opener(Arc::new(move |_, _, handoff, _| {
            assert!(!handoff);
            let (ready, loaded) = oneshot::channel();
            let (keep, closed) = oneshot::channel();
            let (stop, stopped) = oneshot::channel();
            let (focus, raised) = mpsc::channel(1);
            events.send((ready, stopped, raised)).unwrap();
            Ok(AppView {
                loaded,
                closed,
                focus,
                navigate: Box::new(|_| panic!("plain launch must not replay navigation")),
                destroy: Box::new(move || {
                    drop(keep);
                    let _ = stop.send(());
                }),
            })
        }));
        let mut accepted = None;
        for (mount, accept) in [("ready", true), ("pending", false)] {
            let origin = gateway
                .lease_app_origin("local", mount, &format!("{mount}.orqella.localhost"))
                .await
                .unwrap();
            let document = Uuid::new_v4();
            let id = Uuid::new_v4();
            let mut stream = request(json!({"action":"watch","document":document}))
                .send()
                .await
                .unwrap();
            assert_eq!(stream.chunk().await.unwrap().unwrap(), "ready\n");
            let opening = tokio::spawn(
                request(json!({"action":"open","document":document,"id":id,
                "url":format!("{origin}?__orqella_access={}", Uuid::new_v4().simple())}))
                .send(),
            );
            let (ready, mut stopped, mut raised) = received.recv().await.unwrap();
            if accept {
                gateway
                    .manager
                    .views
                    .current
                    .lock()
                    .unwrap()
                    .get_mut(&id)
                    .unwrap()
                    .cookie = Some("orqella_app_access=fixture".into());
                ready.send(()).unwrap();
                assert_eq!(opening.await.unwrap().unwrap().status(), 204);
                assert_eq!(
                    request(json!({"action":"accept","id":id}))
                        .send()
                        .await
                        .unwrap()
                        .status(),
                    204
                );
                drop(stream);
                assert_eq!(
                    request(json!({"action":"focus","id":id}))
                        .send()
                        .await
                        .unwrap()
                        .status(),
                    204
                );
                assert!(matches!(
                    stopped.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ));
                raised.recv().await.unwrap();
                let document = Uuid::new_v4();
                let mut stream = request(json!({"action":"watch","document":document}))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(stream.chunk().await.unwrap().unwrap(), "ready\n");
                assert_eq!(
                    request(json!({"action":"reuse","document":document,
                    "url":format!("{origin}different")}))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                    404
                );
                let reused = request(json!({"action":"reuse","document":document,"url":origin}))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(reused.status(), 200);
                assert_eq!(
                    reused.json::<serde_json::Value>().await.unwrap()["id"],
                    id.to_string()
                );
                assert!(
                    received.try_recv().is_err(),
                    "reusing must not create another native window"
                );
                drop(stream);
                accepted = Some((id, stopped, raised));
            } else {
                // A launch which has not loaded or been accepted must be cancelled.
                drop(stream);
                tokio::time::timeout(std::time::Duration::from_secs(5), &mut stopped)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(opening.await.unwrap().unwrap().status(), 409);
            }
        }
        let (id, mut stopped, mut raised) = accepted.unwrap();
        raised.recv().await.unwrap();
        assert!(matches!(
            stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            request(json!({"action":"focus","id":id}))
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        gateway.stop().await;
        tokio::time::timeout(std::time::Duration::from_secs(5), stopped)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn native_view_owns_only_its_redeemed_grant_and_stops_with_gateway() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let origin = gateway
            .lease_app_origin("local", "demo", "demo.orqella.localhost")
            .await
            .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let endpoint = format!("{}__orqella/native/app-view", gateway.base_url);
        let request = |body| {
            client
                .post(&endpoint)
                .header("X-Orqella-Native", gateway.manager.native_token.as_str())
                .json(&body)
        };
        let id = Uuid::new_v4();
        let query = format!("?__orqella_access={}", Uuid::new_v4().simple());
        let document = Uuid::new_v4();
        let open = json!({"action":"open", "document":document, "id":id, "url":format!("{origin}panel"),
            "handoff":format!("{origin}start{query}")});
        assert_eq!(request(open.clone()).send().await.unwrap().status(), 404);
        let (events, mut received) = mpsc::unbounded_channel();
        let (sent, mut notifications) = mpsc::unbounded_channel();
        gateway.set_notification_sender(Arc::new(move |title, body| {
            sent.send((title, body)).unwrap();
        }));
        gateway.set_app_view_opener(Arc::new(move |key, first, handoff, notify| {
            assert!(handoff);
            assert!(matches!(
                key,
                "local|demo|demo.orqella.localhost" | "peer|demo|demo.peer.orqella.localhost"
            ));
            assert_eq!(first.path(), "/start");
            let (ready, loaded) = oneshot::channel();
            let (keep, closed) = oneshot::channel();
            let (stop, stopped) = oneshot::channel();
            let (go, navigated) = oneshot::channel();
            let (focus, raised) = mpsc::channel(1);
            events
                .send((ready, stopped, navigated, notify, raised))
                .unwrap();
            Ok(AppView {
                loaded,
                closed,
                focus,
                navigate: Box::new(move |url| {
                    go.send(url).unwrap();
                    Ok(())
                }),
                destroy: Box::new(move || {
                    drop(keep);
                    let _ = stop.send(());
                }),
            })
        }));
        for bad in [
            gateway.base_url.clone(),
            "https://example.test/".into(),
            format!("{origin}panel{query}"),
        ] {
            let mut invalid = open.clone();
            invalid["url"] = json!(bad);
            assert_eq!(request(invalid).send().await.unwrap().status(), 403);
        }
        assert_eq!(
            request(open.clone())
                .header(ORIGIN, origin.as_str())
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            client
                .post(&endpoint)
                .json(&open)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert!(received.try_recv().is_err());
        assert_eq!(request(open.clone()).send().await.unwrap().status(), 410);
        let mut stream = request(json!({"action":"watch","document":document}))
            .send()
            .await
            .unwrap();
        assert_eq!(stream.chunk().await.unwrap().unwrap(), "ready\n");
        let opening = tokio::spawn(request(open.clone()).send());
        let (ready, mut stopped, navigated, notify, mut raised) = received.recv().await.unwrap();
        notify("Too soon".into(), String::new());
        assert!(notifications.try_recv().is_err());
        let confirm = json!({"action":"confirm", "id":id});
        assert_eq!(request(confirm.clone()).send().await.unwrap().status(), 409);
        let views = &gateway.manager.views;
        let host = origin.trim_end_matches('/');
        let uri = format!("/start{query}").parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("sec-fetch-dest", HeaderValue::from_static("iframe"));
        assert!(views.request(host, &uri, &headers).is_none());
        headers.insert("sec-fetch-dest", HeaderValue::from_static("document"));
        let grant = views.request(host, &uri, &headers).unwrap();
        headers.insert(
            SET_COOKIE,
            HeaderValue::from_static("orqella_app_access=bound; HttpOnly; Path=/"),
        );
        views.rewrite(&grant, &mut headers);
        let path = "/panel".parse().unwrap();
        headers.insert(COOKIE, HeaderValue::from_static("orqella_app_access=other"));
        assert!(views.request(host, &path, &headers).is_none());
        headers.insert(
            COOKIE,
            HeaderValue::from_static("other=value; orqella_app_access=bound"),
        );
        assert!(views.request("http://localhost", &path, &headers).is_none());
        let owner = views.request(host, &path, &headers).unwrap();
        let cookie = HeaderValue::from_static(
            "login=test; Path=/panel; Max-Age=60; HttpOnly; Domain=example.test; SECURE; Partitioned; SameSite=None",
        );
        headers.insert(SET_COOKIE, cookie.clone());
        headers.append(
            SET_COOKIE,
            HeaderValue::from_static("strict=1; SameSite=Strict; Secure"),
        );
        views.rewrite(&owner, &mut headers);
        assert_eq!(
            headers.get_all(SET_COOKIE).iter().collect::<Vec<_>>(),
            [
                "login=test; Path=/panel; Max-Age=60; HttpOnly; SameSite=Lax",
                "strict=1; SameSite=Strict; Secure"
            ]
        );
        ready.send(()).unwrap();
        assert_eq!(opening.await.unwrap().unwrap().status(), 204);
        assert_eq!(request(confirm.clone()).send().await.unwrap().status(), 204);
        assert_eq!(navigated.await.unwrap().path(), "/panel");
        assert_eq!(
            request(json!({"action":"accept","id":id}))
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        assert_eq!(
            request(json!({"action":"accept","id":id}))
                .send()
                .await
                .unwrap()
                .status(),
            409
        );
        // A new launcher neither replaces nor owns this accepted app.
        let next_document = Uuid::new_v4();
        let mut next_stream = request(json!({"action":"watch","document":next_document}))
            .send()
            .await
            .unwrap();
        assert_eq!(next_stream.chunk().await.unwrap().unwrap(), "ready\n");
        drop(stream);
        let document = next_document;
        assert_eq!(
            request(json!({"action":"reuse","document":document,"url":format!("{origin}panel")}))
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()["id"],
            id.to_string()
        );
        raised.recv().await.unwrap();
        notify(" App ".into(), "Notice".into());
        assert_eq!(
            notifications.try_recv().unwrap(),
            ("App".into(), "Notice".into())
        );
        notify("x".repeat(121), String::new());
        assert!(notifications.try_recv().is_err());
        assert_eq!(request(confirm).send().await.unwrap().status(), 409);
        // Same mount on a different machine must not replace this window.
        let peer = gateway
            .lease_app_origin("peer", "demo", "demo.peer.orqella.localhost")
            .await
            .unwrap();
        let other = Uuid::new_v4();
        let pending_peer = tokio::spawn(
            request(json!({"action":"open", "document":document,
            "id":other,"url":format!("{peer}panel"),"handoff":format!("{peer}start{query}")}))
            .send(),
        );
        let (_peer_ready, mut peer_stopped, _, _, _) = received.recv().await.unwrap();
        assert_eq!(
            request(json!({"action":"focus","id":id}))
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        raised.recv().await.unwrap();
        assert_eq!(
            request_key(views.request(host, &path, &headers)),
            Some(request_fields(&owner))
        );
        let mut next = open;
        next["document"] = json!(document);
        next["id"] = json!(Uuid::new_v4());
        let pending = tokio::spawn(request(next).send());
        let (_ready, mut cancelled, _, sibling_notify, _) = received.recv().await.unwrap();
        notify("Still".into(), String::new());
        assert_eq!(
            notifications.try_recv().unwrap(),
            ("Still".into(), String::new())
        );
        sibling_notify("Stale".into(), String::new());
        assert!(notifications.try_recv().is_err());
        // Same-origin launches are siblings: the accepted app remains alive
        // and keeps its own events until it is explicitly closed.
        assert!(matches!(
            stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            cancelled.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            peer_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            request(json!({"action":"focus","id":id}))
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        raised.recv().await.unwrap();
        assert_eq!(
            request(json!({"action":"close","id":id}))
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        stopped.await.unwrap();
        assert_eq!(
            next_stream.chunk().await.unwrap().unwrap(),
            format!("{id}\n")
        );
        assert!(matches!(
            cancelled.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            request(json!({"action":"close","id":other}))
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        peer_stopped.await.unwrap();
        assert_eq!(pending_peer.await.unwrap().unwrap().status(), 409);
        assert_eq!(
            next_stream.chunk().await.unwrap().unwrap(),
            format!("{other}\n")
        );
        headers.insert(SET_COOKIE, cookie.clone());
        views.rewrite(&owner, &mut headers);
        assert_eq!(
            headers[SET_COOKIE],
            HeaderValue::from_static("login=test; Path=/panel; Max-Age=60; HttpOnly; SameSite=Lax")
        );
        gateway.stop().await;
        cancelled.await.unwrap();
        let _ = pending.await.unwrap();
    }

    #[tokio::test]
    async fn focusdestination_matches_exact_accepted_destination_without_side_effects() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let origin = gateway
            .lease_app_origin("local", "demo", "demo.orqella.localhost")
            .await
            .unwrap();
        let legacy_origin = gateway
            .lease_app_origin("local", "legacy", "legacy.orqella.localhost")
            .await
            .unwrap();
        let pending_origin = gateway
            .lease_app_origin("local", "pending", "pending.orqella.localhost")
            .await
            .unwrap();
        let full_origin = gateway
            .lease_app_origin("local", "full", "full.orqella.localhost")
            .await
            .unwrap();
        let closed_origin = gateway
            .lease_app_origin("local", "closed", "closed.orqella.localhost")
            .await
            .unwrap();
        let (events, mut received) = mpsc::unbounded_channel();
        gateway.set_app_view_opener(recording_opener(events));
        let document = Uuid::new_v4();
        let mut stream = watch_document(&client, &gateway, document).await;

        let destination = local_destination("demo", SESSION_HEX);
        assert_eq!(focus_destination(&client, &gateway, "not-json").await, 400);
        let noncanonical = destination.replacen(",", ", ", 1);
        assert_eq!(
            focus_destination(&client, &gateway, &noncanonical).await,
            400
        );
        assert_eq!(
            focus_destination(&client, &gateway, &local_destination("absent", SESSION_HEX)).await,
            404
        );
        assert_eq!(
            focus_destination(&client, &gateway, &destination).await,
            404
        );
        assert!(received.try_recv().is_err());

        let id = Uuid::new_v4();
        let (mut stopped, mut raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id,
                origin: &origin,
                destination: Some(destination.clone()),
                cookie: "orqella_app_access=focus; HttpOnly; Path=/",
            },
        )
        .await;
        assert_eq!(
            focus_destination(&client, &gateway, &destination).await,
            204
        );
        raised.recv().await.unwrap();
        assert!(received.try_recv().is_err());
        assert!(matches!(
            stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));

        let wrong_binding = destination_key(
            "home",
            "local",
            "demo",
            "home",
            &hex64('c'),
            "demo.orqella.localhost",
            SESSION_HEX,
        );
        let wrong_session = local_destination("demo", &hex64('d'));
        let wrong_hub = destination_key(
            "otherhub",
            "local",
            "demo",
            "otherhub",
            BINDING_HEX,
            "demo.orqella.localhost",
            SESSION_HEX,
        );
        for wrong in [wrong_binding, wrong_session, wrong_hub] {
            assert_eq!(focus_destination(&client, &gateway, &wrong).await, 404);
        }
        assert!(matches!(
            raised.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(received.try_recv().is_err());

        let pending_id = Uuid::new_v4();
        let pending_destination = local_destination("pending", &hex64('e'));
        let (pending, mut pending_opened, _pending_code) = open_pending(
            &client,
            &gateway,
            &mut received,
            document,
            pending_id,
            &pending_origin,
            Some(pending_destination.clone()),
        )
        .await;
        assert_eq!(
            focus_destination(&client, &gateway, &pending_destination).await,
            404
        );
        assert!(matches!(
            pending_opened.raised.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            pending_opened.stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), stream.chunk())
                .await
                .is_err(),
            "focus must not create windows or transfer document events"
        );
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": pending_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        assert_eq!(pending.await.unwrap().unwrap().status(), 409);
        pending_opened.stopped.await.unwrap();
        assert_eq!(
            stream.chunk().await.unwrap().unwrap(),
            format!("{pending_id}\n")
        );

        let legacy_id = Uuid::new_v4();
        let (legacy_stopped, mut legacy_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: legacy_id,
                origin: &legacy_origin,
                destination: None,
                cookie: "orqella_app_access=legacy; HttpOnly; Path=/",
            },
        )
        .await;
        assert_eq!(
            focus_destination(&client, &gateway, &local_destination("legacy", SESSION_HEX)).await,
            404
        );
        assert!(matches!(
            legacy_raised.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));

        let full_id = Uuid::new_v4();
        let full_destination = local_destination("full", &hex64('f'));
        let (mut full_stopped, mut full_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: full_id,
                origin: &full_origin,
                destination: Some(full_destination.clone()),
                cookie: "orqella_app_access=full; HttpOnly; Path=/",
            },
        )
        .await;
        assert_eq!(
            focus_destination(&client, &gateway, &full_destination).await,
            204
        );
        assert_eq!(
            focus_destination(&client, &gateway, &full_destination).await,
            409
        );
        full_raised.recv().await.unwrap();

        let closed_id = Uuid::new_v4();
        let closed_destination = local_destination("closed", &hex64('0'));
        let (mut closed_stopped, closed_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: closed_id,
                origin: &closed_origin,
                destination: Some(closed_destination.clone()),
                cookie: "orqella_app_access=closed; HttpOnly; Path=/",
            },
        )
        .await;
        drop(closed_raised);
        assert_eq!(
            focus_destination(&client, &gateway, &closed_destination).await,
            409
        );

        assert!(matches!(
            stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            full_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            closed_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        gateway.stop().await;
        stopped.await.unwrap();
        legacy_stopped.await.unwrap();
        full_stopped.await.unwrap();
        closed_stopped.await.unwrap();
    }

    #[tokio::test]
    async fn open_rejects_destination_for_another_lease_owner() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let origin = gateway
            .lease_app_origin("local", "demo", "demo.orqella.localhost")
            .await
            .unwrap();
        let peer_origin = gateway
            .lease_app_origin("peer", "demo", "demo.peer.orqella.localhost")
            .await
            .unwrap();
        let (events, mut received) = mpsc::unbounded_channel();
        gateway.set_app_view_opener(recording_opener(events));
        let document = Uuid::new_v4();
        let mut stream = watch_document(&client, &gateway, document).await;

        let expected_destination = local_destination("demo", SESSION_HEX);
        let peer_destination = peer_destination("peer", "demo", SESSION_HEX);
        let invalid = vec![
            (origin.as_str(), peer_destination.clone()),
            (peer_origin.as_str(), expected_destination.clone()),
            (origin.as_str(), expected_destination.replacen(",", ", ", 1)),
            (
                origin.as_str(),
                destination_key(
                    "home",
                    "local",
                    "demo",
                    "home",
                    &hex64('A'),
                    "demo.orqella.localhost",
                    SESSION_HEX,
                ),
            ),
            (origin.as_str(), local_destination("other", SESSION_HEX)),
        ];
        for (target_origin, destination) in invalid {
            let code = Uuid::new_v4().simple().to_string();
            let body = json!({
                "action": "open",
                "document": document,
                "id": Uuid::new_v4(),
                "url": format!("{target_origin}?__orqella_access={code}"),
                "destination": destination,
            });
            assert_eq!(
                native_request(&client, &gateway, body)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                403
            );
        }
        assert!(received.try_recv().is_err());
        assert!(gateway.manager.views.current.lock().unwrap().is_empty());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), stream.chunk())
                .await
                .is_err()
        );

        let id = Uuid::new_v4();
        let (stopped, mut raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id,
                origin: &origin,
                destination: Some(expected_destination.clone()),
                cookie: "orqella_app_access=matched; HttpOnly; Path=/",
            },
        )
        .await;
        assert_eq!(
            focus_destination(&client, &gateway, &expected_destination).await,
            204
        );
        raised.recv().await.unwrap();
        gateway.stop().await;
        stopped.await.unwrap();
    }

    #[tokio::test]
    async fn same_origin_opens_are_siblings_and_close_cancel_only_target() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let origin = gateway
            .lease_app_origin("local", "demo", "demo.orqella.localhost")
            .await
            .unwrap();
        let (events, mut received) = mpsc::unbounded_channel();
        gateway.set_app_view_opener(recording_opener(events));
        let document = Uuid::new_v4();
        let mut stream = watch_document(&client, &gateway, document).await;
        let destination = local_destination("demo", SESSION_HEX);

        let first_id = Uuid::new_v4();
        let (mut first_stopped, mut first_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: first_id,
                origin: &origin,
                destination: Some(destination.clone()),
                cookie: "orqella_app_access=first; HttpOnly; Path=/",
            },
        )
        .await;
        let second_id = Uuid::new_v4();
        let (mut second_stopped, mut second_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: second_id,
                origin: &origin,
                destination: Some(destination.clone()),
                cookie: "orqella_app_access=second; HttpOnly; Path=/",
            },
        )
        .await;
        assert!(received.try_recv().is_err());
        assert!(matches!(
            first_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            second_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "focus", "id": first_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        first_raised.recv().await.unwrap();
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "focus", "id": second_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        second_raised.recv().await.unwrap();

        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": second_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        second_stopped.await.unwrap();
        assert_eq!(
            stream.chunk().await.unwrap().unwrap(),
            format!("{second_id}\n")
        );
        assert!(matches!(
            first_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "focus", "id": first_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        first_raised.recv().await.unwrap();

        let pending_document_a = Uuid::new_v4();
        let pending_document_b = Uuid::new_v4();
        let mut pending_stream_a = watch_document(&client, &gateway, pending_document_a).await;
        let pending_stream_b = watch_document(&client, &gateway, pending_document_b).await;
        let pending_first = Uuid::new_v4();
        let (open_pending_first, opened_pending_first, _) = open_pending(
            &client,
            &gateway,
            &mut received,
            pending_document_a,
            pending_first,
            &origin,
            Some(destination.clone()),
        )
        .await;
        let pending_second = Uuid::new_v4();
        let (open_pending_second, mut opened_pending_second, _) = open_pending(
            &client,
            &gateway,
            &mut received,
            pending_document_b,
            pending_second,
            &origin,
            Some(destination.clone()),
        )
        .await;
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": pending_first}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        assert_eq!(open_pending_first.await.unwrap().unwrap().status(), 409);
        opened_pending_first.stopped.await.unwrap();
        assert_eq!(
            pending_stream_a.chunk().await.unwrap().unwrap(),
            format!("{pending_first}\n")
        );
        assert!(matches!(
            opened_pending_second.stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(!open_pending_second.is_finished());
        drop(pending_stream_b);
        assert_eq!(open_pending_second.await.unwrap().unwrap().status(), 409);
        opened_pending_second.stopped.await.unwrap();
        assert!(matches!(
            first_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "focus", "id": first_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        first_raised.recv().await.unwrap();
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": first_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        first_stopped.await.unwrap();
        assert_eq!(
            stream.chunk().await.unwrap().unwrap(),
            format!("{first_id}\n")
        );
        gateway.stop().await;
    }

    #[tokio::test]
    async fn changed_destination_same_origin_is_refused_until_last_close() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let origin = gateway
            .lease_app_origin("local", "demo", "demo.orqella.localhost")
            .await
            .unwrap();
        let host = origin.trim_end_matches('/').to_owned();
        let (events, mut received) = mpsc::unbounded_channel();
        gateway.set_app_view_opener(recording_opener(events));
        let document = Uuid::new_v4();
        let mut stream = watch_document(&client, &gateway, document).await;
        let views = &gateway.manager.views;
        let path: axum::http::Uri = "/panel".parse().unwrap();

        let original_destination = local_destination("demo", SESSION_HEX);
        let original_id = Uuid::new_v4();
        let (mut old_stopped, mut old_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: original_id,
                origin: &origin,
                destination: Some(original_destination.clone()),
                cookie: "orqella_app_access=original; HttpOnly; Path=/",
            },
        )
        .await;
        let mut original_cookie = HeaderMap::new();
        original_cookie.insert(
            COOKIE,
            HeaderValue::from_static("orqella_app_access=original"),
        );
        let original_request = views.request(&host, &path, &original_cookie).unwrap();
        assert_eq!(
            request_fields(&original_request),
            (original_id, false, host.clone())
        );
        let old_profile = original_request.profile;
        {
            let profile_cookie = views.profile_cookie.lock().unwrap();
            assert_eq!(profile_cookie.get(&host).unwrap().profile, old_profile);
            assert_eq!(
                profile_cookie.get(&host).unwrap().cookie,
                "orqella_app_access=original"
            );
        }

        let changed_binding = destination_key(
            "home",
            "local",
            "demo",
            "home",
            &hex64('c'),
            "demo.orqella.localhost",
            SESSION_HEX,
        );
        let changed_session = local_destination("demo", &hex64('d'));
        let changed_hub = destination_key(
            "otherhub",
            "local",
            "demo",
            "otherhub",
            BINDING_HEX,
            "demo.orqella.localhost",
            SESSION_HEX,
        );
        let new_destination = changed_binding.clone();
        for destination in [changed_binding, changed_session, changed_hub]
            .into_iter()
            .map(Some)
            .chain(std::iter::once(None))
        {
            let attempted_id = Uuid::new_v4();
            let code = Uuid::new_v4().simple().to_string();
            let mut body = json!({
                "action": "open",
                "document": document,
                "id": attempted_id,
                "url": format!("{origin}?__orqella_access={code}"),
            });
            if let Some(destination) = destination {
                body["destination"] = json!(destination);
            }
            assert_eq!(
                native_request(&client, &gateway, body)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                409
            );
            assert!(
                received.try_recv().is_err(),
                "refused launch must not invoke the opener"
            );
            let uri: axum::http::Uri = format!("/?__orqella_access={code}").parse().unwrap();
            assert_eq!(
                views.request(&host, &uri, &document_headers()),
                None,
                "refused launch must not register or redeem its grant"
            );
            let routed = views.request(&host, &path, &original_cookie).unwrap();
            assert_eq!(request_fields(&routed), (original_id, false, host.clone()));
            assert_eq!(routed.profile, old_profile);
            {
                let profile_cookie = views.profile_cookie.lock().unwrap();
                assert_eq!(profile_cookie.get(&host).unwrap().profile, old_profile);
                assert_eq!(
                    profile_cookie.get(&host).unwrap().cookie,
                    "orqella_app_access=original"
                );
            }
            assert!(matches!(
                old_stopped.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ));
            assert_eq!(views.current.lock().unwrap().len(), 1);
            assert!(!views.current.lock().unwrap().contains_key(&attempted_id));
        }
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "focus", "id": original_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        old_raised.recv().await.unwrap();

        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": original_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        old_stopped.await.unwrap();
        assert_eq!(
            stream.chunk().await.unwrap().unwrap(),
            format!("{original_id}\n")
        );
        assert!(views.current.lock().unwrap().is_empty());
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host));
        assert_eq!(views.request(&host, &path, &original_cookie), None);

        let new_id = Uuid::new_v4();
        let (new_stopped, mut new_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: new_id,
                origin: &origin,
                destination: Some(new_destination.clone()),
                cookie: "orqella_app_access=renewed; HttpOnly; Path=/",
            },
        )
        .await;
        let mut renewed_cookie = HeaderMap::new();
        renewed_cookie.insert(
            COOKIE,
            HeaderValue::from_static("orqella_app_access=renewed"),
        );
        let renewed = views.request(&host, &path, &renewed_cookie).unwrap();
        assert_eq!(request_fields(&renewed), (new_id, false, host.clone()));
        assert_eq!(
            renewed.profile,
            views.current.lock().unwrap().get(&new_id).unwrap().profile
        );
        assert_ne!(renewed.profile, old_profile);
        {
            let profile_cookie = views.profile_cookie.lock().unwrap();
            assert_eq!(profile_cookie.get(&host).unwrap().profile, renewed.profile);
            assert_eq!(
                profile_cookie.get(&host).unwrap().cookie,
                "orqella_app_access=renewed"
            );
        }
        assert_eq!(views.request(&host, &path, &original_cookie), None);
        assert_eq!(
            focus_destination(&client, &gateway, &new_destination).await,
            204
        );
        new_raised.recv().await.unwrap();
        assert_eq!(
            focus_destination(&client, &gateway, &original_destination).await,
            404
        );
        assert_eq!(
            native_request(&client, &gateway, json!({"action": "close", "id": new_id}),)
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        new_stopped.await.unwrap();
        assert_eq!(
            stream.chunk().await.unwrap().unwrap(),
            format!("{new_id}\n")
        );
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host));
        gateway.stop().await;
    }

    #[tokio::test]
    async fn legacy_none_group_forbids_mixing_modern_destination_on_same_origin() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let origin = gateway
            .lease_app_origin("local", "legacy", "legacy.orqella.localhost")
            .await
            .unwrap();
        let host = origin.trim_end_matches('/').to_owned();
        let (events, mut received) = mpsc::unbounded_channel();
        gateway.set_app_view_opener(recording_opener(events));
        let document = Uuid::new_v4();
        let mut stream = watch_document(&client, &gateway, document).await;
        let views = &gateway.manager.views;
        let path: axum::http::Uri = "/panel".parse().unwrap();

        let first_id = Uuid::new_v4();
        let (mut first_stopped, first_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: first_id,
                origin: &origin,
                destination: None,
                cookie: "orqella_app_access=legacy-one; HttpOnly; Path=/",
            },
        )
        .await;
        drop(first_raised);
        let mut first_cookie = HeaderMap::new();
        first_cookie.insert(
            COOKIE,
            HeaderValue::from_static("orqella_app_access=legacy-one"),
        );
        let legacy_profile = views.request(&host, &path, &first_cookie).unwrap().profile;

        let second_id = Uuid::new_v4();
        let (mut second_stopped, second_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: second_id,
                origin: &origin,
                destination: None,
                cookie: "orqella_app_access=legacy-two; HttpOnly; Path=/",
            },
        )
        .await;
        drop(second_raised);
        let mut second_cookie = HeaderMap::new();
        second_cookie.insert(
            COOKIE,
            HeaderValue::from_static("orqella_app_access=legacy-two"),
        );
        assert_eq!(
            views.request(&host, &path, &first_cookie).unwrap().profile,
            legacy_profile
        );
        assert_eq!(
            views.request(&host, &path, &second_cookie).unwrap().profile,
            legacy_profile
        );
        assert_eq!(views.current.lock().unwrap().len(), 2);
        {
            let profile_cookie = views.profile_cookie.lock().unwrap();
            assert_eq!(profile_cookie.get(&host).unwrap().profile, legacy_profile);
            assert_eq!(
                profile_cookie.get(&host).unwrap().cookie,
                "orqella_app_access=legacy-two"
            );
        }

        let modern_destination = local_destination("legacy", SESSION_HEX);
        let attempted_id = Uuid::new_v4();
        let code = Uuid::new_v4().simple().to_string();
        let body = json!({
            "action": "open",
            "document": document,
            "id": attempted_id,
            "url": format!("{origin}?__orqella_access={code}"),
            "destination": modern_destination.clone(),
        });
        assert_eq!(
            native_request(&client, &gateway, body)
                .send()
                .await
                .unwrap()
                .status(),
            409
        );
        assert!(received.try_recv().is_err());
        let uri: axum::http::Uri = format!("/?__orqella_access={code}").parse().unwrap();
        assert_eq!(views.request(&host, &uri, &document_headers()), None);
        assert!(matches!(
            first_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            second_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(views.current.lock().unwrap().len(), 2);
        assert!(!views.current.lock().unwrap().contains_key(&attempted_id));
        assert_eq!(
            request_fields(&views.request(&host, &path, &first_cookie).unwrap()),
            (first_id, false, host.clone())
        );
        assert_eq!(
            request_fields(&views.request(&host, &path, &second_cookie).unwrap()),
            (second_id, false, host.clone())
        );
        {
            let profile_cookie = views.profile_cookie.lock().unwrap();
            assert_eq!(profile_cookie.get(&host).unwrap().profile, legacy_profile);
            assert_eq!(
                profile_cookie.get(&host).unwrap().cookie,
                "orqella_app_access=legacy-two"
            );
        }

        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": second_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        second_stopped.await.unwrap();
        assert_eq!(
            stream.chunk().await.unwrap().unwrap(),
            format!("{second_id}\n")
        );
        assert!(matches!(
            first_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": first_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        first_stopped.await.unwrap();
        assert_eq!(
            stream.chunk().await.unwrap().unwrap(),
            format!("{first_id}\n")
        );
        assert!(views.current.lock().unwrap().is_empty());
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host));

        let modern_id = Uuid::new_v4();
        let (modern_stopped, mut modern_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: modern_id,
                origin: &origin,
                destination: Some(modern_destination.clone()),
                cookie: "orqella_app_access=modern; HttpOnly; Path=/",
            },
        )
        .await;
        let mut modern_cookie = HeaderMap::new();
        modern_cookie.insert(
            COOKIE,
            HeaderValue::from_static("orqella_app_access=modern"),
        );
        let modern_request = views.request(&host, &path, &modern_cookie).unwrap();
        assert_eq!(
            request_fields(&modern_request),
            (modern_id, false, host.clone())
        );
        assert_ne!(modern_request.profile, legacy_profile);
        assert_eq!(views.request(&host, &path, &first_cookie), None);
        assert_eq!(
            focus_destination(&client, &gateway, &modern_destination).await,
            204
        );
        modern_raised.recv().await.unwrap();
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": modern_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        modern_stopped.await.unwrap();
        assert_eq!(
            stream.chunk().await.unwrap().unwrap(),
            format!("{modern_id}\n")
        );
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host));
        gateway.stop().await;
    }

    #[tokio::test]
    async fn same_origin_views_are_bounded_without_eviction() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let origin = gateway
            .lease_app_origin("local", "demo", "demo.orqella.localhost")
            .await
            .unwrap();
        let (events, mut received) = mpsc::unbounded_channel();
        gateway.set_app_view_opener(recording_opener(events));
        let document = Uuid::new_v4();
        let _stream = watch_document(&client, &gateway, document).await;
        let mut opened = Vec::new();
        for index in 0..128 {
            let id = Uuid::new_v4();
            let (stopped, raised) = open_accepted(
                &client,
                &gateway,
                &mut received,
                OpenSpec {
                    document,
                    id,
                    origin: &origin,
                    destination: None,
                    cookie: &format!("orqella_app_access=view{index}; HttpOnly; Path=/"),
                },
            )
            .await;
            drop(raised);
            opened.push((id, stopped));
        }
        assert!(received.try_recv().is_err());
        for (_, stopped) in &mut opened {
            assert!(matches!(
                stopped.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ));
        }

        let overflow = |id| {
            let code = Uuid::new_v4().simple().to_string();
            json!({
                "action": "open",
                "document": document,
                "id": id,
                "url": format!("{origin}?__orqella_access={code}"),
            })
        };
        let overflow_id = Uuid::new_v4();
        assert_eq!(
            native_request(&client, &gateway, overflow(overflow_id))
                .send()
                .await
                .unwrap()
                .status(),
            429
        );
        assert!(received.try_recv().is_err());
        for (_, stopped) in &mut opened {
            assert!(matches!(
                stopped.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ));
        }

        let (closed_id, closed_stopped) = opened.remove(0);
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": closed_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        closed_stopped.await.unwrap();
        assert_eq!(opened.len(), 127);

        let replacement_id = Uuid::new_v4();
        let replacement_stopped = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: replacement_id,
                origin: &origin,
                destination: None,
                cookie: "orqella_app_access=replacement; HttpOnly; Path=/",
            },
        )
        .await;
        drop(replacement_stopped.1);
        opened.push((replacement_id, replacement_stopped.0));
        assert_eq!(opened.len(), 128);
        assert_eq!(
            native_request(&client, &gateway, overflow(Uuid::new_v4()))
                .send()
                .await
                .unwrap()
                .status(),
            429
        );
        assert!(received.try_recv().is_err());
        gateway.stop().await;
        for (_, stopped) in opened {
            stopped.await.unwrap();
        }
    }

    #[tokio::test]
    async fn same_origin_sibling_grants_share_latest_profile_cookie_until_last_close() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let origin = gateway
            .lease_app_origin("local", "demo", "demo.orqella.localhost")
            .await
            .unwrap();
        let host = origin.trim_end_matches('/').to_owned();
        let (events, mut received) = mpsc::unbounded_channel();
        gateway.set_app_view_opener(recording_opener(events));
        let document = Uuid::new_v4();
        let mut stream = watch_document(&client, &gateway, document).await;
        let views = &gateway.manager.views;
        let path: axum::http::Uri = "/panel".parse().unwrap();

        let first_id = Uuid::new_v4();
        let (open_first, mut opened_first, first_code) = open_pending(
            &client,
            &gateway,
            &mut received,
            document,
            first_id,
            &origin,
            None,
        )
        .await;
        let second_id = Uuid::new_v4();
        let (open_second, opened_second, second_code) = open_pending(
            &client,
            &gateway,
            &mut received,
            document,
            second_id,
            &origin,
            None,
        )
        .await;
        let first_uri: axum::http::Uri =
            format!("/?__orqella_access={first_code}").parse().unwrap();
        let second_uri: axum::http::Uri =
            format!("/?__orqella_access={second_code}").parse().unwrap();
        let headers = document_headers();
        assert_eq!(
            request_key(views.request(&host, &first_uri, &headers)),
            Some((first_id, true, host.clone()))
        );
        assert_eq!(
            request_key(views.request(&host, &second_uri, &headers)),
            Some((second_id, true, host.clone()))
        );
        let mut non_document = document_headers();
        non_document.insert("sec-fetch-dest", HeaderValue::from_static("iframe"));
        assert_eq!(views.request(&host, &second_uri, &non_document), None);

        let mut redemption = document_headers();
        let first_grant = views.request(&host, &first_uri, &redemption).unwrap();
        assert_eq!(request_fields(&first_grant), (first_id, true, host.clone()));
        redemption.insert(
            SET_COOKIE,
            HeaderValue::from_static("orqella_app_access=first; HttpOnly; Path=/"),
        );
        views.rewrite(&first_grant, &mut redemption);
        opened_first.ready.send(()).unwrap();
        assert_eq!(open_first.await.unwrap().unwrap().status(), 204);
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "accept", "id": first_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );

        let mut with_cookie = document_headers();
        with_cookie.insert(COOKIE, HeaderValue::from_static("orqella_app_access=first"));
        assert_eq!(
            request_key(views.request(&host, &second_uri, &with_cookie)),
            Some((second_id, true, host.clone()))
        );
        let mut iframe_with_cookie = with_cookie.clone();
        iframe_with_cookie.insert("sec-fetch-dest", HeaderValue::from_static("iframe"));
        assert_eq!(
            request_key(views.request(&host, &second_uri, &iframe_with_cookie)),
            Some((first_id, false, host.clone()))
        );

        let mut redemption = document_headers();
        let second_grant = views.request(&host, &second_uri, &redemption).unwrap();
        assert_eq!(
            request_fields(&second_grant),
            (second_id, true, host.clone())
        );
        assert_eq!(
            first_grant.profile, second_grant.profile,
            "concurrent same-origin views share one profile generation"
        );
        redemption.insert(
            SET_COOKIE,
            HeaderValue::from_static("orqella_app_access=second; HttpOnly; Path=/"),
        );
        views.rewrite(&second_grant, &mut redemption);
        opened_second.ready.send(()).unwrap();
        assert_eq!(open_second.await.unwrap().unwrap().status(), 204);
        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "accept", "id": second_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );

        let mut second_cookie = HeaderMap::new();
        second_cookie.insert(
            COOKIE,
            HeaderValue::from_static("orqella_app_access=second"),
        );
        let captured_owner = views.request(&host, &path, &second_cookie).unwrap();
        assert_eq!(
            request_fields(&captured_owner),
            (second_id, false, host.clone())
        );
        assert_eq!(captured_owner.profile, first_grant.profile);

        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": second_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        opened_second.stopped.await.unwrap();
        assert_eq!(
            stream.chunk().await.unwrap().unwrap(),
            format!("{second_id}\n")
        );
        assert!(matches!(
            opened_first.stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));

        let owner = views.request(&host, &path, &second_cookie).unwrap();
        assert_eq!(request_fields(&owner), (first_id, false, host.clone()));
        assert_eq!(owner.profile, first_grant.profile);
        let mut retained_response = HeaderMap::new();
        retained_response.insert(
            SET_COOKIE,
            HeaderValue::from_static(
                "login=retained; Path=/panel; Domain=example.test; SECURE; Partitioned; SameSite=None",
            ),
        );
        views.rewrite(&captured_owner, &mut retained_response);
        assert_eq!(
            retained_response[SET_COOKIE],
            HeaderValue::from_static("login=retained; Path=/panel; SameSite=Lax")
        );
        let mut first_cookie = HeaderMap::new();
        first_cookie.insert(
            COOKIE,
            HeaderValue::from_static("other=value; orqella_app_access=first"),
        );
        assert_eq!(
            request_key(views.request(&host, &path, &first_cookie)),
            Some((first_id, false, host.clone()))
        );
        let mut response = HeaderMap::new();
        response.insert(
            SET_COOKIE,
            HeaderValue::from_static(
                "login=survivor; Path=/panel; Max-Age=60; HttpOnly; Domain=example.test; SECURE; Partitioned; SameSite=None",
            ),
        );
        response.append(
            SET_COOKIE,
            HeaderValue::from_static("strict=1; SameSite=Strict; Secure"),
        );
        views.rewrite(&owner, &mut response);
        assert_eq!(
            response.get_all(SET_COOKIE).iter().collect::<Vec<_>>(),
            [
                "login=survivor; Path=/panel; Max-Age=60; HttpOnly; SameSite=Lax",
                "strict=1; SameSite=Strict; Secure"
            ]
        );

        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": first_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        opened_first.stopped.await.unwrap();
        assert_eq!(
            stream.chunk().await.unwrap().unwrap(),
            format!("{first_id}\n")
        );
        assert_eq!(views.request(&host, &path, &second_cookie), None);
        assert_eq!(views.request(&host, &path, &first_cookie), None);
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host));
        let blocked_cookie = HeaderValue::from_static(
            "login=blocked; Path=/; Domain=example.test; SECURE; Partitioned; SameSite=None",
        );
        let mut blocked = HeaderMap::new();
        blocked.insert(SET_COOKIE, blocked_cookie.clone());
        views.rewrite(&captured_owner, &mut blocked);
        assert_eq!(blocked[SET_COOKIE], blocked_cookie);
        views.rewrite(&owner, &mut blocked);
        assert_eq!(blocked[SET_COOKIE], blocked_cookie);
        gateway.stop().await;
    }

    #[tokio::test]
    async fn late_responses_from_closed_profile_do_not_mutate_new_same_origin_group() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let origin = gateway
            .lease_app_origin("local", "demo", "demo.orqella.localhost")
            .await
            .unwrap();
        let host = origin.trim_end_matches('/').to_owned();
        let (events, mut received) = mpsc::unbounded_channel();
        gateway.set_app_view_opener(recording_opener(events));
        let document = Uuid::new_v4();
        let _stream = watch_document(&client, &gateway, document).await;
        let views = &gateway.manager.views;
        let path: axum::http::Uri = "/panel".parse().unwrap();

        let old_id = Uuid::new_v4();
        let (old_stopped, old_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: old_id,
                origin: &origin,
                destination: None,
                cookie: "orqella_app_access=old; HttpOnly; Path=/",
            },
        )
        .await;
        drop(old_raised);
        let mut old_cookie = HeaderMap::new();
        old_cookie.insert(COOKIE, HeaderValue::from_static("orqella_app_access=old"));
        let old_ordinary = views.request(&host, &path, &old_cookie).unwrap();
        assert_eq!(request_fields(&old_ordinary), (old_id, false, host.clone()));

        let old_pending_id = Uuid::new_v4();
        let (old_pending_open, old_pending_opened, old_pending_code) = open_pending(
            &client,
            &gateway,
            &mut received,
            document,
            old_pending_id,
            &origin,
            None,
        )
        .await;
        let old_pending_uri: axum::http::Uri = format!("/?__orqella_access={old_pending_code}")
            .parse()
            .unwrap();
        let old_redeem = views
            .request(&host, &old_pending_uri, &document_headers())
            .unwrap();
        assert_eq!(
            request_fields(&old_redeem),
            (old_pending_id, true, host.clone())
        );
        assert_eq!(
            old_ordinary.profile, old_redeem.profile,
            "old responses were captured from one live profile generation"
        );

        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": old_pending_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        assert_eq!(old_pending_open.await.unwrap().unwrap().status(), 409);
        old_pending_opened.stopped.await.unwrap();
        assert_eq!(
            native_request(&client, &gateway, json!({"action": "close", "id": old_id}),)
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        old_stopped.await.unwrap();
        assert!(views.current.lock().unwrap().is_empty());
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host));

        let new_id = Uuid::new_v4();
        let (new_open, new_opened, new_code) = open_pending(
            &client,
            &gateway,
            &mut received,
            document,
            new_id,
            &origin,
            None,
        )
        .await;
        let new_uri: axum::http::Uri = format!("/?__orqella_access={new_code}").parse().unwrap();
        let new_grant = views.request(&host, &new_uri, &document_headers()).unwrap();
        assert_eq!(request_fields(&new_grant), (new_id, true, host.clone()));
        assert_ne!(new_grant.profile, old_ordinary.profile);
        assert_ne!(new_grant.profile, old_redeem.profile);

        let stale_ordinary = HeaderValue::from_static(
            "login=stale; Path=/; Domain=example.test; SECURE; Partitioned; SameSite=None",
        );
        let mut late_ordinary = HeaderMap::new();
        late_ordinary.insert(SET_COOKIE, stale_ordinary.clone());
        views.rewrite(&old_ordinary, &mut late_ordinary);
        assert_eq!(late_ordinary[SET_COOKIE], stale_ordinary);

        let mut late_redeem = HeaderMap::new();
        late_redeem.insert(
            SET_COOKIE,
            HeaderValue::from_static("orqella_app_access=stale; HttpOnly; Path=/"),
        );
        views.rewrite(&old_redeem, &mut late_redeem);
        let mut stale_cookie = HeaderMap::new();
        stale_cookie.insert(COOKIE, HeaderValue::from_static("orqella_app_access=stale"));
        assert_eq!(views.request(&host, &path, &stale_cookie), None);
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host));
        assert_eq!(
            request_key(views.request(&host, &new_uri, &document_headers())),
            Some((new_id, true, host.clone()))
        );

        let mut fresh_redeem = HeaderMap::new();
        fresh_redeem.insert(
            SET_COOKIE,
            HeaderValue::from_static("orqella_app_access=fresh; HttpOnly; Path=/"),
        );
        views.rewrite(&new_grant, &mut fresh_redeem);
        new_opened.ready.send(()).unwrap();
        assert_eq!(new_open.await.unwrap().unwrap().status(), 204);
        let mut fresh_cookie = HeaderMap::new();
        fresh_cookie.insert(COOKIE, HeaderValue::from_static("orqella_app_access=fresh"));
        assert_eq!(
            request_key(views.request(&host, &path, &fresh_cookie)),
            Some((new_id, false, host.clone()))
        );
        assert_eq!(
            native_request(&client, &gateway, json!({"action": "close", "id": new_id}),)
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        new_opened.stopped.await.unwrap();
        assert_eq!(views.request(&host, &path, &fresh_cookie), None);
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host));
        gateway.stop().await;
    }

    #[tokio::test]
    async fn redeem_response_after_cancel_updates_shared_profile_without_resurrecting_view() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let origin = gateway
            .lease_app_origin("local", "demo", "demo.orqella.localhost")
            .await
            .unwrap();
        let host = origin.trim_end_matches('/').to_owned();
        let (events, mut received) = mpsc::unbounded_channel();
        gateway.set_app_view_opener(recording_opener(events));
        let document = Uuid::new_v4();
        let _stream = watch_document(&client, &gateway, document).await;
        let views = &gateway.manager.views;
        let path: axum::http::Uri = "/panel".parse().unwrap();

        let survivor_id = Uuid::new_v4();
        let (mut survivor_stopped, survivor_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: survivor_id,
                origin: &origin,
                destination: None,
                cookie: "orqella_app_access=survivor; HttpOnly; Path=/",
            },
        )
        .await;
        drop(survivor_raised);

        let canceled_id = Uuid::new_v4();
        let (canceled_open, canceled_opened, canceled_code) = open_pending(
            &client,
            &gateway,
            &mut received,
            document,
            canceled_id,
            &origin,
            None,
        )
        .await;
        let canceled_uri: axum::http::Uri = format!("/?__orqella_access={canceled_code}")
            .parse()
            .unwrap();
        let grant = views
            .request(&host, &canceled_uri, &document_headers())
            .unwrap();
        assert_eq!(request_fields(&grant), (canceled_id, true, host.clone()));

        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": canceled_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        assert_eq!(canceled_open.await.unwrap().unwrap().status(), 409);
        canceled_opened.stopped.await.unwrap();
        assert!(matches!(
            survivor_stopped.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(!views.current.lock().unwrap().contains_key(&canceled_id));

        let mut late_redeem = HeaderMap::new();
        late_redeem.insert(
            SET_COOKIE,
            HeaderValue::from_static("orqella_app_access=late; HttpOnly; Path=/"),
        );
        views.rewrite(&grant, &mut late_redeem);
        assert!(!views.current.lock().unwrap().contains_key(&canceled_id));
        let mut late_cookie = HeaderMap::new();
        late_cookie.insert(COOKIE, HeaderValue::from_static("orqella_app_access=late"));
        let routed = views.request(&host, &path, &late_cookie).unwrap();
        assert_eq!(request_fields(&routed), (survivor_id, false, host.clone()));
        assert_eq!(routed.profile, grant.profile);
        assert_eq!(
            views
                .profile_cookie
                .lock()
                .unwrap()
                .get(&host)
                .map(|cookie| cookie.profile),
            Some(grant.profile)
        );
        assert_eq!(
            views
                .profile_cookie
                .lock()
                .unwrap()
                .get(&host)
                .map(|cookie| cookie.cookie.as_str()),
            Some("orqella_app_access=late")
        );

        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": survivor_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        survivor_stopped.await.unwrap();
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host));
        assert_eq!(views.request(&host, &path, &late_cookie), None);

        let mut too_late = HeaderMap::new();
        too_late.insert(
            SET_COOKIE,
            HeaderValue::from_static("orqella_app_access=too-late; HttpOnly; Path=/"),
        );
        views.rewrite(&grant, &mut too_late);
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host));
        gateway.stop().await;
    }

    #[tokio::test]
    async fn profile_cookie_is_isolated_between_origins() {
        let gateway = Gateway::start(GatewayConfig::local(0)).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let origin_a = gateway
            .lease_app_origin("local", "demo", "demo.orqella.localhost")
            .await
            .unwrap();
        let origin_b = gateway
            .lease_app_origin("local", "other", "other.orqella.localhost")
            .await
            .unwrap();
        let host_a = origin_a.trim_end_matches('/').to_owned();
        let host_b = origin_b.trim_end_matches('/').to_owned();
        let (events, mut received) = mpsc::unbounded_channel();
        gateway.set_app_view_opener(recording_opener(events));
        let document = Uuid::new_v4();
        let _stream = watch_document(&client, &gateway, document).await;

        let first_id = Uuid::new_v4();
        let (first_stopped, first_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: first_id,
                origin: &origin_a,
                destination: None,
                cookie: "orqella_app_access=demo; HttpOnly; Path=/",
            },
        )
        .await;
        drop(first_raised);
        let second_id = Uuid::new_v4();
        let (second_stopped, second_raised) = open_accepted(
            &client,
            &gateway,
            &mut received,
            OpenSpec {
                document,
                id: second_id,
                origin: &origin_b,
                destination: None,
                cookie: "orqella_app_access=other; HttpOnly; Path=/",
            },
        )
        .await;
        drop(second_raised);

        let views = &gateway.manager.views;
        let path: axum::http::Uri = "/panel".parse().unwrap();
        let cookie_a = HeaderValue::from_static("orqella_app_access=demo");
        let cookie_b = HeaderValue::from_static("orqella_app_access=other");
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, cookie_b.clone());
        assert_eq!(views.request(&host_a, &path, &headers), None);
        headers.insert(COOKIE, cookie_a.clone());
        assert_eq!(views.request(&host_b, &path, &headers), None);
        assert_eq!(
            request_key(views.request(&host_a, &path, &headers)),
            Some((first_id, false, host_a.clone()))
        );
        headers.insert(COOKIE, cookie_b.clone());
        assert_eq!(
            request_key(views.request(&host_b, &path, &headers)),
            Some((second_id, false, host_b.clone()))
        );

        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": first_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        first_stopped.await.unwrap();
        headers.insert(COOKIE, cookie_a.clone());
        assert_eq!(views.request(&host_a, &path, &headers), None);
        headers.insert(COOKIE, cookie_b.clone());
        assert_eq!(
            request_key(views.request(&host_b, &path, &headers)),
            Some((second_id, false, host_b.clone()))
        );
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host_a));
        assert!(views.profile_cookie.lock().unwrap().contains_key(&host_b));

        assert_eq!(
            native_request(
                &client,
                &gateway,
                json!({"action": "close", "id": second_id}),
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        second_stopped.await.unwrap();
        headers.insert(COOKIE, cookie_b.clone());
        assert_eq!(views.request(&host_b, &path, &headers), None);
        assert!(!views.profile_cookie.lock().unwrap().contains_key(&host_b));
        gateway.stop().await;
    }
}
