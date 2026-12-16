//! Browser → real hub router → TLS peer fixture. No system trust changes.
use super::*;
use crate::config::{PeerConfig, PeerTransport};
use futures_util::SinkExt;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio_rustls::rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{accept_hdr_async, connect_async};

fn tls(root: &std::path::Path) -> (TlsAcceptor, ClientConfig) {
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
    let server = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let client = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (TlsAcceptor::from(Arc::new(server)), client)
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
    let grant = uuid::Uuid::new_v4();
    let token = state.ws_token_for("node:terminal", Some(grant));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hub = tokio::spawn(axum::serve(listener, router(state.clone())).into_future());
    let module = format!("ws://{address}/n/node/m/terminal/ws/io?__orqella_ws={token}&id=a%2Fb");
    let remote = tokio::spawn(async move {
        // The first handshake uses normal release roots, without our certificate.
        let (stream, _) = peer.accept().await.unwrap();
        assert!(acceptor.accept(stream).await.is_err());
        for is_module in [true, false] {
            let (stream, _) = peer.accept().await.unwrap();
            let tls = acceptor.accept(stream).await.unwrap();
            // Tungstenite fixes the callback error type to an HTTP response.
            #[allow(clippy::result_large_err)]
            let check = |req: &Request, mut reply: Response| {
                let headers = req.headers();
                assert_eq!(headers["x-orqella-peer-token"], "fixture-peer");
                for private in ["cookie", "authorization", "x-orqella-admin-token"] {
                    assert!(!headers.contains_key(private), "{private}");
                }
                if is_module {
                    assert_eq!(req.uri(), "/api/v1/peer/modules/terminal/ws/io?id=a%2Fb");
                    assert_eq!(headers["x-orqella-backend-grant"], grant.to_string());
                    assert_eq!(headers[header::SEC_WEBSOCKET_PROTOCOL], "first, second");
                    reply.headers_mut().insert(
                        header::SEC_WEBSOCKET_PROTOCOL,
                        HeaderValue::from_static("second"),
                    );
                } else {
                    assert_eq!(req.uri(), "/api/v1/peer/proxy/demo/events?id=a%2Fb");
                    assert_eq!(headers["x-orqella-app-mode"], "1");
                }
                Ok(reply)
            };
            let mut ws = accept_hdr_async(tls, check).await.unwrap();
            assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("hello"));
            ws.send(Message::binary(vec![0, 255, 17])).await.unwrap();
            assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
        }
    });

    tokio::time::timeout(Duration::from_secs(10), async {
        assert!(matches!(connect_async(&module).await,
            Err(Error::Http(response)) if response.status() == StatusCode::BAD_GATEWAY));
        state.test_peer_tls.set(Arc::new(client)).unwrap();
        let mut terminal = module.into_client_request().unwrap();
        terminal.headers_mut().insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("first, second"),
        );
        let mut app = format!("ws://{address}/n/node/p/demo/events?id=a%2Fb")
            .into_client_request()
            .unwrap();
        app.headers_mut()
            .insert("x-orqella-app-mode", HeaderValue::from_static("1"));
        app.headers_mut().insert(
            "x-orqella-admin-token",
            HeaderValue::from_str(&state.admin_token).unwrap(),
        );
        for mut request in [terminal, app] {
            request.headers_mut().insert(
                header::COOKIE,
                HeaderValue::from_static("orqella_session=fixture"),
            );
            let module = request
                .headers()
                .contains_key(header::SEC_WEBSOCKET_PROTOCOL);
            let (mut socket, response) = connect_async(request).await.unwrap();
            if module {
                assert_eq!(response.headers()[header::SEC_WEBSOCKET_PROTOCOL], "second");
            }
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
