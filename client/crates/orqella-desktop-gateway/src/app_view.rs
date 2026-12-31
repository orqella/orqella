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
    documents: Mutex<HashMap<Uuid, mpsc::Sender<String>>>,
}

struct Active {
    origin: String,
    target: Url,
    accepted: bool,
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
    Reuse {
        document: Uuid,
        url: Url,
    },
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
        if let Some(active) = self.current.lock().expect("app view").remove(&id) {
            let _ = active.events.try_send(format!("{id}\n"));
        }
    }

    // Only the document redeeming this specific launch can establish which
    // app-access cookie identifies the isolated first-party WebView.
    pub(super) fn request(
        &self,
        origin: &str,
        uri: &axum::http::Uri,
        headers: &HeaderMap,
    ) -> Option<(Uuid, bool)> {
        let current = self.current.lock().expect("app view");
        let (&id, active) = current.iter().find(|(_, a)| a.origin == origin)?;
        if !active.code.is_empty()
            && headers
                .get("sec-fetch-dest")
                .is_some_and(|v| v == "document")
            && uri
                .query()?
                .split('&')
                .next()?
                .strip_prefix("__orqella_access=")
                == Some(active.code.as_str())
        {
            return Some((id, true));
        }
        let cookie = active.cookie.as_deref()?;
        headers
            .get(COOKIE)?
            .to_str()
            .ok()?
            .split(';')
            .any(|c| c.trim() == cookie)
            .then_some((id, false))
    }

    pub(super) fn rewrite(&self, (id, redeem): (Uuid, bool), headers: &mut HeaderMap) {
        let mut current = self.current.lock().expect("app view");
        let Some(active) = current.get_mut(&id) else {
            return;
        };
        if redeem {
            if !active.code.is_empty()
                && let Some(cookie) = headers
                    .get_all(SET_COOKIE)
                    .iter()
                    .filter_map(|v| v.to_str().ok()?.split(';').next())
                    .find(|s| s.starts_with("orqella_app_access="))
            {
                active.cookie = Some(cookie.to_owned());
                active.code.clear();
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
    let (document, id, url, handoff) = match command {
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
                .and_then(|v| v.focus.as_ref())
                .is_some_and(|tx| tx.try_send(()).is_ok())
            {
                return StatusCode::NO_CONTENT.into_response();
            }
            return StatusCode::CONFLICT.into_response();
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
        } => (document, id, url, handoff),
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
    let (events, previous) = {
        let documents = views.documents.lock().expect("app documents");
        let Some(events) = documents.get(&document).filter(|tx| !tx.is_closed()) else {
            return StatusCode::GONE.into_response();
        };
        let mut current = views.current.lock().expect("app view");
        if current.contains_key(&id) {
            return StatusCode::CONFLICT.into_response();
        }
        let previous = current
            .iter()
            .find(|(_, a)| a.origin == origin)
            .map(|(&id, _)| id)
            .and_then(|id| current.remove(&id).map(|active| (id, active)));
        current.insert(
            id,
            Active {
                origin,
                target,
                accepted: false,
                events: events.clone(),
                code,
                cookie: None,
                _cancel: cancel,
                focus: None,
                confirm: None,
                accept: None,
            },
        );
        (events.clone(), previous)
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
        if let Some((id, active)) = previous {
            views.current.lock().expect("app view").insert(id, active);
        }
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // Schedule the new view before retiring the old one so GTK can reuse
    // the same top-level window for a new destination or fresh handoff.
    if let Some((id, active)) = previous {
        let _ = active.events.try_send(format!("{id}\n"));
        drop(active);
    }
    let (tx, rx) = oneshot::channel();
    // Until acceptance the originating reader owns the launch. Afterwards,
    // only explicit close, replacement or native disconnect retires it.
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
        let last = views.current.lock().expect("app view").remove(&id);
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
        let (ready, stopped, navigated, notify, mut raised) = received.recv().await.unwrap();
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
        views.rewrite(grant, &mut headers);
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
        views.rewrite(owner, &mut headers);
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
        assert_eq!(views.request(host, &path, &headers), Some(owner));
        let mut next = open;
        next["document"] = json!(document);
        next["id"] = json!(Uuid::new_v4());
        let pending = tokio::spawn(request(next).send());
        let (_ready, cancelled, _, _, _) = received.recv().await.unwrap();
        notify("Stale".into(), String::new());
        assert!(notifications.try_recv().is_err());
        stopped.await.unwrap();
        assert_eq!(
            next_stream.chunk().await.unwrap().unwrap(),
            format!("{id}\n")
        );
        assert!(matches!(
            peer_stopped.try_recv(),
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
        views.rewrite(owner, &mut headers);
        assert_eq!(headers[SET_COOKIE], cookie);
        gateway.stop().await;
        cancelled.await.unwrap();
        let _ = pending.await.unwrap();
    }
}
