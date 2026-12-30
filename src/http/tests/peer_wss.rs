//! Browser → real hub router → TLS peer fixture. No system trust changes.
use super::*;
use crate::config::{PeerConfig, PeerTransport};
use futures_util::SinkExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio_rustls::rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{accept_hdr_async, connect_async};

pub(in crate::http) fn tls(root: &std::path::Path) -> (TlsAcceptor, ClientConfig) {
    let result = std::process::Command::new("openssl")
        .current_dir(root)
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=127.0.0.1",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-keyout",
            "key.pem",
            "-out",
            "cert.pem",
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    let cert = CertificateDer::from_pem_file(root.join("cert.pem")).unwrap();
    let key = PrivateKeyDer::from_pem_file(root.join("key.pem")).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    // Match main's explicit provider selection even when WebRTC also
    // enables ring transitively. The WSS client uses the process default.
    let _ = crate::tls_provider().install_default();
    let server = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let client = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (TlsAcceptor::from(Arc::new(server)), client)
}

async fn discovery(peer: &TcpListener, acceptor: &TlsAcceptor, support: Value) {
    let (stream, _) = peer.accept().await.unwrap();
    let mut tls = acceptor.accept(stream).await.unwrap();
    assert_eq!(
        tls.get_ref()
            .1
            .negotiated_key_exchange_group()
            .unwrap()
            .name(),
        rustls::NamedGroup::X25519MLKEM768
    );
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        assert!(request.len() < 4096);
        request.push(tls.read_u8().await.unwrap());
    }
    let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
    assert!(request.starts_with("get /api/v1/peer/capabilities http/1.1\r\n"));
    assert!(request.contains("\r\nx-orqella-peer-token: fixture-peer\r\n"));
    for name in [
        "cookie",
        "origin",
        "authorization",
        "x-orqella-admin-token",
        "upgrade",
        "x-orqella-app-mode",
    ] {
        assert!(!request.contains(&format!("\r\n{name}:")), "{name}");
    }
    let body = support.to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    tls.write_all(response.as_bytes()).await.unwrap();
    tls.shutdown().await.unwrap();
}

#[tokio::test]
async fn peer_wss_verifies_before_upgrade_and_forwards_module_and_app_frames() {
    let root = tempfile::tempdir().unwrap();
    let (acceptor, client) = tls(root.path());
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = config();
    config.peers.push(PeerConfig {
        id: "node".into(),
        machine_id: "node".into(),
        name: "node".into(),
        transport: PeerTransport::Direct,
        url: Some(format!("https://{}", peer.local_addr().unwrap())),
        token: "fixture-peer".into(),
        priority: 100,
        tailnet_node_id: String::new(),
    });
    let state = AppState::new(Paths::from_root(root.path()).unwrap(), config)
        .await
        .unwrap();
    // Trust HTTPS discovery separately so the first WSS attempt still
    // exercises the production connector's certificate rejection.
    let cert = std::fs::read(root.path().join("cert.pem")).unwrap();
    let mut state = Arc::try_unwrap(state).ok().unwrap();
    state.client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .tls_certs_only([reqwest::Certificate::from_pem(&cert).unwrap()])
        .build()
        .unwrap();
    let state = Arc::new(state);
    let grant = uuid::Uuid::new_v4();
    let token = state.ws_token_for("node:terminal", Some(grant));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hub = tokio::spawn(axum::serve(listener, router(state.clone())).into_future());
    let module = format!("ws://{address}/n/node/m/terminal/ws/io?__orqella_ws={token}&id=a%2Fb");
    let remote = tokio::spawn(async move {
        // Both paths must reject an untrusted peer before reporting Open.
        let supported = json!({"api":"1.1","sdk":1,"broker":1,"dashboard_document":3,
            "features":["apps.ws.accepted"]});
        for app in [false, true] {
            if app {
                discovery(&peer, &acceptor, supported.clone()).await;
            }
            let (stream, _) = peer.accept().await.unwrap();
            assert!(acceptor.accept(stream).await.is_err());
        }
        for (is_module, app_host) in [(true, false), (false, false), (false, true)] {
            if app_host {
                // A prior successful upgrade cannot stand in for live evidence.
                let mut missing = supported.clone();
                missing["features"] = json!(["modules.ws"]);
                let mut incompatible = supported.clone();
                incompatible["api"] = json!("2.0");
                for reply in [missing, incompatible, json!({})] {
                    discovery(&peer, &acceptor, reply).await;
                }
            }
            if !is_module {
                discovery(&peer, &acceptor, supported.clone()).await;
            }
            let (stream, _) = peer.accept().await.unwrap();
            let tls = acceptor.accept(stream).await.unwrap();
            assert_eq!(
                tls.get_ref()
                    .1
                    .negotiated_key_exchange_group()
                    .unwrap()
                    .name(),
                rustls::NamedGroup::X25519MLKEM768
            );
            // Tungstenite fixes the callback error type to an HTTP response.
            #[allow(clippy::result_large_err)]
            let check = |req: &Request, mut reply: Response| {
                let headers = req.headers();
                assert_eq!(headers["x-orqella-peer-token"], "fixture-peer");
                for private in ["authorization", "x-orqella-admin-token"] {
                    assert!(!headers.contains_key(private), "{private}");
                }
                if app_host {
                    assert_eq!(headers.get_all(header::COOKIE).iter().count(), 1);
                    assert_eq!(headers[header::COOKIE], "login=demo");
                    assert_eq!(
                        headers[header::ORIGIN],
                        "http://demo.node.orqella.localhost"
                    );
                } else {
                    assert!(!headers.contains_key(header::COOKIE));
                }
                if is_module {
                    assert_eq!(req.uri(), "/api/v1/peer/modules/terminal/ws/io?id=a%2Fb");
                    assert_eq!(headers["x-orqella-backend-grant"], grant.to_string());
                } else {
                    assert_eq!(req.uri(), "/api/v1/peer/proxy/demo/events?id=a%2Fb");
                    assert_eq!(headers["x-orqella-app-mode"], "1");
                }
                assert_eq!(headers[header::SEC_WEBSOCKET_PROTOCOL], "first, second");
                reply.headers_mut().insert(
                    header::SEC_WEBSOCKET_PROTOCOL,
                    HeaderValue::from_static("second"),
                );
                Ok(reply)
            };
            let mut ws = accept_hdr_async(tls, check).await.unwrap();
            assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("hello"));
            ws.send(Message::binary(vec![0, 255, 17])).await.unwrap();
            assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
        }
    });

    tokio::time::timeout(Duration::from_secs(10), async {
        let terminal = module.into_client_request().unwrap();
        let mut app = format!("ws://{address}/n/node/p/demo/events?id=a%2Fb")
            .into_client_request()
            .unwrap();
        app.headers_mut()
            .insert("x-orqella-app-mode", HeaderValue::from_static("1"));
        app.headers_mut().insert(
            "x-orqella-admin-token",
            HeaderValue::from_str(&state.admin_token).unwrap(),
        );
        for request in [&terminal, &app] {
            assert!(matches!(connect_async(request.clone()).await,
                Err(Error::Http(response)) if response.status() == StatusCode::BAD_GATEWAY));
        }
        state.test_peer_tls.set(Arc::new(client)).unwrap();
        // Inspect the encrypted first hop too. A second proxy must never
        // have to filter one of our private cookies on the hub's behalf.
        let session = format!("orqella_session={}", state.issue_session(None));
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let host = "demo.node.orqella.localhost";
        let launch: Value = http
            .post(format!("http://{address}/api/v1/apps/access"))
            .header("x-orqella", "1")
            .header(header::COOKIE, &session)
            .json(&json!({"mount":"demo", "node":"node", "host":host}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let code = launch["code"].as_str().unwrap();
        let response = http
            .get(format!(
                "http://{address}/n/node/p/demo/?__orqella_access={code}"
            ))
            .header(header::HOST, host)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let access = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let mut hosted = app.uri().clone().into_client_request().unwrap();
        hosted
            .headers_mut()
            .insert(header::HOST, host.parse().unwrap());
        hosted
            .headers_mut()
            .insert(header::ORIGIN, format!("http://{host}").parse().unwrap());
        hosted.headers_mut().insert(
            header::COOKIE,
            format!("{access}; {session}; login=demo").parse().unwrap(),
        );
        hosted.headers_mut().append(
            header::COOKIE,
            HeaderValue::from_static("OrQella_Session=other; ORQELLA_APP_ACCESS=reserved"),
        );
        for mut request in [terminal, app, hosted] {
            if request.headers()[header::HOST] == host {
                for status in [
                    StatusCode::NOT_IMPLEMENTED,
                    StatusCode::NOT_IMPLEMENTED,
                    StatusCode::BAD_GATEWAY,
                ] {
                    assert!(matches!(connect_async(request.clone()).await,
                        Err(Error::Http(response)) if response.status() == status));
                }
            }
            // Neither the module nor privileged path mode has an app-host jar.
            request
                .headers_mut()
                .entry(header::COOKIE)
                .or_insert(HeaderValue::from_static(
                    "orqella_session=fixture; unrelated=private",
                ));
            request.headers_mut().insert(
                header::SEC_WEBSOCKET_PROTOCOL,
                HeaderValue::from_static("first, second"),
            );
            let (mut socket, response) = connect_async(request).await.unwrap();
            assert_eq!(response.headers()[header::SEC_WEBSOCKET_PROTOCOL], "second");
            socket.send(Message::text("hello")).await.unwrap();
            assert_eq!(
                socket.next().await.unwrap().unwrap(),
                Message::binary(vec![0, 255, 17])
            );
            socket.close(None).await.unwrap();
        }
        remote.await.unwrap();
    })
    .await
    .unwrap();
    hub.abort();
}
