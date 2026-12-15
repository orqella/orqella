//! HTTP surface tests for the daemon router.
//!
//! These tests use the real Axum router and a real `AppState` in a temporary
//! data directory. They cover authentication, CSRF, host checks, module
//! lifecycle, asset containment, configuration redaction, themes, peers, and
//! the audit log without opening a network listener.

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use orqella::config::{Config, Paths};
use orqella::state::AppState;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use tokio::task::JoinHandle;
use tower::ServiceExt;

const HOST: &str = "orqella.localhost:9477";

static TAILSCALE_BIN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Harness {
    _root: tempfile::TempDir,
    paths: Paths,
    state: Arc<AppState>,
}

impl Harness {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        paths.ensure().unwrap();
        Self::from_paths(root, paths).await
    }

    async fn from_paths(root: tempfile::TempDir, paths: Paths) -> Self {
        let config = Config {
            peer_token: Some("peer-secret".into()),
            audit: orqella::config::AuditConfig { enabled: true },
            ..Config::default()
        };
        let state = AppState::new(paths.clone(), config).await.unwrap();
        Self {
            _root: root,
            paths,
            state,
        }
    }

    fn admin_headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(HOST));
        headers.insert("x-orqella", HeaderValue::from_static("1"));
        headers.insert(
            "x-orqella-admin-token",
            HeaderValue::from_str(&self.state.admin_token).unwrap(),
        );
        headers
    }

    async fn request(
        &self,
        method: Method,
        uri: &str,
        headers: HeaderMap,
        body: Option<Body>,
    ) -> Response {
        let mut request = Request::builder().method(method).uri(uri);
        for (name, value) in headers.iter() {
            request = request.header(name, value);
        }
        let request = request
            .body(body.unwrap_or_else(Body::empty))
            .expect("valid request");
        orqella::http::router(Arc::clone(&self.state))
            .oneshot(request)
            .await
            .expect("router response")
    }

    async fn json(&self, method: Method, uri: &str, body: Value) -> Response {
        let mut headers = self.admin_headers();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        self.request(method, uri, headers, Some(Body::from(body.to_string())))
            .await
    }
}

fn test_paths(root: &Path) -> Paths {
    Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        runtime_dir: root.join("run"),
        config_file: root.join("config/config.toml"),
        state_file: root.join("data/state.json"),
        modules_dir: root.join("data/modules"),
        workshop_dir: root.join("data/workshop"),
        logs_dir: root.join("data/logs"),
    }
}

fn write_module(root: &Path) {
    std::fs::create_dir_all(root.join("ui")).unwrap();
    std::fs::write(
        root.join("ui/index.html"),
        "<html><head></head><body>page</body></html>",
    )
    .unwrap();
    std::fs::write(root.join("ui/overview.html"), "<html>overview</html>").unwrap();
    std::fs::write(root.join("ui/settings.html"), "<html>settings</html>").unwrap();
    std::fs::write(root.join("ui/icon.svg"), "<svg></svg>").unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::write(root.join("data/secret.json"), "do-not-serve").unwrap();
    std::fs::write(
        root.join("module.toml"),
        r#"schema = 1
id = "test.http"
name = "HTTP test"
version = "0.1.0"
api_version = "1"
entry = "ui/index.html"
overview = "ui/overview.html"
settings = "ui/settings.html"
icon = "ui/icon.svg"
permissions = ["node.info"]

[[config.fields]]
key = "refresh_ms"
type = "number"
label = "Refresh"
default = 3000
min = 1000
max = 60000

[[config.fields]]
key = "mode"
type = "select"
label = "Mode"
default = "compact"
options = [
  { value = "compact", label = "Compact" },
  { value = "full", label = "Full" },
]
"#,
    )
    .unwrap();
}

async fn body_text(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn body_json(response: Response) -> Value {
    serde_json::from_str(&body_text(response).await).expect("json body")
}

#[derive(Clone, Default)]
struct FakePeer {
    tokens: Arc<std::sync::Mutex<Vec<String>>>,
    paths: Arc<std::sync::Mutex<Vec<String>>>,
    install: Arc<std::sync::Mutex<Option<Value>>>,
    manage: Arc<std::sync::Mutex<Vec<Value>>>,
}

fn fake_peer_router(peer: FakePeer) -> axum::Router {
    axum::Router::new()
        .route(
            "/api/v1/peer/module-index",
            axum::routing::get(fake_peer_index),
        )
        .route(
            "/api/v1/peer/modules/install",
            axum::routing::post(fake_peer_install),
        )
        .route(
            "/api/v1/peer/modules/{id}",
            axum::routing::get(fake_peer_manage).delete(fake_peer_manage),
        )
        .route(
            "/api/v1/peer/modules/{id}/enable",
            axum::routing::post(fake_peer_manage),
        )
        .route(
            "/api/v1/peer/modules/{id}/disable",
            axum::routing::post(fake_peer_manage),
        )
        .route(
            "/api/v1/peer/modules/{id}/permissions",
            axum::routing::post(fake_peer_manage),
        )
        .route(
            "/api/v1/peer/modules/{id}/config",
            axum::routing::post(fake_peer_manage),
        )
        .route(
            "/api/v1/peer/modules/{id}/log",
            axum::routing::get(fake_peer_manage),
        )
        .route(
            "/api/v1/peer/modules/{id}/sidecar/restart",
            axum::routing::post(fake_peer_manage),
        )
        .route(
            "/api/v1/peer/modules/{id}/update",
            axum::routing::post(fake_peer_manage),
        )
        .route(
            "/api/v1/peer/modules/{id}/checkpoint",
            axum::routing::post(fake_peer_manage),
        )
        .route(
            "/api/v1/peer/modules/{id}/export",
            axum::routing::get(fake_peer_export),
        )
        .route("/index.json", axum::routing::get(fake_index))
        .with_state(peer)
}

async fn fake_peer_index(
    axum::extract::State(peer): axum::extract::State<FakePeer>,
    headers: HeaderMap,
) -> axum::Json<Value> {
    record_peer_request(&peer, &headers, "/api/v1/peer/module-index");
    axum::Json(json!({
        "schema": 1,
        "platform": "remote-arch",
        "api_version": "1",
        "index_url": "https://example.com/index.json",
        "modules": []
    }))
}

async fn fake_peer_install(
    axum::extract::State(peer): axum::extract::State<FakePeer>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> axum::Json<Value> {
    record_peer_request(&peer, &headers, "/api/v1/peer/modules/install");
    *peer.install.lock().unwrap() = Some(body);
    axum::Json(json!({ "ok": true, "module": { "id": "remote.only" } }))
}

async fn fake_peer_manage(
    axum::extract::State(peer): axum::extract::State<FakePeer>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Option<axum::Json<Value>>,
) -> axum::Json<Value> {
    record_peer_request(&peer, &headers, uri.path());
    let body = body.map(|axum::Json(value)| value);
    let path = uri.path().to_string();
    peer.manage.lock().unwrap().push(json!({
        "method": method.as_str(),
        "path": path,
        "body": body,
    }));
    axum::Json(json!({ "ok": true, "path": path }))
}

async fn fake_peer_export(
    axum::extract::State(peer): axum::extract::State<FakePeer>,
    headers: HeaderMap,
) -> Response {
    record_peer_request(&peer, &headers, "/api/v1/peer/modules/remote.mod/export");
    (
        [
            (header::CONTENT_TYPE, "application/zip"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"remote.mod.orqella-module.zip\"",
            ),
        ],
        Body::from("zipbytes"),
    )
        .into_response()
}

async fn fake_index() -> axum::Json<Value> {
    axum::Json(json!({
        "schema": 1,
        "modules": [{
            "id": "test.indexed",
            "name": "Indexed test module",
            "publisher": { "name": "Orqella tests" },
            "versions": [{
                "version": "1.0.0",
                "api_version": "1",
                "distributions": [{
                    "source": {
                        "type": "git",
                        "url": "https://github.com/orqella/test-indexed",
                        "commit": "0123456789012345678901234567890123456789"
                    },
                    "tree_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                }]
            }]
        }]
    }))
}

fn record_peer_request(peer: &FakePeer, headers: &HeaderMap, path: &str) {
    peer.tokens.lock().unwrap().push(
        headers
            .get("x-orqella-peer-token")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string(),
    );
    peer.paths.lock().unwrap().push(path.to_string());
}

async fn start_fake_peer(peer: FakePeer) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, fake_peer_router(peer))
            .await
            .expect("fake peer");
    });
    format!("http://{address}")
}

#[tokio::test]
async fn health_reports_the_api_and_shell_versions() {
    let harness = Harness::new().await;
    let response = harness
        .request(Method::GET, "/healthz", harness.admin_headers(), None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(value["api_version"], "1.1");
    assert_eq!(value["shell_version"], orqella::shells::embedded_version());
    assert_eq!(value["shell_source"], "embedded");
}

#[tokio::test]
async fn rejects_unknown_hosts_and_accepts_loopback_aliases() {
    let harness = Harness::new().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static("evil.example"));
    let response = harness
        .request(Method::GET, "/healthz", headers, None)
        .await;
    assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);

    for host in ["127.0.0.1:9477", "localhost:9477", "[::1]:9477", HOST] {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        let response = harness
            .request(Method::GET, "/healthz", headers, None)
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{host}");
    }
}

fn enable_tailnet_session(harness: &Harness) {
    harness
        .state
        .update_config(|config| {
            config.tailnet.enabled = true;
            config.tailnet.browser_control = true;
            config.tailnet.browser_users = vec!["user@example.com".into()];
        })
        .unwrap();
    harness.state.set_tailnet_endpoints(
        Some("hub.tailnet-name.ts.net"),
        Some("https://hub.tailnet-name.ts.net:9443"),
    );
}

fn tailnet_headers(harness: &Harness) -> HeaderMap {
    let mut headers = harness.admin_headers();
    headers.remove("x-orqella-admin-token");
    headers.insert(
        header::HOST,
        HeaderValue::from_static("hub.tailnet-name.ts.net"),
    );
    headers
}

#[tokio::test]
async fn only_pinned_static_shell_bytes_are_reusable_across_launches() {
    let harness = Harness::new().await;
    let web = harness.paths.config_dir.join("web");
    std::fs::create_dir(&web).unwrap();
    std::fs::write(
        web.join("index.html"),
        r#"<script src="/assets/app.js?v=1"></script><link href="/assets/theme.css">"#,
    )
    .unwrap();
    std::fs::write(web.join("app.js"), "first").unwrap();
    std::fs::write(web.join("theme.css"), "base").unwrap();
    let custom = harness.paths.config_dir.join("theme.css");
    harness
        .state
        .update_config(|config| config.server.web_dir = Some("web".into()))
        .unwrap();
    let anonymous = HeaderMap::from_iter([(header::HOST, HeaderValue::from_static(HOST))]);
    let get = async |path: &str| {
        harness
            .request(Method::GET, path, anonymous.clone(), None)
            .await
    };
    let document = get("/").await;
    assert_eq!(document.headers()[header::CACHE_CONTROL], "no-cache");
    let html = body_text(document).await;
    let script = html.split('"').nth(1).unwrap();
    let theme = html.split('"').nth(3).unwrap();
    assert!(script.starts_with("/assets/_shell/"));
    assert_eq!(body_text(get("/").await).await, html);
    for headers in [anonymous.clone(), harness.admin_headers()] {
        let response = harness.request(Method::GET, script, headers, None).await;
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, max-age=31536000, immutable"
        );
        assert_eq!(response.headers()[header::VARY], "Origin");
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        assert_eq!(body_text(response).await, "first");
    }
    let mut foreign = anonymous.clone();
    foreign.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://untrusted.example"),
    );
    assert_eq!(
        harness
            .request(Method::GET, script, foreign, None)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    for value in ["private", "updated"] {
        std::fs::write(&custom, value).unwrap();
        let privileged = harness
            .request(Method::GET, theme, harness.admin_headers(), None)
            .await;
        assert_eq!(privileged.headers()[header::CACHE_CONTROL], "no-store");
        assert!(body_text(privileged).await.contains(value));
        let public = get(theme).await;
        assert_eq!(public.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(body_text(public).await, "base");
    }
    std::fs::write(web.join("app.js"), "other").unwrap();
    let mutable = get("/assets/app.js?v=1").await;
    assert_eq!(mutable.headers()[header::CACHE_CONTROL], "no-cache");
    assert_eq!(body_text(mutable).await, "other");
    let updated = body_text(get("/").await).await;
    assert!(!updated.contains(script));
    assert_eq!(body_text(get(script).await).await, "first");
    assert_eq!(
        body_text(get(updated.split('"').nth(1).unwrap()).await).await,
        "other"
    );
    assert_eq!(
        get("/assets/_shell/missing/app.js").await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn shell_requires_bootstrap_for_a_privileged_session_and_csrf_for_mutations() {
    let harness = Harness::new().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static(HOST));
    let response = harness
        .request(Method::GET, "/", headers.clone(), None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    assert!(
        response
            .headers()
            .contains_key(header::CONTENT_SECURITY_POLICY)
    );
    headers.insert("x-orqella", HeaderValue::from_static("1"));
    for expired in [false, true] {
        if expired {
            headers.insert(
                header::COOKIE,
                HeaderValue::from_static("orqella_session=expired"),
            );
        }
        let response = harness
            .request(Method::GET, "/__orqella/session", headers.clone(), None)
            .await;
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let status = body_json(response).await;
        assert_eq!(status["authenticated"], false);
        assert_eq!(status["privileged"], false);
        assert_eq!(status["tailnet"], false);
        for (method, path) in [
            (Method::GET, "/api/v1/info"),
            (Method::GET, "/api/v1/config"),
            (Method::GET, "/api/v1/nodes"),
            (Method::GET, "/api/v1/modules"),
            (Method::GET, "/api/v1/nodes/local/modules"),
            (Method::GET, "/api/v1/dashboards"),
            (Method::PUT, "/api/v1/dashboards"),
            (Method::PUT, "/api/v1/ecosystem/pins"),
            (Method::POST, "/api/v1/onboarding/complete"),
            (Method::POST, "/api/v1/modules/lifecycle"),
            (Method::GET, "/m/demo/"),
            (Method::GET, "/n/peer/m/demo/overview"),
        ] {
            let response = harness.request(method, path, headers.clone(), None).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }
    }

    let mut bootstrap = HeaderMap::new();
    bootstrap.insert(header::HOST, HeaderValue::from_static(HOST));
    bootstrap.insert(
        "x-orqella-bootstrap",
        HeaderValue::from_str(&harness.state.bootstrap_token).unwrap(),
    );
    let response = harness
        .request(Method::POST, "/__orqella/bootstrap", bootstrap, None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static(HOST));
    headers.insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
    let response = harness
        .request(Method::GET, "/__orqella/session", headers.clone(), None)
        .await;
    assert_eq!(body_json(response).await["privileged"], true);
    let response = harness
        .request(Method::GET, "/", headers.clone(), None)
        .await;
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    let response = harness
        .request(Method::GET, "/api/v1/config", headers.clone(), None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    // A state-changing API call needs the X-Orqella marker.
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let response = harness
        .request(
            Method::POST,
            "/api/v1/config/theme",
            headers.clone(),
            Some(Body::from(r#"{"theme":"signal"}"#)),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // Without a session or admin token it is still unauthorized.
    let mut unauthenticated = HeaderMap::new();
    unauthenticated.insert(header::HOST, HeaderValue::from_static(HOST));
    unauthenticated.insert("x-orqella", HeaderValue::from_static("1"));
    unauthenticated.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let response = harness
        .request(
            Method::POST,
            "/api/v1/config/theme",
            unauthenticated,
            Some(Body::from(r#"{"theme":"signal"}"#)),
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn info_redacts_secrets_and_theme_assets_include_user_overrides() {
    let harness = Harness::new().await;
    harness
        .state
        .update_config(|config| {
            config
                .agent
                .env
                .insert("TOKEN".into(), "literal-secret".into());
            config.proxy.push(orqella::config::ProxyConfig {
                id: "demo".into(),
                title: "Demo".into(),
                base_url: "http://user:password@127.0.0.1:8080".into(),
                host: None,
                websocket: true,
                frame: false,
                rewrite_origin: false,
            });
        })
        .unwrap();
    let response = harness
        .request(Method::GET, "/api/v1/info", harness.admin_headers(), None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(value["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(value["api_version"], "1.1");
    assert_eq!(value["api"]["current"], "1.1");
    assert_eq!(value["sdk_protocol"], 1);
    assert_eq!(value["broker_protocol"], 1);
    assert_eq!(value["dashboard_document"]["current"], 3);
    assert_eq!(value["shell"]["source"], "embedded");
    assert_eq!(
        value["shell"]["version"],
        orqella::shells::embedded_version()
    );
    assert_eq!(
        value["shell"]["bundled_version"],
        orqella::shells::embedded_version()
    );
    assert!(
        value["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|capability| capability == "shell.bundles")
    );
    assert_eq!(value["config"]["agent"]["env"]["TOKEN"], "[redacted]");
    let base = value["config"]["proxy"][0]["base_url"].as_str().unwrap();
    assert!(!base.contains("user"), "{base}");
    assert!(!base.contains("password"), "{base}");

    std::fs::write(
        harness.paths.config_dir.join("theme.css"),
        ":root { --user-override: 1; }",
    )
    .unwrap();
    let response = harness
        .request(
            Method::GET,
            "/assets/theme.css",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let css = body_text(response).await;
    assert!(css.contains("--user-override"));
    assert!(css.contains("--bg"));
    let response = harness
        .request(
            Method::GET,
            "/assets/theme.css",
            HeaderMap::from_iter([(header::HOST, HeaderValue::from_static(HOST))]),
            None,
        )
        .await;
    assert!(!body_text(response).await.contains("--user-override"));

    let response = harness
        .request(
            Method::GET,
            "/sdk/orqella.js",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body_text(response).await.contains("window.orqella"));

    let response = harness
        .request(Method::GET, "/favicon.ico", harness.admin_headers(), None)
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn theme_and_agent_settings_validate_input() {
    let harness = Harness::new().await;
    let response = harness
        .json(
            Method::POST,
            "/api/v1/config/theme",
            json!({"theme": "nope"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = harness
        .json(
            Method::POST,
            "/api/v1/config/theme",
            json!({"theme": "signal"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(harness.state.config().theme, "signal");

    let response = harness
        .json(
            Method::POST,
            "/api/v1/config/agent",
            json!({
                "preset": "custom",
                "command": " ",
                "args": [],
                "env": {},
                "timeout_secs": 0,
                "viewer": {}
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = harness
        .json(
            Method::POST,
            "/api/v1/config/agent",
            json!({
                "preset": "custom",
                "command": "my-agent",
                "args": ["--json"],
                "env": {"TOKEN": "[redacted]"},
                "timeout_secs": 999999,
                "viewer": {"kind": "url", "url": "https://example.com/{session}"}
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(value["agent"]["timeout_secs"], 86400);
    assert_eq!(value["agent"]["viewer"]["kind"], "url");
}

#[tokio::test]
async fn module_storage_preserves_concurrent_keys_and_reports_io_failure() {
    let harness = Harness::new().await;
    let source = tempfile::tempdir().unwrap();
    write_module(source.path());
    let manifest = source.path().join("module.toml");
    let raw = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, raw.replace("node.info", "storage")).unwrap();
    let install = harness
        .json(
            Method::POST,
            "/api/v1/modules/install",
            json!({"path": source.path().to_string_lossy()}),
        )
        .await;
    assert_eq!(
        install.status(),
        StatusCode::OK,
        "{}",
        body_text(install).await
    );

    let path = "/api/v1/modules/test.http/rpc";
    let writes = (0..20).map(|i| {
        harness.json(
            Method::POST,
            path,
            json!({"method":"storage.set", "params":{"key":i.to_string(), "value":i}}),
        )
    });
    for response in futures_util::future::join_all(writes).await {
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{}",
            body_text(response).await
        );
    }
    let file = harness.paths.data_dir.join("module-data/test.http.json");
    let stored: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    for i in 0..20 {
        assert_eq!(stored[i.to_string()], i);
    }

    // A non-directory ancestor fails reliably even in root-run CI.
    let parent = file.parent().unwrap();
    std::fs::rename(parent, parent.with_extension("saved")).unwrap();
    std::fs::write(parent, "").unwrap();
    let failed = harness
        .json(
            Method::POST,
            path,
            json!({"method":"storage.set", "params":{"key":"bad", "value":1}}),
        )
        .await;
    assert_eq!(failed.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_json(failed).await["ok"], false);
}

#[tokio::test]
async fn module_lifecycle_serves_assets_enforces_permissions_and_config() {
    let harness = Harness::new().await;
    let source = tempfile::tempdir().unwrap();
    write_module(source.path());

    let response = harness
        .json(
            Method::POST,
            "/api/v1/modules/install",
            json!({"path": source.path().to_string_lossy()}),
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body_text(response).await
    );

    let response = harness
        .request(
            Method::GET,
            "/api/v1/modules",
            harness.admin_headers(),
            None,
        )
        .await;
    let modules = body_json(response).await;
    assert!(
        modules
            .as_array()
            .unwrap()
            .iter()
            .any(|module| module["id"] == "test.http")
    );
    assert!(modules[0]["ws_token"].is_string());
    let peer = HeaderMap::from_iter([
        (header::HOST, HeaderValue::from_static(HOST)),
        (
            "x-orqella-peer-token".parse().unwrap(),
            HeaderValue::from_static("peer-secret"),
        ),
    ]);
    let response = harness
        .request(Method::GET, "/api/v1/peer/modules", peer, None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let peer_modules = body_json(response).await;
    assert_eq!(peer_modules[0]["id"], "test.http");
    assert!(peer_modules[0].get("ws_token").is_none());
    let mut expected = serde_json::to_value(&harness.state.modules.list()[0]).unwrap();
    expected["sidecar"] = json!(harness.state.sidecars.status("test.http"));
    assert_eq!(peer_modules[0], expected);
    expected["ws_token"] = json!(harness.state.ws_token("test.http"));
    assert_eq!(modules[0], expected);

    let response = harness
        .request(
            Method::GET,
            "/api/v1/modules/test.http",
            harness.admin_headers(),
            None,
        )
        .await;
    let detail = body_json(response).await;
    assert_eq!(detail["manifest"]["id"], "test.http");
    assert_eq!(detail["config"]["refresh_ms"], 3000);

    // Module pages are injected with the SDK and a relative base.
    let response = harness
        .request(Method::GET, "/m/test.http/", harness.admin_headers(), None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let page = body_text(response).await;
    assert!(page.contains("<base href=\"/m/test.http/ui/\">"));
    assert!(page.contains("window.orqella"));
    assert!(page.contains("page"));

    let anonymous = HeaderMap::from_iter([(header::HOST, HeaderValue::from_static(HOST))]);
    for path in ["/m/test.http/", "/m/test.http/ui/index%2ehtml"] {
        let response = harness
            .request(Method::GET, path, anonymous.clone(), None)
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }

    // Runtime data and private files never leave the daemon.
    for path in [
        "/m/test.http/data/secret.json",
        "/m/test.http/module.toml",
        "/m/test.http/../module.toml",
    ] {
        let response = harness
            .request(Method::GET, path, harness.admin_headers(), None)
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }

    // RPC has a permission gate. The install granted node.info because it is
    // non-sensitive; revoke it and confirm the same call is rejected.
    let response = harness
        .json(
            Method::POST,
            "/api/v1/modules/test.http/rpc",
            json!({"method": "module.info"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = harness
        .json(
            Method::POST,
            "/api/v1/modules/test.http/permissions",
            json!({"permissions": []}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = harness
        .json(
            Method::POST,
            "/api/v1/modules/test.http/rpc",
            json!({"method": "system.info"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = harness
        .json(
            Method::POST,
            "/api/v1/modules/test.http/permissions",
            json!({"permissions": ["node.info"]}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = harness
        .json(
            Method::POST,
            "/api/v1/modules/test.http/rpc",
            json!({"method": "system.info"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(value["result"]["local"], true);

    // Config updates validate types and bounds.
    let response = harness
        .json(
            Method::POST,
            "/api/v1/modules/test.http/config",
            json!({"values": {"refresh_ms": 10, "mode": "compact"}}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = harness
        .json(
            Method::POST,
            "/api/v1/modules/test.http/config",
            json!({"values": {"refresh_ms": 5000, "mode": "full"}}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        harness.state.modules.get("test.http").unwrap().state.config["mode"],
        "full"
    );

    // Disabling hides both pages and RPC.
    let response = harness
        .json(Method::POST, "/api/v1/modules/test.http/disable", json!({}))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = harness
        .request(Method::GET, "/m/test.http/", harness.admin_headers(), None)
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = harness
        .json(
            Method::POST,
            "/api/v1/modules/test.http/rpc",
            json!({"method": "module.info"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = harness
        .json(Method::POST, "/api/v1/modules/test.http/enable", json!({}))
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let changes = body_json(
        harness
            .request(
                Method::GET,
                "/api/v1/history",
                harness.admin_headers(),
                None,
            )
            .await,
    )
    .await;
    assert!(
        changes["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["module"] == "test.http"
                && event["action"] == "module.enable"
                && event["initiator"] == "Admin client")
    );
    assert!(!changes.to_string().contains(&harness.state.admin_token));

    // Export produces a signed archive that can be removed and re-imported.
    let response = harness
        .request(
            Method::GET,
            "/api/v1/modules/test.http/export",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let archive = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();

    let response = harness
        .request(
            Method::DELETE,
            "/api/v1/modules/test.http",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(harness.state.modules.get("test.http").is_none());

    let response = harness
        .request(
            Method::POST,
            "/api/v1/modules/import",
            harness.admin_headers(),
            Some(Body::from(archive)),
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body_text(response).await
    );
    assert!(harness.state.modules.get("test.http").is_some());
}

#[tokio::test]
async fn module_index_and_install_follow_the_selected_machine() {
    let harness = Harness::new().await;
    let peer = FakePeer::default();
    let base = start_fake_peer(peer.clone()).await;
    harness
        .state
        .update_config(|config| {
            config.modules.index_url = format!("{base}/index.json");
            config.peers = vec![orqella::config::PeerConfig {
                id: "peer1".into(),
                machine_id: "peer1".into(),
                name: "Peer One".into(),
                transport: orqella::config::PeerTransport::Direct,
                url: Some(base.clone()),
                token: "peer-secret".into(),
                priority: 100,
                tailnet_node_id: String::new(),
            }];
        })
        .unwrap();

    // The local node reads the local daemon's index and installed state.
    let response = harness
        .request(
            Method::GET,
            "/api/v1/nodes/local/module-index",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let catalog = body_json(response).await;
    assert_eq!(catalog["modules"][0]["id"], "test.indexed");
    assert_eq!(catalog["modules"][0]["installed"], false);

    // A peer node goes through the peer's module index endpoint.
    let response = harness
        .request(
            Method::GET,
            "/api/v1/nodes/peer1/module-index",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let catalog = body_json(response).await;
    assert_eq!(catalog["platform"], "remote-arch");
    assert_eq!(
        peer.paths.lock().unwrap().last().map(String::as_str),
        Some("/api/v1/peer/module-index")
    );

    // An index install is forwarded to the selected peer with the body intact.
    let response = harness
        .json(
            Method::POST,
            "/api/v1/nodes/peer1/modules/install",
            json!({"index_id": "remote.only", "index_version": "2.0.0"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await["module"]["id"], "remote.only");
    let forwarded = peer.install.lock().unwrap().clone().unwrap();
    assert_eq!(forwarded["index_id"], "remote.only");
    assert_eq!(forwarded["index_version"], "2.0.0");
    assert_eq!(
        peer.paths.lock().unwrap().last().map(String::as_str),
        Some("/api/v1/peer/modules/install")
    );
    assert!(
        peer.tokens
            .lock()
            .unwrap()
            .iter()
            .all(|token| token == "peer-secret")
    );

    // The peer-only module index endpoint still requires the peer token.
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static(HOST));
    let response = harness
        .request(
            Method::GET,
            "/api/v1/peer/module-index",
            headers.clone(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    headers.insert(
        "x-orqella-peer-token",
        HeaderValue::from_static("peer-secret"),
    );
    let response = harness
        .request(Method::GET, "/api/v1/peer/module-index", headers, None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await["modules"][0]["id"],
        "test.indexed"
    );
}

#[tokio::test]
async fn module_management_follows_the_selected_machine() {
    let harness = Harness::new().await;
    let source = tempfile::tempdir().unwrap();
    write_module(source.path());
    let response = harness
        .json(
            Method::POST,
            "/api/v1/nodes/local/modules/install",
            json!({"path": source.path().to_string_lossy()}),
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body_text(response).await
    );

    // Local management routes delegate to the local daemon.
    let response = harness
        .json(
            Method::POST,
            "/api/v1/nodes/local/modules/test.http/disable",
            json!({}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        !harness
            .state
            .modules
            .get("test.http")
            .unwrap()
            .state
            .enabled
    );

    let response = harness
        .json(
            Method::POST,
            "/api/v1/nodes/local/modules/test.http/permissions",
            json!({"permissions": ["node.info"], "sandbox_acknowledged": false}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        harness
            .state
            .modules
            .get("test.http")
            .unwrap()
            .state
            .granted_permissions,
        vec!["node.info".to_string()]
    );

    let response = harness
        .request(
            Method::GET,
            "/api/v1/nodes/local/modules/test.http/log",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body_json(response).await["text"].is_string());

    // Peer management requests are forwarded with the peer token and body.
    let peer = FakePeer::default();
    let base = start_fake_peer(peer.clone()).await;
    harness
        .state
        .update_config(|config| {
            config.peers = vec![orqella::config::PeerConfig {
                id: "peer1".into(),
                machine_id: "peer1".into(),
                name: "Peer One".into(),
                transport: orqella::config::PeerTransport::Direct,
                url: Some(base),
                token: "peer-secret".into(),
                priority: 100,
                tailnet_node_id: String::new(),
            }];
        })
        .unwrap();

    let response = harness
        .json(
            Method::POST,
            "/api/v1/nodes/peer1/modules/remote.mod/enable",
            json!({}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = harness
        .json(
            Method::POST,
            "/api/v1/nodes/peer1/modules/remote.mod/permissions",
            json!({"permissions": ["node.info"], "sandbox_acknowledged": false}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = harness
        .json(
            Method::DELETE,
            "/api/v1/nodes/peer1/modules/remote.mod",
            json!({}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = harness
        .request(
            Method::GET,
            "/api/v1/nodes/peer1/modules/remote.mod/log",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = harness
        .request(
            Method::GET,
            "/api/v1/nodes/peer1/modules/remote.mod/export",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/zip"
    );
    assert_eq!(body_text(response).await, "zipbytes");

    let manage = peer.manage.lock().unwrap().clone();
    assert!(manage.iter().any(|entry| {
        entry["method"] == "POST" && entry["path"] == "/api/v1/peer/modules/remote.mod/enable"
    }));
    assert!(manage.iter().any(|entry| {
        entry["method"] == "POST"
            && entry["path"] == "/api/v1/peer/modules/remote.mod/permissions"
            && entry["body"]["permissions"][0] == "node.info"
    }));
    assert!(manage.iter().any(|entry| {
        entry["method"] == "DELETE" && entry["path"] == "/api/v1/peer/modules/remote.mod"
    }));
    assert!(
        peer.tokens
            .lock()
            .unwrap()
            .iter()
            .all(|token| token == "peer-secret")
    );

    // The peer-only management endpoint authenticates with the peer token.
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static(HOST));
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let response = harness
        .request(
            Method::POST,
            "/api/v1/peer/modules/test.http/enable",
            headers.clone(),
            Some(Body::from("{}")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    headers.insert(
        "x-orqella-peer-token",
        HeaderValue::from_static("peer-secret"),
    );
    let response = harness
        .request(
            Method::POST,
            "/api/v1/peer/modules/test.http/enable",
            headers,
            Some(Body::from("{}")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        harness
            .state
            .modules
            .get("test.http")
            .unwrap()
            .state
            .enabled
    );
}

#[tokio::test]
async fn fresh_daemon_seeds_a_deletable_default_dashboard() {
    let harness = Harness::new().await;
    let source = tempfile::tempdir().unwrap();
    write_module(source.path());
    harness
        .state
        .modules
        .install_from_path(source.path())
        .unwrap();

    let response = harness
        .request(
            Method::GET,
            "/api/v1/dashboards",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(value["initialized"], true);
    assert_eq!(value["dashboards"].as_array().unwrap().len(), 1);
    assert_eq!(value["dashboards"][0]["id"], "dashboard-default");
    assert_eq!(value["dashboards"][0]["name"], "Dashboard");
    assert_eq!(value["dashboards"][0]["visible"]["test.http"], true);
    assert_eq!(value["layoutsInitialized"], false);

    // A second read must not duplicate the seeded dashboard.
    let response = harness
        .request(
            Method::GET,
            "/api/v1/dashboards",
            harness.admin_headers(),
            None,
        )
        .await;
    let value = body_json(response).await;
    assert_eq!(value["dashboards"].as_array().unwrap().len(), 1);

    // Deleting it is remembered: an existing empty document is not reseeded.
    let response = harness
        .json(
            Method::PUT,
            "/api/v1/dashboards",
            json!({ "revision": 0, "dashboards": [] }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = harness
        .request(
            Method::GET,
            "/api/v1/dashboards",
            harness.admin_headers(),
            None,
        )
        .await;
    let value = body_json(response).await;
    assert_eq!(value["initialized"], true);
    assert_eq!(value["dashboards"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn dashboard_layouts_require_a_known_dashboard() {
    let harness = Harness::new().await;
    let response = harness
        .json(
            Method::PUT,
            "/api/v1/dashboards",
            json!({ "revision": 0, "dashboards": [{ "id": "ops", "name": "Ops" }] }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = harness
        .json(
            Method::PUT,
            "/api/v1/dashboards/ops/layout/desktop",
            json!({
                "revision": 0,
                "layout": {
                    "columns": 4,
                    "order": ["demo"],
                    "sizes": { "demo": { "width": 2, "height": 3 } },
                    "positions": { "demo": { "x": 0, "y": 0 } }
                }
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved = body_json(response).await;
    assert_eq!(saved["layoutsInitialized"], true);
    assert_eq!(saved["layouts"]["ops"]["desktop"]["columns"], 4);

    let response = harness
        .json(
            Method::PUT,
            "/api/v1/dashboards/missing/layout/desktop",
            json!({ "layout": {} }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = harness
        .request(
            Method::GET,
            "/api/v1/dashboards",
            harness.admin_headers(),
            None,
        )
        .await;
    let value = body_json(response).await;
    assert_eq!(value["initialized"], true);
    assert!(value.get("overview").is_none());
    assert_eq!(value["layouts"]["ops"]["desktop"]["order"][0], "demo");
}

#[tokio::test]
async fn dashboard_sync_fans_out_best_effort_and_omits_missing_peer_modules() {
    let source = Harness::new().await;
    let target = Harness::new().await;
    for harness in [&source, &target] {
        let module = tempfile::tempdir().unwrap();
        write_module(module.path());
        harness
            .state
            .modules
            .install_from_path(module.path())
            .unwrap();
    }
    let (target_address, target_task) = serve_harness(&target).await;
    source
        .state
        .update_config(|config| {
            config.peers = vec![
                orqella::config::PeerConfig {
                    id: "target-route".into(),
                    machine_id: "target-machine".into(),
                    name: "Target".into(),
                    transport: orqella::config::PeerTransport::Direct,
                    url: Some(format!("http://{target_address}")),
                    token: "peer-secret".into(),
                    priority: 100,
                    tailnet_node_id: String::new(),
                },
                orqella::config::PeerConfig {
                    id: "offline-route".into(),
                    machine_id: "offline-machine".into(),
                    name: "Offline".into(),
                    transport: orqella::config::PeerTransport::Direct,
                    url: Some("http://127.0.0.1:1".into()),
                    token: "peer-secret".into(),
                    priority: 100,
                    tailnet_node_id: String::new(),
                },
            ];
        })
        .unwrap();

    // Target already has its own dashboards; sync must preserve them.
    let response = target
        .json(
            Method::PUT,
            "/api/v1/dashboards",
            json!({
                "revision": 0,
                "dashboards": [
                    { "id": "dashboard-default", "name": "Dashboard", "visible": {} },
                    { "id": "personal", "name": "Personal", "visible": {} }
                ]
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = source
        .json(
            Method::PUT,
            "/api/v1/dashboards",
            json!({
                "revision": 0,
                "dashboards": [{
                    "id": "ops",
                    "name": "Ops",
                    "visible": {
                        "test.http": true,
                        "missing.module": true,
                        "peer:test.http": false
                    }
                }]
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = source
        .json(
            Method::PUT,
            "/api/v1/dashboards/ops/layout/desktop",
            json!({
                "revision": 0,
                "layout": {
                    "columns": 4,
                    "order": ["missing.module", "test.http"],
                    "sizes": {
                        "missing.module": { "width": 2, "height": 3 },
                        "test.http": { "width": 4, "height": 2 }
                    },
                    "positions": {
                        "missing.module": { "x": 0, "y": 0 },
                        "test.http": { "x": 0, "y": 3 }
                    }
                }
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = source
        .json(
            Method::PUT,
            "/api/v1/dashboards/ops/layout/mobile",
            json!({
                "revision": 0,
                "layout": {
                    "order": ["missing.module", "test.http"],
                    "sizes": { "missing.module": { "height": 2 }, "test.http": { "height": 4 } }
                }
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = source
        .json(Method::POST, "/api/v1/dashboards/ops/sync", json!({}))
        .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body_text(response).await
    );
    let sync = body_json(response).await;
    assert_eq!(sync["local"]["ok"], true);
    let peers = sync["peers"].as_array().unwrap();
    assert_eq!(peers.len(), 2);
    let target_result = peers
        .iter()
        .find(|peer| peer["id"] == "target-machine")
        .expect("target sync result");
    assert_eq!(target_result["ok"], true, "{target_result}");
    assert_eq!(target_result["omitted"], json!(["missing.module"]));
    let offline_result = peers
        .iter()
        .find(|peer| peer["id"] == "offline-machine")
        .expect("offline sync result");
    assert_eq!(offline_result["ok"], false);
    assert!(
        offline_result["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty())
    );

    let response = target
        .request(
            Method::GET,
            "/api/v1/dashboards",
            target.admin_headers(),
            None,
        )
        .await;
    let document = body_json(response).await;
    let dashboards = document["dashboards"].as_array().unwrap();
    assert_eq!(dashboards.len(), 3);
    assert!(
        dashboards
            .iter()
            .any(|dashboard| dashboard["id"] == "personal")
    );
    let ops = dashboards
        .iter()
        .find(|dashboard| dashboard["id"] == "ops")
        .expect("synced dashboard");
    assert_eq!(ops["name"], "Ops");
    assert_eq!(ops["visible"], json!({ "test.http": true }));
    assert_eq!(
        document["layouts"]["ops"]["desktop"]["order"],
        json!(["test.http"])
    );
    assert!(document["layouts"]["ops"]["desktop"]["sizes"]["missing.module"].is_null());
    assert_eq!(
        document["layouts"]["ops"]["desktop"]["sizes"]["test.http"]["height"],
        2
    );
    assert_eq!(
        document["layouts"]["ops"]["mobile"]["order"],
        json!(["test.http"])
    );
    assert!(document["layouts"]["ops"]["mobile"]["sizes"]["missing.module"].is_null());
    target_task.abort();
}

#[tokio::test]
async fn shared_dashboards_round_trip_validate_layouts() {
    let harness = Harness::new().await;
    let response = harness
        .request(
            Method::GET,
            "/api/v1/dashboards",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_json(response).await;
    assert_eq!(value["initialized"], true);
    assert_eq!(value["revision"], 0);
    assert_eq!(value["dashboards"].as_array().unwrap().len(), 1);
    assert_eq!(value["dashboards"][0]["id"], "dashboard-default");
    assert_eq!(value["layoutsInitialized"], false);
    assert!(value.get("overview").is_none());

    let response = harness
        .json(
            Method::PUT,
            "/api/v1/dashboards",
            json!({
                "revision": 0,
                "dashboards": [
                    {
                        "id": "dashboard-work",
                        "name": "Work",
                        "visible": { "demo": true },
                        "layout": { "columns": 9 }
                    }
                ],
                // Older clients still send the retired overview block; the
                // daemon ignores it instead of rejecting the save.
                "overview": { "visible": { "demo": true } }
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved = body_json(response).await;
    assert_eq!(saved["initialized"], true);
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["dashboards"][0]["name"], "Work");
    assert_eq!(saved["dashboards"][0]["visible"]["demo"], true);
    assert!(
        saved["dashboards"][0].get("layout").is_none(),
        "per-dashboard layout must stay out of dashboard definitions"
    );
    assert!(saved.get("overview").is_none());
    assert_eq!(saved["layouts"].as_object().unwrap().len(), 0);
    assert_eq!(saved["layoutsInitialized"], false);

    let response = harness
        .json(
            Method::PUT,
            "/api/v1/dashboards/dashboard-work/layout/desktop",
            json!({
                "revision": 0,
                "layout": {
                    "columns": 12,
                    "order": ["demo"],
                    "sizes": { "demo": { "width": 6, "height": 3 } },
                    "positions": { "demo": { "x": 0, "y": 0 } }
                }
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved = body_json(response).await;
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["layoutsInitialized"], true);
    assert_eq!(saved["layouts"]["dashboard-work"]["desktop"]["columns"], 12);
    assert_eq!(
        saved["layouts"]["dashboard-work"]["desktop"]["positions"]["demo"]["x"],
        0
    );
    assert!(saved["layouts"]["dashboard-work"]["mobile"].is_null());

    let response = harness
        .json(
            Method::PUT,
            "/api/v1/dashboards/dashboard-work/layout/mobile",
            json!({
                "revision": 0,
                "layout": {
                    "order": ["demo"],
                    "sizes": { "demo": { "height": 4 } }
                }
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved = body_json(response).await;
    assert_eq!(
        saved["layouts"]["dashboard-work"]["mobile"]["order"][0],
        "demo"
    );
    assert_eq!(
        saved["layouts"]["dashboard-work"]["desktop"]["columns"], 12,
        "mobile writes must not replace the desktop profile"
    );

    for (profile, layout) in [
        ("tablet", json!({})),
        ("desktop", json!([])),
        ("desktop", json!({ "columns": 0 })),
        ("desktop", json!({ "order": [1] })),
    ] {
        let response = harness
            .json(
                Method::PUT,
                &format!("/api/v1/dashboards/dashboard-work/layout/{profile}"),
                json!({ "layout": layout }),
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "profile={profile} layout={layout}"
        );
    }

    let response = harness
        .json(
            Method::PUT,
            "/api/v1/dashboards",
            json!({ "revision": 3, "dashboards": [] }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved = body_json(response).await;
    assert!(saved["layouts"]["dashboard-work"].is_null());
    assert!(saved.get("overview").is_none());

    let response = harness
        .request(
            Method::GET,
            "/api/v1/dashboards",
            harness.admin_headers(),
            None,
        )
        .await;
    let value = body_json(response).await;
    assert_eq!(value["revision"], 4);

    for body in [
        json!({"dashboards": [{"id": "a", "name": "Same"}, {"id": "b", "name": "same"}]}),
        json!({"dashboards": [{"id": "bad id", "name": "Bad"}]}),
        json!({"dashboards": [{"id": "a", "name": " "}]}),
    ] {
        let response = harness.json(Method::PUT, "/api/v1/dashboards", body).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn recent_destinations_are_bounded_clearable_and_do_not_invalidate_dashboard_edits() {
    let harness = Harness::new().await;
    let url = "/api/v1/recents";
    for invalid in [
        json!({"kind":"module","node":"local","id":"files","path":"/private"}),
        json!({"kind":"module","node":"local","id":"https://private"}),
        json!({"kind":"build","node":"local","id":"private prompt"}),
    ] {
        assert!(
            harness
                .json(Method::POST, url, invalid)
                .await
                .status()
                .is_client_error()
        );
    }
    for n in (0..21).chain([1]) {
        let item = json!({"kind":"module","node":"local","id":format!("app-{n}")});
        assert_eq!(
            harness.json(Method::POST, url, item).await.status(),
            StatusCode::OK
        );
    }
    let recent = body_json(
        harness
            .request(Method::GET, url, harness.admin_headers(), None)
            .await,
    )
    .await;
    let list = recent["recent"].as_array().unwrap();
    assert_eq!(list.len(), 20);
    assert_eq!(list[0]["id"], "app-1");
    assert_eq!(list[1]["id"], "app-20");
    assert_eq!(list.iter().filter(|d| d["id"] == "app-1").count(), 1);
    assert!(list.iter().all(|d| d["id"] != "app-0"));
    let cleared = body_json(
        harness
            .request(Method::DELETE, url, harness.admin_headers(), None)
            .await,
    )
    .await;
    assert_eq!(cleared["recent"], json!([]));
    let doc = body_json(
        harness
            .request(
                Method::GET,
                "/api/v1/dashboards",
                harness.admin_headers(),
                None,
            )
            .await,
    )
    .await;
    assert_eq!(doc["revision"], 0);
    assert_eq!(doc["dashboards"][0]["name"], "Dashboard");
}

#[tokio::test]
async fn stale_clients_cannot_erase_remote_dashboards_layouts_or_pins() {
    let harness = Harness::new().await;
    let url = "/api/v1/dashboards";
    let body = json!({"revision":0, "dashboards":[{"id":"studio", "name":"Studio"}]});
    assert_eq!(
        harness.json(Method::PUT, url, body).await.status(),
        StatusCode::OK
    );
    for (bad, code) in [
        (json!({"dashboards":[]}), StatusCode::PRECONDITION_REQUIRED),
        (json!({"revision":0,"dashboards":[]}), StatusCode::CONFLICT),
    ] {
        assert_eq!(harness.json(Method::PUT, url, bad).await.status(), code);
    }
    let layout = "/api/v1/dashboards/studio/layout/mobile";
    let edit = json!({"revision":0,"layout":{"order":["files"]}});
    for _ in 0..2 {
        let saved = body_json(harness.json(Method::PUT, layout, edit.clone()).await).await;
        assert_eq!(saved["revision"], 2);
        assert_eq!(saved["layoutRevisions"]["studio"]["mobile"], 2);
    }
    assert_eq!(
        harness
            .json(Method::PUT, layout, json!({"revision":0,"layout":{}}))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let pins = "/api/v1/ecosystem/pins";
    for change in [
        json!({"local\u{0}files":1}),
        json!({"studio\u{0}feed":2}),
        json!({"local\u{0}files":null}),
    ] {
        assert_eq!(
            harness
                .json(Method::PUT, pins, json!({"changes":change}))
                .await
                .status(),
            StatusCode::OK
        );
    }
    let saved = body_json(
        harness
            .request(Method::GET, pins, harness.admin_headers(), None)
            .await,
    )
    .await;
    assert_eq!(saved["pins"], json!({"studio\u{0}feed":2}));
}

#[tokio::test]
async fn module_surfaces_and_missing_modules_return_expected_statuses() {
    let harness = Harness::new().await;
    let source = tempfile::tempdir().unwrap();
    write_module(source.path());
    harness
        .state
        .modules
        .install_from_path(source.path())
        .unwrap();

    for (path, marker) in [
        ("/m/test.http/overview", "overview"),
        ("/m/test.http/settings", "settings"),
        ("/m/test.http/ui/overview.html", "overview"),
    ] {
        let response = harness
            .request(Method::GET, path, harness.admin_headers(), None)
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert!(body_text(response).await.contains(marker), "{path}");
    }

    for path in [
        "/m/missing/",
        "/m/test.http/missing.html",
        "/api/v1/modules/missing",
        "/api/v1/modules/missing/log",
    ] {
        let response = harness
            .request(Method::GET, path, harness.admin_headers(), None)
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn build_history_can_be_cleared_and_removed() {
    let harness = Harness::new().await;
    let info = harness
        .request(
            Method::GET,
            "/api/v1/nodes/local/build/workshop",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(body_json(info).await["protocol"], 1);
    for path in [
        "/api/v1/peer/build/workshop",
        "/api/v1/peer/build/unknown/changes",
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(HOST));
        assert_eq!(
            harness
                .request(Method::GET, path, headers, None)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let response = harness
        .request(
            Method::DELETE,
            "/api/v1/build",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await,
        json!({ "ok": true, "removed": 0 })
    );

    let response = harness
        .request(
            Method::DELETE,
            "/api/v1/nodes/local/build",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await["removed"], 0);

    let response = harness
        .request(
            Method::DELETE,
            "/api/v1/build/does-not-exist",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = harness
        .request(
            Method::DELETE,
            "/api/v1/nodes/local/build/does-not-exist",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn interrupted_build_results_can_be_recovered() {
    let root = tempfile::tempdir().unwrap();
    let paths = test_paths(root.path());
    paths.ensure().unwrap();
    let workspace = paths.workshop_dir.join("jobs/recover-me");
    write_module(&workspace);
    let jobs_dir = paths.workshop_dir.join("agent-jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    let job = json!({
        "id": "recover-me",
        "prompt": "build it",
        "status": "interrupted",
        "error": null,
        "module_id": null,
        "workspace": workspace.to_string_lossy().to_string(),
        "kind": "module",
        "started_at": "2026-11-11T20:00:00.000Z",
        "finished_at": "2026-11-11T20:10:00.000Z",
        "session_id": null
    });
    std::fs::write(
        jobs_dir.join("recover-me.json"),
        serde_json::to_vec(&job).unwrap(),
    )
    .unwrap();

    let harness = Harness::from_paths(root, paths).await;
    let validate = harness
        .json(
            Method::POST,
            "/api/v1/nodes/local/build/workshop",
            json!({"action":"validate","id":"recover-me"}),
        )
        .await;
    assert_eq!(validate.status(), StatusCode::CONFLICT);
    assert!(harness.state.modules.get("test.http").is_none());
    let response = harness
        .request(
            Method::POST,
            "/api/v1/build/recover-me/recover",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(body["job"]["status"], "succeeded");
    assert_eq!(body["job"]["recovered"], true);
    assert_eq!(body["job"]["module_id"], "test.http");
    assert!(harness.state.modules.get("test.http").is_some());
}

#[tokio::test]
async fn peer_endpoints_require_the_peer_token_and_expose_safe_inventory() {
    let harness = Harness::new().await;
    let source = tempfile::tempdir().unwrap();
    write_module(source.path());
    harness
        .state
        .modules
        .install_from_path(source.path())
        .unwrap();

    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static(HOST));
    let response = harness
        .request(Method::GET, "/api/v1/peer/ping", headers.clone(), None)
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    headers.insert(
        "x-orqella-peer-token",
        HeaderValue::from_static("peer-secret"),
    );
    let response = harness
        .request(Method::DELETE, "/api/v1/peer/build", headers.clone(), None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await["removed"], 0);
    let response = harness
        .request(
            Method::DELETE,
            "/api/v1/peer/build/does-not-exist",
            headers.clone(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = harness
        .request(
            Method::POST,
            "/api/v1/peer/build/does-not-exist/recover",
            headers.clone(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = harness
        .request(Method::GET, "/api/v1/peer/ping", headers.clone(), None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await["ok"], true);

    let response = harness
        .request(Method::GET, "/api/v1/peer/info", headers.clone(), None)
        .await;
    let info = body_json(response).await;
    assert!(
        info["modules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|module| module["id"] == "test.http")
    );
    assert!(info.get("config").is_none());

    let response = harness
        .request(Method::GET, "/api/v1/peer/wake", headers, None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body_json(response).await["interfaces"].is_array());
}

#[tokio::test]
async fn audit_endpoint_is_opt_in_and_returns_newest_first() {
    let harness = Harness::new().await;
    let response = harness
        .json(
            Method::POST,
            "/api/v1/config/theme",
            json!({"theme": "daybreak"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = harness
        .json(
            Method::POST,
            "/api/v1/config/theme",
            json!({"theme": "foundry"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = harness
        .request(Method::GET, "/api/v1/audit", harness.admin_headers(), None)
        .await;
    let value = body_json(response).await;
    assert_eq!(value["enabled"], true);
    let events = value["events"].as_array().unwrap();
    assert!(events.len() >= 2);
    assert_eq!(events[0]["detail"]["theme"], "foundry");
    assert_eq!(events[1]["detail"]["theme"], "daybreak");

    harness
        .state
        .update_config(|config| config.audit.enabled = false)
        .unwrap();
    let response = harness
        .request(Method::GET, "/api/v1/audit", harness.admin_headers(), None)
        .await;
    let value = body_json(response).await;
    assert_eq!(value["enabled"], false);
    assert!(value["events"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn trusted_key_endpoint_requires_admin_and_valid_hex() {
    let harness = Harness::new().await;
    let response = harness
        .json(
            Method::POST,
            "/api/v1/trusted-keys",
            json!({"public_key": "not-hex", "label": "bad"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let key = "ab".repeat(32);
    let response = harness
        .json(
            Method::POST,
            "/api/v1/trusted-keys",
            json!({"public_key": key, "label": "test"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        harness
            .state
            .config()
            .trusted_module_keys
            .iter()
            .any(|trusted| trusted.public_key == key)
    );

    let response = harness
        .request(
            Method::GET,
            "/api/v1/trusted-keys",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let keys = body_json(response).await;
    assert!(
        keys.as_array()
            .unwrap()
            .iter()
            .any(|trusted| trusted["public_key"] == key)
    );
}

#[tokio::test]
async fn remote_routes_reject_traversal_identifiers() {
    let harness = Harness::new().await;
    for path in [
        "/n/peer1/m/%2e%2e",
        "/n/peer1/m/%2e%2e/overview",
        "/n/peer1/p/%2e%2e/",
    ] {
        let response = harness
            .request(Method::GET, path, harness.admin_headers(), None)
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
    }

    let response = harness
        .json(
            Method::POST,
            "/api/v1/nodes/peer1/modules/%2e%2e/rpc",
            json!({"method": "module.info"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = harness
        .json(
            Method::POST,
            "/api/v1/nodes/peer1/modules/%2e%2e/enable",
            json!({}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = harness
        .request(
            Method::GET,
            "/api/v1/nodes/peer1/modules/%2e%2e/export",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = harness
        .request(
            Method::GET,
            "/api/v1/nodes/peer1/build/%2e%2e/open",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn custom_themes_can_be_selected_listed_and_served() {
    let harness = Harness::new().await;
    let themes = harness.paths.config_dir.join("themes");
    std::fs::create_dir_all(&themes).unwrap();
    std::fs::write(
        themes.join("custom-test.css"),
        ":root { --bg: #101018; } /* custom theme marker */",
    )
    .unwrap();
    std::fs::write(
        themes.join("custom-test.json"),
        r#"{"name":"Test Theme","description":"A test.","color_scheme":"light"}"#,
    )
    .unwrap();

    let response = harness
        .json(
            Method::POST,
            "/api/v1/config/theme",
            json!({"theme": "custom-test"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(harness.state.config().theme, "custom-test");

    let response = harness
        .request(Method::GET, "/api/v1/info", harness.admin_headers(), None)
        .await;
    let info = body_json(response).await;
    let listed = info["themes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|theme| theme["id"] == "custom-test")
        .expect("custom theme in catalog");
    assert_eq!(listed["name"], "Test Theme");
    assert_eq!(listed["custom"], true);

    let response = harness
        .request(
            Method::GET,
            "/assets/theme.css",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("custom theme marker"));
}

#[tokio::test]
async fn theme_agent_validates_prompts_and_job_ids() {
    let harness = Harness::new().await;

    let response = harness
        .json(
            Method::POST,
            "/api/v1/config/theme/agent",
            json!({"prompt": "   "}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = harness
        .request(
            Method::GET,
            "/api/v1/config/theme/agent/missing",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn nodes_expose_checked_at_and_support_on_demand_probes() {
    let harness = Harness::new().await;
    harness
        .state
        .update_config(|config| {
            config.peers = vec![orqella::config::PeerConfig {
                id: "peer1".into(),
                machine_id: "peer1".into(),
                name: "Peer One".into(),
                transport: orqella::config::PeerTransport::Direct,
                url: Some("http://127.0.0.1:1".into()),
                token: "peer-secret".into(),
                priority: 100,
                tailnet_node_id: String::new(),
            }];
        })
        .unwrap();

    let response = harness
        .json(Method::POST, "/api/v1/nodes/refresh", json!({}))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let nodes = body_json(response).await;
    let peer = nodes
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "peer1")
        .expect("probed peer");
    assert_eq!(peer["online"], false);
    assert!(
        peer["checked_at"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "{peer}"
    );

    let response = harness
        .json(Method::POST, "/api/v1/nodes/peer1/probe", json!({}))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let nodes = body_json(response).await;
    assert!(
        nodes
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["id"] == "peer1" && node["checked_at"].is_string())
    );

    let response = harness
        .json(Method::POST, "/api/v1/nodes/missing/probe", json!({}))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

async fn serve_harness(harness: &Harness) -> (SocketAddr, JoinHandle<()>) {
    let app = orqella::http::router(Arc::clone(&harness.state));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (address, task)
}

#[tokio::test]
async fn pairing_connect_adds_routes_on_both_machines() {
    let target = Harness::new().await;
    let source = Harness::new().await;
    let (target_address, target_task) = serve_harness(&target).await;

    let response = target
        .json(Method::POST, "/api/v1/pairing/start", json!({}))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let start = body_json(response).await;
    let code = start["code"].as_str().expect("pairing code").to_string();

    let response = source
        .json(
            Method::POST,
            "/api/v1/pairing/connect",
            json!({
                "code": code,
                "target_url": format!("http://{target_address}"),
                "source_url": "http://127.0.0.1:9478",
                "transport": "direct"
            }),
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{:?}",
        body_text(response).await
    );

    let source_peers = source.state.config().peers.clone();
    assert_eq!(source_peers.len(), 1);
    assert_eq!(source_peers[0].machine_id, target.state.config().machine_id);
    assert_eq!(
        source_peers[0].transport,
        orqella::config::PeerTransport::Direct
    );

    let target_peers = target.state.config().peers.clone();
    assert_eq!(target_peers.len(), 1);
    assert_eq!(target_peers[0].machine_id, source.state.config().machine_id);
    assert_eq!(
        source
            .state
            .pairing
            .verify_peer_token(&target_peers[0].token)
            .as_deref(),
        Some(target.state.config().machine_id.as_str()),
        "the source must accept the reverse-route token"
    );
    target_task.abort();
}

#[tokio::test]
async fn pairing_revoke_all_clears_every_paired_token() {
    let harness = Harness::new().await;
    let code = harness.state.pairing.start_pairing("target-1", "Target");
    let claim = harness
        .state
        .pairing
        .claim(
            &code.code,
            &orqella::pairing::PairingSource {
                machine_id: "source-1".into(),
                name: "Source".into(),
                kind: "hub".into(),
                url: Some("http://127.0.0.1:9478".into()),
                transport: "direct".into(),
            },
        )
        .expect("claim result")
        .expect("claim");
    let response = harness
        .json(Method::POST, "/api/v1/pairing/revoke-all", json!({}))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await["revoked"], 1);
    assert!(
        harness
            .state
            .pairing
            .verify_peer_token(&claim.token)
            .is_none()
    );
}

#[tokio::test]
async fn pairing_code_authorizes_peer_and_native_session() {
    let harness = Harness::new().await;
    let response = harness
        .json(Method::POST, "/api/v1/pairing/start", json!({}))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let start = body_json(response).await;
    let code = start["code"].as_str().expect("pairing code").to_string();

    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static(HOST));
    headers.insert("x-orqella", HeaderValue::from_static("1"));
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let claim = harness
        .request(
            Method::POST,
            "/api/v1/pairing/claim",
            headers.clone(),
            Some(Body::from(
                json!({
                    "code": code,
                    "source": {
                        "machine_id": "source-1",
                        "name": "Source",
                        "kind": "hub",
                        "url": "http://127.0.0.1:9478",
                        "transport": "direct"
                    }
                })
                .to_string(),
            )),
        )
        .await;
    assert_eq!(claim.status(), StatusCode::OK);
    let claim = body_json(claim).await;
    let token = claim["token"].as_str().expect("pair token").to_string();

    let mut peer_headers = HeaderMap::new();
    peer_headers.insert(header::HOST, HeaderValue::from_static(HOST));
    peer_headers.insert(
        "x-orqella-peer-token",
        HeaderValue::from_str(&token).unwrap(),
    );
    let ping = harness
        .request(Method::GET, "/api/v1/peer/ping", peer_headers, None)
        .await;
    assert_eq!(ping.status(), StatusCode::OK);

    let mut native_headers = headers;
    native_headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    let native = harness
        .request(
            Method::POST,
            "/api/v1/pairing/native/start",
            native_headers,
            Some(Body::from("{}")),
        )
        .await;
    assert_eq!(native.status(), StatusCode::OK);
    let native = body_json(native).await;
    let native_code = native["code"].as_str().expect("native code").to_string();

    let mut session_headers = HeaderMap::new();
    session_headers.insert(header::HOST, HeaderValue::from_static(HOST));
    session_headers.insert("x-orqella", HeaderValue::from_static("1"));
    session_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let session = harness
        .request(
            Method::POST,
            "/__orqella/native-session",
            session_headers,
            Some(Body::from(json!({"code": native_code}).to_string())),
        )
        .await;
    assert_eq!(session.status(), StatusCode::OK);
    let cookie = session
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("session cookie")
        .to_string();

    let mut status_headers = HeaderMap::new();
    status_headers.insert(header::HOST, HeaderValue::from_static(HOST));
    status_headers.insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
    let status = harness
        .request(Method::GET, "/__orqella/session", status_headers, None)
        .await;
    assert_eq!(status.status(), StatusCode::OK);
    let status = body_json(status).await;
    assert_eq!(status["privileged"], true);
}

#[tokio::test]
async fn nodes_merge_multiple_routes_for_one_machine() {
    let harness = Harness::new().await;
    harness
        .state
        .update_config(|config| {
            config.machine_id = "local-machine".into();
            config.peers = vec![
                orqella::config::PeerConfig {
                    id: "tailnet-peer".into(),
                    machine_id: "machine-1".into(),
                    name: "Peer One".into(),
                    transport: orqella::config::PeerTransport::Tailnet,
                    url: Some("http://127.0.0.1:1".into()),
                    token: "tailnet-secret".into(),
                    priority: 10,
                    tailnet_node_id: "n123".into(),
                },
                orqella::config::PeerConfig {
                    id: "link-peer".into(),
                    machine_id: "machine-1".into(),
                    name: "Peer One".into(),
                    transport: orqella::config::PeerTransport::Direct,
                    url: Some("http://127.0.0.1:2".into()),
                    token: "link-secret".into(),
                    priority: 100,
                    tailnet_node_id: String::new(),
                },
            ];
        })
        .unwrap();

    let response = harness
        .json(Method::POST, "/api/v1/nodes/refresh", json!({}))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let nodes = body_json(response).await;
    let remote = nodes
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["id"] == "machine-1")
        .collect::<Vec<_>>();
    assert_eq!(remote.len(), 1, "{nodes}");
    assert_eq!(remote[0]["name"], "Peer One");
    assert_eq!(remote[0]["transports"], json!(["tailnet", "direct"]));
    assert_eq!(remote[0]["active_transport"], "tailnet");

    let response = harness
        .request(Method::GET, "/api/v1/peers", harness.admin_headers(), None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let peers = body_json(response).await;
    assert_eq!(peers.as_array().unwrap().len(), 1);
    assert_eq!(peers[0]["id"], "machine-1");
    assert_eq!(peers[0]["transports"], json!(["tailnet", "direct"]));
}

#[tokio::test]
async fn tailnet_hosts_and_origins_are_allowed_only_while_published() {
    let harness = Harness::new().await;
    let tailnet_host = "desk.tailnet-name.ts.net:9443";
    let tailnet_origin = "https://desk.tailnet-name.ts.net:9443";

    let response = harness
        .request(
            Method::GET,
            "/api/v1/tailnet",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let status = body_json(response).await;
    assert_eq!(status["enabled"], false);

    let mut headers = harness.admin_headers();
    headers.insert(header::HOST, HeaderValue::from_static(tailnet_host));
    let response = harness
        .request(Method::GET, "/api/v1/info", headers.clone(), None)
        .await;
    assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);

    harness
        .state
        .set_tailnet_endpoints(Some("desk.tailnet-name.ts.net"), Some(tailnet_origin));
    let response = harness
        .request(Method::GET, "/api/v1/info", headers, None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let mut write_headers = harness.admin_headers();
    write_headers.insert(header::HOST, HeaderValue::from_static(tailnet_host));
    write_headers.insert(header::ORIGIN, HeaderValue::from_static(tailnet_origin));
    write_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let response = harness
        .request(
            Method::POST,
            "/api/v1/config/audit",
            write_headers,
            Some(Body::from(json!({"enabled": false}).to_string())),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let mut evil_headers = harness.admin_headers();
    evil_headers.insert(header::HOST, HeaderValue::from_static(tailnet_host));
    evil_headers.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://evil.tailnet-name.ts.net:9443"),
    );
    evil_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let response = harness
        .request(
            Method::POST,
            "/api/v1/config/audit",
            evil_headers,
            Some(Body::from(json!({"enabled": false}).to_string())),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    harness.state.set_tailnet_endpoints(None, None);
    let mut headers = harness.admin_headers();
    headers.insert(header::HOST, HeaderValue::from_static(tailnet_host));
    let response = harness
        .request(Method::GET, "/api/v1/info", headers, None)
        .await;
    assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
}

#[tokio::test]
async fn tailnet_browser_session_requires_policy_and_serve_identity() {
    let harness = Harness::new().await;

    let response = harness
        .json(Method::POST, "/__orqella/tailnet-session", json!({}))
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_json(response).await["code"], "not_serve_host");

    enable_tailnet_session(&harness);
    let mut unmarked = tailnet_headers(&harness);
    unmarked.remove("x-orqella");
    let response = harness
        .request(Method::POST, "/__orqella/tailnet-session", unmarked, None)
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_json(response).await["code"], "missing_csrf_header");
    let mut headers = tailnet_headers(&harness);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let response = harness
        .request(
            Method::POST,
            "/__orqella/tailnet-session",
            headers,
            Some(Body::from("{}")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let mut headers = tailnet_headers(&harness);
    headers.insert(header::HOST, HeaderValue::from_static(HOST));
    headers.insert(
        "tailscale-user-login",
        HeaderValue::from_static("user@example.com"),
    );
    headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("203.0.113.9, 100.64.0.9"),
    );
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let response = harness
        .request(
            Method::POST,
            "/__orqella/tailnet-session",
            headers,
            Some(Body::from("{}")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let mut headers = tailnet_headers(&harness);
    headers.insert(
        header::HOST,
        HeaderValue::from_static("opencode.orqella.localhost:9477"),
    );
    headers.insert(
        "tailscale-user-login",
        HeaderValue::from_static("user@example.com"),
    );
    headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("203.0.113.9, 100.64.0.9"),
    );
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let response = harness
        .request(
            Method::POST,
            "/__orqella/tailnet-session",
            headers,
            Some(Body::from("{}")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);

    let mut headers = tailnet_headers(&harness);
    headers.insert(
        "tailscale-user-login",
        HeaderValue::from_static("user@example.com"),
    );
    headers.insert("x-forwarded-for", HeaderValue::from_static("not-an-ip"));
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let response = harness
        .request(
            Method::POST,
            "/__orqella/tailnet-session",
            headers,
            Some(Body::from("{}")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[cfg(unix)]
#[tokio::test]
async fn tailnet_browser_session_accepts_a_verified_serve_identity() {
    use std::os::unix::fs::PermissionsExt;

    let harness = Harness::new().await;
    enable_tailnet_session(&harness);
    harness
        .state
        .update_config(|config| config.tailnet.browser_users.clear())
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    let binary = root.path().join("tailscale");
    std::fs::write(
        &binary,
        r#"#!/bin/sh
case "$1" in
  whois)
    [ "$3" = "100.64.0.9" ] || exit 1
    cat <<'JSON'
{"Node":{"StableID":"n-browser","Name":"browser.tailnet-name.ts.net.","Hostinfo":{"Hostname":"browser"},"Addresses":["100.64.0.9/32"],"MachineAuthorized":true},"UserProfile":{"ID":42,"LoginName":"user@example.com","DisplayName":"Browser User"}}
JSON
    ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _env_guard = TAILSCALE_BIN_LOCK.lock().await;
    let previous = std::env::var_os("ORQELLA_TAILSCALE_BIN");
    unsafe {
        std::env::set_var("ORQELLA_TAILSCALE_BIN", &binary);
    }

    let mut headers = tailnet_headers(&harness);
    let status = harness
        .request(Method::GET, "/__orqella/session", headers.clone(), None)
        .await;
    let status = body_json(status).await;
    assert_eq!(status["tailnet"], true);
    assert_eq!(status["authenticated"], false);
    headers.insert(
        "tailscale-user-login",
        HeaderValue::from_static("user@example.com"),
    );
    headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("203.0.113.9, 100.64.0.9"),
    );
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let response = harness
        .request(
            Method::POST,
            "/__orqella/tailnet-session",
            headers,
            Some(Body::from("{}")),
        )
        .await;
    unsafe {
        match previous {
            Some(value) => std::env::set_var("ORQELLA_TAILSCALE_BIN", value),
            None => std::env::remove_var("ORQELLA_TAILSCALE_BIN"),
        }
    }
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{:?}",
        body_text(response).await
    );
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let mut headers = tailnet_headers(&harness);
    headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
    let response = harness
        .request(Method::GET, "/api/v1/config", headers, None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[cfg(unix)]
#[tokio::test]
async fn tailnet_browser_session_denies_mismatch_allowlist_and_opt_out() {
    use std::os::unix::fs::PermissionsExt;

    let harness = Harness::new().await;
    enable_tailnet_session(&harness);
    let root = tempfile::tempdir().unwrap();
    let binary = root.path().join("tailscale");
    std::fs::write(
        &binary,
        r#"#!/bin/sh
case "$1" in
  whois)
    cat <<'JSON'
{"Node":{"StableID":"n-browser","Name":"browser.tailnet-name.ts.net.","Hostinfo":{"Hostname":"browser"},"Addresses":["100.64.0.9/32"],"MachineAuthorized":true},"UserProfile":{"ID":42,"LoginName":"user@example.com","DisplayName":"Browser User"}}
JSON
    ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _env_guard = TAILSCALE_BIN_LOCK.lock().await;
    let previous = std::env::var_os("ORQELLA_TAILSCALE_BIN");
    unsafe {
        std::env::set_var("ORQELLA_TAILSCALE_BIN", &binary);
    }

    let mut headers = tailnet_headers(&harness);
    headers.insert(
        "tailscale-user-login",
        HeaderValue::from_static("other@example.com"),
    );
    headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("203.0.113.9, 100.64.0.9"),
    );
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let mismatch = harness
        .request(
            Method::POST,
            "/__orqella/tailnet-session",
            headers.clone(),
            None,
        )
        .await;
    headers.insert(
        "tailscale-user-login",
        HeaderValue::from_static("user@example.com"),
    );
    harness
        .state
        .update_config(|config| {
            config.tailnet.browser_users = vec!["other@example.com".into()];
        })
        .unwrap();
    let excluded = harness
        .request(
            Method::POST,
            "/__orqella/tailnet-session",
            headers.clone(),
            None,
        )
        .await;
    harness
        .state
        .update_config(|config| {
            config.tailnet.browser_users.clear();
            config.tailnet.browser_control = false;
        })
        .unwrap();
    let disabled = harness
        .request(Method::POST, "/__orqella/tailnet-session", headers, None)
        .await;
    unsafe {
        match previous {
            Some(value) => std::env::set_var("ORQELLA_TAILSCALE_BIN", value),
            None => std::env::remove_var("ORQELLA_TAILSCALE_BIN"),
        }
    }
    for (response, code) in [
        (mismatch, "identity_mismatch"),
        (excluded, "identity_not_allowed"),
        (disabled, "browser_control_disabled"),
    ] {
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let body = body_json(response).await;
        assert_eq!(body["code"], code);
        assert!(body.get("owner_login").is_none());
    }
}

#[tokio::test]
async fn tailnet_identity_requires_a_session() {
    let harness = Harness::new().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static(HOST));
    let response = harness
        .request(
            Method::GET,
            "/api/v1/tailnet/identity?ip=not-an-ip",
            headers,
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn tailnet_identity_validates_its_input_before_running_whois() {
    let harness = Harness::new().await;
    let response = harness
        .request(
            Method::GET,
            "/api/v1/tailnet/identity",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = harness
        .request(
            Method::GET,
            "/api/v1/tailnet/identity?ip=not-an-ip",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let mut headers = harness.admin_headers();
    headers.insert("x-forwarded-for", HeaderValue::from_static("100.64.0.1"));
    let response = harness
        .request(
            Method::GET,
            "/api/v1/tailnet/identity?ip=100.64.0.2",
            headers,
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn targeted_update_routes_reject_unknown_machines() {
    let harness = Harness::new().await;

    let response = harness
        .request(
            Method::GET,
            "/api/v1/update/check/missing",
            harness.admin_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = harness
        .json(Method::POST, "/api/v1/update/apply/missing", json!({}))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[cfg(unix)]
#[tokio::test]
async fn fleet_peer_api_accepts_a_verified_serve_identity() {
    use std::os::unix::fs::PermissionsExt;

    let harness = Harness::new().await;
    enable_tailnet_session(&harness);
    let root = tempfile::tempdir().unwrap();
    let binary = root.path().join("tailscale");
    std::fs::write(
        &binary,
        r#"#!/bin/sh
case "$1" in
  whois)
    cat <<'JSON'
{"Node":{"StableID":"n-fleet","Name":"studio.tailnet-name.ts.net.","Hostinfo":{"Hostname":"studio"},"Addresses":["100.64.0.9/32"],"MachineAuthorized":true},"UserProfile":{"ID":42,"LoginName":"user@example.com","DisplayName":"Fleet User"}}
JSON
    ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _env_guard = TAILSCALE_BIN_LOCK.lock().await;
    let previous = std::env::var_os("ORQELLA_TAILSCALE_BIN");
    unsafe {
        std::env::set_var("ORQELLA_TAILSCALE_BIN", &binary);
    }

    let mut headers = tailnet_headers(&harness);
    headers.remove("x-orqella");
    headers.insert("x-orqella-peer-token", HeaderValue::from_static(""));
    headers.insert(
        "tailscale-user-login",
        HeaderValue::from_static("user@example.com"),
    );
    headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("203.0.113.9, 100.64.0.9"),
    );
    let response = harness
        .request(Method::GET, "/api/v1/peer/info", headers, None)
        .await;
    let status = response.status();
    let body = body_text(response).await;

    let mut mismatch = tailnet_headers(&harness);
    mismatch.insert(
        "tailscale-user-login",
        HeaderValue::from_static("other@example.com"),
    );
    mismatch.insert(
        "x-forwarded-for",
        HeaderValue::from_static("203.0.113.9, 100.64.0.9"),
    );
    let mismatch_response = harness
        .request(Method::GET, "/api/v1/peer/info", mismatch, None)
        .await;

    let mut no_csrf = tailnet_headers(&harness);
    no_csrf.remove("x-orqella");
    no_csrf.insert(
        "tailscale-user-login",
        HeaderValue::from_static("user@example.com"),
    );
    no_csrf.insert(
        "x-forwarded-for",
        HeaderValue::from_static("203.0.113.9, 100.64.0.9"),
    );
    let no_csrf_response = harness
        .request(Method::GET, "/api/v1/peer/info", no_csrf, None)
        .await;

    unsafe {
        match previous {
            Some(value) => std::env::set_var("ORQELLA_TAILSCALE_BIN", value),
            None => std::env::remove_var("ORQELLA_TAILSCALE_BIN"),
        }
    }

    assert_eq!(status, StatusCode::OK, "{body}");
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["machine_id"], harness.state.config().machine_id);
    assert_eq!(mismatch_response.status(), StatusCode::FORBIDDEN);
    assert_eq!(no_csrf_response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn fleet_peers_merge_into_machine_views_without_a_pairing() {
    use orqella::fleet::FleetPeer;

    let harness = Harness::new().await;
    harness.state.set_fleet_peers(vec![FleetPeer {
        node_id: "n-fleet".into(),
        machine_id: "machine-fleet".into(),
        name: "Studio".into(),
        dns_name: "studio.tailnet-name.ts.net".into(),
        url: "https://studio.tailnet-name.ts.net:9443".into(),
        online: true,
        version: "0.13.0".into(),
        latency_ms: 7,
        checked_at: "2026-12-06T00:00:00Z".into(),
        error: None,
    }]);

    let machines = harness.state.machine_views();
    let studio = machines
        .iter()
        .find(|machine| machine.id == "machine-fleet")
        .expect("fleet machine");
    assert!(studio.online);
    assert_eq!(studio.transports, vec!["tailnet"]);

    let peer = harness
        .state
        .resolve_peer("machine-fleet")
        .expect("fleet route");
    assert!(peer.token.is_empty());
    assert_eq!(
        peer.url.as_deref(),
        Some("https://studio.tailnet-name.ts.net:9443")
    );
    assert_eq!(peer.tailnet_node_id, "n-fleet");
}
