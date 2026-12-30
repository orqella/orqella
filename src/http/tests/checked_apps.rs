//! Private stream dispatch -> real hub -> isolated TLS peer router -> app.
use super::*;
use crate::config::{PeerConfig, PeerTransport};
use crate::pairing::PairingSource;
use hyper_util::rt::TokioIo;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tower::ServiceExt;

const HOST: &str = "demo.node.orqella.localhost";
const TOKEN: &str = "fixture-peer";

fn edit(state: &AppState, change: impl FnOnce(&mut Config)) {
    let mut config = state.config.write().unwrap();
    change(Arc::make_mut(&mut config));
}

#[tokio::test]
async fn checked_peer_app_rejects_changed_hops_before_delivery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (acceptor, tls) = peer_wss::tls(root.path());
    let upstream = TcpListener::bind("127.0.0.1:0").await?;
    let mut remote = config();
    remote.machine_id = "node".into();
    remote.peer_token = Some(TOKEN.into());
    remote.proxy[0].base_url = format!("http://{}", upstream.local_addr()?);
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    let app = Router::new()
        .route(
            "/save/{*key}",
            post(
                move |headers: HeaderMap, uri: Uri, body: Bytes| async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(uri, "/save/a%2Fb?n=1");
                    assert_eq!(body, "one");
                    assert_eq!(headers[header::COOKIE], "login=ok");
                    assert!(
                        !headers
                            .keys()
                            .any(|key| key.as_str().starts_with("x-orqella"))
                    );
                    "saved"
                },
            ),
        )
        .route(
            "/events",
            get(|ws: WebSocketUpgrade, headers: HeaderMap| async move {
                assert_eq!(headers[header::COOKIE], "login=ok");
                ws.on_upgrade(|mut socket| async move {
                    socket
                        .send(axum::extract::ws::Message::Text("live".into()))
                        .await
                        .unwrap();
                    let _ = socket.recv().await;
                })
            }),
        );
    let server = tokio::spawn(axum::serve(upstream, app).into_future());
    let peer = AppState::new(Paths::from_root(&root.path().join("peer"))?, remote).await?;
    let peer_router = router(peer.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("https://{}", listener.local_addr()?);
    let destination = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let app = peer_router.clone();
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                assert_eq!(
                    stream
                        .get_ref()
                        .1
                        .negotiated_key_exchange_group()
                        .unwrap()
                        .name(),
                    rustls::NamedGroup::X25519MLKEM768
                );
                let service =
                    hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
                        app.clone().oneshot(request.map(Body::new))
                    });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .with_upgrades()
                    .await;
            });
        }
    });
    let mut local = config();
    local.peers.push(PeerConfig {
        id: "node".into(),
        machine_id: "node".into(),
        name: "Node".into(),
        transport: PeerTransport::Direct,
        url: Some(origin.clone()),
        token: TOKEN.into(),
        priority: 10,
        tailnet_node_id: String::new(),
    });
    let hub = AppState::new(Paths::from_root(&root.path().join("hub"))?, local).await?;
    let mut hub = Arc::try_unwrap(hub).ok().unwrap();
    hub.client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .tls_backend_preconfigured(tls.clone())
        .build()?;
    hub.test_peer_tls.set(Arc::new(tls)).unwrap();
    let hub = Arc::new(hub);
    let source = PairingSource {
        machine_id: "browser".into(),
        name: "Browser".into(),
        kind: "browser".into(),
        url: None,
        transport: "webrtc".into(),
    };
    hub.pairing
        .register_bound(&source, "browser-token", "", |_| Ok(()))?;
    let lease = hub.pairing.private_lease("browser-token").unwrap();
    let session = format!("orqella_session={}", hub.issue_session(Some(lease.clone())));
    let stream = TcpListener::bind("127.0.0.1:0").await?;
    let address = stream.local_addr()?;
    let app = router(hub.clone());
    let state = hub.clone();
    let gateway = tokio::spawn(async move {
        while let Ok((stream, _)) = stream.accept().await {
            let (state, app, lease) = (state.clone(), app.clone(), lease.clone());
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request| {
                    let result = crate::private_route::authenticated_dispatch(
                        state.clone(),
                        app.clone(),
                        lease.clone(),
                        request,
                    );
                    async move { Ok::<_, std::convert::Infallible>(result.await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .with_upgrades()
                    .await;
            });
        }
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(6))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let api = |action: &str| {
        client
            .post(format!("http://{address}/api/v1/apps/{action}"))
            .header(
                header::HOST,
                format!(
                    "{}:{}",
                    hub.config().canonical_host(),
                    hub.config().server.port
                ),
            )
            .header(header::COOKIE, &session)
            .header("x-orqella", "1")
            .json(&json!({"node":"node","mount":"demo","host":HOST}))
    };
    for url in [
        "http://127.0.0.1:1",
        "https://user@127.0.0.1",
        "https://127.0.0.1/base",
    ] {
        edit(&hub, |c| c.peers[0].url = Some(url.into()));
        assert_eq!(
            api("target").send().await?.status(),
            StatusCode::PRECONDITION_FAILED
        );
    }
    edit(&hub, |c| c.peers[0].url = Some(origin.clone()));
    edit(&peer, |c| c.machine_id = "other".into());
    assert_eq!(
        api("target").send().await?.status(),
        StatusCode::PRECONDITION_FAILED
    );
    edit(&peer, |c| {
        c.machine_id = "node".into();
        c.peer_token = None;
    });
    assert_eq!(
        api("target").send().await?.status(),
        StatusCode::PRECONDITION_FAILED
    );
    edit(&peer, |c| c.peer_token = Some(TOKEN.into()));
    let target: Value = api("target")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let pin = target["private_target"].as_str().unwrap();
    assert_eq!(pin.len(), 129);
    let grant: Value = api("access")
        .json(&json!({"node":"node","mount":"demo","host":HOST,"private_target":pin}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let code = grant["code"].as_str().unwrap();
    assert_eq!(
        client
            .get(format!("http://{address}/?__orqella_access={code}"))
            .header(header::HOST, HOST)
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let response = client
        .get(format!("http://{address}/?__orqella_access={code}"))
        .header(header::HOST, HOST)
        .header("x-orqella-private-target", pin)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()?
        .split(';')
        .next()
        .unwrap();
    let cookies = format!("{cookie}; login=ok");
    assert_eq!(
        client
            .post(format!("http://{address}/save/a%2Fb?n=1"))
            .header(header::HOST, HOST)
            .header(header::COOKIE, &cookies)
            .body("one")
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let submit = || {
        client
            .post(format!("http://{address}/save/a%2Fb?n=1"))
            .header(header::HOST, HOST)
            .header("x-orqella-private-target", pin)
            .header(header::COOKIE, &cookies)
            .body("one")
    };
    assert_eq!(
        submit().send().await?.error_for_status()?.text().await?,
        "saved"
    );
    let socket = || {
        let mut req = format!("ws://{address}/events")
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert(header::HOST, HOST.parse().unwrap());
        req.headers_mut()
            .insert(header::COOKIE, cookies.parse().unwrap());
        req.headers_mut().insert(
            header::ORIGIN,
            format!("http://{HOST}:9477").parse().unwrap(),
        );
        req.headers_mut()
            .insert("x-orqella-private-target", pin.parse().unwrap());
        connect_async(req)
    };
    let (mut live, _) = tokio::time::timeout(Duration::from_secs(6), socket()).await??;
    assert_eq!(live.next().await.unwrap()?, Message::Text("live".into()));
    edit(&peer, |c| c.proxy[0].rewrite_origin = true);
    assert_eq!(
        submit().send().await?.status(),
        StatusCode::PRECONDITION_FAILED
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(6), socket())
            .await?
            .is_err()
    );
    let changed: Value = api("target")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_ne!(target["private_target"], changed["private_target"]);
    assert_eq!(
        client
            .post(format!("http://{address}/save/a%2Fb?n=1"))
            .header(header::HOST, HOST)
            .header(header::COOKIE, &cookies)
            .header(
                "x-orqella-private-target",
                changed["private_target"].as_str().unwrap()
            )
            .body("one")
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    edit(&peer, |c| c.proxy[0].rewrite_origin = false);
    edit(&hub, |c| {
        c.peers[0].url = Some("https://127.0.0.1:1".into())
    });
    assert_eq!(
        submit().send().await?.status(),
        StatusCode::PRECONDITION_FAILED
    );
    edit(&hub, |c| c.peers[0].url = Some(origin));
    hub.pairing
        .register_bound(&source, "replacement", "", |_| Ok(()))?;
    assert_eq!(submit().send().await?.status(), StatusCode::FORBIDDEN);
    assert!(!matches!(
        tokio::time::timeout(Duration::from_secs(3), live.next()).await?,
        Some(Ok(Message::Text(_)))
    ));
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    gateway.abort();
    destination.abort();
    server.abort();
    Ok(())
}
