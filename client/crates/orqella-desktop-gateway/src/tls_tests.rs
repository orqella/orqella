//! A remote hub on loopback. Trust its one-day certificate in one gateway
//! only; exercise the regular WebView-facing listeners on both origins.
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio_rustls::rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{accept_hdr_async, connect_async};

#[derive(Clone, Debug)]
pub(super) struct Trust {
    pub http: reqwest::Certificate,
    pub ws: Arc<ClientConfig>,
}

fn certificate() -> (TlsAcceptor, Trust) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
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
    let http =
        reqwest::Certificate::from_pem(&std::fs::read(root.join("cert.pem")).unwrap()).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let server = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let ws = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (
        TlsAcceptor::from(Arc::new(server)),
        Trust {
            http,
            ws: Arc::new(ws),
        },
    )
}

const MODULE: &str = "/n/peer/m/terminal/ws/io?__orqella_ws=fixture&id=a%2Fb";
const APP: &str = "/events?id=a%2Fb";
const HOSTNAME: &str = "demo.peer.orqella.localhost";

async fn serve(hub: TcpListener, acceptor: TlsAcceptor) {
    let address = hub.local_addr().unwrap();
    for _ in 0..2 {
        let (stream, _) = hub.accept().await.unwrap();
        assert!(acceptor.accept(stream).await.is_err());
    }
    for app in [false, true] {
        let host = if app {
            format!("{HOSTNAME}:{}", address.port())
        } else {
            address.to_string()
        };
        let cookie = if app {
            "login=demo"
        } else {
            "orqella_session=fixture"
        };
        let (stream, _) = hub.accept().await.unwrap();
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
        assert!(request.starts_with("get /session http/1.1\r\n"));
        assert!(request.contains(&format!("\r\nhost: {host}\r\n")));
        assert!(!request.contains("\r\ncookie:"));
        let reply = format!(
            "HTTP/1.1 200 OK\r\nSet-Cookie: {cookie}; Path=/; HttpOnly; Secure\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        tls.write_all(reply.as_bytes()).await.unwrap();
        tls.shutdown().await.unwrap();

        let (stream, _) = hub.accept().await.unwrap();
        let tls = acceptor.accept(stream).await.unwrap();
        assert_eq!(
            tls.get_ref()
                .1
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            rustls::NamedGroup::X25519MLKEM768
        );
        #[allow(clippy::result_large_err)]
        let check = |req: &Request, mut reply: Response| {
            assert_eq!(req.uri(), if app { APP } else { MODULE });
            let headers = req.headers();
            assert_eq!(headers[HOST], host);
            assert_eq!(headers[COOKIE], cookie);
            assert_eq!(headers.get_all(COOKIE).iter().count(), 1);
            assert!(!headers.contains_key("x-forwarded-host"));
            if app {
                assert_eq!(headers[ORIGIN], format!("https://{host}"));
            }
            assert_eq!(headers[SEC_WEBSOCKET_PROTOCOL], "first, second");
            reply
                .headers_mut()
                .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("second"));
            Ok(reply)
        };
        let mut ws = accept_hdr_async(tls, check).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("hello"));
        ws.send(Message::binary(vec![0, 255, 17])).await.unwrap();
        if app {
            ws.send(finish()).await.unwrap();
        }
        assert_eq!(ws.next().await.unwrap().unwrap(), finish());
        ws.flush().await.unwrap();
    }
}

fn finish() -> Message {
    Message::Close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
        code: 1000.into(),
        reason: "done".into(),
    }))
}

#[tokio::test]
async fn https_sessions_and_wss_upgrades_stay_on_their_own_origins() {
    let (acceptor, trust) = certificate();
    let hub = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = GatewayConfig {
        upstream: Upstream::https("127.0.0.1", hub.local_addr().unwrap().port()),
        ..GatewayConfig::local(0)
    };
    let server = tokio::spawn(serve(hub, acceptor));
    tokio::time::timeout(Duration::from_secs(10), async {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let untrusted = Gateway::start(config.clone()).await.unwrap();
        let response = http
            .get(format!("{}session", untrusted.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let url = format!("ws://{}{MODULE}", untrusted.local_addr);
        assert!(matches!(connect_async(url).await,
            Err(Error::Http(response)) if response.status() == StatusCode::BAD_GATEWAY));
        untrusted.stop().await;

        config.upstream.test_trust = Some(trust);
        let gateway = Gateway::start(config).await.unwrap();
        let app = gateway
            .lease_app_origin("peer", "demo", HOSTNAME)
            .await
            .unwrap();
        for (base, path) in [(&gateway.base_url, MODULE), (&app, APP)] {
            let response = http.get(format!("{base}session")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let set = response.headers()[SET_COOKIE].to_str().unwrap();
            assert!(set.ends_with("; Path=/; HttpOnly"));
            let mut cookie = set.split(';').next().unwrap().to_owned();
            if path == MODULE {
                assert_ne!(cookie, "orqella_session=fixture");
                cookie = format!("orqella_session=stale; login=other; {cookie}");
            }
            let origin = base.trim_end_matches('/');
            let mut request = format!("{}{path}", origin.replacen("http:", "ws:", 1))
                .into_client_request()
                .unwrap();
            let headers = request.headers_mut();
            headers.insert(COOKIE, cookie.parse().unwrap());
            headers.insert(ORIGIN, origin.parse().unwrap());
            headers.insert(
                "x-forwarded-host",
                HeaderValue::from_static("other.invalid"),
            );
            headers.insert(
                SEC_WEBSOCKET_PROTOCOL,
                HeaderValue::from_static("first, second"),
            );
            let (mut socket, response) = connect_async(request).await.unwrap();
            assert_eq!(response.headers()[SEC_WEBSOCKET_PROTOCOL], "second");
            socket.send(Message::text("hello")).await.unwrap();
            assert_eq!(
                socket.next().await.unwrap().unwrap(),
                Message::binary(vec![0, 255, 17])
            );
            // The WebView closes the module; the hub closes the app. Both
            // initiators must see the acknowledgement, including its reason.
            if path == MODULE {
                socket.send(finish()).await.unwrap();
            }
            assert_eq!(socket.next().await.unwrap().unwrap(), finish());
            socket.flush().await.unwrap();
        }
        server.await.unwrap();
        gateway.stop().await;
    })
    .await
    .expect("encrypted gateway exchange timed out");
}
