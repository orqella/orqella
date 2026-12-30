//! Loopback HTTPS for the signed feed and fleet tests. The host's Python
//! TLS stack may lack the hybrid group required by the hub.
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::{
    fs,
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
};
use tokio::{net::TcpListener, task::JoinSet};
use tokio_rustls::TlsAcceptor;

struct Listener(TcpListener, TlsAcceptor);

impl axum::serve::Listener for Listener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (stream, addr) = self.0.accept().await.unwrap();
        let tls = self.1.accept(stream).await.unwrap();
        assert_eq!(
            tls.get_ref()
                .1
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            rustls::NamedGroup::X25519MLKEM768
        );
        (tls, addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

// Dropping the set stops the listener. Close each response so the client
// cannot reuse a connection after a test takes the origin offline.
pub type Server = JoinSet<()>;

pub fn start(
    root: &Path,
    provider: rustls::crypto::CryptoProvider,
) -> (Server, u16, reqwest::Client) {
    let result = Command::new("openssl")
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
            "subjectAltName=IP:127.0.0.1,DNS:localhost",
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
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let tls = rustls::ServerConfig::builder_with_provider(provider.clone().into())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let client = rustls::ClientConfig::builder_with_provider(provider.into())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .tls_backend_preconfigured(client)
        .build()
        .unwrap();
    let socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = socket.local_addr().unwrap().port();
    socket.set_nonblocking(true).unwrap();
    let listener = Listener(
        TcpListener::from_std(socket).unwrap(),
        TlsAcceptor::from(std::sync::Arc::new(tls)),
    );
    let app = Router::new().fallback(serve).with_state(root.to_owned());
    let mut server = JoinSet::new();
    server.spawn(async move { axum::serve(listener, app).await.unwrap() });
    (server, port, client)
}

async fn serve(
    State(root): State<PathBuf>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut response = reply(&root, method, uri.path(), &headers).into_response();
    response
        .headers_mut()
        .insert(header::CONNECTION, "close".parse().unwrap());
    response
}

fn reply(
    root: &Path,
    method: Method,
    path: &str,
    headers: &HeaderMap,
) -> Result<Response, StatusCode> {
    if method == Method::POST && path == "/api/v1/pairing/claim" {
        return fs::read(root.join("claim"))
            .map(IntoResponse::into_response)
            .map_err(|_| StatusCode::NOT_FOUND);
    }
    if method != Method::GET {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("requests"))
        .unwrap();
    writeln!(log, "{path}").unwrap();
    if path.starts_with("/api/v1/peer/") {
        if let Some(token) = headers.get("x-orqella-peer-token") {
            let host = headers[header::HOST]
                .to_str()
                .unwrap()
                .split(':')
                .next()
                .unwrap();
            if host != fs::read_to_string(root.join("expected-host")).unwrap() {
                fs::write(root.join("wrong-host"), "").unwrap();
                return Err(StatusCode::FORBIDDEN);
            }
            if token != "test-only" {
                return Err(StatusCode::UNAUTHORIZED);
            }
        } else if !headers.get("x-orqella").is_some_and(|v| v == "1") {
            return Err(StatusCode::FORBIDDEN);
        }
        if root.join("deny").exists() {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    let public = root
        .join("public")
        .canonicalize()
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let file = public
        .join(path.trim_start_matches('/'))
        .canonicalize()
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if !file.starts_with(public) || !file.is_file() {
        return Err(StatusCode::NOT_FOUND);
    }
    match path {
        "/redirect/index.json" => {
            return Ok(
                (StatusCode::FOUND, [(header::LOCATION, "/main/index.json")]).into_response(),
            );
        }
        "/limited/index.json" => return Err(StatusCode::TOO_MANY_REQUESTS),
        _ => {}
    }
    let data = fs::read(file).unwrap();
    if root.join("interrupt").exists() && path.ends_with(".tar.gz") {
        let len = data.len();
        let partial =
            futures_util::stream::once(async move { Ok::<_, io::Error>(data[..10].to_vec()) });
        return Ok((
            [(header::CONTENT_LENGTH, len.to_string())],
            Body::from_stream(partial),
        )
            .into_response());
    }
    Ok(data.into_response())
}
