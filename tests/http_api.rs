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
    assert_eq!(value["api_version"], "1");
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
    headers.insert(
        header::HOST,
        HeaderValue::from_static("hub.tailnet-name.ts.net"),
    );
    headers
}

#[tokio::test]
async fn shell_requires_bootstrap_for_a_privileged_session_and_csrf_for_mutations() {
    let harness = Harness::new().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static(HOST));
    let response = harness.request(Method::GET, "/", headers, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().contains_key(header::SET_COOKIE));
    assert!(
        response
            .headers()
            .contains_key(header::CONTENT_SECURITY_POLICY)
    );
    let read_only_cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let mut read_only_headers = HeaderMap::new();
    read_only_headers.insert(header::HOST, HeaderValue::from_static(HOST));
    read_only_headers.insert(
        header::COOKIE,
        HeaderValue::from_str(&read_only_cookie).unwrap(),
    );
    let response = harness
        .request(Method::GET, "/api/v1/config", read_only_headers, None)
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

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
    assert_eq!(value["api_version"], "1");
    assert_eq!(value["api"]["current"], "1");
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
            json!({ "dashboards": [] }),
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
            json!({ "dashboards": [{ "id": "ops", "name": "Ops" }] }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = harness
        .json(
            Method::PUT,
            "/api/v1/dashboards/ops/layout/desktop",
            json!({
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
            json!({ "dashboards": [] }),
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

    enable_tailnet_session(&harness);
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
}

#[cfg(unix)]
#[tokio::test]
async fn tailnet_browser_session_accepts_a_read_only_shell_session() {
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

    let response = harness
        .request(
            Method::GET,
            "/",
            HeaderMap::from_iter([(header::HOST, HeaderValue::from_static(HOST))]),
            None,
        )
        .await;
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
    let mut headers = tailnet_headers(&harness);
    headers.insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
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
}

#[tokio::test]
async fn tailnet_identity_requires_a_session_and_accepts_read_only() {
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

    let response = harness
        .request(
            Method::GET,
            "/",
            HeaderMap::from_iter([(header::HOST, HeaderValue::from_static(HOST))]),
            None,
        )
        .await;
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
        .request(
            Method::GET,
            "/api/v1/tailnet/identity?ip=not-an-ip",
            headers,
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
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
