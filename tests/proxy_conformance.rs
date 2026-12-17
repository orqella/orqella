use axum::Router;
use axum::body::Body;
use axum::extract::OriginalUri;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use orqella::config::{Config, Paths};
use orqella::http::{AppState, router};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

async fn mock_ws(ws: WebSocketUpgrade, headers: HeaderMap) -> Response {
    if headers.contains_key(header::COOKIE) {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.on_upgrade(|mut socket| async move {
        while let Some(Ok(message)) = socket.recv().await {
            match message {
                Message::Text(text) if text == "finish" => {
                    socket.send(Message::Close(None)).await.unwrap();
                    break;
                }
                Message::Text(text) => {
                    if socket.send(Message::Text(text)).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    })
}

// Read the server's Close but deliberately withhold the automatic response.
// A raw read observes when the bridge really releases the transport.
async fn stalled_close(
    address: SocketAddr,
    access: &str,
) -> tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream> {
    let mut request = format!("ws://{address}/p/mock/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert(header::COOKIE, access.parse().unwrap());
    request.headers_mut().insert(
        header::HOST,
        HeaderValue::from_static("mock.orqella.localhost"),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket.send(WsMessage::text("finish")).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        WsMessage::Close(None)
    );
    socket.into_inner()
}

async fn authenticated_ws(
    mut ws: WebSocketUpgrade,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Response {
    if headers.get(header::COOKIE).and_then(|h| h.to_str().ok())
        != Some("app=login; preference=dark")
        || headers
            .get(header::SEC_WEBSOCKET_PROTOCOL)
            .and_then(|h| h.to_str().ok())
            != Some("one, two")
        || [
            "x-orqella-peer-token",
            "x-orqella-admin-token",
            "x-orqella-app-mode",
        ]
        .iter()
        .any(|name| headers.contains_key(*name))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let origin = headers[header::ORIGIN].to_str().unwrap();
    let receipt = format!("{origin} {uri}");
    ws.set_selected_protocol(HeaderValue::from_static("two"));
    ws.on_upgrade(move |mut socket| async move {
        socket.send(Message::Text(receipt.into())).await.unwrap();
    })
}

async fn check_app_handshake(address: SocketAddr, node: &str, access: &str, expected_origin: &str) {
    let (path, host) = if node == "local" {
        ("/p/mock", "mock.orqella.localhost")
    } else {
        ("/n/node/p/mock", "mock.node.orqella.localhost")
    };
    let request = |endpoint: &str, cookie: &str| {
        let mut request = format!("ws://{address}{path}/{endpoint}?file=a%2Fb")
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert(header::HOST, host.parse().unwrap());
        headers.insert(header::ORIGIN, format!("http://{host}").parse().unwrap());
        headers.insert(
            header::COOKIE,
            format!("{cookie}; orqella_session=private; app=login; preference=dark")
                .parse()
                .unwrap(),
        );
        request
    };
    for (endpoint, cookie, status) in [
        (
            "authenticated",
            "orqella_app_access=unrelated",
            StatusCode::UNAUTHORIZED,
        ),
        ("refused", access, StatusCode::BAD_GATEWAY),
        ("unoffered", access, StatusCode::BAD_GATEWAY),
    ] {
        let handshake = tokio_tungstenite::connect_async(request(endpoint, cookie)).await;
        assert!(
            matches!(handshake, Err(tokio_tungstenite::tungstenite::Error::Http(reply)) if reply.status() == status),
            "{node} must refuse {endpoint} before Open"
        );
    }
    let mut foreign = request("ws", access);
    foreign.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("https://untrusted.invalid"),
    );
    assert!(matches!(tokio_tungstenite::connect_async(foreign).await,
        Err(tokio_tungstenite::tungstenite::Error::Http(reply)) if reply.status() == StatusCode::FORBIDDEN));
    let mut valid = request("authenticated/a%2Fb", access);
    valid.headers_mut().insert(
        header::SEC_WEBSOCKET_PROTOCOL,
        HeaderValue::from_static("one, two"),
    );
    let (mut socket, response) = tokio_tungstenite::connect_async(valid).await.unwrap();
    assert_eq!(response.headers()[header::SEC_WEBSOCKET_PROTOCOL], "two");
    let receipt = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        receipt,
        WsMessage::text(format!("{expected_origin} /authenticated/a%2Fb?file=a%2Fb"))
    );
}

async fn pending_upgrade(
    addr: SocketAddr,
    host: &str,
    path: &str,
    access: &str,
    entered: &Notify,
) -> tokio::task::JoinHandle<()> {
    let mut request = format!("ws://{addr}{path}/pending")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert(header::HOST, host.parse().unwrap());
    request
        .headers_mut()
        .insert(header::COOKIE, access.parse().unwrap());
    let attempt = tokio::spawn(async move {
        assert!(matches!(tokio_tungstenite::connect_async(request).await,
            Err(tokio_tungstenite::tungstenite::Error::Http(reply)) if reply.status() == StatusCode::FORBIDDEN));
    });
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .expect("upstream saw the handshake");
    assert!(!attempt.is_finished());
    attempt
}

async fn mock_root() -> Response {
    (
        [(header::CONTENT_TYPE, "text/html")],
        "<html><body>mock upstream</body></html>",
    )
        .into_response()
}

async fn mock_headers(headers: HeaderMap) -> Response {
    let peer_token = headers
        .get("x-orqella-peer-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("absent");
    let admin_token = headers
        .get("x-orqella-admin-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("absent");
    (
        [(header::CONTENT_TYPE, "text/plain")],
        format!("peer={peer_token} admin={admin_token}"),
    )
        .into_response()
}

async fn mock_cookie(headers: HeaderMap) -> Response {
    let cookie = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("absent");
    let mut response = (
        [(header::CONTENT_TYPE, "text/plain")],
        format!("cookie={cookie}"),
    )
        .into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("orqella_session=attacker; Path=/"),
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("orqella_app_access=attacker; Path=/"),
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("app_session=ok; Path=/"),
    );
    response
}

async fn mock_origin(headers: HeaderMap) -> Response {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("absent");
    (
        [(header::CONTENT_TYPE, "text/plain")],
        format!("origin={origin}"),
    )
        .into_response()
}

async fn mock_origin_count(headers: HeaderMap) -> Response {
    let values = headers
        .get_all(header::ORIGIN)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect::<Vec<_>>();
    (
        [(header::CONTENT_TYPE, "text/plain")],
        format!(
            "count={} origin={}",
            values.len(),
            values.first().copied().unwrap_or("absent")
        ),
    )
        .into_response()
}

async fn mock_fetch_site(headers: HeaderMap) -> Response {
    let site = headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("absent");
    (
        [(header::CONTENT_TYPE, "text/plain")],
        format!("site={site}"),
    )
        .into_response()
}

async fn mock_path(OriginalUri(uri): OriginalUri) -> String {
    uri.path().to_string()
}

async fn mock_raw(OriginalUri(uri): OriginalUri) -> String {
    uri.path().to_string()
}

async fn mock_sse() -> Response {
    let stream = futures_util::stream::iter(vec![
        Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"data: one\n\n")),
        Ok(axum::body::Bytes::from_static(b"data: two\n\n")),
    ]);
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        Body::from_stream(stream),
    )
        .into_response()
}

async fn start_mock() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    mock_with_pending(Arc::default()).await
}

async fn mock_with_pending(entered: Arc<Notify>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/", get(mock_root))
        .route("/secret", get(|| async { "SECRET" }))
        .route("/headers", get(mock_headers))
        .route("/cookie", get(mock_cookie))
        .route("/origin", get(mock_origin))
        .route("/origin-count", get(mock_origin_count))
        .route("/fetch-site", get(mock_fetch_site))
        .route("/path/{*rest}", get(mock_path))
        .route("/raw/{*rest}", get(mock_raw))
        .route("/sse", get(mock_sse))
        .route(
            "/live",
            get(|| async {
                let first =
                    Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"data: live\n\n"));
                Body::from_stream(
                    futures_util::stream::iter([first]).chain(futures_util::stream::pending()),
                )
            }),
        )
        .route("/authenticated/{*rest}", get(authenticated_ws))
        .route(
            "/pending",
            get(move |_: WebSocketUpgrade| async move {
                entered.notify_one();
                std::future::pending::<StatusCode>().await
            }),
        )
        .route(
            "/unoffered",
            get(|mut ws: WebSocketUpgrade| async move {
                ws.set_selected_protocol(HeaderValue::from_static("unoffered"));
                ws.on_upgrade(|_| async {})
            }),
        )
        .route("/refused", get(|| async { StatusCode::FORBIDDEN }))
        .route("/ws", get(mock_ws));
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (address, task)
}

async fn launch(addr: SocketAddr, node: &str, session: &str) -> String {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (host, path) = if node == "local" {
        ("mock.orqella.localhost", "/p/mock/")
    } else {
        ("mock.node.orqella.localhost", "/n/node/p/mock/")
    };
    let result: serde_json::Value = client
        .post(format!("http://{addr}/api/v1/apps/access"))
        .header("x-orqella", "1")
        .header(header::COOKIE, session)
        .json(&serde_json::json!({"node":node,"mount":"mock","host":host}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let url = format!(
        "http://{addr}{path}?__orqella_access={}&a=%20%2f",
        result["code"].as_str().unwrap()
    );
    let redeem = || client.get(&url).header(header::HOST, host).send();
    let response = redeem().await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], "/?a=%20%2f");
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.contains("HttpOnly") && !cookie.contains("Domain="));
    assert_eq!(redeem().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    cookie.split(';').next().unwrap().to_string()
}

async fn app_cookie(addr: SocketAddr, node: &str, proof: &str) -> String {
    let response = reqwest::Client::new()
        .post(format!("http://{addr}/__orqella/bootstrap"))
        .header("x-orqella-bootstrap", proof)
        .send()
        .await
        .unwrap();
    let session = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    launch(addr, node, session).await
}

#[tokio::test]
async fn proxies_http_and_sse() {
    let (mock, mock_task) = start_mock().await;
    let (temp, orqella_task, _guard, proof) = {
        let temp = tempfile::tempdir().unwrap();
        let paths = test_paths_from(temp.path());
        paths.ensure().unwrap();
        let mut config = Config::default();
        config.server.port = 0;
        config.proxy = vec![orqella::config::ProxyConfig {
            id: "mock".into(),
            title: "Mock".into(),
            base_url: format!("http://{mock}"),
            host: Some("mock.orqella.localhost".into()),
            websocket: true,
            frame: false,
            rewrite_origin: false,
        }];
        let state = AppState::new(paths, config).await.unwrap();
        let proof = state.bootstrap_token.clone();
        let app = router(state);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let actual = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (actual, task, temp, proof)
    };
    let client = reqwest::Client::new();
    let path_mode = client
        .get(format!("http://{temp}/p/mock/"))
        .send()
        .await
        .unwrap();
    assert_eq!(path_mode.status(), StatusCode::UNAUTHORIZED);
    let unauthorized = client
        .get(format!("http://{temp}/p/mock/"))
        .header(header::HOST, "mock.orqella.localhost")
        .header("x-orqella-bootstrap", &proof)
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let cookie = app_cookie(temp, "local", &proof).await;
    let mut defaults = HeaderMap::new();
    defaults.insert(header::COOKIE, cookie.parse().unwrap());
    let client = reqwest::Client::builder()
        .default_headers(defaults)
        .build()
        .unwrap();

    let root = client
        .get(format!("http://{temp}/p/mock/"))
        .header(header::HOST, "mock.orqella.localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(root.status(), StatusCode::OK);
    assert_eq!(root.headers().get("origin-agent-cluster").unwrap(), "?1");
    assert!(root.text().await.unwrap().contains("mock upstream"));

    let cookie_response = client
        .get(format!("http://{temp}/p/mock/cookie"))
        .header(header::HOST, "mock.orqella.localhost")
        .header(
            header::COOKIE,
            format!("{cookie}; orqella_session=secret; app=keep; other=one"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(cookie_response.status(), StatusCode::OK);
    let set_cookies = cookie_response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert!(
        set_cookies
            .iter()
            .all(|value| !value.starts_with("orqella_")),
        "{set_cookies:?}"
    );
    assert!(
        set_cookies
            .iter()
            .any(|value| value.starts_with("app_session=")),
        "{set_cookies:?}"
    );
    let cookie_body = cookie_response.text().await.unwrap();
    assert_eq!(cookie_body, "cookie=app=keep; other=one");

    let same_origin = client
        .get(format!("http://{temp}/p/mock/origin"))
        .header(header::HOST, "mock.orqella.localhost")
        .header(header::ORIGIN, "http://mock.orqella.localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(
        same_origin.text().await.unwrap(),
        "origin=http://mock.orqella.localhost"
    );
    let cross_origin = client
        .get(format!("http://{temp}/p/mock/origin"))
        .header(header::HOST, "mock.orqella.localhost")
        .header(header::ORIGIN, "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);
    let missing_origin = client
        .get(format!("http://{temp}/p/mock/origin"))
        .header(header::HOST, "mock.orqella.localhost")
        .send()
        .await
        .unwrap();
    let missing_origin = missing_origin.text().await.unwrap();
    assert!(missing_origin.starts_with("origin=http://127.0.0.1:"));

    let fetch_site = client
        .get(format!("http://{temp}/p/mock/fetch-site"))
        .header(header::HOST, "mock.orqella.localhost")
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(fetch_site.text().await.unwrap(), "site=cross-site");

    let trailing = client
        .get(format!("http://{temp}/p/mock/path/dir/"))
        .header(header::HOST, "mock.orqella.localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(trailing.status(), StatusCode::OK);
    assert_eq!(trailing.text().await.unwrap(), "/path/dir/");

    let encoded = client
        .get(format!("http://{temp}/p/mock/raw/a%2Fb"))
        .header(header::HOST, "mock.orqella.localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(encoded.status(), StatusCode::OK);
    assert_eq!(encoded.text().await.unwrap(), "/raw/a%2Fb");

    let traversal = client
        .get(format!("http://{temp}/p/mock/%2e%2e/api/v1/audit"))
        .header(header::HOST, "mock.orqella.localhost")
        .send()
        .await
        .unwrap();
    assert!(matches!(
        traversal.status(),
        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED
    ));

    let sse = client
        .get(format!("http://{temp}/p/mock/sse"))
        .header(header::HOST, "mock.orqella.localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(
        sse.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/event-stream"
    );
    let body = sse.text().await.unwrap();
    assert!(body.contains("data: one"));
    assert!(body.contains("data: two"));

    mock_task.abort();
    orqella_task.abort();
}

#[tokio::test]
async fn revocation_disconnects_only_streams_using_the_removed_pair() {
    check_disconnect(false).await;
}

#[tokio::test]
async fn shell_revocation_ends_only_exposed_sessions_on_the_same_pair() {
    check_disconnect(true).await;
}

async fn check_disconnect(revoke_shell: bool) {
    use orqella::shells::{package, store};
    let entered = Arc::default();
    let (mock, mock_task) = mock_with_pending(Arc::clone(&entered)).await;
    let temp = tempfile::tempdir().unwrap();
    let paths = test_paths_from(temp.path());
    paths.ensure().unwrap();
    let mut config = Config::default();
    config.server.port = 0;
    config.proxy = vec![orqella::config::ProxyConfig {
        id: "mock".into(),
        title: "Mock".into(),
        base_url: format!("http://{mock}"),
        host: Some("mock.orqella.localhost".into()),
        websocket: true,
        frame: false,
        rewrite_origin: false,
    }];
    let hub = AppState::new(paths, config).await.unwrap();
    let app = router(hub.clone());
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::new();
    let mut sockets = vec![];
    let mut app_cookies = vec![];
    let mut dashboard_cookies = vec![];
    for id in ["first", "second"] {
        hub.pairing
            .register_peer(id, id, "desktop", "direct", id, None)
            .unwrap();
        let code = hub
            .pairing
            .start_native(if revoke_shell { "first" } else { id })
            .unwrap();
        let session = client
            .post(format!("http://{addr}/__orqella/native-session"))
            .header("x-orqella", "1")
            .json(&code)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let cookie = session.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let launched = launch(addr, "local", cookie).await;
        dashboard_cookies.push(cookie.to_owned());
        for (path, key, value) in [
            ("p/mock/ws", "cookie", launched.as_str()),
            ("p/mock/ws", "cookie", cookie),
            ("api/v1/peer/proxy/mock/ws", "x-orqella-peer-token", id),
        ] {
            let mut request = format!("ws://{addr}/{path}").into_client_request().unwrap();
            request.headers_mut().insert(key, value.parse().unwrap());
            if value == cookie {
                request.headers_mut().insert(
                    header::COOKIE,
                    format!("{cookie}; dashboard=private").parse().unwrap(),
                );
            }
            if value == launched {
                request.headers_mut().insert(
                    header::HOST,
                    HeaderValue::from_static("mock.orqella.localhost"),
                );
            }
            request
                .headers_mut()
                .insert("x-orqella-app-mode", "1".parse().unwrap());
            let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
            socket.send(WsMessage::Text("ready".into())).await.unwrap();
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(3), socket.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap(),
                WsMessage::Text("ready".into())
            );
            sockets.push(socket);
        }
        app_cookies.push(launched);
    }
    let stream = if revoke_shell {
        client
            .get(format!("http://{addr}/p/mock/live"))
            .header(header::HOST, "mock.orqella.localhost")
            .header(header::COOKIE, &app_cookies[0])
    } else {
        client
            .get(format!("http://{addr}/api/v1/peer/proxy/mock/live"))
            .header("x-orqella-peer-token", "first")
    };
    let mut live = stream
        .header("x-orqella-app-mode", "1")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes_stream();
    assert_eq!(live.next().await.unwrap().unwrap(), "data: live\n\n");
    let pending = pending_upgrade(
        addr,
        "mock.orqella.localhost",
        "/p/mock",
        &app_cookies[0],
        &entered,
    )
    .await;
    let revoke = if revoke_shell {
        // Access minted before the first product load must also be withdrawn.
        let project = temp.path().join("project");
        package::init(&project, "org.example.demo", "Demo").unwrap();
        package::build(&project, Some(&project.join("dist"))).unwrap();
        let path = project.join("dist/orqella-shell-0.1.0.tar.gz");
        let review = package::install_local(&hub.paths, &path, None, None, false, None).unwrap();
        package::install_local(&hub.paths, &path, None, Some(&review.digest), false, None).unwrap();
        let registry = store::Registry::read(&hub.paths).unwrap();
        let key = registry.products.keys().next().unwrap();
        let response = client
            .get(format!(
                "http://{addr}/__orqella/ui/{key}~{}",
                registry.revision
            ))
            .header(header::COOKIE, &dashboard_cookies[0])
            .send()
            .await
            .unwrap();
        assert!(response.text().await.unwrap().contains("data-generation="));
        client.post(format!("http://{addr}/api/v1/shell/products"))
            .json(&serde_json::json!({"revision":registry.revision, "change":{"action":"revoke","key":key}}))
    } else {
        let first = hub
            .pairing
            .list()
            .into_iter()
            .find(|device| device.machine_id == "first")
            .unwrap();
        client
            .post(format!("http://{addr}/api/v1/pairing/revoke"))
            .json(&serde_json::json!({"machine_id":"first","revision":first.revision}))
    };
    let mut closing = stalled_close(addr, &app_cookies[0]).await;
    revoke
        .header("x-orqella-admin-token", &hub.admin_token)
        .header("x-orqella", "1")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), closing.read(&mut [0]))
            .await
            .expect("revocation must interrupt the close grace period")
            .unwrap(),
        0
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        pending.await.unwrap();
        assert!(live.next().await.is_none());
        let closed = if revoke_shell { 2 } else { 3 };
        for socket in &mut sockets[..closed] {
            assert!(matches!(
                socket.next().await,
                None | Some(Err(_) | Ok(WsMessage::Close(_)))
            ));
        }
        for socket in &mut sockets[closed..] {
            socket
                .send(WsMessage::Text("still here".into()))
                .await
                .unwrap();
            assert_eq!(
                socket.next().await.unwrap().unwrap(),
                WsMessage::Text("still here".into())
            );
        }
    })
    .await
    .expect("revoked streams should close without further traffic");
    for (cookie, expected) in dashboard_cookies
        .iter()
        .zip([StatusCode::UNAUTHORIZED, StatusCode::OK])
    {
        let response = client
            .get(format!("http://{addr}/api/v1/info"))
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    for (cookie, expected) in app_cookies
        .into_iter()
        .zip([StatusCode::UNAUTHORIZED, StatusCode::OK])
    {
        let response = client
            .get(format!("http://{addr}/p/mock/"))
            .header(header::HOST, "mock.orqella.localhost")
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    task.abort();
    mock_task.abort();
}

#[tokio::test]
async fn proxies_websocket_frames_both_directions() {
    let (mock, mock_task) = start_mock().await;
    let temp = tempfile::tempdir().unwrap();
    let paths = test_paths_from(temp.path());
    paths.ensure().unwrap();
    let mut config = Config::default();
    config.server.port = 0;
    config.proxy = vec![orqella::config::ProxyConfig {
        id: "mock".into(),
        title: "Mock".into(),
        base_url: format!("http://{mock}"),
        host: Some("mock.orqella.localhost".into()),
        websocket: true,
        frame: false,
        rewrite_origin: false,
    }];
    let state = AppState::new(paths, config).await.unwrap();
    let proof = state.bootstrap_token.clone();
    let app = router(state);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let orqella_address = listener.local_addr().unwrap();
    let orqella_task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let access = app_cookie(orqella_address, "local", &proof).await;
    check_app_handshake(
        orqella_address,
        "local",
        &access,
        "http://mock.orqella.localhost",
    )
    .await;
    let mut closing = stalled_close(orqella_address, &access).await;
    let mut request = format!("ws://{orqella_address}/p/mock/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert(header::COOKIE, access.parse().unwrap());
    request
        .headers_mut()
        .insert(header::HOST, "mock.orqella.localhost".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket
        .send(WsMessage::Text("hello from browser".into()))
        .await
        .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match reply {
        WsMessage::Text(text) => assert_eq!(text.as_str(), "hello from browser"),
        other => panic!("unexpected websocket reply: {other:?}"),
    }
    socket.send(WsMessage::Close(None)).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        WsMessage::Close(None)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), closing.read(&mut [0]))
            .await
            .is_err()
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), closing.read(&mut [0]))
            .await
            .expect("a silent WebView must not retain the bridge")
            .unwrap(),
        0
    );

    mock_task.abort();
    orqella_task.abort();
}

fn test_paths_from(root: &std::path::Path) -> Paths {
    Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        runtime_dir: root.join("runtime"),
        config_file: root.join("config/config.toml"),
        state_file: root.join("data/state.json"),
        modules_dir: root.join("data/modules"),
        workshop_dir: root.join("data/workshop"),
        logs_dir: root.join("data/logs"),
    }
}

#[tokio::test]
async fn remote_module_websocket_starts_tls_for_https_peer() {
    let peer = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let temp = tempfile::tempdir().unwrap();
    let paths = test_paths_from(temp.path());
    paths.ensure().unwrap();
    let mut config = Config::default();
    config.peers.push(orqella::config::PeerConfig {
        id: "node".into(),
        machine_id: "node".into(),
        name: "node".into(),
        // Explicit HTTPS URL; this test has no Tailscale identity provider.
        transport: orqella::config::PeerTransport::Direct,
        url: Some(format!("https://{}", peer.local_addr().unwrap())),
        token: String::new(),
        priority: 100,
        tailnet_node_id: String::new(),
    });
    let hub = AppState::new(paths, config).await.unwrap();
    let token = hub.ws_token("node:terminal");
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, router(hub)).await.unwrap();
    });

    // Observe TLS without a public CA. Closing before ServerHello must
    // reject the browser upgrade rather than report a successful open.
    let url = format!("ws://{address}/n/node/m/terminal/ws/terminal?__orqella_ws={token}");
    let handshake = tokio::spawn(tokio_tungstenite::connect_async(url));
    let mut prefix = [0; 6];
    tokio::time::timeout(Duration::from_secs(3), async {
        let (mut stream, _) = peer.accept().await.unwrap();
        stream.read_exact(&mut prefix).await.unwrap();
    })
    .await
    .expect("expected a TLS handshake at the peer");
    assert_eq!(prefix[0], 0x16, "expected a TLS handshake record");
    assert_eq!(prefix[5], 0x01, "expected a ClientHello");
    assert!(matches!(handshake.await.unwrap(),
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) if response.status() == StatusCode::BAD_GATEWAY));
    task.abort();
}

#[tokio::test]
async fn proxies_remote_http_and_websocket_through_peer_api() {
    let entered = Arc::default();
    let (mock, mock_task) = mock_with_pending(Arc::clone(&entered)).await;
    let node_temp = tempfile::tempdir().unwrap();
    let node_paths = test_paths_from(node_temp.path());
    node_paths.ensure().unwrap();
    let mut node_config = Config::default();
    node_config.server.port = 0;
    node_config.server.canonical_host = "other.localhost".into();
    node_config.peer_token = Some("test-peer-token".into());
    node_config.proxy = vec![orqella::config::ProxyConfig {
        id: "mock".into(),
        title: "Mock".into(),
        base_url: format!("http://{mock}"),
        host: Some("mock.orqella.localhost".into()),
        websocket: true,
        frame: false,
        rewrite_origin: false,
    }];
    let node_state = AppState::new(node_paths, node_config).await.unwrap();
    let node_proof = node_state.bootstrap_token.clone();
    let node_app = router(node_state);
    let node_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let node_address = node_listener.local_addr().unwrap();
    let node_task = tokio::spawn(async move {
        axum::serve(node_listener, node_app).await.unwrap();
    });

    let hub_temp = tempfile::tempdir().unwrap();
    let hub_paths = test_paths_from(hub_temp.path());
    hub_paths.ensure().unwrap();
    let mut hub_config = Config::default();
    hub_config.server.port = 0;
    hub_config.proxy = vec![orqella::config::ProxyConfig {
        id: "mock".into(),
        title: "Mock".into(),
        base_url: "http://127.0.0.1:1".into(),
        host: Some("mock.orqella.localhost".into()),
        websocket: true,
        frame: false,
        rewrite_origin: false,
    }];
    let hub_state = AppState::new(hub_paths, hub_config).await.unwrap();
    hub_state
        .pairing
        .register_peer("node", "node", "hub", "direct", "test-peer-token", None)
        .unwrap();
    hub_state
        .update_config(|config| {
            config.peers.push(orqella::config::PeerConfig {
                id: "pair-node".into(),
                machine_id: "node".into(),
                name: "node".into(),
                transport: orqella::config::PeerTransport::Direct,
                url: Some(format!("http://{node_address}")),
                token: "test-peer-token".into(),
                priority: 100,
                tailnet_node_id: String::new(),
            })
        })
        .unwrap();
    let hub_admin = hub_state.admin_token.clone();
    let hub_proof = hub_state.bootstrap_token.clone();
    let hub_app = router(hub_state.clone());
    let hub_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let hub_address = hub_listener.local_addr().unwrap();
    let hub_task = tokio::spawn(async move {
        axum::serve(hub_listener, hub_app).await.unwrap();
    });

    let client = reqwest::Client::new();
    let denied = client
        .get(format!("http://{node_address}/api/v1/peer/proxy/mock/"))
        .header("x-orqella-app-mode", "1")
        .header("x-orqella-peer-token", "not-the-peer")
        .header(header::ORIGIN, "http://mock.node.orqella.localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let root = client
        .get(format!("http://{hub_address}/n/node/p/mock/"))
        .header("x-orqella-app-mode", "1")
        .header("x-orqella-admin-token", &hub_admin)
        .send()
        .await
        .unwrap();
    assert_eq!(root.status(), StatusCode::OK);
    assert!(root.text().await.unwrap().contains("mock upstream"));

    let remote_cookie = app_cookie(hub_address, "node", &hub_proof).await;
    check_app_handshake(
        hub_address,
        "node",
        &remote_cookie,
        "http://mock.node.orqella.localhost",
    )
    .await;
    let wrong_target = client
        .get(format!("http://{hub_address}/p/mock/"))
        .header(header::HOST, "mock.orqella.localhost")
        .header(header::COOKIE, &remote_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_target.status(), StatusCode::UNAUTHORIZED);
    let host_mode = client
        .get(format!("http://{hub_address}/n/node/p/mock/"))
        .header(header::COOKIE, &remote_cookie)
        .header(header::HOST, "mock.node.orqella.localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(host_mode.status(), StatusCode::OK);
    assert!(host_mode.text().await.unwrap().contains("mock upstream"));

    let headers = client
        .get(format!("http://{hub_address}/n/node/p/mock/headers"))
        .header("x-orqella-admin-token", &hub_admin)
        .header("x-orqella-app-mode", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(headers.status(), StatusCode::OK);
    assert_eq!(headers.text().await.unwrap(), "peer=absent admin=absent");

    let local_headers = client
        .get(format!("http://{node_address}/p/mock/headers"))
        .header(
            header::COOKIE,
            app_cookie(node_address, "local", &node_proof).await,
        )
        .header(header::HOST, "mock.orqella.localhost")
        .header("x-orqella-admin-token", "secret-admin-token")
        .header("x-orqella-peer-token", "secret-peer-token")
        .send()
        .await
        .unwrap();
    assert_eq!(local_headers.status(), StatusCode::OK);
    assert_eq!(
        local_headers.text().await.unwrap(),
        "peer=absent admin=absent"
    );

    let encoded = client
        .get(format!("http://{hub_address}/n/node/p/mock/raw/a%2Fb"))
        .header("x-orqella-admin-token", &hub_admin)
        .header("x-orqella-app-mode", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(encoded.status(), StatusCode::OK);
    assert_eq!(encoded.text().await.unwrap(), "/raw/a%2Fb");

    let mut ws_request = format!("ws://{hub_address}/n/node/p/mock/ws")
        .into_client_request()
        .unwrap();
    ws_request
        .headers_mut()
        .insert("x-orqella-app-mode", HeaderValue::from_static("1"));
    ws_request.headers_mut().insert(
        "x-orqella-admin-token",
        HeaderValue::from_str(&hub_admin).unwrap(),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(ws_request).await.unwrap();
    socket
        .send(WsMessage::Text("remote hello".into()))
        .await
        .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match reply {
        WsMessage::Text(text) => assert_eq!(text.as_str(), "remote hello"),
        other => panic!("unexpected remote websocket reply: {other:?}"),
    }

    let pending = pending_upgrade(
        hub_address,
        "mock.node.orqella.localhost",
        "/n/node/p/mock",
        &remote_cookie,
        &entered,
    )
    .await;
    hub_state.pairing.revoke("node").unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        pending.await.unwrap();
        assert!(matches!(
            socket.next().await,
            None | Some(Err(_) | Ok(WsMessage::Close(_)))
        ));
    })
    .await
    .expect("withdrawing the destination must stop both handshakes and live sockets");
    mock_task.abort();
    node_task.abort();
    hub_task.abort();
}

#[tokio::test]
async fn rewrite_origin_presents_one_upstream_origin() {
    let (mock, mock_task) = start_mock().await;
    let temp = tempfile::tempdir().unwrap();
    let paths = test_paths_from(temp.path());
    paths.ensure().unwrap();
    let mut config = Config::default();
    config.server.port = 0;
    config.proxy = vec![orqella::config::ProxyConfig {
        id: "mock".into(),
        title: "Mock".into(),
        base_url: format!("http://{mock}"),
        host: Some("mock.orqella.localhost".into()),
        websocket: true,
        frame: false,
        rewrite_origin: true,
    }];
    let state = AppState::new(paths, config).await.unwrap();
    let proof = state.bootstrap_token.clone();
    let app = router(state);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let actual = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let access = app_cookie(actual, "local", &proof).await;
    check_app_handshake(actual, "local", &access, &format!("http://{mock}")).await;
    let mut defaults = HeaderMap::new();
    defaults.insert(header::COOKIE, access.parse().unwrap());
    let client = reqwest::Client::builder()
        .default_headers(defaults)
        .build()
        .unwrap();
    let response = client
        .get(format!("http://{actual}/p/mock/origin-count"))
        .header(header::HOST, "mock.orqella.localhost")
        .header(header::ORIGIN, "http://mock.orqella.localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.text().await.unwrap(),
        format!("count=1 origin=http://127.0.0.1:{}", mock.port())
    );

    let site = client
        .get(format!("http://{actual}/p/mock/fetch-site"))
        .header(header::HOST, "mock.orqella.localhost")
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(site.text().await.unwrap(), "site=same-origin");
    mock_task.abort();
    task.abort();
}
